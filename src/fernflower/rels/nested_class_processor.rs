//! Port of `NestedClassProcessor`: links nested, local, anonymous and lambda classes with their
//! enclosing methods (captured variables, synthetic constructor parameters, local class definitions).

use std::collections::VecDeque;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};

use crate::code::code_constants::*;
use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::collectors::counter_container::VAR_COUNTER;
use crate::fernflower::collectors::var_names_collector::VarNamesCollector;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::fernflower::rels::lambda_processor::sort_nested;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, MethodId, NodeId, StatId, WrapperId};
use crate::modules::decompiler::exps::{constructors, ops, var, ExprKind, InvFuncType, VAR_NAMELESS_ENCLOSURE};
use crate::modules::decompiler::flow::direct_graph::{DirectEdgeType, DirectGraph};
use crate::modules::decompiler::record_helper::with_graph;
use crate::modules::decompiler::stats::StatementType;
use crate::modules::decompiler::vars::var_processor::FinalType;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::attr::LocalVariable;
use crate::structs::consts::{ConstValue, PooledConstant};
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::var_type::{CodeType, VarType, VARTYPE_CLASS};
use crate::structs::struct_class::{StructClass, StructField};
use crate::util::depth;
use crate::util::interpreter_util::{make_unique_key, make_unique_key3};
use crate::util::java_hash::JavaHashMap;

/// `new HashSet<>(mapNewNames.values())` minus `method.setOuterVarNames`; the flag tells whether
/// the resulting Java set contains `null`.
fn new_outer_names(ctx: &Ctx, method: MethodId, map_new_names: &HashMap<VarVersionPair, Option<String>>) -> Result<(HashSet<String>, bool)> {
  let m = ctx.method(method)?;
  let names: HashSet<String> = map_new_names.values().flatten().filter(|n| !m.set_outer_var_names.contains(*n)).cloned().collect();
  let has_null = map_new_names.values().any(|v| v.is_none()) && !m.set_outer_var_names_null;
  Ok((names, has_null))
}

fn wrapper_of(ctx: &Ctx, node: NodeId) -> Result<WrapperId> {
  ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("class node without wrapper"))
}

fn method_by_key(ctx: &Ctx, node: NodeId, key: &str) -> Result<Option<MethodId>> {
  let w = wrapper_of(ctx, node)?;
  Ok(ctx.wrapper(w)?.get_method_wrapper_by_key(key))
}

fn next_var(ctx: &mut Ctx, method: MethodId) -> Result<i32> {
  let counter = ctx.method(method)?.counter;
  let c = ctx.counters.get_mut(counter.idx()).ok_or_else(|| DecompError::index("counter container not found"))?;
  Ok(c.get_counter_and_increment(VAR_COUNTER))
}

/// `ClassNode.getAllNested()`
fn get_all_nested(ctx: &Ctx, node: NodeId, out: &mut Vec<NodeId>) -> Result<()> {
  let _g = depth::guard()?;
  let nested = ctx.node(node)?.nested.clone();
  for n in &nested {
    if !out.contains(n) {
      out.push(*n);
    }
  }
  for n in nested {
    get_all_nested(ctx, n, out)?;
  }
  Ok(())
}

/// `ClassNode.getClassNode(qualifiedName)`
fn get_class_node(ctx: &Ctx, node: NodeId, qualified_name: &str) -> Result<Option<NodeId>> {
  for n in &ctx.node(node)?.nested {
    if ctx.node(*n)?.class_struct.qualified_name == qualified_name {
      return Ok(Some(*n));
    }
  }
  Ok(None)
}

/// `NestedClassProcessor.processClass(root, node)`
pub fn process_class(ctx: &mut Ctx, root: NodeId, node: NodeId) -> Result<()> {
  let _g = depth::guard()?;
  // hide synthetic lambda content methods
  let n = ctx.node(node)?.clone();
  if n.type_ == NodeType::Lambda {
    let li = n.lambda()?.clone();
    if !li.is_method_reference {
      if let Some(node_content) = ctx.class_node(&n.class_struct.qualified_name) {
        if let Some(w) = ctx.node_wrapper(node_content)? {
          ctx.wrapper_mut(w)?.hidden_members.insert(li.content_method_key.clone());
        }
      }
    }
  }

  if n.nested.is_empty() {
    return Ok(());
  }

  // lambdas can be direct children and children of other lambdas at the same time,
  // remove those from the set of direct children, so they don't get processed before their parent
  let mut double_nested: Vec<NodeId> = Vec::new();
  for nested in &n.nested {
    get_all_nested(ctx, *nested, &mut double_nested)?;
  }
  ctx.node_mut(node)?.nested.retain(|x| !double_nested.contains(x));

  if n.type_ != NodeType::Lambda {
    compute_local_vars_and_definitions(ctx, node)?;

    // for each local or anonymous class ensure not empty enclosing method
    check_not_found_classes(ctx, root, node)?;
  }

  let mut nameless = 0;
  let mut synthetics = 0;
  for child in ctx.node(node)?.nested.clone() {
    let c = ctx.node(child)?;
    let cl = c.class_struct.clone();
    // ensure not-empty class name
    if (c.type_ == NodeType::Local || c.type_ == NodeType::Member) && c.simple_name.is_none() {
      if (c.access & ACC_SYNTHETIC) != 0 || cl.is_synthetic() {
        synthetics += 1;
        ctx.node_mut(child)?.simple_name = Some(format!("SyntheticClass_{}", synthetics));
      } else {
        let message = format!("Nameless local or member class {}!", cl.qualified_name);
        decompiler_context::log(&message, Severity::Warn);
        nameless += 1;
        ctx.node_mut(child)?.simple_name = Some(format!("NamelessClass_{}", nameless));
      }
    }
  }

  for child in ctx.node(node)?.nested.clone() {
    let c = ctx.node(child)?.clone();
    if c.type_ == NodeType::Lambda {
      set_lambda_vars(ctx, node, child)?;
    } else if c.type_ != NodeType::Member || (c.access & ACC_STATIC) == 0 {
      insert_local_vars(ctx, node, child)?;

      if c.type_ == NodeType::Local {
        if let Some(em) = &c.enclosing_method {
          // e.g. in case of switch-on-enum. FIXME: some proper handling of multiple enclosing classes
          if let Some(enclosing_method_wrapper) = method_by_key(ctx, node, em)? {
            set_local_class_definition(ctx, enclosing_method_wrapper, child)?;
          }
        }
      }
    }
  }

  for child in ctx.node(node)?.nested.clone() {
    process_class(ctx, root, child)?;
  }
  Ok(())
}

