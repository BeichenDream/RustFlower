//! Streaming decoder shared by instruction sequences and the reference index.

use crate::code::bytecode_version::BytecodeVersion;
use crate::code::code_constants::*;
use crate::code::instruction::Operands;
use crate::error::DecompError;
use crate::util::data_input::DataInput;

const OPR_ICONST: [i32; 7] = [-1, 0, 1, 2, 3, 4, 5];
const OPR_LOADSTORE: [i32; 20] = [0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3];
const OPCS_LOAD: [i32; 5] = [OPC_ILOAD, OPC_LLOAD, OPC_FLOAD, OPC_DLOAD, OPC_ALOAD];
const OPCS_STORE: [i32; 5] = [OPC_ISTORE, OPC_LSTORE, OPC_FSTORE, OPC_DSTORE, OPC_ASTORE];

pub(crate) struct DecodedInstruction {
  pub opcode: i32,
  pub wide: bool,
  pub group: i32,
  pub operands: Operands,
  pub offset: i32,
  pub length: i32,
}

/// Decodes instructions without retaining a sequence. Reference scans can skip switch payloads.
pub(crate) fn walk<const KEEP_SWITCH_CASES: bool, E: From<DecompError>>(
  input: &mut DataInput<'_>, length: i32, version: BytecodeVersion,
  mut visit: impl FnMut(DecodedInstruction) -> Result<(), E>,
) -> Result<(), E> {
  let mut i: i32 = 0;
  while i < length {
    let offset = i;
    let mut opcode = input.read_u8()? as i32;
    let mut group = GROUP_GENERAL;

    let wide = opcode == OPC_WIDE;
    if wide {
      i += 1;
      opcode = input.read_u8()? as i32;
    }

    let mut operands = Operands::new();

    if (OPC_ICONST_M1..=OPC_ICONST_5).contains(&opcode) {
      operands.push(OPR_ICONST.get((opcode - OPC_ICONST_M1) as usize).copied().unwrap_or(0));
      opcode = OPC_BIPUSH;
    } else if (OPC_ILOAD_0..=OPC_ALOAD_3).contains(&opcode) {
      let k = (opcode - OPC_ILOAD_0) as usize;
      operands.push(OPR_LOADSTORE.get(k).copied().unwrap_or(0));
      opcode = OPCS_LOAD.get(k / 4).copied().unwrap_or(OPC_ILOAD);
    } else if (OPC_ISTORE_0..=OPC_ASTORE_3).contains(&opcode) {
      let k = (opcode - OPC_ISTORE_0) as usize;
      operands.push(OPR_LOADSTORE.get(k).copied().unwrap_or(0));
      opcode = OPCS_STORE.get(k / 4).copied().unwrap_or(OPC_ISTORE);
    } else {
      match opcode {
        OPC_BIPUSH => {
          operands.push(input.read_i8()? as i32);
          i += 1;
        }
        OPC_LDC | OPC_NEWARRAY => {
          operands.push(input.read_u8()? as i32);
          i += 1;
        }
        OPC_SIPUSH | OPC_IFEQ | OPC_IFNE | OPC_IFLT | OPC_IFGE | OPC_IFGT | OPC_IFLE | OPC_IF_ICMPEQ | OPC_IF_ICMPNE
        | OPC_IF_ICMPLT | OPC_IF_ICMPGE | OPC_IF_ICMPGT | OPC_IF_ICMPLE | OPC_IF_ACMPEQ | OPC_IF_ACMPNE | OPC_GOTO
        | OPC_JSR | OPC_IFNULL | OPC_IFNONNULL => {
          if opcode != OPC_SIPUSH {
            group = GROUP_JUMP;
          }
          operands.push(input.read_i16()? as i32);
          i += 2;
        }
        OPC_LDC_W | OPC_LDC2_W | OPC_GETSTATIC | OPC_PUTSTATIC | OPC_GETFIELD | OPC_PUTFIELD | OPC_INVOKEVIRTUAL
        | OPC_INVOKESPECIAL | OPC_INVOKESTATIC | OPC_NEW | OPC_ANEWARRAY | OPC_CHECKCAST | OPC_INSTANCEOF => {
          operands.push(input.read_u16()? as i32);
          i += 2;
          if (OPC_GETSTATIC..=OPC_PUTFIELD).contains(&opcode) {
            group = GROUP_FIELDACCESS;
          } else if (OPC_INVOKEVIRTUAL..=OPC_INVOKESTATIC).contains(&opcode) {
            group = GROUP_INVOCATION;
          }
        }
        OPC_INVOKEDYNAMIC => {
          if version.has_invoke_dynamic() {
            // instruction unused in Java 6 and before
            operands.push(input.read_u16()? as i32);
            input.discard(2)?;
            group = GROUP_INVOCATION;
            i += 4;
          }
        }
        OPC_ILOAD | OPC_LLOAD | OPC_FLOAD | OPC_DLOAD | OPC_ALOAD | OPC_ISTORE | OPC_LSTORE | OPC_FSTORE | OPC_DSTORE
        | OPC_ASTORE | OPC_RET => {
          if wide {
            operands.push(input.read_u16()? as i32);
            i += 2;
          } else {
            operands.push(input.read_u8()? as i32);
            i += 1;
          }
          if opcode == OPC_RET {
            group = GROUP_RETURN;
          }
        }
        OPC_IINC => {
          if wide {
            operands.push(input.read_u16()? as i32);
            operands.push(input.read_i16()? as i32);
            i += 4;
          } else {
            operands.push(input.read_u8()? as i32);
            operands.push(input.read_i8()? as i32);
            i += 2;
          }
        }
        OPC_GOTO_W | OPC_JSR_W => {
          opcode = if opcode == OPC_JSR_W { OPC_JSR } else { OPC_GOTO };
          operands.push(input.read_i32()?);
          group = GROUP_JUMP;
          i += 4;
        }
        OPC_INVOKEINTERFACE => {
          operands.push(input.read_u16()? as i32);
          operands.push(input.read_u8()? as i32);
          input.discard(1)?;
          group = GROUP_INVOCATION;
          i += 4;
        }
        OPC_MULTIANEWARRAY => {
          operands.push(input.read_u16()? as i32);
          operands.push(input.read_u8()? as i32);
          i += 3;
        }
        OPC_TABLESWITCH => {
          let pad = (4 - (i + 1) % 4) % 4;
          input.discard(pad as usize)?;
          i += pad;
          operands.push(input.read_i32()?);
          i += 4;
          let low = input.read_i32()?;
          operands.push(low);
          i += 4;
          let high = input.read_i32()?;
          operands.push(high);
          i += 4;
          let count = (high as i64) - (low as i64) + 1;
          if count < 0 || count > (length as i64) {
            return Err(DecompError::io(format!("invalid tableswitch range {}..{}", low, high)).into());
          }
          if KEEP_SWITCH_CASES {
            for _ in 0..count {
              operands.push(input.read_i32()?);
              i += 4;
            }
          } else {
            let size = i32::try_from(count * 4).map_err(|_| DecompError::io("invalid tableswitch size"))?;
            input.discard(size as usize)?;
            i += size;
          }
          group = GROUP_SWITCH;
        }
        OPC_LOOKUPSWITCH => {
          let pad = (4 - (i + 1) % 4) % 4;
          input.discard(pad as usize)?;
          i += pad;
          operands.push(input.read_i32()?);
          i += 4;
          let npairs = input.read_i32()?;
          operands.push(npairs);
          i += 4;
          if npairs < 0 || npairs > length {
            return Err(DecompError::io(format!("invalid lookupswitch pair count {}", npairs)).into());
          }
          if KEEP_SWITCH_CASES {
            for _ in 0..npairs {
              operands.push(input.read_i32()?);
              i += 4;
              operands.push(input.read_i32()?);
              i += 4;
            }
          } else {
            let size = i32::try_from(i64::from(npairs) * 8).map_err(|_| DecompError::io("invalid lookupswitch size"))?;
            input.discard(size as usize)?;
            i += size;
          }
          group = GROUP_SWITCH;
        }
        OPC_IRETURN | OPC_LRETURN | OPC_FRETURN | OPC_DRETURN | OPC_ARETURN | OPC_RETURN | OPC_ATHROW => {
          group = GROUP_RETURN;
        }
        _ => {}
      }
    }

    i += 1;

    visit(DecodedInstruction { opcode, wide, group, operands, offset, length: i - offset })?;
  }

  Ok(())
}
