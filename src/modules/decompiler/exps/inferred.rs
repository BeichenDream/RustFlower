//! `Exprent.getInferredExprType(upperBound)` for all expression kinds, and the generic helpers
//! of the `Exprent` base class.

use foldhash::{HashMap, HashMapExt};
use std::sync::Arc;

use crate::code::code_constants::INIT_NAME;
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context::{self, instance_of};
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{helpers, var, ExitType, ExprKind, FunctionType, NewExprent};
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::var_type::{
  self as vt, dummy_var, equals_exact, get_all_generic_vars, has_unknown_generic_type, is_type_unfinished, map_gen_vars_to, same_object, CodeType, GenMap,
  VarType, VARTYPE_NULL, VARTYPE_OBJECT, VARTYPE_VOID, WILDCARD_NO,
};
use crate::structs::struct_class::StructClass;
use crate::util::depth;
use crate::util::java_hash::JavaHashMap;

/// Map type used by `remap`.
pub type RemapMap = HashMap<VarType, Option<VarType>>;

/// A hierarchy map (`Map<VarType, VarType>`) as a remap map.
pub fn to_remap_map(m: &JavaHashMap<VarType, VarType>) -> RemapMap {
  m.iter().map(|(k, v)| (k.clone(), Some(v.clone()))).collect()
}

/// `GenericType.parse("T" + name + ";")`
pub fn gen_var(name: &str) -> Result<VarType> {
  vt::parse(&format!("T{};", name))
}

/// `Exprent.getNamedGenerics()`
pub fn get_named_generics(ctx: &Ctx) -> Result<HashMap<VarType, Vec<VarType>>> {
  let mut ret: HashMap<VarType, Vec<VarType>> = HashMap::new();
  let mut class_ = ctx.cur.node;
  let mut method = ctx.cur.method;

  let mut guard = 0usize;
  loop {
    if let Some(c) = class_ {
      if let Some(cls) = &ctx.node(c)?.class_struct.signature() {
        for (x, p) in cls.fparameters.iter().enumerate() {
          ret.insert(gen_var(p)?, cls.fbounds.get(x).cloned().unwrap_or_default());
        }
      }
    }

    if let Some(m) = method {
      if let Some(mtd) = &ctx.method(m)?.method_struct.signature() {
        for (x, p) in mtd.type_parameters.iter().enumerate() {
          ret.insert(gen_var(p)?, mtd.type_parameter_bounds.get(x).cloned().unwrap_or_default());
        }
      }
    }

    let c = match class_ {
      Some(c) => c,
      None => break,
    };
    let parent = match ctx.node(c)?.parent {
      Some(p) => p,
      None => break,
    };
    let pw = match ctx.node_wrapper(parent)? {
      Some(w) => w,
      None => break,
    };
    method = match &ctx.node(c)?.enclosing_method {
      None => None,
      Some(key) => ctx.wrapper(pw)?.get_method_wrapper_by_key(key),
    };
    class_ = Some(parent);
    guard += 1;
    if guard > ctx.nodes.len() + 1 {
      return Err(DecompError::illegal_state("cyclic class nodes"));
    }
  }
  Ok(ret)
}

/// `Exprent.gatherGenerics(upperBound, ret, genericsMap)`: `List<T>` -> `List<String>`
pub fn gather_generics<M: GenMap + ?Sized>(upper_bound: Option<&VarType>, ret: &VarType, generics_map: &mut M) {
  if let Some(ub) = upper_bound {
    if ub.is_generic() && ret.is_generic() && ub.array_dim == ret.array_dim && ub.arguments().len() == ret.arguments().len() {
      map_gen_vars_to(ret, ub, generics_map);
    }
  }
}

/// `Exprent.getGenericArgs(fparams, genericsMap, genericArgs)`
pub fn get_generic_args<M: GenMap + ?Sized>(fparams: &[String], generics_map: &M, generic_args: &mut Vec<VarType>) -> Result<()> {
  for t in fparams {
    let arg = generics_map.gm_get(&gen_var(t)?).cloned().flatten();
    match arg {
      Some(a) if !(a.is_generic() && a.wildcard() != WILDCARD_NO) => generic_args.push(a),
      _ => {
        generic_args.clear();
        break;
      }
    }
  }
  Ok(())
}