fn set_lambda_vars(ctx: &mut Ctx, parent: NodeId, child: NodeId) -> Result<()> {
  let c = ctx.node(child)?.clone();
  let li = c.lambda()?.clone();
  if li.is_method_reference {
    // method reference, no code and no parameters
    return Ok(());
  }

  let method = method_by_key(ctx, parent, &li.content_method_key)?.ok_or_else(|| DecompError::null(format!("lambda method {} not found", li.content_method_key)))?;
  let var_proc = ctx.method(method)?.varproc;
  if ctx.varproc(var_proc)?.nested_processed {
    let pqn = ctx.node(parent)?.class_struct.qualified_name.clone();
    let m = ctx.method(method)?.to_string();
    decompiler_context::log(&format!("{}.{} processed twice", pqn, m), Severity::Warn);
    return Ok(());
  }
  let em = c.enclosing_method.clone().unwrap_or_default();
  let enclosing_method = method_by_key(ctx, parent, &em)?.ok_or_else(|| DecompError::null(format!("enclosing method {} not found", em)))?;

  // Don't process if either methods have decompiled with errors
  if ctx.method(enclosing_method)?.decompile_error.is_some() || ctx.method(method)?.decompile_error.is_some() {
    return Ok(());
  }

  let md_lambda = MethodDescriptor::parse(&li.method_descriptor)?;
  let md_content = MethodDescriptor::parse(&li.content_method_descriptor)?;

  let vars_count = md_content.params.len() as i64 - md_lambda.params.len() as i64;
  let is_static_lambda_content = li.is_content_method_static;

  let pw = wrapper_of(ctx, parent)?;
  let parent_class_name = ctx.wrapper(pw)?.class_struct.qualified_name.clone();
  let lambda_class_name = c.simple_name.clone().ok_or_else(|| DecompError::null("lambda node without name"))?;

  let lambda_class_type = VarType::from_signature_cl(&lambda_class_name, true)?;

  // this pointer
  if !is_static_lambda_content && decompiler_context::get_option(prefs::LAMBDA_TO_ANONYMOUS_CLASS) {
    let psn = ctx.node(parent)?.simple_name.clone().unwrap_or_else(|| "null".to_string());
    let vp = ctx.varproc_mut(var_proc)?;
    vp.this_vars.insert(VarVersionPair::new(0, 0), parent_class_name.clone());
    vp.set_var_name(VarVersionPair::new(0, 0), &format!("{}.this", psn));
  }

  // collect all previously used names, excluding "this"
  let enclosing_var_proc = ctx.method(enclosing_method)?.varproc;
  // (the Java set may contain `null`, tracked by `used_before_null`)
  let (mut used_before, used_before_null) = {
    let evp = ctx.varproc(enclosing_var_proc)?;
    let mut s: HashSet<String> = evp.var_names_collector.used_names().clone();
    let mut has_null = evp.var_names_collector.has_null();
    for name in evp.get_var_names() {
      match name {
        Some(n) => {
          s.insert(n.clone());
        }
        None => has_null = true,
      }
    }
    s.extend(evp.clashing_names.values().cloned());
    for this_var in evp.this_vars.keys() {
      match evp.get_var_name(*this_var) {
        Some(n) => {
          s.remove(n);
        }
        None => has_null = false,
      }
    }
    (s, has_null)
  };
  let mut enclosing_collector = VarNamesCollector::with_names_and_null(used_before.iter().cloned(), used_before_null);

  let mut original_versions: HashMap<VarVersionPair, VarVersionPair> = HashMap::new();
  let mut map_new_names: HashMap<VarVersionPair, Option<String>> = HashMap::new();
  let mut lvts: HashMap<VarVersionPair, LocalVariable> = HashMap::new();

  // rename colliding local variables
  for local in ctx.varproc(var_proc)?.var_name_keys_java_order() {
    let lvt = ctx.varproc(var_proc)?.get_var_lvt(local).cloned();
    let name = match &lvt {
      Some(l) => Some(l.name.to_string()),
      None => ctx.varproc(var_proc)?.get_var_name(local).cloned(),
    };
    let used = match &name {
      Some(n) => used_before.contains(n),
      None => used_before_null,
    };
    if used && name.as_deref() != Some("this") {
      let free = enclosing_collector.get_free_name_opt(name.as_deref());
      if let (Some(l), Some(f)) = (&lvt, &free) {
        lvts.insert(local, l.rename(f));
      }
      map_new_names.insert(local, free);
    }
  }

  // Possible with debug method filter enabled in ClassWrapper
  if ctx.method(enclosing_method)?.root.is_none() && ctx.method(enclosing_method)?.graph.is_none() {
    return Ok(());
  }

  with_graph(ctx, enclosing_method, |ctx, graph| {
    graph.iterate_exprents(ctx, |ctx, exprent| {
      let lst = ops::get_all_exprents_self(ctx, exprent, true)?;

      for expr in lst {
        let new_expr = match ctx.e(expr)?.as_new() {
          Some(n) if n.lambda && lambda_class_type == n.new_type => n.clone(),
          _ => continue,
        };
        let inv_dynamic = new_expr.constructor.ok_or_else(|| DecompError::null("lambda without constructor"))?;
        let inv_params = ctx.e(inv_dynamic)?.as_invocation().map(|i| i.lst_parameters.clone()).ok_or_else(|| DecompError::class_cast("not an invocation"))?;

        let param_index: usize = if is_static_lambda_content { 0 } else { 1 };
        let mut var_index: i32 = if is_static_lambda_content { 0 } else { 1 };

        for (i, p) in md_content.params.iter().enumerate() {
          let var_version = VarVersionPair::new(var_index, 0);
          if (i as i64) < vars_count {
            let param = *inv_params.get(param_index + i).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", param_index + i)))?;

            if let Some(pv) = ctx.e(param)?.as_var().cloned() {
              let param_version = pv.var_version_pair();
              original_versions.insert(var_version, param_version);
              map_new_names.insert(var_version, ctx.varproc(enclosing_var_proc)?.get_var_name(param_version).cloned());
              match &pv.lvt {
                Some(l) => {
                  lvts.insert(var_version, LocalVariable::clone(l));
                }
                None => {
                  lvts.remove(&var_version);
                }
              }
              if ctx.varproc(enclosing_var_proc)?.get_var_final(param_version) == FinalType::NonFinal {
                //DecompilerContext.getLogger().writeMessage("Lambda in " + parent.simpleName + "." + enclosingMethod.methodStruct.getName() + " given non-final var " + ((VarExprent)param).getName() + "!", IFernflowerLogger.Severity.ERROR);
              }
            }
          } else if let std::collections::hash_map::Entry::Vacant(e) = map_new_names.entry(var_version) {
            let name = ctx.varproc(var_proc)?.get_var_name(var_version).cloned();
            let free = enclosing_collector.get_free_name_opt(name.as_deref());
            e.insert(free);
          }

          var_index += p.stack_size;
        }
      }

      Ok(0)
    })?;
    Ok(())
  })?;

  // update names of local variables
  let (set_new_outer_names, new_outer_null) = new_outer_names(ctx, method, &map_new_names)?;
  {
    let m = ctx.method_mut(method)?;
    m.set_outer_var_names.extend(set_new_outer_names);
    m.set_outer_var_names_null |= new_outer_null;
  }
  ctx.varproc_mut(var_proc)?.var_names_collector.add_names_of(&enclosing_collector);
  used_before.clear();

  for (pair, name) in &map_new_names {
    let lvt = lvts.get(pair).cloned();
    let original = original_versions.get(pair).copied();

    let vp = ctx.varproc_mut(var_proc)?;
    vp.set_inherited_name_opt(*pair, name.clone());
    if let Some(l) = lvt {
      vp.set_var_lvt(*pair, l);
    }
    if let Some(o) = original {
      vp.set_var_source(*pair, &em, o);
    }
  }

  with_graph(ctx, method, |ctx, graph| {
    graph.iterate_exprents_deep(ctx, |ctx, exp| {
      if let Some(v) = ctx.e(exp)?.as_var() {
        let pair = v.var_version_pair();
        if let Some(lv) = lvts.get(&pair) {
          var::set_lvt(ctx, exp, Some(lv.clone()))?;
        } else if map_new_names.contains_key(&pair) {
          var::set_lvt(ctx, exp, None)?;
        }
      }
      Ok(0)
    })?;
    Ok(())
  })?;
  ctx.varproc_mut(var_proc)?.nested_processed = true;
  Ok(())
}

