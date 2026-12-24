//! Ports of `ControlFlowGraph` and `ExceptionRangeCFG`.

use std::collections::BTreeSet;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};

use crate::util::{IndexMap, IndexSet};

use crate::code::cfg::basic_block::{self as bb, BasicBlock};
use crate::code::code_constants::*;
use crate::code::instruction::{FullInstructionSequence, InstrKind};
use crate::code::interpreter::{self, DataPoint};
use crate::error::{DecompError, Result};
use crate::ir::{Arena, BlockId};
use crate::modules::code::dead_code_helper;
use crate::structs::consts::ConstantPool;
use crate::structs::gen::var_type::{CodeType, VarType};
use crate::structs::struct_class::{StructClass, StructMethod};
use crate::util::vbstyle::VBStyleCollection;

fn next_range_uid() -> u32 {
  thread_local! {
    static NEXT: std::cell::Cell<u32> = const { std::cell::Cell::new(1) };
  }
  NEXT.with(|n| {
    let v = n.get();
    n.set(v.wrapping_add(1));
    v
  })
}

/// `ExceptionRangeCFG`
#[derive(Debug, Clone)]
pub struct ExceptionRangeCFG {
  /// identity of the range object
  pub uid: u32,
  pub protected_range: Vec<BlockId>,
  pub handler: BlockId,
  /// `None` means "any exception" (finally / catch-all).
  pub exception_types: Option<Vec<String>>,
}

impl ExceptionRangeCFG {
  pub fn new(protected_range: Vec<BlockId>, handler: BlockId, exception_types: Option<Vec<String>>) -> Self {
    ExceptionRangeCFG { uid: next_range_uid(), protected_range, handler, exception_types }
  }

  pub fn with_type(protected_range: Vec<BlockId>, handler: BlockId, exception_type: Option<String>) -> Self {
    ExceptionRangeCFG { uid: next_range_uid(), protected_range, handler, exception_types: exception_type.map(|t| vec![t]) }
  }

  pub fn is_circular(&self) -> bool {
    self.protected_range.contains(&self.handler)
  }

  pub fn add_exception_type(&mut self, exception_type: Option<String>) {
    match (&mut self.exception_types, exception_type) {
      (None, _) => {}
      (types @ Some(_), None) => *types = None,
      (Some(list), Some(t)) => list.push(t),
    }
  }

  pub fn get_unique_exceptions_string(&self) -> Option<String> {
    self.exception_types.as_ref().map(|types| {
      let mut seen = IndexSet::default();
      for t in types {
        seen.insert(t.clone());
      }
      seen.into_iter().collect::<Vec<_>>().join(":")
    })
  }
}

/// `ControlFlowGraph`
#[derive(Debug, Clone)]
pub struct ControlFlowGraph {
  pub last_id: i32,
  pub blocks: VBStyleCollection<BlockId, i32>,
  pub first: BlockId,
  pub last: BlockId,
  pub exceptions: Vec<ExceptionRangeCFG>,
  pub subroutines: IndexMap<BlockId, BlockId>,
  pub finally_exits: IndexSet<BlockId>,
  pub comment_lines: Option<IndexSet<String>>,
  pub add_error_comment: bool,
}

impl ControlFlowGraph {
  /// `new ControlFlowGraph(seq)`
  pub fn new(a: &mut Arena, seq: &FullInstructionSequence) -> Result<ControlFlowGraph> {
    let mut states = find_start_instructions(seq)?;
    let mut g = ControlFlowGraph {
      last_id: 0,
      blocks: VBStyleCollection::new(),
      first: BlockId(0),
      last: BlockId(0),
      exceptions: Vec::new(),
      subroutines: IndexMap::default(),
      finally_exits: IndexSet::default(),
      comment_lines: None,
      add_error_comment: false,
    };
    let map_instr_blocks = g.create_basic_blocks(a, &mut states, seq)?;
    g.connect_blocks(a, &map_instr_blocks)?;
    g.set_exception_edges(a, seq, &map_instr_blocks)?;
    g.set_subroutine_edges(a)?;
    Ok(g)
  }