/// `getInferredExprType(upperBound)`
pub fn get_inferred_expr_type(ctx: &mut Ctx, id: ExprId, upper_bound: Option<&VarType>) -> Result<VarType> {
  let _g = depth::guard()?;
  // dispatch on the kind without copying the expression
  enum Kind {
    Array(ExprId, VarType),
    Assignment(ExprId),
    Field,
    Function,
    Invocation,
    New,
    Var,
    Other,
  }
  let kind = match &ctx.e(id)?.kind {
    ExprKind::Array(a) => Kind::Array(a.array, a.hard_type.clone()),
    ExprKind::Assignment(a) => Kind::Assignment(a.left),
    ExprKind::Field(_) => Kind::Field,
    ExprKind::Function(_) => Kind::Function,
    ExprKind::Invocation(_) => Kind::Invocation,
    ExprKind::New(_) => Kind::New,
    ExprKind::Var(_) => Kind::Var,
    _ => Kind::Other,
  };
  match kind {
    Kind::Array(array, hard_type) => {
      let expr_type = get_inferred_expr_type(ctx, array, upper_bound)?;
      if expr_type == VARTYPE_NULL {
        Ok(hard_type)
      } else {
        Ok(expr_type.decrease_array_dim())
      }
    }
    Kind::Assignment(left) => get_inferred_expr_type(ctx, left, upper_bound),
    Kind::Field => field_inferred(ctx, id),
    Kind::Function => function_inferred(ctx, id, upper_bound),
    Kind::Invocation => crate::modules::decompiler::exps::invocation_java::get_inferred_expr_type(ctx, id, upper_bound),
    Kind::New => new_inferred(ctx, id, upper_bound),
    Kind::Var => var::get_inferred_expr_type(ctx, id),
    Kind::Other => get_expr_type(ctx, id),
  }
}

fn struct_class(name: &str) -> Option<Arc<StructClass>> {
  decompiler_context::struct_context().and_then(|c| c.get_class(name))
}

/// `FieldExprent.getInferredExprType(upperBound)`
fn field_inferred(ctx: &mut Ctx, id: ExprId) -> Result<VarType> {
  let f = ctx.e(id)?.as_field().cloned().ok_or_else(|| DecompError::class_cast("not a FieldExprent"))?;
  let mut cl = struct_class(&f.classname);
  let types = match &cl {
    None => Arc::new(HashMap::new()),
    Some(c) => c.get_all_generics()?,
  };

  let mut ft = None;
  let mut guard = 0usize;
  while let Some(c) = cl.clone() {
    ft = c.get_field(&f.name, &f.descriptor.descriptor_string).cloned();
    if ft.is_some() {
      break;
    }
    cl = c.super_class.as_ref().and_then(|s| struct_class(s.get_string()));
    guard += 1;
    if guard > 100_000 {
      return Err(DecompError::illegal_state("cyclic class hierarchy"));
    }
  }

  let (ft, c) = match (ft, cl) {
    (Some(ft), Some(c)) => (ft, c),
    _ => return Ok(f.descriptor.type_),
  };
  let mut signature: crate::structs::gen::generics::GenericFieldDescriptor = match ft.signature() {
    Some(s) => (*s).clone(),
    None => return Ok(f.descriptor.type_),
  };
  signature.verify_type(c.signature().as_deref(), &f.descriptor.type_);
  // the repair is visible to all readers of the field signature
  ft.set_signature(Some(signature.clone()));
  let empty = JavaHashMap::new();
  let hmap = to_remap_map(types.get(&c.qualified_name).unwrap_or(&empty));
  let mut ret = signature.type_.remap(&hmap);
  if let (Some(instance), Some(_)) = (f.instance, &c.signature()) {
    let inst_type = get_inferred_expr_type(ctx, instance, None)?;
    if inst_type.is_generic() && inst_type.type_ != CodeType::GenVar {
      if let Some(icl) = struct_class(inst_type.val()) {
        if let Some(isig) = &icl.signature() {
          let mut temp_map: RemapMap = HashMap::new();
          map_gen_vars_to(&isig.generic_type, &inst_type, &mut temp_map);
          let r = ret.clone().ok_or_else(|| DecompError::null("remapped field type is null"))?;
          ret = match r.remap(&temp_map) {
            Some(n) => Some(n),
            None => Some(f.descriptor.type_.clone()),
          };
        }
      }
    }
  }
  ret.ok_or_else(|| DecompError::null("inferred field type is null"))
}

