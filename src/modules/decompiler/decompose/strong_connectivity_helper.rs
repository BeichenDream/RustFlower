//! Port of `StrongConnectivityHelper` (Tarjan's algorithm over statement graphs).
//!
//! The recursion of the Java implementation is emulated with an explicit frame stack so
//! that long statement chains cannot overflow the native stack. The visiting order (and
//! the quirk that the tree root is not marked as visited before being entered) is kept.

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, StatId};
use crate::modules::decompiler::stat_edge::TYPE_REGULAR;
use crate::modules::decompiler::stats::STATEDGE_DIRECT_ALL;

struct NodeState {
  index: usize,
  low_link: usize,
  on_stack: bool,
}

struct Frame<'a> {
  stat: StatId,
  edges: std::slice::Iter<'a, EdgeId>,
}

struct State<'a> {
  nodes: HashMap<StatId, NodeState>,
  index: usize,
  stack: Vec<StatId>,
  frames: Vec<Frame<'a>>,
}

impl<'a> State<'a> {
  fn enter(&mut self, ctx: &'a Ctx, stat: StatId) -> Result<()> {
    self.stack.push(stat);
    self.nodes.insert(stat, NodeState { index: self.index, low_link: self.index, on_stack: true });
    self.index += 1;
    self.frames.push(Frame { stat, edges: ctx.get_successor_edge_view(stat, TYPE_REGULAR)?.iter() });
    Ok(())
  }

  fn node_mut(&mut self, stat: StatId) -> Result<&mut NodeState> {
    self.nodes.get_mut(&stat).ok_or_else(|| DecompError::null("missing low link"))
  }

  fn visit_tree(&mut self, ctx: &'a Ctx, root: StatId, emit: &mut impl FnMut(&[StatId]) -> Result<()>) -> Result<()> {
    // Use one discovery table for all trees. Lower indices belong to processed
    // trees. The first entry alone is not marked visited until an edge reaches
    // the root, matching StrongConnectivityHelper's ordering on cycles.
    let first = self.index;
    self.stack.clear();
    self.enter(ctx, root)?;
    while let Some(frame) = self.frames.last_mut() {
      let stat = frame.stat;
      if let Some(&edge) = frame.edges.next() {
        let succ = ctx.edge(edge)?.destination;
        if let Some(node) = self.nodes.get(&succ) {
          if node.index < first {
            continue;
          }
          if node.index > first {
            if node.on_stack {
              let index = node.index;
              let current = self.node_mut(stat)?;
              current.low_link = current.low_link.min(index);
            }
            continue;
          }
        }
        self.enter(ctx, succ)?;
        continue;
      }

      self.frames.pop();
      let current = self.node_mut(stat)?;
      let low_link = current.low_link;
      if low_link == current.index {
        // The component is already contiguous on the stack. Emit it in pop
        // order so callers needing only exits never allocate a Vec per node.
        let start = self.stack.iter().rposition(|&v| v == stat).ok_or_else(|| DecompError::illegal_state("tarjan stack underflow"))?;
        let component = self.stack.get_mut(start..).ok_or_else(|| DecompError::illegal_state("invalid component range"))?;
        for v in component.iter() {
          if let Some(node) = self.nodes.get_mut(v) {
            node.on_stack = false;
          }
        }
        component.reverse();
        emit(component)?;
        self.stack.truncate(start);
      }
      if let Some(parent) = self.frames.last() {
        let parent = self.node_mut(parent.stat)?;
        parent.low_link = parent.low_link.min(low_link);
      }
    }
    Ok(())
  }
}

fn for_each_component(ctx: &Ctx, stat: StatId, mut emit: impl FnMut(&[StatId]) -> Result<()>) -> Result<()> {
  let stats = ctx.s(stat)?.stats.as_slice();
  let mut state = State {
    nodes: HashMap::with_capacity(stats.len()),
    index: 0,
    stack: Vec::with_capacity(stats.len()),
    frames: Vec::new(),
  };
  state.visit_tree(ctx, ctx.first(stat)?, &mut emit)?;
  for &s in stats {
    if !state.nodes.contains_key(&s) && ctx.s(s)?.pred_edges.get(STATEDGE_DIRECT_ALL).is_empty() {
      state.visit_tree(ctx, s, &mut emit)?;
    }
  }
  for &s in stats {
    if !state.nodes.contains_key(&s) {
      state.visit_tree(ctx, s, &mut emit)?;
    }
  }
  Ok(())
}

/// `new StrongConnectivityHelper(stat).getComponents()`
pub fn components(ctx: &Ctx, stat: StatId) -> Result<Vec<Vec<StatId>>> {
  let mut result = Vec::new();
  for_each_component(ctx, stat, |comp| {
    result.push(comp.to_vec());
    Ok(())
  })?;
  Ok(result)
}

/// Exit representatives in the same order as `get_exit_reps(components(...))`.
pub(crate) fn exit_reps(ctx: &Ctx, stat: StatId) -> Result<Vec<StatId>> {
  let mut exits = Vec::new();
  for_each_component(ctx, stat, |comp| {
    if is_exit_component(ctx, comp)? {
      exits.extend(comp.first().copied());
    }
    Ok(())
  })?;
  Ok(exits)
}

/// `isExitComponent(lst)`: no outgoing regular edges leave the component.
pub fn is_exit_component(ctx: &Ctx, lst: &[StatId]) -> Result<bool> {
  // (Java: the set of the successors minus the component is empty)
  if lst.len() <= 32 {
    // small components (almost all): looked up in the list
    for stat in lst {
      for &edge in ctx.get_successor_edge_view(*stat, TYPE_REGULAR)? {
        if !lst.contains(&ctx.edge(edge)?.destination) {
          return Ok(false);
        }
      }
    }
    return Ok(true);
  }
  let mut set: HashSet<StatId> = HashSet::new();
  for stat in lst {
    for &edge in ctx.get_successor_edge_view(*stat, TYPE_REGULAR)? {
      set.insert(ctx.edge(edge)?.destination);
    }
  }
  for stat in lst {
    set.remove(stat);
  }
  Ok(set.is_empty())
}

/// `getExitReps(lst)`
pub fn get_exit_reps(ctx: &Ctx, lst: &[Vec<StatId>]) -> Result<Vec<StatId>> {
  let mut res = Vec::new();
  for comp in lst {
    if is_exit_component(ctx, comp)? {
      if let Some(f) = comp.first() {
        res.push(*f);
      }
    }
  }
  Ok(res)
}
