//! Arena compaction.
//!
//! Java frees IR that is no longer referenced with its garbage collector. Here every node lives in
//! the arena of its top-level class until the arena is dropped, and the decompilation passes create
//! a lot of short-lived nodes (simplified copies of expressions, statement trees rebuilt by the
//! finally processing, ...): once a class is processed, most of its arena is unreachable.
//! [`Ctx::compact_arena`] keeps only what is still reachable — like a garbage collection — and
//! renumbers the nodes.
//!
//! The roots are everything outside of the arena that stores arena ids:
//! - the method wrappers of the class wrappers that are still attached to a class node: their root
//!   statements and their cached flattened graphs (Java never invalidates that cache, so the graph
//!   may reference nodes the statement tree no longer contains),
//! - the field initializers of those class wrappers,
//! - `ClassNode.super_invocation`.
//!
//! Every id stored in a reachable node is followed (parents, edges, statements referenced by
//! expressions, ...), so whatever Java can still reach is kept. Nodes keep their relative order,
//! so comparing or sorting ids gives the same results as before.

use foldhash::HashSet;

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{Arena, BlockId, EdgeId, ExprId, MdId, NodeId, StatId, WrapperId};
use crate::modules::decompiler::exps::{ExprKind, Exprent};
use crate::modules::decompiler::flow::direct_graph::{DirectGraph, ExprListRef};
use crate::modules::decompiler::stat_edge::StatEdge;
use crate::modules::decompiler::stats::{StatKind, Statement};
use crate::code::cfg::basic_block::BasicBlock;

/// Receives every arena id stored in a node (and may replace it).
trait IdVisitor {
  fn expr(&mut self, id: &mut ExprId) -> Result<()>;
  fn stat(&mut self, id: &mut StatId) -> Result<()>;
  fn edge(&mut self, id: &mut EdgeId) -> Result<()>;
  fn block(&mut self, id: &mut BlockId) -> Result<()>;
  fn md(&mut self, id: &mut MdId) -> Result<()>;
}

fn visit_opt_expr(id: &mut Option<ExprId>, v: &mut impl IdVisitor) -> Result<()> {
  match id {
    Some(e) => v.expr(e),
    None => Ok(()),
  }
}

fn visit_opt_stat(id: &mut Option<StatId>, v: &mut impl IdVisitor) -> Result<()> {
  match id {
    Some(s) => v.stat(s),
    None => Ok(()),
  }
}

fn visit_opt_edge(id: &mut Option<EdgeId>, v: &mut impl IdVisitor) -> Result<()> {
  match id {
    Some(e) => v.edge(e),
    None => Ok(()),
  }
}

fn visit_exprs(ids: &mut [ExprId], v: &mut impl IdVisitor) -> Result<()> {
  for e in ids {
    v.expr(e)?;
  }
  Ok(())
}

fn visit_expr(e: &mut Exprent, v: &mut impl IdVisitor) -> Result<()> {
  match &mut e.kind {
    ExprKind::Annotation(a) => visit_exprs(&mut a.par_values, v)?,
    ExprKind::Array(a) => {
      v.expr(&mut a.array)?;
      v.expr(&mut a.index)?;
    }
    ExprKind::Assert(a) => {
      for p in a.parameters.iter_mut() {
        visit_opt_expr(p, v)?;
      }
    }
    ExprKind::Assignment(a) => {
      v.expr(&mut a.left)?;
      v.expr(&mut a.right)?;
    }
    ExprKind::Const(_) | ExprKind::Var(_) => {}
    ExprKind::Exit(x) => {
      visit_opt_expr(&mut x.value, v)?;
      if let Some(md) = x.method_descriptor.as_mut() {
        v.md(md)?;
      }
    }
    ExprKind::Field(f) => visit_opt_expr(&mut f.instance, v)?,
    ExprKind::Function(f) => visit_exprs(&mut f.lst_operands, v)?,
    ExprKind::If(i) => v.expr(&mut i.condition)?,
    ExprKind::Invocation(inv) => {
      visit_opt_expr(&mut inv.instance, v)?;
      visit_exprs(&mut inv.lst_parameters, v)?;
    }
    ExprKind::Monitor(m) => v.expr(&mut m.value)?,
    ExprKind::New(n) => {
      visit_opt_expr(&mut n.constructor, v)?;
      visit_exprs(&mut n.lst_dims, v)?;
      visit_exprs(&mut n.lst_array_elements, v)?;
    }
    ExprKind::Pattern(p) => visit_exprs(&mut p.exprents, v)?,
    ExprKind::Switch(s) => v.stat(&mut s.backing)?,
    ExprKind::SwitchHead(s) => {
      v.expr(&mut s.value)?;
      for list in s.case_values.iter_mut() {
        for c in list.iter_mut() {
          visit_opt_expr(c, v)?;
        }
      }
      visit_opt_stat(&mut s.case_values_from, v)?;
    }
    ExprKind::Yield(y) => v.expr(&mut y.content)?,
  }
  Ok(())
}

