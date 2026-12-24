//! Ports of `VarVersionsGraph` and `VarVersionNode`.

use std::cell::OnceCell;
use std::collections::VecDeque;
use foldhash::{HashMap, HashSet, HashSetExt};

use crate::util::{IndexMap, IndexSet};
use smallvec::SmallVec;

use crate::error::{DecompError, Result};
use crate::modules::decompiler::decompose::generic_dominator_engine::GenericDominatorEngine;
use crate::modules::decompiler::sforms::var_map::VarMap;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::attr::LocalVariable;

/// Index of a node inside its [`VarVersionsGraph`].
pub type VNode = usize;

/// `VarVersionNode.State` (debugging and validation)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VarVersionState {
  Write,
  Read,
  Phi,
  DeadRead,
  Phantom,
  Param,
  Catch,
}

/// Insertion-ordered set of nodes (the neighbours of a node). Nearly every node has one or two
/// neighbours: they are kept inline, without hashing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeSet(SmallVec<[VNode; 2]>);

impl NodeSet {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn len(&self) -> usize {
    self.0.len()
  }

  pub fn is_empty(&self) -> bool {
    self.0.is_empty()
  }

  pub fn contains(&self, node: &VNode) -> bool {
    self.0.contains(node)
  }

  /// Adds a node at the end, returns whether it was absent.
  pub fn insert(&mut self, node: VNode) -> bool {
    if self.0.contains(&node) {
      return false;
    }
    self.0.push(node);
    true
  }

  /// Removes a node keeping the order of the others, returns whether it was present.
  pub fn shift_remove(&mut self, node: &VNode) -> bool {
    match self.0.iter().position(|n| n == node) {
      Some(p) => {
        self.0.remove(p);
        true
      }
      None => false,
    }
  }

  pub fn first(&self) -> Option<&VNode> {
    self.0.first()
  }

  pub fn get_index(&self, index: usize) -> Option<&VNode> {
    self.0.get(index)
  }

  pub fn iter(&self) -> std::slice::Iter<'_, VNode> {
    self.0.iter()
  }

  pub fn clear(&mut self) {
    self.0.clear();
  }
}

impl<'a> IntoIterator for &'a NodeSet {
  type Item = &'a VNode;
  type IntoIter = std::slice::Iter<'a, VNode>;

  fn into_iter(self) -> Self::IntoIter {
    self.0.iter()
  }
}

#[derive(Debug, Clone)]
pub struct VarVersionNode {
  pub var: i32,
  pub version: i32,
  pub successors: NodeSet,
  pub predecessors: NodeSet,
  pub phantom_node: Option<VNode>,
  pub phantom_parent_node: Option<VNode>,
  pub live: Option<VarMap>,
  /// The SSAU builder normally has no local variable table entry for a node.
  pub lvt: Option<Box<LocalVariable>>,
  pub state: Option<VarVersionState>,
}

impl VarVersionNode {
  pub fn as_pair(&self) -> VarVersionPair {
    VarVersionPair::new(self.var, self.version)
  }

  pub fn has_single_predecessor(&self) -> bool {
    self.predecessors.len() == 1
  }

  pub fn has_any_successors(&self) -> bool {
    !self.successors.is_empty()
  }

  pub fn get_single_predecessor(&self) -> Result<VNode> {
    self.predecessors.first().copied().ok_or_else(|| DecompError::null("node has no predecessor"))
  }
}

#[derive(Default)]
pub struct VarVersionsGraph {
  store: Vec<VarVersionNode>,
  /// Nodes in insertion order, keyed by their version pair.
  pub nodes: IndexMap<VarVersionPair, VNode>,
  /// `initDominators()` was called: the engine is built when it is first asked for a dominator
  /// (most forms never are). The construction of the SSAU form is the last change of the edges.
  dominators: bool,
  engine: OnceCell<GenericDominatorEngine<VNode>>,
}

/// The buffers of a dropped graph, cleared, for the next graph of the thread (one per SSAU
/// construction).
struct SpareBuffers {
  store: Vec<VarVersionNode>,
  nodes: IndexMap<VarVersionPair, VNode>,
}

/// The buffers of graphs with more nodes are not kept (the memory of one huge method).
const SPARE_MAX_NODES: usize = 512;

thread_local! {
  static SPARE_BUFFERS: std::cell::RefCell<Option<SpareBuffers>> = const { std::cell::RefCell::new(None) };
}

/// Frees the spare buffers of the thread.
pub fn release_spares() {
  let _ = SPARE_BUFFERS.try_with(|slot| slot.try_borrow_mut().map(|mut s| *s = None));
}

