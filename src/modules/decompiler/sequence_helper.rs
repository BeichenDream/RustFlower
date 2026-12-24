//! Port of `SequenceHelper`: condensing nested and single-element sequences.

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, StatId};
use crate::modules::decompiler::exps::ops;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK, TYPE_FINALLYEXIT, TYPE_REGULAR};
use crate::modules::decompiler::stats::{EdgeDirection, StatementType};
use crate::util::depth;

/// `condenseSequences(root)`
pub fn condense_sequences(ctx: &mut Ctx, root: StatId) -> Result<()> {
  condense_sequences_rec(ctx, root)
}

fn condense_sequences_rec(ctx: &mut Ctx, stat: StatId) -> Result<()> {
  let _g = depth::guard()?;
  let mut stat = stat;

  if ctx.s(stat)?.type_ == StatementType::Sequence {
    let mut lst: Vec<StatId> = ctx.stats_of(stat)?.into_vec();
    let mut unfolded = false;

    // unfold blocks
    let mut i: isize = 0;
    while (i as usize) < lst.len() {
      let iu = i as usize;
      let st = *lst.get(iu).ok_or_else(|| DecompError::index("sequence index"))?;
      if ctx.s(st)?.type_ == StatementType::Sequence {
        remove_empty_statements(ctx, st)?;

        let is_last = iu == lst.len() - 1;
        let disbandable = if is_last {
          true
        } else {
          let next = *lst.get(iu + 1).ok_or_else(|| DecompError::index("sequence index"))?;
          is_sequence_disbandable(ctx, st, next)?
        };

        if disbandable {
          // move predecessors
          let first = ctx.first(st)?;
          for edge in ctx.get_all_predecessor_edges(st)? {
            ctx.remove_predecessor(st, edge)?;
            ctx.change_edge_node(EdgeDirection::Forward, edge, first)?;
            ctx.add_predecessor(first, edge)?;
          }

          // move successors
          let last = *ctx.s(st)?.stats.get_last()?;
          if ctx.get_all_successor_edges(last)?.is_empty() && !is_last {
            let next = *lst.get(iu + 1).ok_or_else(|| DecompError::index("sequence index"))?;
            ctx.add_new_successor(last, StatEdge::new(TYPE_REGULAR, last, next))?;
          } else {
            for edge in ctx.get_all_successor_edges(last)? {
              if is_last {
                if ctx.edge(edge)?.closure == Some(st) {
                  ctx.add_labeled_edge(stat, edge)?;
                }
              } else {
                let source = ctx.edge(edge)?.source;
                ctx.change_edge_type(source, EdgeDirection::Forward, edge, TYPE_REGULAR)?;
                let closure = match ctx.edge(edge)?.closure {
                  Some(c) => c,
                  None => {
                    return Err(DecompError::illegal_state(format!(
                      "Closure is null for edge {} in statement {}",
                      edge,
                      ctx.s(last)?
                    )))
                  }
                };
                ctx.sm(closure)?.label_edges.shift_remove(&edge);
                ctx.edge_mut(edge)?.closure = None;
              }
            }
          }

          for edge in ctx.get_all_successor_edges(st)? {
            ctx.remove_successor(st, edge)?;
          }

          let last_is_basic = ctx.s(last)?.type_ == StatementType::BasicBlock;
          for edge in ctx.s(st)?.label_edges.iter().copied().collect::<Vec<EdgeId>>() {
            if ctx.edge(edge)?.source != last {
              if last_is_basic {
                // Basic block cannot support labels so we add to the new top level sequence
                ctx.add_labeled_edge(stat, edge)?;
              } else {
                ctx.add_labeled_edge(last, edge)?;
              }
            }
          }

          lst.remove(iu);
          let children = ctx.stats_of(st)?;
          for (k, c) in children.into_iter().enumerate() {
            lst.insert(iu + k, c);
          }
          i -= 1;

          clear_closure(ctx, st, st)?;

          unfolded = true;
        }
      }
      i += 1;
    }

    if unfolded {
      let sequence = ctx.new_sequence(&lst)?;
      ctx.set_all_parent(sequence)?;

      let parent = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("sequence without parent"))?;
      ctx.replace_statement(parent, stat, sequence)?;

      stat = sequence;
    }
  }

  // sequence consisting of one statement -> disband
  if ctx.s(stat)?.type_ == StatementType::Sequence {
    remove_empty_statements(ctx, stat)?;

    if ctx.s(stat)?.stats.len() == 1 {
      let st = ctx.first(stat)?;

      let mut ok = !ctx.has_any_successor(st)?;
      if !ok {
        let edge = ctx.get_first_successor(st)?;

        ok = !ctx.has_any_successor(stat)?;
        if !ok {
          let statedge = ctx.get_first_successor(stat)?;
          ok = ctx.edge(edge)?.destination == ctx.edge(statedge)?.destination;

          if ok {
            ctx.remove_successor(st, edge)?;
          }
        }
      }

      if ok {
        let parent = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("sequence without parent"))?;
        ctx.replace_statement(parent, stat, st)?;
        stat = st;
      }
    }
  }

  // replace flat statements with synthetic basic blocks
  'outer: loop {
    for st in ctx.stats_of(stat)? {
      let s = ctx.s(st)?;
      if (s.stats.is_empty() || s.exprents.is_some()) && s.type_ != StatementType::BasicBlock {
        destroy_and_flatten_statement(ctx, st)?;
        continue 'outer;
      }
    }
    break;
  }

  // recursion
  let mut i = 0usize;
  while i < ctx.s(stat)?.stats.len() {
    let child = *ctx.s(stat)?.stats.at(i)?;
    condense_sequences_rec(ctx, child)?;
    i += 1;
  }
  Ok(())
}

