//! Port of `IrreducibleCFGDeobfuscator`: splitting of nodes in irreducible statement graphs.

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::StatId;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_EXCEPTION, TYPE_REGULAR};
use crate::modules::decompiler::stats::{EdgeDirection, StatKind, STATEDGE_DIRECT_ALL};
use crate::util::depth;

/// `isStatementIrreducible(statement)`: applies the T1/T2 reductions; the graph is
/// irreducible iff more than one node remains.
pub fn is_statement_irreducible(ctx: &Ctx, statement: StatId) -> Result<bool> {
  struct Node {
    preds: HashSet<i32>,
    succs: HashSet<i32>,
  }

  let mut map_nodes: HashMap<i32, Node> = HashMap::new();
  // keep a deterministic visiting order (the result does not depend on it)
  let mut order: Vec<i32> = Vec::new();

  // checking exceptions and creating nodes
  for stat in ctx.stats_of(statement)? {
    if !ctx.get_successor_edges(stat, TYPE_EXCEPTION)?.is_empty() {
      return Ok(false);
    }
    let id = ctx.s(stat)?.id;
    map_nodes.insert(id, Node { preds: HashSet::new(), succs: HashSet::new() });
    order.push(id);
  }

  // connecting nodes
  for stat in ctx.stats_of(statement)? {
    let id = ctx.s(stat)?.id;
    for succ in ctx.get_neighbours(stat, TYPE_REGULAR, EdgeDirection::Forward)? {
      let sid = ctx.s(succ)?.id;
      if !map_nodes.contains_key(&sid) {
        return Err(DecompError::null("successor outside of the statement"));
      }
      if let Some(n) = map_nodes.get_mut(&id) {
        n.succs.insert(sid);
      }
      if let Some(n) = map_nodes.get_mut(&sid) {
        n.preds.insert(id);
      }
    }
  }

  // transforming and reducing the graph
  loop {
    let mut ttype = 0;
    let mut node: Option<i32> = None;

    for id in &order {
      let nd = match map_nodes.get(id) {
        Some(n) => n,
        None => continue,
      };
      if nd.succs.contains(id) {
        // T1
        ttype = 1;
      } else if nd.preds.len() == 1 {
        // T2
        ttype = 2;
      }

      if ttype != 0 {
        node = Some(*id);
        break;
      }
    }

    match node {
      Some(id) => {
        if ttype == 1 {
          if let Some(n) = map_nodes.get_mut(&id) {
            n.succs.remove(&id);
            n.preds.remove(&id);
          }
        } else {
          let (pred, succs) = match map_nodes.get(&id) {
            Some(n) => (n.preds.iter().next().copied(), n.succs.clone()),
            None => (None, HashSet::new()),
          };
          let pred = pred.ok_or_else(|| DecompError::illegal_state("T2 node without predecessor"))?;

          if let Some(p) = map_nodes.get_mut(&pred) {
            p.succs.extend(succs.iter().copied());
            p.succs.remove(&id);
          }

          for succ in &succs {
            if let Some(s) = map_nodes.get_mut(succ) {
              s.preds.remove(&id);
              s.preds.insert(pred);
            }
          }

          map_nodes.remove(&id);
          order.retain(|x| *x != id);
        }
      }
      None => {
        // no transformation applicable
        return Ok(map_nodes.len() > 1); // reducible iff one node remains
      }
    }
  }
}

fn get_candidate_for_splitting(ctx: &Ctx, statement: StatId) -> Result<Option<StatId>> {
  let mut candidate: Option<StatId> = None;
  let mut size_candidate = i32::MAX;
  let mut succs_candidate = i32::MAX;

  for stat in ctx.stats_of(statement)? {
    let set_preds = ctx.get_neighbours_set(stat, TYPE_REGULAR, EdgeDirection::Backward)?;

    if set_preds.len() > 1 {
      let succ_count = ctx.get_neighbours_set(stat, TYPE_REGULAR, EdgeDirection::Forward)?.len() as i32;
      if succ_count <= succs_candidate {
        let size = get_statement_size(ctx, stat)?.wrapping_mul(set_preds.len() as i32 - 1);

        if succ_count < succs_candidate || size < size_candidate {
          candidate = Some(stat);
          size_candidate = size;
          succs_candidate = succ_count;
        }
      }
    }
  }
  Ok(candidate)
}

