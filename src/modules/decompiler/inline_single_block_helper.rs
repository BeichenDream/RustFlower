//! Port of `InlineSingleBlockHelper`.

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, StatId};
use crate::modules::decompiler::merge_helper;
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK, TYPE_CONTINUE, TYPE_REGULAR};
use crate::modules::decompiler::stats::{switch_stat, EdgeDirection, StatementType, IFTYPE_IF};
use crate::util::depth;

/// `inlineSingleBlocks(root)`
pub fn inline_single_blocks(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  // Make as much progress as possible
  let mut res = false;
  let mut progress = true;
  let mut guard = 0usize;
  while progress {
    progress = inline_single_blocks_rec(ctx, root)?;
    res |= progress;
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("block inlining does not terminate"));
    }
  }

  if res {
    sequence_helper::condense_sequences(ctx, root)?;
  }
  Ok(res)
}

fn inline_single_blocks_rec(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  for st in ctx.stats_of(stat)? {
    res |= inline_single_blocks_rec(ctx, st)?;
  }

  if ctx.s(stat)?.type_ == StatementType::Sequence {
    let mut i = 1usize;
    while i < ctx.s(stat)?.stats.len() {
      if is_inlineable(ctx, stat, i)? {
        inline_block(ctx, stat, i)?;
        return Ok(true);
      }
      i += 1;
    }
  }
  Ok(res)
}

fn inline_block(ctx: &mut Ctx, seq: StatId, index: usize) -> Result<()> {
  let first = *ctx.s(seq)?.stats.at(index)?;
  let pre = *ctx.s(seq)?.stats.at(index - 1)?;
  // single regular edge
  let pre_first = ctx.get_first_successor(pre)?;
  ctx.remove_successor(pre, pre_first)?;

  let edge = *ctx
    .get_predecessor_edges(first, TYPE_BREAK)?
    .first()
    .ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
  let source = ctx.edge(edge)?.source;
  let parent = ctx.s(source)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
  ctx.remove_successor(source, edge)?;

  let mut lst: Vec<StatId> = Vec::new();
  let mut i = ctx.s(seq)?.stats.len();
  while i > index {
    i -= 1;
    let removed = ctx.sm(seq)?.stats.remove(i)?;
    lst.insert(0, removed);
  }

  let parent_is_simple_if = match ctx.s(parent)?.as_if() {
    Some(d) => d.iftype == IFTYPE_IF && ctx.s(parent)?.first == Some(source),
    None => false,
  };

  if parent_is_simple_if {
    let block = ctx.new_sequence(&lst)?;
    ctx.set_all_parent(block)?;

    let newedge = ctx.add_new_successor(source, StatEdge::new(TYPE_REGULAR, source, block))?;
    if let Some(d) = ctx.sm(parent)?.as_if_mut() {
      d.ifedge = Some(newedge);
      d.ifstat = Some(block);
    }

    let bid = ctx.s(block)?.id;
    ctx.sm(parent)?.stats.add_with_key(block, bid);
    ctx.sm(block)?.parent = Some(parent);
  } else {
    lst.insert(0, source);

    let block = ctx.new_sequence(&lst)?;
    ctx.set_all_parent(block)?;

    ctx.replace_statement(parent, source, block)?;

    // LabelHelper.lowContinueLabels not applicable because of forward continue edges
    // do it by hand
    for prededge in ctx.get_predecessor_edges(block, TYPE_CONTINUE)? {
      ctx.remove_predecessor(block, prededge)?;
      ctx.change_edge_node(EdgeDirection::Forward, prededge, source)?;
      ctx.add_predecessor(source, prededge)?;

      ctx.add_labeled_edge(source, prededge)?;
    }

    if ctx.s(parent)?.type_ == StatementType::Switch {
      switch_stat::sort_edges_and_nodes(ctx, parent)?;
    }

    ctx.add_new_successor(source, StatEdge::new(TYPE_REGULAR, source, first))?;

    let last = *ctx.s(block)?.stats.get_last()?;
    if !ctx.has_any_successor(last)? {
      // make sure that the scope of all the break edges are updated correctly
      let label_edges: Vec<EdgeId> = ctx.s(last)?.label_edges.iter().copied().collect();
      for label_edge in label_edges {
        let (t, dest) = {
          let e = ctx.edge(label_edge)?;
          (e.type_, e.destination)
        };
        if t == TYPE_BREAK && merge_helper::is_direct_path(ctx, last, dest)? {
          // find the correct closure
          let mut closure = parent;
          let mut guard = 0usize;
          while !merge_helper::is_direct_path(ctx, closure, dest)? {
            closure = match ctx.s(closure)?.parent {
              Some(p) => p,
              // No valid closure found. Somehow we got inlined in a place where
              // none of our parents have a way to get to the destination, without
              // going through other code first.
              None => return Err(DecompError::illegal_state("Where have we been inlined to?")),
            };
            guard += 1;
            if guard > ctx.arena.stats.len() + 1 {
              return Err(DecompError::illegal_state("cyclic statement tree"));
            }
          }
          ctx.edge_mut(label_edge)?.closure = Some(closure);
          ctx.sm(last)?.label_edges.shift_remove(&label_edge);
        }
      }
    }
  }
  Ok(())
}

