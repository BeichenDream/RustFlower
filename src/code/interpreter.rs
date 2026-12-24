//! Ports of `InstructionImpact` (stack effect simulation) and `DataPoint`.

use crate::code::code_constants::*;
use crate::code::instruction::Instruction;
use crate::error::{DecompError, Result};
use crate::structs::consts::{ConstantPool, PooledConstant};
use crate::structs::gen::descriptor::{FieldDescriptor, MethodDescriptor};
use crate::structs::gen::var_type::{CodeType, VarType};
use crate::structs::struct_class::{StructClass, StructMethod};
use crate::util::list_stack::ListStack;

/// `DataPoint`: types of local variables and of the operand stack at an instruction.
#[derive(Debug, Clone, Default)]
pub struct DataPoint {
  pub local_variables: Vec<VarType>,
  pub stack: ListStack<VarType>,
}

impl DataPoint {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn set_variable(&mut self, index: usize, value: VarType) {
    while self.local_variables.len() <= index {
      self.local_variables.push(VarType::of(CodeType::NotInitialized));
    }
    if let Some(slot) = self.local_variables.get_mut(index) {
      *slot = value;
    }
  }

  pub fn get_variable(&self, index: usize) -> VarType {
    match self.local_variables.get(index) {
      Some(v) => v.clone(),
      None => VarType::of(CodeType::NotInitialized),
    }
  }

  pub fn copy(&self) -> DataPoint {
    self.clone()
  }

  /// `DataPoint.getInitialDataPoint(cl, mt)`
  pub fn get_initial_data_point(cl: &StructClass, mt: &StructMethod) -> Result<DataPoint> {
    let mut point = DataPoint::new();
    let md = MethodDescriptor::parse(&mt.descriptor)?;
    let mut k = 0usize;
    if !mt.has_modifier(ACC_STATIC) {
      point.set_variable(k, VarType::new(CodeType::Object, 0, Some(&cl.qualified_name)));
      k += 1;
    }
    for var in md.params.iter() {
      point.set_variable(k, var.clone());
      k += 1;
      if var.stack_size == 2 {
        point.set_variable(k, VarType::of(CodeType::Group2Empty));
        k += 1;
      }
    }
    Ok(point)
  }
}

