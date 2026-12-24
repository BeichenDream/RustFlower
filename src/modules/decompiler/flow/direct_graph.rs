//! Ports of `DirectGraph`, `DirectNode`, `DirectEdge`, `DirectNodeType` and `DirectEdgeType`.
//!
//! In the Java implementation the expression list of a direct node is usually the very
//! same list object as the one of the statement it was created from, so that passes working
//! on the flattened graph modify the statements in place. Here a node refers to the owning
//! list through an [`ExprListRef`].

use std::cell::RefCell;
use std::collections::VecDeque;

use foldhash::HashMap;
use smallvec::SmallVec;

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::stats::{StatKind, StatementType};

/// Index of a node inside its [`DirectGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DNodeId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirectNodeType {
  Direct,
  Tail,
  Init,
  Condition,
  Increment,
  Try,
  Catch,
  CombinedCatch,
  Finally,
  FinallyEnd,
  ForeachVardef,
  Case,
}

impl DirectNodeType {
  fn name(self) -> &'static str {
    match self {
      DirectNodeType::Direct => "",
      DirectNodeType::Tail => "tail",
      DirectNodeType::Init => "init",
      DirectNodeType::Condition => "condition",
      DirectNodeType::Increment => "increment",
      DirectNodeType::Try => "try",
      DirectNodeType::Catch => "catch",
      DirectNodeType::CombinedCatch => "combined_catch",
      DirectNodeType::Finally => "finally",
      DirectNodeType::FinallyEnd => "finally_end",
      DirectNodeType::ForeachVardef => "foreach_vardef",
      DirectNodeType::Case => "case",
    }
  }

  pub fn make_id(self, stat_id: i32) -> String {
    match self {
      DirectNodeType::Direct => stat_id.to_string(),
      _ => format!("{}_{}", stat_id, self.name()),
    }
  }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirectEdgeType {
  Regular,
  Exception,
}

impl DirectEdgeType {
  pub const TYPES: [DirectEdgeType; 2] = [DirectEdgeType::Regular, DirectEdgeType::Exception];

  fn slot(self) -> usize {
    match self {
      DirectEdgeType::Regular => 0,
      DirectEdgeType::Exception => 1,
    }
  }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DirectEdge {
  pub source: DNodeId,
  pub destination: DNodeId,
  pub type_: DirectEdgeType,
}

impl DirectEdge {
  pub fn of(source: DNodeId, destination: DNodeId) -> Self {
    DirectEdge { source, destination, type_: DirectEdgeType::Regular }
  }

  pub fn exception(source: DNodeId, destination: DNodeId) -> Self {
    DirectEdge { source, destination, type_: DirectEdgeType::Exception }
  }
}

/// Single expression slots of statements (`List<Exprent>` of size one in Java).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeadKind {
  If,
  Switch,
  Sync,
  DoInit,
  DoCondition,
  DoInc,
}

/// The expression list of a direct node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprListRef {
  /// A list owned by the node itself.
  Own(Vec<ExprId>),
  /// `Statement.exprents` of a basic block.
  Stat(StatId),
  /// `CatchStatement.resources`
  Resources(StatId),
  /// A single expression slot of a statement; an empty slot is an empty list.
  Head(StatId, HeadKind),
}

fn head_get(ctx: &Ctx, stat: StatId, kind: HeadKind) -> Result<Option<ExprId>> {
  let s = ctx.s(stat)?;
  Ok(match (&s.kind, kind) {
    (StatKind::If(d), HeadKind::If) => d.head,
    (StatKind::Switch(d), HeadKind::Switch) => d.head,
    (StatKind::Synchronized(d), HeadKind::Sync) => d.head,
    (StatKind::Do(d), HeadKind::DoInit) => d.init,
    (StatKind::Do(d), HeadKind::DoCondition) => d.condition,
    (StatKind::Do(d), HeadKind::DoInc) => d.inc,
    _ => return Err(DecompError::class_cast(format!("statement {} has no {:?} expression", s, kind))),
  })
}

