//! Graph operations of `Statement` and `StatEdge`.

use foldhash::{HashSet, HashSetExt};

use crate::util::IndexSet;

use crate::code::code_constants::*;
use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, ExprId, StatId};
use crate::modules::decompiler::stat_edge::{self, StatEdge, TYPE_BREAK, TYPE_CONTINUE, TYPE_EXCEPTION, TYPE_REGULAR};
use crate::modules::decompiler::stats::*;
use crate::util::{OffsetSet, StartEndPair};

/// A copy of the edges of a statement (mostly a handful, kept inline).
pub type EdgeList = smallvec::SmallVec<[EdgeId; 4]>;

/// A copy of the children or neighbours of a statement (mostly a handful, kept inline).
pub type StatList = smallvec::SmallVec<[StatId; 4]>;

/// A snapshot of the expressions of a statement (mostly a handful, kept inline).
pub type ExprIdList = smallvec::SmallVec<[ExprId; 4]>;

const EXCEPTION_EDGE_TYPES: [i32; 2] = [STATEDGE_ALL, TYPE_EXCEPTION];
const REGULAR_EDGE_TYPES: [i32; 2] = [STATEDGE_ALL, STATEDGE_DIRECT_ALL];

impl Ctx {
  // --------------------------------------------------------------------------
  // edge bookkeeping
  // --------------------------------------------------------------------------

  fn add_edge_direct_internal(&mut self, stat: StatId, direction: EdgeDirection, edge: EdgeId, edgetype: i32) -> Result<()> {
    self.sm(stat)?.edges_mut(direction).push(edgetype, edge);
    Ok(())
  }

  fn remove_edge_direct_internal(&mut self, stat: StatId, direction: EdgeDirection, edge: EdgeId, edgetype: i32) -> Result<()> {
    self.sm(stat)?.edges_mut(direction).remove_first(edgetype, edge);
    Ok(())
  }

  /// `addEdgeInternal(direction, edge)`
  pub fn add_edge_internal(&mut self, stat: StatId, direction: EdgeDirection, edge: EdgeId) -> Result<()> {
    let t = self.edge(edge)?.type_;
    let arrtypes = if t == TYPE_EXCEPTION {
      EXCEPTION_EDGE_TYPES
    } else {
      self.add_edge_direct_internal(stat, direction, edge, t)?;
      REGULAR_EDGE_TYPES
    };
    for et in arrtypes {
      self.add_edge_direct_internal(stat, direction, edge, et)?;
    }
    Ok(())
  }

  /// `removeEdgeInternal(direction, edge)`
  pub fn remove_edge_internal(&mut self, stat: StatId, direction: EdgeDirection, edge: EdgeId) -> Result<()> {
    let t = self.edge(edge)?.type_;
    let arrtypes = if t == TYPE_EXCEPTION {
      EXCEPTION_EDGE_TYPES
    } else {
      self.remove_edge_direct_internal(stat, direction, edge, t)?;
      REGULAR_EDGE_TYPES
    };
    for et in arrtypes {
      self.remove_edge_direct_internal(stat, direction, edge, et)?;
    }
    Ok(())
  }

  pub fn add_predecessor(&mut self, stat: StatId, edge: EdgeId) -> Result<()> {
    self.add_edge_internal(stat, EdgeDirection::Backward, edge)
  }

  pub fn remove_predecessor(&mut self, stat: StatId, edge: EdgeId) -> Result<()> {
    self.remove_edge_internal(stat, EdgeDirection::Backward, edge)
  }

  /// Creates a new edge in the arena (not yet connected).
  pub fn new_edge(&mut self, edge: StatEdge) -> EdgeId {
    self.arena.add_edge(edge)
  }

  /// `addSuccessor(edge)`
  pub fn add_successor(&mut self, stat: StatId, edge: EdgeId) -> Result<()> {
    self.add_edge_internal(stat, EdgeDirection::Forward, edge)?;
    let (closure, dest) = {
      let e = self.edge(edge)?;
      (e.closure, e.destination)
    };
    if let Some(c) = closure {
      self.sm(c)?.label_edges.insert(edge);
    }
    self.add_predecessor(dest, edge)
  }

  /// Creates and adds a new successor edge.
  pub fn add_new_successor(&mut self, stat: StatId, edge: StatEdge) -> Result<EdgeId> {
    let id = self.new_edge(edge);
    self.add_successor(stat, id)?;
    Ok(id)
  }

  /// `removeSuccessor(edge)`
  pub fn remove_successor(&mut self, stat: StatId, edge: EdgeId) -> Result<()> {
    self.remove_edge_internal(stat, EdgeDirection::Forward, edge)?;
    let (closure, dest) = {
      let e = self.edge(edge)?;
      (e.closure, e.destination)
    };
    if let Some(c) = closure {
      self.sm(c)?.label_edges.shift_remove(&edge);
    }
    self.remove_predecessor(dest, edge)
  }

  /// `removeAllSuccessors(stat)`
  pub fn remove_all_successors(&mut self, this: StatId, stat: StatId) -> Result<()> {
    for edge in self.get_all_successor_edges(this)? {
      if self.edge(edge)?.destination == stat {
        self.remove_successor(this, edge)?;
      }
    }
    Ok(())
  }

  /// `changeEdgeNode(direction, edge, value)`
  pub fn change_edge_node(&mut self, direction: EdgeDirection, edge: EdgeId, value: StatId) -> Result<()> {
    let e = self.edge_mut(edge)?;
    match direction {
      EdgeDirection::Backward => e.source = value,
      EdgeDirection::Forward => e.destination = value,
    }
    Ok(())
  }

