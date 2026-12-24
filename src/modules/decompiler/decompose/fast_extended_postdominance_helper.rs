//! Port of `FastExtendedPostdominanceHelper` (and `SupportComponent`).
//!
//! Finds the postdominance sets of a general statement, in order to figure out how much
//! of the current general statement should be split to recurse on.

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::rc::Rc;

use crate::util::{IndexMap, IndexSet};

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::StatId;
use crate::modules::decompiler::decompose::dominator_engine::DominatorEngine;
use crate::modules::decompiler::decompose::dominator_tree_exception_filter::DominatorTreeExceptionFilter;
use crate::modules::decompiler::decompose::strong_connectivity_helper;
use crate::modules::decompiler::stat_edge::{TYPE_CONTINUE, TYPE_EXCEPTION, TYPE_REGULAR};
use crate::modules::decompiler::stats::{StatementType, STATEDGE_DIRECT_ALL};
use crate::util::fixed_set::{FixedSet, Universe};

type IdSet = FixedSet<i32>;

/// The per-node action executed by `iterateReachability`.
#[derive(Clone, Copy)]
enum Action {
  /// `calcReachabilitySuppPoints(edgetype)`
  SuppPoints(i32),
  /// `calcReachabilitySuppPointsEx()`
  SuppPointsEx,
  /// the action of `calcDefaultReachableSets()`
  DefaultSets,
  /// the action of `removeErroneousNodes()`
  ErroneousNodes,
}

/// Reachability sets of the current pass; `None` values mark fully processed nodes.
type MapSets = HashMap<i32, Option<IdSet>>;

struct Helper {
  statement: StatId,
  lst_reverse_post_order_list: Vec<StatId>,
  /// statement, {postdominance set}
  map_support_points: HashMap<i32, IdSet>,
  /// statement, {postdominance set}
  map_ext_postdominators: IndexMap<i32, IdSet>,
  universe: Rc<Universe<i32>>,
}

/// `new FastExtendedPostdominanceHelper().getExtendedPostdominators(statement)`
///
/// The values are ordered ascending ("Order Matters!").
pub fn get_extended_postdominators(ctx: &Ctx, statement: StatId) -> Result<IndexMap<i32, IndexSet<i32>>> {
  if ctx.s(statement)?.type_ != StatementType::General {
    return Err(DecompError::illegal_state("Cannot find extended post dominators of non generalized statement"));
  }

  let mut ids = Vec::new();
  for st in ctx.stats_of(statement)? {
    ids.push(ctx.s(st)?.id);
  }
  let universe = Universe::new(ids);

  let first = ctx.first(statement)?;
  let mut h = Helper {
    statement,
    lst_reverse_post_order_list: ctx.get_reverse_post_order_list(first)?,
    map_support_points: HashMap::new(),
    map_ext_postdominators: IndexMap::default(),
    universe,
  };

  // Start by calculating the reachability from each node
  h.calc_default_reachable_sets(ctx)?;

  // Remove nodes that cannot be postdominance, and apply a light filter
  // Also remove exception handlers
  h.remove_erroneous_nodes(ctx)?;

  let mut filter = DominatorTreeExceptionFilter::new(statement);
  filter.initialize(ctx)?;

  // Remove postdominance of exception ranges
  h.filter_on_exception_ranges(&filter)?;

  // Use the dominator tree to filter postdominance nodes that are not dominated by the current node
  h.filter_on_dominance(ctx, &filter)?;

  // Improve postdominance of strongly connected components by adding the loop header to each node dominated by the loop
  h.add_supported_components(ctx, &filter)?;

  let mut entries: Vec<(i32, IndexSet<i32>)> = Vec::with_capacity(h.map_ext_postdominators.len());
  for (k, v) in &h.map_ext_postdominators {
    let mut lst = v.to_vec();
    lst.sort_unstable(); // Order Matters!
    entries.push((*k, lst.into_iter().collect()));
  }
  // The Java result is a HashMap with integer keys; iterate it in ascending key order.
  entries.sort_by_key(|(k, _)| *k);
  Ok(entries.into_iter().collect())
}

impl Helper {
  fn ext_postdoms_mut(&mut self, id: i32) -> Result<&mut IdSet> {
    self.map_ext_postdominators.get_mut(&id).ok_or_else(|| DecompError::null(format!("no postdominator set for {}", id)))
  }