const STACK_IMPACT: [Option<(&[CodeType], &[CodeType])>; 202] = [
    Some((&[], &[])), // 0
    None, // 1
    None, // 2
    None, // 3
    None, // 4
    None, // 5
    None, // 6
    None, // 7
    None, // 8
    Some((&[], &[CodeType::Long])), // 9
    Some((&[], &[CodeType::Long])), // 10
    Some((&[], &[CodeType::Float])), // 11
    Some((&[], &[CodeType::Float])), // 12
    Some((&[], &[CodeType::Float])), // 13
    Some((&[], &[CodeType::Double])), // 14
    Some((&[], &[CodeType::Double])), // 15
    Some((&[], &[CodeType::Int])), // 16
    Some((&[], &[CodeType::Int])), // 17
    None, // 18
    None, // 19
    None, // 20
    Some((&[], &[CodeType::Int])), // 21
    Some((&[], &[CodeType::Long])), // 22
    Some((&[], &[CodeType::Float])), // 23
    Some((&[], &[CodeType::Double])), // 24
    None, // 25
    None, // 26
    None, // 27
    None, // 28
    None, // 29
    None, // 30
    None, // 31
    None, // 32
    None, // 33
    None, // 34
    None, // 35
    None, // 36
    None, // 37
    None, // 38
    None, // 39
    None, // 40
    None, // 41
    None, // 42
    None, // 43
    None, // 44
    None, // 45
    Some((&[CodeType::Object, CodeType::Int], &[CodeType::Int])), // 46
    Some((&[CodeType::Object, CodeType::Int], &[CodeType::Long])), // 47
    Some((&[CodeType::Object, CodeType::Int], &[CodeType::Float])), // 48
    Some((&[CodeType::Object, CodeType::Int], &[CodeType::Double])), // 49
    None, // 50
    Some((&[CodeType::Object, CodeType::Int], &[CodeType::Int])), // 51
    Some((&[CodeType::Object, CodeType::Int], &[CodeType::Int])), // 52
    Some((&[CodeType::Object, CodeType::Int], &[CodeType::Int])), // 53
    Some((&[CodeType::Int], &[])), // 54
    Some((&[CodeType::Long], &[])), // 55
    Some((&[CodeType::Float], &[])), // 56
    Some((&[CodeType::Double], &[])), // 57
    None, // 58
    None, // 59
    None, // 60
    None, // 61
    None, // 62
    None, // 63
    None, // 64
    None, // 65
    None, // 66
    None, // 67
    None, // 68
    None, // 69
    None, // 70
    None, // 71
    None, // 72
    None, // 73
    None, // 74
    None, // 75
    None, // 76
    None, // 77
    None, // 78
    Some((&[CodeType::Object, CodeType::Int, CodeType::Int], &[])), // 79
    Some((&[CodeType::Object, CodeType::Int, CodeType::Long], &[])), // 80
    Some((&[CodeType::Object, CodeType::Int, CodeType::Float], &[])), // 81
    Some((&[CodeType::Object, CodeType::Int, CodeType::Double], &[])), // 82
    Some((&[CodeType::Object, CodeType::Int, CodeType::Object], &[])), // 83
    Some((&[CodeType::Object, CodeType::Int, CodeType::Int], &[])), // 84
    Some((&[CodeType::Object, CodeType::Int, CodeType::Int], &[])), // 85
    Some((&[CodeType::Object, CodeType::Int, CodeType::Int], &[])), // 86
    Some((&[CodeType::Any], &[])), // 87
    Some((&[CodeType::Any, CodeType::Any], &[])), // 88
    None, // 89
    None, // 90
    None, // 91
    None, // 92
    None, // 93
    None, // 94
    None, // 95
    Some((&[CodeType::Int, CodeType::Int], &[CodeType::Int])), // 96
    Some((&[CodeType::Long, CodeType::Long], &[CodeType::Long])), // 97
    Some((&[CodeType::Float, CodeType::Float], &[CodeType::Float])), // 98
    Some((&[CodeType::Double, CodeType::Double], &[CodeType::Double])), // 99
    Some((&[CodeType::Int, CodeType::Int], &[CodeType::Int])), // 100
    Some((&[CodeType::Long, CodeType::Long], &[CodeType::Long])), // 101
    Some((&[CodeType::Float, CodeType::Float], &[CodeType::Float])), // 102
    Some((&[CodeType::Double, CodeType::Double], &[CodeType::Double])), // 103
    Some((&[CodeType::Int, CodeType::Int], &[CodeType::Int])), // 104
    Some((&[CodeType::Long, CodeType::Long], &[CodeType::Long])), // 105
    Some((&[CodeType::Float, CodeType::Float], &[CodeType::Float])), // 106
    Some((&[CodeType::Double, CodeType::Double], &[CodeType::Double])), // 107
    Some((&[CodeType::Int, CodeType::Int], &[CodeType::Int])), // 108
    Some((&[CodeType::Long, CodeType::Long], &[CodeType::Long])), // 109
    Some((&[CodeType::Float, CodeType::Float], &[CodeType::Float])), // 110
    Some((&[CodeType::Double, CodeType::Double], &[CodeType::Double])), // 111
    Some((&[CodeType::Int, CodeType::Int], &[CodeType::Int])), // 112
    Some((&[CodeType::Long, CodeType::Long], &[CodeType::Long])), // 113
    Some((&[CodeType::Float, CodeType::Float], &[CodeType::Float])), // 114
    Some((&[CodeType::Double, CodeType::Double], &[CodeType::Double])), // 115
    Some((&[CodeType::Int], &[CodeType::Int])), // 116
    Some((&[CodeType::Long], &[CodeType::Long])), // 117
    Some((&[CodeType::Float], &[CodeType::Float])), // 118
    Some((&[CodeType::Double], &[CodeType::Double])), // 119
    Some((&[CodeType::Int, CodeType::Int], &[CodeType::Int])), // 120
    Some((&[CodeType::Long, CodeType::Int], &[CodeType::Long])), // 121
    Some((&[CodeType::Int, CodeType::Int], &[CodeType::Int])), // 122
    Some((&[CodeType::Long, CodeType::Int], &[CodeType::Long])), // 123
    Some((&[CodeType::Int, CodeType::Int], &[CodeType::Int])), // 124
    Some((&[CodeType::Long, CodeType::Int], &[CodeType::Long])), // 125
    Some((&[CodeType::Int, CodeType::Int], &[CodeType::Int])), // 126
    Some((&[CodeType::Long, CodeType::Long], &[CodeType::Long])), // 127
    Some((&[CodeType::Int, CodeType::Int], &[CodeType::Int])), // 128
    Some((&[CodeType::Long, CodeType::Long], &[CodeType::Long])), // 129
    Some((&[CodeType::Int, CodeType::Int], &[CodeType::Int])), // 130
    Some((&[CodeType::Long, CodeType::Long], &[CodeType::Long])), // 131
    Some((&[], &[])), // 132
    Some((&[CodeType::Int], &[CodeType::Long])), // 133
    Some((&[CodeType::Int], &[CodeType::Float])), // 134
    Some((&[CodeType::Int], &[CodeType::Double])), // 135
    Some((&[CodeType::Long], &[CodeType::Int])), // 136
    Some((&[CodeType::Long], &[CodeType::Float])), // 137
    Some((&[CodeType::Long], &[CodeType::Double])), // 138
    Some((&[CodeType::Float], &[CodeType::Int])), // 139
    Some((&[CodeType::Float], &[CodeType::Long])), // 140
    Some((&[CodeType::Float], &[CodeType::Double])), // 141
    Some((&[CodeType::Double], &[CodeType::Int])), // 142
    Some((&[CodeType::Double], &[CodeType::Long])), // 143
    Some((&[CodeType::Double], &[CodeType::Float])), // 144
    Some((&[CodeType::Int], &[CodeType::Int])), // 145
    Some((&[CodeType::Int], &[CodeType::Int])), // 146
    Some((&[CodeType::Int], &[CodeType::Int])), // 147
    Some((&[CodeType::Long, CodeType::Long], &[CodeType::Int])), // 148
    Some((&[CodeType::Float, CodeType::Float], &[CodeType::Int])), // 149
    Some((&[CodeType::Float, CodeType::Float], &[CodeType::Int])), // 150
    Some((&[CodeType::Double, CodeType::Double], &[CodeType::Int])), // 151
    Some((&[CodeType::Double, CodeType::Double], &[CodeType::Int])), // 152
    Some((&[CodeType::Int], &[])), // 153
    Some((&[CodeType::Int], &[])), // 154
    Some((&[CodeType::Int], &[])), // 155
    Some((&[CodeType::Int], &[])), // 156
    Some((&[CodeType::Int], &[])), // 157
    Some((&[CodeType::Int], &[])), // 158
    Some((&[CodeType::Int, CodeType::Int], &[])), // 159
    Some((&[CodeType::Int, CodeType::Int], &[])), // 160
    Some((&[CodeType::Int, CodeType::Int], &[])), // 161
    Some((&[CodeType::Int, CodeType::Int], &[])), // 162
    Some((&[CodeType::Int, CodeType::Int], &[])), // 163
    Some((&[CodeType::Int, CodeType::Int], &[])), // 164
    Some((&[CodeType::Object, CodeType::Object], &[])), // 165
    Some((&[CodeType::Object, CodeType::Object], &[])), // 166
    Some((&[], &[])), // 167
    Some((&[], &[CodeType::Address])), // 168
    Some((&[], &[])), // 169
    Some((&[CodeType::Int], &[])), // 170
    Some((&[CodeType::Int], &[])), // 171
    Some((&[CodeType::Int], &[])), // 172
    Some((&[CodeType::Long], &[])), // 173
    Some((&[CodeType::Float], &[])), // 174
    Some((&[CodeType::Double], &[])), // 175
    Some((&[CodeType::Object], &[])), // 176
    Some((&[], &[])), // 177
    None, // 178
    None, // 179
    None, // 180
    None, // 181
    None, // 182
    None, // 183
    None, // 184
    None, // 185
    None, // 186
    None, // 187
    None, // 188
    None, // 189
    Some((&[CodeType::Object], &[CodeType::Int])), // 190
    None, // 191
    None, // 192
    None, // 193
    Some((&[CodeType::Object], &[])), // 194
    Some((&[CodeType::Object], &[])), // 195
    None, // 196
    None, // 197
    Some((&[CodeType::Object], &[])), // 198
    Some((&[CodeType::Object], &[])), // 199
    Some((&[], &[])), // 200
    Some((&[], &[CodeType::Address])), // 201
];