  /// `changeEdgeType(direction, edge, newtype)` called on `stat`.
  pub fn change_edge_type(&mut self, stat: StatId, direction: EdgeDirection, edge: EdgeId, newtype: i32) -> Result<()> {
    let oldtype = self.edge(edge)?.type_;
    if oldtype == newtype {
      return Ok(());
    }
    if oldtype == TYPE_EXCEPTION || newtype == TYPE_EXCEPTION {
      return Err(DecompError::runtime("Invalid edge type!"));
    }

    self.remove_edge_direct_internal(stat, direction, edge, oldtype)?;
    self.add_edge_direct_internal(stat, direction, edge, newtype)?;

    if direction == EdgeDirection::Forward {
      let dest = self.edge(edge)?.destination;
      self.change_edge_type(dest, EdgeDirection::Backward, edge, newtype)?;
    }

    self.edge_mut(edge)?.type_ = newtype;
    Ok(())
  }

  // --------------------------------------------------------------------------
  // StatEdge operations
  // --------------------------------------------------------------------------

  /// `StatEdge.changeSource(newSource)`
  pub fn edge_change_source(&mut self, edge: EdgeId, new_source: StatId) -> Result<()> {
    let old_source = self.edge(edge)?.source;
    self.remove_edge_internal(old_source, EdgeDirection::Forward, edge)?;
    self.add_edge_internal(new_source, EdgeDirection::Forward, edge)?;
    self.edge_mut(edge)?.source = new_source;
    Ok(())
  }

  /// `StatEdge.changeDestination(newDestination)`
  pub fn edge_change_destination(&mut self, edge: EdgeId, new_destination: StatId) -> Result<()> {
    let old = self.edge(edge)?.destination;
    self.remove_edge_internal(old, EdgeDirection::Backward, edge)?;
    self.add_edge_internal(new_destination, EdgeDirection::Backward, edge)?;
    self.edge_mut(edge)?.destination = new_destination;
    Ok(())
  }

  /// `StatEdge.changeType(type)`
  pub fn edge_change_type(&mut self, edge: EdgeId, newtype: i32) -> Result<()> {
    let source = self.edge(edge)?.source;
    self.change_edge_type(source, EdgeDirection::Forward, edge, newtype)
  }

  /// `StatEdge.remove()`
  pub fn edge_remove(&mut self, edge: EdgeId) -> Result<()> {
    let (source, dest, closure) = {
      let e = self.edge(edge)?;
      (e.source, e.destination, e.closure)
    };
    self.remove_edge_internal(source, EdgeDirection::Forward, edge)?;
    self.remove_edge_internal(dest, EdgeDirection::Backward, edge)?;
    if let Some(c) = closure {
      self.sm(c)?.label_edges.shift_remove(&edge);
    }
    Ok(())
  }

  /// `StatEdge.removeClosure()`
  pub fn edge_remove_closure(&mut self, edge: EdgeId) -> Result<()> {
    let closure = self.edge(edge)?.closure.ok_or_else(|| DecompError::illegal_state("Assertion failed: closure shouldn't be null here"))?;
    self.sm(closure)?.label_edges.shift_remove(&edge);
    let e = self.edge_mut(edge)?;
    e.labeled = false;
    e.closure = None;
    Ok(())
  }

  /// `StatEdge.changeClosure(stat)`
  pub fn edge_change_closure(&mut self, edge: EdgeId, stat: Option<StatId>) -> Result<()> {
    if let Some(c) = self.edge(edge)?.closure {
      self.sm(c)?.label_edges.shift_remove(&edge);
    }
    self.edge_mut(edge)?.closure = stat;
    if let Some(c) = stat {
      self.sm(c)?.label_edges.insert(edge);
    }
    Ok(())
  }

  /// `addLabeledEdge(edge)`
  pub fn add_labeled_edge(&mut self, this: StatId, edge: EdgeId) -> Result<()> {
    if let Some(c) = self.edge(edge)?.closure {
      self.sm(c)?.label_edges.shift_remove(&edge);
    }
    self.edge_mut(edge)?.closure = Some(this);
    self.sm(this)?.label_edges.insert(edge);
    Ok(())
  }

  // --------------------------------------------------------------------------
  // edge queries
  // --------------------------------------------------------------------------

  /// `getEdges(type, direction)` (returns a copy).
  pub fn get_edges(&self, stat: StatId, edge_type: i32, direction: EdgeDirection) -> Result<EdgeList> {
    let map = self.s(stat)?.edges(direction);
    if (edge_type & edge_type.wrapping_sub(1)) == 0 {
      Ok(EdgeList::from_slice(map.get(edge_type)))
    } else {
      let mut res = EdgeList::new();
      for et in stat_edge::TYPES {
        if (edge_type & et) != 0 {
          res.extend_from_slice(map.get(et));
        }
      }
      Ok(res)
    }
  }

  /// `getNeighbours(type, direction)`
  pub fn get_neighbours(&self, stat: StatId, edge_type: i32, direction: EdgeDirection) -> Result<StatList> {
    let edges = self.get_edges(stat, edge_type, direction)?;
    let mut res = StatList::with_capacity(edges.len());
    for e in edges {
      let edge = self.edge(e)?;
      res.push(match direction {
        EdgeDirection::Forward => edge.destination,
        EdgeDirection::Backward => edge.source,
      });
    }
    Ok(res)
  }

