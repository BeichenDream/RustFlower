//! Port of `BasicBlock`. Blocks live in the [`Arena`]; edge manipulation is done through
//! free functions that update both endpoints.

use crate::code::instruction::{Instruction, InstructionSequence};
use crate::error::Result;
use crate::ir::{Arena, BlockId};

#[derive(Debug, Clone, Default)]
pub struct BasicBlock {
  pub id: i32,
  pub mark: i32,
  pub seq: InstructionSequence,
  // one pointer each: most blocks have few (exception) neighbours
  pub preds: thin_vec::ThinVec<BlockId>,
  pub succs: thin_vec::ThinVec<BlockId>,
  pub instr_old_offsets: Vec<i32>,
  pub pred_exceptions: thin_vec::ThinVec<BlockId>,
  pub succ_exceptions: thin_vec::ThinVec<BlockId>,
}

impl BasicBlock {
  pub fn new(id: i32) -> Self {
    BasicBlock { id, ..Default::default() }
  }

  pub fn get_last_instruction(&self) -> Option<&Instruction> {
    self.seq.last()
  }

  pub fn get_old_offset(&self, index: usize) -> i32 {
    self.instr_old_offsets.get(index).copied().unwrap_or(-1)
  }

  pub fn size(&self) -> usize {
    self.seq.length()
  }

  /// Keeps of the instructions the first and the last one, and of the original offsets the offset
  /// of the first instruction, of the last one and, when there are more offsets than
  /// instructions (of deleted instructions), the last offset: what the writer reads of a block
  /// (the first and the last instruction, the offsets at 0 and at `size() - 1`, the start and the
  /// end, whether instructions were deleted and the last offset stay the same).
  pub fn keep_ends(&mut self) {
    let n = self.seq.length();
    if n < 3 {
      return;
    }
    let old = &self.instr_old_offsets;
    let mut offsets = Vec::with_capacity(3);
    if let Some(first) = old.first() {
      offsets.push(*first);
    }
    if old.len() >= n {
      if let Some(last_instr) = old.get(n - 1) {
        offsets.push(*last_instr);
      }
    }
    if old.len() > n {
      if let Some(last) = old.last() {
        offsets.push(*last);
      }
    }
    let mut seq = InstructionSequence::new();
    if let (Some(first), Some(last)) = (self.seq.instructions().first().cloned(), self.seq.last().cloned()) {
      seq.add_instruction(first);
      seq.add_instruction(last);
    }
    self.seq = seq;
    self.instr_old_offsets = offsets;
  }

  pub fn get_start_instruction(&self) -> i32 {
    if self.seq.is_empty() {
      return 0;
    }
    self.instr_old_offsets.first().copied().unwrap_or(0)
  }

  pub fn get_end_instruction(&self) -> i32 {
    if self.seq.is_empty() {
      return 0;
    }
    let end = self.seq.last().map(|i| i.length).unwrap_or(0);
    end + self.instr_old_offsets.get(self.size().saturating_sub(1)).copied().unwrap_or(0)
  }
}

fn remove_all(list: &mut thin_vec::ThinVec<BlockId>, b: BlockId) {
  list.retain(|x| *x != b);
}

pub fn add_predecessor(a: &mut Arena, block: BlockId, pred: BlockId) -> Result<()> {
  a.block_mut(block)?.preds.push(pred);
  Ok(())
}

pub fn remove_predecessor(a: &mut Arena, block: BlockId, pred: BlockId) -> Result<()> {
  remove_all(&mut a.block_mut(block)?.preds, pred);
  Ok(())
}

pub fn add_successor(a: &mut Arena, block: BlockId, succ: BlockId) -> Result<()> {
  a.block_mut(block)?.succs.push(succ);
  add_predecessor(a, succ, block)
}

pub fn remove_successor(a: &mut Arena, block: BlockId, succ: BlockId) -> Result<()> {
  remove_all(&mut a.block_mut(block)?.succs, succ);
  remove_predecessor(a, succ, block)
}

/// `replaceSuccessor`: blocks are compared by their numeric id, like in Java.
pub fn replace_successor(a: &mut Arena, block: BlockId, old_block: BlockId, new_block: BlockId) -> Result<()> {
  if old_block == new_block {
    return Ok(());
  }
  let old_id = a.block(old_block)?.id;
  let succs = a.block(block)?.succs.clone();
  for (i, s) in succs.iter().enumerate() {
    if a.block(*s)?.id == old_id {
      if let Some(slot) = a.block_mut(block)?.succs.get_mut(i) {
        *slot = new_block;
      }
      remove_predecessor(a, old_block, block)?;
      add_predecessor(a, new_block, block)?;
    }
  }
  let succ_ex = a.block(block)?.succ_exceptions.clone();
  for (i, s) in succ_ex.iter().enumerate() {
    if a.block(*s)?.id == old_id {
      if let Some(slot) = a.block_mut(block)?.succ_exceptions.get_mut(i) {
        *slot = new_block;
      }
      remove_predecessor_exception(a, old_block, block)?;
      add_predecessor_exception(a, new_block, block)?;
    }
  }
  Ok(())
}

pub fn add_predecessor_exception(a: &mut Arena, block: BlockId, pred: BlockId) -> Result<()> {
  a.block_mut(block)?.pred_exceptions.push(pred);
  Ok(())
}

pub fn remove_predecessor_exception(a: &mut Arena, block: BlockId, pred: BlockId) -> Result<()> {
  remove_all(&mut a.block_mut(block)?.pred_exceptions, pred);
  Ok(())
}

pub fn add_successor_exception(a: &mut Arena, block: BlockId, handler: BlockId) -> Result<()> {
  if !a.block(block)?.succ_exceptions.contains(&handler) {
    a.block_mut(block)?.succ_exceptions.push(handler);
    add_predecessor_exception(a, handler, block)?;
  }
  Ok(())
}

pub fn remove_successor_exception(a: &mut Arena, block: BlockId, handler: BlockId) -> Result<()> {
  remove_all(&mut a.block_mut(block)?.succ_exceptions, handler);
  remove_predecessor_exception(a, handler, block)
}

/// `isSuccessor(block)` (compares numeric ids).
pub fn is_successor(a: &Arena, block: BlockId, other: BlockId) -> Result<bool> {
  let other_id = a.block(other)?.id;
  for s in &a.block(block)?.succs {
    if a.block(*s)?.id == other_id {
      return Ok(true);
    }
  }
  Ok(false)
}

/// `cloneBlock(id)`: copies instructions and offsets (no edges).
pub fn clone_block(a: &mut Arena, block: BlockId, id: i32) -> Result<BlockId> {
  let src = a.block(block)?;
  let mut nb = BasicBlock::new(id);
  nb.seq = src.seq.clone();
  nb.instr_old_offsets = src.instr_old_offsets.clone();
  Ok(a.add_block(nb))
}

/// `getPredecessors()`: regular predecessors followed by exception predecessors.
pub fn get_predecessors(a: &Arena, block: BlockId) -> Result<Vec<BlockId>> {
  let b = a.block(block)?;
  let mut lst = Vec::with_capacity(b.preds.len() + b.pred_exceptions.len());
  lst.extend(b.preds.iter().copied());
  lst.extend(b.pred_exceptions.iter().copied());
  Ok(lst)
}