fn check_not_found_classes(ctx: &mut Ctx, root: NodeId, node: NodeId) -> Result<()> {
  let copy = ctx.node(node)?.nested.clone();
  let ncs = ctx.node(node)?.class_struct.clone();

  for child in copy {
    let c = ctx.node(child)?.clone();
    if c.class_struct.is_synthetic() {
      continue;
    }

    if (c.type_ == NodeType::Local || c.type_ == NodeType::Anonymous) && c.enclosing_method.is_none() {
      if !c.enclosing_classes.is_empty() {
        if let Some(attr) = c.class_struct.attributes.enclosing_method() {
          if let (Some(mn), Some(md)) = (&attr.method_name, &attr.method_descriptor) {
            if ncs.qualified_name == attr.class_name && ncs.get_method(mn, md).is_some() {
              ctx.node_mut(child)?.enclosing_method = Some(make_unique_key(mn, md));
              continue;
            }
          }
        }
      }

      ctx.node_mut(node)?.nested.retain(|x| *x != child);
      ctx.node_mut(child)?.parent = None;
      ctx.node_mut(child)?.enclosing_classes.remove(&ncs.qualified_name);

      let has_enclosing = !ctx.node(child)?.enclosing_classes.is_empty() && insert_nested_class(ctx, root, child)?;

      if !has_enclosing {
        if c.type_ == NodeType::Anonymous {
          decompiler_context::log(&format!("Unreferenced anonymous class {}!", c.class_struct.qualified_name), Severity::Warn);
        } else if c.type_ == NodeType::Local {
          decompiler_context::log(&format!("Unreferenced local class {}!", c.class_struct.qualified_name), Severity::Warn);
        }
      }
    }
  }
  Ok(())
}

fn insert_nested_class(ctx: &mut Ctx, root: NodeId, child: NodeId) -> Result<bool> {
  let set_enclosing = ctx.node(child)?.enclosing_classes.clone();

  let mut stack: VecDeque<NodeId> = VecDeque::new();
  stack.push_back(root);

  let mut guard = 0usize;
  while let Some(node) = stack.pop_front() {
    guard += 1;
    if guard > ctx.nodes.len().saturating_mul(4) + 16 {
      return Err(DecompError::illegal_state("cyclic class nodes"));
    }
    if set_enclosing.contains(&ctx.node(node)?.class_struct.qualified_name) {
      ctx.node_mut(node)?.nested.push(child);
      ctx.node_mut(child)?.parent = Some(node);
      sort_nested(ctx, node)?;
      return Ok(true);
    }

    // note: ordered list
    stack.extend(ctx.node(node)?.nested.iter().copied());
  }

  Ok(false)
}

/// `VarFieldPair`: the objects are shared between several lists in the Java code; they are kept
/// in an arena and referenced by index here.
#[derive(Debug, Clone)]
struct VarFieldPair {
  field_key: String,
  var_pair: VarVersionPair,
  assigned: bool,
}

#[derive(Default)]
struct PairArena {
  pairs: Vec<VarFieldPair>,
}

type PairList = Vec<Option<usize>>;

impl PairArena {
  fn add(&mut self, p: VarFieldPair) -> usize {
    self.pairs.push(p);
    self.pairs.len() - 1
  }

  fn get(&self, i: usize) -> Result<&VarFieldPair> {
    self.pairs.get(i).ok_or_else(|| DecompError::index("var field pair"))
  }

  fn get_mut(&mut self, i: usize) -> Result<&mut VarFieldPair> {
    self.pairs.get_mut(i).ok_or_else(|| DecompError::index("var field pair"))
  }

  /// `InterpreterUtil.equalObjects(a, b)` for `VarFieldPair` (value equality)
  fn equal_objects(&self, a: Option<usize>, b: Option<usize>) -> Result<bool> {
    match (a, b) {
      (None, None) => Ok(true),
      (Some(x), Some(y)) => {
        let (px, py) = (self.get(x)?, self.get(y)?);
        Ok(px.field_key == py.field_key && px.var_pair == py.var_pair && px.assigned == py.assigned)
      }
      _ => Ok(false),
    }
  }

  fn is_equal(&mut self, both: bool, f_obj: Option<usize>, s_obj: Option<usize>) -> Result<bool> {
    let (f, s) = match (f_obj, s_obj) {
      (Some(f), Some(s)) => (f, s),
      (a, b) => return Ok(a == b || (a.is_none() && b.is_none())),
    };
    let fp = self.get(f)?.clone();
    let sp = self.get(s)?.clone();
    if !fp.assigned || fp.field_key.is_empty() {
      let fm = self.get_mut(f)?;
      fm.field_key = sp.field_key;
      fm.assigned = sp.assigned;
      Ok(true)
    } else if !sp.assigned || sp.field_key.is_empty() {
      if both {
        let sm = self.get_mut(s)?;
        sm.field_key = fp.field_key;
        sm.assigned = fp.assigned;
      }
      Ok(true)
    } else {
      Ok(fp.field_key == sp.field_key)
    }
  }

  fn unify_var_pairs(&mut self, f: usize, s: usize) -> Result<()> {
    let fv = self.get(f)?.var_pair;
    let sv = self.get(s)?.var_pair;
    if fv.var == -1 {
      self.get_mut(f)?.var_pair = sv;
    } else {
      self.get_mut(s)?.var_pair = fv;
    }
    Ok(())
  }

  /// `mergeListSignatures(first, second, both)`
  fn merge_list_signatures(&mut self, first: &mut PairList, second: &mut PairList, both: bool) -> Result<()> {
    let mut i = 1usize;

    while first.len() > i && second.len() > i {
      let fi = first.len() - i;
      let si = second.len() - i;
      let f_obj = first.get(fi).copied().flatten();
      let s_obj = second.get(si).copied().flatten();

      if !self.is_equal(both, f_obj, s_obj)? {
        if let Some(slot) = first.get_mut(fi) {
          *slot = None;
        }
        if both {
          if let Some(slot) = second.get_mut(si) {
            *slot = None;
          }
        }
      } else if let (Some(f), Some(s)) = (f_obj, s_obj) {
        self.unify_var_pairs(f, s)?;
      } else if f_obj.is_some() {
        return Err(DecompError::null("var field pair is null"));
      }

      i += 1;
    }

    let mut j = 1usize;
    while first.len() >= i && j <= first.len() - i {
      if let Some(slot) = first.get_mut(j) {
        *slot = None;
      }
      j += 1;
    }

    if both {
      let mut j = 1usize;
      while second.len() >= i && j <= second.len() - i {
        if let Some(slot) = second.get_mut(j) {
          *slot = None;
        }
        j += 1;
      }
    }

    // first
    if first.is_empty() {
      if !second.is_empty() && both {
        if let Some(slot) = second.get_mut(0) {
          *slot = None;
        }
      }
    } else if second.is_empty() {
      if let Some(slot) = first.get_mut(0) {
        *slot = None;
      }
    } else {
      let f_obj = first.first().copied().flatten();
      let s_obj = second.first().copied().flatten();

      if !self.is_equal(both, f_obj, s_obj)? {
        if let Some(slot) = first.get_mut(0) {
          *slot = None;
        }
        if both {
          if let Some(slot) = second.get_mut(0) {
            *slot = None;
          }
        }
      } else if let (Some(f), Some(s)) = (f_obj, s_obj) {
        self.unify_var_pairs(f, s)?;
      } else if f_obj.is_some() {
        return Err(DecompError::null("var field pair is null"));
      }
    }
    Ok(())
  }
}