  pub fn remove_markers(&self, a: &mut Arena) -> Result<()> {
    for b in self.blocks.iter() {
      a.block_mut(*b)?.mark = 0;
    }
    Ok(())
  }

  pub fn block_ids(&self) -> Vec<BlockId> {
    self.blocks.to_vec()
  }

  pub fn add_comment(&mut self, comment: &str) {
    self.comment_lines.get_or_insert_with(IndexSet::default).insert(comment.to_string());
  }

  pub fn inline_jsr(&mut self, a: &mut Arena, cl: &StructClass, mt: &StructMethod) -> Result<()> {
    self.process_jsr(a)?;
    self.remove_jsr(a, cl, mt)?;
    self.remove_markers(a)?;
    dead_code_helper::remove_empty_blocks(a, self)
  }

  /// `removeBlock(block)`
  pub fn remove_block(&mut self, a: &mut Arena, block: BlockId) -> Result<()> {
    while let Some(s) = a.block(block)?.succs.first().copied() {
      bb::remove_successor(a, block, s)?;
    }
    while let Some(s) = a.block(block)?.succ_exceptions.first().copied() {
      bb::remove_successor_exception(a, block, s)?;
    }
    while let Some(p) = a.block(block)?.preds.first().copied() {
      bb::remove_successor(a, p, block)?;
    }
    while let Some(p) = a.block(block)?.pred_exceptions.first().copied() {
      bb::remove_successor_exception(a, p, block)?;
    }
    bb::remove_predecessor(a, self.last, block)?;
    let key = a.block(block)?.id;
    self.blocks.remove_with_key(&key);

    let mut i = self.exceptions.len();
    while i > 0 {
      i -= 1;
      let remove = match self.exceptions.get_mut(i) {
        Some(range) => {
          if range.handler == block {
            true
          } else {
            if let Some(pos) = range.protected_range.iter().position(|b| *b == block) {
              range.protected_range.remove(pos);
            }
            range.protected_range.is_empty()
          }
        }
        None => false,
      };
      if remove {
        self.exceptions.remove(i);
      }
    }

    self.subroutines.retain(|k, v| *k != block && *v != block);
    Ok(())
  }

  /// `getExceptionRange(handler, block)`: index of the range, searching from the back.
  pub fn get_exception_range_index(&self, handler: BlockId, block: BlockId) -> Option<usize> {
    let mut i = self.exceptions.len();
    while i > 0 {
      i -= 1;
      if let Some(range) = self.exceptions.get(i) {
        if range.handler == handler && range.protected_range.contains(&block) {
          return Some(i);
        }
      }
    }
    None
  }

  pub fn get_exception_range(&self, handler: BlockId, block: BlockId) -> Option<&ExceptionRangeCFG> {
    self.get_exception_range_index(handler, block).and_then(|i| self.exceptions.get(i))
  }

  pub fn get_exception_range_mut(&mut self, handler: BlockId, block: BlockId) -> Option<&mut ExceptionRangeCFG> {
    match self.get_exception_range_index(handler, block) {
      Some(i) => self.exceptions.get_mut(i),
      None => None,
    }
  }

  fn create_basic_blocks(
    &mut self,
    a: &mut Arena,
    startblock: &mut [i16],
    instr_seq: &FullInstructionSequence,
  ) -> Result<HashMap<usize, BlockId>> {
    let mut map_instr_blocks: HashMap<usize, BlockId> = HashMap::new();
    self.blocks = VBStyleCollection::new();

    let len = startblock.len();
    let mut counter: i16 = 0;
    let mut current_block: Option<BlockId> = None;

    for i in 0..len {
      let state = startblock.get(i).copied().unwrap_or(0);
      if state == 1 {
        counter = counter.wrapping_add(1);
        let nb = a.add_block(BasicBlock::new(counter as i32));
        current_block = Some(nb);
        self.blocks.add_with_key(nb, counter as i32);
      }
      if let Some(slot) = startblock.get_mut(i) {
        *slot = counter;
      }
      let cur = current_block.ok_or_else(|| DecompError::illegal_state("no current block"))?;
      map_instr_blocks.insert(i, cur);

      let instr = instr_seq.get_instr(i)?.clone();
      let off = instr.start_offset;
      let b = a.block_mut(cur)?;
      b.seq.add_instruction(instr);
      b.instr_old_offsets.push(off);
    }

    self.first = *self.blocks.first().ok_or_else(|| DecompError::illegal_state("method without instructions"))?;
    counter = counter.wrapping_add(1);
    self.last = a.add_block(BasicBlock::new(counter as i32));
    map_instr_blocks.insert(len, self.last);
    self.last_id = counter as i32;
    Ok(map_instr_blocks)
  }

