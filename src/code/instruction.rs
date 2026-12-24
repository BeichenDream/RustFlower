//! Ports of `Instruction`, `JumpInstruction`, `SwitchInstruction`, `InstructionSequence`,
//! `FullInstructionSequence`, `ExceptionHandler` and `ExceptionTable`.

use foldhash::HashMap;
use smallvec::SmallVec;
use std::fmt;

use crate::code::bytecode_version::BytecodeVersion;
use crate::code::code_constants::*;
use crate::error::{DecompError, Result};
use crate::util::java_fmt::int_to_hex;
use crate::util::text_util;

/// The operands of an instruction: all but the switch instructions have at most two, they are
/// stored inline.
pub type Operands = SmallVec<[i32; 2]>;

/// `SwitchInstruction`: indices of destinations, case values and default destination.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwitchTargets {
  pub destinations: Vec<i32>,
  pub values: Vec<i32>,
  pub default_destination: i32,
}

/// Extra data of jump and switch instructions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstrKind {
  Plain,
  /// `JumpInstruction`: index of the destination instruction.
  Jump { destination: i32 },
  Switch(Box<SwitchTargets>),
}

/// Identity of instruction objects: copies made with `Clone` are "the same" instruction
/// (as with the shared objects of the Java implementation), [`Instruction::java_clone`]
/// creates a new one.
fn next_uid() -> u32 {
  thread_local! {
    static NEXT: std::cell::Cell<u32> = const { std::cell::Cell::new(1) };
  }
  NEXT.with(|n| {
    let v = n.get();
    n.set(v.wrapping_add(1));
    v
  })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instruction {
  /// identity of the instruction object
  pub uid: u32,
  pub opcode: i32,
  pub group: i32,
  pub wide: bool,
  pub bytecode_version: BytecodeVersion,
  pub start_offset: i32,
  pub length: i32,
  operands: Operands,
  pub kind: InstrKind,
}

impl Instruction {
  /// `Instruction.create`
  pub fn create(
    opcode: i32,
    wide: bool,
    group: i32,
    bytecode_version: BytecodeVersion,
    operands: Operands,
    start_offset: i32,
    length: i32,
  ) -> Instruction {
    let kind = if (OPC_IFEQ..=OPC_IF_ACMPNE).contains(&opcode)
      || opcode == OPC_IFNULL
      || opcode == OPC_IFNONNULL
      || opcode == OPC_JSR
      || opcode == OPC_JSR_W
      || opcode == OPC_GOTO
      || opcode == OPC_GOTO_W
    {
      InstrKind::Jump { destination: 0 }
    } else if opcode == OPC_TABLESWITCH || opcode == OPC_LOOKUPSWITCH {
      InstrKind::Switch(Box::default())
    } else {
      InstrKind::Plain
    };
    Instruction { uid: next_uid(), opcode, group, wide, bytecode_version, start_offset, length, operands, kind }
  }

  /// `Instruction.clone()`: an equal instruction with a new identity.
  pub fn java_clone(&self) -> Instruction {
    let mut c = self.clone();
    c.uid = next_uid();
    c
  }

  /// `Instruction.equals(i1, i2)`: same opcode, wideness and operand count.
  pub fn similar(i1: &Instruction, i2: &Instruction) -> bool {
    i1.opcode == i2.opcode && i1.wide == i2.wide && i1.operands_count() == i2.operands_count()
  }

  pub fn operands_count(&self) -> usize {
    self.operands.len()
  }

  pub fn operand(&self, index: usize) -> Result<i32> {
    self.operands.get(index).copied().ok_or_else(|| {
      DecompError::index(format!("operand {} out of bounds for instruction {}", index, self))
    })
  }

  pub fn operands(&self) -> &[i32] {
    &self.operands
  }

  pub fn is_jump(&self) -> bool {
    matches!(self.kind, InstrKind::Jump { .. })
  }

  pub fn is_switch(&self) -> bool {
    matches!(self.kind, InstrKind::Switch(_))
  }

  /// Destination index of a jump instruction.
  pub fn destination(&self) -> Result<i32> {
    match &self.kind {
      InstrKind::Jump { destination } => Ok(*destination),
      _ => Err(DecompError::class_cast(format!("{} is not a jump instruction", self))),
    }
  }

  pub fn set_destination(&mut self, dest: i32) -> Result<()> {
    match &mut self.kind {
      InstrKind::Jump { destination } => {
        *destination = dest;
        Ok(())
      }
      _ => Err(DecompError::class_cast(format!("{} is not a jump instruction", self))),
    }
  }

  pub fn switch_destinations(&self) -> Result<&[i32]> {
    match &self.kind {
      InstrKind::Switch(s) => Ok(&s.destinations),
      _ => Err(DecompError::class_cast(format!("{} is not a switch instruction", self))),
    }
  }

  pub fn switch_values(&self) -> Result<&[i32]> {
    match &self.kind {
      InstrKind::Switch(s) => Ok(&s.values),
      _ => Err(DecompError::class_cast(format!("{} is not a switch instruction", self))),
    }
  }

  pub fn switch_default_destination(&self) -> Result<i32> {
    match &self.kind {
      InstrKind::Switch(s) => Ok(s.default_destination),
      _ => Err(DecompError::class_cast(format!("{} is not a switch instruction", self))),
    }
  }

  /// `initInstruction`: resolves relative jump targets to instruction indices.
  pub fn init_instruction(&mut self, offset_to_index: &HashMap<i32, i32>) -> Result<()> {
    let start = self.start_offset;
    let lookup = |rel: i32| -> i32 { offset_to_index.get(&start.wrapping_add(rel)).copied().unwrap_or(-1) };
    match &mut self.kind {
      InstrKind::Plain => Ok(()),
      InstrKind::Jump { destination } => {
        let rel = self.operands.first().copied().ok_or_else(|| DecompError::index("jump without operand"))?;
        *destination = lookup(rel);
        Ok(())
      }
      InstrKind::Switch(s) => {
        let SwitchTargets { destinations, values, default_destination } = &mut **s;
        let ops = &self.operands;
        let first = ops.first().copied().ok_or_else(|| DecompError::index("switch without operands"))?;
        *default_destination = lookup(first);
        let prefix: usize = if self.opcode == OPC_TABLESWITCH { 3 } else { 2 };
        let mut len = ops.len().saturating_sub(prefix);
        let mut low = 0i32;
        if self.opcode == OPC_LOOKUPSWITCH {
          len /= 2;
        } else {
          low = ops.get(1).copied().unwrap_or(0);
        }
        destinations.clear();
        values.clear();
        let mut k = 0usize;
        for _ in 0..len {
          if self.opcode == OPC_LOOKUPSWITCH {
            values.push(ops.get(prefix + k).copied().unwrap_or(0));
            k += 1;
          } else {
            values.push(low.wrapping_add(k as i32));
          }
          destinations.push(lookup(ops.get(prefix + k).copied().unwrap_or(0)));
          k += 1;
        }
        Ok(())
      }
    }
  }

  pub fn can_fall_through(&self) -> bool {
    let op = self.opcode;
    op != OPC_GOTO
      && op != OPC_GOTO_W
      && op != OPC_RET
      && !(OPC_IRETURN..=OPC_RETURN).contains(&op)
      && op != OPC_ATHROW
      && op != OPC_JSR
      && op != OPC_TABLESWITCH
      && op != OPC_LOOKUPSWITCH
  }
}

impl fmt::Display for Instruction {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    if self.wide {
      write!(f, "@wide ")?;
    }
    write!(f, "@{}", text_util::get_instruction_name(self.opcode))?;
    for &op in &self.operands {
      if op < 0 {
        write!(f, " -{}", int_to_hex(op.wrapping_neg()))?;
      } else {
        write!(f, " {}", int_to_hex(op))?;
      }
    }
    Ok(())
  }
}