/// Visits the ids of a statement; `rebuild` re-creates the hashed sets of ids after the visit (the
/// ids are hashed, so they cannot be changed in place).
fn visit_stat(s: &mut Statement, v: &mut impl IdVisitor, rebuild: bool) -> Result<()> {
  for e in s.succ_edges.ids_mut() {
    v.edge(e)?;
  }
  for e in s.pred_edges.ids_mut() {
    v.edge(e)?;
  }
  for c in s.stats.iter_mut() {
    v.stat(c)?;
  }
  visit_opt_stat(&mut s.parent, v)?;
  visit_opt_stat(&mut s.first, v)?;
  if let Some(list) = s.exprents.as_mut() {
    visit_exprs(list, v)?;
  }
  let mut labels: Vec<EdgeId> = s.label_edges.iter().copied().collect();
  for e in labels.iter_mut() {
    v.edge(e)?;
  }
  if rebuild {
    s.label_edges = labels.into_iter().collect();
  }
  visit_exprs(&mut s.var_definitions, v)?;
  visit_opt_stat(&mut s.post, v)?;
  if !s.continue_set.is_empty() {
    let mut list: Vec<StatId> = s.continue_set.iter().copied().collect();
    for c in list.iter_mut() {
      v.stat(c)?;
    }
    if rebuild {
      s.continue_set = list.into_iter().collect();
    }
  }
  match &mut s.kind {
    StatKind::Root(r) => v.stat(&mut r.dummy_exit)?,
    StatKind::BasicBlock(b) => v.block(&mut b.block)?,
    StatKind::Sequence | StatKind::DummyExit { .. } | StatKind::General { .. } => {}
    StatKind::If(d) => {
      visit_opt_stat(&mut d.ifstat, v)?;
      visit_opt_stat(&mut d.elsestat, v)?;
      visit_opt_edge(&mut d.ifedge, v)?;
      visit_opt_edge(&mut d.elseedge, v)?;
      visit_opt_expr(&mut d.head, v)?;
    }
    StatKind::Do(d) => {
      visit_opt_expr(&mut d.init, v)?;
      visit_opt_expr(&mut d.condition, v)?;
      visit_opt_expr(&mut d.inc, v)?;
    }
    StatKind::Switch(d) => {
      for c in d.case_statements.iter_mut() {
        v.stat(c)?;
      }
      for list in d.case_edges.iter_mut() {
        for e in list.iter_mut() {
          v.edge(e)?;
        }
      }
      for list in d.case_values.iter_mut() {
        for c in list.iter_mut() {
          visit_opt_expr(c, v)?;
        }
      }
      for g in d.case_guards.iter_mut() {
        visit_opt_expr(g, v)?;
      }
      let mut scoped: Vec<StatId> = d.scoped_case_statements.iter().copied().collect();
      for c in scoped.iter_mut() {
        v.stat(c)?;
      }
      if rebuild {
        d.scoped_case_statements = scoped.into_iter().collect();
      }
      visit_opt_edge(&mut d.default_edge, v)?;
      visit_opt_expr(&mut d.head, v)?;
    }
    StatKind::Synchronized(d) => {
      visit_opt_stat(&mut d.body, v)?;
      visit_opt_expr(&mut d.head, v)?;
    }
    StatKind::TryCatch(d) => {
      visit_exprs(&mut d.vars, v)?;
      visit_exprs(&mut d.resources, v)?;
    }
    StatKind::CatchAll(d) => {
      visit_opt_stat(&mut d.handler, v)?;
      visit_opt_expr(&mut d.monitor, v)?;
      visit_exprs(&mut d.vars, v)?;
    }
  }
  Ok(())
}