impl Drop for VarVersionsGraph {
  fn drop(&mut self) {
    let capacity = self.store.capacity();
    if capacity == 0 || capacity > SPARE_MAX_NODES {
      return;
    }
    let mut spare = SpareBuffers { store: std::mem::take(&mut self.store), nodes: std::mem::take(&mut self.nodes) };
    spare.store.clear();
    spare.nodes.clear();
    let _ = SPARE_BUFFERS.try_with(|slot| {
      if let Ok(mut slot) = slot.try_borrow_mut() {
        // the larger buffers are kept
        if slot.as_ref().is_none_or(|old| old.store.capacity() < capacity) {
          *slot = Some(spare);
        }
      }
    });
  }
}

impl VarVersionsGraph {
  /// A new graph (with the buffers of the last dropped graph of the thread, if any).
  pub fn new() -> Self {
    let spare = SPARE_BUFFERS.try_with(|slot| slot.try_borrow_mut().ok().and_then(|mut s| s.take())).ok().flatten();
    match spare {
      Some(b) => VarVersionsGraph { store: b.store, nodes: b.nodes, dominators: false, engine: OnceCell::new() },
      None => Self::default(),
    }
  }

  pub fn node(&self, n: VNode) -> Result<&VarVersionNode> {
    self.store.get(n).ok_or_else(|| DecompError::index(format!("var version node {} not found", n)))
  }

  pub fn node_mut(&mut self, n: VNode) -> Result<&mut VarVersionNode> {
    self.store.get_mut(n).ok_or_else(|| DecompError::index(format!("var version node {} not found", n)))
  }

  /// `nodes.getWithKey(pair)`
  pub fn get(&self, pair: VarVersionPair) -> Option<VNode> {
    self.nodes.get(&pair).copied()
  }

  pub fn get_node(&self, pair: VarVersionPair) -> Result<&VarVersionNode> {
    let n = self.get(pair).ok_or_else(|| DecompError::null(format!("var version node {} not found", pair)))?;
    self.node(n)
  }

  /// `createNode(ver, lvt)`
  pub fn create_node(&mut self, ver: VarVersionPair, lvt: Option<LocalVariable>) -> VNode {
    let node = VarVersionNode {
      var: ver.var,
      version: ver.version,
      successors: NodeSet::new(),
      predecessors: NodeSet::new(),
      phantom_node: None,
      phantom_parent_node: None,
      live: None,
      lvt: lvt.map(Box::new),
      state: None,
    };
    let id = self.store.len();
    self.store.push(node);
    self.nodes.insert(ver, id);
    id
  }

  /// `makeReadEdge(phiNode, tempNode)`: `temp -> phi`
  pub fn make_read_edge(&mut self, phi: VNode, temp: VNode) -> Result<()> {
    self.node_mut(temp)?.successors.insert(phi);
    self.node_mut(phi)?.predecessors.insert(temp);
    Ok(())
  }

  pub fn remove_successor(&mut self, n: VNode, succ: VNode) -> Result<()> {
    self.node_mut(n)?.successors.shift_remove(&succ);
    Ok(())
  }

  pub fn remove_predecessor(&mut self, n: VNode, pred: VNode) -> Result<()> {
    self.node_mut(n)?.predecessors.shift_remove(&pred);
    Ok(())
  }

  /// All node ids in insertion order.
  pub fn node_ids(&self) -> Vec<VNode> {
    self.nodes.values().copied().collect()
  }

  /// `isDominatorSet(node, domnodes)`
  pub fn is_dominator_set(&self, node: VNode, domnodes: &IndexSet<VNode>) -> Result<bool> {
    if domnodes.len() == 1 {
      let dom = *domnodes.first().ok_or_else(|| DecompError::index("empty dominator set"))?;
      return self.engine()?.is_dominator(node, dom);
    }

    if domnodes.contains(&node) {
      return Ok(true);
    }

    let mut seen: HashSet<VNode> = HashSet::new();
    let mut lst_nodes: VecDeque<VNode> = VecDeque::new();
    lst_nodes.push_back(node);

    while let Some(nd) = lst_nodes.pop_front() {
      if !seen.insert(nd) {
        continue;
      }
      let preds = &self.node(nd)?.predecessors;
      if preds.is_empty() {
        return Ok(false);
      }
      for pred in preds {
        if !seen.contains(pred) && !domnodes.contains(pred) {
          lst_nodes.push_back(*pred);
        }
      }
    }
    Ok(true)
  }