const ARR_TYPE: [CodeType; 8] = [
  CodeType::Boolean,
  CodeType::Char,
  CodeType::Float,
  CodeType::Double,
  CodeType::Byte,
  CodeType::Short,
  CodeType::Int,
  CodeType::Long,
];

fn push_type(stack: &mut ListStack<VarType>, t: VarType) {
  let wide = t.stack_size == 2;
  stack.push(t);
  if wide {
    stack.push(VarType::of(CodeType::Group2Empty));
  }
}

/// `InstructionImpact.stepTypes(data, instr, pool)`
pub fn step_types(data: &mut DataPoint, instr: &Instruction, pool: &ConstantPool) -> Result<()> {
  let entry = STACK_IMPACT.get(instr.opcode.max(0) as usize).copied().flatten();
  match entry {
    Some((read, write)) => {
      // simple types only
      let mut depth = 0usize;
      for t in read {
        depth += 1;
        if *t == CodeType::Long || *t == CodeType::Double {
          depth += 1;
        }
      }
      data.stack.remove_multiple(depth)?;
      for t in write {
        data.stack.push(VarType::of(*t));
        if *t == CodeType::Long || *t == CodeType::Double {
          data.stack.push(VarType::of(CodeType::Group2Empty));
        }
      }
      Ok(())
    }
    None => process_special_instructions(data, instr, pool),
  }
}

