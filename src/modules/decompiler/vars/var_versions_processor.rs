//! Ports of `VarVersionsProcessor` and `VarTypeProcessor`.
//!
//! As in the Java implementation, the new processor state is installed in the variable
//! processor before the analysis runs, so that variable types queried during the analysis
//! reflect the bounds computed so far.

use std::collections::VecDeque;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::sync::Arc;

use crate::code::code_constants::ACC_STATIC;
use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId, VarProcId};
use crate::modules::decompiler::exps::constructors::guess_type;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{ops, ExprKind, FunctionType};
use crate::modules::decompiler::sforms::sforms_constructor::SFormsConstructor;
use crate::modules::decompiler::stats::StatementType;
use crate::modules::decompiler::vars::check_types::check_expr_type_bounds;
use crate::modules::decompiler::vars::var_processor::{VarTypeInfo, VarVersionsInfo};
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::modules::decompiler::exps::var;
use crate::structs::gen::var_type::{CodeType, TypeFamily, VarType, VARTYPE_BYTE, VARTYPE_CHAR, VARTYPE_OBJECT, VARTYPE_SHORT, VARTYPE_UNKNOWN};
use crate::structs::struct_class::StructMethod;

fn tp(ctx: &Ctx, vp: VarProcId) -> Result<&VarTypeInfo> {
  ctx.varproc(vp)?.var_versions.as_ref().map(|v| &v.type_processor).ok_or_else(|| DecompError::null("no var versions"))
}

fn tp_mut(ctx: &mut Ctx, vp: VarProcId) -> Result<&mut VarTypeInfo> {
  ctx.varproc_mut(vp)?.var_versions.as_mut().map(|v| &mut v.type_processor).ok_or_else(|| DecompError::null("no var versions"))
}

/// The bound pair of a constant expression (`new VarVersionPair(expr.id, -1)`).
pub fn const_pair(e: ExprId) -> VarVersionPair {
  VarVersionPair::new(e.0 as i32, -1)
}

/// `VarProcessor.setVarVersions(root)`
pub fn set_var_versions(ctx: &mut Ctx, root: StatId, vp: VarProcId) -> Result<()> {
  let old_indices = ctx.varproc_mut(vp)?.var_versions.take().map(|v| v.map_original_var_indices);
  ctx.varproc_mut(vp)?.var_versions = Some(VarVersionsInfo::default());

  let method = Arc::clone(&ctx.varproc(vp)?.method);

  let mut ssa = SFormsConstructor::new_ssa().without_read_counts();
  ssa.split_variables(ctx, root, &method)?;

  // These passes only change versions, indices and types. Record the graph's
  // traversal order once, including repeated occurrences of shared expressions.
  let mut exprs = ops::ExprTree::new();
  ssa.dgraph.iterate_exprents(ctx, |ctx, expr| {
    ops::append_exprent_tree(ctx, expr, &mut exprs)?;
    Ok(0)
  })?;
  merge_phi_versions(ctx, &ssa, &exprs)?;
  drop(ssa);

  calculate_var_types(ctx, vp, root, &exprs, &method)?;
  eliminate_non_java_types(ctx, vp)?;
  set_new_var_indices(ctx, vp, &exprs, old_indices.as_ref())
}

fn merge_phi_versions(ctx: &mut Ctx, ssa: &SFormsConstructor, exprs: &[ExprId]) -> Result<()> {
  let phi = &ssa.ssa()?.phi;
  if phi.is_empty() {
    return Ok(());
  }
  // collect phi versions
  let mut lst: Vec<HashSet<VarVersionPair>> = Vec::new();
  for (key, versions) in phi {
    let mut set: HashSet<VarVersionPair> = HashSet::new();
    set.insert(*key);
    for version in versions {
      set.insert(VarVersionPair::new(key.var, *version));
    }

    let mut i = lst.len();
    while i > 0 {
      i -= 1;
      let intersects = lst.get(i).map(|tset| tset.iter().any(|p| set.contains(p))).unwrap_or(false);
      if intersects {
        let tset = lst.remove(i);
        set.extend(tset);
      }
    }
    lst.push(set);
  }

  let mut phi_versions: HashMap<VarVersionPair, i32> = HashMap::new();
  for set in &lst {
    let min = set.iter().map(|p| p.version).min().unwrap_or(i32::MAX);
    for paar in set {
      phi_versions.insert(*paar, min);
    }
  }

  for &expr in exprs {
    if let Some(v) = ctx.em(expr)?.as_var_mut() {
      if let Some(version) = phi_versions.get(&v.var_version_pair()) {
        v.version = *version;
      }
    }
  }
  Ok(())
}

