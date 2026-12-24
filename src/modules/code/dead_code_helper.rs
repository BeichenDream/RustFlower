//! Port of `DeadCodeHelper`: CFG cleanups (dead/empty blocks, gotos, merging).

use std::collections::VecDeque;
use foldhash::{HashSet, HashSetExt};

use crate::util::IndexSet;

use crate::code::cfg::basic_block as bb;
use crate::code::cfg::control_flow_graph::ControlFlowGraph;
use crate::code::code_constants::*;
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::{Arena, BlockId};

pub fn remove_dead_blocks(a: &mut Arena, graph: &mut ControlFlowGraph) -> Result<()> {
  let mut stack: VecDeque<BlockId> = VecDeque::new();
  let mut set_stacked: HashSet<BlockId> = HashSet::new();

  stack.push_back(graph.first);
  set_stacked.insert(graph.first);

  while let Some(block) = stack.pop_front() {
    let b = a.block(block)?;
    let mut lst_succs = b.succs.clone();
    lst_succs.extend(b.succ_exceptions.iter().copied());
    for succ in lst_succs {
      if set_stacked.insert(succ) {
        stack.push_back(succ);
      }
    }
  }

  let all: Vec<BlockId> = graph.blocks.to_vec();
  for block in all {
    if !set_stacked.contains(&block) {
      graph.remove_block(a, block)?;
    }
  }
  Ok(())
}

pub fn remove_empty_blocks(a: &mut Arena, graph: &mut ControlFlowGraph) -> Result<()> {
  loop {
    let mut cont = false;
    let blocks = graph.blocks.to_vec();
    let mut i = blocks.len();
    while i > 0 {
      i -= 1;
      let block = match blocks.get(i) {
        Some(b) => *b,
        None => continue,
      };
      if remove_empty_block(a, graph, block, false)? {
        cont = true;
        break;
      }
    }
    if !cont {
      break;
    }
  }
  Ok(())
}

fn remove_empty_block(a: &mut Arena, graph: &mut ControlFlowGraph, block: BlockId, merging: bool) -> Result<bool> {
  let mut deleted_ranges = false;

  if !a.block(block)?.seq.is_empty() {
    return Ok(false);
  }

  {
    let b = a.block(block)?;
    if b.succs.len() > 1 {
      if b.preds.len() > 1 {
        // ambiguous block
        return Err(DecompError::runtime("ERROR: empty block with multiple predecessors and successors found"));
      } else if !merging {
        return Err(DecompError::runtime("ERROR: empty block with multiple successors found"));
      }
    }
  }

  let set_exits: HashSet<BlockId> = a.block(graph.last)?.preds.iter().copied().collect();

  let (pred_exc_empty, preds_len) = {
    let b = a.block(block)?;
    (b.pred_exceptions.is_empty(), b.preds.len())
  };
  if !(pred_exc_empty && (!set_exits.contains(&block) || preds_len == 1)) {
    return Ok(deleted_ranges);
  }

  if set_exits.contains(&block) {
    let pred = *a.block(block)?.preds.first().ok_or_else(|| DecompError::index("no predecessor"))?;
    // FIXME: flag in the basic block
    let p = a.block(pred)?;
    let last_is_switch = p.seq.last().map(|i| i.group == GROUP_SWITCH).unwrap_or(false);
    if p.succs.len() != 1 || (!p.seq.is_empty() && last_is_switch) {
      return Ok(false);
    }
  }

  let set_preds: IndexSet<BlockId> = a.block(block)?.preds.iter().copied().collect();
  let set_succs: IndexSet<BlockId> = a.block(block)?.succs.iter().copied().collect();

  // collect common exception ranges of predecessors and successors
  let mut set_common: Option<IndexSet<BlockId>> = None;
  for set in [&set_preds, &set_succs] {
    for pred in set {
      let ex: IndexSet<BlockId> = a.block(*pred)?.succ_exceptions.iter().copied().collect();
      match &mut set_common {
        None => set_common = Some(ex),
        Some(c) => c.retain(|h| ex.contains(h)),
      }
    }
  }

  // check the block to be in each of the common ranges
  if let Some(common) = &set_common {
    if !common.is_empty() {
      for handler in common {
        if !a.block(block)?.succ_exceptions.contains(handler) {
          return Ok(false);
        }
      }
    }
  }

  // remove ranges consisting of this one block
  let mut i = graph.exceptions.len();
  while i > 0 {
    i -= 1;
    let (single, handler) = match graph.exceptions.get(i) {
      Some(range) => (range.protected_range.len() == 1 && range.protected_range.first() == Some(&block), range.handler),
      None => continue,
    };
    if single {
      if decompiler_context::get_option(prefs::REMOVE_EMPTY_RANGES) {
        bb::remove_successor_exception(a, block, handler)?;
        graph.exceptions.remove(i);
        deleted_ranges = true;
      } else {
        return Ok(false);
      }
    }
  }

  // connect remaining nodes
  if merging {
    let pred = *a.block(block)?.preds.first().ok_or_else(|| DecompError::index("no predecessor"))?;
    bb::remove_successor(a, pred, block)?;
    let lst_succs = a.block(block)?.succs.clone();
    for succ in lst_succs {
      bb::remove_successor(a, block, succ)?;
      bb::add_successor(a, pred, succ)?;
    }
  } else {
    for pred in &set_preds {
      for succ in &set_succs {
        bb::replace_successor(a, *pred, block, *succ)?;
      }
    }
  }

  // finally exit edges
  if graph.finally_exits.contains(&block) {
    graph.finally_exits.shift_remove(&block);
    if let Some(p) = set_preds.first() {
      graph.finally_exits.insert(*p);
    }
  }

  // replace first if necessary
  if graph.first == block {
    if set_succs.len() != 1 {
      return Err(DecompError::runtime("multiple or no entry blocks!"));
    } else if let Some(s) = set_succs.first() {
      graph.first = *s;
    }
  }

  // remove this block
  graph.remove_block(a, block)?;

  if deleted_ranges {
    remove_dead_blocks(a, graph)?;
  }

  Ok(deleted_ranges)
}

