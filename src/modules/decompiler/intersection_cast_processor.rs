//! Port of `IntersectionCastProcessor`: builds intersection casts (`(A & B) x`).

use crate::code::code_constants::{ACC_ENUM, ACC_INTERFACE, INIT_NAME};
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context::{self, instance_of};
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{ops, FunctionType};
use crate::structs::consts::ConstValue;
use crate::structs::gen::var_type::{CodeType, TypeFamily, VarType};
use crate::util::depth;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VariablePositionKind {
  MethodParameter,
  Casted,
}

#[derive(Debug, Clone, Copy)]
struct VariablePosition {
  position: VariablePositionKind,
  exp: ExprId,
  index: usize,
}

/// `makeIntersectionCasts(root)`
pub fn make_intersection_casts(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  make_intersection_casts_rec(ctx, root, root)
}

fn make_intersection_casts_rec(ctx: &mut Ctx, stat: StatId, root: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut result = false;
  for st in ctx.stats_of(stat)? {
    result |= make_intersection_casts_rec(ctx, st, root)?;
  }
  let exprents = match &ctx.s(stat)?.exprents {
    Some(e) => crate::modules::decompiler::stats::graph::ExprIdList::from_slice(e),
    None => ctx.get_stat_exprents(stat)?,
  };
  for e in exprents {
    result |= make_intersection_casts_expr(ctx, e, root)?;
  }
  Ok(result)
}

fn make_intersection_casts_expr(ctx: &mut Ctx, exp: ExprId, root: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  if ctx.e(exp)?.as_invocation().is_some() {
    if handle_invocation(ctx, exp)? {
      return Ok(true);
    }
  } else if ctx.e(exp)?.as_assignment().is_some() && handle_assignment(ctx, exp, root)? {
    return Ok(true);
  }
  let mut result = false;
  for sub in ops::get_all_exprents(ctx, exp)? {
    result |= make_intersection_casts_expr(ctx, sub, root)?;
  }
  Ok(result)
}

fn type_value(ctx: &Ctx, e: ExprId) -> Result<String> {
  Ok(get_expr_type(ctx, e)?.val().to_string())
}

/// Bounds not supported by the current list of casts.
fn unsupported_bounds(ctx: &Ctx, bounds: Vec<VarType>, types: &[ExprId]) -> Result<Vec<VarType>> {
  let mut type_values = Vec::with_capacity(types.len());
  for t in types {
    type_values.push(type_value(ctx, *t)?);
  }
  Ok(bounds.into_iter().filter(|bound| !type_values.iter().any(|v| instance_of(v, bound.val()))).collect())
}

fn handle_invocation(ctx: &mut Ctx, exp: ExprId) -> Result<bool> {
  let lst_parameters = ctx.e(exp)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an invocation"))?.lst_parameters.clone();
  let mut result = false;
  for (i, parameter) in lst_parameters.iter().enumerate() {
    if !is_valid_cast(ctx, *parameter)? {
      continue;
    }
    let (mut types, inner) = get_casts(ctx, *parameter)?;
    // Checks for any bounds not supported by the current list of casts
    let param_bounds = get_bounds(ctx, exp, i)?;
    let bounds = unsupported_bounds(ctx, param_bounds, &types)?;

    // Checks if the original type supports the remaining bounds
    let inner_value = type_value(ctx, inner)?;
    if !bounds.is_empty() && bounds.iter().all(|b| instance_of(&inner_value, b.val())) {
      let it = get_expr_type(ctx, inner)?;
      types.push(cons::new_const(ctx, it, ConstValue::None, None)?);
    }
    result |= replace_casts(ctx, *parameter, &mut types, inner)?;
  }
  Ok(result)
}