  /// Add postdominance information to isolated loops entirely dominated by a header.
  fn add_supported_components(&mut self, ctx: &Ctx, filter: &DominatorTreeExceptionFilter) -> Result<()> {
    for comp in strong_connectivity_helper::components(ctx, self.statement)? {
      if let Some(supported_point) = identify_support_component(ctx, &comp, &self.map_support_points, filter.dom_engine())? {
        let sp_id = ctx.s(supported_point)?.id;
        // If the identified support component is not null, then add additional postdom info
        for st in &comp {
          if *st != supported_point {
            let id = ctx.s(*st)?.id;
            let universe = Rc::clone(&self.universe);
            self.map_ext_postdominators.entry(id).or_insert_with(|| universe.empty_set()).add(sp_id)?;
          }
        }
      }
    }
    Ok(())
  }

  fn filter_on_dominance(&mut self, ctx: &Ctx, filter: &DominatorTreeExceptionFilter) -> Result<()> {
    let engine = filter.dom_engine();
    let heads: Vec<i32> = self.map_ext_postdominators.keys().copied().collect();

    for head in heads {
      let mut set_postdoms = match self.map_ext_postdominators.get(&head) {
        Some(s) => s.clone(),
        None => continue,
      };

      let start = *ctx
        .s(self.statement)?
        .stats
        .get_with_key(&head)
        .ok_or_else(|| DecompError::null(format!("statement {} not found", head)))?;

      let mut stack: std::collections::VecDeque<(StatId, IdSet)> = std::collections::VecDeque::new();
      stack.push_back((start, self.universe.empty_set()));
      let mut set_visited: HashSet<StatId> = HashSet::new();
      set_visited.insert(start);

      while let Some((stat, mut path)) = stack.pop_front() {
        let sid = ctx.s(stat)?.id;
        if !set_postdoms.in_universe(sid) {
          return Err(DecompError::illegal_state("Inconsistent statement structure!"));
        }

        if set_postdoms.contains(sid)? {
          path.add(sid)?;
        }

        // path == setPostdoms ?
        if path.is_superset(&set_postdoms) {
          continue;
        }

        if !engine.is_dominator(sid, head)? {
          set_postdoms.difference_with(&path);
          continue;
        }

        for edge in ctx.get_successor_edges(stat, TYPE_REGULAR | TYPE_CONTINUE)? {
          let e = ctx.edge(edge)?;
          if e.type_ == TYPE_CONTINUE && e.destination != self.statement {
            continue;
          }

          let destination =
            if e.type_ == TYPE_CONTINUE && e.destination == self.statement { ctx.first(e.destination)? } else { e.destination };

          if set_visited.insert(destination) {
            stack.push_back((destination, path.clone()));
          }
        }
      }

      if set_postdoms.is_empty() {
        self.map_ext_postdominators.shift_remove(&head);
      } else if let Some(slot) = self.map_ext_postdominators.get_mut(&head) {
        *slot = set_postdoms;
      }
    }
    Ok(())
  }

  fn filter_on_exception_ranges(&mut self, filter: &DominatorTreeExceptionFilter) -> Result<()> {
    let heads: Vec<i32> = self.map_ext_postdominators.keys().copied().collect();
    for head in heads {
      let elements = match self.map_ext_postdominators.get(&head) {
        Some(s) => s.to_vec(),
        None => continue,
      };
      let mut removed = Vec::new();
      for next in elements {
        if !filter.accept_statement_pair(head, next)? {
          removed.push(next);
        }
      }
      let set = self.ext_postdoms_mut(head)?;
      for r in removed {
        set.remove(r)?;
      }
      if set.is_empty() {
        self.map_ext_postdominators.shift_remove(&head);
      }
    }
    Ok(())
  }

  fn remove_erroneous_nodes(&mut self, ctx: &Ctx) -> Result<()> {
    self.map_support_points = HashMap::new();

    // We need to use continues towards the general statement, as those also are needed for reachability calculation
    self.iterate_reachability(ctx, Action::SuppPointsEx, TYPE_REGULAR)?;

    self.iterate_reachability(ctx, Action::ErroneousNodes, TYPE_REGULAR)?;

    // exception handlers cannot be postdominator nodes
    let mut set_handlers = self.universe.empty_set();
    let mut handlerfound = false;

    for stat in ctx.stats_of(self.statement)? {
      if ctx.get_predecessor_edges(stat, STATEDGE_DIRECT_ALL)?.is_empty() && !ctx.get_predecessor_edges(stat, TYPE_EXCEPTION)?.is_empty() {
        // exception handler
        set_handlers.add(ctx.s(stat)?.id)?;
        handlerfound = true;
      }
    }

    if handlerfound {
      for set in self.map_ext_postdominators.values_mut() {
        set.difference_with(&set_handlers);
      }
    }
    Ok(())
  }