/// `FunctionExprent.areGenericTypesSame(right, upperBound)`
fn are_generic_types_same(right: &VarType, upper_bound: &VarType) -> bool {
  if !(right.is_generic_instance() && upper_bound.is_generic_instance()) {
    // Prevent this from accidentally always casting
    return true;
  }
  let ra = right.arguments();
  let ua = upper_bound.arguments();
  // Different argument counts, can't be the same!
  if ra.len() != ua.len() {
    return false;
  }
  for (upper, r) in ua.iter().zip(ra.iter()) {
    // Trying to cast Obj<?> to Obj<T>, which is an unchecked cast- needs to be explicit
    if upper.is_some() && r.is_none() {
      return false;
    }
  }
  true
}

fn set_needs_cast(ctx: &mut Ctx, id: ExprId, value: bool) -> Result<()> {
  if let Some(f) = ctx.em(id)?.as_function_mut() {
    f.needs_cast = value;
  }
  Ok(())
}

/// `FunctionExprent.getInferredExprType(upperBound)`
fn function_inferred(ctx: &mut Ctx, id: ExprId, upper_bound: Option<&VarType>) -> Result<VarType> {
  let f = ctx.e(id)?.as_function().cloned().ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))?;
  match f.func_type {
    FunctionType::Cast => {
      set_needs_cast(ctx, id, true)?;
      let mut right = get_inferred_expr_type(ctx, f.operand(0)?, upper_bound)?;
      let mut cast = Vec::new();
      for op in f.lst_operands.iter().skip(1) {
        cast.push(get_expr_type(ctx, *op)?);
      }

      match upper_bound {
        Some(ub0) if ub0.is_generic() || right.is_generic() => {
          let names = get_named_generics(ctx)?;
          let mut array_dim = 0;
          let mut ub = ub0.clone();

          if ub.array_dim == right.array_dim && ub.array_dim > 0 {
            array_dim = ub.array_dim;
            ub = ub.resize_array_dim(0);
            right = right.resize_array_dim(0);
          }

          let types = names.get(&right).or_else(|| names.get(&ub));

          let needs_cast = match types {
            Some(types) => !cast.iter().all(|cast_type| types.iter().any(|t| instance_of(t.val(), cast_type.val()))),
            None => right.type_ == CodeType::Null || !instance_of(right.val(), ub.val()) || !are_generic_types_same(&right, &ub),
          };
          set_needs_cast(ctx, id, needs_cast)?;

          if !needs_cast {
            if array_dim > 0 {
              right = right.resize_array_dim(array_dim);
            }
            return Ok(right);
          }
        }
        _ => {
          //TODO: Capture generics to make cast better?
          let needs_cast = right.type_ == CodeType::Null
            || cast.iter().any(|ct| !instance_of(right.val(), ct.val()))
            || cast.iter().any(|ct| right.array_dim != ct.array_dim);
          set_needs_cast(ctx, id, needs_cast)?;
        }
      }
      get_expr_type(ctx, id)
    }
    FunctionType::Ternary => {
      let type1 = get_inferred_expr_type(ctx, f.operand(1)?, upper_bound)?;
      let type2 = get_inferred_expr_type(ctx, f.operand(2)?, upper_bound)?;

      if type1.type_ == CodeType::Null {
        return Ok(type2);
      } else if type2.type_ == CodeType::Null {
        return Ok(type1);
      }

      let mut union = VarType::join(&type1, &type2);
      if let Some(u) = &union {
        if ctx.e(f.operand(1)?)?.is_const()
          && ctx.e(f.operand(2)?)?.is_const()
          && u.type_ != CodeType::Boolean
          && vt::VARTYPE_INT.higher_equal_in_lattice_than(u)
        {
          union = Some(vt::VARTYPE_INT);
        }
      }
      match union {
        Some(u) => Ok(u),
        None => get_expr_type(ctx, id),
      }
    }
    FunctionType::Instanceof => {
      for oper in &f.lst_operands {
        get_inferred_expr_type(ctx, *oper, None)?;
      }
      get_expr_type(ctx, id)
    }
    _ => {
      // All operands should be informed about the upper bound here
      for oper in &f.lst_operands {
        get_inferred_expr_type(ctx, *oper, upper_bound)?;
      }
      get_expr_type(ctx, id)
    }
  }
}