fn compute_local_vars_and_definitions(ctx: &mut Ctx, node: NodeId) -> Result<()> {
  let mut arena = PairArena::default();
  // class name -> constructor descriptor -> var to field link
  let mut map_var_masks: JavaHashMap<String, JavaHashMap<String, PairList>> = JavaHashMap::new();

  let mut cl_types: HashSet<NodeType> = HashSet::new();

  for nd in ctx.node(node)?.nested.clone() {
    let n = ctx.node(nd)?;
    if n.type_ != NodeType::Lambda
      && !n.class_struct.is_synthetic()
      && (n.access & ACC_STATIC) == 0
      && (n.access & ACC_INTERFACE) == 0
      && n.class_struct.get_record_components().is_none()
    {
      cl_types.insert(n.type_);
      let qn = n.class_struct.qualified_name.clone();

      let w = wrapper_of(ctx, nd)?;
      let mask = get_mask_local_vars(ctx, w, &mut arena)?;
      if mask.is_empty() {
        decompiler_context::log(&format!("Nested class {} has no constructor!", qn), Severity::Warn);
      } else {
        map_var_masks.insert(qn, mask);
      }
    }
  }

  // local var masks
  let mut map_var_field_pairs: JavaHashMap<String, JavaHashMap<String, PairList>> = JavaHashMap::new();

  let only_members = cl_types.len() == 1 && cl_types.contains(&NodeType::Member);
  if !only_members {
    // iterate enclosing class
    let w = wrapper_of(ctx, node)?;
    let methods: Vec<MethodId> = ctx.wrapper(w)?.methods.iter().copied().collect();
    for method in methods {
      if ctx.method(method)?.root.is_none() {
        // neither abstract, nor native
        continue;
      }
      let method_key = {
        let mt = &ctx.method(method)?.method_struct;
        make_unique_key(&mt.name, &mt.descriptor)
      };
      with_graph(ctx, method, |ctx, graph| {
        graph.iterate_exprents(ctx, |ctx, exprent| {
          let lst = ops::get_all_exprents_self(ctx, exprent, true)?;

          for expr in lst {
            let constructor = match ctx.e(expr)?.as_new() {
              Some(n) => n.constructor,
              None => continue,
            };
            let constructor = match constructor {
              Some(c) => c,
              None => continue,
            };
            let inv = ctx.e(constructor)?.as_invocation().cloned().ok_or_else(|| DecompError::class_cast("not an invocation"))?;
            // non-static inner class constructor
            let ref_class_name = inv.classname.to_string();
            let string_descriptor = inv.string_descriptor.to_string();
            if !map_var_masks.contains_key(&ref_class_name) {
              continue;
            }
            let nested_class_node = get_class_node(ctx, node, &ref_class_name)?.ok_or_else(|| DecompError::null(format!("nested class {} not found", ref_class_name)))?;

            if ctx.node(nested_class_node)?.type_ == NodeType::Member {
              continue;
            }
            let mask: PairList = map_var_masks
              .get(&ref_class_name)
              .and_then(|m| m.get(&string_descriptor))
              .cloned()
              .ok_or_else(|| DecompError::null(format!("constructor mask {} not found", inv.string_descriptor)))?;

            if !map_var_field_pairs.contains_key(&ref_class_name) {
              map_var_field_pairs.insert(ref_class_name.clone(), JavaHashMap::new());
            }

            let mut lst_temp: PairList = Vec::new();

            for (i, m) in mask.iter().enumerate() {
              let param = *inv.lst_parameters.get(i).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
              let mut pair = None;

              if let (Some(pv), Some(mi)) = (ctx.e(param)?.as_var(), m) {
                let var_pair = pv.var_version_pair();
                let mp = arena.get(*mi)?.clone();

                // FIXME: flags of variables are wrong! Correct the entire functionality.
                // if(method.varproc.getVarFinal(varPair) != VarTypeProcessor.VAR_NON_FINAL) {
                pair = Some(arena.add(VarFieldPair { field_key: mp.field_key, var_pair, assigned: mp.assigned }));
                // }
              }

              lst_temp.push(pair);
            }

            let existing = map_var_field_pairs.get(&ref_class_name).and_then(|m| m.get(&string_descriptor)).cloned();
            let pair_mask = match existing {
              None => lst_temp,
              Some(mut pm) => {
                for i in 0..pm.len() {
                  let a = pm.get(i).copied().flatten();
                  let b = lst_temp.get(i).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
                  if !arena.equal_objects(a, b)? {
                    if let Some(slot) = pm.get_mut(i) {
                      *slot = None;
                    }
                  }
                }
                pm
              }
            };

            if let Some(m) = map_var_field_pairs.get_mut(&ref_class_name) {
              m.insert(string_descriptor, pair_mask);
            }
            // If there was no EnclosingMethod attribute or it was invalid, replace it
            let em = ctx.node(nested_class_node)?.enclosing_method.clone();
            let valid = match &em {
              None => false,
              Some(k) => method_by_key(ctx, node, k)?.is_some(),
            };
            if !valid {
              ctx.node_mut(nested_class_node)?.enclosing_method = Some(method_key.clone());
            }
          }

          Ok(0)
        })?;
        Ok(())
      })?;
    }
  }

  // merge var masks
  let entries: Vec<(String, JavaHashMap<String, PairList>)> = map_var_masks.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
  for (enclosing_key, enclosing_value) in entries {
    let nested_node = get_class_node(ctx, node, &enclosing_key)?.ok_or_else(|| DecompError::null(format!("nested class {} not found", enclosing_key)))?;

    // intersection
    let mut inter_pair_mask: Option<PairList> = None;
    // merge referenced constructors
    if let Some(m) = map_var_field_pairs.get(&enclosing_key) {
      let masks: Vec<PairList> = m.values().cloned().collect();
      for mut mask in masks {
        match inter_pair_mask.as_mut() {
          None => inter_pair_mask = Some(mask.clone()),
          Some(ipm) => arena.merge_list_signatures(ipm, &mut mask, false)?,
        }
      }
    }

    let mut inter_mask: Option<PairList> = None;
    // merge all constructors
    for mask in enclosing_value.values() {
      let mut mask = mask.clone();
      match inter_mask.as_mut() {
        None => inter_mask = Some(mask.clone()),
        Some(im) => arena.merge_list_signatures(im, &mut mask, false)?,
      }
    }

    let mut inter_pair_mask = match inter_pair_mask {
      Some(m) => m,
      None => {
        // member or local and never instantiated
        let mut ipm: PairList = inter_mask.clone().unwrap_or_default();

        let mut found = false;

        for slot in ipm.iter_mut() {
          if slot.is_some() {
            if found {
              *slot = None;
            }
            found = true;
          }
        }
        ipm
      }
    };

    let mut im = inter_mask.clone().ok_or_else(|| DecompError::null("constructor mask is null"))?;
    arena.merge_list_signatures(&mut inter_pair_mask, &mut im, true)?;

    for p in inter_pair_mask.iter().flatten() {
      let pair = arena.get(*p)?.clone();
      if !pair.field_key.is_empty() && pair.assigned {
        ctx.node_mut(nested_node)?.map_fields_to_vars.insert(pair.field_key.clone(), pair.var_pair);
      }
    }

    // set resulting constructor signatures
    let nw = wrapper_of(ctx, nested_node)?;
    for (desc, list) in enclosing_value.iter() {
      let mut list = list.clone();
      arena.merge_list_signatures(&mut list, &mut inter_pair_mask, false)?;

      let mut mask: Vec<Option<VarVersionPair>> = Vec::with_capacity(list.len());
      for p in &list {
        mask.push(match p {
          Some(i) => {
            let pair = arena.get(*i)?;
            if !pair.field_key.is_empty() {
              Some(pair.var_pair)
            } else {
              None
            }
          }
          None => None,
        });
      }
      let mw = ctx.wrapper(nw)?.get_method_wrapper(INIT_NAME, desc).ok_or_else(|| DecompError::null(format!("constructor {} not found", desc)))?;
      ctx.method_mut(mw)?.synth_parameters = Some(mask);
    }
  }
  Ok(())
}