pub fn is_dominator(a: &Arena, graph: &ControlFlowGraph, block: BlockId, dom: BlockId) -> Result<bool> {
  let mut marked: HashSet<BlockId> = HashSet::new();

  if block == dom {
    return Ok(true);
  }

  let mut lst_nodes: VecDeque<BlockId> = VecDeque::new();
  lst_nodes.push_back(block);

  while let Some(node) = lst_nodes.pop_front() {
    if !marked.insert(node) {
      continue;
    }

    if node == graph.first {
      return Ok(false);
    }

    let n = a.block(node)?;
    for pred in &n.preds {
      if *pred != dom && !marked.contains(pred) {
        lst_nodes.push_back(*pred);
      }
    }
    for pred in &n.pred_exceptions {
      if *pred != dom && !marked.contains(pred) {
        lst_nodes.push_back(*pred);
      }
    }
  }
  Ok(true)
}

pub fn remove_gotos(a: &mut Arena, graph: &mut ControlFlowGraph) -> Result<()> {
  let ignored = find_circular_jumps(a, graph)?;

  for block in graph.blocks.to_vec() {
    let is_goto = a.block(block)?.get_last_instruction().map(|i| i.opcode == OPC_GOTO).unwrap_or(false);
    if is_goto {
      // Part of an empty circular jump sequence. This needs to be condensed later, so we do not touch it
      if ignored.contains(&block) {
        continue;
      }
      a.block_mut(block)?.seq.remove_last();
    }
  }

  remove_empty_blocks(a, graph)
}

/// Finds any circular jumps within the graph (e.g. `0: goto 0;`).
fn find_circular_jumps(a: &Arena, graph: &ControlFlowGraph) -> Result<HashSet<BlockId>> {
  let mut ret: HashSet<BlockId> = HashSet::new();
  let mut blocks: HashSet<BlockId> = HashSet::new();

  for block in graph.blocks.iter() {
    if ret.contains(block) {
      continue;
    }
    blocks.insert(*block);

    let mut check = *block;
    loop {
      let c = a.block(check)?;
      let is_goto = c.get_last_instruction().map(|i| i.opcode == OPC_GOTO).unwrap_or(false);
      if is_goto {
        if c.succs.len() == 1 {
          check = *c.succs.first().ok_or_else(|| DecompError::index("no successor"))?;
          if blocks.contains(&check) {
            ret.extend(blocks.iter().copied());
            break; // Circular jump found
          }
          blocks.insert(check);
        } else {
          break; // More than 1 successor, stop
        }
      } else {
        break; // No goto, stop
      }
    }
    blocks.clear();
  }
  Ok(ret)
}