/// `ExceptionHandler` record: instruction indices of the protected range and handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionHandler {
  pub from: i32,
  pub to: i32,
  pub handler: i32,
  pub exception_class: Option<String>,
}

/// `ExceptionTable`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExceptionTable {
  pub handlers: Vec<ExceptionHandler>,
}

/// `InstructionSequence`: a mutable list of instructions belonging to a basic block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstructionSequence {
  instructions: Vec<Instruction>,
}

impl InstructionSequence {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn from_vec(instructions: Vec<Instruction>) -> Self {
    InstructionSequence { instructions }
  }

  pub fn clear(&mut self) {
    self.instructions.clear();
  }

  pub fn add_instruction(&mut self, inst: Instruction) {
    self.instructions.push(inst);
  }

  pub fn insert_instruction(&mut self, index: usize, inst: Instruction) -> Result<()> {
    if index > self.instructions.len() {
      // `ArrayList.add(index, element)`
      return Err(DecompError::index(format!("Index: {}, Size: {}", index, self.instructions.len())));
    }
    self.instructions.insert(index, inst);
    Ok(())
  }

  pub fn add_sequence(&mut self, seq: &InstructionSequence) {
    self.instructions.extend(seq.instructions.iter().cloned());
  }

  pub fn remove_instruction(&mut self, index: usize) -> Result<Instruction> {
    if index >= self.instructions.len() {
      return Err(DecompError::list_index(index as i64, self.instructions.len()));
    }
    Ok(self.instructions.remove(index))
  }