  fn connect_blocks(&mut self, a: &mut Arena, map_instr_blocks: &HashMap<usize, BlockId>) -> Result<()> {
    let get = |dest: i32| -> Result<BlockId> {
      map_instr_blocks
        .get(&(dest.max(0) as usize))
        .copied()
        .ok_or_else(|| DecompError::null(format!("no block for instruction {}", dest)))
    };
    let n = self.blocks.len();
    for i in 0..n {
      let block = *self.blocks.at(i)?;
      let instr = a
        .block(block)?
        .get_last_instruction()
        .cloned()
        .ok_or_else(|| DecompError::null("empty basic block"))?;
      match instr.group {
        GROUP_JUMP => {
          let dest = instr.destination()?;
          bb::add_successor(a, block, get(dest)?)?;
          // note further code depends on the fact that the fall through case
          // comes after the conditional jump in the successor list
          if instr.can_fall_through() {
            if i >= n - 1 {
              continue;
            }
            bb::add_successor(a, block, *self.blocks.at(i + 1)?)?;
          }
        }
        GROUP_SWITCH => {
          // Note: further code relies on the fact that the default branch comes before the other branches
          let default_destination = instr.switch_default_destination()?;
          bb::add_successor(a, block, get(default_destination)?)?;
          for d in instr.switch_destinations()?.to_vec() {
            bb::add_successor(a, block, get(d)?)?;
          }
        }
        GROUP_RETURN => {
          if instr.opcode != OPC_RET {
            bb::add_predecessor(a, self.last, block)?;
          }
        }
        GROUP_GENERAL | GROUP_INVOCATION | GROUP_FIELDACCESS => {
          if i >= n - 1 {
            continue;
          }
          bb::add_successor(a, block, *self.blocks.at(i + 1)?)?;
        }
        _ => return Err(DecompError::illegal_state("Unknown instruction group")),
      }
    }
    Ok(())
  }

  fn set_exception_edges(&mut self, a: &mut Arena, instrseq: &FullInstructionSequence, instr_blocks: &HashMap<usize, BlockId>) -> Result<()> {
    self.exceptions = Vec::new();
    let mut map_ranges: HashMap<String, usize> = HashMap::new();

    for handler in &instrseq.exception_table.handlers {
      let get = |i: i32| -> Result<BlockId> {
        instr_blocks.get(&(i.max(0) as usize)).copied().ok_or_else(|| DecompError::null("exception range block not found"))
      };
      let from = get(handler.from)?;
      // NOTE: to_instr can be this.blocks.size
      let to = get(handler.to)?;
      let handle = get(handler.handler)?;
      let (from_id, to_id, handle_id) = (a.block(from)?.id, a.block(to)?.id, a.block(handle)?.id);

      let key = format!("{}:{}:{}", from_id, to_id, handle_id);
      if let Some(&idx) = map_ranges.get(&key) {
        if let Some(range) = self.exceptions.get_mut(idx) {
          range.add_exception_type(handler.exception_class.clone());
        }
      } else {
        let mut protected_range = Vec::new();
        for j in from_id..to_id {
          let block = *self
            .blocks
            .get_with_key(&j)
            .ok_or_else(|| DecompError::null(format!("block {} not found", j)))?;
          protected_range.push(block);
          bb::add_successor_exception(a, block, handle)?;
        }
        let range = ExceptionRangeCFG::with_type(protected_range, handle, handler.exception_class.clone());
        map_ranges.insert(key, self.exceptions.len());
        self.exceptions.push(range);
      }
    }
    Ok(())
  }