fn find_enclosing_method(ctx: &Ctx, child: NodeId) -> Result<Option<MethodId>> {
  let c = ctx.node(child)?;
  let em = match &c.enclosing_method {
    None => return Ok(None),
    Some(e) => e.clone(),
  };
  if let Some(parent) = c.parent {
    if let Some(m) = method_by_key(ctx, parent, &em)? {
      return Ok(Some(m));
    }
  }
  let mut enclosing: Vec<String> = c.enclosing_classes.iter().cloned().collect();
  enclosing.sort();
  for enclosing_class_name in &enclosing {
    if let Some(enclosing_class) = ctx.class_node(enclosing_class_name) {
      if let Some(m) = method_by_key(ctx, enclosing_class, &em)? {
        return Ok(Some(m));
      }
    }
  }
  if c.type_ != NodeType::Member {
    decompiler_context::log(
      &format!("Couldn't find enclosing method \"{}\" of {} in {:?}", em, c.class_struct.qualified_name, enclosing),
      Severity::Warn,
    );
  }
  Ok(None)
}

fn insert_local_vars(ctx: &mut Ctx, parent: NodeId, child: NodeId) -> Result<()> {
  // enclosing method, is null iff member class
  let enclosing_method = find_enclosing_method(ctx, child)?;
  let c = ctx.node(child)?.clone();
  let child_wrapper = wrapper_of(ctx, child)?;

  // iterate all child methods
  let methods: Vec<MethodId> = ctx.wrapper(child_wrapper)?.methods.iter().copied().collect();
  for method in methods {
    if ctx.method(method)?.root.is_none() {
      // neither abstract nor native
      continue;
    }
    let mvp = ctx.method(method)?.varproc;
    let mstruct = ctx.method(method)?.method_struct.clone();
    let mut map_new_names: HashMap<VarVersionPair, Option<String>> = HashMap::new(); // local var names
    let mut map_new_types: HashMap<VarVersionPair, VarType> = HashMap::new(); // local var types
    let mut map_new_lvts: HashMap<VarVersionPair, LocalVariable> = HashMap::new(); // local var table entries

    if let Some(em) = enclosing_method {
      let emt = ctx.method(em)?.method_struct.clone();
      ctx.add_namer_parent_context(&mstruct, &emt)?;
    }

    let mut map_params_to_new_vars: HashMap<i32, VarVersionPair> = HashMap::new();
    if let Some(synth) = ctx.method(method)?.synth_parameters.clone() {
      let mut var_index = 1;
      let md = MethodDescriptor::parse(&mstruct.descriptor)?;

      for (index, pair) in synth.iter().enumerate() {
        if let Some(pair) = pair {
          let new_var = VarVersionPair::new(next_var(ctx, method)?, 0);

          map_params_to_new_vars.insert(var_index, new_var);

          let mut var_name: Option<String> = None;
          let mut var_type: Option<VarType> = None;
          let mut var_lvt: Option<LocalVariable> = None;

          if c.type_ != NodeType::Member {
            let em = enclosing_method.ok_or_else(|| DecompError::null("enclosing method is null"))?;
            let evp = ctx.method(em)?.varproc;
            var_name = ctx.varproc(evp)?.get_var_name(*pair).cloned();
            var_type = ctx.varproc(evp)?.get_var_type(*pair);
            var_lvt = ctx.varproc(evp)?.get_var_lvt(*pair).cloned();

            ctx.varproc_mut(evp)?.set_var_final(*pair, FinalType::ExplicitFinal);
          }

          if pair.var == -1 || var_name.as_deref() == Some("this") || var_lvt.as_ref().map(|l| l.name == "this").unwrap_or(false) {
            let psn = ctx.node(parent)?.simple_name.clone();
            let name = match psn {
              // anonymous enclosing class, no access to this
              None => VAR_NAMELESS_ENCLOSURE.to_string(),
              Some(p) => format!("{}.this", p),
            };
            if let Some(l) = &var_lvt {
              var_lvt = Some(l.rename(&name));
            }
            var_name = Some(name);
            let pqn = ctx.node(parent)?.class_struct.qualified_name.clone();
            ctx.varproc_mut(mvp)?.this_vars.insert(new_var, pqn);
          }

          map_new_names.insert(new_var, var_name);
          if let Some(t) = var_type {
            map_new_types.insert(new_var, t);
          }
          if let Some(l) = var_lvt {
            map_new_lvts.insert(new_var, l);
          }
        }

        var_index += md.params.get(index).map(|p| p.stack_size).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", index)))?;
      }
    }

    let mut map_fields_to_new_vars: HashMap<String, VarVersionPair> = HashMap::new();
    let mut class_node = Some(child);
    let mut guard = 0usize;
    while let Some(cn) = class_node {
      guard += 1;
      if guard > ctx.nodes.len() + 1 {
        return Err(DecompError::illegal_state("cyclic class nodes"));
      }
      let cnode = ctx.node(cn)?.clone();
      let entries: Vec<(String, VarVersionPair)> = cnode.map_fields_to_vars.iter().map(|(k, v)| (k.clone(), *v)).collect();
      for (key, value) in entries {
        let new_var = VarVersionPair::new(next_var(ctx, method)?, 0);

        map_fields_to_new_vars.insert(make_unique_key(&cnode.class_struct.qualified_name, &key), new_var);

        let mut var_name: Option<String> = None;
        let mut var_type: Option<VarType> = None;
        let mut var_lvt: Option<LocalVariable> = None;

        if cnode.type_ != NodeType::Member {
          let enclosing = find_enclosing_method(ctx, cn)?.ok_or_else(|| DecompError::null("enclosing method is null"))?;
          let evp = ctx.method(enclosing)?.varproc;

          var_name = ctx.varproc(evp)?.get_var_name(value).cloned();
          var_type = ctx.varproc(evp)?.get_var_type(value);
          var_lvt = ctx.varproc(evp)?.get_var_lvt(value).cloned();

          ctx.varproc_mut(evp)?.set_var_final(value, FinalType::ExplicitFinal);
        }

        if value.var == -1 || var_name.as_deref() == Some("this") || var_lvt.as_ref().map(|l| l.name == "this").unwrap_or(false) {
          let cparent = cnode.parent.ok_or_else(|| DecompError::null("class node without parent"))?;
          let psn = ctx.node(cparent)?.simple_name.clone();
          let name = match psn {
            // anonymous enclosing class, no access to this
            None => VAR_NAMELESS_ENCLOSURE.to_string(),
            Some(p) => format!("{}.this", p),
          };
          if let Some(l) = &var_lvt {
            var_lvt = Some(l.rename(&name));
          }
          var_name = Some(name);
          let pqn = ctx.node(cparent)?.class_struct.qualified_name.clone();
          ctx.varproc_mut(mvp)?.this_vars.insert(new_var, pqn);
        }

        map_new_names.insert(new_var, var_name);
        if let Some(t) = var_type {
          map_new_types.insert(new_var, t);
        }
        if let Some(l) = var_lvt {
          map_new_lvts.insert(new_var, l);
        }

        // hide synthetic field
        if cn == child {
          // fields higher up the chain were already handled with their classes
          if let Some(fd) = c.class_struct.get_fields().get_with_key(&key) {
            // this can be null if we're in J21 and there is no field. This is fine, just ignore it.
            let k = make_unique_key(&fd.name, &fd.descriptor);
            ctx.wrapper_mut(child_wrapper)?.hidden_members.insert(k);
          }
        }
      }
      class_node = cnode.parent;
    }

    let (set_new_outer_names, new_outer_null) = new_outer_names(ctx, method, &map_new_names)?;

    let mut vc = VarNamesCollector::with_names_and_null(set_new_outer_names.iter().cloned(), new_outer_null);
    ctx.varproc_mut(mvp)?.refresh_var_names(&mut vc);
    {
      let m = ctx.method_mut(method)?;
      m.set_outer_var_names.extend(set_new_outer_names);
      m.set_outer_var_names_null |= new_outer_null;
    }

    for (pair, name) in &map_new_names {
      let vp = ctx.varproc_mut(mvp)?;
      vp.set_inherited_name_opt(*pair, name.clone());
      if let Some(t) = map_new_types.get(pair) {
        vp.set_var_type(*pair, t.clone());
      }
      if let Some(l) = map_new_lvts.get(pair) {
        vp.set_var_lvt(*pair, l.clone());
      }
    }

    let child_qn = c.class_struct.qualified_name.clone();
    let is_init = mstruct.name == INIT_NAME;
    let child_type = c.type_;
    with_graph(ctx, method, |ctx, graph| {
      let mut super_invocation: Option<ExprId> = None;
      iterate_exprents_with_replace(ctx, graph, &mut |ctx, exprent| {
        if let Some(a) = ctx.e(exprent)?.as_assignment() {
          if let Some(f) = ctx.e(a.left)?.as_field() {
            // process this class only
            if f.classname == child_qn && map_fields_to_new_vars.contains_key(&make_unique_key3(&child_qn, &f.name, &f.descriptor.descriptor_string)) {
              return Ok(None);
            }
          }
        }

        if child_type == NodeType::Anonymous && is_init {
          if let Some(inv) = ctx.e(exprent)?.as_invocation() {
            if inv.functype == InvFuncType::Init {
              // invocation of the super constructor in an anonymous class
              super_invocation = Some(exprent); // FIXME: save original names of parameters
              return Ok(None);
            }
          }
        }

        if is_init {
          if let Some(inv) = ctx.e(exprent)?.as_invocation() {
            if inv.is_static && inv.classname == "java/util/Objects" && inv.name == "requireNonNull" && inv.string_descriptor == "(Ljava/lang/Object;)Ljava/lang/Object;" {
              let p0 = inv.param(0)?;
              if let Some(v) = ctx.e(p0)?.as_var() {
                if map_params_to_new_vars.contains_key(&v.index) {
                  return Ok(None);
                }
              }
            }
          }
        }

        let ret = replace_exprent(ctx, mvp, exprent, &map_params_to_new_vars, &map_fields_to_new_vars)?;

        Ok(Some(ret.unwrap_or(exprent)))
      })?;
      if let Some(si) = super_invocation {
        ctx.node_mut(child)?.super_invocation = Some(si);
        ctx.super_invocation_nodes.insert(child);
      }
      Ok(())
    })?;
  }
  Ok(())
}

