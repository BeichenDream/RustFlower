//! `InvocationExprent`: generic inference (`getInferredExprType`), parameter list and output.

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::sync::Arc;

use crate::code::code_constants::{ACC_ENUM, ACC_INTERFACE, ACC_STATIC, ACC_VARARGS, CLINIT_NAME, CONSTANT_CLASS, CONSTANT_STRING, INIT_NAME};
use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::decompiler_context::{self, instance_of};
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::modules::decompiler::classpath_helper;
use crate::modules::decompiler::expr_output::{self, NullCastType};
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::expr_util::{self, can_access};
use crate::modules::decompiler::exps::inferred::{self, gen_var, get_inferred_expr_type as inferred_of, get_named_generics, RemapMap};
use crate::modules::decompiler::exps::to_java::{self, append_parameters};
use crate::modules::decompiler::exps::{helpers, ops, ExprKind, FunctionType, InvFuncType, InvocationExprent, InvocationType};
use crate::modules::decompiler::text_types;
use crate::modules::decompiler::type_names;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::consts::{ConstValue, PooledConstant};
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::var_type::{
  self as vt, clean_lowered_generic_types, dummy_var, find_base_type, get_all_generic_vars, get_generic_super_type, has_unknown_generic_type,
  is_assignable, map_gen_vars_to, same_object, CodeType, TypeFamily, VarType, VARTYPE_BYTE, VARTYPE_CHAR, VARTYPE_INT, VARTYPE_NULL, VARTYPE_OBJECT,
  VARTYPE_SHORT, VARTYPE_VOID,
};
use crate::structs::struct_class::{StructClass, StructMethod};
use crate::util::depth;
use crate::util::java_hash::JavaHashMap;
use crate::util::text_buffer::TextBuffer;

type JMap = JavaHashMap<VarType, Option<VarType>>;

fn struct_class(name: &str) -> Option<Arc<StructClass>> {
  decompiler_context::struct_context().and_then(|c| c.get_class(name))
}

fn inv(ctx: &Ctx, id: ExprId) -> Result<InvocationExprent> {
  ctx.e(id)?.as_invocation().cloned().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))
}

fn java_to_remap(m: &JMap) -> RemapMap {
  m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// State of an inference run (`genericsMap` of the invocation).
struct Inference<'a> {
  generics_map: RemapMap,
  named: &'a HashMap<VarType, Vec<VarType>>,
}

impl<'a> Inference<'a> {
  /// `processGenericMapping(from, to, named, bounds)`
  fn process_generic_mapping(&mut self, from: &VarType, to: Option<&VarType>, bounds: &HashMap<VarType, Vec<VarType>>) -> Result<bool> {
    let _g = depth::guard()?;
    if to == Some(&VARTYPE_NULL) {
      return Ok(false);
    }
    if let Some(t) = to {
      if t.type_ == CodeType::GenVar && !self.named.contains_key(t) {
        return Ok(false);
      }
    }

    let current = self.generics_map.get(from).cloned().flatten();
    if !self.generics_map.contains_key(from) {
      self.put_generic_mapping(from, to, bounds)?;
      return Ok(true);
    }
    if let (Some(to), Some(current)) = (to, &current) {
      if to != current {
        if self.named.contains_key(current) {
          return Ok(false);
        }

        if current.type_ != CodeType::GenVar && to.type_ == CodeType::GenVar {
          if let Some(nb) = self.named.get(to) {
            let bound = nb.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
            if *bound != VARTYPE_OBJECT && instance_of(bound.val(), current.val()) {
              return Ok(false);
            }
          }
        }

        if to.is_generic() && current.is_generic() && is_assignable(to, current, self.named) {
          self.put_generic_mapping(from, Some(to), bounds)?;
          return Ok(true);
        }
      }
    }
    Ok(false)
  }

  /// `putGenericMapping(from, to, named, bounds)`
  fn put_generic_mapping(&mut self, from: &VarType, to: Option<&VarType>, bounds: &HashMap<VarType, Vec<VarType>>) -> Result<()> {
    if self.is_mapping_in_bounds(from, to, bounds, &mut HashSet::new())? {
      self.generics_map.insert(from.clone(), to.cloned());
    }
    Ok(())
  }

  /// `isMappingInBounds(from, to, named, bounds, recursivelySeen)`
  fn is_mapping_in_bounds(
    &mut self,
    from: &VarType,
    to: Option<&VarType>,
    bounds: &HashMap<VarType, Vec<VarType>>,
    recursively_seen: &mut HashSet<(VarType, VarType)>,
  ) -> Result<bool> {
    let _g = depth::guard()?;
    let from_bounds = match bounds.get(from) {
      Some(b) => b.clone(),
      None => return Ok(false),
    };

    let to = match to {
      None => return Ok(true),
      Some(t) if t.type_ == CodeType::GenVar && !self.named.contains_key(t) => return Ok(true),
      Some(t) => t.clone(),
    };

    let to_verify: Vec<VarType> = if to.type_ == CodeType::GenVar {
      self.named.get(&to).cloned().unwrap_or_default()
    } else {
      vec![to.clone()]
    };

    // We need to satisfy all the bounds for the type we are mapping to
    // The bounds can be satisfied by any of the bounds for the named type
    for bound in &from_bounds {
      let mut any = false;
      for v in &to_verify {
        if self.verifier(from, &to, v, bound, bounds, recursively_seen)? {
          any = true;
          break;
        }
      }
      if !any {
        return Ok(false);
      }
    }
    Ok(true)
  }

  fn map_bound(&self, e: &VarType) -> Result<Option<VarType>> {
    let mapped = self.generics_map.get(e).cloned().flatten();
    if mapped.is_some() {
      return Ok(mapped);
    }
    match self.named.get(e) {
      Some(l) => Ok(Some(l.first().cloned().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?)),
      None => Ok(None),
    }
  }

  #[allow(clippy::too_many_arguments)]
  fn verifier(
    &mut self,
    from: &VarType,
    to: &VarType,
    new_to: &VarType,
    bound0: &VarType,
    bounds: &HashMap<VarType, Vec<VarType>>,
    recursively_seen: &mut HashSet<(VarType, VarType)>,
  ) -> Result<bool> {
    let mut bound = bound0.clone();
    if bound.type_ == CodeType::GenVar {
      let mapped = self.map_bound(&bound)?;

      let mut seen: HashMap<VarType, Option<VarType>> = HashMap::new();
      if let Some(m) = &mapped {
        if *m != bound {
          let mut last = bound.clone();
          let mut cur = Some(bound.clone());
          let mut guard = 0usize;
          while let Some(b) = cur.clone() {
            last = b.clone();
            cur = self.map_bound(&b)?;

            // TODO: fixes potential infinite loop, is this valid?
            if cur.as_ref() == Some(&last) {
              break;
            }
            match seen.get(&last) {
              Some(prev) if *prev == cur => break,
              _ => {
                seen.insert(last.clone(), cur.clone());
              }
            }
            guard += 1;
            if guard > 100_000 {
              return Err(DecompError::illegal_state("generic bound resolution does not terminate"));
            }
          }
          bound = last;

          if bound.type_ != CodeType::GenVar {
            return Ok(instance_of(new_to.val(), bound.val()));
          }
        }
      }

      let pair = (bound.clone(), new_to.clone());
      if !recursively_seen.contains(&pair) {
        recursively_seen.insert(pair);
        return self.is_mapping_in_bounds(&bound, Some(new_to), bounds, recursively_seen);
      }
    }

    if new_to.type_ < CodeType::Object {
      return Ok(bound == VARTYPE_OBJECT || bound == *new_to);
    }

    if new_to.type_ != CodeType::GenVar && !instance_of(new_to.val(), bound.val()) {
      return Ok(false);
    }

    if bound.is_generic() && !bound.arguments().is_empty() {
      let mut new = new_to.clone();
      if new_to.val() != bound.val() {
        new = get_generic_super_type(new_to, &bound);
      }

      if !new.is_generic() || new.arguments().len() != bound.arguments().len() {
        return Ok(false);
      }

      let mut to_add: JavaHashMap<VarType, Option<VarType>> = JavaHashMap::new();
      let bound_args = bound.arguments().to_vec();
      let new_args = new.arguments().to_vec();
      for (bound_arg, new_arg) in bound_args.iter().zip(new_args.iter()) {
        let bound_arg = match bound_arg {
          Some(b) => b,
          None => continue,
        };

        if Some(bound_arg) != new_arg.as_ref() {
          // T extends Comparable<T>
          if from == bound_arg && Some(to) == new_arg.as_ref() {
            continue;
          }

          // T extends Comparable<S>, S extends Object
          if bounds.contains_key(bound_arg) {
            let pair = (bound.clone(), new_to.clone());
            if !recursively_seen.contains(&pair) {
              recursively_seen.insert(pair);
              if self.is_mapping_in_bounds(bound_arg, new_arg.as_ref(), bounds, recursively_seen)? {
                to_add.insert(bound_arg.clone(), new_arg.clone());
                continue;
              }
            }
          }
          return Ok(false);
        }
      }
      let entries: Vec<(VarType, Option<VarType>)> = to_add.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
      for (k, v) in entries {
        self.process_generic_mapping(&k, v.as_ref(), bounds)?;
      }
    }
    Ok(true)
  }
}