  fn set_subroutine_edges(&mut self, a: &mut Arena) -> Result<()> {
    let mut subroutines: IndexMap<BlockId, BlockId> = IndexMap::default();

    for block in self.blocks.to_vec() {
      let last_op = a.block(block)?.seq.get_last_instr()?.opcode;
      if last_op != OPC_JSR {
        continue;
      }
      let mut stack: std::collections::VecDeque<BlockId> = std::collections::VecDeque::new();
      let mut stack_jsr_stacks: std::collections::VecDeque<Vec<BlockId>> = std::collections::VecDeque::new();
      let mut set_visited: HashSet<BlockId> = HashSet::new();

      stack.push_back(block);
      stack_jsr_stacks.push_back(Vec::new());

      while let Some(node) = stack.pop_front() {
        let mut jsrstack = stack_jsr_stacks.pop_front().unwrap_or_default();
        set_visited.insert(node);

        match a.block(node)?.seq.get_last_instr()?.opcode {
          OPC_JSR => jsrstack.push(node),
          OPC_RET => {
            let enter = *jsrstack.last().ok_or_else(|| DecompError::runtime("ret without jsr"))?;
            let enter_id = a.block(enter)?.id;
            // FIXME: find successor in a better way
            match self.blocks.get_with_key(&(enter_id + 1)).copied() {
              Some(exit) => {
                if !bb::is_successor(a, node, exit)? {
                  bb::add_successor(a, node, exit)?;
                }
                jsrstack.pop();
                subroutines.insert(enter, exit);
              }
              None => return Err(DecompError::runtime("ERROR: last instruction jsr")),
            }
          }
          _ => {}
        }

        if !jsrstack.is_empty() {
          for succ in a.block(node)?.succs.clone() {
            if !set_visited.contains(&succ) {
              stack.push_back(succ);
              stack_jsr_stacks.push_back(jsrstack.clone());
            }
          }
        }
      }
    }
    self.subroutines = subroutines;
    Ok(())
  }

  fn process_jsr(&mut self, a: &mut Arena) -> Result<()> {
    let mut guard = 0u32;
    while self.process_jsr_ranges(a)? != 0 {
      guard += 1;
      if guard > 100_000 {
        return Err(DecompError::runtime("jsr processing does not terminate"));
      }
    }
    Ok(())
  }

  fn process_jsr_ranges(&mut self, a: &mut Arena) -> Result<i32> {
    struct JsrRecord {
      jsr: BlockId,
      range: BTreeSet<BlockId>,
      ret: BlockId,
    }

    let mut lst_jsr_all = Vec::new();
    for (jsr, ret) in self.subroutines.clone() {
      lst_jsr_all.push(JsrRecord { jsr, range: self.get_jsr_range(a, jsr, ret)?, ret });
    }

    // sort ranges
    // FIXME: better sort order
    let mut lst_jsr: Vec<JsrRecord> = Vec::new();
    for arr in lst_jsr_all {
      let mut i = 0;
      while i < lst_jsr.len() {
        if lst_jsr.get(i).map(|r| r.range.contains(&arr.jsr)).unwrap_or(false) {
          break;
        }
        i += 1;
      }
      lst_jsr.insert(i.min(lst_jsr.len()), arr);
    }

    // find the first intersection
    for i in 0..lst_jsr.len() {
      for j in (i + 1)..lst_jsr.len() {
        let (arr, arr1) = match (lst_jsr.get(i), lst_jsr.get(j)) {
          (Some(x), Some(y)) => (x, y),
          _ => continue,
        };
        if !arr.range.contains(&arr1.jsr) && !arr1.range.contains(&arr.jsr) {
          // range 0 doesn't contain entry 1 and vice versa
          let setc: BTreeSet<BlockId> = arr.range.intersection(&arr1.range).copied().collect();
          if !setc.is_empty() {
            let (jsr, ret) = (arr.jsr, arr.ret);
            self.split_jsr_range(a, jsr, ret, &setc)?;
            return Ok(1);
          }
        }
      }
    }
    Ok(0)
  }

