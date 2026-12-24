//! Port of `DecHelper`: structural checks used while building statements.

use foldhash::HashSet;

use crate::util::IndexSet;

use crate::error::Result;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::StatId;
use crate::modules::decompiler::stat_edge::{TYPE_EXCEPTION, TYPE_REGULAR};
use crate::modules::decompiler::stats::{EdgeDirection, LastBasicType, StatementType, STATEDGE_DIRECT_ALL};

/// `checkStatementExceptions(lst)`
pub fn check_statement_exceptions(ctx: &Ctx, lst: &[StatId]) -> Result<bool> {
  // With no outgoing exception edges the handler sets are empty. Only
  // a non-head node entered by an exception can prevent this merge.
  let mut has_handlers = false;
  let mut entered_by_exception = false;
  for (i, &stat) in lst.iter().enumerate() {
    let s = ctx.s(stat)?;
    if !s.succ_edges.get(TYPE_EXCEPTION).is_empty() {
      has_handlers = true;
      break;
    }
    entered_by_exception |= i != 0 && !s.pred_edges.get(TYPE_EXCEPTION).is_empty();
  }
  if !has_handlers {
    return Ok(!entered_by_exception);
  }

  let all: HashSet<StatId> = lst.iter().copied().collect();
  let mut handlers: IndexSet<StatId> = IndexSet::default();
  let mut intersection: Option<IndexSet<StatId>> = None;

  for stat in lst {
    let mut set_new: IndexSet<StatId> = ctx.get_neighbours_set(*stat, TYPE_EXCEPTION, EdgeDirection::Forward)?;
    match &mut intersection {
      None => intersection = Some(set_new),
      Some(inter) => {
        let interclone: Vec<StatId> = inter.iter().copied().filter(|s| !set_new.contains(s)).collect();
        inter.retain(|s| set_new.contains(s));
        set_new.retain(|s| !inter.contains(s));
        handlers.extend(interclone);
        handlers.extend(set_new);
      }
    }
  }

  for stat in &handlers {
    if !all.contains(stat) {
      return Ok(false);
    }
    for pred in ctx.get_neighbours(*stat, TYPE_EXCEPTION, EdgeDirection::Backward)? {
      if !all.contains(&pred) {
        return Ok(false);
      }
    }
  }

  // check for other handlers (excluding head)
  for stat in lst.iter().skip(1) {
    if !ctx.s(*stat)?.pred_edges.get(TYPE_EXCEPTION).is_empty() && !handlers.contains(stat) {
      return Ok(false);
    }
  }
  Ok(true)
}