/// `getGenericBounds(mthCls)`
fn get_generic_bounds(ctx: &Ctx, desc: &StructMethod, mth_cls: &StructClass) -> Result<HashMap<VarType, Vec<VarType>>> {
  let mut bounds: HashMap<VarType, Vec<VarType>> = HashMap::new();

  if let Some(sig) = &desc.signature() {
    for (x, p) in sig.type_parameters.iter().enumerate() {
      bounds.entry(gen_var(p)?).or_insert_with(|| sig.type_parameter_bounds.get(x).cloned().unwrap_or_default());
    }
  }

  if let Some(sig) = &mth_cls.signature() {
    for (x, p) in sig.fparameters.iter().enumerate() {
      bounds.entry(gen_var(p)?).or_insert_with(|| sig.fbounds.get(x).cloned().unwrap_or_default());
    }
  }

  let mut cn = ctx.class_node(&mth_cls.qualified_name).and_then(|c| ctx.node(c).ok().and_then(|n| n.parent));
  let mut guard = 0usize;
  while let Some(c) = cn {
    let node = ctx.node(c)?;
    if let Some(sig) = &node.class_struct.signature() {
      for (x, p) in sig.fparameters.iter().enumerate() {
        bounds.entry(gen_var(p)?).or_insert_with(|| sig.fbounds.get(x).cloned().unwrap_or_default());
      }
    }
    cn = node.parent;
    guard += 1;
    if guard > ctx.nodes.len() + 1 {
      return Err(DecompError::illegal_state("cyclic class nodes"));
    }
  }
  Ok(bounds)
}

/// The resolved method of the invocation (`desc`), caching the lookup.
pub fn get_desc(ctx: &mut Ctx, id: ExprId) -> Result<Option<Arc<StructMethod>>> {
  let i = ctx.e(id)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?;
  if let Some((_, m)) = &i.desc {
    return Ok(Some(m.clone()));
  }
  let found = match (decompiler_context::struct_context(), struct_class(&i.classname)) {
    (Some(sctx), Some(cl)) => sctx.get_method_recursive(&cl, &i.name, &i.string_descriptor),
    _ => None,
  };
  let res = found.as_ref().map(|(_, m)| m.clone());
  if let Some(f) = found {
    if let Some(im) = ctx.em(id)?.as_invocation_mut() {
      im.desc = Some(f);
    }
  }
  Ok(res)
}

