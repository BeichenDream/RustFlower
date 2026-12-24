//! Port of the used parts of `LowBreakHelper` (`lowBreakLabels` itself is never invoked).

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::StatId;
use crate::modules::decompiler::stat_edge::TYPE_BREAK;
use crate::modules::decompiler::stats::{StatKind, StatementType};

/// `LowBreakHelper.isBreakEdgeLabeled(source, closure)`.
///
/// Unlike the `InlineSingleBlockHelper` variant, the recursion is evaluated before the
/// parent type check, so a closure that is not an ancestor always fails.
pub fn is_break_edge_labeled(ctx: &Ctx, source: StatId, closure: StatId) -> Result<bool> {
  let closure_type = ctx.s(closure)?.type_;
  if closure_type != StatementType::Do && closure_type != StatementType::Switch {
    return Ok(true);
  }
  let mut res = false;
  let mut source = source;
  let mut guard = 0usize;
  loop {
    let parent = ctx.s(source)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
    if parent == closure {
      return Ok(res);
    }
    let pt = ctx.s(parent)?.type_;
    res |= pt == StatementType::Do || pt == StatementType::Switch;
    source = parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
}

/// `getMinClosure(closure, source)`
pub fn get_min_closure(ctx: &Ctx, closure: StatId, source: StatId) -> Result<StatId> {
  let mut closure = closure;
  let mut guard = 0usize;
  loop {
    let mut newclosure: Option<StatId> = None;

    match &ctx.s(closure)?.kind {
      StatKind::Sequence => {
        let last = *ctx.s(closure)?.stats.get_last()?;
        if is_ok_closure(ctx, closure, source, Some(last))? {
          newclosure = Some(last);
        }
      }
      StatKind::If(d) => {
        let (ifstat, elsestat) = (d.ifstat, d.elsestat);
        if is_ok_closure(ctx, closure, source, ifstat)? {
          newclosure = ifstat;
        } else if is_ok_closure(ctx, closure, source, elsestat)? {
          newclosure = elsestat;
        }
      }
      StatKind::TryCatch(_) => {
        for st in ctx.stats_of(closure)? {
          if is_ok_closure(ctx, closure, source, Some(st))? {
            newclosure = Some(st);
            break;
          }
        }
      }
      StatKind::Synchronized(d) => {
        let body = d.body;
        if is_ok_closure(ctx, closure, source, body)? {
          newclosure = body;
        }
      }
      _ => {}
    }

    match newclosure {
      None => break,
      Some(n) => closure = n,
    }
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  Ok(closure)
}

fn is_ok_closure(ctx: &Ctx, closure: StatId, source: StatId, stat: Option<StatId>) -> Result<bool> {
  let stat = match stat {
    Some(s) => s,
    None => return Ok(false),
  };
  if !ctx.contains_statement_strict(stat, source)? {
    return Ok(false);
  }
  let lst = ctx.get_all_successor_edges(stat)?;
  match lst.first() {
    None => Ok(true),
    Some(e) => {
      let edge = ctx.edge(*e)?;
      Ok(edge.closure == Some(closure) && edge.type_ == TYPE_BREAK)
    }
  }
}