fn eliminate_non_java_types(ctx: &mut Ctx, vp: VarProcId) -> Result<()> {
  let t = tp_mut(ctx, vp)?;
  for (pair, ty) in &mut t.lower_bounds {
    if ty.type_ == CodeType::ByteChar || ty.type_ == CodeType::ShortChar {
      *ty = if t.upper_bounds.get(pair).is_some_and(|m| m.type_ == CodeType::Char) {
        VARTYPE_CHAR
      } else if ty.type_ == CodeType::ByteChar {
        VARTYPE_BYTE
      } else {
        VARTYPE_SHORT
      };
    } else if ty.type_ == CodeType::Null {
      *ty = VARTYPE_OBJECT;
    }
  }
  Ok(())
}

fn set_new_var_indices(ctx: &mut Ctx, vp: VarProcId, exprs: &[ExprId], old_indices: Option<&HashMap<i32, VarVersionPair>>) -> Result<()> {
  // Only real variables are renumbered. Constants have version -1.
  let mut vvps: Vec<_> = tp(ctx, vp)?.lower_bounds.keys().copied().filter(|pair| pair.version >= 0).collect();
  vvps.sort_unstable();
  let mut map_var_paar = HashMap::with_capacity(vvps.len());
  let mut map_original_var_indices = HashMap::with_capacity(vvps.len());

  for pair in vvps {
    let new_index = if pair.version == 1 { pair.var } else { ctx.next_var_index()? };
    let new_var = VarVersionPair::new(new_index, 0);
    let t = tp_mut(ctx, vp)?;
    for bounds in [&mut t.lower_bounds, &mut t.upper_bounds] {
      if let Some(x) = bounds.get(&pair).cloned() {
        bounds.insert(new_var, x);
      } else {
        bounds.remove(&new_var);
      }
    }
    if let Some(f) = t.map_final_vars.remove(&pair) {
      t.map_final_vars.insert(new_var, f);
    }
    map_var_paar.insert(pair, new_index);
    map_original_var_indices.insert(new_index, pair);
  }

  // Take the table out for the duration of the walk. Only constants need lookups.
  let upper = std::mem::take(&mut tp_mut(ctx, vp)?.upper_bounds);
  let rewritten = exprs.iter().try_for_each(|&expr| -> Result<()> {
    match &mut ctx.em(expr)?.kind {
      ExprKind::Var(v) => {
        if let Some(new_var_index) = map_var_paar.get(&v.var_version_pair()) {
          v.index = *new_var_index;
          v.version = 0;
        }
      }
      ExprKind::Const(c) => {
        if let Some(t) = upper.get(&const_pair(expr)) {
          c.const_type = t.clone();
        }
      }
      _ => {}
    }
    Ok(())
  });
  tp_mut(ctx, vp)?.upper_bounds = upper;
  rewritten?;

  if let Some(old) = old_indices {
    for value in map_original_var_indices.values_mut() {
      *value = old.get(&value.var).copied().unwrap_or(*value);
    }
  }

  if let Some(v) = ctx.varproc_mut(vp)?.var_versions.as_mut() {
    v.map_original_var_indices = map_original_var_indices;
  }
  Ok(())
}

// --------------------------------------------------------------------------
// VarTypeProcessor
// --------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Bound {
  Lower,
  Upper,
}

/// `VarTypeProcessor.calculateVarTypes(root, graph)`
fn calculate_var_types(ctx: &mut Ctx, vp: VarProcId, root: StatId, exprs: &[ExprId], method: &Arc<StructMethod>) -> Result<()> {
  set_init_vars(ctx, vp, root, method)?;

  reset_exprent_types(ctx, exprs)?;

  // Run the variable types process to a fixed point (i.e. until no types change)
  let mut guard = 0usize;
  while !process_var_types(ctx, vp, exprs)? {
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("variable type inference does not terminate"));
    }
  }
  Ok(())
}