  /// `getNeighboursSet(type, direction)`
  pub fn get_neighbours_set(&self, stat: StatId, edge_type: i32, direction: EdgeDirection) -> Result<IndexSet<StatId>> {
    Ok(self.get_neighbours(stat, edge_type, direction)?.into_iter().collect())
  }

  pub fn get_successor_edges(&self, stat: StatId, edge_type: i32) -> Result<EdgeList> {
    self.get_edges(stat, edge_type, EdgeDirection::Forward)
  }

  /// `getSuccessorEdgeView(type)` (read only view).
  pub fn get_successor_edge_view(&self, stat: StatId, edge_type: i32) -> Result<&[EdgeId]> {
    Ok(self.s(stat)?.succ_edges.get(edge_type))
  }

  pub fn get_predecessor_edges(&self, stat: StatId, edge_type: i32) -> Result<EdgeList> {
    self.get_edges(stat, edge_type, EdgeDirection::Backward)
  }

  pub fn get_all_successor_edges(&self, stat: StatId) -> Result<EdgeList> {
    self.get_edges(stat, STATEDGE_ALL, EdgeDirection::Forward)
  }

  pub fn get_all_direct_successor_edges(&self, stat: StatId) -> Result<EdgeList> {
    self.get_edges(stat, STATEDGE_DIRECT_ALL, EdgeDirection::Forward)
  }

  pub fn get_all_predecessor_edges(&self, stat: StatId) -> Result<EdgeList> {
    self.get_edges(stat, STATEDGE_ALL, EdgeDirection::Backward)
  }

  pub fn has_any_successor(&self, stat: StatId) -> Result<bool> {
    self.has_successor(stat, STATEDGE_ALL)
  }

  pub fn has_any_direct_successor(&self, stat: StatId) -> Result<bool> {
    self.has_successor(stat, STATEDGE_DIRECT_ALL)
  }

  pub fn has_successor(&self, stat: StatId, edge_type: i32) -> Result<bool> {
    let map = &self.s(stat)?.succ_edges;
    if (edge_type & edge_type.wrapping_sub(1)) == 0 {
      Ok(!map.get(edge_type).is_empty())
    } else {
      for et in stat_edge::TYPES {
        if (edge_type & et) != 0 && !map.get(et).is_empty() {
          return Ok(true);
        }
      }
      Ok(false)
    }
  }

  /// `getFirstSuccessor()`
  pub fn get_first_successor(&self, stat: StatId) -> Result<EdgeId> {
    match self.s(stat)?.succ_edges.get(STATEDGE_ALL).first() {
      Some(e) => Ok(*e),
      None => Err(DecompError::illegal_state(format!("No successor exists for {}", self.s(stat)?))),
    }
  }

  /// `getFirstDirectSuccessor()`
  pub fn get_first_direct_successor(&self, stat: StatId) -> Result<EdgeId> {
    match self.s(stat)?.succ_edges.get(STATEDGE_DIRECT_ALL).first() {
      Some(e) => Ok(*e),
      None => Err(DecompError::illegal_state(format!("No successor exists for {}", self.s(stat)?))),
    }
  }

  // --------------------------------------------------------------------------
  // structure
  // --------------------------------------------------------------------------

  /// `getFirst()` (error when absent).
  pub fn first(&self, stat: StatId) -> Result<StatId> {
    let s = self.s(stat)?;
    s.first.ok_or_else(|| DecompError::null(format!("statement {} has no first", s)))
  }

  /// Children of a statement (copy of `getStats()`).
  pub fn stats_of(&self, stat: StatId) -> Result<StatList> {
    Ok(StatList::from_slice(self.s(stat)?.stats.as_slice()))
  }

  /// `getBasichead()`
  pub fn get_basichead(&self, stat: StatId) -> Result<StatId> {
    let mut cur = stat;
    let mut guard = 0usize;
    loop {
      let s = self.s(cur)?;
      if s.type_ == StatementType::BasicBlock {
        return Ok(cur);
      }
      cur = s.first.ok_or_else(|| DecompError::null(format!("statement {} has no first", s)))?;
      guard += 1;
      if guard > self.arena.stats.len() + 1 {
        return Err(DecompError::illegal_state("cyclic first chain"));
      }
    }
  }

  /// `setAllParent()`
  pub fn set_all_parent(&mut self, stat: StatId) -> Result<()> {
    for st in self.stats_of(stat)? {
      self.sm(st)?.parent = Some(stat);
    }
    Ok(())
  }

  /// `containsStatement(stat)`
  pub fn contains_statement(&self, this: StatId, stat: StatId) -> Result<bool> {
    Ok(this == stat || self.contains_statement_strict(this, stat)?)
  }

  /// `containsStatementStrict(stat)`
  pub fn contains_statement_strict(&self, this: StatId, stat: StatId) -> Result<bool> {
    let mut stack: smallvec::SmallVec<[StatId; 32]> = smallvec::smallvec![this];
    let mut guard = 0usize;
    while let Some(cur) = stack.pop() {
      guard += 1;
      if guard > self.arena.stats.len() * 4 + 16 {
        return Err(DecompError::illegal_state("cyclic statement tree"));
      }
      let s = self.s(cur)?;
      if s.stats.contains(&stat) {
        return Ok(true);
      }
      // depth first over children, preserving the Java visiting order
      for st in s.stats.iter().rev() {
        stack.push(*st);
      }
    }
    Ok(false)
  }