/// `getInferredExprType(upperBound)`
pub fn get_inferred_expr_type(ctx: &mut Ctx, id: ExprId, upper_bound: Option<&VarType>) -> Result<VarType> {
  let _g = depth::guard()?;
  let desc = get_desc(ctx, id)?;

  // Clear existing state
  if let Some(im) = ctx.em(id)?.as_invocation_mut() {
    im.generic_args.clear();
    im.generics_map.clear();
    im.remapped_inst_type = None;
  }
  let i = inv(ctx, id)?;

  let mth_cls = struct_class(&i.classname);

  // In the case of `(Long)call() & 100L)`, the boxing call must exist.
  if helpers::is_unboxing_call(ctx, id)? {
    if let (Some(ub), Some(instance)) = (upper_bound, i.instance) {
      if let Some(func) = ctx.e(instance)?.as_function().cloned() {
        if func.func_type == FunctionType::Cast {
          let inferred = inferred_of(ctx, func.operand(0)?, Some(ub))?;

          // In the case of `long l = (Long)call()` where `call()` is a generic, we can remove the cast.
          // Don't keep the cast in that case.
          let unboxed = vt::unboxing_type(&inferred);
          if unboxed.as_ref() != Some(ub) && (inferred.type_family == TypeFamily::Object || inferred.is_generic()) {
            if let Some(im) = ctx.em(id)?.as_invocation_mut() {
              im.boxing.keep_cast = true;
            }
          }
        }
      }
    }
  }

  let (desc, mth_cls) = match (desc, mth_cls) {
    (Some(d), Some(m)) => (d, m),
    _ => return get_expr_type(ctx, id),
  };

  let is_new = i.functype == InvFuncType::Init;
  let is_gen_new = is_new && mth_cls.signature().is_some();
  if desc.signature().is_none() && !is_gen_new {
    return get_expr_type(ctx, id);
  }

  let named = get_named_generics(ctx)?;
  let mut bounds = get_generic_bounds(ctx, &desc, &mth_cls)?;

  let (fparams, ret): (Vec<String>, VarType) = if is_gen_new {
    let s = mth_cls.signature().ok_or_else(|| DecompError::null("signature"))?;
    (s.fparameters.clone(), s.generic_type.clone())
  } else {
    let s = desc.signature().ok_or_else(|| DecompError::null("signature"))?;
    (s.type_parameters.clone(), s.return_type.clone())
  };

  let mut inf = Inference { generics_map: HashMap::new(), named: &named };
  let mut temp_map: JMap = JavaHashMap::new();
  let mut upper_bounds_map: JMap = JavaHashMap::new();
  let mut hierarchy_map: JavaHashMap<VarType, VarType> = JavaHashMap::new();

  if i.classname != desc.class_qualified_name {
    let hierarchy = mth_cls.get_all_generics()?;
    if let Some(h) = hierarchy.get(desc.class_qualified_name.as_str()) {
      hierarchy_map = h.clone();
      for (from, to) in hierarchy_map.iter() {
        if to.type_ == CodeType::GenVar {
          if bounds.contains_key(to) && !bounds.contains_key(from) {
            let b = bounds.get(to).cloned().unwrap_or_default();
            bounds.insert(from.clone(), b);
          }
        } else if !bounds.contains_key(from) {
          inf.generics_map.insert(from.clone(), Some(to.clone()));
        }
      }
    }
  }
  let hierarchy_remap = inferred::to_remap_map(&hierarchy_map);

  // if possible, collect mappings from the ub
  // these mappings will be used to help 'fill in the blanks' when creating the ub types for the instance/params
  if let Some(ub0) = upper_bound {
    if *ub0 != VARTYPE_OBJECT && (ub0.type_ != CodeType::GenVar || named.contains_key(ub0)) {
      let mut ub = ub0.clone();
      let mut r = ret.clone();
      if ub.type_ != CodeType::GenVar && r.type_ != CodeType::GenVar && ub.val() != r.val() {
        if instance_of(ub.val(), r.val()) {
          ub = get_generic_super_type(&ub, &r);
        } else {
          r = get_generic_super_type(&r, &ub);
        }
      }

      // Don't capture as a real upper bound unless the upperbound is an object or a likewise generic.
      // FunctionExprent needs to inform its children about the type that it has, so it'll cause conflict here.
      if r.type_ == CodeType::GenVar && (ub0.type_family == TypeFamily::Object || ub0.is_generic()) {
        upper_bounds_map.insert(r.resize_array_dim(0), Some(ub0.resize_array_dim((ub0.array_dim - r.array_dim).max(0))));
      } else {
        inferred::gather_generics(Some(&ub), &r, &mut temp_map);
        let entries: Vec<(VarType, Option<VarType>)> = temp_map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (from, to) in entries {
          if inf.generics_map.contains_key(&from) {
            continue;
          }
          let to = match to {
            Some(t) if t.type_ != CodeType::GenVar || named.contains_key(&t) => t,
            _ => continue,
          };
          let mut ok = true;

          // Don't apply generic mappings if we're mapping to a distinct, but unknown generic type
          // public <S> Collection<S> test(Collection<? extends T> list) {
          //   return (Collection<S>) Collections.unmodifiableCollection(list);
          // }
          // the result of "Collections.unmodifiableCollection" *should* be a collection of type T, not of type S.
          // S is not part of the hierarchy, so we cannot capture it as the upper bound.
          if to.type_ == CodeType::GenVar
            && named.contains_key(&from)
            && bounds.get(&from).map(|b| b.contains(&VARTYPE_OBJECT)).unwrap_or(false)
            && !bounds.contains_key(&to)
          {
            let nt = named.get(&to).ok_or_else(|| DecompError::null("named generic not found"))?;
            if !nt.contains(&from) {
              ok = false;
            }
          }

          if ok && inf.is_mapping_in_bounds(&from, Some(&to), &bounds, &mut HashSet::new())? {
            upper_bounds_map.insert(from, Some(to));
          }
        }
        temp_map.clear();
      }
    }
  }

  // add all other known gen types to the UB map as a dummy value
  // this is important for the creation of instance/param UBs
  // leaving a type 'T' because we have no mapping for it is bad; it is taken as we expect the result to be 'T'
  // really though, we have no idea what 'T' is supposed to be and this is an attempt to make that clear
  for p in &fparams {
    let t = gen_var(p)?;
    if !upper_bounds_map.contains_key(&t) {
      upper_bounds_map.insert(t, Some(dummy_var()));
    }
  }
  if let Some(ms) = &mth_cls.signature() {
    for p in &ms.fparameters {
      let t = gen_var(p)?;
      if !upper_bounds_map.contains_key(&t) {
        upper_bounds_map.insert(t, Some(dummy_var()));
      }
    }
  }

  let mut inst_type: Option<VarType> = None;

  // types gathered from the instance have the highest priority
  if let (Some(instance), false) = (i.instance, is_new) {
    ops::set_invocation_instance(ctx, instance)?;

    let inst_ub = match &mth_cls.signature() {
      Some(ms) => ms.generic_type.remap(&java_to_remap(&upper_bounds_map)),
      None => upper_bound.cloned(),
    };
    // don't want the casted type
    let mut it = match ctx.e(instance)?.as_function() {
      Some(f) if f.func_type == FunctionType::Cast => {
        let op0 = f.operand(0)?;
        inferred_of(ctx, op0, inst_ub.as_ref())?
      }
      _ => inferred_of(ctx, instance, inst_ub.as_ref())?,
    };

    if it.type_ == CodeType::GenVar {
      if let Some(l) = named.get(&it) {
        it = l.first().cloned().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
      }
    }

    if it.is_generic() && it.type_ != CodeType::GenVar {
      if let Some(cls) = struct_class(it.val()) {
        if let Some(cs) = &cls.signature() {
          map_gen_vars_to(&cs.generic_type, &it, &mut temp_map);
          let entries: Vec<(VarType, Option<VarType>)> = temp_map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
          for (from, to) in entries {
            if !fparams.iter().any(|p| Some(p.as_str()) == from.value.as_deref()) {
              inf.process_generic_mapping(&from, to.as_ref(), &bounds)?;
            }
          }
          temp_map.clear();
        }
      }
    }
    inst_type = Some(it);
  }

  // fix for this() & super()
  if upper_bound.is_none() && is_gen_new {
    if let Some(cur) = ctx.cur.node {
      let ccs = ctx.node(cur)?.class_struct.clone();
      if Arc::ptr_eq(&mth_cls, &ccs) {
        if let Some(ms) = &mth_cls.signature() {
          for var in get_all_generic_vars(&ms.generic_type) {
            inf.generics_map.insert(var.clone(), Some(var));
          }
        }
      } else {
        let hierarchy = ccs.get_all_generics()?;
        if let Some(h) = hierarchy.get(&mth_cls.qualified_name) {
          for (k, v) in h.iter() {
            inf.generics_map.insert(k.clone(), Some(v.clone()));
          }
        }
      }
    }
  }

  let is_invocation_instance = ctx.e(id)?.as_invocation().map(|x| x.is_invocation_instance).unwrap_or(false);
  if !is_invocation_instance {
    let dummy = dummy_var();
    for (k, v) in upper_bounds_map.iter() {
      if fparams.iter().any(|p| Some(p.as_str()) == k.value.as_deref()) && v.as_ref() != Some(&dummy) && !inf.generics_map.contains_key(k) {
        inf.generics_map.insert(k.clone(), v.clone());
      }
    }
  }

  let mut param_generics: HashSet<VarType> = HashSet::new();
  if !i.lst_parameters.is_empty() {
    if let Some(dsig) = desc.signature().clone() {
      let mut mask: Option<Vec<Option<VarVersionPair>>> = None;
      let mut start = 0usize;
      let new_node = ctx.class_node(&i.classname);
      if let Some(nn) = new_node {
        if is_new {
          mask = expr_util::get_synthetic_parameters_mask(ctx, nn, &i.string_descriptor, i.lst_parameters.len())?;
          start = if ctx.node(nn)?.class_struct.has_modifier(ACC_ENUM) { 2 } else { 0 };
        } else if !ctx.node(nn)?.enclosing_classes.is_empty() {
          start = if (ctx.node(nn)?.access & ACC_STATIC) == 0 { 1 } else { 0 };
        }
      }

      let mut common_generics: HashSet<VarType> = HashSet::new();
      let current_node = ctx.cur.node;
      if let Some(mw) = ctx.cur.method {
        let current_method = ctx.method(mw)?.method_struct.clone();
        if let (Some(nn), Some(cn)) = (new_node, current_node) {
          if !desc.has_modifier(ACC_STATIC) && !current_method.has_modifier(ACC_STATIC) {
            let mut parents = Vec::new();
            let mut search = Some(cn);
            let mut guard = 0usize;
            while let Some(s) = search {
              parents.push(s);
              let n = ctx.node(s)?;
              search = if (n.access & ACC_STATIC) == 0 { n.parent } else { None };
              guard += 1;
              if guard > ctx.nodes.len() + 1 {
                return Err(DecompError::illegal_state("cyclic class nodes"));
              }
            }

            search = Some(nn);
            guard = 0;
            while let Some(s) = search {
              let n = ctx.node(s)?;
              if parents.contains(&s) {
                if let Some(sig) = &n.class_struct.signature() {
                  for g in &sig.fparameters {
                    common_generics.insert(gen_var(g)?);
                  }
                }
              }
              search = if (n.access & ACC_STATIC) == 0 { n.parent } else { None };
              guard += 1;
              if guard > ctx.nodes.len() + 1 {
                return Err(DecompError::illegal_state("cyclic class nodes"));
              }
            }
          }
        }
      }

      let mut j = 0usize;
      for idx in start..i.lst_parameters.len() {
        let masked = match &mask {
          None => false,
          Some(m) => m.get(idx).ok_or_else(|| DecompError::index("synthetic parameter mask index"))?.is_some(),
        };
        if masked {
          continue;
        }
        // FIXME: why can this happen?
        //   See: jdk ReduceOps
        if dsig.parameter_types.len() <= j {
          continue;
        }

        let mut param_type = dsig.parameter_types.get(j).cloned().ok_or_else(|| DecompError::index("parameter type"))?;
        j += 1;
        if !param_type.is_generic() {
          continue;
        }

        let parameter = *i.lst_parameters.get(idx).ok_or_else(|| DecompError::index("parameter index"))?;
        let mut excluded: HashSet<VarType> = HashSet::new();
        if let Some(new_exprent) = ctx.e(parameter)?.as_new().cloned() {
          if new_exprent.lambda {
            exclude_lambda_generics(ctx, parameter, &new_exprent, &param_type, &mut excluded)?;
          }
        }

        let mut combined: RemapMap = inf.generics_map.clone();
        for (k, v) in upper_bounds_map.iter() {
          combined.entry(k.clone()).or_insert_with(|| v.clone());
        }
        let param_ub = param_type.remap(&hierarchy_remap).and_then(|t| t.remap(&combined));

        let mut argtype = match ctx.e(parameter)?.as_function() {
          Some(f) if f.func_type == FunctionType::Cast => {
            let op0 = f.operand(0)?;
            inferred_of(ctx, op0, param_ub.as_ref())?
          }
          _ => inferred_of(ctx, parameter, param_ub.as_ref())?,
        };

        // If the instance type is a wildcard and the param type can give us more information about the instance
        // type, then capture that type and cast in toJava.
        // Type<T extends Number> contains a method "void accept(T t)". You have a Type<?> inst.
        // You want to call inst.accept(returnLong()). This would fail, and will need a cast instead.
        // By changing to ((Type<Long>)inst).accept(returnLong()), it will work.
        if param_ub.is_none() {
          if let Some(it) = &inst_type {
            if it.is_generic_instance() && matches!(combined.get(&param_type), Some(None)) && argtype != VARTYPE_NULL {
              // Remap the type from the wildcard (null) to the actual type here.
              combined.insert(param_type.clone(), Some(argtype.clone()));

              // We need the base type, and not the raw instance's type.
              // Taking from the prior example, Type<T> instead of Type<?>.
              // This will let us remap with our new argtype in a simple fashion.
              if let Some(base_type) = find_base_type(it) {
                let remapped = base_type.remap(&hierarchy_remap).and_then(|t| t.remap(&combined));
                if let Some(im) = ctx.em(id)?.as_invocation_mut() {
                  im.remapped_inst_type = remapped.map(Box::new);
                }
              }
            }
          }
        }

        let param_cls = struct_class(param_type.val());
        let cls = if argtype.type_ != CodeType::GenVar { struct_class(argtype.val()) } else { None };

        if let (Some(_), Some(_)) = (&cls, &param_cls) {
          if param_type.is_generic() && param_type.val() != argtype.val() {
            argtype = get_generic_super_type(&argtype, &param_type);
          }

          if param_type.is_generic() && argtype.is_generic() {
            map_gen_vars_to(&param_type, &argtype, &mut temp_map);
            clean_lowered_generic_types(&mut temp_map, &param_type, &argtype, Some(&common_generics));
            let entries: Vec<(VarType, Option<VarType>)> = temp_map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            for (from, to) in entries {
              if !excluded.contains(&from) {
                param_generics.insert(from.clone());
              }
              // If we didn't process the generic mapping here, try to see if this and the old type are both raw types
              // If so, we should forcibly stuff the mapping in there to ensure it isn't missed.
              // TODO: generalize this! Seems there's cases where generalizing can cause breakages currently
              if !inf.process_generic_mapping(&from, to.as_ref(), &bounds)? {
                let current = inf.generics_map.get(&from).cloned().flatten();
                if let (Some(t), Some(c)) = (&to, &current) {
                  if !c.is_generic() && !t.is_generic() {
                    inf.put_generic_mapping(&from, Some(t), &bounds)?;
                  }
                }
              }
            }
            temp_map.clear();
          }
        } else if param_type.type_ == CodeType::GenVar && param_type != argtype && argtype.array_dim >= param_type.array_dim {
          if param_type.array_dim > 0 {
            argtype = argtype.resize_array_dim(argtype.array_dim - param_type.array_dim);
            param_type = param_type.resize_array_dim(0);
          }
          if !excluded.contains(&param_type) {
            param_generics.insert(param_type.clone());
          }
          inf.process_generic_mapping(&param_type, Some(&argtype), &bounds)?;
        }
      }
    }
  }

  let ub_entries: Vec<(VarType, Option<VarType>)> = upper_bounds_map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
  let dummy = dummy_var();
  for (k, v) in ub_entries {
    if fparams.iter().any(|p| Some(p.as_str()) == k.value.as_deref()) && v.as_ref() != Some(&dummy) {
      let current = inf.generics_map.get(&k).cloned().flatten();
      // Don't replace raw types. See comment above about losing extra information. [TestGenericCasts]
      if let (Some(c), Some(vv)) = (&current, &v) {
        if !c.is_generic() && !vv.is_generic() && !instance_of(c.val(), vv.val()) {
          continue;
        }
      }
      inf.process_generic_mapping(&k, v.as_ref(), &bounds)?;
    }
  }

  let generics_map = inf.generics_map.clone();
  let mut result: Option<VarType> = None;

  if !generics_map.is_empty() {
    let new_ret0 = ret.remap(&hierarchy_remap).ok_or_else(|| DecompError::null("remapped return type is null"))?;

    let mut skip_args = true;
    if !fparams.is_empty() && new_ret0.is_generic() {
      for gv in get_all_generic_vars(&new_ret0) {
        if fparams.iter().any(|p| Some(p.as_str()) == gv.value.as_deref()) {
          skip_args = false;
          break;
        }
      }
    }

    let mut new_ret = new_ret0.remap(&generics_map);
    if new_ret.is_none() {
      if let Some(b) = bounds.get(&ret) {
        if let Some(first) = b.first() {
          new_ret = first.remap(&generics_map);
        }
      }
    }

    if !skip_args && (!is_new || is_gen_new) {
      let mut missing = param_generics.is_empty();

      if !missing {
        for param in &fparams {
          if !param_generics.contains(&gen_var(param)?) {
            missing = true;
            break;
          }
        }
      }

      let force = ctx.e(id)?.as_invocation().map(|x| x.force_generic_qualification).unwrap_or(false);
      let mut suppress = (!missing || !is_invocation_instance)
        && new_ret.is_some()
        && match (&new_ret, upper_bound) {
          (_, None) => true,
          (Some(nr), Some(ub)) => !nr.is_generic() || instance_of(nr.val(), ub.val()),
          (None, _) => false,
        };

      if force {
        suppress = false;
      }

      let mut generic_args = Vec::new();
      if !suppress || decompiler_context::get_option(prefs::EXPLICIT_GENERIC_ARGUMENTS) {
        inferred::get_generic_args(&fparams, &generics_map, &mut generic_args)?;
      } else if is_gen_new {
        generic_args.push(dummy_var());
      }
      if let Some(im) = ctx.em(id)?.as_invocation_mut() {
        im.generic_args = generic_args;
      }
    }

    if let Some(nr) = &new_ret {
      let names: HashSet<VarType> = named.keys().cloned().collect();
      if !same_object(nr, &ret) && !(nr.is_generic() && has_unknown_generic_type(nr, &names)) {
        result = Some(nr.clone());
      }
    }
  }

  if let Some(im) = ctx.em(id)?.as_invocation_mut() {
    im.generics_map = generics_map;
  }

  if let Some(r) = result {
    return Ok(r);
  }

  if ret.is_generic() && get_all_generic_vars(&ret).is_empty() {
    return Ok(ret);
  }
  get_expr_type(ctx, id)
}