fn visit_edge(e: &mut StatEdge, v: &mut impl IdVisitor) -> Result<()> {
  v.stat(&mut e.source)?;
  v.stat(&mut e.destination)?;
  visit_opt_stat(&mut e.closure, v)
}

fn visit_block(b: &mut BasicBlock, v: &mut impl IdVisitor) -> Result<()> {
  for list in [&mut b.preds, &mut b.succs, &mut b.pred_exceptions, &mut b.succ_exceptions] {
    for x in list.iter_mut() {
      v.block(x)?;
    }
  }
  Ok(())
}

fn visit_graph(g: &mut DirectGraph, v: &mut impl IdVisitor) -> Result<()> {
  for node in g.nodes_data_mut() {
    visit_opt_stat(&mut node.block, v)?;
    v.stat(&mut node.statement)?;
    match &mut node.exprents {
      ExprListRef::Own(list) => visit_exprs(list, v)?,
      ExprListRef::Stat(s) | ExprListRef::Resources(s) | ExprListRef::Head(s, _) => v.stat(s)?,
    }
  }
  Ok(())
}

/// Reachability marks and the work lists of the marking phase.
struct Marker {
  exprs: Vec<bool>,
  stats: Vec<bool>,
  edges: Vec<bool>,
  blocks: Vec<bool>,
  mds: Vec<bool>,
  todo_exprs: Vec<u32>,
  todo_stats: Vec<u32>,
  todo_edges: Vec<u32>,
  todo_blocks: Vec<u32>,
}

/// Marks `id`; returns whether it was not marked before.
fn mark(marks: &mut [bool], id: u32, kind: &str) -> Result<bool> {
  let len = marks.len();
  match marks.get_mut(id as usize) {
    Some(m) if *m => Ok(false),
    Some(m) => {
      *m = true;
      Ok(true)
    }
    None => Err(DecompError::illegal_state(format!("{} id {} out of arena bounds ({}) while compacting", kind, id, len))),
  }
}

impl IdVisitor for Marker {
  fn expr(&mut self, id: &mut ExprId) -> Result<()> {
    if mark(&mut self.exprs, id.0, "expression")? {
      self.todo_exprs.push(id.0);
    }
    Ok(())
  }

  fn stat(&mut self, id: &mut StatId) -> Result<()> {
    if mark(&mut self.stats, id.0, "statement")? {
      self.todo_stats.push(id.0);
    }
    Ok(())
  }

  fn edge(&mut self, id: &mut EdgeId) -> Result<()> {
    if mark(&mut self.edges, id.0, "edge")? {
      self.todo_edges.push(id.0);
    }
    Ok(())
  }

  fn block(&mut self, id: &mut BlockId) -> Result<()> {
    if mark(&mut self.blocks, id.0, "block")? {
      self.todo_blocks.push(id.0);
    }
    Ok(())
  }

  fn md(&mut self, id: &mut MdId) -> Result<()> {
    mark(&mut self.mds, id.0, "method descriptor")?;
    Ok(())
  }
}

/// New ids of the kept nodes ([`DROPPED`] for dropped ones).
struct Remap {
  exprs: Vec<u32>,
  stats: Vec<u32>,
  edges: Vec<u32>,
  blocks: Vec<u32>,
  mds: Vec<u32>,
}

/// The new id of a node that is not kept.
const DROPPED: u32 = u32::MAX;

fn forward(marks: &[bool]) -> (Vec<u32>, usize) {
  let mut next = 0u32;
  let table = marks
    .iter()
    .map(|m| {
      if *m {
        let id = next;
        next += 1;
        id
      } else {
        DROPPED
      }
    })
    .collect();
  (table, next as usize)
}

