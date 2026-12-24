//! Port of `ExceptionDeobfuscator`: normalizes exception ranges of (possibly obfuscated) code.

use std::collections::VecDeque;
use foldhash::{HashSet, HashSetExt};

use crate::util::{IndexMap, IndexSet};

use crate::code::bytecode_version::BytecodeVersion;
use crate::code::cfg::basic_block::{self as bb, BasicBlock};
use crate::code::cfg::control_flow_graph::{ControlFlowGraph, ExceptionRangeCFG};
use crate::code::code_constants::*;
use crate::code::instruction::{Instruction, InstructionSequence};
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::{Arena, BlockId};
use crate::modules::decompiler::decompose::generic_dominator_engine::GenericDominatorEngine;
use crate::structs::consts::ConstantPool;

struct Range {
  handler: BlockId,
  unique_str: Option<String>,
  protected_range: IndexSet<BlockId>,
  /// index of the backing range in `graph.exceptions`
  range_cfg: usize,
}

pub fn restore_pop_ranges(a: &mut Arena, graph: &mut ControlFlowGraph) -> Result<()> {
  let mut lst_ranges: Vec<Range> = Vec::new();

  // aggregate ranges
  for (ri, range) in graph.exceptions.iter().enumerate() {
    let unique = range.get_unique_exceptions_string();
    let mut found = false;
    for arr in lst_ranges.iter_mut() {
      if arr.handler == range.handler && unique == arr.unique_str {
        arr.protected_range.extend(range.protected_range.iter().copied());
        found = true;
        break;
      }
    }
    if !found {
      // doesn't matter, which range chosen
      lst_ranges.push(Range {
        handler: range.handler,
        unique_str: unique,
        protected_range: range.protected_range.iter().copied().collect(),
        range_cfg: ri,
      });
    }
  }

  // process aggregated ranges
  for ri in 0..lst_ranges.len() {
    let (unique_none, mut handler, range_set, range_cfg_idx) = match lst_ranges.get(ri) {
      Some(r) => (r.unique_str.is_none(), r.handler, r.protected_range.clone(), r.range_cfg),
      None => continue,
    };
    if unique_none {
      continue;
    }

    if a.block(handler)?.seq.length() == 0 {
      continue;
    }
    let firstinstr = a.block(handler)?.seq.get_instr(0)?.clone();
    if !(firstinstr.opcode == OPC_POP || firstinstr.opcode == OPC_ASTORE) {
      continue;
    }

    let setrange: IndexSet<BlockId> = range_set.clone();

    for si in 0..lst_ranges.len() {
      if si == ri {
        continue;
      }
      let (super_handler, super_unique_none, super_set, super_cfg_idx) = match lst_ranges.get(si) {
        Some(r) => (r.handler, r.unique_str.is_none(), r.protected_range.clone(), r.range_cfg),
        None => continue,
      };
      // finally or strict superset
      let mut setrange_super: IndexSet<BlockId> = super_set;
      if !setrange.contains(&super_handler)
        && !setrange_super.contains(&handler)
        && (super_unique_none || setrange.iter().all(|b| setrange_super.contains(b)))
      {
        if super_unique_none {
          setrange_super.retain(|b| setrange.contains(b));
        } else {
          setrange_super.retain(|b| !setrange.contains(b));
        }

        if !setrange_super.is_empty() {
          let mut newblock = handler;

          // split the handler
          if a.block(handler)?.seq.length() > 1 {
            graph.last_id += 1;
            let mut nb = BasicBlock::new(graph.last_id);
            let mut newseq = InstructionSequence::new();
            newseq.add_instruction(firstinstr.java_clone());
            nb.seq = newseq;
            newblock = a.add_block(nb);
            graph.blocks.add_with_key(newblock, graph.last_id);

            let mut lst_temp = a.block(handler)?.preds.clone();
            lst_temp.extend(a.block(handler)?.pred_exceptions.iter().copied());

            // replace predecessors
            for pred in lst_temp {
              bb::replace_successor(a, pred, handler, newblock)?;
            }

            // replace handler
            for k in 0..graph.exceptions.len() {
              let (h, contains) = match graph.exceptions.get(k) {
                Some(r) => (r.handler, r.protected_range.contains(&handler)),
                None => continue,
              };
              if h == handler {
                if let Some(r) = graph.exceptions.get_mut(k) {
                  r.handler = newblock;
                }
              } else if contains {
                bb::add_successor_exception(a, newblock, h)?;
                if let Some(r) = graph.exceptions.get_mut(k) {
                  r.protected_range.push(newblock);
                }
              }
            }

            bb::add_successor(a, newblock, handler)?;
            if graph.first == handler {
              graph.first = newblock;
            }

            // remove the first pop in the handler
            a.block_mut(handler)?.seq.remove_instruction(0)?;
          }

          bb::add_successor_exception(a, newblock, super_handler)?;
          if let Some(r) = graph.exceptions.get_mut(super_cfg_idx) {
            r.protected_range.push(newblock);
          }

          handler = graph.exceptions.get(range_cfg_idx).map(|r| r.handler).unwrap_or(handler);
        }
      }
    }
  }
  Ok(())
}