fn new_var_for(ctx: &mut Ctx, mvp: crate::ir::VarProcId, new_var: VarVersionPair, bytecode: Option<&crate::util::OffsetSet>) -> Result<ExprId> {
  ctx.varproc_mut(mvp)?.external_vars.insert(new_var);
  let t = ctx.varproc(mvp)?.get_var_type(new_var);
  let ret = constructors::new_var(ctx, new_var.var, t, Some(mvp), bytecode);
  if let Some(lvt) = ctx.varproc(mvp)?.get_var_lvt(new_var).cloned() {
    var::set_lvt(ctx, ret, Some(lvt))?;
  }
  Ok(ret)
}

fn replace_exprent(
  ctx: &mut Ctx,
  mvp: crate::ir::VarProcId,
  exprent: ExprId,
  map_params_to_new_vars: &HashMap<i32, VarVersionPair>,
  map_fields_to_new_vars: &HashMap<String, VarVersionPair>,
) -> Result<Option<ExprId>> {
  let _g = depth::guard()?;
  match &ctx.e(exprent)?.kind {
    ExprKind::Var(v) => {
      if let Some(new_var) = map_params_to_new_vars.get(&v.index).copied() {
        let bc = ctx.e(exprent)?.bytecode.clone();
        return Ok(Some(new_var_for(ctx, mvp, new_var, bc.as_ref())?));
      }
    }
    ExprKind::Field(f) => {
      let key = make_unique_key3(&f.classname, &f.name, &f.descriptor.descriptor_string);
      if let Some(new_var) = map_fields_to_new_vars.get(&key).copied() {
        //if(fExpr.getClassname().equals(child.classStruct.qualifiedName) &&
        //        mapFieldsToNewVars.containsKey(key)) {
        let bc = ctx.e(exprent)?.bytecode.clone();
        return Ok(Some(new_var_for(ctx, mvp, new_var, bc.as_ref())?));
      }
    }
    _ => {}
  }

  let mut replaced = true;
  let mut guard = 0usize;
  while replaced {
    replaced = false;
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("expression replacement does not terminate"));
    }

    for expr in ops::get_all_exprents(ctx, exprent)? {
      if let Some(ret_expr) = replace_exprent(ctx, mvp, expr, map_params_to_new_vars, map_fields_to_new_vars)? {
        ops::replace_exprent(ctx, exprent, expr, ret_expr)?;
        replaced = true;
        break;
      }
    }
  }

  Ok(None)
}