fn head_set(ctx: &mut Ctx, stat: StatId, kind: HeadKind, value: Option<ExprId>) -> Result<()> {
  let s = ctx.sm(stat)?;
  match (&mut s.kind, kind) {
    (StatKind::If(d), HeadKind::If) => d.head = value,
    (StatKind::Switch(d), HeadKind::Switch) => d.head = value,
    (StatKind::Synchronized(d), HeadKind::Sync) => d.head = value,
    (StatKind::Do(d), HeadKind::DoInit) => d.init = value,
    (StatKind::Do(d), HeadKind::DoCondition) => d.condition = value,
    (StatKind::Do(d), HeadKind::DoInc) => d.inc = value,
    _ => return Err(DecompError::class_cast(format!("statement has no {:?} expression", kind))),
  }
  Ok(())
}

#[derive(Debug, Clone)]
pub struct DirectNode {
  pub type_: DirectNodeType,
  /// The id of the statement the node was created for (part of the node id).
  pub stat_id: i32,
  /// The node id (`DirectNode.id`, a string of the statement id and the node type) as a number:
  /// nodes with the same id have the same key. Keys are dense indices from 0.
  pub key: u32,
  /// The basic block statement this node was created from, if any.
  pub block: Option<StatId>,
  pub statement: StatId,
  pub exprents: ExprListRef,
  /// regular and exception edges (most nodes have one or two of a kind: kept inline)
  successors: [SmallVec<[DirectEdge; 2]>; 2],
  predecessors: [SmallVec<[DirectEdge; 2]>; 2],
  pub try_finally: Option<DNodeId>,
}

impl DirectNode {
  /// `DirectNode.id`
  pub fn id(&self) -> String {
    self.type_.make_id(self.stat_id)
  }

  pub fn successors(&self, t: DirectEdgeType) -> &[DirectEdge] {
    self.successors.get(t.slot()).map(|v| v.as_slice()).unwrap_or(&[])
  }

  pub fn predecessors(&self, t: DirectEdgeType) -> &[DirectEdge] {
    self.predecessors.get(t.slot()).map(|v| v.as_slice()).unwrap_or(&[])
  }

  pub fn has_successors(&self, t: DirectEdgeType) -> bool {
    !self.successors(t).is_empty()
  }

  pub fn has_predecessors(&self, t: DirectEdgeType) -> bool {
    !self.predecessors(t).is_empty()
  }
}

/// Buffers of the reverse post order (kept with the graph, see [`SpareBuffers`]).
#[derive(Debug, Clone, Default)]
struct OrderScratch {
  /// nodes on the path with the index of the next successor to look at
  stack: Vec<(DNodeId, usize)>,
  visited: Vec<bool>,
  /// nodes in the order they are finished (post order)
  finished: Vec<DNodeId>,
}

/// The buffers of a dropped graph, cleared, for the next graph of the thread: the decompiler
/// builds direct graphs again and again (every SSA construction of every pass), and their tables
/// would otherwise grow from nothing every time.
#[derive(Default)]
struct SpareBuffers {
  store: Vec<DirectNode>,
  nodes: Vec<DNodeId>,
  keys: HashMap<(DirectNodeType, i32), u32>,
  extra_nodes: Vec<DNodeId>,
  map_neg_if_branch: HashMap<u32, u32>,
  scratch: OrderScratch,
}

/// The buffers of graphs with more nodes are not kept (the memory of one huge method).
const SPARE_MAX_NODES: usize = 512;

/// Number of spare buffers per thread: the graph of an SSA construction is usually alive while
/// another graph is built and dropped.
const SPARES: usize = 2;

thread_local! {
  static SPARE_BUFFERS: RefCell<Vec<SpareBuffers>> = const { RefCell::new(Vec::new()) };
}

/// Frees the spare buffers of the thread.
pub fn release_spares() {
  let _ = SPARE_BUFFERS.try_with(|spares| spares.try_borrow_mut().map(|mut s| *s = Vec::new()));
}

#[derive(Debug, Clone, Default)]
pub struct DirectGraph {
  store: Vec<DirectNode>,
  /// `nodes` (the key of every node is its id)
  pub nodes: Vec<DNodeId>,
  /// node id (node type, statement id) -> key
  keys: HashMap<(DirectNodeType, i32), u32>,
  pub extra_nodes: Vec<DNodeId>,
  pub first: Option<DNodeId>,
  /// negative if branches (recorded for handling of && and ||), by node keys
  pub map_neg_if_branch: HashMap<u32, u32>,
  scratch: OrderScratch,
}