  /// `initDominators()`: the engine is built on the first query (`engine`).
  pub fn init_dominators(&mut self) -> Result<()> {
    self.dominators = true;
    self.engine = OnceCell::new();
    Ok(())
  }

  fn engine(&self) -> Result<&GenericDominatorEngine<VNode>> {
    if let Some(engine) = self.engine.get() {
      return Ok(engine);
    }
    if !self.dominators {
      return Err(DecompError::null("dominators not initialized"));
    }
    let engine = self.build_dominators()?;
    Ok(self.engine.get_or_init(|| engine))
  }

  fn build_dominators(&self) -> Result<GenericDominatorEngine<VNode>> {
    // the nodes without predecessors, in insertion order (the node ids are unique)
    let mut roots: Vec<VNode> = Vec::new();
    for n in self.nodes.values() {
      if self.node(*n)?.predecessors.is_empty() {
        roots.push(*n);
      }
    }

    let rpo = self.get_reversed_post_order(&roots)?;
    // Java gives the roots to the engine, which makes them their own dominators. The roots are
    // the nodes without predecessors, and the engine makes every node without predecessors its
    // own dominator anyway: no set of them is needed.
    let store = &self.store;
    GenericDominatorEngine::new(rpo, HashSet::default(), |n, out| {
      let node = store.get(n).ok_or_else(|| DecompError::index("var version node not found"))?;
      out.extend(node.predecessors.iter().copied());
      Ok(())
    })
  }

  /// Nodes reachable from the given roots (`rootReachability`).
  pub fn root_reachability(&self, roots: &IndexSet<VNode>) -> Result<HashSet<VNode>> {
    let mut visited = HashSet::new();
    let mut stack: Vec<VNode> = roots.iter().copied().collect();
    while let Some(node) = stack.pop() {
      if visited.insert(node) {
        stack.extend(self.node(node)?.successors.iter().copied());
      }
    }
    Ok(visited)
  }

  /// `areVarsAnalogous(varBase, varCheck)`
  pub fn are_vars_analogous(&self, var_base: i32, var_check: i32) -> Result<bool> {
    let mut stack: VecDeque<VNode> = VecDeque::new();
    let mut visited: HashSet<VNode> = HashSet::new();

    let start = self.get(VarVersionPair::new(var_base, 1)).ok_or_else(|| DecompError::null("var version node not found"))?;
    stack.push_back(start);

    while let Some(node) = stack.pop_front() {
      if !visited.insert(node) {
        continue;
      }
      let n = self.node(node)?;
      let analog = match self.get(VarVersionPair::new(var_check, n.version)) {
        Some(a) => self.node(a)?,
        None => return Ok(false),
      };

      if n.successors.len() != analog.successors.len() {
        return Ok(false);
      }

      // FIXME: better checking
      for dest in &n.successors {
        stack.push_back(*dest);
        let dv = self.node(*dest)?.version;
        if self.get(VarVersionPair::new(var_check, dv)).is_none() {
          return Ok(false);
        }
      }
    }
    Ok(true)
  }

  fn get_reversed_post_order(&self, roots: &[VNode]) -> Result<Vec<VNode>> {
    let mut lst = Vec::with_capacity(self.store.len());
    // nodes are dense indices
    let mut set_visited: Vec<bool> = vec![false; self.store.len()];
    // the path from the root, with the index of the next successor to look at of each node
    let mut stack: Vec<(VNode, usize)> = Vec::new();

    for root in roots {
      // the nodes of one root are added in post order, then reversed (the list of the root)
      let start = lst.len();
      stack.clear();
      stack.push((*root, 0));

      while let Some(&(node, next)) = stack.last() {
        if let Some(v) = set_visited.get_mut(node) {
          *v = true;
        }

        let succs = &self.node(node)?.successors;
        let mut index = next;
        let mut unvisited = None;
        while let Some(&succ) = succs.get_index(index) {
          index += 1;
          if !set_visited.get(succ).copied().unwrap_or(false) {
            unvisited = Some(succ);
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
            lst.push(node);
            stack.pop();
          }
        }
      }
      if let Some(segment) = lst.get_mut(start..) {
        segment.reverse();
      }
    }
    Ok(lst)
  }

  /// Number of nodes.
  pub fn len(&self) -> usize {
    self.nodes.len()
  }

  pub fn is_empty(&self) -> bool {
    self.nodes.is_empty()
  }

  /// Map of pairs to their nodes' versions (for debugging).
  pub fn pairs(&self) -> HashMap<VarVersionPair, VNode> {
    self.nodes.iter().map(|(k, v)| (*k, *v)).collect()
  }
}
