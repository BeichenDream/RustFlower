//! Port of `FlattenStatementsHelper`: flattens a statement tree into a [`DirectGraph`].

use foldhash::HashMap;

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, ExprId, StatId};
use crate::modules::decompiler::flow::direct_graph::{DNodeId, DirectEdge, DirectGraph, DirectNodeType, ExprListRef, HeadKind};
use crate::modules::decompiler::stat_edge::{TYPE_CONTINUE, TYPE_EXCEPTION, TYPE_FINALLYEXIT, TYPE_REGULAR};
use crate::modules::decompiler::stats::{DoType, LastBasicType, StatKind, StatementType, IFTYPE_IF, STATEDGE_DIRECT_ALL};
use crate::util::depth;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeType {
  Regular,
  Continue,
  Exception,
  FinallyExit,
}

impl EdgeType {
  fn from_stat_edge(edgetype: i32) -> Self {
    match edgetype {
      TYPE_CONTINUE => EdgeType::Continue,
      TYPE_FINALLYEXIT => EdgeType::FinallyExit,
      TYPE_EXCEPTION => EdgeType::Exception,
      _ => EdgeType::Regular,
    }
  }
}

/// A lazy edge, resolved once all destination nodes are known.
#[derive(Debug, Clone, Copy)]
struct Edge {
  source: DNodeId,
  stat: StatId,
  type_: EdgeType,
}

/// The tables of a dropped helper, cleared, for the next helper of the thread (see
/// [`DirectGraph::new`]).
#[derive(Default)]
struct SpareTables {
  map_regular_destination_nodes: HashMap<StatId, DNodeId>,
  map_continue_destination_nodes: HashMap<StatId, DNodeId>,
  indirect_edges: Vec<Edge>,
  map_pos_if_branch: HashMap<DNodeId, StatId>,
  try_nodes_stack: Vec<Vec<DNodeId>>,
  finally_nodes_stack: Vec<DNodeId>,
}

/// The tables of helpers with more edges are not kept (the memory of one huge method).
const SPARE_MAX_EDGES: usize = 2048;

thread_local! {
  static SPARE_TABLES: std::cell::RefCell<Option<SpareTables>> = const { std::cell::RefCell::new(None) };
}

/// Frees the spare tables of the thread.
pub fn release_spares() {
  let _ = SPARE_TABLES.try_with(|slot| slot.try_borrow_mut().map(|mut s| *s = None));
}

#[derive(Default)]
pub struct FlattenStatementsHelper {
  // statement to direct node map
  map_regular_destination_nodes: HashMap<StatId, DNodeId>,
  map_continue_destination_nodes: HashMap<StatId, DNodeId>,
  // Lazy edges
  indirect_edges: Vec<Edge>,
  // Positive if branches
  map_pos_if_branch: HashMap<DNodeId, StatId>,
  try_nodes_stack: Vec<Vec<DNodeId>>,
  finally_nodes_stack: Vec<DNodeId>,
  graph: DirectGraph,
}

impl Drop for FlattenStatementsHelper {
  fn drop(&mut self) {
    let capacity = self.indirect_edges.capacity();
    if capacity == 0 || capacity > SPARE_MAX_EDGES {
      return;
    }
    let mut spare = SpareTables {
      map_regular_destination_nodes: std::mem::take(&mut self.map_regular_destination_nodes),
      map_continue_destination_nodes: std::mem::take(&mut self.map_continue_destination_nodes),
      indirect_edges: std::mem::take(&mut self.indirect_edges),
      map_pos_if_branch: std::mem::take(&mut self.map_pos_if_branch),
      try_nodes_stack: std::mem::take(&mut self.try_nodes_stack),
      finally_nodes_stack: std::mem::take(&mut self.finally_nodes_stack),
    };
    spare.map_regular_destination_nodes.clear();
    spare.map_continue_destination_nodes.clear();
    spare.indirect_edges.clear();
    spare.map_pos_if_branch.clear();
    spare.try_nodes_stack.clear();
    spare.finally_nodes_stack.clear();
    let _ = SPARE_TABLES.try_with(|slot| {
      if let Ok(mut slot) = slot.try_borrow_mut() {
        // the larger tables are kept
        if slot.as_ref().is_none_or(|old| old.indirect_edges.capacity() < capacity) {
          *slot = Some(spare);
        }
      }
    });
  }
}