impl Drop for DirectGraph {
  fn drop(&mut self) {
    let capacity = self.store.capacity();
    if capacity == 0 || capacity > SPARE_MAX_NODES {
      return;
    }
    let mut spare = SpareBuffers {
      store: std::mem::take(&mut self.store),
      nodes: std::mem::take(&mut self.nodes),
      keys: std::mem::take(&mut self.keys),
      extra_nodes: std::mem::take(&mut self.extra_nodes),
      map_neg_if_branch: std::mem::take(&mut self.map_neg_if_branch),
      scratch: std::mem::take(&mut self.scratch),
    };
    spare.store.clear();
    spare.nodes.clear();
    spare.keys.clear();
    spare.extra_nodes.clear();
    spare.map_neg_if_branch.clear();
    // (the scratch buffers are cleared when used)
    let _ = SPARE_BUFFERS.try_with(|spares| {
      if let Ok(mut spares) = spares.try_borrow_mut() {
        if spares.len() < SPARES {
          spares.push(spare);
        } else if let Some(smallest) = spares.iter_mut().min_by_key(|b| b.store.capacity()) {
          // the larger buffers are kept
          if smallest.store.capacity() < capacity {
            *smallest = spare;
          }
        }
      }
    });
  }
}

impl DirectGraph {
  /// The data of all nodes (for renumbering the statement and expression ids they refer to).
  pub fn nodes_data_mut(&mut self) -> &mut [DirectNode] {
    &mut self.store
  }

  /// A new graph (with the buffers of the last dropped graph of the thread, if any).
  pub fn new() -> Self {
    let spare = SPARE_BUFFERS.try_with(|spares| spares.try_borrow_mut().ok().and_then(|mut s| s.pop())).ok().flatten();
    match spare {
      Some(b) => DirectGraph {
        store: b.store,
        nodes: b.nodes,
        keys: b.keys,
        extra_nodes: b.extra_nodes,
        first: None,
        map_neg_if_branch: b.map_neg_if_branch,
        scratch: b.scratch,
      },
      None => DirectGraph::default(),
    }
  }

  /// `DirectNode.forStat(type, statement, tryFinally)`; the node is not yet added to `nodes`.
  pub fn create_node(&mut self, ctx: &Ctx, type_: DirectNodeType, statement: StatId, try_finally: Option<DNodeId>) -> Result<DNodeId> {
    let stat_id = ctx.s(statement)?.id;
    let next_key = self.keys.len() as u32;
    let key = *self.keys.entry((type_, stat_id)).or_insert(next_key);
    let node = DirectNode {
      type_,
      stat_id,
      key,
      block: None,
      statement,
      exprents: ExprListRef::Own(Vec::new()),
      successors: [SmallVec::new(), SmallVec::new()],
      predecessors: [SmallVec::new(), SmallVec::new()],
      try_finally,
    };
    let id = DNodeId(self.store.len() as u32);
    self.store.push(node);
    Ok(id)
  }

  pub fn node(&self, id: DNodeId) -> Result<&DirectNode> {
    self.store.get(id.0 as usize).ok_or_else(|| DecompError::index(format!("direct node {} not found", id.0)))
  }

  pub fn node_mut(&mut self, id: DNodeId) -> Result<&mut DirectNode> {
    self.store.get_mut(id.0 as usize).ok_or_else(|| DecompError::index(format!("direct node {} not found", id.0)))
  }

  pub fn first(&self) -> Result<DNodeId> {
    self.first.ok_or_else(|| DecompError::null("direct graph has no first node"))
  }

  /// Number of distinct node ids (keys are below it).
  pub fn key_count(&self) -> usize {
    self.keys.len()
  }

  // --------------------------------------------------------------------------
  // expression lists
  // --------------------------------------------------------------------------