  /// `getTopParent()`
  pub fn get_top_parent(&self, stat: StatId) -> Result<StatId> {
    let mut ret = stat;
    let mut guard = 0usize;
    while let Some(p) = self.s(ret)?.parent {
      ret = p;
      guard += 1;
      if guard > self.arena.stats.len() + 1 {
        return Err(DecompError::illegal_state("cyclic parent chain"));
      }
    }
    if self.s(ret)?.type_ != StatementType::Root {
      return Err(DecompError::illegal_state("Top parent is not a root statement! Malformed IR?"));
    }
    Ok(ret)
  }

  /// `isLabeled()`
  pub fn is_labeled(&self, stat: StatId) -> Result<bool> {
    for e in &self.s(stat)?.label_edges {
      let edge = self.edge(*e)?;
      if edge.labeled && edge.explicit {
        // FIXME: consistent setting
        return Ok(true);
      }
    }
    Ok(false)
  }

  /// `hasBasicSuccEdge()`
  pub fn has_basic_succ_edge(&self, stat: StatId) -> Result<bool> {
    let s = self.s(stat)?;
    Ok(match &s.kind {
      StatKind::BasicBlock(_) => true,
      StatKind::If(d) => d.iftype == IFTYPE_IF,
      StatKind::Do(d) => d.looptype != DoType::Infinite,
      _ => false,
    })
  }

  /// `getStatExprents()`: non-body expressions (heads, conditions, resources...).
  pub fn get_stat_exprents(&self, stat: StatId) -> Result<ExprIdList> {
    let s = self.s(stat)?;
    Ok(match &s.kind {
      StatKind::If(d) => d.head.into_iter().collect(),
      StatKind::Synchronized(d) => d.head.into_iter().collect(),
      StatKind::Do(d) => {
        let mut lst = ExprIdList::new();
        match d.looptype {
          DoType::For => {
            lst.extend(d.init);
            lst.extend(d.condition);
          }
          DoType::While => lst.extend(d.condition),
          DoType::ForEach => {
            lst.extend(d.init);
            lst.extend(d.inc);
          }
          _ => {}
        }
        match d.looptype {
          DoType::DoWhile => lst.extend(d.condition),
          DoType::For => lst.extend(d.inc),
          _ => {}
        }
        lst
      }
      StatKind::Switch(d) => {
        let mut lst: ExprIdList = d.head.into_iter().collect();
        // make sure guards can be simplified by other helpers
        lst.extend(d.case_guards.iter().flatten().copied());
        for case_list in &d.case_values {
          lst.extend(case_list.iter().flatten().copied());
        }
        lst
      }
      StatKind::TryCatch(d) => {
        let mut lst = ExprIdList::from_slice(&d.resources);
        lst.extend(d.vars.iter().copied());
        lst
      }
      _ => ExprIdList::new(),
    })
  }

  /// `replaceExprent(oldexpr, newexpr)` on a statement.
  pub fn replace_stat_exprent(&mut self, stat: StatId, old: ExprId, new: ExprId) -> Result<()> {
    // SwitchStatement: the head is compared by identity, the case guards with List.indexOf (equals)
    if let Some(d) = self.s(stat)?.as_switch() {
      if d.head == Some(old) {
        if let Some(dm) = self.sm(stat)?.as_switch_mut() {
          dm.head = Some(new);
        }
        return Ok(());
      }
      let guards = d.case_guards.clone();
      for (i, g) in guards.iter().enumerate() {
        if let Some(g) = g {
          if crate::modules::decompiler::exps::ops::equals(self, old, *g)? {
            if let Some(slot) = self.sm(stat)?.as_switch_mut().and_then(|dm| dm.case_guards.get_mut(i)) {
              *slot = Some(new);
            }
            break;
          }
        }
      }
      return Ok(());
    }
    let s = self.sm(stat)?;
    let is_bb = s.type_ == StatementType::BasicBlock;
    match &mut s.kind {
      StatKind::If(d) => {
        if d.head == Some(old) {
          d.head = Some(new);
        }
      }
      StatKind::Synchronized(d) => {
        if d.head == Some(old) {
          d.head = Some(new);
        }
      }
      StatKind::Do(d) => {
        if d.init == Some(old) {
          d.init = Some(new);
        }
        if d.condition == Some(old) {
          d.condition = Some(new);
        }
        if d.inc == Some(old) {
          d.inc = Some(new);
        }
      }
      _ => {}
    }
    if is_bb {
      if let Some(exprs) = &mut s.exprents {
        for e in exprs.iter_mut() {
          if *e == old {
            *e = new;
          }
        }
      }
    }
    Ok(())
  }

  /// `clearTempInformation()`
  pub fn clear_temp_information(&mut self, stat: StatId) -> Result<()> {
    let s = self.sm(stat)?;
    s.post = None;
    s.continue_set.clear();
    s.copied = false;
    // FIXME: used in FlattenStatementsHelper.flattenStatement()! check and remove
    s.is_monitor_enter = false;
    s.contains_monitor_exit = false;

    for map in [&mut s.succ_edges, &mut s.pred_edges] {
      map.clear_type(TYPE_EXCEPTION);
      map.copy_type(STATEDGE_DIRECT_ALL, STATEDGE_ALL);
    }
    Ok(())
  }

  /// `buildContinueSet()`
  pub fn build_continue_set(&mut self, stat: StatId) -> Result<IndexSet<StatId>> {
    self.enter()?;
    let r = self.build_continue_set_inner(stat);
    self.leave();
    r
  }