impl FlattenStatementsHelper {
  /// A new helper (with the tables of the last dropped helper of the thread, if any).
  pub fn new() -> Self {
    let spare = SPARE_TABLES.try_with(|slot| slot.try_borrow_mut().ok().and_then(|mut s| s.take())).ok().flatten();
    match spare {
      Some(t) => FlattenStatementsHelper {
        map_regular_destination_nodes: t.map_regular_destination_nodes,
        map_continue_destination_nodes: t.map_continue_destination_nodes,
        indirect_edges: t.indirect_edges,
        map_pos_if_branch: t.map_pos_if_branch,
        try_nodes_stack: t.try_nodes_stack,
        finally_nodes_stack: t.finally_nodes_stack,
        graph: DirectGraph::default(),
      },
      None => FlattenStatementsHelper::default(),
    }
  }

  /// `FlattenStatementsHelper.build(root)`
  pub fn build(ctx: &Ctx, root: StatId) -> Result<DirectGraph> {
    let mut h = FlattenStatementsHelper::new();
    h.build_direct_graph(ctx, root)
  }

  /// `buildDirectGraph(root)`; the helper keeps the statement to node mapping.
  pub fn build_direct_graph(&mut self, ctx: &Ctx, root: StatId) -> Result<DirectGraph> {
    self.graph = DirectGraph::new();

    let first = self.flatten_statement(ctx, root)?;
    self.graph.first = Some(first);

    // dummy exit node
    let dummyexit = ctx.s(root)?.as_root().ok_or_else(|| DecompError::class_cast("not a RootStatement"))?.dummy_exit;
    let node = self.create_direct_node(ctx, dummyexit)?;
    self.add_destination(dummyexit, node, EdgeType::Regular)?;

    self.set_edges(ctx)?;

    self.graph.sort_reverse_post_order(ctx)?;

    Ok(std::mem::take(&mut self.graph))
  }

  /// `getDirectNode(stat)`
  pub fn get_direct_node(&self, stat: StatId) -> Option<DNodeId> {
    self.map_regular_destination_nodes.get(&stat).copied()
  }

  fn add_destination(&mut self, stat: StatId, node: DNodeId, type_: EdgeType) -> Result<()> {
    match type_ {
      EdgeType::Regular => {
        self.map_regular_destination_nodes.insert(stat, node);
      }
      EdgeType::Continue => {
        self.map_continue_destination_nodes.insert(stat, node);
      }
      other => return Err(DecompError::runtime(format!("Unexpected edge type: {:?}", other))),
    }
    Ok(())
  }

  fn create_direct_node_typed(&mut self, ctx: &Ctx, stat: StatId, type_: DirectNodeType) -> Result<DNodeId> {
    let try_finally = self.finally_nodes_stack.last().copied();
    let node = self.graph.create_node(ctx, type_, stat, try_finally)?;
    self.graph.nodes.push(node);

    if let Some(top) = self.try_nodes_stack.last_mut() {
      top.push(node);
      // the try itself will put all nodes in the next try too
    }
    Ok(node)
  }

  fn create_direct_node(&mut self, ctx: &Ctx, stat: StatId) -> Result<DNodeId> {
    let node = self.create_direct_node_typed(ctx, stat, DirectNodeType::Direct)?;
    if ctx.s(stat)?.type_ == StatementType::BasicBlock {
      self.graph.node_mut(node)?.block = Some(stat);
    }
    Ok(node)
  }