fn handle_assignment(ctx: &mut Ctx, exp: ExprId, root: StatId) -> Result<bool> {
  let (left, assigned) = ctx.e(exp)?.as_assignment().map(|a| (a.left, a.right)).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
  if !ctx.e(left)?.is_var() || !is_valid_cast(ctx, assigned)? {
    return Ok(false);
  }

  let (mut types, inner) = get_casts(ctx, assigned)?;
  let references = find_references(ctx, left, root)?;

  // Convert the variable references into a set of bounds
  let mut bounds: Vec<VarType> = Vec::new();
  for position in references {
    let add = match position.position {
      VariablePositionKind::MethodParameter => get_bounds(ctx, position.exp, position.index)?,
      VariablePositionKind::Casted => {
        let ops_ = ctx.e(position.exp)?.as_function().map(|f| f.lst_operands.clone()).unwrap_or_default();
        if ops_.len() == 2 {
          let op1 = *ops_.get(1).ok_or_else(|| DecompError::index("operand"))?;
          vec![get_expr_type(ctx, op1)?]
        } else {
          Vec::new()
        }
      }
    };
    for b in add {
      if !bounds.contains(&b) {
        bounds.push(b);
      }
    }
  }

  // Checks for any bounds not supported by the current list of casts
  let bounds = unsupported_bounds(ctx, bounds, &types)?;

  // Checks if the original type supports the remaining bounds
  let inner_value = type_value(ctx, inner)?;
  if !bounds.is_empty() && bounds.iter().any(|b| instance_of(&inner_value, b.val())) {
    let it = get_expr_type(ctx, inner)?;
    types.push(cons::new_const(ctx, it, ConstValue::None, None)?);
  }
  if replace_casts(ctx, assigned, &mut types, inner)? {
    // If the casts were replaced make sure that the variable uses "var" instead of a type
    if let Some(v) = ctx.em(left)?.as_var_mut() {
      v.is_intersection_type = true;
    }
    return Ok(true);
  }
  Ok(false)
}

/// Gets the bounds of a type parameter of a parameter of a method
fn get_bounds(ctx: &mut Ctx, exp: ExprId, parameter: usize) -> Result<Vec<VarType>> {
  // `exp.getDesc()` (caches the method in the expression)
  let method = crate::modules::decompiler::exps::invocation_java::get_desc(ctx, exp)?;
  let gmd = method.as_ref().and_then(|m| m.signature());
  let (method, gmd) = match (method.as_ref(), gmd.as_deref()) {
    (Some(m), Some(g)) => (m, g),
    _ => return Ok(Vec::new()),
  };
  let sctx = decompiler_context::struct_context().ok_or_else(|| DecompError::null("no struct context"))?;
  let owner = sctx.get_class(&method.class_qualified_name).ok_or_else(|| DecompError::null(format!("class {} not found", method.class_qualified_name)))?;
  let start = if owner.has_modifier(ACC_ENUM) && method.name == INIT_NAME { 2 } else { 0 };
  let index = parameter as i64 - start;
  let t = usize::try_from(index)
    .ok()
    .and_then(|i| gmd.parameter_types.get(i))
    .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index, gmd.parameter_types.len())))?;
  if t.type_ == CodeType::GenVar {
    if let Some(pos) = gmd.type_parameters.iter().position(|p| Some(p.as_str()) == t.value.as_deref()) {
      return gmd.type_parameter_bounds.get(pos).cloned().ok_or_else(|| DecompError::index("type parameter bound index"));
    }
  }
  Ok(Vec::new())
}

/// Searches for where a variable is referenced and returns the context
fn find_references(ctx: &Ctx, var_exp: ExprId, root: StatId) -> Result<Vec<VariablePosition>> {
  let mut list = Vec::new();
  find_references_rec(ctx, var_exp, root, &mut list)?;
  Ok(list)
}

fn find_references_rec(ctx: &Ctx, var_exp: ExprId, stat: StatId, list: &mut Vec<VariablePosition>) -> Result<()> {
  let _g = depth::guard()?;
  for s in ctx.stats_of(stat)? {
    find_references_rec(ctx, var_exp, s, list)?;
  }
  let exprents = match &ctx.s(stat)?.exprents {
    Some(e) => crate::modules::decompiler::stats::graph::ExprIdList::from_slice(e),
    None => ctx.get_stat_exprents(stat)?,
  };
  for e in exprents {
    find_references_expr(ctx, var_exp, e, list)?;
  }
  Ok(())
}

