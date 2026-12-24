//! Port of `ClearStructHelper`.

use std::collections::VecDeque;

use crate::error::Result;
use crate::ir::ctx::Ctx;
use crate::ir::StatId;

/// `clearStatements(root)`: clears the temporary information of all statements.
pub fn clear_statements(ctx: &mut Ctx, root: StatId) -> Result<()> {
  let mut stack: VecDeque<StatId> = VecDeque::new();
  stack.push_back(root);

  while let Some(stat) = stack.pop_front() {
    ctx.clear_temp_information(stat)?;
    stack.extend(ctx.stats_of(stat)?);
  }
  Ok(())
}