pub fn insert_empty_exception_handler_blocks(a: &mut Arena, graph: &mut ControlFlowGraph) -> Result<()> {
  let mut set_visited: HashSet<BlockId> = HashSet::new();

  for ri in 0..graph.exceptions.len() {
    let handler = match graph.exceptions.get(ri) {
      Some(r) => r.handler,
      None => continue,
    };
    if !set_visited.insert(handler) {
      continue;
    }

    graph.last_id += 1;
    let emptyblock = a.add_block(BasicBlock::new(graph.last_id));
    graph.blocks.add_with_key(emptyblock, graph.last_id);

    // only exception predecessors considered
    let lst_temp = a.block(handler)?.pred_exceptions.clone();

    // replace predecessors
    for pred in lst_temp {
      bb::replace_successor(a, pred, handler, emptyblock)?;
    }

    // replace handler
    for k in 0..graph.exceptions.len() {
      let (h, contains) = match graph.exceptions.get(k) {
        Some(r) => (r.handler, r.protected_range.contains(&handler)),
        None => continue,
      };
      if h == handler {
        if let Some(r) = graph.exceptions.get_mut(k) {
          r.handler = emptyblock;
        }
      } else if contains {
        bb::add_successor_exception(a, emptyblock, h)?;
        if let Some(r) = graph.exceptions.get_mut(k) {
          r.protected_range.push(emptyblock);
        }
      }
    }

    bb::add_successor(a, emptyblock, handler)?;
    if graph.first == handler {
      graph.first = emptyblock;
    }
  }
  Ok(())
}

pub fn remove_empty_ranges(a: &mut Arena, graph: &mut ControlFlowGraph) -> Result<()> {
  let mut i = graph.exceptions.len();
  while i > 0 {
    i -= 1;
    let (range_blocks, handler) = match graph.exceptions.get(i) {
      Some(r) => (r.protected_range.clone(), r.handler),
      None => continue,
    };
    let mut is_empty = true;
    for block in &range_blocks {
      if !a.block(*block)?.seq.is_empty() {
        is_empty = false;
        break;
      }
    }
    if is_empty {
      for block in &range_blocks {
        bb::remove_successor_exception(a, *block, handler)?;
      }
      graph.exceptions.remove(i);
      graph.add_comment("$VF: Removed empty exception range");
    }
  }
  Ok(())
}

fn dominator_engine(a: &Arena, graph: &ControlFlowGraph) -> Result<GenericDominatorEngine<BlockId>> {
  let rpo = graph.get_reverse_post_order(a)?;
  let mut roots = HashSet::new();
  roots.insert(graph.first);
  GenericDominatorEngine::new(rpo, roots, |n, out| {
    out.extend(bb::get_predecessors(a, n)?);
    Ok(())
  })
}

pub fn remove_circular_ranges(a: &mut Arena, graph: &mut ControlFlowGraph) -> Result<()> {
  let engine = dominator_engine(a, graph)?;

  let mut i = graph.exceptions.len();
  while i > 0 {
    i -= 1;
    let (handler, contains_handler) = match graph.exceptions.get(i) {
      Some(r) => (r.handler, r.protected_range.contains(&r.handler)),
      None => continue,
    };
    if !contains_handler {
      continue;
    }
    // TODO: better removing strategy
    let range_snapshot = match graph.exceptions.get(i) {
      Some(r) => r.clone(),
      None => continue,
    };
    let lst_rem_blocks = get_reachable_blocks_restricted(a, handler, &range_snapshot, &engine)?;
    let range_len = range_snapshot.protected_range.len();
    if lst_rem_blocks.len() < range_len || range_len == 1 {
      for block in &lst_rem_blocks {
        bb::remove_successor_exception(a, *block, handler)?;
        if let Some(r) = graph.exceptions.get_mut(i) {
          if let Some(p) = r.protected_range.iter().position(|b| b == block) {
            r.protected_range.remove(p);
          }
        }
      }
    }
    if graph.exceptions.get(i).map(|r| r.protected_range.is_empty()).unwrap_or(false) {
      graph.exceptions.remove(i);
    }
  }
  Ok(())
}