/// `iterateExprents(graph, iter)`: `None` removes the expression, a different id replaces it.
fn iterate_exprents_with_replace(
  ctx: &mut Ctx,
  graph: &mut DirectGraph,
  iter: &mut dyn FnMut(&mut Ctx, ExprId) -> Result<Option<ExprId>>,
) -> Result<()> {
  let first = match graph.first {
    Some(f) => f,
    None => return Ok(()),
  };
  let mut stack = VecDeque::new();
  stack.push_back(first);

  let mut set_visited = HashSet::new();

  while let Some(node) = stack.pop_front() {
    if !set_visited.insert(node) {
      continue;
    }

    let mut i = 0usize;
    while i < graph.exprent_count(ctx, node)? {
      let e = match graph.exprent_at(ctx, node, i)? {
        Some(e) => e,
        None => {
          i += 1;
          continue;
        }
      };
      match iter(ctx, e)? {
        None => {
          graph.remove_exprent(ctx, node, i)?;
        }
        Some(r) => {
          if r != e {
            graph.set_exprent(ctx, node, i, r)?;
          }
          i += 1;
        }
      }
    }

    for suc in graph.node(node)?.successors(DirectEdgeType::Regular).to_vec() {
      stack.push_back(suc.destination);
    }
  }
  Ok(())
}

fn get_mask_local_vars(ctx: &mut Ctx, wrapper: WrapperId, arena: &mut PairArena) -> Result<JavaHashMap<String, PairList>> {
  let mut map_masks: JavaHashMap<String, PairList> = JavaHashMap::new();

  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
  let method_count = cl.get_methods().len();

  // iterate over constructors
  for p in 0..2 {
    let mut found = false;
    // Do 2 passes. First pass is the "normal" pass, and try again if we find nothing that way.

    for mt in cl.get_methods().iter() {
      if mt.name != INIT_NAME {
        continue;
      }
      let md = MethodDescriptor::parse(&mt.descriptor)?;
      let method = ctx.wrapper(wrapper)?.get_method_wrapper(INIT_NAME, &mt.descriptor).ok_or_else(|| DecompError::null(format!("constructor {} not found", mt.descriptor)))?;

      if ctx.method(method)?.root.is_none() && ctx.method(method)?.graph.is_none() {
        // something gone wrong, should not be null
        continue;
      }

      let mut fields: PairList = Vec::with_capacity(md.params.len());
      let mut var_index = 1;
      for (i, param) in md.params.iter().enumerate() {
        // no static methods allowed
        // Always assume we can use the heuristic if there's only one method
        let key_field = with_graph(ctx, method, |ctx, graph| get_enclosing_var_field(ctx, &cl, method, graph, var_index, i, p == 1 || method_count == 1))?;
        if let Some((k, _)) = &key_field {
          if !k.is_empty() {
            found = true;
          }
        }

        fields.push(key_field.map(|(k, a)| arena.add(VarFieldPair { field_key: k, var_pair: VarVersionPair::new(-1, 0), assigned: a }))); // TODO: null?
        var_index += param.stack_size;
      }

      map_masks.insert(mt.descriptor.to_string(), fields);
    }

    if found {
      break;
    }
  }

  Ok(map_masks)
}

fn get_enclosing_var_field(
  ctx: &mut Ctx,
  cl: &StructClass,
  method: MethodId,
  graph: &mut DirectGraph,
  index: i32,
  outer_idx: usize,
  use_heuristic: bool,
) -> Result<Option<(String, bool)>> {
  let mut field = String::new();
  let mut assigned = false;

  // parameter variable final
  let var = VarVersionPair::new(index, 0);
  let mvp = ctx.method(method)?.varproc;
  if ctx.varproc(mvp)?.get_var_final(var) == FinalType::NonFinal {
    return Ok(None);
  }

  let no_synth_flag = decompiler_context::get_option(prefs::SYNTHETIC_NOT_SET);

  // no loop at the begin
  let first_node = graph.first()?;
  if !graph.node(first_node)?.has_predecessors(DirectEdgeType::Regular) {
    // assignment to a synthetic field?
    for exprent in graph.exprents(ctx, first_node)? {
      if let Some(a) = ctx.e(exprent)?.as_assignment() {
        let right_matches = matches!(ctx.e(a.right)?.as_var(), Some(v) if v.index == index);
        if let (true, Some(left)) = (right_matches, ctx.e(a.left)?.as_field()) {
          if let Some(fd) = cl.get_field(&left.name, &left.descriptor.descriptor_string) {
            if cl.qualified_name == left.classname && (fd.is_synthetic() || (no_synth_flag && possibly_synthetic_field(fd))) {
              // local (== not inherited) field
              field = make_unique_key(&left.name, &left.descriptor.descriptor_string);
              assigned = true;
              break;
            }
          }
        }
      }
    }
  }

  if field.is_empty() && cl.get_version().major >= 21 {
    // Hack for J21 - if the class doesn't capture the outer state, then the synthetic 'this$0' var won't have an assigntment.
    // In this case, there's not much info we can gather. Make a best guess based on the MethodParameters struct.
    let mstruct = ctx.method(method)?.method_struct.clone();
    if let Some(entries) = mstruct.attributes.method_parameters() {
      if let Some(e) = entries.get(outer_idx) {
        if (e.access_flags & (ACC_MANDATED | ACC_SYNTHETIC)) != 0 {
          let name = ctx.varproc(mvp)?.get_var_name(var).cloned().unwrap_or_else(|| "null".to_string());
          let t = ctx.varproc(mvp)?.get_var_type(var).ok_or_else(|| DecompError::null("variable type is null"))?;
          field = make_unique_key(&name, &t.to_string());
          assigned = false;
        }
      }
    }
  }

  // Still didn't work? We might be missing the mandated flag.
  // Do an even worse hack to just guess based on the nest host.
  if field.is_empty() && cl.get_version().major >= 21 && index == 1 {
    if let Some(host_idx) = cl.attributes.nest_host() {
      let host_name = cl.pool().get_primitive_constant(host_idx)?.get_string().to_string();

      let name = ctx.varproc(mvp)?.get_var_name(var).cloned().unwrap_or_else(|| "null".to_string());
      let t = ctx.varproc(mvp)?.get_var_type(var).ok_or_else(|| DecompError::null("variable type is null"))?;
      if host_name == t.val() && use_heuristic {
        field = make_unique_key(&name, &t.to_string());
        assigned = false;
      } else {
        // Also check the enclosing class if it's anonymous
        if let Some(nd) = ctx.class_node(&cl.qualified_name) {
          let n = ctx.node(nd)?;
          if n.type_ == NodeType::Anonymous && n.enclosing_classes.iter().any(|c| c == t.val()) {
            field = make_unique_key(&name, &t.to_string());
            assigned = false;
          }
        }
      }
    }
  }

  Ok(Some((field, assigned)))
}

fn possibly_synthetic_field(fd: &StructField) -> bool {
  fd.name.contains('$') && fd.has_modifier(ACC_FINAL) && fd.has_modifier(ACC_PRIVATE)
}