pub fn connect_dummy_exit_block(a: &mut Arena, graph: &ControlFlowGraph) -> Result<()> {
  let exit = graph.last;
  let preds: IndexSet<BlockId> = a.block(exit)?.preds.iter().copied().collect();
  for block in preds {
    bb::remove_predecessor(a, exit, block)?;
    bb::add_successor(a, block, exit)?;
  }
  Ok(())
}

fn protected_preds(a: &Arena, range: &[BlockId]) -> Result<IndexSet<BlockId>> {
  let mut set: IndexSet<BlockId> = IndexSet::default();
  for b in range {
    set.extend(a.block(*b)?.preds.iter().copied());
  }
  for b in range {
    set.shift_remove(b);
  }
  Ok(set)
}

fn protected_succs(a: &Arena, range: &[BlockId]) -> Result<IndexSet<BlockId>> {
  let mut set: IndexSet<BlockId> = IndexSet::default();
  for b in range {
    set.extend(a.block(*b)?.succs.iter().copied());
  }
  for b in range {
    set.shift_remove(b);
  }
  Ok(set)
}

pub fn extend_synchronized_range_to_monitorexit(a: &mut Arena, graph: &mut ControlFlowGraph) -> Result<()> {
  let mut guard = 0u32;
  loop {
    guard += 1;
    if guard > 100_000 {
      return Err(DecompError::runtime("synchronized range extension does not terminate"));
    }
    let mut range_extended = false;

    for ri in 0..graph.exceptions.len() {
      let (range_blocks, handler_block) = match graph.exceptions.get(ri) {
        Some(r) => (r.protected_range.clone(), r.handler),
        None => continue,
      };

      let set_preds = protected_preds(a, &range_blocks)?;
      if set_preds.len() != 1 {
        continue; // multiple predecessors, obfuscated range
      }
      let pred_block = match set_preds.first() {
        Some(p) => *p,
        None => continue,
      };
      let is_enter = a.block(pred_block)?.seq.last().map(|i| i.opcode == OPC_MONITORENTER).unwrap_or(false);
      if !is_enter {
        continue; // not a synchronized range
      }

      let mut monitorexit_in_range = false;
      let mut set_protected: IndexSet<BlockId> = range_blocks.iter().copied().collect();
      set_protected.insert(handler_block);
      for block in &set_protected {
        if a.block(*block)?.seq.iter().any(|i| i.opcode == OPC_MONITOREXIT) {
          monitorexit_in_range = true;
          break;
        }
      }
      if monitorexit_in_range {
        continue; // protected range already contains monitorexit
      }

      let set_succs = protected_succs(a, &range_blocks)?;
      if set_succs.len() != 1 {
        continue; // non-unique successor
      }
      let succ_block = match set_succs.first() {
        Some(s) => *s,
        None => continue,
      };

      let succ_monitorexit_index = a.block(succ_block)?.seq.iter().position(|i| i.opcode == OPC_MONITOREXIT);
      if succ_monitorexit_index.is_none() {
        continue; // monitorexit not found in the single successor block
      }

      if a.block(handler_block)?.succs.len() != 1 {
        continue; // non-unique handler successor
      }
      let succ_handler = *a.block(handler_block)?.succs.first().ok_or_else(|| DecompError::index("no successor"))?;
      let is_athrow = a.block(succ_handler)?.seq.last().map(|i| i.opcode == OPC_ATHROW).unwrap_or(false);
      if !is_athrow {
        continue; // not a standard synchronized range
      }

      let handler_monitorexit_index = match a.block(succ_handler)?.seq.iter().position(|i| i.opcode == OPC_MONITOREXIT) {
        Some(i) => i,
        None => continue, // monitorexit not found in the handler successor block
      };

      // checks successful, prerequisites satisfied, now extend the range

      // copy exception edges and extend protected ranges (successor block)
      let range_exit_block = *a.block(succ_block)?.preds.first().ok_or_else(|| DecompError::index("no predecessor"))?;
      let exits = a.block(range_exit_block)?.succ_exceptions.clone();
      for hd in exits {
        bb::add_successor_exception(a, succ_block, hd)?;
        match graph.get_exception_range_mut(hd, range_exit_block) {
          Some(rng) => rng.protected_range.push(succ_block),
          None => return Err(DecompError::null("exception range not found")),
        }
      }

      // copy instructions (handler successor block)
      for _ in 0..handler_monitorexit_index {
        let instr = a.block_mut(succ_handler)?.seq.remove_instruction(0)?;
        a.block_mut(handler_block)?.seq.add_instruction(instr);
      }

      range_extended = true;
      graph.add_comment("$VF: Extended synchronized range to monitorexit");
      break;
    }

    if !range_extended {
      break;
    }
  }

  // Extend range to monitorexit when the monitorexit block is a successor
  for ri in 0..graph.exceptions.len() {
    let (range_blocks, handler) = match graph.exceptions.get(ri) {
      Some(r) => (r.protected_range.clone(), r.handler),
      None => continue,
    };

    // Problems arise if we're too deeply nested- we don't handle that case yet!
    let mut exceptions_ok = true;
    for block in &range_blocks {
      if a.block(*block)?.succ_exceptions.len() > 1 {
        exceptions_ok = false;
        break;
      }
    }
    if !exceptions_ok {
      continue;
    }

    let predecessors = protected_preds(a, &range_blocks)?;
    // Can't have more than one entrypoint!
    if predecessors.len() != 1 {
      continue;
    }
    let pred = match predecessors.first() {
      Some(p) => *p,
      None => continue,
    };
    let is_enter = a.block(pred)?.seq.last().map(|i| i.opcode == OPC_MONITORENTER).unwrap_or(false);
    if !is_enter {
      continue; // not a synchronized range
    }

    let successors = protected_succs(a, &range_blocks)?;
    for successor in successors {
      let is_exit = a.block(successor)?.seq.last().map(|i| i.opcode == OPC_MONITOREXIT).unwrap_or(false);
      if is_exit {
        let contains = graph.exceptions.get(ri).map(|r| r.protected_range.contains(&successor)).unwrap_or(true);
        // If the range doesn't have the monitorexit instruction, add it to the range
        if !contains {
          if let Some(r) = graph.exceptions.get_mut(ri) {
            r.protected_range.push(successor);
          }
          // Add exception edges to the range
          bb::add_successor_exception(a, successor, handler)?;
        }
      }
    }
  }
  Ok(())
}

