//! `IfExprent` behaviour.

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::FunctionType;

/// `getCondition()`
pub fn condition(ctx: &Ctx, id: ExprId) -> Result<ExprId> {
  Ok(ctx.e(id)?.as_if().ok_or_else(|| DecompError::class_cast("not an IfExprent"))?.condition)
}

/// `negateIf()`: wraps the condition into a boolean negation.
pub fn negate_if(ctx: &mut Ctx, id: ExprId) -> Result<ExprId> {
  let cond = condition(ctx, id)?;
  let bytecode = ctx.e(cond)?.bytecode.clone();
  let neg = cons::new_function1(ctx, FunctionType::BoolNot, cond, bytecode.as_ref());
  if let Some(i) = ctx.em(id)?.as_if_mut() {
    i.condition = neg;
  }
  Ok(id)
}