  fn build_continue_set_inner(&mut self, stat: StatId) -> Result<IndexSet<StatId>> {
    let mut set: IndexSet<StatId> = IndexSet::default();
    let first = self.s(stat)?.first;

    for st in self.stats_of(stat)? {
      let child = self.build_continue_set(st)?;
      set.extend(child);
      if Some(st) != first {
        let bh = self.get_basichead(st)?;
        set.shift_remove(&bh);
      }
    }

    for edge in self.get_edges(stat, TYPE_CONTINUE, EdgeDirection::Forward)? {
      let dest = self.edge(edge)?.destination;
      set.insert(self.get_basichead(dest)?);
    }

    // DoStatement override: the loop head is not part of its continue set
    if self.s(stat)?.type_ == StatementType::Do {
      if let Some(f) = first {
        let bh = self.get_basichead(f)?;
        set.shift_remove(&bh);
      }
    }

    self.sm(stat)?.continue_set = set.clone().into();
    Ok(set)
  }

  /// `buildMonitorFlags()`
  pub fn build_monitor_flags(&mut self, stat: StatId) -> Result<()> {
    self.enter()?;
    let r = self.build_monitor_flags_inner(stat);
    self.leave();
    r
  }

  fn build_monitor_flags_inner(&mut self, stat: StatId) -> Result<()> {
    let children = self.stats_of(stat)?;
    for st in &children {
      self.build_monitor_flags(*st)?;
    }

    let t = self.s(stat)?.type_;
    match t {
      StatementType::BasicBlock => {
        let block = match self.s(stat)?.as_basic_block() {
          Some(b) => b.block,
          None => return Ok(()),
        };
        let seq = &self.block(block)?.seq;
        if seq.length() > 0 {
          let contains_exit = seq.iter().any(|i| i.opcode == OPC_MONITOREXIT);
          let last = seq.get_last_instr()?.opcode;
          let s = self.sm(stat)?;
          if contains_exit {
            s.contains_monitor_exit = true;
          }
          s.is_monitor_enter = last == OPC_MONITORENTER;
          s.is_last_athrow = last == OPC_ATHROW;
        }
      }
      StatementType::Synchronized | StatementType::Root | StatementType::General => {}
      _ => {
        let mut contains_exit = false;
        let mut last_athrow = false;
        for st in &children {
          let c = self.s(*st)?;
          contains_exit |= c.contains_monitor_exit;
          last_athrow |= c.is_last_athrow;
        }
        let s = self.sm(stat)?;
        s.contains_monitor_exit = contains_exit;
        s.is_last_athrow = last_athrow;
      }
    }
    Ok(())
  }

  pub fn contains_monitor_exit_or_athrow(&self, stat: StatId) -> Result<bool> {
    let s = self.s(stat)?;
    Ok(s.contains_monitor_exit || s.is_last_athrow)
  }

  /// `markMonitorexitDead()`
  pub fn mark_monitorexit_dead(&mut self, stat: StatId) -> Result<()> {
    let block = self.s(stat)?.as_basic_block().map(|b| b.block);
    match block {
      Some(b) => {
        let has_exit = self.block(b)?.seq.iter().any(|i| i.opcode == OPC_MONITOREXIT);
        if has_exit {
          if let Some(bb) = self.sm(stat)?.as_basic_block_mut() {
            bb.removable_monitorexit = true;
          }
        }
      }
      None => {
        for st in self.stats_of(stat)? {
          self.mark_monitorexit_dead(st)?;
        }
      }
    }
    Ok(())
  }

  /// `collapseNodesToStatement(stat)` on `this`.
  pub fn collapse_nodes_to_statement(&mut self, this: StatId, stat: StatId) -> Result<()> {
    let head = self.first(stat)?;
    let post = self.s(stat)?.post;
    let set_nodes = self.stats_of(stat)?;

    // post edges
    if let Some(post) = post {
      for edge in self.get_edges(post, STATEDGE_DIRECT_ALL, EdgeDirection::Backward)? {
        let src = self.edge(edge)?.source;
        if self.contains_statement_strict(stat, src)? {
          self.change_edge_type(src, EdgeDirection::Forward, edge, TYPE_BREAK)?;
          self.add_labeled_edge(stat, edge)?;
        }
      }
    }

    // regular head edges
    for prededge in self.get_all_predecessor_edges(head)? {
      let (etype, src) = {
        let e = self.edge(prededge)?;
        (e.type_, e.source)
      };
      if etype != TYPE_EXCEPTION && self.contains_statement_strict(stat, src)? {
        self.change_edge_type(src, EdgeDirection::Forward, prededge, TYPE_CONTINUE)?;
        self.add_labeled_edge(stat, prededge)?;
      }

      self.remove_predecessor(head, prededge)?;
      self.change_edge_node(EdgeDirection::Forward, prededge, stat)?;
      self.add_predecessor(stat, prededge)?;
    }

    let first_id = match self.s(this)?.first {
      Some(f) => Some(self.s(f)?.id),
      None => None,
    };
    if let Some(fid) = first_id {
      if self.s(stat)?.stats.contains_key(&fid) {
        self.sm(this)?.first = Some(stat);
      }
    }

    // exception edges
    let mut set_handlers: IndexSet<StatId> = self.get_neighbours(head, TYPE_EXCEPTION, EdgeDirection::Forward)?.into_iter().collect();
    for node in &set_nodes {
      if set_handlers.is_empty() {
        break;
      }
      if *node == head {
        continue;
      }
      let n: HashSet<StatId> = self.get_neighbours(*node, TYPE_EXCEPTION, EdgeDirection::Forward)?.into_iter().collect();
      set_handlers.retain(|h| n.contains(h));
    }

    if !set_handlers.is_empty() {
      for edge in self.get_edges(head, TYPE_EXCEPTION, EdgeDirection::Forward)? {
        let handler = self.edge(edge)?.destination;
        if set_handlers.contains(&handler) {
          let hid = self.s(handler)?.id;
          if !self.s(stat)?.stats.contains_key(&hid) {
            let exceptions = self.edge(edge)?.exceptions.clone();
            self.add_new_successor(stat, StatEdge::exception(stat, handler, exceptions.as_ref()))?;
          }
        }
      }

      for node in &set_nodes {
        for edge in self.get_edges(*node, TYPE_EXCEPTION, EdgeDirection::Forward)? {
          let dest = self.edge(edge)?.destination;
          if set_handlers.contains(&dest) {
            self.remove_successor(*node, edge)?;
          }
        }
      }
    }

    if let Some(post) = post {
      let has = self.get_neighbours(stat, TYPE_EXCEPTION, EdgeDirection::Forward)?.contains(&post);
      if !has {
        // TODO: second condition redundant?
        self.add_new_successor(stat, StatEdge::new(TYPE_REGULAR, stat, post))?;
      }
    }

    // adjust statement collection
    for st in &set_nodes {
      let id = self.s(*st)?.id;
      self.sm(this)?.stats.remove_with_key(&id);
    }

    let sid = self.s(stat)?.id;
    self.sm(this)?.stats.add_with_key(stat, sid);

    self.set_all_parent(stat)?;
    self.sm(stat)?.parent = Some(this);

    self.build_continue_set(stat)?;
    // monitorenter and monitorexit
    self.build_monitor_flags(stat)?;

    // onNodeCollapse: special case switch, sorting edges and nodes
    if self.s(stat)?.type_ == StatementType::Switch {
      crate::modules::decompiler::stats::switch_stat::sort_edges_and_nodes(self, stat)?;
    }
    Ok(())
  }

