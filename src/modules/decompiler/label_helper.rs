//! Port of `LabelHelper`: placement of labels, explicit / implicit edges.

use foldhash::{HashSet, HashSetExt};

use crate::util::{IndexMap, IndexSet};

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, StatId};
use crate::modules::decompiler::exps::{ExprKind, FunctionType};
use crate::modules::decompiler::inline_single_block_helper;
use crate::modules::decompiler::merge_helper;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK, TYPE_CONTINUE, TYPE_FINALLYEXIT};
use crate::modules::decompiler::stats::{switch_stat, DoType, EdgeDirection, StatKind, StatementType};
use crate::util::depth;

/// `cleanUpEdges(root)`
pub fn clean_up_edges(ctx: &mut Ctx, root: StatId) -> Result<()> {
  reset_all_edges(ctx, root)?;
  remove_non_immediate_edges(ctx, root)?;
  lift_closures(ctx, root)?;
  low_continue_labels(ctx, root, &mut IndexSet::default())?;
  low_closures(ctx, root)
}

/// `identifyLabels(root)`
pub fn identify_labels(ctx: &mut Ctx, root: StatId) -> Result<()> {
  set_explicit_edges(ctx, root)?;
  process_statement_label(ctx, root)?;
  set_ret_edges_unlabeled(ctx, root)?;
  lift_sequence_label(ctx, root)
}

fn lift_closures(ctx: &mut Ctx, stat: StatId) -> Result<()> {
  let _g = depth::guard()?;
  for edge in ctx.get_all_successor_edges(stat)? {
    let (etype, dest, closure) = {
      let e = ctx.edge(edge)?;
      (e.type_, e.destination, e.closure)
    };
    match etype {
      TYPE_CONTINUE => {
        // If the continue is pointing somewhere that is not it's enclosed statement, move it to it's enclosed statement
        if Some(dest) != closure {
          ctx.add_labeled_edge(dest, edge)?;
        }
      }
      TYPE_BREAK
        // Exclude return edges
        if ctx.s(dest)?.type_ != StatementType::DummyExit => {
          let lst: Vec<StatId> = match ctx.s(dest)?.parent {
            Some(parent) => match &ctx.s(parent)?.kind {
              StatKind::Sequence => ctx.stats_of(parent)?.into_vec(),
              StatKind::Switch(d) => d.case_statements.clone(),
              _ => Vec::new(),
            },
            None => Vec::new(),
          };

          for i in 1..lst.len() {
            if lst.get(i) == Some(&dest) {
              // Add labeled break to the last statement behind the target, lifting it from the statement that it used to be a label of.
              // Can't break to a basic block!
              if let Some(st) = lst.get(i - 1).copied() {
                if ctx.s(st)?.type_ != StatementType::BasicBlock {
                  ctx.add_labeled_edge(st, edge)?;
                  break;
                }
              }
            }
          }
        }
      _ => {}
    }
  }

  for st in ctx.stats_of(stat)? {
    lift_closures(ctx, st)?;
  }
  Ok(())
}

/// Removes any breaks and continues from statements that can't have edges to basic blocks.
fn remove_non_immediate_edges(ctx: &mut Ctx, stat: StatId) -> Result<()> {
  let _g = depth::guard()?;
  for st in ctx.stats_of(stat)? {
    remove_non_immediate_edges(ctx, st)?;
  }

  if !ctx.has_basic_succ_edge(stat)? {
    for edge in ctx.get_successor_edges(stat, TYPE_CONTINUE | TYPE_BREAK)? {
      ctx.remove_successor(stat, edge)?;
    }
  }
  Ok(())
}

/// `lowContinueLabels(stat, edges)`
pub fn low_continue_labels(ctx: &mut Ctx, stat: StatId, edges: &mut IndexSet<EdgeId>) -> Result<()> {
  let _g = depth::guard()?;
  let (is_do, ok) = match &ctx.s(stat)?.kind {
    StatKind::Do(d) => (
      true,
      d.looptype == DoType::Infinite
        || (d.looptype == DoType::While && d.condition.is_none())
        || (d.looptype == DoType::For && d.inc.is_none()),
    ),
    _ => (false, true),
  };

  if ok {
    edges.extend(ctx.get_predecessor_edges(stat, TYPE_CONTINUE)?);
  }

  if ok && is_do {
    for edge in edges.iter().copied().collect::<Vec<_>>() {
      let (source, dest) = {
        let e = ctx.edge(edge)?;
        (e.source, e.destination)
      };
      if ctx.contains_statement_strict(stat, source)? {
        ctx.remove_predecessor(dest, edge)?;
        ctx.change_edge_node(EdgeDirection::Forward, edge, stat)?;
        ctx.add_predecessor(stat, edge)?;
        ctx.add_labeled_edge(stat, edge)?;
      }
    }
  }

  let first = ctx.s(stat)?.first;
  for st in ctx.stats_of(stat)? {
    if Some(st) == first {
      low_continue_labels(ctx, st, edges)?;
    } else {
      low_continue_labels(ctx, st, &mut IndexSet::default())?;
    }
  }
  Ok(())
}