  /// Snapshot of the expression list of a node, inline for the usual short lists.
  pub fn exprents_inline(&self, ctx: &Ctx, node: DNodeId) -> Result<SmallVec<[ExprId; 8]>> {
    Ok(match &self.node(node)?.exprents {
      ExprListRef::Own(v) => SmallVec::from_slice(v),
      ExprListRef::Stat(s) => ctx.s(*s)?.exprents.as_deref().map(SmallVec::from_slice).unwrap_or_default(),
      ExprListRef::Resources(s) => ctx.s(*s)?.as_catch().map(|d| SmallVec::from_slice(&d.resources)).unwrap_or_default(),
      ExprListRef::Head(s, k) => head_get(ctx, *s, *k)?.into_iter().collect(),
    })
  }

  /// Snapshot of the expression list of a node.
  pub fn exprents(&self, ctx: &Ctx, node: DNodeId) -> Result<Vec<ExprId>> {
    Ok(match &self.node(node)?.exprents {
      ExprListRef::Own(v) => v.clone(),
      ExprListRef::Stat(s) => ctx.s(*s)?.exprents.clone().unwrap_or_default(),
      ExprListRef::Resources(s) => ctx.s(*s)?.as_catch().map(|d| d.resources.clone()).unwrap_or_default(),
      ExprListRef::Head(s, k) => head_get(ctx, *s, *k)?.into_iter().collect(),
    })
  }

  pub fn exprent_count(&self, ctx: &Ctx, node: DNodeId) -> Result<usize> {
    Ok(match &self.node(node)?.exprents {
      ExprListRef::Own(v) => v.len(),
      ExprListRef::Stat(s) => ctx.s(*s)?.exprents.as_ref().map(|e| e.len()).unwrap_or(0),
      ExprListRef::Resources(s) => ctx.s(*s)?.as_catch().map(|d| d.resources.len()).unwrap_or(0),
      ExprListRef::Head(s, k) => usize::from(head_get(ctx, *s, *k)?.is_some()),
    })
  }

  pub fn exprent_at(&self, ctx: &Ctx, node: DNodeId, i: usize) -> Result<Option<ExprId>> {
    Ok(match &self.node(node)?.exprents {
      ExprListRef::Own(v) => v.get(i).copied(),
      ExprListRef::Stat(s) => ctx.s(*s)?.exprents.as_ref().and_then(|e| e.get(i).copied()),
      ExprListRef::Resources(s) => ctx.s(*s)?.as_catch().and_then(|d| d.resources.get(i).copied()),
      ExprListRef::Head(s, k) => {
        if i == 0 {
          head_get(ctx, *s, *k)?
        } else {
          None
        }
      }
    })
  }

  /// `node.exprents.set(i, e)`
  pub fn set_exprent(&mut self, ctx: &mut Ctx, node: DNodeId, i: usize, e: ExprId) -> Result<()> {
    let oob = || DecompError::index(format!("Index {} out of bounds", i));
    match self.node_mut(node)?.exprents.clone() {
      ExprListRef::Own(_) => {
        if let ExprListRef::Own(v) = &mut self.node_mut(node)?.exprents {
          *v.get_mut(i).ok_or_else(oob)? = e;
        }
      }
      ExprListRef::Stat(s) => {
        let list = ctx.sm(s)?.exprents.as_mut().ok_or_else(|| DecompError::null("statement without expressions"))?;
        *list.get_mut(i).ok_or_else(oob)? = e;
      }
      ExprListRef::Resources(s) => {
        let d = ctx.sm(s)?.as_catch_mut().ok_or_else(|| DecompError::class_cast("not a CatchStatement"))?;
        *d.resources.get_mut(i).ok_or_else(oob)? = e;
      }
      ExprListRef::Head(s, k) => {
        if i != 0 || head_get(ctx, s, k)?.is_none() {
          return Err(oob());
        }
        head_set(ctx, s, k, Some(e))?;
      }
    }
    Ok(())
  }