fn is_inlineable(ctx: &Ctx, seq: StatId, index: usize) -> Result<bool> {
  let first = *ctx.s(seq)?.stats.at(index)?;
  let pre = *ctx.s(seq)?.stats.at(index - 1)?;

  if ctx.has_basic_succ_edge(pre)? {
    return Ok(false);
  }

  let lst = ctx.get_predecessor_edges(first, TYPE_BREAK)?;

  if lst.len() == 1 {
    let edge = *lst.first().ok_or_else(|| DecompError::index("edge"))?;

    if same_catch_ranges(ctx, edge)? {
      let e = ctx.edge(edge)?;
      if !e.can_inline {
        //Dirty hack, but lets do it!
        return Ok(false);
      }

      if !e.explicit {
        let n = ctx.s(seq)?.stats.len();
        for i in index..n {
          let st = *ctx.s(seq)?.stats.at(i)?;
          if !no_exit_labels(ctx, st, seq)? {
            return Ok(false);
          }
        }
      }

      let source = ctx.edge(edge)?.source;
      if let Some(sp) = ctx.s(source)?.parent {
        if let Some(d) = ctx.s(sp)?.as_switch() {
          // Can't inline into an empty switch statement!
          if d.case_statements.is_empty() {
            return Ok(false);
          }
        }
      }

      let no_pre_successors = !ctx.has_any_successor(pre)?;

      if no_pre_successors {
        // No successors so we can't inline (as we don't know where to go!) [TestInlineNoSuccessor]
        return Ok(false);
      }

      // Has at least 1 successor so we can inline
      return Ok(true);
    }
    // FIXME: count labels properly
  }
  Ok(false)
}

fn same_catch_ranges(ctx: &Ctx, edge: EdgeId) -> Result<bool> {
  let (mut from, to) = {
    let e = ctx.edge(edge)?;
    (e.source, e.destination)
  };

  let mut guard = 0usize;
  loop {
    let parent = ctx.s(from)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
    if ctx.contains_statement_strict(parent, to)? {
      break;
    }

    match ctx.s(parent)?.type_ {
      StatementType::TryCatch | StatementType::CatchAll => {
        if ctx.s(parent)?.first == Some(from) {
          return Ok(false);
        }
      }
      StatementType::Synchronized
        if ctx.s(parent)?.stats.at(1)? == &from => {
          return Ok(false);
        }
      _ => {}
    }

    from = parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  Ok(true)
}

fn no_exit_labels(ctx: &Ctx, block: StatId, sequence: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  for edge in ctx.get_all_successor_edges(block)? {
    let (t, dest) = {
      let e = ctx.edge(edge)?;
      (e.type_, e.destination)
    };
    if t != TYPE_REGULAR && ctx.s(dest)?.type_ != StatementType::DummyExit && !ctx.contains_statement_strict(sequence, dest)? {
      return Ok(false);
    }
  }

  for st in ctx.stats_of(block)? {
    if !no_exit_labels(ctx, st, sequence)? {
      return Ok(false);
    }
  }
  Ok(true)
}

/// `isBreakEdgeLabeled(source, closure)`
pub fn is_break_edge_labeled(ctx: &Ctx, source: StatId, closure: StatId) -> Result<bool> {
  let closure_type = ctx.s(closure)?.type_;
  if closure_type != StatementType::Do && closure_type != StatementType::Switch {
    return Ok(true);
  }
  let mut source = source;
  let mut guard = 0usize;
  loop {
    let parent = match ctx.s(source)?.parent {
      Some(p) => p,
      None => return Err(DecompError::null("statement without parent")),
    };
    if parent == closure {
      return Ok(false);
    }
    let pt = ctx.s(parent)?.type_;
    if pt == StatementType::Do || pt == StatementType::Switch {
      return Ok(true);
    }
    source = parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
}