/// `lowClosures(stat)`
pub fn low_closures(ctx: &mut Ctx, stat: StatId) -> Result<()> {
  let _g = depth::guard()?;
  let label_edges: Vec<EdgeId> = ctx.s(stat)?.label_edges.iter().copied().collect();
  for edge in label_edges {
    let (etype, source, dest) = {
      let e = ctx.edge(edge)?;
      (e.type_, e.source, e.destination)
    };
    if etype == TYPE_BREAK {
      // FIXME: ?
      for st in ctx.stats_of(stat)? {
        if ctx.contains_statement_strict(st, source)? && merge_helper::is_direct_path(ctx, st, dest)? {
          ctx.add_labeled_edge(st, edge)?;
        }
      }
    }
  }

  for st in ctx.stats_of(stat)? {
    low_closures(ctx, st)?;
  }
  Ok(())
}

/// Moves the labels of a sequence that is the body of an if statement to the if statement.
fn lift_sequence_label(ctx: &mut Ctx, stat: StatId) -> Result<()> {
  let _g = depth::guard()?;
  if let Some(parent) = ctx.s(stat)?.parent {
    let ifstat_of_parent = ctx.s(parent)?.as_if().map(|d| d.ifstat);
    if let Some(ifstat) = ifstat_of_parent {
      if ifstat == Some(stat) && ctx.s(stat)?.type_ == StatementType::Sequence {
        let label_edges: Vec<EdgeId> = ctx.s(stat)?.label_edges.iter().copied().collect();
        // Store all edges that have a direct path from the if statement to it's destination
        let mut count = 0usize;
        for edge in &label_edges {
          let dest = ctx.edge(*edge)?.destination;
          if merge_helper::is_direct_path(ctx, parent, dest)? {
            count += 1;
          }
        }

        // If the edges that we found are the same as the labeled edges of the sequence, then we can move the labels
        if count == label_edges.len() {
          for edge in label_edges {
            ctx.add_labeled_edge(parent, edge)?;
          }
        }
      }
    }
  }

  for st in ctx.stats_of(stat)? {
    lift_sequence_label(ctx, st)?;
  }
  Ok(())
}

/// Makes all edges explicit and labeled for further processing.
fn reset_all_edges(ctx: &mut Ctx, stat: StatId) -> Result<()> {
  let _g = depth::guard()?;
  for st in ctx.stats_of(stat)? {
    reset_all_edges(ctx, st)?;
  }

  for edge in ctx.get_all_successor_edges(stat)? {
    let e = ctx.edge_mut(edge)?;
    e.explicit = true;
    e.labeled = true;
  }
  Ok(())
}

/// Removes the labels on edges that are returns as they cannot be labeled.
fn set_ret_edges_unlabeled(ctx: &mut Ctx, root: StatId) -> Result<()> {
  let exit = ctx.s(root)?.as_root().ok_or_else(|| DecompError::class_cast("not a RootStatement"))?.dummy_exit;
  for edge in ctx.get_all_predecessor_edges(exit)? {
    let (etype, source) = {
      let e = ctx.edge(edge)?;
      (e.type_, e.source)
    };
    let ends_with_exit = match &ctx.s(source)?.exprents {
      Some(lst) => match lst.last() {
        Some(last) => matches!(ctx.e(*last)?.kind, ExprKind::Exit(_)),
        None => false,
      },
      None => false,
    };
    if etype == TYPE_FINALLYEXIT || ends_with_exit {
      ctx.edge_mut(edge)?.labeled = false;
    }
  }
  Ok(())
}

type EdgeMapByDest = IndexMap<StatId, Vec<EdgeId>>;

fn merge_maps(into: &mut EdgeMapByDest, from: EdgeMapByDest) {
  for (k, v) in from {
    match into.get_mut(&k) {
      Some(list) => list.extend(v),
      None => {
        into.insert(k, v);
      }
    }
  }
}