fn lookup(table: &[u32], id: u32, kind: &str) -> Result<u32> {
  table
    .get(id as usize)
    .copied()
    .filter(|n| *n != DROPPED)
    .ok_or_else(|| DecompError::illegal_state(format!("{} id {} was not kept while compacting", kind, id)))
}

impl IdVisitor for Remap {
  fn expr(&mut self, id: &mut ExprId) -> Result<()> {
    *id = ExprId(lookup(&self.exprs, id.0, "expression")?);
    Ok(())
  }

  fn stat(&mut self, id: &mut StatId) -> Result<()> {
    *id = StatId(lookup(&self.stats, id.0, "statement")?);
    Ok(())
  }

  fn edge(&mut self, id: &mut EdgeId) -> Result<()> {
    *id = EdgeId(lookup(&self.edges, id.0, "edge")?);
    Ok(())
  }

  fn block(&mut self, id: &mut BlockId) -> Result<()> {
    *id = BlockId(lookup(&self.blocks, id.0, "block")?);
    Ok(())
  }

  fn md(&mut self, id: &mut MdId) -> Result<()> {
    *id = MdId(lookup(&self.mds, id.0, "method descriptor")?);
    Ok(())
  }
}

/// Keeps the marked elements of `nodes` in their order, moved down over the dropped ones within
/// the vector (a second vector of a big arena would double its memory for the moment), and
/// renumbers their ids. With `shrink` the vector gives back its unused capacity.
fn keep<T>(nodes: &mut Vec<T>, marks: &[bool], remap: &mut Remap, shrink: bool, mut visit: impl FnMut(&mut T, &mut Remap) -> Result<()>) -> Result<()> {
  let mut index = 0usize;
  let mut failure = None;
  nodes.retain_mut(|node| {
    let kept = marks.get(index).copied().unwrap_or(false);
    index += 1;
    if kept && failure.is_none() {
      if let Err(e) = visit(node, remap) {
        failure = Some(e);
      }
    }
    kept
  });
  if shrink {
    nodes.shrink_to_fit();
  }
  failure.map_or(Ok(()), Err)
}

/// What a compaction does with the capacity the arena does not use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capacity {
  /// keeps it (the class goes on making nodes)
  Keep,
  /// gives it back (the class is written)
  Release,
}

/// Sizes of the arena before and after a compaction (for diagnostics).
#[derive(Debug, Clone, Copy, Default)]
pub struct CompactStats {
  pub exprs: (usize, usize),
  pub stats: (usize, usize),
  pub edges: (usize, usize),
  pub blocks: (usize, usize),
}

/// Bound the garbage retained by each active class. After the first compaction
/// the arena still has to double its live set before we scan it again.
const COMPACT_MIN_EXPRS: usize = 1 << 11;

impl Ctx {
  /// Drops the unreachable nodes of the active arena (see the module documentation).
  ///
  /// The marking phase only reads; it fails on ids outside of the arena, and then the arena is
  /// left as it is. After a successful marking every id the renumbering meets was marked.
  pub fn compact_arena(&mut self, capacity: Capacity) -> Result<CompactStats> {
    self.compact_arena_keeping(None, capacity)
  }

  /// [`Ctx::compact_arena`] between the methods of a class whose wrapper `in_progress` is being
  /// initialized (its methods so far are roots like those of the attached wrappers), when the
  /// arena is big and has doubled since the last compaction: the decompilation of a method leaves
  /// most of the nodes it made unreachable, a big class would keep the garbage of all its methods.
  pub fn compact_arena_if_grown(&mut self, in_progress: WrapperId) -> Result<()> {
    let len = self.arena.exprs.len();
    if len < COMPACT_MIN_EXPRS || len < 2 * self.arena.live_exprs {
      return Ok(());
    }
    self.compact_arena_keeping(Some(in_progress), Capacity::Keep).map(|_| ())
  }