  fn calc_default_reachable_sets(&mut self, ctx: &Ctx) -> Result<()> {
    let edgetype = TYPE_REGULAR | TYPE_EXCEPTION;

    self.iterate_reachability(ctx, Action::SuppPoints(edgetype), edgetype)?;

    for stat in ctx.stats_of(self.statement)? {
      let id = ctx.s(stat)?.id;
      self.map_ext_postdominators.insert(id, self.universe.empty_set());
    }

    self.iterate_reachability(ctx, Action::DefaultSets, edgetype)
  }

  fn run_action(&mut self, ctx: &Ctx, action: Action, node: StatId, map_sets: &MapSets) -> Result<bool> {
    let nodeid = ctx.s(node)?.id;
    match action {
      Action::SuppPoints(edgetype) => {
        // consider to be a support point
        for sucedge in ctx.get_all_successor_edges(node)? {
          let e = ctx.edge(sucedge)?;
          if (e.type_ & edgetype) != 0 {
            let did = ctx.s(e.destination)?.id;
            if map_sets.contains_key(&did) {
              if self.update_support_point(nodeid, map_sets) {
                return Ok(true);
              }
            }
          }
        }
        Ok(false)
      }
      Action::SuppPointsEx => {
        // consider to be a support point
        for sucedge in ctx.get_all_successor_edges(node)? {
          let e = ctx.edge(sucedge)?;
          let continue_to_general = (e.type_ & TYPE_CONTINUE) != 0 && e.destination == self.statement;
          if (e.type_ & TYPE_REGULAR) != 0 || continue_to_general {
            let destination =
              if e.type_ == TYPE_CONTINUE && e.destination == self.statement { ctx.first(e.destination)? } else { e.destination };
            let did = ctx.s(destination)?.id;
            if map_sets.contains_key(&did) {
              if self.update_support_point(nodeid, map_sets) {
                return Ok(true);
              }
            }
          }
        }
        Ok(false)
      }
      Action::DefaultSets => {
        let set_reachability = reach_set(map_sets, nodeid)?;
        for id in set_reachability.iter() {
          self.ext_postdoms_mut(id)?.add(nodeid)?;
        }
        Ok(false)
      }
      Action::ErroneousNodes => {
        let set_reachability = reach_set(map_sets, nodeid)?;
        let mut lst_pred_sets: Vec<Option<IdSet>> = Vec::new();

        for prededge in ctx.get_predecessor_edges(node, TYPE_REGULAR)? {
          let src_id = ctx.s(ctx.edge(prededge)?.source)?.id;
          let set_pred = match map_sets.get(&src_id) {
            Some(Some(s)) => Some(s.clone()),
            _ => self.map_support_points.get(&src_id).cloned(),
          };
          // setPred cannot be empty as it is a reachability set
          lst_pred_sets.push(set_pred);
        }

        for id in set_reachability.iter().collect::<Vec<_>>() {
          let mut set_reachability_copy = set_reachability.clone();

          let mut set_intersection = self.universe.empty_set();
          let mut is_intersection_initialized = false;

          for predset in &lst_pred_sets {
            let predset = predset.as_ref().ok_or_else(|| DecompError::null("missing reachability set of a predecessor"))?;
            if predset.contains(id)? {
              if !is_intersection_initialized {
                set_intersection.union_with(predset);
                is_intersection_initialized = true;
              } else {
                set_intersection.intersect_with(predset);
              }
            }
          }

          if nodeid != id {
            set_intersection.add(nodeid)?;
          } else {
            set_intersection.remove(nodeid)?;
          }

          set_reachability_copy.difference_with(&set_intersection);

          self.ext_postdoms_mut(id)?.difference_with(&set_reachability_copy);
        }
        Ok(false)
      }
    }
  }

  /// Records the reachability set of `nodeid` as support point if it changed.
  fn update_support_point(&mut self, nodeid: i32, map_sets: &MapSets) -> bool {
    let set_reachability = map_sets.get(&nodeid).cloned().flatten();
    if set_reachability.as_ref() != self.map_support_points.get(&nodeid) {
      match set_reachability {
        Some(s) => {
          self.map_support_points.insert(nodeid, s);
        }
        None => {
          self.map_support_points.remove(&nodeid);
        }
      }
      return true;
    }
    false
  }