fn set_explicit_edges(ctx: &mut Ctx, stat: StatId) -> Result<EdgeMapByDest> {
  let _g = depth::guard()?;
  let mut map_edges: EdgeMapByDest = IndexMap::default();

  if ctx.s(stat)?.exprents.is_some() {
    return Ok(map_edges);
  }

  let type_ = ctx.s(stat)?.type_;
  match type_ {
    StatementType::TryCatch | StatementType::CatchAll => {
      let first = ctx.s(stat)?.first;
      for st in ctx.stats_of(stat)? {
        let mut map_edges1 = set_explicit_edges(ctx, st)?;
        process_edges_with_next(ctx, st, &mut map_edges1, None)?;

        if type_ == StatementType::TryCatch || Some(st) == first {
          // edges leaving a finally catch block are always explicit
          merge_maps(&mut map_edges, map_edges1);
        }
      }
    }
    StatementType::Do => {
      let first = ctx.first(stat)?;
      map_edges = set_explicit_edges(ctx, first)?;
      process_edges_with_next(ctx, first, &mut map_edges, Some(stat))?;
    }
    StatementType::If => {
      let (ifstat, elsestat) = {
        let d = ctx.s(stat)?.as_if().ok_or_else(|| DecompError::class_cast("not an IfStatement"))?;
        (d.ifstat, d.elsestat)
      };
      match ifstat {
        None => {
          // empty if
          let first = ctx.first(stat)?;
          process_edges_with_next(ctx, first, &mut map_edges, None)?;
        }
        Some(ifs) => {
          map_edges = set_explicit_edges(ctx, ifs)?;
          process_edges_with_next(ctx, ifs, &mut map_edges, None)?;

          if let Some(els) = elsestat {
            let mut map_edges1 = set_explicit_edges(ctx, els)?;
            process_edges_with_next(ctx, els, &mut map_edges1, None)?;
            merge_maps(&mut map_edges, map_edges1);
          }
        }
      }
    }
    StatementType::Root => {
      let first = ctx.first(stat)?;
      let exit = ctx.s(stat)?.as_root().ok_or_else(|| DecompError::class_cast("not a RootStatement"))?.dummy_exit;
      map_edges = set_explicit_edges(ctx, first)?;
      process_edges_with_next(ctx, first, &mut map_edges, Some(exit))?;
    }
    StatementType::Sequence => {
      let stats = ctx.stats_of(stat)?;
      let mut index = 0usize;
      while index + 1 < stats.len() {
        let st = *stats.get(index).ok_or_else(|| DecompError::index("sequence index"))?;
        let next = stats.get(index + 1).copied();
        let mut m = set_explicit_edges(ctx, st)?;
        process_edges_with_next(ctx, st, &mut m, next)?;
        index += 1;
      }

      let st = *stats.get(index).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index, stats.len())))?;
      map_edges = set_explicit_edges(ctx, st)?;
      process_edges_with_next(ctx, st, &mut map_edges, None)?;
    }
    StatementType::Switch => {
      let is_pattern_switch = switch_stat::is_pattern(ctx, stat)?;
      let cases = ctx.s(stat)?.as_switch().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))?.case_statements.clone();

      if !cases.is_empty() {
        let last = cases.len() - 1;
        for i in 0..last {
          let stt = *cases.get(i).ok_or_else(|| DecompError::index("case index"))?;
          let mut stnext = *cases.get(i + 1).ok_or_else(|| DecompError::index("case index"))?;

          if is_empty_block(ctx, stnext)? && ctx.has_any_successor(stnext)? && !is_pattern_switch {
            stnext = first_successor_destination(ctx, stnext)?;
          }
          let mut m = set_explicit_edges(ctx, stt)?;
          process_edges_with_next(ctx, stt, &mut m, Some(stnext))?;
        }

        // empty switch possible
        let stlast = *cases.get(last).ok_or_else(|| DecompError::index("case index"))?;
        if is_empty_block(ctx, stlast)? && ctx.has_any_successor(stlast)? {
          let edge = *ctx.get_all_successor_edges(stlast)?.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
          let dest = ctx.edge(edge)?.destination;
          map_edges.insert(dest, vec![edge]);
        } else {
          map_edges = set_explicit_edges(ctx, stlast)?;
          process_edges_with_next(ctx, stlast, &mut map_edges, None)?;
        }
      }
    }
    StatementType::Synchronized => {
      let first = ctx.first(stat)?;
      let body = ctx.s(stat)?.as_sync().and_then(|d| d.body);
      let mut m = set_explicit_edges(ctx, first)?;
      process_edges_with_next(ctx, first, &mut m, body)?; // FIXME: basic block?
      let body = body.ok_or_else(|| DecompError::null("synchronized statement without body"))?;
      map_edges = set_explicit_edges(ctx, body)?;
      process_edges_with_next(ctx, body, &mut map_edges, None)?;
    }
    _ => {}
  }

  Ok(map_edges)
}