fn set_init_vars(ctx: &mut Ctx, vp: VarProcId, root: StatId, method: &Arc<StructMethod>) -> Result<()> {
  let this_var = !method.has_modifier(ACC_STATIC);
  let params = Arc::clone(&ctx.varproc(vp)?.method_descriptor.params);

  if this_var {
    let cl = ctx.cur.class.as_ref().ok_or_else(|| DecompError::illegal_state("Assertion failed: Current class name should not be null"))?;
    let cl_type = VarType::new(CodeType::Object, 0, Some(&cl.qualified_name));
    let t = tp_mut(ctx, vp)?;
    t.lower_bounds.insert(VarVersionPair::new(0, 1), cl_type.clone());
    t.upper_bounds.insert(VarVersionPair::new(0, 1), cl_type);
  }

  let mut var_index = 0;
  for p in params.iter() {
    let pair = VarVersionPair::new(var_index + i32::from(this_var), 1);
    let t = tp_mut(ctx, vp)?;
    t.lower_bounds.insert(pair, p.clone());
    t.upper_bounds.insert(pair, p.clone());
    var_index += p.stack_size;
  }

  // Implicitly defined variables
  let mut stack: VecDeque<StatId> = VecDeque::new();
  stack.push_back(root);

  while let Some(stat) = stack.pop_front() {
    if let Some(vars) = ctx.get_implicitly_defined_vars(stat)? {
      let is_catch = matches!(ctx.s(stat)?.type_, StatementType::TryCatch | StatementType::CatchAll);
      for v in vars {
        let index = ctx.e(v)?.as_var().map(|x| x.index).ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
        let t = var::get_var_type(ctx, v)?;
        let ti = tp_mut(ctx, vp)?;
        ti.lower_bounds.insert(VarVersionPair::new(index, 1), t.clone());
        // This can break processing by immediately setting the upper bound to BOTTOM for record patterns, only do it for catch vars
        if is_catch {
          ti.upper_bounds.insert(VarVersionPair::new(index, 1), t);
        }
      }
    }
    stack.extend(ctx.s(stat)?.stats.as_slice().iter().copied());
  }
  Ok(())
}

/// The analysis should start on a blank slate, with the types set to the bottom type.
fn reset_exprent_types(ctx: &mut Ctx, exprs: &[ExprId]) -> Result<()> {
  for &expr in exprs {
    match &mut ctx.em(expr)?.kind {
      ExprKind::Var(v) => v.var_type = Some(VARTYPE_UNKNOWN),
      ExprKind::Const(c) if c.const_type.type_family == TypeFamily::Integer => {
        let iv = c.int_value()?;
        c.const_type = guess_type(iv, c.bool_permitted);
      }
      _ => {}
    }
  }
  Ok(())
}

// Restart at the first changed bound, exactly as in the graph traversal.
fn process_var_types(ctx: &mut Ctx, vp: VarProcId, exprs: &[ExprId]) -> Result<bool> {
  for &expr in exprs {
    if !check_type_expr(ctx, vp, expr)? {
      return Ok(false);
    }
  }
  Ok(true)
}

fn check_type_expr(ctx: &mut Ctx, vp: VarProcId, exprent: ExprId) -> Result<bool> {
  if let Some(c) = ctx.e(exprent)?.as_const() {
    if c.const_type.type_family.int_or_bool() {
      // boolean or integer
      let pair = const_pair(exprent);
      let ct = c.const_type.clone();
      let t = tp_mut(ctx, vp)?;
      t.lower_bounds.entry(pair).or_insert(ct);
    }
  }

  let result = check_expr_type_bounds(ctx, exprent)?;

  let mut res = true;
  if let Some(result) = result {
    for (e, t) in result.upper_bounds {
      change_exprent_type(ctx, vp, e, t, Bound::Upper)?;
    }
    for (e, t) in result.lower_bounds {
      res &= change_exprent_type(ctx, vp, e, t, Bound::Lower)?;
    }
  }
  Ok(res)
}

