//! Port of `EliminateLoopsHelper`: removal of redundant nested infinite loops.

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::sync::Arc;

use crate::util::IndexSet;

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, StatId};
use crate::modules::decompiler::low_break_helper;
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::simplify_exprents_helper::simplify_stack_vars_statement;
use crate::modules::decompiler::stat_edge::{TYPE_BREAK, TYPE_CONTINUE};
use crate::modules::decompiler::stats::{DoType, StatementType};
use crate::modules::decompiler::try_with_resources_processor;
use crate::structs::struct_class::StructClass;
use crate::util::depth;

/// `eliminateLoops(root, cl)`
pub fn eliminate_loops(ctx: &mut Ctx, root: StatId, cl: &Arc<StructClass>) -> Result<bool> {
  let ret = eliminate_loops_rec(ctx, root)?;

  if ret {
    sequence_helper::condense_sequences(ctx, root)?;

    let mut set_reordered_ifs: HashSet<i32> = HashSet::new();

    // TODO: what problems does SSA being null cause?
    let mut guard = 0usize;
    while simplify_stack_vars_statement(ctx, root, &mut set_reordered_ifs, None, cl, false)? {
      sequence_helper::condense_sequences(ctx, root)?;
      guard += 1;
      if guard > 1_000_000 {
        return Err(DecompError::illegal_state("stack var simplification does not terminate"));
      }
    }
  }
  Ok(ret)
}

fn eliminate_loops_rec(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  for st in ctx.stats_of(stat)? {
    if eliminate_loops_rec(ctx, st)? {
      return Ok(true);
    }
  }
  if ctx.s(stat)?.type_ == StatementType::Do && is_loop_redundant(ctx, stat)? {
    return Ok(true);
  }
  Ok(false)
}

fn is_loop_redundant(ctx: &mut Ctx, lp: StatId) -> Result<bool> {
  if ctx.s(lp)?.as_do().map(|d| d.looptype) != Some(DoType::Infinite) {
    return Ok(false);
  }

  // get parent loop if exists
  let mut parentloop = ctx.s(lp)?.parent;
  let mut guard = 0usize;
  while let Some(p) = parentloop {
    if ctx.s(p)?.type_ == StatementType::Do {
      break;
    }
    parentloop = ctx.s(p)?.parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }

  let parentloop = match parentloop {
    Some(p) => p,
    None => return Ok(false),
  };
  if ctx.get_basichead(parentloop)? != ctx.get_basichead(lp)? {
    return Ok(false);
  }

  // collect relevant break edges
  let mut lst_break_edges: Vec<EdgeId> = Vec::new();
  for edge in ctx.s(lp)?.label_edges.iter() {
    // all break edges are explicit because of LOOP_DO type
    if ctx.edge(*edge)?.type_ == TYPE_BREAK {
      lst_break_edges.push(*edge);
    }
  }

  let loopcontent = ctx.first(lp)?;

  let mut firstok = !ctx.has_any_successor(loopcontent)?;
  if !firstok {
    let edge = ctx.get_first_successor(loopcontent)?;
    let e = ctx.edge(edge)?;
    firstok = e.closure == Some(lp) && e.type_ == TYPE_BREAK;
    if firstok {
      if let Some(pos) = lst_break_edges.iter().position(|x| *x == edge) {
        lst_break_edges.remove(pos);
      }
    }
  }

  if !lst_break_edges.is_empty() {
    if !firstok {
      return Ok(false);
    }

    let mut stat_labeled: HashMap<i32, bool> = HashMap::new();
    let mut lst_edge_closures: Vec<StatId> = Vec::new();

    for edge in &lst_break_edges {
      let source = ctx.edge(*edge)?.source;
      lst_edge_closures.push(low_break_helper::get_min_closure(ctx, loopcontent, source)?);
    }

    let mut precount: i64 = if ctx.is_labeled(lp)? { 1 } else { 0 };
    for st in &lst_edge_closures {
      let id = ctx.s(*st)?.id;
      if let std::collections::hash_map::Entry::Vacant(e) = stat_labeled.entry(id) {
        let btemp = ctx.is_labeled(*st)?;
        precount += if btemp { 1 } else { 0 };
        e.insert(btemp);
      }
    }

    update_labeled(ctx, &lst_break_edges, &lst_edge_closures, &mut stat_labeled)?;

    for i in 0..lst_break_edges.len() {
      let (st, edge) = match (lst_edge_closures.get(i), lst_break_edges.get(i)) {
        (Some(s), Some(e)) => (*s, *e),
        _ => return Err(DecompError::index("break edge index")),
      };
      let lifted = get_max_break_lift(ctx, st, edge, &stat_labeled, lp)?;
      if let Some(slot) = lst_edge_closures.get_mut(i) {
        *slot = lifted;
      }
    }

    stat_labeled.clear();
    for st in &lst_edge_closures {
      let id = ctx.s(*st)?.id;
      let l = ctx.is_labeled(*st)?;
      stat_labeled.insert(id, l);
    }

    update_labeled(ctx, &lst_break_edges, &lst_edge_closures, &mut stat_labeled)?;

    let postcount = stat_labeled.values().filter(|b| **b).count() as i64;

    if precount <= postcount {
      return Ok(false);
    }
    for (edge, closure) in lst_break_edges.iter().zip(lst_edge_closures.iter()) {
      ctx.add_labeled_edge(*closure, *edge)?;
    }
  }

  // Continues

  // Find all continue edges leaving the loop
  let mut continues: IndexSet<EdgeId> = IndexSet::default();
  try_with_resources_processor::find_edges_leaving(ctx, loopcontent, lp, &mut continues)?;

  for edge in &continues {
    let e = ctx.edge(*edge)?;
    // Only consider continue edges found
    // Don't eliminate if we have continues leading to the parent loop!
    if e.type_ == TYPE_CONTINUE && e.destination == parentloop {
      return Ok(false);
    }
  }

  // TODO: is this needed? fixes cases where loop is eliminated but it has a successor!

  eliminate_loop(ctx, lp, parentloop)?;
  Ok(true)
}