  fn get_jsr_range(&self, a: &Arena, jsr: BlockId, ret: BlockId) -> Result<BTreeSet<BlockId>> {
    let mut blocks: BTreeSet<BlockId> = BTreeSet::new();
    let mut lst_nodes: std::collections::VecDeque<BlockId> = std::collections::VecDeque::new();
    lst_nodes.push_back(jsr);

    let dom = *a.block(jsr)?.succs.first().ok_or_else(|| DecompError::index("jsr without successor"))?;

    while let Some(node) = lst_nodes.pop_front() {
      for j in 0..2 {
        let lst: Vec<BlockId> = if j == 0 {
          let nb = a.block(node)?;
          if nb.get_last_instruction().map(|i| i.opcode) == Some(OPC_RET) && nb.succs.contains(&ret) {
            continue;
          }
          nb.succs.to_vec()
        } else {
          if node == jsr {
            continue;
          }
          a.block(node)?.succ_exceptions.to_vec()
        };

        let mut i = lst.len();
        'child: while i > 0 {
          i -= 1;
          let child = match lst.get(i) {
            Some(c) => *c,
            None => continue,
          };
          if !blocks.contains(&child) {
            if node != jsr {
              for p in a.block(child)?.preds.clone() {
                if !dead_code_helper::is_dominator(a, self, p, dom)? {
                  continue 'child;
                }
              }
              for p in a.block(child)?.pred_exceptions.clone() {
                if !dead_code_helper::is_dominator(a, self, p, dom)? {
                  continue 'child;
                }
              }
            }
            // last block is a dummy one
            if child != self.last {
              blocks.insert(child);
            }
            lst_nodes.push_back(child);
          }
        }
      }
    }
    Ok(blocks)
  }

  fn split_jsr_range(&mut self, a: &mut Arena, jsr: BlockId, ret: BlockId, common_blocks: &BTreeSet<BlockId>) -> Result<()> {
    let mut lst_nodes: std::collections::VecDeque<BlockId> = std::collections::VecDeque::new();
    let mut map_new_nodes: HashMap<i32, BlockId> = HashMap::new();

    lst_nodes.push_back(jsr);
    map_new_nodes.insert(a.block(jsr)?.id, jsr);

    while let Some(node) = lst_nodes.pop_front() {
      for j in 0..2 {
        let lst: Vec<BlockId> = if j == 0 {
          let nb = a.block(node)?;
          if nb.get_last_instruction().map(|i| i.opcode) == Some(OPC_RET) && nb.succs.contains(&ret) {
            continue;
          }
          nb.succs.to_vec()
        } else {
          if node == jsr {
            continue;
          }
          a.block(node)?.succ_exceptions.to_vec()
        };

        let mut i = lst.len();
        while i > 0 {
          i -= 1;
          let child = match lst.get(i) {
            Some(c) => *c,
            None => continue,
          };
          let childid = a.block(child)?.id;

          if let Some(&mapped) = map_new_nodes.get(&childid) {
            bb::replace_successor(a, node, child, mapped)?;
          } else if common_blocks.contains(&child) {
            // make a copy of the current block
            self.last_id += 1;
            let copy = bb::clone_block(a, child, self.last_id)?;
            // copy all successors
            let copy_is_ret = a.block(copy)?.get_last_instruction().map(|i| i.opcode) == Some(OPC_RET);
            if copy_is_ret && a.block(child)?.succs.contains(&ret) {
              bb::add_successor(a, copy, ret)?;
              bb::remove_successor(a, child, ret)?;
            } else {
              for s in a.block(child)?.succs.clone() {
                bb::add_successor(a, copy, s)?;
              }
            }
            for s in a.block(child)?.succ_exceptions.clone() {
              bb::add_successor_exception(a, copy, s)?;
            }

            lst_nodes.push_back(copy);
            map_new_nodes.insert(childid, copy);

            if a.block(self.last)?.preds.contains(&child) {
              bb::add_predecessor(a, self.last, copy)?;
            }

            bb::replace_successor(a, node, child, copy)?;
            let copy_id = a.block(copy)?.id;
            self.blocks.add_with_key(copy, copy_id);
          } else {
            // stop at the first fixed node
            map_new_nodes.insert(childid, child);
          }
        }
      }
    }

    // note: subroutines won't be copied!
    self.split_jsr_exception_ranges(a, common_blocks, &map_new_nodes)
  }

  fn split_jsr_exception_ranges(&mut self, a: &Arena, common_blocks: &BTreeSet<BlockId>, map_new_nodes: &HashMap<i32, BlockId>) -> Result<()> {
    let mut i = self.exceptions.len();
    while i > 0 {
      i -= 1;
      let (lst_range, handler, types) = match self.exceptions.get(i) {
        Some(r) => (r.protected_range.clone(), r.handler, r.exception_types.clone()),
        None => continue,
      };
      let set_both: Vec<BlockId> = common_blocks.iter().copied().filter(|b| lst_range.contains(b)).collect();
      if set_both.is_empty() {
        continue;
      }
      let mut new_entries = Vec::new();
      for block in &set_both {
        let id = a.block(*block)?.id;
        if let Some(n) = map_new_nodes.get(&id) {
          new_entries.push(*n);
        }
      }
      if set_both.len() == lst_range.len() {
        let handler_id = a.block(handler)?.id;
        let new_handler = map_new_nodes.get(&handler_id).copied().unwrap_or(handler);
        self.exceptions.push(ExceptionRangeCFG::new(new_entries, new_handler, types));
      } else if let Some(r) = self.exceptions.get_mut(i) {
        r.protected_range.extend(new_entries);
      }
    }
    Ok(())
  }

  fn remove_jsr(&mut self, a: &mut Arena, cl: &StructClass, mt: &StructMethod) -> Result<()> {
    let data = DataPoint::get_initial_data_point(cl, mt)?;
    remove_jsr_instructions(a, cl.pool(), self.first, data)
  }

  /// `getReversePostOrder()`
  pub fn get_reverse_post_order(&self, a: &Arena) -> Result<Vec<BlockId>> {
    let mut res: std::collections::VecDeque<BlockId> = std::collections::VecDeque::new();
    let mut stack_node: Vec<BlockId> = vec![self.first];
    let mut stack_index: Vec<usize> = vec![0];
    let mut set_visited: HashSet<BlockId> = HashSet::new();

    while let Some(&node) = stack_node.last() {
      let mut index = stack_index.pop().unwrap_or(0);
      set_visited.insert(node);

      let nb = a.block(node)?;
      let mut lst_succs = nb.succs.clone();
      lst_succs.extend(nb.succ_exceptions.iter().copied());

      while index < lst_succs.len() {
        let succ = match lst_succs.get(index) {
          Some(s) => *s,
          None => break,
        };
        if !set_visited.contains(&succ) {
          stack_index.push(index + 1);
          stack_node.push(succ);
          stack_index.push(0);
          break;
        }
        index += 1;
      }

      if index == lst_succs.len() {
        res.push_front(node);
        stack_node.pop();
      }
    }
    Ok(res.into_iter().collect())
  }

  /// Debug representation (`toString()`).
  pub fn to_debug_string(&self, a: &Arena, line_separator: &str) -> Result<String> {
    let mut buf = String::new();
    for block in self.blocks.iter() {
      let b = a.block(*block)?;
      buf.push_str(&format!("----- Block {} -----{}", b.id, line_separator));
      buf.push_str(&format!("{}:{}{}", b.id, line_separator, b.seq.to_string_indent(0, line_separator)));
      buf.push_str(&format!("----- Edges -----{}", line_separator));
      for s in &b.succs {
        buf.push_str(&format!(">>>>>>>>(regular) Block {}{}", a.block(*s)?.id, line_separator));
      }
      for h in &b.succ_exceptions {
        let hid = a.block(*h)?.id;
        match self.get_exception_range(*h, *block) {
          None => buf.push_str(&format!(">>>>>>>>(exception) Block {}\tERROR: range not found!{}", hid, line_separator)),
          Some(range) => match &range.exception_types {
            None => buf.push_str(&format!(">>>>>>>>(exception) Block {}\tNULL{}", hid, line_separator)),
            Some(types) => {
              for t in types {
                buf.push_str(&format!(">>>>>>>>(exception) Block {}\t{}{}", hid, t, line_separator));
              }
            }
          },
        }
      }
      buf.push_str(&format!("----- ----- -----{}", line_separator));
    }
    Ok(buf)
  }
}