pub fn incorporate_value_returns(a: &mut Arena, graph: &mut ControlFlowGraph) -> Result<()> {
  for block in graph.blocks.to_vec() {
    let ok = {
      let seq = &a.block(block)?.seq;
      let len = seq.length();
      let mut ok = false;
      if len > 0 && len < 3 {
        let last_op = seq.get_last_instr()?.opcode;
        if (OPC_IRETURN..=OPC_RETURN).contains(&last_op) {
          if len == 1 {
            ok = true;
          } else if last_op != OPC_RETURN {
            ok = matches!(
              seq.get_instr(0)?.opcode,
              OPC_ILOAD
                | OPC_LLOAD
                | OPC_FLOAD
                | OPC_DLOAD
                | OPC_ALOAD
                | OPC_ACONST_NULL
                | OPC_BIPUSH
                | OPC_SIPUSH
                | OPC_LCONST_0
                | OPC_LCONST_1
                | OPC_FCONST_0
                | OPC_FCONST_1
                | OPC_FCONST_2
                | OPC_DCONST_0
                | OPC_DCONST_1
                | OPC_LDC
                | OPC_LDC_W
                | OPC_LDC2_W
            );
          }
        }
      }
      ok
    };

    if !ok {
      continue;
    }

    if !a.block(block)?.preds.is_empty() {
      let mut set_union: IndexSet<BlockId> = IndexSet::default();
      let mut set_intersection: IndexSet<BlockId> = IndexSet::default();

      let mut firstpred = true;
      for pred in a.block(block)?.preds.clone() {
        let ex: Vec<BlockId> = a.block(pred)?.succ_exceptions.to_vec();
        if firstpred {
          set_intersection.extend(ex.iter().copied());
          firstpred = false;
        } else {
          set_intersection.retain(|h| ex.contains(h));
        }
        set_union.extend(ex.iter().copied());
      }

      // add exception ranges from predecessors
      for b in a.block(block)?.succ_exceptions.clone() {
        set_intersection.shift_remove(&b);
      }
      let predecessor = *a.block(block)?.preds.first().ok_or_else(|| DecompError::index("no predecessor"))?;

      for handler in set_intersection {
        match graph.get_exception_range_mut(handler, predecessor) {
          Some(range) => range.protected_range.push(block),
          None => return Err(DecompError::null("exception range not found")),
        }
        bb::add_successor_exception(a, block, handler)?;
      }

      // remove redundant ranges
      let to_remove: Vec<BlockId> = a.block(block)?.succ_exceptions.iter().copied().filter(|h| !set_union.contains(h)).collect();
      for handler in to_remove {
        let idx = graph.get_exception_range_index(handler, block).ok_or_else(|| DecompError::null("exception range not found"))?;
        let big = graph.exceptions.get(idx).map(|r| r.protected_range.len() > 1).unwrap_or(false);
        if big {
          if let Some(r) = graph.exceptions.get_mut(idx) {
            if let Some(p) = r.protected_range.iter().position(|b| *b == block) {
              r.protected_range.remove(p);
            }
          }
          bb::remove_successor_exception(a, block, handler)?;
        }
      }
    }

    let (preds_len, pred_ex_empty) = {
      let b = a.block(block)?;
      (b.preds.len(), b.pred_exceptions.is_empty())
    };
    if preds_len == 1 && pred_ex_empty {
      let bpred = *a.block(block)?.preds.first().ok_or_else(|| DecompError::index("no predecessor"))?;
      if a.block(bpred)?.succs.len() == 1 {
        // add exception ranges of predecessor
        for succ in a.block(bpred)?.succ_exceptions.clone() {
          if !a.block(block)?.succ_exceptions.contains(&succ) {
            match graph.get_exception_range_mut(succ, bpred) {
              Some(range) => range.protected_range.push(block),
              None => return Err(DecompError::null("exception range not found")),
            }
            bb::add_successor_exception(a, block, succ)?;
          }
        }

        // remove superfluous ranges from successors
        let succs: IndexSet<BlockId> = a.block(block)?.succ_exceptions.iter().copied().collect();
        for succ in succs {
          if !a.block(bpred)?.succ_exceptions.contains(&succ) {
            let idx = graph.get_exception_range_index(succ, block).ok_or_else(|| DecompError::null("exception range not found"))?;
            let big = graph.exceptions.get(idx).map(|r| r.protected_range.len() > 1).unwrap_or(false);
            if big {
              if let Some(r) = graph.exceptions.get_mut(idx) {
                if let Some(p) = r.protected_range.iter().position(|b| *b == block) {
                  r.protected_range.remove(p);
                }
              }
              bb::remove_successor_exception(a, block, succ)?;
            }
          }
        }
      }
    }
  }
  Ok(())
}