/// Generic variables of a functional interface that can't be inferred from an ambiguous method reference.
fn exclude_lambda_generics(ctx: &mut Ctx, parameter: ExprId, new_exprent: &crate::modules::decompiler::exps::NewExprent, param_type: &VarType, excluded: &mut HashSet<VarType>) -> Result<()> {
  let node = ctx.class_node(new_exprent.new_type.val()).ok_or_else(|| DecompError::null("lambda class node not found"))?;
  let li = ctx.node(node)?.lambda()?.clone();
  let mut potential_method_count = usize::MAX;
  if li.is_method_reference {
    if let Some(content) = struct_class(&li.content_class_name) {
      let current_cls = ctx.cur.class.clone().ok_or_else(|| DecompError::null("no current class"))?;
      potential_method_count =
        content.get_methods().iter().filter(|m| can_access(&current_cls, m)).filter(|m| m.name == li.content_method_name).count();
    }
  }
  if potential_method_count <= 1 {
    return Ok(());
  }
  let expr_type = get_expr_type(ctx, parameter)?;
  let base = match struct_class(expr_type.val()) {
    Some(b) => b,
    None => return Ok(()),
  };
  let found = base.get_methods().iter().find(|m| !m.has_modifier(ACC_STATIC) && !m.contains_code()).cloned();
  if let (Some(found), Some(bsig)) = (found, &base.signature()) {
    if let Some(fsig) = &found.signature() {
      let mut genvars: RemapMap = HashMap::new();
      map_gen_vars_to(&bsig.generic_type, param_type, &mut genvars);
      for pt in fsig.parameter_types.iter().filter(|t| t.is_generic()) {
        for gv in get_all_generic_vars(pt) {
          if let Some(Some(m)) = genvars.get(&gv) {
            if m.is_generic() {
              for inner in get_all_generic_vars(m) {
                excluded.insert(inner);
              }
            }
          }
        }
      }
    }
  }
  Ok(())
}

// ----------------------------------------------------------------------------
// output
// ----------------------------------------------------------------------------

fn can_skip_paren_enclose(ctx: &Ctx, i: &InvocationExprent, instance: ExprId) -> Result<bool> {
  match ctx.e(instance)?.as_new() {
    Some(n) if !n.anonymous && !n.lambda && !n.method_reference => Ok(i.functype == InvFuncType::General),
    _ => Ok(false),
  }
}