/// `isChoiceStatement(head, lst)`: on success `lst` holds `post` first, then the branches
/// and the head.
pub fn is_choice_statement(ctx: &Ctx, head: StatId, lst: &mut Vec<Option<StatId>>) -> Result<bool> {
  let mut post: Option<StatId> = None;
  let mut set_dest: IndexSet<StatId> = ctx.get_neighbours_set(head, TYPE_REGULAR, EdgeDirection::Forward)?;

  if set_dest.contains(&head) {
    return Ok(false);
  }

  loop {
    lst.clear();
    let mut repeat = false;

    if let Some(p) = post {
      set_dest.shift_remove(&p);
    }

    for &stat in &set_dest {
      if ctx.s(stat)?.last_basic_type != LastBasicType::General {
        if post.is_none() {
          post = Some(stat);
          repeat = true;
          break;
        } else {
          return Ok(false);
        }
      }

      // At most one distinct predecessor besides the head is allowed.
      // Keep scanning after the second one, since a self-loop always fails.
      let mut predecessor = None;
      let mut invalid = false;
      for &id in ctx.s(stat)?.pred_edges.get(TYPE_REGULAR) {
        let pred = ctx.edge(id)?.source;
        if pred == head {
          continue;
        }
        if pred == stat {
          return Ok(false);
        }
        invalid |= predecessor.is_some_and(|p| p != pred) || !set_dest.contains(&pred);
        predecessor = Some(pred);
      }
      if invalid {
        if post.is_none() {
          post = Some(stat);
          repeat = true;
          break;
        } else {
          return Ok(false);
        }
      } else if let Some(mut pred) = predecessor {
        let mut guard = 0usize;
        while lst.contains(&Some(pred)) {
          guard += 1;
          if guard > ctx.arena.stats.len() + 1 {
            return Ok(false);
          }
          let mut previous = None;
          for &edge in ctx.s(pred)?.pred_edges.get(TYPE_REGULAR) {
            let source = ctx.edge(edge)?.source;
            if source != head {
              previous = Some(source);
              break;
            }
          }
          let Some(previous) = previous else { break };
          pred = previous;
          if pred == stat {
            return Ok(false); // loop found
          }
        }
      }

      // succs
      let lst_edges = ctx.get_successor_edge_view(stat, STATEDGE_DIRECT_ALL)?;
      if lst_edges.len() > 1 {
        for &id in lst_edges {
          if set_dest.contains(&ctx.edge(id)?.destination) {
            return Ok(false);
          }
        }
        if post.is_none() {
          post = Some(stat);
          repeat = true;
          break;
        } else {
          return Ok(false);
        }
      } else if let Some(&id) = lst_edges.first() {
        let edge = ctx.edge(id)?;
        if edge.type_ == TYPE_REGULAR {
          let statd = edge.destination;
          if head == statd {
            return Ok(false);
          }
          if post != Some(statd) && !set_dest.contains(&statd) {
            if post.is_some() {
              return Ok(false);
            } else {
              let set = ctx.get_neighbours_set(statd, TYPE_REGULAR, EdgeDirection::Backward)?;
              if set.len() > 1 {
                post = Some(statd);
                repeat = true;
                break;
              } else {
                return Ok(false);
              }
            }
          }
        }
      }

      lst.push(Some(stat));
    }

    if !repeat {
      break;
    }
  }

  lst.push(Some(head));
  if let Some(pos) = lst.iter().position(|s| *s == post) {
    lst.remove(pos);
  }
  lst.insert(0, post);
  Ok(true)
}

/// `getUniquePredExceptions(head)`: catch blocks reachable from head with a single exception predecessor.
pub fn get_unique_pred_exceptions(ctx: &Ctx, head: StatId) -> Result<IndexSet<StatId>> {
  let mut keep = IndexSet::default();
  for &edge in ctx.get_successor_edge_view(head, TYPE_EXCEPTION)? {
    let handler = ctx.edge(edge)?.destination;
    if ctx.s(handler)?.pred_edges.get(TYPE_EXCEPTION).len() <= 1 {
      keep.insert(handler);
    }
  }
  Ok(keep)
}

/// `invalidHeadMerge(head)`
pub fn invalid_head_merge(ctx: &Ctx, head: StatId) -> Result<bool> {
  // Don't build a trycatch around a loop-head if statement, as we know that DoStatement should be built first.
  // Since CatchStatement's isHead is run after DoStatement's, we can assume that a loop was not able to be built.
  if decompiler_context::get_option(prefs::TRY_LOOP_FIX) {
    if let Some(ifhead) = find_if_head(ctx, head)? {
      let first = ctx.first(ifhead)?;
      if ctx.s(head)?.continue_set.contains(&first) {
        return Ok(true);
      }
    }
  }
  Ok(false)
}

fn find_if_head(ctx: &Ctx, head: StatId) -> Result<Option<StatId>> {
  let mut h = Some(head);
  let mut guard = 0usize;
  while let Some(cur) = h {
    let s = ctx.s(cur)?;
    if s.type_ == StatementType::If {
      return Ok(Some(cur));
    }
    if s.type_ != StatementType::Sequence {
      return Ok(None);
    }
    h = s.first;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Ok(None);
    }
  }
  Ok(None)
}