pub fn merge_basic_blocks(a: &mut Arena, graph: &mut ControlFlowGraph) -> Result<()> {
  loop {
    let mut merged = false;
    let origin_blocks_count = graph.blocks.len();

    for block in graph.blocks.to_vec() {
      let (succs_len, last_is_switch, seq_empty) = {
        let b = a.block(block)?;
        (b.succs.len(), b.seq.last().map(|i| i.group == GROUP_SWITCH).unwrap_or(false), b.seq.is_empty())
      };
      if succs_len != 1 {
        continue;
      }
      let next = *a.block(block)?.succs.first().ok_or_else(|| DecompError::index("no successor"))?;
      if next != graph.last && (seq_empty || !last_is_switch) {
        let n = a.block(next)?;
        if n.preds.len() == 1 && n.pred_exceptions.is_empty() && next != graph.first {
          // TODO: implement a dummy start block
          let mut same_ranges = true;
          for range in &graph.exceptions {
            if range.protected_range.contains(&block) ^ range.protected_range.contains(&next) {
              same_ranges = false;
              break;
            }
          }

          if same_ranges {
            let next_seq = a.block(next)?.seq.clone();
            let next_offsets = a.block(next)?.instr_old_offsets.clone();
            {
              let b = a.block_mut(block)?;
              b.seq.add_sequence(&next_seq);
              b.instr_old_offsets.extend(next_offsets);
            }
            a.block_mut(next)?.seq.clear();
            remove_empty_block(a, graph, next, true)?;
            merged = true;
            break;
          }
        }
      }
    }

    if !merged || graph.blocks.len() == origin_blocks_count {
      break;
    }
  }
  Ok(())
}