  /// `replaceStatement(oldstat, newstat)` on `this` (including the subclass overrides).
  pub fn replace_statement(&mut self, this: StatId, oldstat: StatId, newstat: StatId) -> Result<()> {
    // subclass overrides that run before the base implementation
    match self.s(this)?.type_ {
      StatementType::Switch => {
        let mut changed_any = false;
        if let Some(sw) = self.sm(this)?.as_switch_mut() {
          for cs in sw.case_statements.iter_mut() {
            if *cs == oldstat {
              *cs = newstat;
              changed_any = true;
            }
          }
        }
        if !changed_any {
          return Err(DecompError::illegal_state(
            "Assertion failed: Replaced statement in switch without changing any case statements!",
          ));
        }
      }
      StatementType::CatchAll => {
        if let Some(d) = self.sm(this)?.as_catch_all_mut() {
          if d.handler == Some(oldstat) {
            d.handler = Some(newstat);
          }
        }
      }
      StatementType::Synchronized => {
        if let Some(d) = self.sm(this)?.as_sync_mut() {
          if d.body == Some(oldstat) {
            d.body = Some(newstat);
          }
        }
      }
      _ => {}
    }

    self.replace_statement_base(this, oldstat, newstat)?;

    // IfStatement override runs after the base implementation
    if self.s(this)?.type_ == StatementType::If {
      if let Some(d) = self.sm(this)?.as_if_mut() {
        if d.ifstat == Some(oldstat) {
          d.ifstat = Some(newstat);
        }
        if d.elsestat == Some(oldstat) {
          d.elsestat = Some(newstat);
        }
      }
      let first = self.first(this)?;
      let lst_succs = self.get_successor_edges(first, STATEDGE_DIRECT_ALL)?;
      let (iftype, ifstat) = {
        let d = self.s(this)?.as_if().ok_or_else(|| DecompError::class_cast("not an if"))?;
        (d.iftype, d.ifstat)
      };
      if iftype == IFTYPE_IF {
        let e0 = *lst_succs.first().ok_or_else(|| DecompError::index("if statement head without successor"))?;
        if let Some(d) = self.sm(this)?.as_if_mut() {
          d.ifedge = Some(e0);
          d.elseedge = None;
        }
      } else {
        let edge0 = *lst_succs.first().ok_or_else(|| DecompError::index("if statement head without successor"))?;
        let edge1 = *lst_succs.get(1).ok_or_else(|| DecompError::index("if statement head without second successor"))?;
        let d0 = self.edge(edge0)?.destination;
        if let Some(d) = self.sm(this)?.as_if_mut() {
          if Some(d0) == ifstat {
            d.ifedge = Some(edge0);
            d.elseedge = Some(edge1);
          } else {
            d.ifedge = Some(edge1);
            d.elseedge = Some(edge0);
          }
        }
      }
    }
    Ok(())
  }