fn append_inst_cast(ctx: &mut Ctx, buf: &mut TextBuffer, left_type: &VarType, instance: ExprId, mut res: TextBuffer) -> Result<()> {
  buf.append("((");
  text_types::append_cast_type_name(ctx, buf, left_type)?;
  buf.append(")");

  if to_java::get_precedence(ctx, instance)? >= FunctionType::Cast.precedence() {
    res.enclose_with_parens();
  }
  buf.append_buffer(res)?;
  buf.append(")");
  Ok(())
}

fn append_bootstrap_argument(ctx: &mut Ctx, buf: &mut TextBuffer, arg: &Option<PooledConstant>) -> Result<()> {
  match arg {
    Some(PooledConstant::Primitive(prim)) => {
      let string_value = match &prim.value {
        ConstValue::None => "null".to_string(),
        ConstValue::Int(i) => i.to_string(),
        ConstValue::Long(l) => l.to_string(),
        ConstValue::Float(f) => crate::util::java_fmt::float_to_string(*f),
        ConstValue::Double(d) => crate::util::java_fmt::double_to_string(*d),
        ConstValue::Str(s) => s.to_string(),
      };
      if prim.type_ == CONSTANT_CLASS {
        text_types::append_cast_type_name(ctx, buf, &VarType::from_signature(&string_value)?)?;
      } else if prim.type_ == CONSTANT_STRING {
        buf.append_char('"').append(&to_java::convert_string_to_java(&string_value, false)).append_char('"');
      } else {
        buf.append(&string_value);
      }
    }
    Some(PooledConstant::Link(link)) => {
      if let Some(cn) = &link.classname {
        text_types::append_cast_type_name(ctx, buf, &VarType::from_signature(cn)?)?;
        buf.append("::").append(&link.elementname);
      } else if !link.descriptor.is_empty() {
        buf.append("/* VF: Constant Dynamic */ (");
        text_types::append_cast_type_name(ctx, buf, &VarType::from_signature(&link.descriptor)?)?;
        buf.append(") ").append(&link.elementname);
      }
    }
    None => {}
  }
  Ok(())
}

/// `InvocationExprent.toJava(indent)`
pub fn to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();
  let i = inv(ctx, id)?;
  let bc = ctx.e(id)?.bytecode.clone();

  if i.was_lazy_condy {
    buf.append("/* $VF: constant dynamic replaced with non-lazy method call */ ");
  }

  let mut super_qualifier: Option<String> = None;
  let mut is_instance_this = false;

  if let Some(instance) = i.instance {
    if let Some(ii) = ctx.em(instance)?.as_invocation_mut() {
      // markUsingBoxingResult
      ii.can_ignore_boxing = false;
    }
  }

  let mut pushed_call_chain_group = false;

  if i.is_static || i.invocation_type == InvocationType::Dynamic || i.invocation_type == InvocationType::ConstantDynamic {
    if helpers::is_boxing_call(ctx, id)? && i.can_ignore_boxing && !i.boxing.force_boxing {
      // process general "boxing" calls, e.g. 'Object[] data = { true }' or 'Byte b = 123'
      // here 'byte' and 'short' values do not need an explicit narrowing type cast
      let p0 = i.param(0)?;
      let t0 = i.descriptor.params.first().cloned().ok_or_else(|| DecompError::index("Index 0 out of bounds"))?;
      expr_output::get_casted_exprent(ctx, p0, &t0, &mut buf, indent, NullCastType::DontCast, false, true, false)?;
      buf.add_bytecode_mapping_set(bc.as_ref());
      return Ok(buf);
    }

    if i.invocation_type == InvocationType::ConstantDynamic {
      buf.append_char('(');
      text_types::append_cast_type_name(ctx, &mut buf, &i.descriptor.ret)?;
      buf.append_char(')');
    }

    let same_class = match ctx.cur.node {
      Some(n) => i.classname == ctx.node(n)?.class_struct.qualified_name,
      None => false,
    };
    if !same_class {
      let short = ctx.get_short_name_in_class_context(&type_names::build_java_class_name(&i.classname))?;
      buf.append_all_classes(&short, &i.classname);
    }
  } else {
    if let Some(instance) = i.instance {
      if let Some(inst_var) = ctx.e(instance)?.as_var().cloned() {
        let var_pair = inst_var.var_version_pair();

        let mut var_proc = inst_var.processor;
        if var_proc.is_none() {
          if let Some(m) = ctx.cur.method {
            var_proc = Some(ctx.method(m)?.varproc);
          }
        }

        let this_classname = match var_proc {
          Some(vp) => ctx.varproc(vp)?.this_vars.get(&var_pair).cloned(),
          None => None,
        };

        if let Some(tc) = this_classname {
          is_instance_this = true;

          if i.invocation_type == InvocationType::Special && i.classname != tc {
            // TODO: direct comparison to the super class?
            let is_interface = struct_class(&i.classname).map(|c| c.has_modifier(ACC_INTERFACE)).unwrap_or(false);
            super_qualifier = Some(if !is_interface { tc } else { i.classname.to_string() });
          }
        }
      }
    }

    // Signature polymorphic methods returning Object require a cast to the return type in the descriptor
    if expr_util::is_return_polymorphic(&i.classname, &i.name) && i.descriptor.ret != VARTYPE_VOID {
      buf.append_char('(');
      text_types::append_cast_type_name(ctx, &mut buf, &i.descriptor.ret)?;
      buf.append_char(')');
    }

    if i.functype == InvFuncType::General {
      if let Some(sq) = &super_qualifier {
        expr_util::write_qualified_super(ctx, &mut buf, sq)?;
      } else if let Some(instance) = i.instance {
        let cl = struct_class(&i.classname);

        let mut left_type = VarType::new(CodeType::Object, 0, Some(&i.classname));
        let generics_map = ctx.e(id)?.as_invocation().map(|x| x.generics_map.clone()).unwrap_or_default();
        if !generics_map.is_empty() {
          if let Some(sig) = cl.as_ref().and_then(|c| c.signature()) {
            if let Some(new) = sig.generic_type.remap(&generics_map) {
              if !same_object(&new, &sig.generic_type) {
                left_type = new;
              }
            }
          }
        }

        ops::set_invocation_instance(ctx, instance)?;
        let right_type = inferred_of(ctx, instance, Some(&left_type))?;

        let (force_unboxing, keep_cast) = ctx.e(id)?.as_invocation().map(|x| (x.boxing.force_unboxing, x.boxing.keep_cast)).unwrap_or((false, false));
        if helpers::is_unboxing_call(ctx, id)? && !force_unboxing {
          // we don't print the unboxing call - no need to bother with the instance wrapping / casting
          buf.add_bytecode_mapping_set(bc.as_ref());
          if let Some(func) = ctx.e(instance)?.as_function().cloned() {
            if func.func_type == FunctionType::Cast && !keep_cast {
              let cast_op = func.operand(1)?;
              if let Some(constexpr) = ctx.e(cast_op)?.as_const().cloned() {
                let first_param = func.operand(0)?;
                let skip_cast = if matches!(ctx.e(first_param)?.kind, ExprKind::Var(_) | ExprKind::Field(_)) {
                  let inferred = inferred_of(ctx, first_param, Some(&left_type))?;
                  (inferred.type_ != CodeType::Object && inferred.type_ != CodeType::GenVar) || instance_of(inferred.val(), &i.classname)
                } else {
                  i.classname == constexpr.const_type.val()
                };

                if skip_cast {
                  let t = to_java::to_java(ctx, first_param, indent)?;
                  buf.append_buffer(t)?;
                  return Ok(buf);
                }
              }
            }
          }

          let t = to_java::to_java(ctx, instance, indent)?;
          buf.append_buffer(t)?;
          return Ok(buf);
        }

        ops::set_is_qualifier(ctx, instance)?;

        if !i.is_qualifier {
          buf.push_newline_group(indent, 1);
          pushed_call_chain_group = true;
        }
        let res = to_java::to_java(ctx, instance, indent)?;

        let inst_node = ctx.class_node(&i.classname);
        // Don't cast to anonymous classes, since they by definition can't have a name
        // TODO: better fix may be to change equals to isSuperSet? all anonymous classes are superset of Object
        let inst_node_ok = match inst_node {
          Some(n) => ctx.node(n)?.type_ != NodeType::Anonymous,
          None => false,
        };
        let remapped = ctx.e(id)?.as_invocation().and_then(|x| x.remapped_inst_type.as_deref().cloned());
        let java_nio_buffer = VarType::new(CodeType::Object, 0, Some("java/nio/Buffer"));
        if right_type == VARTYPE_OBJECT && left_type != right_type && inst_node_ok {
          append_inst_cast(ctx, &mut buf, &left_type, instance, res)?;
        } else if let Some(r) = remapped {
          // If we have a remap inst type, do a cast
          append_inst_cast(ctx, &mut buf, &r, instance, res)?;
        } else if to_java::get_precedence(ctx, instance)? > to_java::get_precedence(ctx, id)? && !can_skip_paren_enclose(ctx, &i, instance)? {
          buf.append("(").append_buffer(res)?.append(")");
        }
        //Java 9+ adds some overrides to java/nio/Buffer's subclasses that alter the return types.
        //This isn't properly handled by the compiler. So explicit casts are needed to retain J8 compatibility.
        else if java_nio_buffer == i.descriptor.ret && java_nio_buffer != right_type && instance_of(right_type.val(), java_nio_buffer.val()) {
          buf.append("((");
          text_types::append_cast_type_name(ctx, &mut buf, &java_nio_buffer)?;
          buf.append(")").append_buffer(res)?.append(")");
        } else {
          buf.append_buffer(res)?;
        }
        if to_java::allow_newline_after_qualifier(ctx, instance)? {
          buf.append_possible_newline();
        }
      }
    }
  }

  match i.functype {
    InvFuncType::General => {
      if buf.content_equals(crate::modules::decompiler::exps::VAR_NAMELESS_ENCLOSURE) {
        buf.set_length(0);
      }

      if buf.length() > 0 {
        buf.append(".");
        // Adds generic arguments to the invocation, so .m() becomes .<T>m()
        let ga = ctx.e(id)?.as_invocation().map(|x| x.generic_args.clone()).unwrap_or_default();
        append_parameters(ctx, &mut buf, &ga)?;
      }

      buf.add_bytecode_mapping_set(bc.as_ref());

      let valid_name = expr_util::to_valid_java_identifier(&i.name);
      let desc_str = i.descriptor.to_string();

      if i.invocation_type == InvocationType::Dynamic || i.invocation_type == InvocationType::ConstantDynamic {
        match &i.bootstrap_method {
          None => {
            buf.append("<").append_method(&valid_name, false, &i.classname, &i.name, &desc_str);
            if valid_name != i.name {
              buf.append("/* $VF was: ").append(&i.name).append(" */");
            }
            if i.invocation_type == InvocationType::Dynamic {
              buf.append(">invokedynamic");
            } else {
              buf.append(">ldc");
            }
          }
          Some(bm) => {
            buf.append(&bm.elementname);
            buf.append("<\"");
            buf.append_method(&valid_name, false, &i.classname, &i.name, &desc_str);

            if valid_name != i.name {
              buf.append("/* $VF was: ").append(&i.name).append(" */");
            }

            buf.append_char('"');
            for arg in i.bootstrap_arguments.clone().unwrap_or_default() {
              buf.append_char(',');
              append_bootstrap_argument(ctx, &mut buf, &arg)?;
            }
            buf.append_char('>');
          }
        }
      } else {
        buf.append_method(&valid_name, false, &i.classname, &i.name, &desc_str);
        if valid_name != i.name {
          buf.append("/* $VF was: ").append(&i.name).append(" */");
        }
      }

      buf.append("(");
    }
    InvFuncType::Clinit => {
      return Err(DecompError::runtime(format!("Explicit invocation of {}", CLINIT_NAME)));
    }
    InvFuncType::Init => {
      buf.add_bytecode_mapping_set(bc.as_ref());
      if super_qualifier.is_some() {
        buf.append("super(");
      } else if is_instance_this {
        buf.append("this(");
      } else if let Some(instance) = i.instance {
        let mut s = ".".to_string();
        if decompiler_context::get_option(prefs::DECOMPILER_COMMENTS) {
          s.push_str("/* $VF: Unable to resugar constructor */");
        }
        s.push_str("<init>(");

        let t = to_java::to_java(ctx, instance, indent)?;
        buf.append_buffer(t)?.append(&s);
      } else {
        return Err(DecompError::runtime(format!("Unrecognized invocation of {}", INIT_NAME)));
      }
    }
  }

  let params = append_param_list(ctx, id, indent)?;
  buf.append_buffer(params)?.append(")");
  if pushed_call_chain_group {
    buf.pop_newline_group()?;
  }
  Ok(buf)
}