// true -> Do nothing; false -> cancel iteration
fn change_exprent_type(ctx: &mut Ctx, vp: VarProcId, exprent: ExprId, new_type: VarType, bound: Bound) -> Result<bool> {
  let _g = crate::util::depth::guard()?;
  // only what is needed of the expression (no copy of the whole expression)
  enum Shape {
    Const { int_or_bool: bool, int_value: Option<i32> },
    Var(VarVersionPair),
    Assignment(ExprId),
    Function { offset: Option<usize>, operands: smallvec::SmallVec<[ExprId; 4]> },
    Switch,
    Other,
  }
  let shape = match &ctx.e(exprent)?.kind {
    ExprKind::Const(c) => Shape::Const {
      int_or_bool: c.const_type.type_family.int_or_bool(),
      int_value: match c.value {
        crate::structs::consts::ConstValue::Int(i) => Some(i),
        _ => None,
      },
    },
    ExprKind::Var(v) => Shape::Var(v.var_version_pair()),
    ExprKind::Assignment(a) => Shape::Assignment(a.right),
    ExprKind::Function(f) => Shape::Function {
      offset: match f.func_type {
        // FIXME:
        FunctionType::Ternary => Some(1),
        FunctionType::And | FunctionType::Or | FunctionType::Xor => Some(0),
        _ => None,
      },
      operands: f.lst_operands.iter().copied().collect(),
    },
    ExprKind::Switch(_) => Shape::Switch,
    _ => Shape::Other,
  };
  match shape {
    Shape::Const { int_or_bool, int_value } => {
      let mut new_type = new_type;
      if !new_type.type_family.int_or_bool() || !int_or_bool {
        return Ok(true);
      } else if new_type.type_family == TypeFamily::Integer {
        let iv = match int_value {
          Some(i) => i,
          None => return Err(DecompError::class_cast("constant is not an Integer")),
        };
        let min_integer = guess_type(iv, false);
        if min_integer.higher_in_lattice_than(&new_type) {
          new_type = min_integer;
        }
      }
      change_var_exprent_type(ctx, vp, exprent, new_type, bound, const_pair(exprent))
    }
    Shape::Var(pair) => change_var_exprent_type(ctx, vp, exprent, new_type, bound, pair),
    // TODO: do we need to change the left too?
    Shape::Assignment(right) => change_exprent_type(ctx, vp, right, new_type, bound),
    Shape::Function { offset, operands } => {
      let offset = match offset {
        Some(o) => o,
        None => return Ok(true),
      };
      let a = *operands.get(offset).ok_or_else(|| DecompError::index("operand"))?;
      let b = *operands.get(offset + 1).ok_or_else(|| DecompError::index("operand"))?;
      let r1 = change_exprent_type(ctx, vp, a, new_type.clone(), bound)?;
      let r2 = change_exprent_type(ctx, vp, b, new_type, bound)?;
      Ok(r1 & r2)
    }
    Shape::Switch => {
      // Only promote for integers
      if new_type.type_family == TypeFamily::Integer {
        let current = get_expr_type(ctx, exprent)?;
        if new_type.higher_in_lattice_than(&current) {
          if let Some(s) = ctx.em(exprent)?.as_switch_mut() {
            s.type_ = new_type;
          }
          return Ok(false);
        }
      }
      Ok(true)
    }
    Shape::Other => Ok(true),
  }
}

fn change_var_exprent_type(ctx: &mut Ctx, vp: VarProcId, exprent: ExprId, new_type: VarType, bound: Bound, pair: VarVersionPair) -> Result<bool> {
  // For variables, we want to make sure that the lower bound rises and the upper bound falls.
  if bound == Bound::Lower {
    // Attempt to raise the lower bound of the variable
    let current_min_type = tp(ctx, vp)?.lower_bounds.get(&pair).cloned();
    let new_min_type = match &current_min_type {
      None => new_type.clone(),
      Some(cur) if new_type.type_family.is_greater(cur.type_family) => new_type.clone(),
      Some(cur) if new_type.type_family.is_lesser(cur.type_family) => {
        // Going backwards? Early out.
        return Ok(true);
      }
      Some(cur) => VarType::join(cur, &new_type)
        .ok_or_else(|| DecompError::illegal_state("Assertion failed: Trying to raise the minimum type of disjoint variables!"))?,
    };

    tp_mut(ctx, vp)?.lower_bounds.insert(pair, new_min_type.clone());
    if let Some(c) = ctx.em(exprent)?.as_const_mut() {
      c.const_type = new_min_type.clone();
    }

    if let Some(cur) = current_min_type {
      if new_min_type.type_family.is_greater(cur.type_family) || new_min_type.higher_in_lattice_than(&cur) {
        // Made some progress; raised the lower bound of a variable. Restart the analysis with this information.
        return Ok(false);
      }
    }
  } else {
    let current_max_type = tp(ctx, vp)?.upper_bounds.get(&pair).cloned();
    let new_max_type = match &current_max_type {
      None => new_type,
      Some(cur) if new_type.type_family.is_lesser(cur.type_family) => new_type,
      Some(cur) if new_type.type_family.is_greater(cur.type_family) => new_type,
      Some(cur) => VarType::meet(cur, &new_type)
        .ok_or_else(|| DecompError::illegal_state("Assertion failed: Trying to lower the maximum type of disjoint variables!"))?,
    };
    tp_mut(ctx, vp)?.upper_bounds.insert(pair, new_max_type);
  }
  Ok(true)
}
