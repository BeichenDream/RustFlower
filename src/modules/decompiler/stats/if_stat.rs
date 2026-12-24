//! `IfStatement` instance methods that restructure the statement.

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::StatId;
use crate::modules::decompiler::exps::{if_, ops};
use crate::modules::decompiler::stats::{StatementType, IFTYPE_IF, IFTYPE_IFELSE};

fn is_empty_basic_block(ctx: &Ctx, stat: StatId) -> Result<bool> {
  let s = ctx.s(stat)?;
  Ok(s.type_ == StatementType::BasicBlock && matches!(&s.exprents, Some(e) if e.is_empty()))
}

/// `fixIfInvariantEmptyElseBranch()`: `if(){...}else{;}` -> `if(){...}`
pub fn fix_if_invariant_empty_else_branch(ctx: &mut Ctx, this: StatId) -> Result<()> {
  let d = ctx.s(this)?.as_if().cloned().ok_or_else(|| DecompError::class_cast("not an IfStatement"))?;
  if d.iftype != IFTYPE_IFELSE {
    return Ok(());
  }
  let else_stat = d.elsestat.ok_or_else(|| DecompError::null("if-else statement without else branch"))?;
  if !is_empty_basic_block(ctx, else_stat)? {
    return Ok(());
  }

  // Degrade to an if statement
  let eid = ctx.s(else_stat)?.id;
  ctx.sm(this)?.stats.remove_with_key(&eid);

  if let Some(dm) = ctx.sm(this)?.as_if_mut() {
    dm.iftype = IFTYPE_IF;
    dm.elsestat = None;
  }

  // remove the if head -> elseStat edge
  let first = ctx.first(this)?;
  if let Some(ee) = d.elseedge {
    ctx.remove_successor(first, ee)?;
  }
  if let Some(dm) = ctx.sm(this)?.as_if_mut() {
    dm.elseedge = None;
  }

  let next_edge = ctx.get_first_successor(else_stat)?;
  if ctx.get_all_successor_edges(this)?.is_empty() {
    // No need to check the type, if the if didn't have any successors, the edge can't be a break edge with this
    // as the closure
    ctx.edge_change_source(next_edge, this)?;
  } else {
    // no need to change the edge, just deleting the outgoing edge from the elseStat is enough
    ctx.edge_remove(next_edge)?;
  }
  Ok(())
}

/// `fixIfInvariantEmptyIfBranch()`: `if(){;}else{...}` -> `if(!){...}`
pub fn fix_if_invariant_empty_if_branch(ctx: &mut Ctx, this: StatId) -> Result<()> {
  let d = ctx.s(this)?.as_if().cloned().ok_or_else(|| DecompError::class_cast("not an IfStatement"))?;
  let if_stat = match d.ifstat {
    // a missing if branch should be a different fix
    Some(i) if d.iftype == IFTYPE_IFELSE => i,
    _ => return Ok(()),
  };
  if !is_empty_basic_block(ctx, if_stat)? {
    return Ok(());
  }

  // move else to the if position
  let iid = ctx.s(if_stat)?.id;
  ctx.sm(this)?.stats.remove_with_key(&iid);

  if let Some(dm) = ctx.sm(this)?.as_if_mut() {
    dm.iftype = IFTYPE_IF;
    dm.ifstat = d.elsestat;
    dm.elsestat = None;
  }

  // remove the if head -> ifStat edge
  let first = ctx.first(this)?;
  if let Some(ie) = d.ifedge {
    ctx.remove_successor(first, ie)?;
  }

  if let Some(dm) = ctx.sm(this)?.as_if_mut() {
    dm.ifedge = d.elseedge;
    dm.elseedge = None;
  }

  let next_edge = ctx.get_first_successor(if_stat)?;
  if ctx.get_all_successor_edges(this)?.is_empty() {
    // Make the ifStat -> next edge point from the if statement to the next statement
    ctx.edge_change_source(next_edge, this)?;
  } else {
    // no need to change the edge, just deleting the outgoing edge from the ifstat is enough
    ctx.edge_remove(next_edge)?;
  }

  // negate head expression
  let head = d.head.ok_or_else(|| DecompError::null("if statement without head"))?;
  let copy = ops::copy(ctx, head)?;
  let negated = if_::negate_if(ctx, copy)?;
  if let Some(dm) = ctx.sm(this)?.as_if_mut() {
    dm.negated = !dm.negated;
    dm.head = Some(negated);
  }
  Ok(())
}