fn get_reachable_blocks_restricted(
  a: &Arena,
  start: BlockId,
  range: &ExceptionRangeCFG,
  engine: &GenericDominatorEngine<BlockId>,
) -> Result<Vec<BlockId>> {
  let mut lst_res = Vec::new();
  let mut stack: VecDeque<BlockId> = VecDeque::new();
  let mut set_visited: HashSet<BlockId> = HashSet::new();

  stack.push_front(start);

  while let Some(block) = stack.pop_front() {
    set_visited.insert(block);

    if range.protected_range.contains(&block) && engine.is_dominator(block, start)? {
      lst_res.push(block);

      let b = a.block(block)?;
      let mut lst_succs = b.succs.clone();
      lst_succs.extend(b.succ_exceptions.iter().copied());

      for succ in lst_succs {
        if !set_visited.contains(&succ) {
          stack.push_back(succ);
        }
      }
    }
  }
  Ok(lst_res)
}

pub fn has_obfuscated_exceptions(a: &Arena, graph: &ControlFlowGraph) -> Result<bool> {
  let mut map_ranges: IndexMap<BlockId, IndexSet<BlockId>> = IndexMap::default();
  for range in &graph.exceptions {
    map_ranges.entry(range.handler).or_default().extend(range.protected_range.iter().copied());
  }

  for (_, blocks) in &map_ranges {
    let mut set_entries: IndexSet<BlockId> = IndexSet::default();
    for block in blocks {
      let has_outside_pred = a.block(*block)?.preds.iter().any(|p| !blocks.contains(p));
      if has_outside_pred {
        set_entries.insert(*block);
      }
    }
    if blocks.contains(&graph.first) {
      set_entries.insert(graph.first);
    }
    if set_entries.len() > 1 {
      return Ok(true);
    }
  }
  Ok(false)
}

pub fn handle_multiple_entry_exception_ranges(a: &mut Arena, graph: &mut ControlFlowGraph) -> Result<bool> {
  let engine = dominator_engine(a, graph)?;

  let mut found;
  let mut guard = 0u32;
  loop {
    guard += 1;
    if guard > 100_000 {
      return Err(DecompError::runtime("exception range splitting does not terminate"));
    }
    found = false;
    let mut splitted = false;

    for ri in 0..graph.exceptions.len() {
      let range = match graph.exceptions.get(ri) {
        Some(r) => r.clone(),
        None => continue,
      };
      let set_entries = get_range_entries(a, &range)?;
      if set_entries.len() > 1 {
        // multiple-entry protected range
        found = true;
        if split_exception_range(a, ri, &set_entries, graph, &engine)? {
          splitted = true;
          graph.add_comment("$VF: Handled exception range with multiple entry points by splitting it");
          break;
        }
      }
    }

    if !splitted {
      break;
    }
  }
  Ok(!found)
}

fn get_range_entries(a: &Arena, range: &ExceptionRangeCFG) -> Result<IndexSet<BlockId>> {
  let mut set_entries = IndexSet::default();
  let set_range: HashSet<BlockId> = range.protected_range.iter().copied().collect();
  for block in &range.protected_range {
    if a.block(*block)?.preds.iter().any(|p| !set_range.contains(p)) {
      set_entries.insert(*block);
    }
  }
  Ok(set_entries)
}

fn split_exception_range(
  a: &Arena,
  ri: usize,
  set_entries: &IndexSet<BlockId>,
  graph: &mut ControlFlowGraph,
  engine: &GenericDominatorEngine<BlockId>,
) -> Result<bool> {
  let range = graph.exceptions.get(ri).cloned().ok_or_else(|| DecompError::index("exception range"))?;
  for entry in set_entries {
    let lst_subrange_blocks = get_reachable_blocks_restricted(a, *entry, &range, engine)?;
    if !lst_subrange_blocks.is_empty() && lst_subrange_blocks.len() < range.protected_range.len() {
      // add new range
      let sub_range = ExceptionRangeCFG::new(lst_subrange_blocks.clone(), range.handler, range.exception_types.clone());
      graph.exceptions.push(sub_range);
      // shrink the original range
      if let Some(r) = graph.exceptions.get_mut(ri) {
        r.protected_range.retain(|b| !lst_subrange_blocks.contains(b));
      }
      return Ok(true);
    } else {
      // should not happen
      decompiler_context::log("Inconsistency found while splitting protected range", Severity::Warn);
    }
  }
  Ok(false)
}

