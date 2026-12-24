//! Port of `MethodPropertiesProcessor`: cheap bytecode based facts about methods (synthetic
//! reference lambdas, `$assertionsDisabled` fields).

use crate::code::code_constants::*;
use crate::code::instruction::Instruction;
use crate::code::method_properties::MethodProperties;
use crate::structs::struct_class::{StructClass, StructMethod};

/// `MethodPropertiesProcessor.parse(mt, cl, props)`
pub fn parse(mt: &StructMethod, cl: &StructClass, props: &mut MethodProperties) {
  if !mt.contains_code() {
    return;
  }

  find_synthetic_reference_lambda(mt, cl, props);
  find_assert_field(mt, cl, props);
}

fn find_assert_field(mt: &StructMethod, cl: &StructClass, props: &mut MethodProperties) {
  if mt.name != "<clinit>" {
    return;
  }
  let pool = cl.pool();
  let seq = match mt.get_instruction_sequence(pool) {
    Ok(Some(s)) => s,
    _ => return,
  };
  let name = &cl.qualified_name;
  let instrs = &seq.instructions;
  let opc = |i: usize| instrs.get(i).map(|x| x.opcode).unwrap_or(-1);
  let op0 = |i: usize| instrs.get(i).and_then(|x| x.operand(0).ok());

  for (i, instr) in instrs.iter().enumerate() {
    // We're looking for:
    // ldc <thisclass>
    // invi Class.desiredAssertionStatus
    // ifne
    // iconst1 (bipush 1)
    // goto end
    // iconst0 (bipush 0)
    // end:
    // putstatic <field name>
    if instr.opcode == OPC_INVOKEVIRTUAL && i > 0 && i + 5 < instrs.len() {
      let link = match instr.operand(0).ok().and_then(|o| pool.get_link_constant(o).ok()) {
        Some(l) => l,
        None => continue,
      };
      if link.classname.as_deref() == Some("java/lang/Class") && &*link.elementname == "desiredAssertionStatus" {
        let last = opc(i - 1);
        if (last == OPC_LDC || last == OPC_LDC_W)
          && opc(i + 1) == OPC_IFNE
          && opc(i + 2) == OPC_BIPUSH
          && op0(i + 2) == Some(1)
          && opc(i + 3) == OPC_GOTO
          && opc(i + 4) == OPC_BIPUSH
          && op0(i + 4) == Some(0)
        {
          if let Some(field) = instrs.get(i + 5) {
            if field.opcode == OPC_PUTSTATIC {
              if let Some(putstatic) = field.operand(0).ok().and_then(|o| pool.get_link_constant(o).ok()) {
                if putstatic.classname.as_deref() == Some(name.as_str()) && &*putstatic.descriptor == "Z" {
                  props.assert_field = cl.get_field(&putstatic.elementname, &putstatic.descriptor).cloned();
                  return;
                }
              }
            }
          }
        }
      }
    }
  }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LambdaInstrProgress {
  Loads,
  Invoke,
  PopReturn,
}

fn find_synthetic_reference_lambda(mt: &StructMethod, cl: &StructClass, props: &mut MethodProperties) {
  if !(mt.has_modifier(ACC_STATIC) && mt.has_modifier(ACC_SYNTHETIC)) {
    return;
  }
  let seq = match mt.get_instruction_sequence(cl.pool()) {
    Ok(Some(s)) => s,
    _ => return,
  };

  let mut progress = LambdaInstrProgress::Loads;

  for instr in &seq.instructions {
    if let Some(next) = choose_next_progress(progress, instr) {
      progress = next;
    }

    if !is_instr_acceptable(progress, instr) {
      return;
    }
  }

  props.is_synthetic_reference_lambda = true;
}

fn is_instr_acceptable(progress: LambdaInstrProgress, instr: &Instruction) -> bool {
  match progress {
    LambdaInstrProgress::Loads => instr.opcode >= OPC_ILOAD && instr.opcode <= OPC_ALOAD,
    LambdaInstrProgress::Invoke => instr.opcode == OPC_INVOKEVIRTUAL,
    LambdaInstrProgress::PopReturn => {
      instr.opcode == OPC_POP || instr.opcode == OPC_POP2 || (instr.opcode >= OPC_IRETURN && instr.opcode <= OPC_RETURN)
    }
  }
}

fn choose_next_progress(progress: LambdaInstrProgress, instr: &Instruction) -> Option<LambdaInstrProgress> {
  if progress == LambdaInstrProgress::Loads && instr.opcode == OPC_INVOKEVIRTUAL {
    return Some(LambdaInstrProgress::Invoke);
  }

  // Only 1 invoke allowed
  if progress == LambdaInstrProgress::Invoke {
    return Some(LambdaInstrProgress::PopReturn);
  }

  None
}