  fn compact_arena_keeping(&mut self, in_progress: Option<WrapperId>, capacity: Capacity) -> Result<CompactStats> {
    let owner = match self.arena_owner {
      Some(o) => o,
      None => return Ok(CompactStats::default()),
    };

    // the class wrappers of this arena that are still attached to their class node (the wrapper of
    // a written top-level class is detached, `destroyWrappers`, and its code is garbage in Java);
    // a node only ever holds a wrapper of its own
    let owned: &[WrapperId] = self.wrappers_by_owner.get(&owner).map(|w| w.as_slice()).unwrap_or(&[]);
    let attached = |w: &WrapperId| -> bool {
      self.wrappers.get(w.idx()).and_then(|x| self.nodes.get(x.node.idx())).is_some_and(|n| n.wrapper == Some(*w))
    };
    let kept = |w: &WrapperId| -> bool { attached(w) || in_progress == Some(*w) };
    let (wrappers, detached): (Vec<_>, Vec<_>) = owned.iter().copied().partition(kept);
    let mut methods = Vec::new();
    for w in &wrappers {
      methods.extend(self.wrapper(*w)?.methods.iter().copied());
    }
    let mut nodes = Vec::new();
    for id in &self.super_invocation_nodes {
      if self.nodes.get(id.idx()).is_some_and(|n| n.super_invocation.is_some()) && self.arena_owner_of(*id)? == owner {
        nodes.push(*id);
      }
    }

    let mut arena = std::mem::take(&mut self.arena);
    let mut stats = CompactStats {
      exprs: (arena.exprs.len(), 0),
      stats: (arena.stats.len(), 0),
      edges: (arena.edges.len(), 0),
      blocks: (arena.blocks.len(), 0),
    };
    let shrink = capacity == Capacity::Release;
    // No roots after writing a class without retained nested classes. Drop the
    // buffers directly, but still clear the detached wrappers below.
    if shrink && wrappers.is_empty() && nodes.is_empty() {
      arena = Arena::new();
    }
    let marked = self.mark_reachable(&mut arena, &methods, &wrappers, &nodes);
    let marker = match marked {
      Ok(m) => m,
      Err(e) => {
        self.arena = arena;
        return Err(e);
      }
    };

    // Dropping the cached graphs before writing often leaves all nodes reachable.
    // In this case the existing IDs are final and no forwarding tables are needed.
    if detached.is_empty()
      && [&marker.exprs, &marker.stats, &marker.edges, &marker.blocks, &marker.mds].iter().all(|marks| !marks.contains(&false))
    {
      if shrink {
        arena.exprs.shrink_to_fit();
        arena.stats.shrink_to_fit();
        arena.edges.shrink_to_fit();
        arena.blocks.shrink_to_fit();
        arena.mds.shrink_to_fit();
      }
      arena.live_exprs = arena.exprs.len();
      stats.exprs.1 = arena.exprs.len();
      stats.stats.1 = arena.stats.len();
      stats.edges.1 = arena.edges.len();
      stats.blocks.1 = arena.blocks.len();
      self.arena = arena;
      return Ok(stats);
    }
    let (exprs, n_exprs) = forward(&marker.exprs);
    let (stats_table, n_stats) = forward(&marker.stats);
    let (edges, n_edges) = forward(&marker.edges);
    let (blocks, n_blocks) = forward(&marker.blocks);
    let (mds, n_mds) = forward(&marker.mds);
    let mut remap = Remap { exprs, stats: stats_table, edges, blocks, mds };

    keep(&mut arena.exprs, &marker.exprs, &mut remap, shrink, visit_expr)?;
    keep(&mut arena.stats, &marker.stats, &mut remap, shrink, |s, r| visit_stat(s, r, true))?;
    keep(&mut arena.edges, &marker.edges, &mut remap, shrink, visit_edge)?;
    keep(&mut arena.blocks, &marker.blocks, &mut remap, shrink, visit_block)?;
    keep(&mut arena.mds, &marker.mds, &mut remap, shrink, |_, _| Ok(()))?;
    drop(marker);
    let counts = (n_exprs, n_stats, n_edges, n_blocks, n_mds);
    if counts != (arena.exprs.len(), arena.stats.len(), arena.edges.len(), arena.blocks.len(), arena.mds.len()) {
      return Err(DecompError::illegal_state("the arena does not have the marked nodes after compacting"));
    }
    arena.live_exprs = n_exprs;
    stats.exprs.1 = arena.exprs.len();
    stats.stats.1 = arena.stats.len();
    stats.edges.1 = arena.edges.len();
    stats.blocks.1 = arena.blocks.len();
    self.arena = arena;

    // the holders
    for m in &methods {
      let mw = self.method_mut(*m)?;
      visit_opt_stat(&mut mw.root, &mut remap)?;
      if let Some(g) = mw.graph.as_mut() {
        visit_graph(g, &mut remap)?;
      }
    }
    for w in &wrappers {
      let cw = self.wrapper_mut(*w)?;
      for e in cw.static_field_initializers.iter_mut() {
        remap.expr(e)?;
      }
      for e in cw.dynamic_field_initializers.iter_mut() {
        remap.expr(e)?;
      }
    }
    for n in &nodes {
      let node = self.node_mut(*n)?;
      visit_opt_expr(&mut node.super_invocation, &mut remap)?;
    }
    if detached.is_empty() {
      return Ok(stats);
    }
    let kept_methods: HashSet<crate::ir::MethodId> = methods.into_iter().collect();
    for w in &detached {
      let ms: Vec<_> = self.wrapper(*w)?.methods.iter().copied().collect();
      for m in ms {
        if !kept_methods.contains(&m) {
          let mw = self.method_mut(m)?;
          mw.root = None;
          mw.graph = None;
        }
      }
      let cw = self.wrapper_mut(*w)?;
      cw.static_field_initializers.clear();
      cw.dynamic_field_initializers.clear();
    }
    Ok(stats)
  }