fn is_var_arg_call(i: &InvocationExprent) -> bool {
  match struct_class(&i.classname) {
    Some(cl) => {
      let mut mt = cl.get_method_by_key(&crate::util::interpreter_util::make_unique_key(&i.name, &i.string_descriptor)).cloned();
      if mt.is_none() {
        if let Some(sctx) = decompiler_context::struct_context() {
          mt = sctx.get_method_recursive(&cl, &i.name, &i.string_descriptor).map(|(_, m)| m);
        }
      }
      match mt {
        Some(m) => m.has_modifier(ACC_VARARGS),
        None => false,
      }
    }
    // a class of the unit that is not loaded (`LOW_MEMORY`: a class of another batch) is no class of
    // the runtime
    None if decompiler_context::get_option(prefs::LOW_MEMORY) && decompiler_context::struct_context().is_some_and(|c| c.is_own_class(&i.classname)) => false,
    // try to check the class on the classpath
    None => classpath_helper::find_method_varargs(&i.classname, &i.name, &i.descriptor).unwrap_or(false),
  }
}

fn method_descriptor(mt: &StructMethod) -> Result<MethodDescriptor> {
  MethodDescriptor::parse(&mt.descriptor)
}

/// `getMatchedDescriptors(varargs, customParamMatcher)`
fn get_matched_descriptors(
  ctx: &mut Ctx,
  i: &InvocationExprent,
  varargs: bool,
  custom: Option<&dyn Fn(&StructMethod, &MethodDescriptor) -> bool>,
) -> Result<Vec<Arc<StructMethod>>> {
  let mut matches: Vec<Arc<StructMethod>> = Vec::new();
  let curr_cls = match ctx.cur.node {
    Some(n) => Some(ctx.node(n)?.class_struct.clone()),
    None => None,
  };
  let cl = match struct_class(&i.classname) {
    Some(c) => c,
    None => return Ok(matches),
  };
  let current_method = cl.get_method_by_key(&crate::util::interpreter_util::make_unique_key(&i.name, &i.string_descriptor)).cloned();

  let mut visited: HashSet<String> = HashSet::new();
  let mut que: std::collections::VecDeque<Arc<StructClass>> = std::collections::VecDeque::new();
  que.push_back(cl.clone());

  let mut param_types: Vec<CodeType> = Vec::with_capacity(i.lst_parameters.len());
  for p in &i.lst_parameters {
    param_types.push(get_expr_type(ctx, *p)?.type_);
  }

  let mut guard = 0usize;
  while let Some(cls) = que.pop_front() {
    guard += 1;
    if guard > 100_000 {
      return Err(DecompError::illegal_state("cyclic class hierarchy"));
    }
    for mt in cls.get_methods().iter() {
      if i.name != mt.name {
        continue;
      }
      let md = method_descriptor(mt)?;
      let matched_params = match custom {
        None => {
          if varargs {
            matches_varargs(&param_types, &md.params, &i.descriptor.params, mt, current_method.as_deref())
          } else {
            matches_plain(&param_types, &md.params, &i.descriptor.params)
          }
        }
        Some(f) => f(mt, &md),
      };
      let accessible = match &curr_cls {
        None => true,
        Some(c) => can_access(c, mt),
      };
      if matched_params && accessible {
        matches.push(mt.clone());
      }
    }

    if Arc::ptr_eq(&cls, &cl) && !matches.is_empty() {
      return Ok(matches);
    }

    visited.insert(cls.qualified_name.clone());
    if let Some(sc) = &cls.super_class {
      if !visited.contains(sc.get_string()) {
        if let Some(tmp) = struct_class(sc.get_string()) {
          que.push_back(tmp);
        }
      }
    }

    for intf in cls.get_interface_names() {
      if !visited.contains(intf) {
        if let Some(tmp) = struct_class(intf) {
          que.push_back(tmp);
        }
      }
    }
  }
  Ok(matches)
}

fn matches_plain(param_types: &[CodeType], left: &[VarType], right: &[VarType]) -> bool {
  if left.len() != right.len() {
    return false;
  }
  for (k, (l, r)) in left.iter().zip(right.iter()).enumerate() {
    let lf = l.type_family;
    let rf = r.type_family;
    if lf != rf && !(lf.is_numeric() && rf.is_numeric()) {
      return false;
    }
    let null_arg = param_types.get(k).map(|t| *t == CodeType::Null).unwrap_or(false);
    if !null_arg && l.array_dim != r.array_dim {
      return false;
    }
  }
  true
}

