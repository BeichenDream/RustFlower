//! `SwitchHeadExprent` behaviour.

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;

/// The effective case values of a switch head (shared with its switch statement if linked).
pub fn case_values(ctx: &Ctx, id: ExprId) -> Result<Vec<Vec<Option<ExprId>>>> {
  let sh = ctx.e(id)?.as_switch_head().ok_or_else(|| DecompError::class_cast("not a SwitchHeadExprent"))?;
  match sh.case_values_from {
    Some(stat) => match ctx.s(stat)?.as_switch() {
      Some(sw) => Ok(sw.case_values.clone()),
      None => Ok(sh.case_values.clone()),
    },
    None => Ok(sh.case_values.clone()),
  }
}