/// `clearClosure(stat, clear)`: removes references to closures in the given statement.
pub fn clear_closure(ctx: &mut Ctx, stat: StatId, clear: StatId) -> Result<()> {
  let _g = depth::guard()?;
  for edge in ctx.get_all_successor_edges(stat)? {
    if ctx.edge(edge)?.closure == Some(clear) {
      ctx.sm(clear)?.label_edges.shift_remove(&edge);
      ctx.edge_mut(edge)?.closure = None;
    }
  }

  for st in ctx.stats_of(stat)? {
    clear_closure(ctx, st, clear)?;
  }
  Ok(())
}

fn is_sequence_disbandable(ctx: &Ctx, block: StatId, next: StatId) -> Result<bool> {
  let last = *ctx.s(block)?.stats.get_last()?;
  if ctx.has_any_successor(last)? {
    let first = ctx.get_first_successor(last)?;
    if ctx.edge(first)?.destination != next {
      return Ok(false);
    }
  }

  for edge in ctx.get_predecessor_edges(next, TYPE_BREAK)? {
    let source = ctx.edge(edge)?.source;
    if last != source && !ctx.contains_statement_strict(last, source)? {
      return Ok(false);
    }
  }
  Ok(true)
}

fn remove_empty_statements(ctx: &mut Ctx, sequence: StatId) -> Result<()> {
  if ctx.s(sequence)?.stats.len() <= 1 {
    return Ok(());
  }

  merge_flat_statements(ctx, sequence)?;

  loop {
    let mut found = false;

    for st in ctx.stats_of(sequence)? {
      let is_empty_block = matches!(&ctx.s(st)?.exprents, Some(e) if e.is_empty());
      if !is_empty_block {
        continue;
      }

      if !ctx.has_any_successor(st)? {
        let lst_breaks = ctx.get_predecessor_edges(st, TYPE_BREAK)?;
        if lst_breaks.is_empty() {
          for edge in ctx.get_all_predecessor_edges(st)? {
            let source = ctx.edge(edge)?.source;
            ctx.remove_successor(source, edge)?;
          }
          found = true;
        }
      } else {
        let sucedge = ctx.get_first_successor(st)?;
        let (stype, sdest, sclosure) = {
          let e = ctx.edge(sucedge)?;
          (e.type_, e.destination, e.closure)
        };
        if stype != TYPE_FINALLYEXIT {
          ctx.remove_successor(st, sucedge)?;

          for edge in ctx.get_all_predecessor_edges(st)? {
            let source = ctx.edge(edge)?.source;
            if stype != TYPE_REGULAR {
              ctx.change_edge_type(source, EdgeDirection::Forward, edge, stype)?;
            }

            ctx.remove_predecessor(st, edge)?;
            ctx.change_edge_node(EdgeDirection::Forward, edge, sdest)?;
            ctx.add_predecessor(sdest, edge)?;

            if let Some(c) = sclosure {
              ctx.add_labeled_edge(c, edge)?;
            }
          }

          for edge in ctx.s(st)?.label_edges.iter().copied().collect::<Vec<EdgeId>>() {
            if ctx.edge(edge)?.closure == Some(st) {
              ctx.edge_mut(edge)?.closure = None;
            }
          }

          found = true;
        }
      }

      if found {
        let id = ctx.s(st)?.id;
        ctx.sm(sequence)?.stats.remove_with_key(&id);
        break;
      }
    }

    if !found {
      break;
    }
  }

  let first = ctx.s(sequence)?.stats.first().copied();
  if let Some(f) = first {
    ctx.sm(sequence)?.first = Some(f);
  }
  Ok(())
}