fn matches_varargs(param_types: &[CodeType], left: &[VarType], right: &[VarType], left_method: &StructMethod, right_method: Option<&StructMethod>) -> bool {
  if left.len() != right.len() {
    return false;
  }
  let n = left.len();
  for (k, (l, r)) in left.iter().zip(right.iter()).enumerate() {
    let lf = l.type_family;
    let rf = r.type_family;
    if lf != rf && !(lf.is_numeric() && rf.is_numeric()) {
      return false;
    }

    let mut left_type = l.clone();
    if left_method.has_modifier(ACC_VARARGS) && k == n - 1 {
      left_type = left_type.decrease_array_dim();
    }
    let mut right_type = r.clone();
    if right_method.map(|m| m.has_modifier(ACC_VARARGS)).unwrap_or(false) && k == n - 1 {
      right_type = right_type.decrease_array_dim();
    }

    let null_arg = param_types.get(k).map(|t| *t == CodeType::Null).unwrap_or(false);
    if !null_arg && left_type.array_dim != right_type.array_dim {
      return false;
    }
  }
  true
}

fn is_varargs_ambiguous(matches: &[Arc<StructMethod>]) -> Result<bool> {
  let varargs: Vec<&Arc<StructMethod>> = matches.iter().filter(|m| m.has_modifier(ACC_VARARGS)).collect();

  // Check for:
  // method(type t)
  // method(type... t) // overload
  for m in matches {
    for va in &varargs {
      if Arc::ptr_eq(m, va) {
        continue;
      }
      let md1 = method_descriptor(m)?;
      let md2 = method_descriptor(va)?;
      if md1.params.len() != md2.params.len() {
        // Should be impossible, but always be sure
        continue;
      }
      if let (Some(l1), Some(l2)) = (md1.params.last(), md2.params.last()) {
        if *l1 == l2.decrease_array_dim() {
          return Ok(true);
        }
      }
    }
  }
  Ok(false)
}

/// The expression type of a parameter, peeking through non-casting casts.
fn peeked_param_type(ctx: &Ctx, i: &InvocationExprent, k: usize) -> Result<VarType> {
  let mut exp = *i.lst_parameters.get(k).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", k)))?;
  // Peek through non-casting types
  if let Some(f) = ctx.e(exp)?.as_function() {
    if !f.needs_cast {
      exp = f.operand(0)?;
    }
  }
  get_expr_type(ctx, exp)
}

/// `getAmbiguousParameters(matches)`
fn get_ambiguous_parameters(ctx: &mut Ctx, i: &InvocationExprent, matches: &[Arc<StructMethod>]) -> Result<Vec<bool>> {
  let n = i.lst_parameters.len().max(i.descriptor.params.len());
  let empty = vec![false; n];
  let cl = match struct_class(&i.classname) {
    Some(c) => c,
    None => return Ok(empty),
  };
  if matches.len() == 1 {
    return Ok(empty);
  }

  // treat signature polymorphic methods as always ambiguous
  // even if we have the classes available and think they are accepting Object...
  if expr_util::are_parameters_polymorphic(&i.classname, &i.name) {
    let mut missed = vec![false; n];
    for slot in missed.iter_mut().take(i.lst_parameters.len()) {
      *slot = true;
    }
    return Ok(missed);
  }

  let current_method = cl.get_method_by_key(&crate::util::interpreter_util::make_unique_key(&i.name, &i.string_descriptor)).cloned();

  let mut possible: Vec<Arc<StructMethod>> = Vec::new();
  let mut exacts: Vec<Arc<StructMethod>> = Vec::new();

  let mut ambiguous = vec![false; n];
  for mt in matches {
    let md = method_descriptor(mt)?;

    let mut exact = true;
    for (k, mp) in md.params.iter().enumerate() {
      let t = peeked_param_type(ctx, i, k)?;
      exact &= *mp == t || t.type_ == CodeType::Null;

      if mp.higher_cross_family_than(&t, true) && !possible.iter().any(|p| Arc::ptr_eq(p, mt)) {
        possible.push(mt.clone());
      }
    }

    if exact && !exacts.iter().any(|p| Arc::ptr_eq(p, mt)) {
      // What method would we call if we were unambiguous?
      exacts.push(mt.clone());
    }
  }

  if possible.len() == 1 {
    return Ok(empty);
  }

  match exacts.as_slice() {
    [] => return Ok(empty),
    [exact] => {
      // Exact method is our own? No need to check ambiguity, we have our match!
      if let Some(cm) = &current_method {
        if Arc::ptr_eq(exact, cm) {
          return Ok(empty);
        }
      }
    }
    _ => {}
  }

  // Now check for ambiguity
  let md = match &current_method {
    None => MethodDescriptor::parse(&i.string_descriptor)?,
    Some(cm) => method_descriptor(cm)?,
  };
  for p in &possible {
    let pmd = method_descriptor(p)?;
    for (k, mp) in md.params.iter().enumerate() {
      let t = peeked_param_type(ctx, i, k)?;
      let pp = pmd.params.get(k).ok_or_else(|| DecompError::index("parameter index"))?;
      // Only consider non-equivalent types
      if mp != pp {
        // If our desired method is higher in the lattice than
        let amb = mp.higher_cross_family_than(pp, false) || t == *pp || t.type_ == CodeType::Null;
        if amb {
          if let Some(slot) = ambiguous.get_mut(k) {
            *slot = true;
          }
        }
      }
    }
  }
  Ok(ambiguous)
}