fn var_pair(ctx: &Ctx, e: ExprId) -> Result<Option<crate::modules::decompiler::vars::var_version_pair::VarVersionPair>> {
  Ok(ctx.e(e)?.as_var().map(|v| v.var_version_pair()))
}

fn find_references_expr(ctx: &Ctx, var_exp: ExprId, exp: ExprId, list: &mut Vec<VariablePosition>) -> Result<()> {
  let _g = depth::guard()?;
  let pair = var_pair(ctx, var_exp)?;
  if let Some(inv) = ctx.e(exp)?.as_invocation() {
    for (i, parameter) in inv.lst_parameters.iter().enumerate() {
      if ctx.e(*parameter)?.is_var() && var_pair(ctx, *parameter)? == pair {
        list.push(VariablePosition { position: VariablePositionKind::MethodParameter, exp, index: i });
      }
    }
  } else if let Some(func) = ctx.e(exp)?.as_function() {
    if func.func_type == FunctionType::Cast {
      let op0 = func.operand(0)?;
      if ctx.e(op0)?.is_var() && var_pair(ctx, op0)? == pair {
        list.push(VariablePosition { position: VariablePositionKind::Casted, exp, index: usize::MAX });
      }
    }
  }
  for sub in ops::get_all_exprents(ctx, exp)? {
    find_references_expr(ctx, var_exp, sub, list)?;
  }
  Ok(())
}

/// Gets the list of casts done and gets the original exprent
fn get_casts(ctx: &Ctx, exp: ExprId) -> Result<(Vec<ExprId>, ExprId)> {
  let mut types = Vec::new();
  let mut inner = exp;
  let mut guard = 0usize;
  while is_valid_cast(ctx, inner)? {
    let f = ctx.e(inner)?.as_function().ok_or_else(|| DecompError::class_cast("not a function"))?;
    types.push(f.operand(1)?);
    inner = f.operand(0)?;
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("cyclic cast chain"));
    }
  }
  Ok((types, inner))
}

fn is_valid_cast(ctx: &Ctx, e: ExprId) -> Result<bool> {
  if let Some(cast) = ctx.e(e)?.as_function() {
    if cast.func_type == FunctionType::Cast && cast.lst_operands.len() == 2 {
      let t = get_expr_type(ctx, cast.operand(1)?)?;
      // Intersection casts cannot include arrays
      return Ok(t.type_family == TypeFamily::Object && t.array_dim == 0);
    }
  }
  Ok(false)
}

fn replace_casts(ctx: &mut Ctx, cast: ExprId, types: &mut Vec<ExprId>, inner: ExprId) -> Result<bool> {
  if types.len() <= 1 {
    return Ok(false);
  }
  // Reorders the list of types to make sure that the class is always first
  let sctx = decompiler_context::struct_context().ok_or_else(|| DecompError::null("no struct context"))?;
  let mut non_interface: Option<ExprId> = None;
  for t in types.iter() {
    let value = type_value(ctx, *t)?;
    if let Some(clazz) = sctx.get_class(&value) {
      if !clazz.has_modifier(ACC_INTERFACE) {
        if non_interface.is_none() {
          non_interface = Some(*t);
        } else {
          return Ok(false);
        }
      }
    }
  }
  if let Some(ni) = non_interface {
    // List.indexOf uses equals
    let mut pos = None;
    for (i, t) in types.iter().enumerate() {
      if ops::equals(ctx, *t, ni)? {
        pos = Some(i);
        break;
      }
    }
    let pos = pos.ok_or_else(|| DecompError::index("Index -1 out of bounds"))?;
    types.remove(pos);
    types.insert(0, ni);
  }
  // Replaces the operands of the cast with the casted exprent and the list of needed casts
  if let Some(f) = ctx.em(cast)?.as_function_mut() {
    f.lst_operands.clear();
    f.lst_operands.push(inner);
    f.lst_operands.extend(types.iter().copied());
  }
  Ok(true)
}
