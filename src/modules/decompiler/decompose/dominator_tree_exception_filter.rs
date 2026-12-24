//! Port of `DominatorTreeExceptionFilter`.
//!
//! The recursive walks over the dominator tree of the Java implementation are done with
//! explicit stacks here (the tree can be as deep as the number of statements).

use foldhash::{HashMap, HashMapExt};

use crate::util::{IndexMap, IndexSet};

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::StatId;
use crate::modules::decompiler::decompose::dominator_engine::DominatorEngine;
use crate::modules::decompiler::stat_edge::TYPE_EXCEPTION;

#[derive(Debug, Clone)]
pub struct DominatorTreeExceptionFilter {
  statement: StatId,
  /// idom, nodes
  map_tree_branches: IndexMap<i32, IndexSet<i32>>,
  /// handler, range nodes
  map_exception_ranges: IndexMap<i32, IndexSet<i32>>,
  /// handler, head dom
  map_exception_doms: HashMap<i32, i32>,
  /// statement, handler, exit nodes
  map_exception_range_unique_exit: HashMap<i32, HashMap<i32, i32>>,
  dom_engine: DominatorEngine,
}

impl DominatorTreeExceptionFilter {
  pub fn new(statement: StatId) -> Self {
    DominatorTreeExceptionFilter {
      statement,
      map_tree_branches: IndexMap::default(),
      map_exception_ranges: IndexMap::default(),
      map_exception_doms: HashMap::new(),
      map_exception_range_unique_exit: HashMap::new(),
      dom_engine: DominatorEngine::new(statement),
    }
  }

  /// `initialize()`
  pub fn initialize(&mut self, ctx: &Ctx) -> Result<()> {
    self.dom_engine.initialize(ctx)?;
    self.build_dominator_tree(ctx)?;
    self.build_exception_ranges(ctx)?;
    let first = ctx.first(self.statement)?;
    let first_id = ctx.s(first)?.id;
    self.build_filter(first_id)?;

    // free resources
    self.map_tree_branches.clear();
    self.map_exception_ranges.clear();
    Ok(())
  }

  pub fn dom_engine(&self) -> &DominatorEngine {
    &self.dom_engine
  }

  /// `acceptStatementPair(head, exit)`
  pub fn accept_statement_pair(&self, head: i32, exit: i32) -> Result<bool> {
    let filter = self
      .map_exception_range_unique_exit
      .get(&head)
      .ok_or_else(|| DecompError::null(format!("no exception filter for statement {}", head)))?;
    for (handler, filter_exit) in filter {
      if self.map_exception_doms.get(handler) != Some(&head) && (*filter_exit == -1 || *filter_exit != exit) {
        return Ok(false);
      }
    }
    Ok(true)
  }

  fn build_dominator_tree(&mut self, ctx: &Ctx) -> Result<()> {
    let ordered = self.dom_engine.ordered_idoms();
    let keys = ordered.keys();
    let mut index = keys.len();
    while index > 0 {
      index -= 1;
      let key = keys.get(index).copied().flatten().ok_or_else(|| DecompError::null("dominator key"))?;
      let idom = ordered.get(index).copied().flatten().ok_or_else(|| DecompError::null("statement without dominator"))?;
      self.map_tree_branches.entry(idom).or_default().insert(key);
    }

    let first = ctx.first(self.statement)?;
    let firstid = ctx.s(first)?.id;
    self
      .map_tree_branches
      .get_mut(&firstid)
      .ok_or_else(|| DecompError::null("dominator tree without root"))?
      .shift_remove(&firstid);
    Ok(())
  }

  fn build_exception_ranges(&mut self, ctx: &Ctx) -> Result<()> {
    for stat in ctx.stats_of(self.statement)? {
      // Internally, jumps into a finally handler are represented as exception edges with the exceptions field set to null
      // Don't consider those for exception filtering, as it can lead to incorrect subgraph splitting within catch blocks
      let mut set: IndexSet<i32> = IndexSet::default();
      for e in ctx.get_predecessor_edges(stat, TYPE_EXCEPTION)? {
        let edge = ctx.edge(e)?;
        if edge.exceptions.is_some() {
          set.insert(ctx.s(edge.source)?.id);
        }
      }
      if !set.is_empty() {
        self.map_exception_ranges.insert(ctx.s(stat)?.id, set);
      }
    }

    let first = ctx.first(self.statement)?;
    let first_id = ctx.s(first)?.id;
    self.map_exception_doms = self.build_exception_doms(first_id)?;
    Ok(())
  }

  fn children(&self, id: i32) -> Vec<i32> {
    match self.map_tree_branches.get(&id) {
      Some(c) => c.iter().copied().collect(),
      None => Vec::new(),
    }
  }

  /// `buildExceptionDoms(id)` (post order over the dominator tree)
  fn build_exception_doms(&self, root: i32) -> Result<HashMap<i32, i32>> {
    struct Frame {
      id: i32,
      children: Vec<i32>,
      next: usize,
      map: HashMap<i32, i32>,
    }

    let mut stack = vec![Frame { id: root, children: self.children(root), next: 0, map: HashMap::new() }];
    loop {
      let top = stack.last_mut().ok_or_else(|| DecompError::illegal_state("empty dominator walk"))?;
      if let Some(child) = top.children.get(top.next).copied() {
        top.next += 1;
        let children = self.children(child);
        stack.push(Frame { id: child, children, next: 0, map: HashMap::new() });
        continue;
      }

      let mut frame = stack.pop().ok_or_else(|| DecompError::illegal_state("empty dominator walk"))?;
      for (handler, range) in &self.map_exception_ranges {
        if range.contains(&frame.id) {
          frame.map.insert(*handler, frame.id);
        }
      }

      match stack.last_mut() {
        None => return Ok(frame.map),
        Some(parent) => {
          for (handler, value) in frame.map {
            let v = if parent.map.contains_key(&handler) { parent.id } else { value };
            parent.map.insert(handler, v);
          }
        }
      }
    }
  }

  /// `buildFilter(id)` (post order over the dominator tree)
  fn build_filter(&mut self, root: i32) -> Result<()> {
    struct Frame {
      id: i32,
      children: Vec<i32>,
      next: usize,
      map: HashMap<i32, i32>,
    }

    let mut stack = vec![Frame { id: root, children: self.children(root), next: 0, map: HashMap::new() }];
    loop {
      let top = stack.last_mut().ok_or_else(|| DecompError::illegal_state("empty dominator walk"))?;
      if let Some(child) = top.children.get(top.next).copied() {
        top.next += 1;
        let children = self.children(child);
        stack.push(Frame { id: child, children, next: 0, map: HashMap::new() });
        continue;
      }

      let frame = stack.pop().ok_or_else(|| DecompError::illegal_state("empty dominator walk"))?;
      let childid = frame.id;
      self.map_exception_range_unique_exit.insert(childid, frame.map);

      let parent = match stack.last_mut() {
        None => return Ok(()),
        Some(p) => p,
      };
      let id = parent.id;
      let map_child = self.map_exception_range_unique_exit.get(&childid);
      for (handler, range) in &self.map_exception_ranges {
        if range.contains(&id) {
          let exit = if !range.contains(&childid) {
            Some(childid)
          } else if parent.map.contains_key(handler) {
            Some(-1)
          } else {
            map_child.and_then(|m| m.get(handler).copied())
          };
          if let Some(e) = exit {
            parent.map.insert(*handler, e);
          }
        }
      }
    }
  }
}