/// `splitIrreducibleNode(statement)`
pub fn split_irreducible_node(ctx: &mut Ctx, statement: StatId) -> Result<bool> {
  let splitnode = match get_candidate_for_splitting(ctx, statement)? {
    Some(s) => s,
    None => return Ok(false),
  };

  let enteredge = *ctx
    .get_predecessor_edges(splitnode, TYPE_REGULAR)?
    .first()
    .ok_or_else(|| DecompError::illegal_state("split node without predecessor"))?;
  let enter_source = ctx.edge(enteredge)?.source;

  // copy the smallest statement
  let mut map_alt_to_copies: HashMap<StatId, StatId> = HashMap::new();
  let splitcopy = copy_statement(ctx, splitnode, None, &mut map_alt_to_copies)?;
  init_copied_statement(ctx, splitcopy)?;

  // insert the copy
  ctx.sm(splitcopy)?.parent = Some(statement);
  let cid = ctx.s(splitcopy)?.id;
  ctx.sm(statement)?.stats.add_with_key(splitcopy, cid);

  // switch input edges
  for prededge in ctx.get_predecessor_edges(splitnode, STATEDGE_DIRECT_ALL)? {
    let (source, closure) = {
      let e = ctx.edge(prededge)?;
      (e.source, e.closure)
    };
    if source == enter_source || closure == Some(enter_source) {
      ctx.remove_predecessor(splitnode, prededge)?;
      ctx.change_edge_node(EdgeDirection::Forward, prededge, splitcopy)?;
      ctx.add_predecessor(splitcopy, prededge)?;
    }
  }

  // connect successors
  for succ in ctx.get_successor_edges(splitnode, STATEDGE_DIRECT_ALL)? {
    let (t, d, c) = {
      let e = ctx.edge(succ)?;
      (e.type_, e.destination, e.closure)
    };
    ctx.add_new_successor(splitcopy, StatEdge::with_closure(t, splitcopy, d, c))?;
  }

  Ok(true)
}

fn get_statement_size(ctx: &Ctx, statement: StatId) -> Result<i32> {
  let _g = depth::guard()?;
  match &ctx.s(statement)?.kind {
    StatKind::BasicBlock(b) => Ok(ctx.block(b.block)?.seq.length() as i32),
    _ => {
      let mut sum = 0i32;
      for st in ctx.stats_of(statement)? {
        sum = sum.wrapping_add(get_statement_size(ctx, st)?);
      }
      Ok(sum)
    }
  }
}

fn copy_statement(ctx: &mut Ctx, from: StatId, to: Option<StatId>, map_alt_to_copies: &mut HashMap<StatId, StatId>) -> Result<StatId> {
  let _g = depth::guard()?;
  let to = match to {
    Some(t) => t,
    None => {
      // first outer invocation
      let t = ctx.get_simple_copy(from)?;
      map_alt_to_copies.insert(from, t);
      t
    }
  };

  // copy statements
  let from_stats = ctx.stats_of(from)?;
  for st in &from_stats {
    let stcopy = ctx.get_simple_copy(*st)?;
    let id = ctx.s(stcopy)?.id;
    ctx.sm(to)?.stats.add_with_key(stcopy, id);
    map_alt_to_copies.insert(*st, stcopy);
  }

  // copy edges
  let to_stats = ctx.stats_of(to)?;
  for (i, stold) in from_stats.iter().enumerate() {
    let stnew = *to_stats.get(i).ok_or_else(|| DecompError::index("copied statement index"))?;
    for edgeold in ctx.get_successor_edges(*stold, STATEDGE_DIRECT_ALL)? {
      // type cannot be TYPE_EXCEPTION (checked in isIrreducibleTriangle)
      let (t, d, c) = {
        let e = ctx.edge(edgeold)?;
        (e.type_, e.destination, e.closure)
      };
      let d = map_alt_to_copies.get(&d).copied().unwrap_or(d);
      let c = c.map(|c| map_alt_to_copies.get(&c).copied().unwrap_or(c));
      ctx.add_new_successor(stnew, StatEdge::with_closure(t, stnew, d, c))?;
    }
  }

  // recurse statements
  for (i, stold) in from_stats.iter().enumerate() {
    let stnew = *to_stats.get(i).ok_or_else(|| DecompError::index("copied statement index"))?;
    copy_statement(ctx, *stold, Some(stnew), map_alt_to_copies)?;
  }

  Ok(to)
}

fn init_copied_statement(ctx: &mut Ctx, statement: StatId) -> Result<()> {
  let _g = depth::guard()?;
  ctx.init_simple_copy(statement)?;
  ctx.sm(statement)?.copied = true;

  for st in ctx.stats_of(statement)? {
    ctx.sm(st)?.parent = Some(statement);
    init_copied_statement(ctx, st)?;
  }
  Ok(())
}
