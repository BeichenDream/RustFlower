//! Port of `GenericDominatorEngine` (iterative immediate-dominator computation over any graph).

use foldhash::{HashMap, HashMapExt, HashSet};
use smallvec::SmallVec;
use std::hash::Hash;

/// The predecessors of a node (mostly a few, kept inline).
pub type Preds<N> = SmallVec<[N; 8]>;

use crate::error::{DecompError, Result};

pub struct GenericDominatorEngine<N: Copy + Eq + Hash> {
  /// The nodes in reverse post order (`colOrderedIDoms` keys).
  order: Vec<N>,
  /// node -> position in `order`
  position: HashMap<N, usize>,
  /// position -> position of the immediate dominator (None until computed)
  idoms: Vec<Option<usize>>,
  set_roots: HashSet<N>,
}

impl<N: Copy + Eq + Hash + std::fmt::Debug> GenericDominatorEngine<N> {
  /// Builds and initializes the engine (`new GenericDominatorEngine(graph); initialize()`).
  /// `predecessors(node, out)` appends the predecessors of a node to `out`.
  pub fn new<F>(reverse_post_order: Vec<N>, roots: HashSet<N>, mut predecessors: F) -> Result<Self>
  where
    F: FnMut(N, &mut Preds<N>) -> Result<()>,
  {
    // the nodes in the order given (the list itself)
    let order = reverse_post_order;
    let mut position: HashMap<N, usize> = HashMap::with_capacity(order.len());
    for (index, node) in order.iter().enumerate() {
      // a node listed twice is found at its last position (`VBStyleCollection.addWithKey`
      // overwrites the key; the earlier entry stays without idom)
      position.insert(*node, index);
    }
    let idoms = vec![None; order.len()];
    let mut engine = GenericDominatorEngine { order, position, idoms, set_roots: roots };
    engine.calc_idoms(&mut predecessors)?;
    Ok(engine)
  }

  /// The common dominator of two positions (`getCommonIDom`); `None`: no common dominator.
  fn get_common_idom(&self, index1: Option<usize>, index2: usize) -> Result<Option<usize>> {
    let mut index1 = match index1 {
      None => return Ok(Some(index2)),
      Some(i) => i,
    };
    let mut index2 = index2;

    while index1 != index2 {
      if index1 > index2 {
        let next = self.idoms.get(index1).copied().flatten().ok_or_else(|| DecompError::null("missing idom"))?;
        if next == index1 {
          // no idom - root or merging point
          return Ok(None);
        }
        index1 = next;
      } else {
        let next = self.idoms.get(index2).copied().flatten().ok_or_else(|| DecompError::null("missing idom"))?;
        if next == index2 {
          // no idom - root or merging point
          return Ok(None);
        }
        index2 = next;
      }
    }
    Ok(Some(index1))
  }

  fn calc_idoms<F>(&mut self, predecessors: &mut F) -> Result<()>
  where
    F: FnMut(N, &mut Preds<N>) -> Result<()>,
  {
    let mut preds: Preds<N> = Preds::new();
    let mut guard = 0u64;
    loop {
      guard += 1;
      if guard > 1_000_000 {
        return Err(DecompError::runtime("dominator computation does not converge"));
      }
      let mut changed = false;

      for index in 0..self.order.len() {
        let node = match self.order.get(index) {
          Some(n) => *n,
          None => break,
        };
        // the entry the key of the node refers to (the last one of a node listed twice)
        let slot = self.position.get(&node).copied().unwrap_or(index);
        let mut idom: Option<usize> = None;

        if !self.set_roots.contains(&node) {
          preds.clear();
          predecessors(node, &mut preds)?;
          for pred in &preds {
            let pred_pos = match self.position.get(pred) {
              Some(p) => *p,
              None => continue,
            };
            if matches!(self.idoms.get(pred_pos), Some(Some(_))) {
              idom = self.get_common_idom(idom, pred_pos)?;
              if idom.is_none() {
                break; // no idom found: merging point of two trees
              }
            }
          }
        }

        let idom = idom.unwrap_or(slot);
        if let Some(entry) = self.idoms.get_mut(slot) {
          if *entry != Some(idom) {
            // the old value is None iff the node is touched for the first time
            changed = true;
          }
          *entry = Some(idom);
        }
      }

      if !changed {
        break;
      }
    }
    Ok(())
  }

  pub fn is_dominator(&self, node: N, dom: N) -> Result<bool> {
    let inconsistent = || DecompError::runtime("Inconsistent idom sequence discovered or node not found in dom graph!");
    let mut node = node;
    let mut steps = 0usize;
    while node != dom {
      steps += 1;
      if steps > self.order.len() + 1 {
        return Err(DecompError::runtime("Inconsistent idom sequence discovered (cycle)"));
      }
      let pos = self.position.get(&node).copied().ok_or_else(inconsistent)?;
      let idom_pos = self.idoms.get(pos).copied().flatten().ok_or_else(inconsistent)?;
      if idom_pos == pos {
        return Ok(false); // root node or merging point
      }
      node = self.order.get(idom_pos).copied().ok_or_else(inconsistent)?;
    }
    Ok(true)
  }
}