  pub fn remove_last(&mut self) {
    self.instructions.pop();
  }

  pub fn get_instr(&self, index: usize) -> Result<&Instruction> {
    self.instructions.get(index).ok_or_else(|| DecompError::list_index(index as i64, self.instructions.len()))
  }

  pub fn get_instr_mut(&mut self, index: usize) -> Result<&mut Instruction> {
    let len = self.instructions.len();
    self.instructions.get_mut(index).ok_or_else(|| DecompError::list_index(index as i64, len))
  }

  pub fn get_last_instr(&self) -> Result<&Instruction> {
    // `instructions.get(instructions.size() - 1)`
    self.instructions.last().ok_or_else(|| DecompError::list_index(-1, 0))
  }

  pub fn last(&self) -> Option<&Instruction> {
    self.instructions.last()
  }

  pub fn length(&self) -> usize {
    self.instructions.len()
  }

  pub fn is_empty(&self) -> bool {
    self.instructions.is_empty()
  }

  pub fn iter(&self) -> std::slice::Iter<'_, Instruction> {
    self.instructions.iter()
  }

  pub fn instructions(&self) -> &[Instruction] {
    &self.instructions
  }

  pub fn to_string_indent(&self, indent: i32, line_separator: &str) -> String {
    let mut buf = String::new();
    for instr in &self.instructions {
      buf.push_str(&text_util::get_indent_string(indent));
      buf.push_str(&instr.start_offset.to_string());
      buf.push_str(": ");
      buf.push_str(&instr.to_string());
      buf.push_str(line_separator);
    }
    buf
  }
}

/// `FullInstructionSequence`: the whole parsed code of a method.
#[derive(Debug, Clone, Default)]
pub struct FullInstructionSequence {
  pub instructions: Vec<Instruction>,
  pub offset_to_index: HashMap<i32, i32>,
  pub exception_table: ExceptionTable,
}

impl FullInstructionSequence {
  pub fn get_instr(&self, index: usize) -> Result<&Instruction> {
    self.instructions.get(index).ok_or_else(|| DecompError::list_index(index as i64, self.instructions.len()))
  }

  pub fn length(&self) -> usize {
    self.instructions.len()
  }

  pub fn is_empty(&self) -> bool {
    self.instructions.is_empty()
  }

  pub fn get_index_by_rel_offset(&self, instruction: &Instruction, offset: i32) -> i32 {
    let absolute = instruction.start_offset.wrapping_add(offset);
    self.offset_to_index.get(&absolute).copied().unwrap_or(-1)
  }

  pub fn get_last(&self) -> Result<&Instruction> {
    // `instructions.get(instructions.size() - 1)`
    self.instructions.last().ok_or_else(|| DecompError::list_index(-1, 0))
  }

  pub fn iter(&self) -> std::slice::Iter<'_, Instruction> {
    self.instructions.iter()
  }
}