  fn iterate_reachability(&mut self, ctx: &Ctx, action: Action, edgetype: i32) -> Result<()> {
    let mut map_sets: MapSets = HashMap::new();

    // the fixpoint iteration terminates, but guard against malformed graphs
    let limit = self.lst_reverse_post_order_list.len() * self.lst_reverse_post_order_list.len() + 16;
    let mut rounds = 0usize;
    loop {
      let mut iterate = false;
      map_sets.clear();

      for stat in self.lst_reverse_post_order_list.clone() {
        let sid = ctx.s(stat)?.id;
        let mut set = self.universe.empty_set();
        set.add(sid)?;

        let preds = ctx.get_all_predecessor_edges(stat)?;
        for prededge in &preds {
          let e = ctx.edge(*prededge)?;
          if (e.type_ & edgetype) != 0 {
            let pid = ctx.s(e.source)?.id;
            match map_sets.get(&pid) {
              Some(Some(set_pred)) => set.union_with(set_pred),
              _ => {
                if let Some(set_pred) = self.map_support_points.get(&pid) {
                  set.union_with(set_pred);
                }
              }
            }
          }
        }

        map_sets.insert(sid, Some(set));

        iterate |= self.run_action(ctx, action, stat, &map_sets)?;

        // remove reachability information of fully processed nodes (saves memory)
        for prededge in &preds {
          let e = ctx.edge(*prededge)?;
          if (e.type_ & edgetype) != 0 {
            let pred = e.source;
            let pid = ctx.s(pred)?.id;
            if map_sets.contains_key(&pid) {
              let mut remstat = true;
              for sucedge in ctx.get_all_successor_edges(pred)? {
                let se = ctx.edge(sucedge)?;
                if (se.type_ & edgetype) != 0 {
                  let did = ctx.s(se.destination)?.id;
                  if !map_sets.contains_key(&did) {
                    remstat = false;
                    break;
                  }
                }
              }
              if remstat {
                map_sets.insert(pid, None);
              }
            }
          }
        }
      }

      if !iterate {
        break;
      }
      rounds += 1;
      if rounds > limit {
        return Err(DecompError::illegal_state("reachability iteration does not converge"));
      }
    }
    Ok(())
  }
}

fn reach_set(map_sets: &MapSets, id: i32) -> Result<IdSet> {
  match map_sets.get(&id) {
    Some(Some(s)) => Ok(s.clone()),
    _ => Err(DecompError::null(format!("missing reachability set of {}", id))),
  }
}

/// `SupportComponent.identify(component, mapSupportPoints, dom)`: returns the loop header
/// (the supported point) if the component is an isolated loop entirely dominated by it.
fn identify_support_component(
  ctx: &Ctx,
  component: &[StatId],
  map_support_points: &HashMap<i32, IdSet>,
  dom: &DominatorEngine,
) -> Result<Option<StatId>> {
  let mut self_support_points = 0usize;
  let mut supported_all: HashSet<StatId> = HashSet::new();
  for st in component {
    let sid = ctx.s(*st)?.id;
    if map_support_points.contains_key(&sid) {
      // TODO: continue -> general?
      for edge in ctx.get_successor_edge_view(*st, TYPE_REGULAR)? {
        let dest = ctx.edge(*edge)?.destination;

        if !component.contains(&dest) {
          // Support point supports statement outside of component, invalid
          return Ok(None);
        }
        // If the successor is a dominator of the current statement, then we know that it must be an earlier statement, so the successor is supported point
        if dom.is_dominator(sid, ctx.s(dest)?.id)? {
          supported_all.insert(dest);
        }
      }
      // no filter needed as this is coming from the component itself
      self_support_points += 1;
    }
  }

  // There should only be a single component that is supported: if there's more, then we know that there is a nested loop
  if supported_all.len() != 1 {
    return Ok(None);
  }

  // Somehow got no support points- should be impossible!
  if self_support_points == 0 {
    return Ok(None);
  }

  // Find all edges leaving this component. There should only be one, and that is the edge leading into the header!
  let mut outgoing = Vec::new();
  for st in component {
    for edge in ctx.get_predecessor_edges(*st, TYPE_REGULAR)? {
      if !component.contains(&ctx.edge(edge)?.source) {
        outgoing.push(*st);
      }
    }
  }

  if outgoing.len() != 1 {
    return Ok(None);
  }

  // Ensure that the header is the dominator of every node in the component
  let head = *outgoing.first().ok_or_else(|| DecompError::index("no component header"))?;
  let head_id = ctx.s(head)?.id;
  for st in component {
    if !dom.is_dominator(ctx.s(*st)?.id, head_id)? {
      return Ok(None);
    }
  }

  Ok(Some(head))
}