fn set_generic_args(ctx: &mut Ctx, id: ExprId, args: Vec<VarType>) -> Result<()> {
  if let Some(n) = ctx.em(id)?.as_new_mut() {
    n.generic_args = args;
  }
  Ok(())
}

/// `NewExprent.getInferredExprType(upperBound)`
fn new_inferred(ctx: &mut Ctx, id: ExprId, upper_bound: Option<&VarType>) -> Result<VarType> {
  set_generic_args(ctx, id, Vec::new())?;
  let n = ctx.e(id)?.as_new().cloned().ok_or_else(|| DecompError::class_cast("not a NewExprent"))?;

  if !n.lambda && n.new_type.type_ == CodeType::Object {
    let node = struct_class(n.new_type.val());

    match node.as_ref().and_then(|c| c.signature()) {
      Some(sig) => {
        if n.anonymous {
          if sig.superclass.as_ref() == Some(&VARTYPE_OBJECT) && !sig.superinterfaces.is_empty() {
            return sig.superinterfaces.first().cloned().ok_or_else(|| DecompError::index("superinterface"));
          }
          return sig.superclass.clone().ok_or_else(|| DecompError::null("anonymous class without superclass signature"));
        } else if n.new_type.array_dim == 0 && !sig.fparameters.is_empty() {
          match n.constructor {
            Some(c) => {
              let ret = get_inferred_expr_type(ctx, c, upper_bound)?;
              return if ret.type_ != CodeType::Void { Ok(ret) } else { get_expr_type(ctx, id) };
            }
            None => {
              let mut generics_map: RemapMap = HashMap::new();
              gather_generics(upper_bound, &sig.generic_type, &mut generics_map);
              let mut args = Vec::new();
              get_generic_args(&sig.fparameters, &generics_map, &mut args)?;
              set_generic_args(ctx, id, args)?;
              let new = sig.generic_type.remap(&generics_map);
              match new {
                Some(nt) if !same_object(&sig.generic_type, &nt) => return Ok(nt),
                None => return Err(DecompError::null("remapped generic type is null")),
                _ => {}
              }
            }
          }
        }
      }
      None => {
        if n.new_type.array_dim > 0 && !n.lst_array_elements.is_empty() && n.new_type.val() == VARTYPE_OBJECT.val() {
          let first_el = *n.lst_array_elements.first().ok_or_else(|| DecompError::index("array element"))?;
          let first = get_inferred_expr_type(ctx, first_el, None)?;
          if first.type_ == CodeType::GenVar {
            let mut matches = true;
            for el in n.lst_array_elements.iter().skip(1) {
              let t = get_inferred_expr_type(ctx, *el, None)?;
              if t != first {
                matches = false;
                break;
              }
            }
            if matches {
              return Ok(first.resize_array_dim(n.new_type.array_dim));
            }
          }
        }
      }
    }
  }

  if n.lambda {
    if let Some(r) = lambda_inferred(ctx, id, &n, upper_bound)? {
      return Ok(r);
    }
  }

  get_expr_type(ctx, id)
}