pub fn insert_dummy_exception_handler_blocks(
  a: &mut Arena,
  graph: &mut ControlFlowGraph,
  bytecode_version: BytecodeVersion,
  pool: &ConstantPool,
) -> Result<()> {
  let mut map_ranges: IndexMap<BlockId, Vec<usize>> = IndexMap::default();
  for (ri, range) in graph.exceptions.iter().enumerate() {
    map_ranges.entry(range.handler).or_default().push(ri);
  }

  for (handler, ranges) in map_ranges {
    if ranges.len() == 1 {
      continue;
    }

    if !decompiler_context::get_option(prefs::OLD_TRY_DEDUP) {
      for &ri in ranges.iter().skip(1) {
        let range_blocks = graph.exceptions.get(ri).map(|r| r.protected_range.clone()).unwrap_or_default();

        // Duplicate block now
        graph.last_id += 1;
        let mut nb = BasicBlock::new(graph.last_id);
        nb.seq = a.block(handler)?.seq.clone();
        let new_block = a.add_block(nb);
        graph.blocks.add_with_key(new_block, graph.last_id);

        // only exception predecessors from this range considered
        let lst_pred_exceptions: Vec<BlockId> =
          a.block(handler)?.pred_exceptions.iter().copied().filter(|p| range_blocks.contains(p)).collect();

        // replace predecessors
        for pred in lst_pred_exceptions {
          bb::replace_successor(a, pred, handler, new_block)?;
        }

        if let Some(r) = graph.exceptions.get_mut(ri) {
          r.handler = new_block;
        }

        // Add successors
        for succ in a.block(handler)?.succs.clone() {
          bb::add_successor(a, new_block, succ)?;
        }

        for succ in a.block(handler)?.succ_exceptions.clone() {
          bb::add_successor_exception(a, new_block, succ)?;
          match graph.get_exception_range_mut(succ, handler) {
            Some(exc_range) => exc_range.protected_range.push(new_block),
            None => return Err(DecompError::null("exception range not found")),
          }
        }
      }

      if !is_match_exception(a, handler, pool)? {
        graph.add_comment("$VF: Duplicated exception handlers to handle obfuscated exceptions");
      }
    } else {
      for &ri in &ranges {
        let range_blocks = graph.exceptions.get(ri).map(|r| r.protected_range.clone()).unwrap_or_default();

        // add some dummy instructions to prevent optimizing away the empty block
        let mut seq = InstructionSequence::new();
        seq.add_instruction(Instruction::create(OPC_BIPUSH, false, GROUP_GENERAL, bytecode_version, smallvec::smallvec![0], -1, 1));
        seq.add_instruction(Instruction::create(OPC_POP, false, GROUP_GENERAL, bytecode_version, smallvec::SmallVec::new(), -1, 1));

        graph.last_id += 1;
        let mut db = BasicBlock::new(graph.last_id);
        db.seq = seq;
        let dummy_block = a.add_block(db);
        graph.blocks.add_with_key(dummy_block, graph.last_id);

        // only exception predecessors from this range considered
        let lst_pred_exceptions: Vec<BlockId> =
          a.block(handler)?.pred_exceptions.iter().copied().filter(|p| range_blocks.contains(p)).collect();

        // replace predecessors
        for pred in &lst_pred_exceptions {
          bb::replace_successor(a, *pred, handler, dummy_block)?;
        }

        // replace handler
        if let Some(r) = graph.exceptions.get_mut(ri) {
          r.handler = dummy_block;
        }

        // add common exception edges
        let mut common_handlers: IndexSet<BlockId> = a.block(handler)?.succ_exceptions.iter().copied().collect();
        for pred in &lst_pred_exceptions {
          let ex = a.block(*pred)?.succ_exceptions.clone();
          common_handlers.retain(|h| ex.contains(h));
        }

        // TODO: more sanity checks?
        for common_handler in common_handlers {
          bb::add_successor_exception(a, dummy_block, common_handler)?;
          match graph.get_exception_range_mut(common_handler, handler) {
            Some(common_range) => common_range.protected_range.push(dummy_block),
            None => return Err(DecompError::null("exception range not found")),
          }
        }

        bb::add_successor(a, dummy_block, handler)?;
        graph.add_comment("$VF: Inserted dummy exception handlers to handle obfuscated exceptions");
      }
    }
  }
  Ok(())
}

fn is_match_exception(a: &Arena, block: BlockId, pool: &ConstantPool) -> Result<bool> {
  // Check if block has any "new MatchException;"
  for instr in a.block(block)?.seq.iter() {
    if instr.opcode == OPC_NEW && pool.get_string(instr.operand(0)?)? == "java/lang/MatchException" {
      return Ok(true);
    }
  }
  Ok(false)
}