fn is_empty_block(ctx: &Ctx, stat: StatId) -> Result<bool> {
  Ok(matches!(&ctx.s(stat)?.exprents, Some(e) if e.is_empty()))
}

fn first_successor_destination(ctx: &Ctx, stat: StatId) -> Result<StatId> {
  let edge = *ctx.get_all_successor_edges(stat)?.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
  Ok(ctx.edge(edge)?.destination)
}

/// Adds an edge representing a group of equal edges to `stat`, making the group implicit.
fn add_representative_edge(ctx: &mut Ctx, stat: StatId, lst_edges: &[EdgeId]) -> Result<EdgeId> {
  let edge_example = *lst_edges.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
  let (etype, edest, eclosure) = {
    let e = ctx.edge(edge_example)?;
    (e.type_, e.destination, e.closure)
  };

  let mut closure = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
  let contains = match eclosure {
    Some(c) => ctx.contains_statement_strict(closure, c)?,
    None => false,
  };
  if !contains {
    closure = eclosure.ok_or_else(|| DecompError::null("edge without closure"))?;
  }

  let newedge = ctx.add_new_successor(stat, StatEdge::with_closure(etype, stat, edest, Some(closure)))?;

  for edge in lst_edges {
    ctx.edge_mut(*edge)?.explicit = false;
  }
  Ok(newedge)
}

fn process_edges_with_next(ctx: &mut Ctx, stat: StatId, map_edges: &mut EdgeMapByDest, next: Option<StatId>) -> Result<()> {
  let mut next = next;
  let mut statedge: Option<EdgeId> = None;

  if ctx.has_any_successor(stat)? {
    let se = ctx.get_first_successor(stat)?;
    if Some(ctx.edge(se)?.destination) == next {
      ctx.edge_mut(se)?.explicit = false;
    } else {
      next = Some(ctx.edge(se)?.destination);
      statedge = Some(se);
    }
  }

  // no next for a do statement
  if matches!(&ctx.s(stat)?.kind, StatKind::Do(d) if d.looptype == DoType::Infinite) {
    next = None;
  }

  // FIXME: Horrible and bad!! This is in the wrong place and shouldn't be using label edges!!
  // Make sure that yield edges are not explicit or labeled, to prevent exit condensation
  if ctx.s(stat)?.type_ == StatementType::Switch && ctx.s(stat)?.phantom {
    for edge in ctx.s(stat)?.label_edges.iter().copied().collect::<Vec<_>>() {
      let e = ctx.edge_mut(edge)?;
      e.explicit = false;
      e.labeled = false;
    }
  }

  match next {
    None => {
      if map_edges.len() == 1 {
        let (key, lst_edges) = match map_edges.first() {
          Some((k, v)) => (*k, v.clone()),
          None => return Err(DecompError::illegal_state("empty edge map")),
        };
        if lst_edges.len() > 1 && ctx.s(key)?.type_ != StatementType::DummyExit {
          let newedge = add_representative_edge(ctx, stat, &lst_edges)?;
          let dest = ctx.edge(newedge)?.destination;
          map_edges.insert(dest, vec![newedge]);
        }
      }
    }
    Some(next) => {
      let is_do = ctx.s(stat)?.type_ == StatementType::Do;
      let is_if = ctx.s(stat)?.type_ == StatementType::If;

      let mut implfound = false;
      if let Some(lst) = map_edges.get(&next).cloned() {
        for edge in lst {
          let (closure, dest) = {
            let e = ctx.edge(edge)?;
            (e.closure, e.destination)
          };
          // Edges that contain it's own loop as a closure are always explicit, as removing them can alter control flow
          if is_do && closure == Some(stat) {
            continue;
          }
          let closure_is_do = match closure {
            Some(c) => ctx.s(c)?.type_ == StatementType::Do,
            None => false,
          };
          if closure_is_do && is_if && ctx.s(dest)?.type_ == StatementType::DummyExit {
            continue;
          }
          ctx.edge_mut(edge)?.explicit = false;
        }
        implfound = true;
      }

      if !ctx.has_any_successor(stat)? && !implfound {
        let mut lst_edges: Option<Vec<EdgeId>> = None;
        for (k, v) in map_edges.iter() {
          if ctx.s(*k)?.type_ != StatementType::DummyExit && lst_edges.as_ref().map(|l| v.len() > l.len()).unwrap_or(true) {
            lst_edges = Some(v.clone());
          }
        }

        if let Some(lst) = lst_edges {
          if lst.len() > 1 {
            add_representative_edge(ctx, stat, &lst)?;
          }
        }
      }

      map_edges.clear();
    }
  }

  if let Some(se) = statedge {
    let dest = ctx.edge(se)?.destination;
    map_edges.insert(dest, vec![se]);
  }
  Ok(())
}