/// `statLabeled.put(st.id, isBreakEdgeLabeled(edge.source, st) | statLabeled.get(st.id))` for every edge.
fn update_labeled(ctx: &Ctx, edges: &[EdgeId], closures: &[StatId], stat_labeled: &mut HashMap<i32, bool>) -> Result<()> {
  for (edge, st) in edges.iter().zip(closures.iter()) {
    let source = ctx.edge(*edge)?.source;
    let labeled = low_break_helper::is_break_edge_labeled(ctx, source, *st)?;
    let id = ctx.s(*st)?.id;
    let old = *stat_labeled.get(&id).ok_or_else(|| DecompError::null("unboxing a null Boolean"))?;
    stat_labeled.insert(id, labeled | old);
  }
  Ok(())
}

fn get_max_break_lift(ctx: &Ctx, stat: StatId, edge: EdgeId, stat_labeled: &HashMap<i32, bool>, max: StatId) -> Result<StatId> {
  let mut closure = stat;
  let mut newclosure = stat;
  let mut guard = 0usize;
  while let Some(n) = get_next_break_lift(ctx, newclosure, edge, stat_labeled, max)? {
    newclosure = n;
    closure = n;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  Ok(closure)
}

fn get_next_break_lift(ctx: &Ctx, stat: StatId, edge: EdgeId, stat_labeled: &HashMap<i32, bool>, max: StatId) -> Result<Option<StatId>> {
  let (source, dest) = {
    let e = ctx.edge(edge)?;
    (e.source, e.destination)
  };
  let mut closure = ctx.s(stat)?.parent;
  let mut guard = 0usize;
  while let Some(c) = closure {
    if c == max || ctx.contains_statement_strict(c, dest)? {
      break;
    }
    let edge_labeled = low_break_helper::is_break_edge_labeled(ctx, source, c)?;
    let id = ctx.s(c)?.id;
    let stat_lab = match stat_labeled.get(&id) {
      Some(b) => *b,
      None => ctx.is_labeled(c)?,
    };

    if stat_lab || !edge_labeled {
      return Ok(Some(c));
    }

    closure = ctx.s(c)?.parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  Ok(None)
}

fn eliminate_loop(ctx: &mut Ctx, lp: StatId, parentloop: StatId) -> Result<()> {
  // remove the last break edge, if exists
  let loopcontent = ctx.first(lp)?;
  // TODO: originally was getAllSuccessorEdges
  if ctx.has_successor(loopcontent, TYPE_BREAK)? {
    let edge = *ctx
      .get_successor_edges(loopcontent, TYPE_BREAK)?
      .first()
      .ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;

    // TODO: is this correct? This is required to make sure we don't remove an if->if break that causes a failure in && processing
    let dest = ctx.edge(edge)?.destination;
    if ctx.s(dest)?.type_ == StatementType::If {
      ctx.edge_change_closure(edge, Some(parentloop))?;
    } else {
      ctx.remove_successor(loopcontent, edge)?;
    }
  }

  // move continue edges to the parent loop
  let lst: Vec<EdgeId> = ctx.s(lp)?.label_edges.iter().copied().collect();
  for edge in lst {
    ctx.edge_change_destination(edge, parentloop)?;
    ctx.add_labeled_edge(parentloop, edge)?;
  }

  // replace loop with its content
  ctx.replace_with(lp, loopcontent)
}