fn lambda_inferred(ctx: &mut Ctx, id: ExprId, n: &NewExprent, upper_bound: Option<&VarType>) -> Result<Option<VarType>> {
  let node = match ctx.class_node(n.new_type.val()) {
    Some(nd) => nd,
    None => return Ok(None),
  };
  let class_type = ctx.node(node)?.anonymous_class_type.clone().ok_or_else(|| DecompError::null("anonymous class type not set"))?;
  let li = ctx.node(node)?.lambda()?.clone();
  let cls = struct_class(class_type.val());
  let desc = MethodDescriptor::parse(&li.method_descriptor)?;
  let method_cls = struct_class(&li.content_class_name);

  let (cls, cls_sig, method_cls) = match (cls, method_cls) {
    (Some(c), Some(m)) if c.signature().is_some() => {
      let s = c.signature().clone().ok_or_else(|| DecompError::null("signature"))?;
      (c, s, m)
    }
    _ => {
      if let Some(nm) = ctx.em(id)?.as_new_mut() {
        nm.inferred_lambda_type = Some(class_type);
      }
      return Ok(None);
    }
  };

  let ref_method = cls.get_method_by_key(&helpers::lambda_method_key(ctx, id)?).cloned();
  let method = method_cls.get_method(&li.content_method_name, &li.content_method_descriptor).cloned();
  let (method, ref_method, ref_sig) = match (method, ref_method) {
    (Some(m), Some(r)) if r.signature().is_some() => {
      let s = r.signature().clone().ok_or_else(|| DecompError::null("signature"))?;
      (m, r, s)
    }
    _ => return Ok(None),
  };
  let _ = ref_method;

  let ret = cls_sig.generic_type.clone();

  let mut generics_map: RemapMap = HashMap::new();
  let named = get_named_generics(ctx)?;

  gather_generics(upper_bound, &ret, &mut generics_map);

  let mut instance_map: RemapMap = HashMap::new();
  if n.method_reference {
    if let Some(msig) = &method_cls.signature() {
      // the first argument must exist
      ret.arguments().first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
      let ctor = n.constructor.ok_or_else(|| DecompError::null("lambda without constructor"))?;
      let ctor_instance = ctx.e(ctor)?.as_invocation().and_then(|i| i.instance);
      match ctor_instance {
        Some(inst) => {
          let instance_type = get_inferred_expr_type(ctx, inst, None)?;
          if instance_type.is_generic() {
            map_gen_vars_to(&msig.generic_type, &instance_type, &mut instance_map);
          }
        }
        None => {
          if let Some(ms) = &method.signature() {
            for (i, mtype) in ms.parameter_types.iter().enumerate() {
              let rtype = ref_sig.parameter_types.get(i).ok_or_else(|| DecompError::index("parameter index"))?;
              if mtype.type_ == CodeType::GenVar && rtype.type_ == CodeType::GenVar {
                if let Some(v) = generics_map.get(rtype).cloned() {
                  instance_map.insert(mtype.clone(), v);
                }
              }
            }
          }
        }
      }
    }
  }

  // generated lambda methods have no generic info, so only map to generic var parameters
  let types: Vec<VarType> = match &method.signature() {
    Some(ms) => ms.parameter_types.clone(),
    None => desc.params.to_vec(),
  };
  for (i, t) in types.iter().enumerate() {
    let parameter_types = &ref_sig.parameter_types;
    if let Some(pt) = parameter_types.get(i) {
      if pt.type_ == CodeType::GenVar && !generics_map.contains_key(pt) {
        let mut real_type = t.clone();
        if let Some(tc) = struct_class(real_type.val()) {
          if let Some(ts) = &tc.signature() {
            if real_type != ts.generic_type {
              real_type = ts.generic_type.resize_array_dim(real_type.array_dim);
            }
          }
        }
        generics_map.insert(pt.clone(), Some(real_type));
      }
    }
  }

  if ref_sig.return_type.type_ == CodeType::GenVar {
    let key = ref_sig.return_type.clone();
    if method.name == INIT_NAME {
      match &method_cls.signature() {
        Some(ms) => {
          generics_map.insert(key, Some(ms.generic_type.clone()));
        }
        None => {
          generics_map.insert(key, Some(vt::parse(&format!("L{};", method_cls.qualified_name))?));
        }
      }
    } else if method.signature().is_some() || desc.ret != VARTYPE_OBJECT {
      let current = generics_map.get(&key).cloned().flatten();
      let mut return_type = match &method.signature() {
        Some(ms) => ms.return_type.remap(&instance_map),
        None => Some(desc.ret.clone()),
      };
      let ret_cls = return_type.as_ref().and_then(|r| struct_class(r.val()));

      if !n.method_reference {
        if let (Some(rc), Some(rt)) = (&ret_cls, &return_type) {
          if let Some(rs) = &rc.signature() {
            if !equals_exact(&rs.generic_type, rt) {
              let ret_ub = match &current {
                Some(c) if c == rt => c.clone(),
                _ => rt.clone(),
              };
              if let Some(real_type) = get_lambda_return_type(ctx, node, &ref_sig, &ret_ub, &generics_map)? {
                return_type = Some(real_type);
              }
            }
          }
        }
      }

      let add = match (&current, &return_type) {
        (None, _) | (_, None) => true,
        (Some(c), Some(rt)) => {
          rt.is_generic() || (generics_map.get(&key).cloned().flatten().as_ref() != Some(rt) && (c.type_ != CodeType::GenVar || !named.contains_key(c)))
        }
      };
      if add {
        let prior = generics_map.get(&key).cloned().flatten();
        let mut add_to_map = true;
        if let Some(p) = &prior {
          if p.is_generic() && !is_type_unfinished(p) {
            let rt = return_type.as_ref().ok_or_else(|| DecompError::null("lambda return type is null"))?;
            if instance_of(rt.val(), p.val()) {
              add_to_map = false;
            }
          }
        }
        if add_to_map {
          generics_map.insert(key, return_type);
        }
      }
    }
  }

  // `putIfAbsent`: a key mapped to `null` (an unbound wildcard) counts as absent
  for from in get_all_generic_vars(&ret) {
    let slot = generics_map.entry(from).or_insert(None);
    if slot.is_none() {
      *slot = Some(dummy_var());
    }
  }

  if !generics_map.is_empty() {
    let new = ret.remap(&generics_map).ok_or_else(|| DecompError::null("remapped lambda type is null"))?;
    if !same_object(&new, &ret) {
      let names: foldhash::HashSet<VarType> = named.keys().cloned().collect();
      if !new.is_generic() || !has_unknown_generic_type(&new, &names) {
        if let Some(nm) = ctx.em(id)?.as_new_mut() {
          nm.inferred_lambda_type = Some(new.clone());
        }
      }
      return Ok(Some(new));
    }
  }
  Ok(None)
}

