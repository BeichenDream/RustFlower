//! Port of `DominatorEngine`: immediate dominators of the children of a statement.

use foldhash::{HashSet, HashSetExt};
use std::collections::VecDeque;

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::StatId;
use crate::util::vbstyle::VBStyleCollection;

#[derive(Debug, Clone)]
pub struct DominatorEngine {
  statement: StatId,
  /// key: statement id, value: id of the immediate dominator (`None` while unknown)
  col_ordered_idoms: VBStyleCollection<Option<i32>, i32>,
}

impl DominatorEngine {
  pub fn new(statement: StatId) -> Self {
    DominatorEngine { statement, col_ordered_idoms: VBStyleCollection::new() }
  }

  /// `initialize()`
  pub fn initialize(&mut self, ctx: &Ctx) -> Result<()> {
    self.calc_idoms(ctx)
  }

  fn order_statements(&mut self, ctx: &Ctx) -> Result<()> {
    let first = ctx.first(self.statement)?;
    for stat in ctx.get_reverse_post_order_list(first)? {
      let id = ctx.s(stat)?.id;
      self.col_ordered_idoms.add_with_key(None, id);
    }
    Ok(())
  }

  fn index_of(&self, key: i32) -> Result<usize> {
    self.col_ordered_idoms.get_index_by_key(&key)
  }

  fn idom_of(&self, key: i32) -> Option<i32> {
    self.col_ordered_idoms.get_with_key(&key).copied().flatten()
  }

  fn get_common_idom(&self, key1: Option<i32>, key2: i32) -> Result<i32> {
    let mut key1 = match key1 {
      None => return Ok(key2),
      Some(k) => k,
    };
    let mut key2 = key2;

    let mut index1 = self.index_of(key1)?;
    let mut index2 = self.index_of(key2)?;

    let mut guard = 0usize;
    let limit = self.col_ordered_idoms.len() * 4 + 16;
    while index1 != index2 {
      if index1 > index2 {
        key1 = self.idom_of(key1).ok_or_else(|| DecompError::null("immediate dominator not yet known"))?;
        index1 = self.index_of(key1)?;
      } else {
        key2 = self.idom_of(key2).ok_or_else(|| DecompError::null("immediate dominator not yet known"))?;
        index2 = self.index_of(key2)?;
      }
      guard += 1;
      if guard > limit {
        return Err(DecompError::illegal_state("dominator computation does not converge"));
      }
    }
    Ok(key1)
  }

  fn calc_idoms(&mut self, ctx: &Ctx) -> Result<()> {
    self.order_statements(ctx)?;

    let first = ctx.first(self.statement)?;
    let first_id = ctx.s(first)?.id;
    self.col_ordered_idoms.put_with_key(Some(first_id), first_id);

    // exclude first statement
    let lst_ids: Vec<i32> = self.col_ordered_idoms.keys().iter().skip(1).filter_map(|k| *k).collect();

    let limit = lst_ids.len() * 2 + 16;
    let mut rounds = 0usize;
    loop {
      let mut changed = false;

      for id in &lst_ids {
        let stat = *ctx
          .s(self.statement)?
          .stats
          .get_with_key(id)
          .ok_or_else(|| DecompError::null(format!("statement {} is not a child of the dominator root", id)))?;
        let mut idom: Option<i32> = None;

        for edge in ctx.get_all_predecessor_edges(stat)? {
          let src = ctx.edge(edge)?.source;
          let src_id = ctx.s(src)?.id;
          if self.idom_of(src_id).is_some() {
            idom = Some(self.get_common_idom(idom, src_id)?);
          }
        }

        let idom = idom.ok_or_else(|| DecompError::null("statement without dominator"))?;
        let oldidom = self.col_ordered_idoms.put_with_key(Some(idom), *id).flatten();
        if oldidom != Some(idom) {
          changed = true;
        }
      }

      if !changed {
        break;
      }
      rounds += 1;
      if rounds > limit {
        return Err(DecompError::illegal_state("dominator computation does not converge"));
      }
    }
    Ok(())
  }

  /// `getOrderedIDoms()`
  pub fn ordered_idoms(&self) -> &VBStyleCollection<Option<i32>, i32> {
    &self.col_ordered_idoms
  }

  /// `isDominator(node, dom)`: whether `dom` dominates `node`.
  pub fn is_dominator(&self, node: i32, dom: i32) -> Result<bool> {
    let mut node = node;
    let mut guard = 0usize;
    let limit = self.col_ordered_idoms.len() + 2;
    while node != dom {
      let idom = self.idom_of(node).ok_or_else(|| DecompError::null("statement without dominator"))?;
      if idom == node {
        return Ok(false); // root node
      }
      node = idom;
      guard += 1;
      if guard > limit {
        return Err(DecompError::illegal_state("cyclic dominator tree"));
      }
    }
    Ok(true)
  }

  /// `allDomsFor(start)`: all nodes dominated by `start`.
  pub fn all_doms_for(&self, start: i32) -> Result<HashSet<i32>> {
    let mut ret = HashSet::new();
    let mut stack = VecDeque::new();
    stack.push_back(start);

    while let Some(id) = stack.pop_front() {
      if !ret.insert(id) {
        continue;
      }
      // Find every node whose idom is the current one, and traverse down the tree
      for (i, key) in self.col_ordered_idoms.keys().iter().enumerate() {
        let ndid = self.col_ordered_idoms.get(i).copied().flatten();
        match (key, ndid) {
          (Some(k), Some(n)) if n == id => stack.push_back(*k),
          (_, None) => return Err(DecompError::null("statement without dominator")),
          _ => {}
        }
      }
    }
    Ok(ret)
  }
}
