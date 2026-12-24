//! The `Pattern` interface (implemented by `VarExprent` and `PatternExprent`).

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::modules::decompiler::exps::ExprKind;

/// `Pattern.getPatternVars()`: the variables bound by a pattern.
///
/// Fails with an `IllegalStateException` (like `ValidationHelper.assertTrue`) when the
/// expression is not a pattern.
pub fn get_pattern_vars(ctx: &Ctx, id: ExprId) -> Result<Vec<ExprId>> {
  let mut vars = Vec::new();
  let mut stack = vec![id];
  // depth first, left to right: process children in reverse push order
  while let Some(cur) = stack.pop() {
    match &ctx.e(cur)?.kind {
      ExprKind::Var(_) => vars.push(cur),
      ExprKind::Pattern(p) => {
        for e in p.exprents.iter().rev() {
          stack.push(*e);
        }
      }
      _ => return Err(DecompError::illegal_state("Assertion failed: Illegal input in PatternExprent")),
    }
  }
  Ok(vars)
}

/// `instanceof Pattern`
pub fn is_pattern(ctx: &Ctx, id: ExprId) -> Result<bool> {
  Ok(matches!(ctx.e(id)?.kind, ExprKind::Var(_) | ExprKind::Pattern(_)))
}