/// `findStartInstructions`: marks instructions that begin a basic block.
fn find_start_instructions(seq: &FullInstructionSequence) -> Result<Vec<i16>> {
  let len = seq.length();
  let mut inststates = vec![0i16; len];
  let mark = |states: &mut Vec<i16>, idx: i32| -> Result<()> {
    match states.get_mut(idx.max(0) as usize) {
      Some(s) if idx >= 0 => {
        *s = 1;
        Ok(())
      }
      _ => Err(DecompError::index(format!("Index {} out of bounds for length {}", idx, len))),
    }
  };

  // exception blocks
  for handler in &seq.exception_table.handlers {
    mark(&mut inststates, handler.from)?;
    mark(&mut inststates, handler.handler)?;
    if (handler.to as usize) < len && handler.to >= 0 {
      mark(&mut inststates, handler.to)?;
    }
  }

  for i in 0..len {
    let instr = seq.get_instr(i)?;
    match instr.group {
      GROUP_JUMP => {
        mark(&mut inststates, instr.destination()?)?;
        if i + 1 < len {
          mark(&mut inststates, (i + 1) as i32)?;
        }
      }
      GROUP_RETURN => {
        if i + 1 < len {
          mark(&mut inststates, (i + 1) as i32)?;
        }
      }
      GROUP_SWITCH => {
        if let InstrKind::Switch(s) = &instr.kind {
          for d in s.destinations.iter().rev() {
            mark(&mut inststates, *d)?;
          }
          mark(&mut inststates, s.default_destination)?;
        }
        if i + 1 < len {
          mark(&mut inststates, (i + 1) as i32)?;
        }
      }
      _ => {}
    }
  }

  // first instruction
  mark(&mut inststates, 0)?;
  Ok(inststates)
}