fn process_special_instructions(data: &mut DataPoint, instr: &Instruction, pool: &ConstantPool) -> Result<()> {
  match instr.opcode {
    OPC_ACONST_NULL => data.stack.push(VarType::new(CodeType::Null, 0, None)),
    OPC_LDC | OPC_LDC_W | OPC_LDC2_W => {
      let constant = pool.get_constant(instr.operand(0)?)?;
      let stack = &mut data.stack;
      match constant.type_() {
        CONSTANT_INTEGER => stack.push(VarType::of(CodeType::Int)),
        CONSTANT_FLOAT => stack.push(VarType::of(CodeType::Float)),
        CONSTANT_LONG => {
          stack.push(VarType::of(CodeType::Long));
          stack.push(VarType::of(CodeType::Group2Empty));
        }
        CONSTANT_DOUBLE => {
          stack.push(VarType::of(CodeType::Double));
          stack.push(VarType::of(CodeType::Group2Empty));
        }
        CONSTANT_STRING => stack.push(VarType::new(CodeType::Object, 0, Some("java/lang/String"))),
        CONSTANT_CLASS => stack.push(VarType::new(CodeType::Object, 0, Some("java/lang/Class"))),
        CONSTANT_METHOD_HANDLE => {
          if let PooledConstant::Link(l) = constant {
            stack.push(VarType::from_signature(&l.descriptor)?);
          }
        }
        CONSTANT_DYNAMIC => {
          let ck = pool.get_link_constant(instr.operand(0)?)?;
          let fd = FieldDescriptor::parse(&ck.descriptor)?;
          if fd.type_.type_ != CodeType::Void {
            push_type(stack, fd.type_);
          }
        }
        CONSTANT_METHOD_TYPE => stack.push(VarType::new(CodeType::Object, 0, Some("java/lang/invoke/MethodType"))),
        other => return Err(DecompError::illegal_state(format!("Unhandled constant type: {}", other))),
      }
    }
    OPC_ALOAD => {
      let var1 = data.get_variable(instr.operand(0)?.max(0) as usize);
      data.stack.push(var1);
    }
    OPC_AALOAD => {
      let var1 = data.stack.pop_n(2)?.ok_or_else(|| DecompError::index("empty stack"))?;
      data.stack.push(VarType::new_shared(var1.type_, var1.array_dim - 1, var1.value.clone()));
    }
    OPC_ASTORE => {
      let v = data.stack.pop()?;
      data.set_variable(instr.operand(0)?.max(0) as usize, v);
    }
    OPC_DUP | OPC_DUP_X1 | OPC_DUP_X2 => {
      let depth1 = 88 - instr.opcode;
      let top = data.stack.get_by_offset(-1)?.clone();
      data.stack.insert_by_offset(depth1, top)?;
    }
    OPC_DUP2 | OPC_DUP2_X1 | OPC_DUP2_X2 => {
      let depth2 = 90 - instr.opcode;
      let a = data.stack.get_by_offset(-2)?.clone();
      data.stack.insert_by_offset(depth2, a)?;
      let b = data.stack.get_by_offset(-1)?.clone();
      data.stack.insert_by_offset(depth2, b)?;
    }
    OPC_SWAP => {
      let var1 = data.stack.pop()?;
      data.stack.insert_by_offset(-1, var1)?;
    }
    OPC_GETFIELD | OPC_GETSTATIC => {
      if instr.opcode == OPC_GETFIELD {
        data.stack.pop()?;
      }
      let ck = pool.get_link_constant(instr.operand(0)?)?;
      let var1 = VarType::from_signature(&ck.descriptor)?;
      push_type(&mut data.stack, var1);
    }
    OPC_PUTFIELD | OPC_PUTSTATIC => {
      if instr.opcode == OPC_PUTFIELD {
        data.stack.pop()?;
      }
      let ck = pool.get_link_constant(instr.operand(0)?)?;
      let var1 = VarType::from_signature(&ck.descriptor)?;
      data.stack.pop_n(var1.stack_size.max(0) as usize)?;
    }
    OPC_INVOKEVIRTUAL | OPC_INVOKESPECIAL | OPC_INVOKEINTERFACE | OPC_INVOKESTATIC | OPC_INVOKEDYNAMIC => {
      if instr.opcode == OPC_INVOKEVIRTUAL || instr.opcode == OPC_INVOKESPECIAL || instr.opcode == OPC_INVOKEINTERFACE {
        data.stack.pop()?;
      }
      if instr.opcode != OPC_INVOKEDYNAMIC || instr.bytecode_version.has_invoke_dynamic() {
        let ck = pool.get_link_constant(instr.operand(0)?)?;
        let md = MethodDescriptor::parse(&ck.descriptor)?;
        for p in md.params.iter() {
          data.stack.pop_n(p.stack_size.max(0) as usize)?;
        }
        if md.ret.type_ != CodeType::Void {
          push_type(&mut data.stack, md.ret.clone());
        }
      }
    }
    OPC_NEW => {
      let cn = pool.get_primitive_constant(instr.operand(0)?)?;
      data.stack.push(VarType::new(CodeType::Object, 0, Some(cn.get_string())));
    }
    OPC_NEWARRAY => {
      data.stack.pop()?;
      let idx = instr.operand(0)? - 4;
      let t = ARR_TYPE
        .get(idx.max(0) as usize)
        .copied()
        .ok_or_else(|| DecompError::index(format!("invalid newarray type {}", idx + 4)))?;
      data.stack.push(VarType::with_dim(t, 1).resize_array_dim(1));
    }
    OPC_ATHROW => {
      let var1 = data.stack.pop()?;
      data.stack.clear();
      data.stack.push(var1);
    }
    OPC_CHECKCAST | OPC_INSTANCEOF => {
      data.stack.pop()?;
      let cn = pool.get_primitive_constant(instr.operand(0)?)?;
      data.stack.push(VarType::new(CodeType::Object, 0, Some(cn.get_string())));
    }
    OPC_ANEWARRAY | OPC_MULTIANEWARRAY => {
      let dimensions = if instr.opcode == OPC_ANEWARRAY { 1 } else { instr.operand(1)? };
      data.stack.pop_n(dimensions.max(0) as usize)?;
      let cn = pool.get_primitive_constant(instr.operand(0)?)?;
      if cn.is_array {
        let var1 = VarType::new(CodeType::Object, 0, Some(cn.get_string()));
        let var1 = var1.resize_array_dim(var1.array_dim + dimensions);
        data.stack.push(var1);
      } else {
        data.stack.push(VarType::new(CodeType::Object, dimensions, Some(cn.get_string())));
      }
    }
    _ => {}
  }
  Ok(())
}