fn merge_flat_statements(ctx: &mut Ctx, sequence: StatId) -> Result<()> {
  loop {
    let mut next: Option<StatId>;
    let mut current: Option<StatId> = None;
    let mut found = false;

    let stats = ctx.stats_of(sequence)?;
    for i in (0..stats.len()).rev() {
      next = current;
      let cur = *stats.get(i).ok_or_else(|| DecompError::index("sequence index"))?;
      current = Some(cur);

      let cur_exprs = match &ctx.s(cur)?.exprents {
        Some(e) if !e.is_empty() => e.clone(),
        _ => continue,
      };
      let nx = match next {
        Some(n) => n,
        None => continue,
      };

      let target = if ctx.s(nx)?.exprents.is_some() { Some(nx) } else { get_first_exprentlist(ctx, nx)? };
      if let Some(t) = target {
        if let Some(list) = ctx.sm(t)?.exprents.as_mut() {
          let mut merged = cur_exprs;
          merged.append(list);
          *list = merged;
        }
        if let Some(list) = ctx.sm(cur)?.exprents.as_mut() {
          list.clear();
        }
        found = true;
      }
    }

    if !found {
      break;
    }
  }
  Ok(())
}

fn get_first_exprentlist(ctx: &Ctx, stat: StatId) -> Result<Option<StatId>> {
  let mut stat = stat;
  let mut guard = 0usize;
  loop {
    let s = ctx.s(stat)?;
    if s.exprents.is_some() {
      return Ok(Some(stat));
    }
    match s.type_ {
      StatementType::If | StatementType::Sequence | StatementType::Switch | StatementType::Synchronized => {
        stat = s.first.ok_or_else(|| DecompError::null(format!("statement {} has no first", s)))?;
      }
      _ => return Ok(None),
    }
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
}

/// `destroyAndFlattenStatement(stat)`: replaces a statement with a basic block holding a
/// copy of its expressions.
pub fn destroy_and_flatten_statement(ctx: &mut Ctx, stat: StatId) -> Result<StatId> {
  destroy_statement_content(ctx, stat, false)?;

  let bstat = ctx.create_basic_block()?;
  let exprs = match ctx.s(stat)?.exprents.clone() {
    None => Vec::new(),
    Some(list) => ops::copy_list(ctx, &list)?,
  };
  ctx.sm(bstat)?.exprents = Some(exprs);

  let parent = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
  ctx.replace_statement(parent, stat, bstat)?;
  Ok(bstat)
}

/// `destroyStatementContent(stat, self)`
pub fn destroy_statement_content(ctx: &mut Ctx, stat: StatId, self_: bool) -> Result<()> {
  let _g = depth::guard()?;
  for st in ctx.stats_of(stat)? {
    destroy_statement_content(ctx, st, true)?;
  }

  ctx.sm(stat)?.stats.clear();

  if self_ {
    for edge in ctx.get_all_successor_edges(stat)? {
      ctx.remove_successor(stat, edge)?;
    }

    for edge in ctx.get_all_predecessor_edges(stat)? {
      let source = ctx.edge(edge)?.source;
      ctx.remove_successor(source, edge)?;
    }
  }
  Ok(())
}

/// `firstNonSeq(stat)`
pub fn first_non_seq(ctx: &Ctx, stat: StatId) -> Result<StatId> {
  let mut first = match ctx.s(stat)?.first {
    None => return Ok(stat),
    Some(f) => f,
  };
  let mut guard = 0usize;
  while ctx.s(first)?.type_ == StatementType::Sequence {
    first = ctx.first(first)?;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  Ok(first)
}