  fn replace_statement_base(&mut self, this: StatId, oldstat: StatId, newstat: StatId) -> Result<()> {
    let old_id = self.s(oldstat)?.id;
    if !self.s(this)?.stats.contains_key(&old_id) {
      return Err(DecompError::illegal_state(format!(
        "[{}] Cannot replace {} with {} because it wasn't found",
        self.s(this)?,
        self.s(oldstat)?,
        self.s(newstat)?
      )));
    }

    for edge in self.get_all_predecessor_edges(oldstat)? {
      self.remove_predecessor(oldstat, edge)?;
      self.change_edge_node(EdgeDirection::Forward, edge, newstat)?;
      self.add_predecessor(newstat, edge)?;
    }

    for edge in self.get_all_successor_edges(oldstat)? {
      self.remove_successor(oldstat, edge)?;
      self.edge_mut(edge)?.source = newstat;
      self.add_successor(newstat, edge)?;
    }

    let statindex = self.s(this)?.stats.get_index_by_key(&old_id)?;
    let new_id = self.s(newstat)?.id;
    {
      let t = self.sm(this)?;
      t.stats.remove_with_key(&old_id);
      t.stats.add_with_key_and_index(statindex, newstat, new_id)?;
    }

    let old_post = self.s(oldstat)?.post;
    {
      let n = self.sm(newstat)?;
      n.parent = Some(this);
      n.post = old_post;
    }

    if self.s(this)?.first == Some(oldstat) {
      self.sm(this)?.first = Some(newstat);
    }

    let lst: Vec<EdgeId> = self.s(oldstat)?.label_edges.iter().copied().collect();
    for edge in lst.iter().rev() {
      let (src, dest) = {
        let e = self.edge(*edge)?;
        (e.source, e.destination)
      };
      if src != newstat {
        self.add_labeled_edge(newstat, *edge)?;
      } else if this == dest || self.contains_statement_strict(this, dest)? {
        self.edge_mut(*edge)?.closure = None;
      } else {
        self.add_labeled_edge(this, *edge)?;
      }
    }

    self.replace_closure(this, oldstat, newstat)?;

    self.sm(oldstat)?.label_edges.clear();
    Ok(())
  }

  fn replace_closure(&mut self, stat: StatId, oldstat: StatId, newstat: StatId) -> Result<()> {
    let mut stack = vec![stat];
    while let Some(s) = stack.pop() {
      for edge in self.get_all_successor_edges(s)? {
        let e = self.edge_mut(edge)?;
        if e.closure == Some(oldstat) {
          e.closure = Some(newstat);
        }
      }
      for st in self.stats_of(s)?.into_iter().rev() {
        stack.push(st);
      }
    }
    Ok(())
  }

  /// `replaceWith(stat)`
  pub fn replace_with(&mut self, this: StatId, stat: StatId) -> Result<()> {
    let parent = self.s(this)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
    self.replace_statement(parent, this, stat)
  }

  /// `getReversePostOrderList(stat)`
  pub fn get_reverse_post_order_list(&self, stat: StatId) -> Result<Vec<StatId>> {
    let mut res = Vec::new();
    let mut stack_node: Vec<StatId> = vec![stat];
    let mut stack_index: Vec<usize> = vec![0];
    let mut set_visited: HashSet<StatId> = HashSet::new();

    while let Some(&node) = stack_node.last() {
      let mut index = stack_index.pop().unwrap_or(0);
      set_visited.insert(node);

      let lst_edges = self.s(node)?.succ_edges.get(STATEDGE_ALL);
      while index < lst_edges.len() {
        let edge = match lst_edges.get(index) {
          Some(e) => self.edge(*e)?,
          None => break,
        };
        let succ = edge.destination;
        if !set_visited.contains(&succ) && (edge.type_ == TYPE_REGULAR || edge.type_ == TYPE_EXCEPTION) {
          // TODO: edge filter?
          stack_index.push(index + 1);
          stack_node.push(succ);
          stack_index.push(0);
          break;
        }
        index += 1;
      }

      if index == lst_edges.len() {
        res.push(node);
        stack_node.pop();
      }
    }
    res.reverse();
    Ok(res)
  }

  /// `getPostReversePostOrderList(lstexits)`
  pub fn get_post_reverse_post_order_list(&mut self, stat: StatId, lstexits: Option<Vec<StatId>>) -> Result<Vec<StatId>> {
    let exits = match lstexits {
      Some(e) => e,
      None => crate::modules::decompiler::decompose::strong_connectivity_helper::exit_reps(self, stat)?,
    };

    let count = self.s(stat)?.stats.len();
    let mut res = Vec::with_capacity(count);
    let mut set_visited = HashSet::with_capacity(count);
    for exit in exits {
      self.add_to_post_reverse_post_order_list(exit, &mut res, &mut set_visited, 0)?;
    }

    if res.len() != count {
      return Err(DecompError::runtime("computing post reverse post order failed!"));
    }
    res.reverse();
    Ok(res)
  }

  fn add_to_post_reverse_post_order_list(
    &self,
    stat: StatId,
    lst: &mut Vec<StatId>,
    set_visited: &mut HashSet<StatId>,
    depth: u32,
  ) -> Result<()> {
    if !set_visited.insert(stat) {
      return Ok(());
    }
    if depth > crate::ir::ctx::MAX_DEPTH * 4 {
      return Err(DecompError::stack_overflow());
    }

    let edges = &self.s(stat)?.pred_edges;
    for &edge in edges.get(TYPE_REGULAR).iter().chain(edges.get(TYPE_EXCEPTION)) {
      self.add_to_post_reverse_post_order_list(self.edge(edge)?.source, lst, set_visited, depth + 1)?;
    }
    lst.push(stat);
    Ok(())
  }