/// `NewExprent.getLambdaReturnType(node, desc, upperBound, genericsMap)`
fn get_lambda_return_type(
  ctx: &mut Ctx,
  node: crate::ir::NodeId,
  desc: &crate::structs::gen::generics::GenericMethodDescriptor,
  upper_bound: &VarType,
  generics_map: &RemapMap,
) -> Result<Option<VarType>> {
  let wrapper = match ctx.node_wrapper(node)? {
    Some(w) => w,
    None => return Ok(None),
  };
  let li = ctx.node(node)?.lambda()?.clone();
  let mt = match ctx.wrapper(wrapper)?.get_method_wrapper(&li.content_method_name, &li.content_method_descriptor) {
    Some(m) => m,
    None => return Ok(None),
  };
  let root = match ctx.method(mt)?.root {
    Some(r) => r,
    None => return Ok(None),
  };
  let vp = ctx.method(mt)?.varproc;

  let mut param_names: Vec<String> = Vec::new();

  let md_content = MethodDescriptor::parse(&li.content_method_descriptor)?;
  let md_lambda = MethodDescriptor::parse(&li.method_descriptor)?;

  let mut index: i32 = if li.is_content_method_static { 0 } else { 1 };
  let start_index = md_content.params.len() as i64 - md_lambda.params.len() as i64;

  let mut j = 0usize;
  for (i, p) in md_content.params.iter().enumerate() {
    if i as i64 >= start_index {
      let vpp = VarVersionPair::new(index, 0);
      let cur_type = ctx.varproc(vp)?.get_var_type(vpp);
      let pt = desc.parameter_types.get(j).ok_or_else(|| DecompError::index("parameter index"))?;
      j += 1;
      let inf_type = pt.remap(generics_map);

      if let Some(inf) = inf_type {
        if inf != VARTYPE_VOID {
          let cur = cur_type.ok_or_else(|| DecompError::null("parameter type is null"))?;
          if cur != inf || (inf.is_generic() && !equals_exact(&inf, &cur)) {
            if let Some(var_name) = ctx.varproc(vp)?.get_var_name(vpp).cloned() {
              param_names.push(var_name.clone());
              ctx.inferred_lambda_types.insert(var_name, inf);
            }
          }
        }
      }
    }
    index += p.stack_size;
  }

  let dummy_exit = ctx.s(root)?.as_root().map(|r| r.dummy_exit).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;

  let mut result = None;
  for edge in ctx.get_all_predecessor_edges(dummy_exit)? {
    let source = ctx.edge(edge)?.source;
    let last = match &ctx.s(source)?.exprents {
      Some(l) if !l.is_empty() => *l.last().ok_or_else(|| DecompError::index("expression"))?,
      _ => continue,
    };
    let value = match ctx.e(last)?.as_exit() {
      Some(x) if x.exit_type == ExitType::Return => x.value.ok_or_else(|| DecompError::null("return without value"))?,
      _ => continue,
    };
    let real_ret_type = get_inferred_expr_type(ctx, value, Some(upper_bound))?;
    if real_ret_type.is_generic() {
      result = Some(real_ret_type);
      break;
    }
  }

  for name in &param_names {
    ctx.inferred_lambda_types.remove(name);
  }
  Ok(result)
}