/// `hideDefaultSwitchEdges(stat)`
pub fn hide_default_switch_edges(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;
  if ctx.s(stat)?.type_ == StatementType::Switch {
    let (cases, needs_exhaustive, default_edge) = {
      let d = ctx.s(stat)?.as_switch().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))?;
      let mut needs = false;
      for v in d.case_values.iter().flatten().flatten() {
        if ctx.e(*v)?.is_function_type(FunctionType::Instanceof) {
          needs = true;
          break;
        }
      }
      (d.case_statements.clone(), needs, d.default_edge)
    };

    // empty switch possible
    if let Some(last) = cases.len().checked_sub(1) {
      let stlast = *cases.get(last).ok_or_else(|| DecompError::index("case index"))?;
      if is_empty_block(ctx, stlast)? && !needs_exhaustive {
        let edges = ctx.get_all_successor_edges(stlast)?;
        // If we don't have an edge from this statement or if the edge that we have isn't explicit, delete the default edge
        let explicit = match edges.first() {
          Some(e) => ctx.edge(*e)?.explicit,
          None => false,
        };
        if edges.is_empty() || !explicit {
          let d = ctx.sm(stat)?.as_switch_mut().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))?;
          let lst_edges = d.case_edges.get_mut(last).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", last)))?;
          if let Some(de) = default_edge {
            if let Some(p) = lst_edges.iter().position(|e| *e == de) {
              lst_edges.remove(p);
            }
          }

          if lst_edges.is_empty() {
            d.case_statements.remove(last);
            d.case_edges.remove(last);
          }

          res = true;
        }
      }
    }
  }

  for st in ctx.stats_of(stat)? {
    res |= hide_default_switch_edges(ctx, st)?;
  }
  Ok(res)
}

struct LabelSets {
  breaks: HashSet<StatId>,
  continues: HashSet<StatId>,
}

fn process_statement_label(ctx: &mut Ctx, stat: StatId) -> Result<LabelSets> {
  let _g = depth::guard()?;
  let mut sets = LabelSets { breaks: HashSet::new(), continues: HashSet::new() };

  if ctx.s(stat)?.exprents.is_none() {
    for st in ctx.stats_of(stat)? {
      let nested = process_statement_label(ctx, st)?;
      sets.breaks.extend(nested.breaks);
      sets.continues.extend(nested.continues);
    }

    let type_ = ctx.s(stat)?.type_;
    let shield_type = type_ == StatementType::Do || type_ == StatementType::Switch;
    if shield_type {
      for edge in ctx.s(stat)?.label_edges.iter().copied().collect::<Vec<_>>() {
        let (explicit, etype, source) = {
          let e = ctx.edge(edge)?;
          (e.explicit, e.type_, e.source)
        };
        if explicit
          && ((etype == TYPE_BREAK && sets.breaks.contains(&source)) || (etype == TYPE_CONTINUE && sets.continues.contains(&source)))
        {
          ctx.edge_mut(edge)?.labeled = false;
        }
      }
    }

    match type_ {
      StatementType::Do => {
        sets.continues.clear();
        sets.breaks.clear();
      }
      StatementType::Switch => sets.breaks.clear(),
      _ => {}
    }
  }

  sets.breaks.insert(stat);
  sets.continues.insert(stat);
  Ok(sets)
}