  /// The marking phase of [`Ctx::compact_arena`]: only reads (the visitor gets mutable access but
  /// does not change anything).
  fn mark_reachable(&mut self, arena: &mut Arena, methods: &[crate::ir::MethodId], wrappers: &[WrapperId], nodes: &[NodeId]) -> Result<Marker> {
    let mut marker = Marker {
      exprs: vec![false; arena.exprs.len()],
      stats: vec![false; arena.stats.len()],
      edges: vec![false; arena.edges.len()],
      blocks: vec![false; arena.blocks.len()],
      mds: vec![false; arena.mds.len()],
      todo_exprs: Vec::new(),
      todo_stats: Vec::new(),
      todo_edges: Vec::new(),
      todo_blocks: Vec::new(),
    };

    for m in methods {
      let mw = self.method_mut(*m)?;
      visit_opt_stat(&mut mw.root, &mut marker)?;
      if let Some(g) = mw.graph.as_mut() {
        visit_graph(g, &mut marker)?;
      }
    }
    for w in wrappers {
      let cw = self.wrapper_mut(*w)?;
      for e in cw.static_field_initializers.iter_mut() {
        marker.expr(e)?;
      }
      for e in cw.dynamic_field_initializers.iter_mut() {
        marker.expr(e)?;
      }
    }
    for n in nodes {
      let node = self.node_mut(*n)?;
      visit_opt_expr(&mut node.super_invocation, &mut marker)?;
    }

    loop {
      if let Some(i) = marker.todo_stats.pop() {
        let s = arena.stats.get_mut(i as usize).ok_or_else(|| DecompError::illegal_state("statement out of arena bounds"))?;
        visit_stat(s, &mut marker, false)?;
      } else if let Some(i) = marker.todo_exprs.pop() {
        let e = arena.exprs.get_mut(i as usize).ok_or_else(|| DecompError::illegal_state("expression out of arena bounds"))?;
        visit_expr(e, &mut marker)?;
      } else if let Some(i) = marker.todo_edges.pop() {
        let e = arena.edges.get_mut(i as usize).ok_or_else(|| DecompError::illegal_state("edge out of arena bounds"))?;
        visit_edge(e, &mut marker)?;
      } else if let Some(i) = marker.todo_blocks.pop() {
        let b = arena.blocks.get_mut(i as usize).ok_or_else(|| DecompError::illegal_state("block out of arena bounds"))?;
        visit_block(b, &mut marker)?;
      } else {
        break;
      }
    }
    Ok(marker)
  }
}