  /// `node.exprents.remove(i)`
  pub fn remove_exprent(&mut self, ctx: &mut Ctx, node: DNodeId, i: usize) -> Result<ExprId> {
    let oob = || DecompError::index(format!("Index {} out of bounds", i));
    match self.node_mut(node)?.exprents.clone() {
      ExprListRef::Own(_) => {
        if let ExprListRef::Own(v) = &mut self.node_mut(node)?.exprents {
          if i < v.len() {
            return Ok(v.remove(i));
          }
        }
        Err(oob())
      }
      ExprListRef::Stat(s) => {
        let list = ctx.sm(s)?.exprents.as_mut().ok_or_else(|| DecompError::null("statement without expressions"))?;
        if i < list.len() {
          Ok(list.remove(i))
        } else {
          Err(oob())
        }
      }
      ExprListRef::Resources(s) => {
        let d = ctx.sm(s)?.as_catch_mut().ok_or_else(|| DecompError::class_cast("not a CatchStatement"))?;
        if i < d.resources.len() {
          Ok(d.resources.remove(i))
        } else {
          Err(oob())
        }
      }
      ExprListRef::Head(s, k) => {
        let cur = head_get(ctx, s, k)?;
        match (i, cur) {
          (0, Some(e)) => {
            head_set(ctx, s, k, None)?;
            Ok(e)
          }
          _ => Err(oob()),
        }
      }
    }
  }

  /// `node.exprents.add(i, e)`
  pub fn insert_exprent(&mut self, ctx: &mut Ctx, node: DNodeId, i: usize, e: ExprId) -> Result<()> {
    let oob = || DecompError::index(format!("Index {} out of bounds", i));
    match self.node_mut(node)?.exprents.clone() {
      ExprListRef::Own(_) => {
        if let ExprListRef::Own(v) = &mut self.node_mut(node)?.exprents {
          if i > v.len() {
            return Err(oob());
          }
          v.insert(i, e);
        }
      }
      ExprListRef::Stat(s) => {
        let list = ctx.sm(s)?.exprents.get_or_insert_with(Vec::new);
        if i > list.len() {
          return Err(oob());
        }
        list.insert(i, e);
      }
      ExprListRef::Resources(s) => {
        let d = ctx.sm(s)?.as_catch_mut().ok_or_else(|| DecompError::class_cast("not a CatchStatement"))?;
        if i > d.resources.len() {
          return Err(oob());
        }
        d.resources.insert(i, e);
      }
      ExprListRef::Head(s, k) => {
        if i != 0 || head_get(ctx, s, k)?.is_some() {
          return Err(DecompError::illegal_state("single expression slot is already occupied"));
        }
        head_set(ctx, s, k, Some(e))?;
      }
    }
    Ok(())
  }

  // --------------------------------------------------------------------------
  // edges
  // --------------------------------------------------------------------------

  /// `DirectNode.addSuccessor(edge)`
  pub fn add_successor(&mut self, edge: DirectEdge) -> Result<()> {
    let slot = edge.type_.slot();
    {
      let src = self.node_mut(edge.source)?;
      if let Some(list) = src.successors.get_mut(slot) {
        if !list.contains(&edge) {
          list.push(edge);
        }
      }
    }
    let dst = self.node_mut(edge.destination)?;
    if let Some(list) = dst.predecessors.get_mut(slot) {
      if !list.contains(&edge) {
        list.push(edge);
      }
    }
    Ok(())
  }

  /// `sortReversePostOrder()`
  pub fn sort_reverse_post_order(&mut self, ctx: &Ctx) -> Result<()> {
    let first = self.first()?;
    // the buffers of the graph (reused), see `add_to_reverse_post_order_list_iterative`
    let mut scratch = std::mem::take(&mut self.scratch);
    let res = self.sort_reverse_post_order_with(ctx, first, &mut scratch);
    self.scratch = scratch;
    res
  }

  fn sort_reverse_post_order_with(&mut self, ctx: &Ctx, first: DNodeId, scratch: &mut OrderScratch) -> Result<()> {
    self.add_to_post_order_list_iterative(first, scratch)?;
    // the reverse post order is `finished` backwards

    // Include unreachable nodes in the graph structure
    let mut unreachable: Vec<DNodeId> = Vec::new();
    if scratch.finished.len() != self.nodes.len() {
      // reached (all reached nodes are finished) or already listed as unreachable (node ids are
      // dense indices)
      let seen = &mut scratch.visited;
      for n in self.nodes.iter() {
        if seen.get(n.0 as usize).copied().unwrap_or(false) {
          continue;
        }
        let stat = self.node(*n)?.statement;
        if ctx.s(stat)?.type_ == StatementType::DummyExit {
          continue;
        }
        if let Some(s) = seen.get_mut(n.0 as usize) {
          *s = true;
        }
        unreachable.push(*n);
      }
      // FIXME: addFirst is bad! this will mess with the graph structure! but it's needed to properly handle
      // unreachable blocks in SSA, by making these blocks be processed first!
      self.extra_nodes.extend_from_slice(&unreachable);
    }

    // (every unreachable node is added first: they come in reverse order)
    self.nodes.clear();
    self.nodes.extend(unreachable.iter().rev());
    self.nodes.extend(scratch.finished.iter().rev());
    Ok(())
  }