/// `removeJsrInstructions`
fn remove_jsr_instructions(a: &mut Arena, pool: &ConstantPool, block: BlockId, data: DataPoint) -> Result<()> {
  // explicit work list instead of recursion to avoid deep native stacks
  let mut work: Vec<(BlockId, DataPoint)> = vec![(block, data)];
  while let Some((block, mut data)) = work.pop() {
    if a.block(block)?.mark == 1 {
      continue;
    }
    let mut i = 0usize;
    loop {
      let len = a.block(block)?.seq.length();
      if i >= len {
        break;
      }
      let instr = a.block(block)?.seq.get_instr(i)?.clone();
      let mut var: Option<VarType> = None;
      if instr.opcode == OPC_ASTORE || instr.opcode == OPC_POP {
        var = Some(data.stack.get_by_offset(-1)?.clone());
      }
      interpreter::step_types(&mut data, &instr, pool)?;

      let remove = match instr.opcode {
        OPC_JSR | OPC_RET => true,
        OPC_ASTORE | OPC_POP => var.map(|v| v.type_ == CodeType::Address).unwrap_or(false),
        _ => false,
      };
      if remove {
        a.block_mut(block)?.seq.remove_instruction(i)?;
      } else {
        i += 1;
      }
    }

    a.block_mut(block)?.mark = 1;

    // Successors are visited in list order (depth first, like the recursive Java code).
    let succs = a.block(block)?.succs.clone();
    let succ_ex = a.block(block)?.succ_exceptions.clone();
    let mut pending: Vec<(BlockId, DataPoint)> = Vec::new();
    for suc in succs {
      pending.push((suc, data.copy()));
    }
    for suc in succ_ex {
      let mut point = DataPoint::new();
      point.local_variables = data.local_variables.clone();
      point.stack.push(VarType::new(CodeType::Object, 0, Some("java/lang/Object")));
      pending.push((suc, point));
    }
    // push in reverse so that the first successor is processed first
    for p in pending.into_iter().rev() {
      work.push(p);
    }
  }
  Ok(())
}