/// `appendParamList(indent)`
pub fn append_param_list(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let i = inv(ctx, id)?;
  let mut mask: Option<Vec<Option<VarVersionPair>>> = None;
  let mut is_enum = false;
  if i.functype == InvFuncType::Init {
    if let Some(new_node) = ctx.class_node(&i.classname) {
      mask = expr_util::get_synthetic_parameters_mask(ctx, new_node, &i.string_descriptor, i.lst_parameters.len())?;
      is_enum = ctx.node(new_node)?.class_struct.has_modifier(ACC_ENUM) && decompiler_context::get_option(prefs::DECOMPILE_ENUM);
    }
  }
  let curr_cls = match ctx.cur.node {
    Some(n) => Some(ctx.node(n)?.class_struct.clone()),
    None => None,
  };
  let matches = get_matched_descriptors(ctx, &i, false, None)?;
  let ambiguous_vararg = is_varargs_ambiguous(&get_matched_descriptors(ctx, &i, true, None)?)?;
  let set_ambiguous_parameters = get_ambiguous_parameters(ctx, &i, &matches)?;

  // omit 'new Type[] {}' for the last parameter of a vararg method call
  if i.lst_parameters.len() == i.descriptor.params.len() && !i.lst_parameters.is_empty() && is_var_arg_call(&i) {
    let last_param = *i.lst_parameters.last().ok_or_else(|| DecompError::index("parameter"))?;
    if let Some(last_new) = ctx.e(last_param)?.as_new().cloned() {
      if get_expr_type(ctx, last_param)?.array_dim >= 1 && (!ambiguous_vararg || last_new.lst_array_elements.len() != 1) {
        if let Some(n) = ctx.em(last_param)?.as_new_mut() {
          n.is_var_arg_param = true;
        }
      }
    }
  }

  let start = if is_enum { 2 } else { 0 };
  let mut parameters: Vec<ExprId> = i.lst_parameters.clone();
  let mut types: Vec<VarType> = i.descriptor.params.to_vec();
  for k in start..parameters.len() {
    let par = *parameters.get(k).ok_or_else(|| DecompError::index("parameter"))?;
    let pinv = match ctx.e(par)?.as_invocation() {
      Some(p) => p.clone(),
      None => continue,
    };
    // "unbox" invocation parameters, e.g. 'byteSet.add((byte)123)' or 'new ShortContainer((short)813)'
    //However, we must make sure we don't accidentally make the call ambiguous.
    //An example being List<Integer>, remove(Integer.valueOf(1)) and remove(1) are different functions
    if helpers::is_boxing_call(ctx, par)? {
      let value = pinv.param(0)?;
      let mut vt0 = get_expr_type(ctx, value)?; //Infer?
      //Unboxing in this case is lossy, so we need to explicitly set the type
      if vt0.type_family == TypeFamily::Integer {
        vt0 = match pinv.classname.as_str() {
          "java/lang/Short" => VARTYPE_SHORT,
          "java/lang/Byte" => VARTYPE_BYTE,
          "java/lang/Integer" => VARTYPE_INT,
          _ => VARTYPE_CHAR,
        };
      }
      if let Some(slot) = types.get_mut(k) {
        *slot = vt0;
      }

      let mut count = 0usize;
      if struct_class(&i.classname).is_some() {
        let desc_params = i.descriptor.params.clone();
        let types_now = types.clone();
        let matcher = move |_mt: &StructMethod, md: &MethodDescriptor| -> bool {
          if md.params.len() != desc_params.len() {
            return false;
          }
          for x in 0..md.params.len() {
            let (mp, dp, tp) = match (md.params.get(x), desc_params.get(x), types_now.get(x)) {
              (Some(a), Some(b), Some(c)) => (a, b, c),
              _ => return false,
            };
            if mp.type_family != dp.type_family && mp.type_family != tp.type_family {
              return false;
            }
            if mp.array_dim != dp.array_dim && mp.array_dim != tp.array_dim {
              return false;
            }
          }
          true
        };
        count = get_matched_descriptors(ctx, &i, false, Some(&matcher))?.len();
      }

      if count != matches.len() {
        //We become more ambiguous? Lets keep the explicit boxing
        if let (Some(slot), Some(d)) = (types.get_mut(k), i.descriptor.params.get(k)) {
          *slot = d.clone();
        }
        if let Some(pm) = ctx.em(par)?.as_invocation_mut() {
          pm.boxing.force_boxing = true;
        }
      } else {
        //Keep the bytecode for matching/debug
        let pbc = ctx.e(par)?.bytecode.clone();
        ctx.em(value)?.add_bytecode_offsets(pbc.as_ref());
        if let Some(slot) = parameters.get_mut(k) {
          *slot = value;
        }
      }
    }
    // We also need to care about when things are intentionally unboxed to call a different overloaded method,
    //and skipping unboxing causes us to call ourselves.
    //  int compare(Integer a, Integer b) { return this.compare(a.intValue(), b.intValue()); }
    //  int compare(int a, int b) { return a - b; }
    //  Allowing the first function to unbox would cause infinite recursion
    // Right now it just do a quick check, but a proper check would be to do compiler like inference of argument
    // types, and check unboxing as needed. Currently it causes some false forces
    else if helpers::is_unboxing_call(ctx, par)? && !pinv.boxing.force_unboxing {
      if let Some(st_class) = struct_class(&i.classname) {
        for mt in st_class.get_methods().iter() {
          let accessible = match &curr_cls {
            None => true,
            Some(c) => can_access(c, mt),
          };
          if i.name == mt.name && accessible && i.string_descriptor != mt.descriptor {
            let md = method_descriptor(mt)?;
            if md.params.len() == i.descriptor.params.len() {
              if let Some(mp) = md.params.get(k) {
                if mp.type_ == CodeType::Object {
                  let pi = pinv.instance.ok_or_else(|| DecompError::null("unboxing call without instance"))?;
                  let pit = get_expr_type(ctx, pi)?;
                  if instance_of(pit.val(), mp.val()) {
                    if let Some(pm) = ctx.em(par)?.as_invocation_mut() {
                      pm.boxing.force_unboxing = true;
                    }
                    break;
                  }
                }
              }
            }
          }
        }
      }
    }
  }

  // the `desc` field: only set once the method has been looked up (e.g. by `getInferredExprType`)
  let desc_known = ctx.e(id)?.as_invocation().map(|x| x.desc.is_some()).unwrap_or(false);
  if !desc_known {
    // FIXME: this is a hack, must remove
    get_inferred_expr_type(ctx, id, None)?;

    let gm_empty = ctx.e(id)?.as_invocation().map(|x| x.generics_map.is_empty()).unwrap_or(true);
    if gm_empty && i.functype != InvFuncType::Init {
      if let Some(instance) = i.instance {
        let inst_type = inferred_of(ctx, instance, None)?;
        if inst_type.is_generic() && inst_type.type_ != CodeType::GenVar {
          if let Some(cls) = struct_class(inst_type.val()) {
            if let Some(cs) = &cls.signature() {
              let mut gm = ctx.e(id)?.as_invocation().map(|x| x.generics_map.clone()).unwrap_or_default();
              map_gen_vars_to(&cs.generic_type, &inst_type, &mut gm);
              if let Some(im) = ctx.em(id)?.as_invocation_mut() {
                im.generics_map = gm;
              }
            }
          }
        }
      }
    }
  }
  let desc = ctx.e(id)?.as_invocation().and_then(|x| x.desc.as_ref().map(|(_, m)| m.clone()));
  if let Some(d) = &desc {
    if let Some(dsig) = &d.signature() {
      let mut hierarchy_map: RemapMap = HashMap::new();
      if i.classname != d.class_qualified_name {
        if let Some(mth_cls) = struct_class(&i.classname) {
          let hierarchy = mth_cls.get_all_generics()?;
          if let Some(h) = hierarchy.get(d.class_qualified_name.as_str()) {
            hierarchy_map = inferred::to_remap_map(h);
          }
        }
      }

      let named_gens: HashSet<VarType> = get_named_generics(ctx)?.keys().cloned().collect();
      let gm = ctx.e(id)?.as_invocation().map(|x| x.generics_map.clone()).unwrap_or_default();
      let mut y = 0usize;
      for x in start..types.len() {
        let masked = match &mask {
          None => false,
          Some(m) => m.get(x).ok_or_else(|| DecompError::index("synthetic parameter mask index"))?.is_some(),
        };
        if masked {
          continue;
        }
        if dsig.parameter_types.len() <= y {
          continue;
        }
        let pt = dsig.parameter_types.get(y).ok_or_else(|| DecompError::index("parameter type"))?;
        y += 1;
        let t = pt.remap(&hierarchy_map).and_then(|t| t.remap(&gm));
        if let Some(t) = t {
          if !(t.is_generic() && has_unknown_generic_type(&t, &named_gens)) {
            if let Some(slot) = types.get_mut(x) {
              *slot = t;
            }
          }
        }
      }
    }
  }

  let mut buf = TextBuffer::new();

  let mut first_parameter = true;
  if !i.lst_parameters.is_empty() {
    buf.push_newline_group(indent, 1);
    buf.append_possible_newline();
    buf.push_newline_group(indent, 0);
  }

  for k in start..i.lst_parameters.len() {
    let masked = match &mask {
      None => false,
      Some(m) => m.get(k).ok_or_else(|| DecompError::index("synthetic parameter mask index"))?.is_some(),
    };
    if masked {
      continue;
    }
    let mut buff = TextBuffer::new();
    let ambiguous = set_ambiguous_parameters.get(k).copied().unwrap_or(false);

    let lp = *i.lst_parameters.get(k).ok_or_else(|| DecompError::index("parameter"))?;
    if k == parameters.len() - 1 && get_expr_type(ctx, lp)?.is_constant(&VARTYPE_NULL) {
      let dp = i.descriptor.params.get(k).ok_or_else(|| DecompError::index("descriptor parameter"))?;
      if probably_synthetic_parameter(ctx, dp.val()) {
        // skip last parameter of synthetic constructor call
        break;
      }
    }

    // 'byte' and 'short' literals need an explicit narrowing type cast when used as a parameter
    let tk = types.get(k).cloned().ok_or_else(|| DecompError::index("parameter type"))?;
    expr_output::get_casted_exprent(
      ctx,
      lp,
      &tk,
      &mut buff,
      indent,
      if ambiguous { NullCastType::Cast } else { NullCastType::DontCastAtAll },
      ambiguous,
      true,
      true,
    )?;

    // the last "new Object[0]" in the vararg call is not printed
    if buff.length() > 0 {
      if !first_parameter {
        buf.append(",").append_possible_newline_str(" ");
      }
      buf.append_buffer(buff)?;
    }

    first_parameter = false;
  }

  if !i.lst_parameters.is_empty() {
    buf.pop_newline_group()?;
    buf.append_possible_newline_alt("", true);
    buf.pop_newline_group()?;
  }
  Ok(buf)
}

/// `NewExprent.probablySyntheticParameter(className)`
pub fn probably_synthetic_parameter(ctx: &Ctx, class_name: &str) -> bool {
  match ctx.class_node(class_name) {
    Some(n) => ctx.node(n).map(|nd| nd.type_ == NodeType::Anonymous).unwrap_or(false),
    None => false,
  }
}