  /// The nodes reachable from `root` in post order (`scratch.finished`, the Java list built with
  /// `addFirst` backwards); `scratch.visited` marks them.
  fn add_to_post_order_list_iterative(&self, root: DNodeId, scratch: &mut OrderScratch) -> Result<()> {
    let OrderScratch { stack, visited, finished } = scratch;
    stack.clear();
    finished.clear();
    finished.reserve(self.nodes.len());
    // node ids are dense indices
    visited.clear();
    visited.resize(self.store.len(), false);
    stack.push((root, 0));

    while let Some(&(node, next)) = stack.last() {
      if let Some(v) = visited.get_mut(node.0 as usize) {
        *v = true;
      }

      let succs = self.node(node)?.successors(DirectEdgeType::Regular);
      let mut index = next;
      let mut unvisited = None;
      while let Some(e) = succs.get(index) {
        index += 1;
        if !visited.get(e.destination.0 as usize).copied().unwrap_or(false) {
          unvisited = Some(e.destination);
          break;
        }
      }

      match unvisited {
        Some(succ) => {
          // continue with the next successor when coming back
          if let Some(top) = stack.last_mut() {
            top.1 = index;
          }
          stack.push((succ, 0));
        }
        None => {
          finished.push(node);
          stack.pop();
        }
      }
    }
    Ok(())
  }

  /// `iterateExprents(iter)`. The callback returns 0 (continue), 1 (cancel) or 2 (delete).
  pub fn iterate_exprents<F>(&mut self, ctx: &mut Ctx, mut iter: F) -> Result<bool>
  where
    F: FnMut(&mut Ctx, ExprId) -> Result<i32>,
  {
    let first = match self.first {
      Some(f) => f,
      None => return Ok(true),
    };
    let mut stack: VecDeque<DNodeId> = VecDeque::new();
    stack.push_back(first);
    // node ids are dense indices
    let mut set_visited: Vec<bool> = vec![false; self.store.len()];

    while let Some(node) = stack.pop_front() {
      match set_visited.get_mut(node.0 as usize) {
        Some(true) => continue,
        Some(v) => *v = true,
        // not a node of this graph: the lookup below fails
        None => {}
      }

      let mut i = 0usize;
      while i < self.exprent_count(ctx, node)? {
        let expr = match self.exprent_at(ctx, node, i)? {
          Some(e) => e,
          None => {
            i += 1;
            continue;
          }
        };
        let res = iter(ctx, expr)?;
        if res == 1 {
          return Ok(false);
        }
        if res == 2 {
          self.remove_exprent(ctx, node, i)?;
        } else {
          i += 1;
        }
      }

      stack.extend(self.node(node)?.successors(DirectEdgeType::Regular).iter().map(|suc| suc.destination));
    }
    Ok(true)
  }

  /// `iterateExprentsDeep(itr)`: visits all sub-expressions as well. Only 0 and 1 are allowed.
  pub fn iterate_exprents_deep<F>(&mut self, ctx: &mut Ctx, mut itr: F) -> Result<bool>
  where
    F: FnMut(&mut Ctx, ExprId) -> Result<i32>,
  {
    self.iterate_exprents(ctx, |ctx, exprent| {
      for expr in crate::modules::decompiler::exps::ops::get_all_exprents_self(ctx, exprent, true)? {
        let res = itr(ctx, expr)?;
        if res == 1 {
          return Ok(res);
        } else if res != 0 {
          return Err(DecompError::illegal_state(format!("Unsupported operation: {}", res)));
        }
      }
      Ok(0)
    })
  }

  /// All node ids (in `nodes` order).
  pub fn node_ids(&self) -> Vec<DNodeId> {
    self.nodes.to_vec()
  }

  /// Number of nodes ever created.
  pub fn store_len(&self) -> usize {
    self.store.len()
  }
}