/// Where a local class definition is inserted: the expression list of a basic block or the
/// variable definitions of a statement.
enum DefList {
  Exprents(StatId),
  VarDefinitions(StatId),
}

fn set_local_class_definition(ctx: &mut Ctx, method: MethodId, node: NodeId) -> Result<()> {
  let root = match ctx.method(method)?.root {
    Some(r) => r,
    None => {
      let m = ctx.method_mut(method)?;
      m.add_comment("$VF: Couldn't set local class definition as local class statement was null");
      m.add_error_comment = true;
      return Ok(());
    }
  };

  let mut set_stats: HashSet<StatId> = HashSet::new();
  let class_type = VarType::from_signature_cl(&ctx.node(node)?.class_struct.qualified_name, true)?;

  let statement = match get_def_statement(ctx, root, &class_type, &mut set_stats)? {
    Some(s) => s,
    // unreferenced local class
    None => ctx.s(root)?.first.ok_or_else(|| DecompError::null("root without first statement"))?,
  };

  let first = find_first_block(ctx, statement, &set_stats)?;

  let target = match first {
    None => DefList::VarDefinitions(statement),
    Some(f) if ctx.s(f)?.exprents.is_none() => DefList::VarDefinitions(f),
    Some(f) => DefList::Exprents(f),
  };
  let lst: Vec<ExprId> = match &target {
    DefList::VarDefinitions(s) => ctx.s(*s)?.var_definitions.clone(),
    DefList::Exprents(s) => ctx.s(*s)?.exprents.clone().unwrap_or_default(),
  };

  let mut add_index = 0usize;
  for expr in &lst {
    if search_for_class(ctx, *expr, &class_type)? {
      break;
    }
    add_index += 1;
  }

  let index = next_var(ctx, method)?;
  let vp = ctx.method(method)?.varproc;
  let var = constructors::new_var(ctx, index, Some(class_type), Some(vp), None);
  if let Some(v) = ctx.em(var)?.as_var_mut() {
    v.definition = true;
    v.class_def = true;
  }

  match target {
    DefList::VarDefinitions(s) => ctx.sm(s)?.var_definitions.insert(add_index, var),
    DefList::Exprents(s) => {
      if let Some(e) = ctx.sm(s)?.exprents.as_mut() {
        e.insert(add_index, var);
      }
    }
  }
  Ok(())
}

fn find_first_block(ctx: &Ctx, stat: StatId, set_stats: &HashSet<StatId>) -> Result<Option<StatId>> {
  let mut stack: VecDeque<StatId> = VecDeque::new();
  stack.push_back(stat);

  let mut guard = 0usize;
  while let Some(st) = stack.pop_front() {
    guard += 1;
    if guard > 10_000_000 {
      return Err(DecompError::illegal_state("statement walk does not terminate"));
    }
    if stack.is_empty() || set_stats.contains(&st) {
      if (ctx.is_labeled(st)? && !stack.is_empty()) || ctx.s(st)?.exprents.is_some() {
        return Ok(Some(st));
      }

      stack.clear();

      match ctx.s(st)?.type_ {
        StatementType::Sequence => {
          let stats = ctx.stats_of(st)?;
          for (i, s) in stats.into_iter().enumerate() {
            stack.insert(i, s);
          }
        }
        StatementType::If | StatementType::Root | StatementType::Switch | StatementType::Synchronized => {
          stack.push_back(ctx.s(st)?.first.ok_or_else(|| DecompError::null("statement without first child"))?);
        }
        _ => return Ok(Some(st)),
      }
    }
  }

  Ok(None)
}

fn get_def_statement(ctx: &mut Ctx, stat: StatId, class_type: &VarType, set_stats: &mut HashSet<StatId>) -> Result<Option<StatId>> {
  let _g = depth::guard()?;
  let mut lst: Vec<Option<ExprId>> = Vec::new();
  let mut ret_stat: Option<StatId> = None;

  match ctx.s(stat)?.exprents.clone() {
    None => {
      let mut counter = 0;

      for st in ctx.stats_of(stat)? {
        let st_temp = get_def_statement(ctx, st, class_type, set_stats)?;

        if let Some(t) = st_temp {
          if counter == 1 {
            ret_stat = Some(stat);
            break;
          }
          ret_stat = Some(t);
          counter += 1;
        }

        // TODO: is this needed?
        if let Some(d) = ctx.s(st)?.as_do() {
          lst.push(d.init);
          lst.push(d.condition);
        }
      }

      lst.extend(ctx.get_stat_exprents(stat)?.into_iter().map(Some));
    }
    Some(e) => lst = e.into_iter().map(Some).collect(),
  }

  if ret_stat != Some(stat) {
    for exprent in lst.into_iter().flatten() {
      if search_for_class(ctx, exprent, class_type)? {
        ret_stat = Some(stat);
        break;
      }
    }
  }

  if ret_stat.is_some() {
    set_stats.insert(stat);
  }

  Ok(ret_stat)
}

fn search_for_class(ctx: &mut Ctx, exprent: ExprId, class_type: &VarType) -> Result<bool> {
  let lst = ops::get_all_exprents_self(ctx, exprent, true)?;

  let classname = class_type.val().to_string();

  for expr in lst {
    let res = match ctx.e(expr)?.kind.clone() {
      ExprKind::Const(c) => (c.const_type == VARTYPE_CLASS && matches!(&c.value, ConstValue::Str(s) if **s == *classname)) || *class_type == c.const_type,
      ExprKind::Field(f) => classname == f.classname,
      ExprKind::Invocation(inv) => contains_type_inv(&inv, class_type),
      ExprKind::New(n) => {
        if n.lambda {
          // TODO: search for classType in lambda body properly, for now we just assume it's in there.
          true
        } else {
          let ctor = match n.constructor {
            Some(c) => ctx.e(c)?.as_invocation().cloned(),
            None => None,
          };
          (n.new_type.type_ == CodeType::Object && classname == n.new_type.val()) || ctor.map(|i| contains_type_inv(&i, class_type)).unwrap_or(false)
        }
      }
      ExprKind::Var(v)
        if v.definition => {
          let t = var::get_inferred_expr_type(ctx, expr)?;
          contains_type(Some(&t), Some(class_type))
        }
      _ => false,
    };

    if res {
      return Ok(true);
    }
  }

  Ok(false)
}

fn contains_type_inv(haystack: &crate::modules::decompiler::exps::InvocationExprent, needle: &VarType) -> bool {
  if needle.val() == haystack.classname {
    return true;
  }
  match &haystack.bootstrap_arguments {
    None => false,
    Some(args) => args.iter().flatten().any(|a| matches!(a, PooledConstant::Link(l) if l.classname.as_deref() == Some(needle.val()))),
  }
}

fn contains_type(haystack: Option<&VarType>, needle: Option<&VarType>) -> bool {
  let (haystack, needle) = match (haystack, needle) {
    (Some(h), Some(n)) => (h, n),
    _ => return false,
  };
  if needle == haystack || (haystack.array_dim > 0 && haystack.value == needle.value) {
    return true;
  }
  if haystack.is_generic() {
    for arg in haystack.arguments() {
      if contains_type(arg.as_ref(), Some(needle)) {
        return true;
      }
    }
  }
  false
}