/// `replaceContinueWithBreak(stat)`: handles switches in loops, so switch breaks don't
/// become continues, and turns labeled continues that are the last statement inside the
/// closure statement into breaks.
pub fn replace_continue_with_break(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  if ctx.s(stat)?.type_ == StatementType::Do {
    // Edges that we've seen already
    let mut seen_edges: HashSet<EdgeId> = HashSet::new();
    loop {
      let mut changed = false;

      let continues = ctx.get_predecessor_edges(stat, TYPE_CONTINUE)?;
      for edge in continues {
        if seen_edges.contains(&edge) {
          continue;
        }

        if ctx.edge(edge)?.explicit {
          let minclosure = get_min_continue_closure(ctx, edge)?;
          let (source, closure) = {
            let e = ctx.edge(edge)?;
            (e.source, e.closure)
          };

          if Some(minclosure) != closure && !inline_single_block_helper::is_break_edge_labeled(ctx, source, minclosure)? {
            // Continue -> Break
            ctx.change_edge_type(source, EdgeDirection::Forward, edge, TYPE_BREAK)?;
            // No more label
            ctx.edge_mut(edge)?.labeled = false;
            // Add labeled edge to the closure
            ctx.add_labeled_edge(minclosure, edge)?;

            // Don't process this edge again
            seen_edges.insert(edge);

            res = true;
            changed = true;
          }

          let source = ctx.edge(edge)?.source;
          let shield = get_enclosing_shield_type(ctx, Some(source))?;
          let enclosing = find_max_jump(ctx, shield)?;
          // See if the loop we're in has an unconditional jump
          if let Some(enclosing) = enclosing {
            if ctx.s(enclosing)?.type_ == StatementType::Do && !ctx.get_successor_edges(enclosing, TYPE_BREAK)?.is_empty() {
              // Make sure that the break on the enclosing statement points towards the statement that we want to process
              // Because the statement structure is inconsistent at this point we can't consider the actual break edges
              let enclosing_parent = ctx.s(enclosing)?.parent;
              if get_enclosing_shield_type(ctx, enclosing_parent)? == Some(minclosure) {
                // Continue -> Break
                ctx.change_edge_type(source, EdgeDirection::Forward, edge, TYPE_BREAK)?;
                // No more label
                {
                  let e = ctx.edge_mut(edge)?;
                  e.labeled = false;
                  e.phantom_continue = true;
                }
                // Add labeled edge to the closure
                ctx.add_labeled_edge(enclosing, edge)?;

                // Don't process this edge again
                seen_edges.insert(edge);

                res = true;
                changed = true;
              }
            }
          }
        }
      }

      if !changed {
        break;
      }
    }
  }

  for st in ctx.stats_of(stat)? {
    res |= replace_continue_with_break(ctx, st)?;
  }
  Ok(res)
}

/// Finds the max loop that can be reached by following unconditional break edges.
fn find_max_jump(ctx: &Ctx, enclosing: Option<StatId>) -> Result<Option<StatId>> {
  let mut last = enclosing;
  let mut enclosing = enclosing;
  let mut guard = 0usize;
  while let Some(e) = enclosing {
    if !(ctx.s(e)?.type_ == StatementType::Do && !ctx.get_successor_edges(e, TYPE_BREAK)?.is_empty()) {
      break;
    }
    last = Some(e);
    enclosing = get_enclosing_shield_type(ctx, ctx.s(e)?.parent)?;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  Ok(last)
}

/// Finds the topmost loop or switch containing `stat`, or the root statement if none was found.
fn get_enclosing_shield_type(ctx: &Ctx, stat: Option<StatId>) -> Result<Option<StatId>> {
  let mut res = match stat {
    Some(s) => s,
    None => return Ok(None),
  };
  let mut guard = 0usize;
  loop {
    let t = ctx.s(res)?.type_;
    if t == StatementType::Switch || t == StatementType::Do {
      break;
    }
    match ctx.s(res)?.parent {
      // Return the root statement if we can't find anything
      None => break,
      Some(p) => res = p,
    }
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  Ok(Some(res))
}

fn get_min_continue_closure(ctx: &Ctx, edge: EdgeId) -> Result<StatId> {
  let (source, dest, closure) = {
    let e = ctx.edge(edge)?;
    (e.source, e.destination, e.closure)
  };
  let mut closure = closure.ok_or_else(|| DecompError::null("continue edge without closure"))?;
  let mut guard = 0usize;
  loop {
    let mut found = false;
    for st in ctx.stats_of(closure)? {
      if ctx.contains_statement_strict(st, source)? && merge_helper::is_direct_path(ctx, st, dest)? {
        closure = st;
        found = true;
        break;
      }
    }

    if !found {
      break;
    }
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  Ok(closure)
}
