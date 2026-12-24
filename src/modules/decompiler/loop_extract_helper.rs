//! Port of `LoopExtractHelper`: extraction of if blocks out of infinite loops.

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, StatId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::{if_, FunctionType};
use crate::modules::decompiler::if_helper::head_exprent;
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK, TYPE_CONTINUE, TYPE_REGULAR};
use crate::modules::decompiler::stats::{DoType, EdgeDirection, StatementType, IFTYPE_IF};
use crate::util::depth;

/// `extractLoops(root)`
pub fn extract_loops(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  let res = extract_loops_rec(ctx, root)? != 0;
  if res {
    sequence_helper::condense_sequences(ctx, root)?;
  }
  Ok(res)
}

fn extract_loops_rec(ctx: &mut Ctx, stat: StatId) -> Result<i32> {
  let _g = depth::guard()?;
  let mut res = false;

  let mut guard = 0usize;
  loop {
    let mut updated = false;

    for st in ctx.stats_of(stat)? {
      let extr = extract_loops_rec(ctx, st)?;
      res |= extr != 0;

      if extr == 2 {
        updated = true;
        break;
      }
    }

    if !updated {
      break;
    }
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("loop extraction does not terminate"));
    }
  }

  if ctx.s(stat)?.type_ == StatementType::Do && extract_loop(ctx, stat)? {
    return Ok(2);
  }

  Ok(if res { 1 } else { 0 })
}

fn looptype(ctx: &Ctx, stat: StatId) -> Result<DoType> {
  ctx.s(stat)?.as_do().map(|d| d.looptype).ok_or_else(|| DecompError::class_cast("not a DoStatement"))
}

fn extract_loop(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  if looptype(ctx, stat)? != DoType::Infinite {
    return Ok(false);
  }

  let mut stats: Vec<StatId> = Vec::new();
  for edge in ctx.s(stat)?.label_edges.iter() {
    let e = ctx.edge(*edge)?;
    if e.type_ != TYPE_CONTINUE && ctx.s(e.destination)?.type_ != StatementType::DummyExit {
      if e.type_ == TYPE_BREAK && is_extern_statement(ctx, stat, e.source, e.source)? {
        stats.push(e.source);
      } else {
        return Ok(false);
      }
    }
  }

  // In this case prioritize first to help the Loop enhancer
  if !stats.is_empty() {
    let parent = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("loop without parent"))?;
    if *ctx.s(parent)?.stats.get_last()? != stat {
      return Ok(false);
    }
  }

  if !extract_first_if(ctx, stat, &stats)? {
    extract_last_if(ctx, stat, &stats)
  } else {
    Ok(true)
  }
}