  /// `getOffset(values)`
  pub fn get_offset(&self, stat: StatId, values: &mut OffsetSet) -> Result<()> {
    let s = self.s(stat)?;
    if let StatKind::DummyExit { bytecode: Some(b) } = &s.kind {
      values.extend(b.iter().copied());
    }
    match &s.exprents {
      Some(exprs) => {
        for e in exprs {
          crate::modules::decompiler::exps::ops::get_bytecode_range(self, *e, values)?;
        }
      }
      None => {
        for st in s.stats.iter() {
          self.get_offset(*st, values)?;
        }
        for e in self.get_stat_exprents(stat)? {
          crate::modules::decompiler::exps::ops::get_bytecode_range(self, e, values)?;
        }
        // CatchStatement additionally measures its resources (again)
        if let StatKind::TryCatch(d) = &s.kind {
          for e in &d.resources {
            crate::modules::decompiler::exps::ops::get_bytecode_range(self, *e, values)?;
          }
        }
      }
    }
    Ok(())
  }

  /// `getStartEndRange()` (cached).
  pub fn get_start_end_range(&mut self, stat: StatId) -> Result<StartEndPair> {
    let kind_override = match &self.s(stat)?.kind {
      StatKind::BasicBlock(b) => {
        let block = self.block(b.block)?;
        if block.size() > 0 {
          Some(StartEndPair::new(block.get_start_instruction(), block.get_end_instruction()))
        } else {
          Some(StartEndPair::new(0, 0))
        }
      }
      _ => None,
    };
    if let Some(p) = kind_override {
      return Ok(p);
    }

    // RootStatement does not use the cached base range
    if let StatKind::Root(r) = &self.s(stat)?.kind {
      let dummy_exit = r.dummy_exit;
      let first = self.first(stat)?;
      let a = self.get_start_end_range(first)?;
      let b = self.get_start_end_range(dummy_exit)?;
      return Ok(StartEndPair::join(&[Some(a), Some(b)]));
    }

    let base = match self.s(stat)?.endpoints {
      Some(p) => p,
      None => {
        let mut set = OffsetSet::new();
        self.get_offset(stat, &mut set)?;
        let start = set.iter().next().copied().unwrap_or(-1);
        let end = set.iter().next_back().map(|m| m + 1).unwrap_or(0) - 1;
        let p = StartEndPair::new(start, end);
        self.sm(stat)?.endpoints = Some(p);
        p
      }
    };

    match self.s(stat)?.kind.clone() {
      StatKind::If(d) => {
        let a = match d.ifstat {
          Some(s) => Some(self.get_start_end_range(s)?),
          None => None,
        };
        let b = match d.elsestat {
          Some(s) => Some(self.get_start_end_range(s)?),
          None => None,
        };
        Ok(StartEndPair::join(&[Some(base), a, b]))
      }
      StatKind::Switch(d) => {
        let mut pairs = vec![Some(base)];
        for st in d.case_statements {
          pairs.push(Some(self.get_start_end_range(st)?));
        }
        Ok(StartEndPair::join(&pairs))
      }
      _ => Ok(base),
    }
  }

  /// `getImplicitlyDefinedVars()`; `None` mirrors a Java `null`.
  pub fn get_implicitly_defined_vars(&self, stat: StatId) -> Result<Option<Vec<ExprId>>> {
    use crate::modules::decompiler::exps::FunctionType;
    let pattern_vars_in = |ctx: &Ctx, root: ExprId, out: &mut Vec<ExprId>| -> Result<()> {
      for e in crate::modules::decompiler::exps::ops::get_all_exprents_self(ctx, root, true)? {
        if let Some(f) = ctx.e(e)?.as_function() {
          if f.func_type == FunctionType::Instanceof && f.lst_operands.len() > 2 {
            if let Some(p) = f.lst_operands.get(2) {
              out.extend(crate::modules::decompiler::exps::pattern::get_pattern_vars(ctx, *p)?);
            }
          }
        }
      }
      Ok(())
    };

    let s = self.s(stat)?;
    match &s.kind {
      StatKind::BasicBlock(_) => match &s.exprents {
        Some(exprs) if !exprs.is_empty() => {
          let mut vars = Vec::new();
          for exp in exprs {
            // Java collects getAllExprents(true) followed by the expression itself
            pattern_vars_in(self, *exp, &mut vars)?;
          }
          Ok(Some(vars))
        }
        _ => Ok(None),
      },
      StatKind::If(d) => {
        let mut vars = Vec::new();
        if let Some(h) = d.head {
          if let Some(cond) = self.e(h)?.as_if().map(|i| i.condition) {
            pattern_vars_in(self, cond, &mut vars)?;
          }
        }
        Ok(Some(vars))
      }
      StatKind::Do(d) => {
        let mut vars = Vec::new();
        if d.looptype == DoType::ForEach {
          if let Some(inc) = d.inc {
            pattern_vars_in(self, inc, &mut vars)?;
          }
          return Ok(Some(vars));
        }
        match d.condition {
          None => Ok(None),
          Some(c) => {
            pattern_vars_in(self, c, &mut vars)?;
            Ok(Some(vars))
          }
        }
      }
      StatKind::Switch(d) => {
        let mut vars = Vec::new();
        let mut case_list: Vec<ExprId> = d.case_values.iter().flatten().flatten().copied().collect();
        // guards can also contain pattern variables
        case_list.extend(d.case_guards.iter().flatten().copied());
        for c in case_list {
          pattern_vars_in(self, c, &mut vars)?;
        }
        Ok(Some(vars))
      }
      StatKind::TryCatch(d) => {
        let mut vars = d.vars.clone();
        // resource vars must also be included
        for exp in &d.resources {
          if let Some(a) = self.e(*exp)?.as_assignment() {
            vars.push(a.left);
          }
        }
        Ok(Some(vars))
      }
      StatKind::CatchAll(d) => Ok(Some(d.vars.clone())),
      _ => Ok(None),
    }
  }
}