  /// `createDirectNode(stat, stat.getExprents())`
  fn create_direct_node_with_stat_exprents(&mut self, ctx: &Ctx, stat: StatId) -> Result<DNodeId> {
    let node = self.create_direct_node(ctx, stat)?;
    if ctx.s(stat)?.exprents.is_some() {
      self.graph.node_mut(node)?.exprents = ExprListRef::Stat(stat);
    }
    Ok(node)
  }

  fn create_direct_node_with_list(&mut self, ctx: &Ctx, stat: StatId, type_: DirectNodeType, list: ExprListRef) -> Result<DNodeId> {
    let node = self.create_direct_node_typed(ctx, stat, type_)?;
    self.graph.node_mut(node)?.exprents = list;
    Ok(node)
  }

  fn head_of(ctx: &Ctx, stat: StatId) -> Result<Option<ExprId>> {
    Ok(match &ctx.s(stat)?.kind {
      StatKind::If(d) => d.head,
      StatKind::Switch(d) => d.head,
      StatKind::Synchronized(d) => d.head,
      _ => None,
    })
  }

  fn flatten_statement(&mut self, ctx: &Ctx, stat: StatId) -> Result<DNodeId> {
    let _g = depth::guard()?;
    let type_ = ctx.s(stat)?.type_;
    match type_ {
      StatementType::BasicBlock => {
        let node = self.create_direct_node(ctx, stat)?;
        self.add_destination(stat, node, EdgeType::Regular)?;
        if ctx.s(stat)?.exprents.is_some() {
          self.graph.node_mut(node)?.exprents = ExprListRef::Stat(stat);
        }

        // 'if' statement: record positive branch
        if ctx.s(stat)?.last_basic_type == LastBasicType::If {
          if !ctx.has_any_direct_successor(stat)? {
            return Err(DecompError::illegal_state(format!("Empty successor list for node {}", self.graph.node(node)?.id())));
          }
          let e = ctx.get_first_direct_successor(stat)?;
          let dest = ctx.edge(e)?.destination;
          self.map_pos_if_branch.insert(node, dest);
        }

        self.handle_tailed_stat(ctx, stat)?;

        let succs = ctx.get_successor_edges(stat, STATEDGE_DIRECT_ALL)?;
        self.add_edges(ctx, node, &succs)?;
        Ok(node)
      }
      StatementType::CatchAll | StatementType::TryCatch => {
        let node = self.create_direct_node_typed(ctx, stat, DirectNodeType::Try)?;
        self.add_destination(stat, node, EdgeType::Regular)?;

        let is_finally = matches!(&ctx.s(stat)?.kind, StatKind::CatchAll(d) if d.is_finally);

        let stats = ctx.stats_of(stat)?;
        let end_catch_index = if is_finally { stats.len().saturating_sub(1) } else { stats.len() };

        if let StatKind::TryCatch(d) = &ctx.s(stat)?.kind {
          if !d.resources.is_empty() {
            self.graph.node_mut(node)?.exprents = ExprListRef::Resources(stat);
          }
        }

        if is_finally {
          let f = self.create_direct_node_typed(ctx, stat, DirectNodeType::Finally)?;
          self.finally_nodes_stack.push(f);
        }

        self.try_nodes_stack.push(Vec::new());

        let first = ctx.first(stat)?;
        let try_block = self.flatten_statement(ctx, first)?;
        self.graph.add_successor(DirectEdge::of(node, try_block))?;

        let try_nodes = self.try_nodes_stack.pop().ok_or_else(|| DecompError::illegal_state("tryNodesStack is broken"))?;
        if let Some(top) = self.try_nodes_stack.last_mut() {
          top.extend(try_nodes.iter().copied());
        }

        let combined_catch_node = self.create_direct_node_typed(ctx, stat, DirectNodeType::CombinedCatch)?;

        for inner_try_node in &try_nodes {
          self.graph.add_successor(DirectEdge::exception(*inner_try_node, combined_catch_node))?;
        }

        // TODO: should this be an exception edge for catch blocks?
        self.graph.add_successor(DirectEdge::of(node, combined_catch_node))?;

        // catch blocks
        for i in 1..end_catch_index {
          let st = *stats.get(i).ok_or_else(|| DecompError::index("catch index"))?;

          let catch_node = self.create_direct_node_typed(ctx, st, DirectNodeType::Catch)?;
          let handler_node = self.flatten_statement(ctx, st)?;

          self.graph.add_successor(DirectEdge::of(combined_catch_node, catch_node))?;
          self.graph.add_successor(DirectEdge::of(catch_node, handler_node))?;
        }

        if is_finally {
          let st = *stats.get(end_catch_index).ok_or_else(|| DecompError::index("finally index"))?;
          let finally_node = self.finally_nodes_stack.pop().ok_or_else(|| DecompError::illegal_state("stackFinally is broken"))?;
          self.graph.add_successor(DirectEdge::of(combined_catch_node, finally_node))?;

          let fe = self.create_direct_node_typed(ctx, stat, DirectNodeType::FinallyEnd)?;
          self.finally_nodes_stack.push(fe);
          let finally_block_node = self.flatten_statement(ctx, st)?;
          self.graph.add_successor(DirectEdge::of(finally_node, finally_block_node))?;

          self.finally_nodes_stack.pop().ok_or_else(|| DecompError::illegal_state("stackFinally is broken"))?;
        }

        Ok(node)
      }
      StatementType::Do => {
        if !ctx.has_basic_succ_edge(stat)? {
          // infinite loop TODO: why no just check the loop type?
          if ctx.has_successor(stat, TYPE_REGULAR)? {
            let e = *ctx.get_successor_edges(stat, TYPE_REGULAR)?.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
            let dest = ctx.edge(e)?.destination;

            if ctx.get_all_predecessor_edges(dest)?.len() == 1 {
              // If the successor only has one backedge, it is the current loop
              let prededges = ctx.get_predecessor_edges(stat, TYPE_REGULAR)?;
              if let Some(prededge) = prededges.first() {
                // Find destinations of loop's predecessor
                let src = ctx.edge(*prededge)?.source;
                self.add_edge_if_possible(src, dest);
              }
            }
          }
        }

        let first = ctx.first(stat)?;
        let body = self.flatten_statement(ctx, first)?;

        let (looptype, has_init) = match &ctx.s(stat)?.kind {
          StatKind::Do(d) => (d.looptype, d.init.is_some()),
          _ => return Err(DecompError::class_cast("not a DoStatement")),
        };

        match looptype {
          DoType::Infinite => {
            self.add_destination(stat, body, EdgeType::Regular)?;
            self.add_destination(stat, body, EdgeType::Continue)?;
            Ok(body)
          }
          DoType::While => {
            let condition_node =
              self.create_direct_node_with_list(ctx, stat, DirectNodeType::Condition, ExprListRef::Head(stat, HeadKind::DoCondition))?;
            self.graph.add_successor(DirectEdge::of(condition_node, body))?;

            self.add_destination(stat, condition_node, EdgeType::Regular)?; // for a while, the start is the condition
            self.add_destination(stat, condition_node, EdgeType::Continue)?; // for a while, continues go to the condition

            let fs = ctx.get_first_successor(stat)?;
            self.add_edge(ctx, condition_node, fs)?;
            Ok(condition_node)
          }
          DoType::DoWhile => {
            let condition_node =
              self.create_direct_node_with_list(ctx, stat, DirectNodeType::Condition, ExprListRef::Head(stat, HeadKind::DoCondition))?;
            self.graph.add_successor(DirectEdge::of(condition_node, body))?;

            self.add_destination(stat, body, EdgeType::Regular)?; // for a do-while, the start is the body
            self.add_destination(stat, condition_node, EdgeType::Continue)?; // for a do-while, continues go to the condition

            self.handle_loop_end(stat, body);

            let fs = ctx.get_first_successor(stat)?;
            self.add_edge(ctx, condition_node, fs)?;
            Ok(body)
          }
          DoType::For => {
            let init_list = if has_init { ExprListRef::Head(stat, HeadKind::DoInit) } else { ExprListRef::Own(Vec::new()) };
            let init_node = self.create_direct_node_with_list(ctx, stat, DirectNodeType::Init, init_list)?;

            let condition_node =
              self.create_direct_node_with_list(ctx, stat, DirectNodeType::Condition, ExprListRef::Head(stat, HeadKind::DoCondition))?;
            let increment_node =
              self.create_direct_node_with_list(ctx, stat, DirectNodeType::Increment, ExprListRef::Head(stat, HeadKind::DoInc))?;

            self.add_destination(stat, init_node, EdgeType::Regular)?; // for a for, the start is the init
            self.add_destination(stat, increment_node, EdgeType::Continue)?; // target for all continue edges

            self.graph.add_successor(DirectEdge::of(condition_node, body))?;
            self.graph.add_successor(DirectEdge::of(init_node, condition_node))?;
            self.graph.add_successor(DirectEdge::of(increment_node, condition_node))?;

            self.handle_loop_end(stat, body);

            let fs = ctx.get_first_successor(stat)?;
            self.add_edge(ctx, condition_node, fs)?;
            Ok(init_node)
          }
          DoType::ForEach => {
            // for (init : inc) is essentially for (inc; ; init)
            let inc = self.create_direct_node_with_list(ctx, stat, DirectNodeType::Increment, ExprListRef::Head(stat, HeadKind::DoInc))?;

            // Init is foreach variable definition
            let init =
              self.create_direct_node_with_list(ctx, stat, DirectNodeType::ForeachVardef, ExprListRef::Head(stat, HeadKind::DoInit))?;

            self.add_destination(stat, inc, EdgeType::Regular)?;
            self.add_destination(stat, init, EdgeType::Continue)?; // target for all continue edges

            self.graph.add_successor(DirectEdge::of(init, body))?;
            self.graph.add_successor(DirectEdge::of(inc, init))?;

            self.handle_loop_end(stat, body);

            let fs = ctx.get_first_successor(stat)?;
            self.add_edge(ctx, init, fs)?;
            Ok(inc)
          }
        }
      }
      StatementType::Synchronized => {
        let first = ctx.first(stat)?;
        let first_node = self.create_direct_node_with_stat_exprents(ctx, first)?;
        self.add_destination(first, first_node, EdgeType::Regular)?;
        self.add_destination(stat, first_node, EdgeType::Regular)?;

        let first_succs = ctx.get_all_direct_successor_edges(first)?;
        if Self::head_of(ctx, stat)?.is_some() {
          let tail = self.create_direct_node_with_list(ctx, stat, DirectNodeType::Tail, ExprListRef::Head(stat, HeadKind::Sync))?;
          self.graph.add_successor(DirectEdge::of(first_node, tail))?;

          // TODO: can synchronized have multiple successors?
          self.add_edges(ctx, tail, &first_succs)?;
        } else {
          self.add_edges(ctx, first_node, &first_succs)?;
        }

        let body = *ctx.s(stat)?.stats.at(1)?;
        self.flatten_statement(ctx, body)?;

        self.handle_tailed_stat(ctx, stat)?;

        Ok(first_node)
      }
      StatementType::Switch => {
        let first = ctx.first(stat)?;
        let first_node = self.create_direct_node_with_stat_exprents(ctx, first)?;
        let mut out_node = first_node;
        self.add_destination(first, first_node, EdgeType::Regular)?;
        self.add_destination(stat, first_node, EdgeType::Regular)?;

        if Self::head_of(ctx, stat)?.is_some() {
          let tail = self.create_direct_node_with_list(ctx, stat, DirectNodeType::Tail, ExprListRef::Head(stat, HeadKind::Switch))?;
          self.graph.add_successor(DirectEdge::of(first_node, tail))?;
          out_node = tail;
        }

        self.handle_tailed_stat(ctx, stat)?;

        let stats = ctx.stats_of(stat)?;
        for st in stats.iter().skip(1) {
          self.flatten_statement(ctx, *st)?;
        }

        // Try to intercept the edges leaving the switch head and replace with relevant case nodes
        let (case_edges, case_values, case_statements, default_edge) = {
          let d = ctx.s(stat)?.as_switch().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))?;
          (d.case_edges.clone(), d.case_values.clone(), d.case_statements.clone(), d.default_edge)
        };

        if case_edges.len() != case_values.len() {
          let last_ok = case_values.last().map(|l| l.len() == 1 && l.first().copied().flatten().is_none()).unwrap_or(false);
          if case_edges.len() + 1 != case_values.len() || !last_ok {
            return Err(DecompError::illegal_state("Case edges and case values do not match"));
          }
        }

        for (i, this_case_edges) in case_edges.iter().enumerate() {
          let values = case_values.get(i).ok_or_else(|| DecompError::index("case values"))?;
          let this_case_statement = *case_statements.get(i).ok_or_else(|| DecompError::index("case statements"))?;

          // Default case val can be null
          let final_vals: Vec<ExprId> = values.iter().flatten().copied().collect();

          // Build node out of the case exprents
          let case_node = self.create_direct_node_with_list(ctx, this_case_statement, DirectNodeType::Case, ExprListRef::Own(final_vals))?;

          self.graph.add_successor(DirectEdge::of(out_node, case_node))?;

          self.add_edges(ctx, case_node, this_case_edges)?;
        }

        if case_edges.len() < case_values.len() {
          // default case
          let de = default_edge.ok_or_else(|| DecompError::null("switch without default edge"))?;
          self.add_edge(ctx, out_node, de)?;
        }

        Ok(first_node)
      }
      StatementType::If => {
        let first = ctx.first(stat)?;
        let first_node = self.create_direct_node_with_stat_exprents(ctx, first)?;
        let mut out_node = first_node;
        self.add_destination(first, first_node, EdgeType::Regular)?;
        self.add_destination(stat, first_node, EdgeType::Regular)?;

        if Self::head_of(ctx, stat)?.is_some() {
          let tail = self.create_direct_node_with_list(ctx, stat, DirectNodeType::Tail, ExprListRef::Head(stat, HeadKind::If))?;
          self.graph.add_successor(DirectEdge::of(first_node, tail))?;
          out_node = tail;
        }

        // 'if' statement: record positive branch
        let (ifedge, iftype) = {
          let d = ctx.s(stat)?.as_if().ok_or_else(|| DecompError::class_cast("not an IfStatement"))?;
          (d.ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))?, d.iftype)
        };
        let ifdest = ctx.edge(ifedge)?.destination;
        self.map_pos_if_branch.insert(out_node, ifdest);

        self.handle_tailed_stat(ctx, stat)?;

        let stats = ctx.stats_of(stat)?;
        for st in stats.iter().skip(1) {
          self.flatten_statement(ctx, *st)?;
        }

        // add edges
        let first_succs = ctx.get_all_direct_successor_edges(first)?;
        self.add_edges(ctx, out_node, &first_succs)?;

        if iftype == IFTYPE_IF && ctx.has_any_direct_successor(stat)? {
          // add implicit else edge
          let fs = ctx.get_first_direct_successor(stat)?;
          self.add_edge(ctx, out_node, fs)?;
        }

        Ok(first_node)
      }
      StatementType::Sequence | StatementType::Root => {
        let first = ctx.first(stat)?;
        let first_block = self.flatten_statement(ctx, first)?;

        let stats = ctx.stats_of(stat)?;
        for st in stats.iter().skip(1) {
          self.flatten_statement(ctx, *st)?;
        }

        self.add_destination(stat, first_block, EdgeType::Regular)?;
        Ok(first_block)
      }
      _ => Err(DecompError::runtime("Unexpected statement type")),
    }
  }

  fn handle_tailed_stat(&mut self, ctx: &Ctx, stat: StatId) -> Result<()> {
    let basic_preds = ctx.get_all_predecessor_edges(stat)?;

    if basic_preds.len() == 1 {
      if let Some(pred_edge) = basic_preds.first() {
        let e = ctx.edge(*pred_edge)?;
        // Look if this basic block is the successor of a sequence, and connect the sequence to the block if so
        if e.type_ == TYPE_REGULAR && ctx.s(e.source)?.type_ == StatementType::Sequence {
          let bh = ctx.get_basichead(e.source)?;
          self.add_edge_if_possible(bh, stat);
        }
      }
    }
    Ok(())
  }

  fn handle_loop_end(&mut self, stat: StatId, body: DNodeId) {
    for edge in &self.indirect_edges {
      if edge.stat == stat && edge.type_ == EdgeType::Continue {
        return;
      }
    }

    // if no continue edge was found, add one from the body
    self.indirect_edges.push(Edge { source: body, stat, type_: EdgeType::Continue });
  }

  fn add_edges(&mut self, ctx: &Ctx, source_node: DNodeId, lst_succ_edges: &[EdgeId]) -> Result<()> {
    for edge in lst_succ_edges {
      self.add_edge(ctx, source_node, *edge)?;
    }
    Ok(())
  }

  fn add_edge(&mut self, ctx: &Ctx, source_node: DNodeId, edge: EdgeId) -> Result<()> {
    let e = ctx.edge(edge)?;
    self.indirect_edges.push(Edge { source: source_node, stat: e.destination, type_: EdgeType::from_stat_edge(e.type_) });
    Ok(())
  }

  fn add_edge_if_possible(&mut self, pred: StatId, stat: StatId) {
    if let Some(last_basic) = self.map_regular_destination_nodes.get(&pred).copied() {
      self.indirect_edges.push(Edge { source: last_basic, stat, type_: EdgeType::Regular });
    }
  }

  fn set_edges(&mut self, ctx: &Ctx) -> Result<()> {
    // (the edges are not changed here: taken for the loop, not copied)
    let edges = std::mem::take(&mut self.indirect_edges);
    let res = self.set_edges_of(ctx, &edges);
    self.indirect_edges = edges;
    res
  }

  fn set_edges_of(&mut self, ctx: &Ctx, edges: &[Edge]) -> Result<()> {
    for &edge in edges {
      let source = edge.source;
      let mut dest = match self.get_destination(&edge) {
        Some(d) => d,
        None => {
          return Err(DecompError::illegal_state(format!(
            "Could not find destination nodes for stat id {} from source {}",
            ctx.s(edge.stat)?,
            self.graph.node(source)?.id()
          )))
        }
      };

      if edge.type_ == EdgeType::FinallyExit {
        let try_finally = self.graph.node(source)?.try_finally;
        match try_finally {
          Some(tf) if self.graph.node(tf)?.type_ == DirectNodeType::FinallyEnd => dest = tf,
          // Should only happen if there are unprocessed finallies
          _ => continue,
        }
      }

      let diedge = if edge.type_ == EdgeType::Exception { DirectEdge::exception(source, dest) } else { DirectEdge::of(source, dest) };
      self.graph.add_successor(diedge)?;

      if let Some(pos) = self.map_pos_if_branch.get(&source) {
        if edge.stat != *pos {
          let sid = self.graph.node(source)?.key;
          let did = self.graph.node(dest)?.key;
          self.graph.map_neg_if_branch.insert(sid, did);
        }
      }
    }
    Ok(())
  }

  fn get_destination(&self, edge: &Edge) -> Option<DNodeId> {
    if edge.type_ == EdgeType::Continue {
      self.map_continue_destination_nodes.get(&edge.stat).copied()
    } else {
      self.map_regular_destination_nodes.get(&edge.stat).copied()
    }
  }
}