fn extract_last_if(ctx: &mut Ctx, stat: StatId, stats: &[StatId]) -> Result<bool> {
  // search for an if condition at the end of the loop
  let mut last = ctx.first(stat)?;
  let mut guard = 0usize;
  while ctx.s(last)?.type_ == StatementType::Sequence {
    last = *ctx.s(last)?.stats.get_last()?;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }

  let (iftype, ifstat) = match ctx.s(last)?.as_if() {
    Some(d) => (d.iftype, d.ifstat),
    None => return Ok(false),
  };
  let ifstat = match ifstat {
    Some(i) if iftype == IFTYPE_IF => i,
    _ => return Ok(false),
  };

  let succs = ctx.get_all_successor_edges(last)?;
  let elseedge = match succs.first() {
    Some(e) => *e,
    None => return Ok(false),
  };

  let (et, eclosure) = {
    let e = ctx.edge(elseedge)?;
    (e.type_, e.closure)
  };
  if et != TYPE_CONTINUE || eclosure != Some(stat) {
    return Ok(false);
  }

  let mut set = ctx.get_neighbours_set(stat, TYPE_CONTINUE, EdgeDirection::Backward)?;
  set.shift_remove(&last);

  // no direct continues in a do{}while loop
  if !set.is_empty() || !is_extern_statement(ctx, stat, ifstat, ifstat)? {
    return Ok(false);
  }

  let mut first = ctx.first(stat)?;
  let mut guard = 0usize;
  while ctx.s(first)?.type_ == StatementType::Sequence {
    first = ctx.first(first)?;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  if ctx.s(first)?.type_ == StatementType::Do && looptype(ctx, first)? == DoType::Infinite {
    return Ok(false);
  }

  for s in stats {
    if !ctx.contains_statement(ifstat, *s)? {
      return Ok(false);
    }
  }
  extract_if_block(ctx, stat, last)?;
  Ok(true)
}

/// Extracts if statements out of the first if statement and modifies return -> break <label>
fn extract_first_if(ctx: &mut Ctx, stat: StatId, stats: &[StatId]) -> Result<bool> {
  // search for an if condition at the entrance of the loop
  let mut first = ctx.first(stat)?;
  let mut guard = 0usize;
  while ctx.s(first)?.type_ == StatementType::Sequence {
    first = ctx.first(first)?;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }

  // found an if statement
  let (iftype, ifstat) = match ctx.s(first)?.as_if() {
    Some(d) => (d.iftype, d.ifstat),
    None => return Ok(false),
  };
  let firstif = first;

  let ffirst = ctx.first(firstif)?;
  let head_empty = ctx.s(ffirst)?.exprents.as_ref().ok_or_else(|| DecompError::null("statement without expressions"))?.is_empty();
  if !head_empty {
    return Ok(false);
  }

  let ifstat = match ifstat {
    Some(i) if iftype == IFTYPE_IF => i,
    _ => return Ok(false),
  };

  if is_extern_statement(ctx, stat, ifstat, ifstat)? {
    for s in stats {
      if !ctx.contains_statement(ifstat, *s)? {
        return Ok(false);
      }
    }

    // Extract if block
    extract_if_block(ctx, stat, firstif)?;
    return Ok(true);
  }

  // not extern statement- last viability check to try and produce a viable loopable structure
  if ctx.s(stat)?.stats.len() == 1 {
    let mut continues = ctx.get_successor_edges(ifstat, TYPE_CONTINUE)?;
    if ctx.s(ifstat)?.type_ == StatementType::Sequence {
      let remove_from = *ctx.s(ifstat)?.stats.get_last()?;
      continues.extend(ctx.get_successor_edges(remove_from, TYPE_CONTINUE)?);
    }

    let single_to_loop = match continues.as_slice() {
      [only] => ctx.edge(*only)?.destination == stat,
      _ => false,
    };
    if single_to_loop {
      let mut check = stat;
      let mut guard = 0usize;
      while ctx.get_successor_edges(check, TYPE_REGULAR)?.is_empty() {
        check = match ctx.s(check)?.parent {
          Some(p) => p,
          // Reached top- can't go anywhere
          None => return Ok(false),
        };
        guard += 1;
        if guard > ctx.arena.stats.len() + 1 {
          return Err(DecompError::illegal_state("cyclic statement tree"));
        }
      }

      let reg = *ctx
        .get_successor_edges(check, TYPE_REGULAR)?
        .first()
        .ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
      let dest = ctx.edge(reg)?.destination;
      extract_if_block_into_loop(ctx, stat, firstif, dest)?;
      // TODO: is this correct? (removing the continue from the last statement)
      return Ok(true);
    }
  }
  Ok(false)
}

fn is_extern_statement(ctx: &Ctx, lp: StatId, block: StatId, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  for edge in ctx.get_all_successor_edges(stat)? {
    let dest = ctx.edge(edge)?.destination;
    if ctx.contains_statement(lp, dest)? && !ctx.contains_statement(block, dest)? {
      return Ok(false);
    }
  }

  for st in ctx.stats_of(stat)? {
    if !is_extern_statement(ctx, lp, block, st)? {
      return Ok(false);
    }
  }
  Ok(true)
}

fn if_parts(ctx: &Ctx, ifstat: StatId) -> Result<(StatId, EdgeId)> {
  let d = ctx.s(ifstat)?.as_if().ok_or_else(|| DecompError::class_cast("not an IfStatement"))?;
  let target = d.ifstat.ok_or_else(|| DecompError::null("if statement without body"))?;
  let ifedge = d.ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))?;
  Ok((target, ifedge))
}

/// Moves the body of the if statement to be after the loop, and replaces the body with a break to get to get there
fn extract_if_block(ctx: &mut Ctx, lp: StatId, ifstat: StatId) -> Result<()> {
  // If body is the target we want to extract; edge from head to if body
  let (target, ifedge) = if_parts(ctx, ifstat)?;

  // Remove if body
  if let Some(d) = ctx.sm(ifstat)?.as_if_mut() {
    d.ifstat = None;
  }
  // Add break, remove if statement
  let source = ctx.edge(ifedge)?.source;
  ctx.change_edge_type(source, EdgeDirection::Forward, ifedge, TYPE_BREAK)?;
  ctx.edge_mut(ifedge)?.closure = Some(lp);
  let tid = ctx.s(target)?.id;
  ctx.sm(ifstat)?.stats.remove_with_key(&tid);

  // label the break edge
  ctx.add_labeled_edge(lp, ifedge)?;

  // Lift target statement from inside if statement to neighbor of loop
  // Makes a sequence with loop and target statement and replaces the loop with it
  let block = ctx.new_sequence(&[lp, target])?;
  let parent = ctx.s(lp)?.parent.ok_or_else(|| DecompError::null("loop without parent"))?;
  ctx.replace_statement(parent, lp, block)?;
  ctx.set_all_parent(block)?;

  // Add regular successor from the loop to the extracted block
  ctx.add_new_successor(lp, StatEdge::new(TYPE_REGULAR, lp, target))?;

  // Add label edges to loop from created block
  let label_edges: Vec<EdgeId> = ctx.s(block)?.label_edges.iter().copied().collect();
  for edge in label_edges {
    if ctx.edge(edge)?.type_ == TYPE_CONTINUE || edge == ifedge {
      ctx.add_labeled_edge(lp, edge)?;
    }
  }

  // Find predecessor continues and replace their source from the block to the loop, makes continues from the loop body flow to the proper statement
  for edge in ctx.get_predecessor_edges(block, TYPE_CONTINUE)? {
    let source = ctx.edge(edge)?.source;
    if ctx.contains_statement_strict(lp, source)? {
      ctx.remove_predecessor(block, edge)?;
      ctx.change_edge_node(EdgeDirection::Forward, edge, lp)?;
      ctx.add_predecessor(lp, edge)?;
    }
  }

  let link = ctx.get_predecessor_edges(target, TYPE_BREAK)?;
  if let [only] = link.as_slice() {
    ctx.edge_mut(*only)?.can_inline = false;
  }
  Ok(())
}

/// Moves the body of the if statement to be after the if statement in the loop.
fn extract_if_block_into_loop(ctx: &mut Ctx, lp: StatId, if_stat: StatId, destination: StatId) -> Result<()> {
  // If body is the target we want to extract; edge from head to if body
  let (target, ifedge) = if_parts(ctx, if_stat)?;

  // Remove if body
  if let Some(d) = ctx.sm(if_stat)?.as_if_mut() {
    d.ifstat = None;
  }
  // Add break, remove if statement
  let old_dest = ctx.edge(ifedge)?.destination;
  ctx.remove_predecessor(old_dest, ifedge)?;
  let source = ctx.edge(ifedge)?.source;
  ctx.change_edge_type(source, EdgeDirection::Forward, ifedge, TYPE_BREAK)?;
  ctx.edge_mut(ifedge)?.closure = Some(lp);
  let tid = ctx.s(target)?.id;
  ctx.sm(if_stat)?.stats.remove_with_key(&tid);

  ctx.edge_mut(ifedge)?.destination = destination;
  ctx.add_predecessor(destination, ifedge)?;

  // label the break edge
  ctx.add_labeled_edge(lp, ifedge)?;
  if let Some(d) = ctx.sm(if_stat)?.as_if_mut() {
    d.ifedge = Some(ifedge);
  }

  let seq = ctx.new_sequence(&[if_stat, target])?;
  ctx.replace_with(if_stat, seq)?;
  ctx.set_all_parent(seq)?;

  ctx.add_new_successor(if_stat, StatEdge::new(TYPE_REGULAR, if_stat, target))?;

  let expr = head_exprent(ctx, if_stat)?;
  let cond = if_::condition(ctx, expr)?;
  let neg = cons::new_function1(ctx, FunctionType::BoolNot, cond, None);
  if let Some(i) = ctx.em(expr)?.as_if_mut() {
    i.condition = neg;
  }
  Ok(())
}
