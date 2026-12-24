//! Port of `ExprProcessor` (expression building part): converts the bytecode of basic
//! blocks into expressions by simulating the operand stack.

use foldhash::{HashMap, HashMapExt};
use std::sync::Arc;

use crate::code::code_constants::*;
use crate::code::instruction::Instruction;
use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, MdId, StatId, VarProcId};
use crate::modules::decompiler::condy_helper;
use crate::modules::decompiler::type_names;
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{ops, var, ExitType, ExprKind, FunctionType, IfType, MonitorType, STACK_BASE};
use crate::modules::decompiler::flow::direct_graph::{DNodeId, DirectEdgeType};
use crate::modules::decompiler::flow::flatten_statements_helper::FlattenStatementsHelper;
use crate::modules::decompiler::stats::{StatKind, StatementType};
use crate::structs::consts::{ConstValue, PooledConstant};
use crate::structs::gen::var_type::*;
use crate::structs::struct_class::StructClass;
use crate::util::depth;
use crate::util::list_stack::ListStack;
use crate::util::OffsetSet;

/// `PrimitiveExprsList`: expressions of a block together with the simulated stack.
#[derive(Debug, Clone, Default)]
pub struct PrimitiveExprsList {
  pub lst_exprents: Vec<ExprId>,
  pub stack: ListStack<ExprId>,
}

impl PrimitiveExprsList {
  pub fn new() -> Self {
    Self::default()
  }

  /// `copyStack()`: a new list with a (shallow) copy of the stack.
  pub fn copy_stack(&self) -> PrimitiveExprsList {
    PrimitiveExprsList { lst_exprents: Vec::new(), stack: self.stack.clone() }
  }
}

const CONSTS: [VarType; 14] = [
  VARTYPE_INT,
  VARTYPE_FLOAT,
  VARTYPE_LONG,
  VARTYPE_DOUBLE,
  VARTYPE_CLASS,
  VARTYPE_STRING,
  VARTYPE_VOID,
  VARTYPE_VOID,
  VARTYPE_VOID,
  VARTYPE_VOID,
  VARTYPE_VOID,
  VARTYPE_VOID,
  VARTYPE_VOID,
  VARTYPE_METHODTYPE,
];

const VAR_TYPES: [VarType; 5] = [VARTYPE_INT, VARTYPE_LONG, VARTYPE_FLOAT, VARTYPE_DOUBLE, VARTYPE_OBJECT];

const ARR_TYPES: [VarType; 8] =
  [VARTYPE_INT, VARTYPE_LONG, VARTYPE_FLOAT, VARTYPE_DOUBLE, VARTYPE_OBJECT, VARTYPE_BOOLEAN, VARTYPE_CHAR, VARTYPE_SHORT];

const FUNC1: [FunctionType; 5] = [FunctionType::Add, FunctionType::Sub, FunctionType::Mul, FunctionType::Div, FunctionType::Rem];
const FUNC2: [FunctionType; 6] =
  [FunctionType::Shl, FunctionType::Shr, FunctionType::Ushr, FunctionType::And, FunctionType::Or, FunctionType::Xor];
const FUNC3: [FunctionType; 15] = [
  FunctionType::I2L,
  FunctionType::I2F,
  FunctionType::I2D,
  FunctionType::L2I,
  FunctionType::L2F,
  FunctionType::L2D,
  FunctionType::F2I,
  FunctionType::F2L,
  FunctionType::F2D,
  FunctionType::D2I,
  FunctionType::D2L,
  FunctionType::D2F,
  FunctionType::I2B,
  FunctionType::I2C,
  FunctionType::I2S,
];
const FUNC4: [FunctionType; 5] = [FunctionType::Lcmp, FunctionType::Fcmpl, FunctionType::Fcmpg, FunctionType::Dcmpl, FunctionType::Dcmpg];
const FUNC5: [IfType; 6] = [IfType::Eq, IfType::Ne, IfType::Lt, IfType::Ge, IfType::Gt, IfType::Le];
const FUNC6: [IfType; 8] =
  [IfType::IcmpEq, IfType::IcmpNe, IfType::IcmpLt, IfType::IcmpGe, IfType::IcmpGt, IfType::IcmpLe, IfType::AcmpEq, IfType::AcmpNe];
const FUNC7: [IfType; 2] = [IfType::Null, IfType::NonNull];
const FUNC8: [MonitorType; 2] = [MonitorType::Enter, MonitorType::Exit];

const ARR_TYPE_IDS: [CodeType; 8] =
  [CodeType::Boolean, CodeType::Char, CodeType::Float, CodeType::Double, CodeType::Byte, CodeType::Short, CodeType::Int, CodeType::Long];

fn table<T: Clone>(arr: &[T], index: i32) -> Result<T> {
  if index < 0 {
    return Err(DecompError::index(format!("Index {} out of bounds for length {}", index, arr.len())));
  }
  arr.get(index as usize).cloned().ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index, arr.len())))
}

fn neg_if(t: IfType) -> Result<IfType> {
  t.get_negative().ok_or_else(|| DecompError::illegal_argument("IfExprent.Type.VALUE has no negative"))
}

pub struct ExprProcessor {
  method_descriptor: MdId,
  var_processor: VarProcId,
}

impl ExprProcessor {
  pub fn new(md: MdId, var_proc: VarProcId) -> Self {
    ExprProcessor { method_descriptor: md, var_processor: var_proc }
  }

  /// `processStatement(root, cl)`
  pub fn process_statement(&self, ctx: &mut Ctx, root: StatId, cl: &Arc<StructClass>) -> Result<()> {
    let mut flat_helper = FlattenStatementsHelper::new();
    let dgraph = flat_helper.build_direct_graph(ctx, root)?;

    let mut map_catch: HashMap<u32, ExprId> = HashMap::new();
    collect_catch_vars(ctx, root, &flat_helper, &dgraph, &mut map_catch)?;

    let mut map_data: HashMap<DNodeId, PrimitiveExprsList> = HashMap::new();
    let mut stack: Vec<DNodeId> = Vec::new();

    let first = dgraph.first()?;
    stack.push(first);
    map_data.insert(first, PrimitiveExprsList::new());

    while let Some(node) = stack.pop() {
      let node_id = dgraph.node(node)?.key;
      let mut data = match map_catch.get(&node_id) {
        Some(var) => get_expression_data(ctx, *var)?,
        None => map_data.get(&node).cloned().ok_or_else(|| DecompError::null("missing expression data"))?,
      };

      if let Some(block) = dgraph.node(node)?.block {
        self.process_block(ctx, block, &mut data, cl)?;
        ctx.sm(block)?.exprents = Some(data.lst_exprents.clone());
      }

      // TODO: is this copying the stack into catch and finally blocks? It shouldn't do that.
      for cd in dgraph.node(node)?.successors(DirectEdgeType::Regular).to_vec() {
        let nd = cd.destination;
        if let std::collections::hash_map::Entry::Vacant(v) = map_data.entry(nd) {
          let mut copy = data.copy_stack();
          copy_entries(ctx, &mut copy.stack.items)?;
          v.insert(copy);
          stack.push(nd);
        }
      }
    }

    init_statement_exprents(ctx, root)
  }

  fn new_stack_var(&self, ctx: &mut Ctx, index: i32, t: VarType) -> Result<ExprId> {
    let var = cons::new_var(ctx, index, Some(t), Some(self.var_processor), None);
    if let Some(v) = ctx.em(var)?.as_var_mut() {
      v.stack = true;
    }
    Ok(var)
  }

  /// `pushEx(stack, exprlist, exprent, vartype)`
  fn push_ex(&self, ctx: &mut Ctx, data: &mut PrimitiveExprsList, exprent: ExprId, vartype: Option<VarType>) -> Result<()> {
    let varindex = STACK_BASE + data.stack.len() as i32;
    let t = match vartype {
      Some(t) => t,
      None => get_expr_type(ctx, exprent)?,
    };
    let var = self.new_stack_var(ctx, varindex, t)?;

    let assign = cons::new_assignment(ctx, var, exprent, None, None);
    data.lst_exprents.push(assign);
    let copy = ops::copy(ctx, var)?;
    data.stack.push(copy);
    Ok(())
  }

  /// `insertByOffsetEx(offset, stack, exprlist, copyoffset)`
  fn insert_by_offset_ex(&self, ctx: &mut Ctx, data: &mut PrimitiveExprsList, offset: i32, copyoffset: i32) -> Result<()> {
    let base = STACK_BASE + data.stack.len() as i32;

    let mut lst: Vec<ExprId> = Vec::new();

    let mut i = -1;
    while i >= offset {
      let varex = data.stack.pop()?;
      let t = get_expr_type(ctx, varex)?;
      let varnew = self.new_stack_var(ctx, base + i + 1, t)?;
      let assign = cons::new_assignment(ctx, varnew, varex, None, None);
      data.lst_exprents.push(assign);
      let copy = ops::copy(ctx, varnew)?;
      lst.insert(0, copy);
      i -= 1;
    }

    let idx = lst.len() as i32 + copyoffset;
    let src = *lst
      .get(usize::try_from(idx).map_err(|_| DecompError::index(format!("Index {} out of bounds", idx)))?)
      .ok_or_else(|| DecompError::index(format!("Index {} out of bounds", idx)))?;
    let exprent = ops::copy(ctx, src)?;
    let t = get_expr_type(ctx, exprent)?;
    let var = self.new_stack_var(ctx, base + offset, t)?;
    let assign = cons::new_assignment(ctx, var, exprent, None, None);
    data.lst_exprents.push(assign);
    let copy = ops::copy(ctx, var)?;
    lst.insert(0, copy);

    for expr in lst {
      data.stack.push(expr);
    }
    Ok(())
  }

  fn find_lvt(&self, ctx: &mut Ctx, var_exprent: ExprId, start: i32) -> Result<()> {
    let index = ctx.e(var_exprent)?.as_var().map(|v| v.index).unwrap_or(-1);
    let lvt = {
      let vp = ctx.varproc(self.var_processor)?;
      match vp.method.local_variable_attr() {
        None => return Ok(()),
        Some(table) => table.variables().iter().find(|v| v.version.var == index && v.get_start() == start).cloned(),
      }
    };
    if let Some(l) = lvt {
      var::set_lvt(ctx, var_exprent, Some(l))?;
    }
    Ok(())
  }

  fn new_var_with_backing(&self, ctx: &mut Ctx, index: i32, t: VarType, offsets: Option<&OffsetSet>, instr: &Instruction) -> Result<ExprId> {
    let var = cons::new_var(ctx, index, Some(t), Some(self.var_processor), offsets);
    if let Some(v) = ctx.em(var)?.as_var_mut() {
      v.backing = Some(instr.uid);
    }
    Ok(var)
  }

  /// `processBlock(stat, data, cl)`
  pub fn process_block(&self, ctx: &mut Ctx, stat: StatId, data: &mut PrimitiveExprsList, cl: &Arc<StructClass>) -> Result<()> {
    let pool = cl.pool();
    let bootstrap = cl.attributes.bootstrap_methods();

    let (block, removable_monitorexit) = match &ctx.s(stat)?.kind {
      StatKind::BasicBlock(b) => (b.block, b.removable_monitorexit),
      _ => return Err(DecompError::class_cast("not a BasicBlockStatement")),
    };

    let seq: Vec<Instruction> = ctx.block(block)?.seq.instructions().to_vec();
    let old_offsets: Vec<i32> = (0..seq.len()).map(|i| ctx.block(block).map(|b| b.get_old_offset(i)).unwrap_or(-1)).collect();
    let ret_type = ctx.arena.md(self.method_descriptor)?.ret.clone();

    for (i, instr) in seq.iter().enumerate() {
      let bytecode_offset = old_offsets.get(i).copied().unwrap_or(-1);
      let bytecode_offsets: Option<OffsetSet> =
        if bytecode_offset >= 0 { Some((bytecode_offset..bytecode_offset.wrapping_add(instr.length)).collect()) } else { None };
      let offs = bytecode_offsets.as_ref();

      let op = instr.opcode;
      match op {
        OPC_ACONST_NULL => {
          let c = cons::new_const(ctx, VARTYPE_NULL, ConstValue::None, offs)?;
          self.push_ex(ctx, data, c, None)?;
        }
        OPC_BIPUSH | OPC_SIPUSH => {
          let c = cons::new_const_int(ctx, instr.operand(0)?, true, offs)?;
          self.push_ex(ctx, data, c, None)?;
        }
        OPC_LCONST_0 | OPC_LCONST_1 => {
          let c = cons::new_const(ctx, VARTYPE_LONG, ConstValue::Long((op - OPC_LCONST_0) as i64), offs)?;
          self.push_ex(ctx, data, c, None)?;
        }
        OPC_FCONST_0 | OPC_FCONST_1 | OPC_FCONST_2 => {
          let c = cons::new_const(ctx, VARTYPE_FLOAT, ConstValue::Float((op - OPC_FCONST_0) as f32), offs)?;
          self.push_ex(ctx, data, c, None)?;
        }
        OPC_DCONST_0 | OPC_DCONST_1 => {
          let c = cons::new_const(ctx, VARTYPE_DOUBLE, ConstValue::Double((op - OPC_DCONST_0) as f64), offs)?;
          self.push_ex(ctx, data, c, None)?;
        }
        OPC_LDC | OPC_LDC_W | OPC_LDC2_W => {
          let cn = pool.get_constant(instr.operand(0)?)?.clone();
          match &cn {
            PooledConstant::Primitive(p) => {
              let t = table(&CONSTS, p.type_ - CONSTANT_INTEGER)?;
              let c = cons::new_const(ctx, t, p.value.clone(), offs)?;
              self.push_ex(ctx, data, c, None)?;
            }
            PooledConstant::Link(link) if link.type_ == CONSTANT_DYNAMIC => {
              let (bootstrap_method, bootstrap_arguments) = match bootstrap {
                Some(b) => (Some(b.method_reference(link.index1 as usize)?.clone()), Some(b.method_arguments(link.index1 as usize)?.to_vec())),
                None => (None, None),
              };
              let exprinv = cons::new_invocation_from_stack(ctx, op, link, bootstrap_method, bootstrap_arguments, &mut data.stack, offs)?;
              let is_void = ctx.e(exprinv)?.as_invocation().map(|i| i.descriptor.ret.type_ == CodeType::Void).unwrap_or(false);
              if is_void {
                data.lst_exprents.push(exprinv);
              } else {
                let simplified = condy_helper::simplify_condy(ctx, exprinv)?;
                self.push_ex(ctx, data, simplified, None)?;
              }
            }
            PooledConstant::Link(link) => {
              // TODO: for now treat Links as Strings
              let c = cons::new_const(ctx, VARTYPE_STRING, ConstValue::str(link.elementname.clone()), offs)?;
              self.push_ex(ctx, data, c, None)?;
            }
          }
        }
        OPC_ILOAD | OPC_LLOAD | OPC_FLOAD | OPC_DLOAD | OPC_ALOAD => {
          let t = table(&VAR_TYPES, op - OPC_ILOAD)?;
          let var_exprent = self.new_var_with_backing(ctx, instr.operand(0)?, t, offs, instr)?;
          self.find_lvt(ctx, var_exprent, bytecode_offset.wrapping_add(instr.length))?;
          self.push_ex(ctx, data, var_exprent, None)?;
        }
        OPC_IALOAD | OPC_LALOAD | OPC_FALOAD | OPC_DALOAD | OPC_AALOAD | OPC_BALOAD | OPC_CALOAD | OPC_SALOAD => {
          let index = data.stack.pop()?;
          let arr = data.stack.pop()?;

          let vartype = match op {
            OPC_LALOAD => Some(VARTYPE_LONG),
            OPC_DALOAD => Some(VARTYPE_DOUBLE),
            _ => None,
          };
          let t = table(&ARR_TYPES, op - OPC_IALOAD)?;
          let a = cons::new_array(ctx, arr, index, t, offs);
          self.push_ex(ctx, data, a, vartype)?;
        }
        OPC_ISTORE | OPC_LSTORE | OPC_FSTORE | OPC_DSTORE | OPC_ASTORE => {
          let expr = data.stack.pop()?;
          let varindex = instr.operand(0)?;
          let t = table(&VAR_TYPES, op - OPC_ISTORE)?;
          let var_exprent = self.new_var_with_backing(ctx, varindex, t, offs, instr)?;
          self.find_lvt(ctx, var_exprent, bytecode_offset.wrapping_add(instr.length))?;
          let assign = cons::new_assignment(ctx, var_exprent, expr, None, offs);
          data.lst_exprents.push(assign);
        }
        OPC_IASTORE | OPC_LASTORE | OPC_FASTORE | OPC_DASTORE | OPC_AASTORE | OPC_BASTORE | OPC_CASTORE | OPC_SASTORE => {
          let value = data.stack.pop()?;
          let index_store = data.stack.pop()?;
          let arr_store = data.stack.pop()?;
          let t = table(&ARR_TYPES, op - OPC_IASTORE)?;
          let a = cons::new_array(ctx, arr_store, index_store, t, offs);
          let assign = cons::new_assignment(ctx, a, value, None, offs);
          data.lst_exprents.push(assign);
        }
        OPC_IADD..=OPC_DREM => {
          let ft = table(&FUNC1, (op - OPC_IADD) / 4)?;
          let f = cons::new_function_from_stack(ctx, ft, &mut data.stack, offs)?;
          self.push_ex(ctx, data, f, None)?;
        }
        OPC_ISHL..=OPC_LXOR => {
          let ft = table(&FUNC2, (op - OPC_ISHL) / 2)?;
          let f = cons::new_function_from_stack(ctx, ft, &mut data.stack, offs)?;
          self.push_ex(ctx, data, f, None)?;
        }
        OPC_INEG | OPC_LNEG | OPC_FNEG | OPC_DNEG => {
          let f = cons::new_function_from_stack(ctx, FunctionType::Neg, &mut data.stack, offs)?;
          self.push_ex(ctx, data, f, None)?;
        }
        OPC_IINC => {
          let vevar = self.new_var_with_backing(ctx, instr.operand(0)?, VARTYPE_INT, offs, instr)?;
          self.find_lvt(ctx, vevar, bytecode_offset.wrapping_add(instr.length))?;
          let amount = instr.operand(1)?;
          let vcopy = ops::copy(ctx, vevar)?;
          let c = cons::new_const(ctx, VARTYPE_INT, ConstValue::Int(amount.wrapping_abs()), None)?;
          let ft = if amount < 0 { FunctionType::Sub } else { FunctionType::Add };
          let f = cons::new_function(ctx, ft, vec![vcopy, c], offs);
          let assign = cons::new_assignment(ctx, vevar, f, None, offs);
          data.lst_exprents.push(assign);
        }
        OPC_I2L..=OPC_I2S => {
          let ft = table(&FUNC3, op - OPC_I2L)?;
          let f = cons::new_function_from_stack(ctx, ft, &mut data.stack, offs)?;
          self.push_ex(ctx, data, f, None)?;
        }
        OPC_LCMP..=OPC_DCMPG => {
          let ft = table(&FUNC4, op - OPC_LCMP)?;
          let f = cons::new_function_from_stack(ctx, ft, &mut data.stack, offs)?;
          self.push_ex(ctx, data, f, None)?;
        }
        OPC_IFEQ..=OPC_IFLE => {
          let t = neg_if(table(&FUNC5, op - OPC_IFEQ)?)?;
          let e = cons::new_if_from_stack(ctx, t, &mut data.stack, offs)?;
          data.lst_exprents.push(e);
        }
        OPC_IF_ICMPEQ..=OPC_IF_ACMPNE => {
          let t = neg_if(table(&FUNC6, op - OPC_IF_ICMPEQ)?)?;
          let e = cons::new_if_from_stack(ctx, t, &mut data.stack, offs)?;
          data.lst_exprents.push(e);
        }
        OPC_IFNULL | OPC_IFNONNULL => {
          let t = neg_if(table(&FUNC7, op - OPC_IFNULL)?)?;
          let e = cons::new_if_from_stack(ctx, t, &mut data.stack, offs)?;
          data.lst_exprents.push(e);
        }
        OPC_TABLESWITCH | OPC_LOOKUPSWITCH => {
          let value = data.stack.pop()?;
          let sh = cons::new_switch_head(ctx, value, offs);
          data.lst_exprents.push(sh);
        }
        OPC_IRETURN | OPC_LRETURN | OPC_FRETURN | OPC_DRETURN | OPC_ARETURN | OPC_RETURN | OPC_ATHROW => {
          let exit_type = if op == OPC_ATHROW { ExitType::Throw } else { ExitType::Return };
          let value = if op == OPC_RETURN { None } else { Some(data.stack.pop()?) };
          let rt = if op == OPC_ATHROW { None } else { Some(ret_type.clone()) };
          let e = cons::new_exit(ctx, exit_type, value, rt.unwrap_or(VARTYPE_VOID), offs, Some(self.method_descriptor))?;
          data.lst_exprents.push(e);
        }
        OPC_MONITORENTER | OPC_MONITOREXIT => {
          let mt = table(&FUNC8, op - OPC_MONITORENTER)?;
          let value = data.stack.pop()?;
          let monitor = cons::new_monitor(ctx, mt, value, offs);

          if op == OPC_MONITOREXIT && removable_monitorexit {
            if let Some(m) = ctx.em(monitor)?.as_monitor_mut() {
              m.remove = true;
            }
          }
          data.lst_exprents.push(monitor);
        }
        OPC_CHECKCAST | OPC_INSTANCEOF | OPC_ARRAYLENGTH => {
          let ft = match op {
            OPC_ARRAYLENGTH => FunctionType::ArrayLength,
            OPC_CHECKCAST => FunctionType::Cast,
            _ => FunctionType::Instanceof,
          };
          if op != OPC_ARRAYLENGTH {
            let name = pool.get_primitive_constant(instr.operand(0)?)?.get_string().to_string();
            let t = VarType::from_signature_cl(&name, true)?;
            let c = cons::new_const(ctx, t, ConstValue::None, None)?;
            data.stack.push(c);
          }
          let f = cons::new_function_from_stack(ctx, ft, &mut data.stack, offs)?;
          self.push_ex(ctx, data, f, None)?;
        }
        OPC_GETSTATIC | OPC_GETFIELD => {
          let link = pool.get_link_constant(instr.operand(0)?)?;
          let instance = if op == OPC_GETSTATIC { None } else { Some(data.stack.pop()?) };
          let f = cons::new_field_from_constant(ctx, &link, instance, offs)?;
          self.push_ex(ctx, data, f, None)?;
        }
        OPC_PUTSTATIC | OPC_PUTFIELD => {
          let valfield = data.stack.pop()?;
          let link = pool.get_link_constant(instr.operand(0)?)?;
          let instance = if op == OPC_PUTSTATIC { None } else { Some(data.stack.pop()?) };
          let exprfield = cons::new_field_from_constant(ctx, &link, instance, offs)?;
          let assign = cons::new_assignment(ctx, exprfield, valfield, None, offs);
          data.lst_exprents.push(assign);
        }
        OPC_INVOKEVIRTUAL | OPC_INVOKESPECIAL | OPC_INVOKESTATIC | OPC_INVOKEINTERFACE | OPC_INVOKEDYNAMIC => {
          if op != OPC_INVOKEDYNAMIC || instr.bytecode_version.has_invoke_dynamic() {
            let invoke_constant = pool.get_link_constant(instr.operand(0)?)?;

            let (bootstrap_method, bootstrap_arguments) = match bootstrap {
              Some(b) if op == OPC_INVOKEDYNAMIC => (
                Some(b.method_reference(invoke_constant.index1 as usize)?.clone()),
                Some(b.method_arguments(invoke_constant.index1 as usize)?.to_vec()),
              ),
              _ => (None, None),
            };

            let exprinv =
              cons::new_invocation_from_stack(ctx, op, &invoke_constant, bootstrap_method, bootstrap_arguments, &mut data.stack, offs)?;
            let is_void = ctx.e(exprinv)?.as_invocation().map(|i| i.descriptor.ret.type_ == CodeType::Void).unwrap_or(false);
            if is_void {
              data.lst_exprents.push(exprinv);
            } else {
              self.push_ex(ctx, data, exprinv, None)?;
            }
          }
        }
        OPC_NEW | OPC_ANEWARRAY | OPC_MULTIANEWARRAY => {
          let dimensions = match op {
            OPC_NEW => 0,
            OPC_ANEWARRAY => 1,
            _ => instr.operand(1)?,
          };
          let name = pool.get_primitive_constant(instr.operand(0)?)?.get_string().to_string();
          let mut arr_type = VarType::from_signature_cl(&name, true)?;
          if op != OPC_MULTIANEWARRAY {
            arr_type = arr_type.resize_array_dim(arr_type.array_dim + dimensions);
          }
          let n = cons::new_new_from_stack(ctx, arr_type, &mut data.stack, dimensions, offs)?;
          self.push_ex(ctx, data, n, None)?;
        }
        OPC_NEWARRAY => {
          let t = table(&ARR_TYPE_IDS, instr.operand(0)? - 4)?;
          let n = cons::new_new_from_stack(ctx, VarType::with_dim(t, 1), &mut data.stack, 1, offs)?;
          self.push_ex(ctx, data, n, None)?;
        }
        OPC_DUP => {
          let top = *data.stack.get_by_offset(-1)?;
          let c = ops::copy(ctx, top)?;
          self.push_ex(ctx, data, c, None)?;
        }
        OPC_DUP_X1 => self.insert_by_offset_ex(ctx, data, -2, -1)?,
        OPC_DUP_X2 => {
          if self.stack_size_at(ctx, data, -2)? == 2 {
            self.insert_by_offset_ex(ctx, data, -2, -1)?;
          } else {
            self.insert_by_offset_ex(ctx, data, -3, -1)?;
          }
        }
        OPC_DUP2 => {
          if self.stack_size_at(ctx, data, -1)? == 2 {
            let top = *data.stack.get_by_offset(-1)?;
            let c = ops::copy(ctx, top)?;
            self.push_ex(ctx, data, c, None)?;
          } else {
            let a = *data.stack.get_by_offset(-2)?;
            let c = ops::copy(ctx, a)?;
            self.push_ex(ctx, data, c, None)?;
            let b = *data.stack.get_by_offset(-2)?;
            let c = ops::copy(ctx, b)?;
            self.push_ex(ctx, data, c, None)?;
          }
        }
        OPC_DUP2_X1 => {
          if self.stack_size_at(ctx, data, -1)? == 2 {
            self.insert_by_offset_ex(ctx, data, -2, -1)?;
          } else {
            self.insert_by_offset_ex(ctx, data, -3, -2)?;
            self.insert_by_offset_ex(ctx, data, -3, -1)?;
          }
        }
        OPC_DUP2_X2 => {
          if self.stack_size_at(ctx, data, -1)? == 2 {
            if self.stack_size_at(ctx, data, -2)? == 2 {
              self.insert_by_offset_ex(ctx, data, -2, -1)?;
            } else {
              self.insert_by_offset_ex(ctx, data, -3, -1)?;
            }
          } else if self.stack_size_at(ctx, data, -3)? == 2 {
            self.insert_by_offset_ex(ctx, data, -3, -2)?;
            self.insert_by_offset_ex(ctx, data, -3, -1)?;
          } else {
            self.insert_by_offset_ex(ctx, data, -4, -2)?;
            self.insert_by_offset_ex(ctx, data, -4, -1)?;
          }
        }
        OPC_SWAP => {
          self.insert_by_offset_ex(ctx, data, -2, -1)?;
          data.stack.pop()?;
        }
        OPC_POP => {
          data.stack.pop()?;
          // check for synthetic getClass and requireNonNull calls added by the compiler
          // see https://stackoverflow.com/a/20130641
          if let Some(last) = data.lst_exprents.last().copied() {
            // Our heuristic is checking for an assignment and the type of the assignment is an invocation.
            // This roughly corresponds to a pattern of DUP [nullcheck] POP.
            let right = ctx.e(last)?.as_assignment().map(|a| a.right);
            if let Some(right) = right {
              if let Some(invocation) = ctx.e(right)?.as_invocation() {
                // Check to make sure there's still more opcodes after this one
                if let Some(next_instr) = seq.get(i + 1) {
                  // Match either this.getClass() or Objects.requireNonNull([value]);
                  let matches = (!invocation.is_static
                    && invocation.name == "getClass"
                    && invocation.string_descriptor == "()Ljava/lang/Class;") // J8
                    || (invocation.is_static
                      && invocation.classname == "java/util/Objects"
                      && invocation.name == "requireNonNull"
                      && invocation.string_descriptor == "(Ljava/lang/Object;)Ljava/lang/Object;"); // J9+
                  if matches {
                    // Ensure that these null checks are constant loads, LDC opcodes, null loads, bi/sipushes, or astores.
                    let next_opc = next_instr.opcode;
                    if (OPC_ACONST_NULL..=OPC_LDC2_W).contains(&next_opc)
                      || next_opc == OPC_ASTORE
                      || (OPC_ASTORE_0..=OPC_ASTORE_3).contains(&next_opc)
                    {
                      if let Some(inv) = ctx.em(right)?.as_invocation_mut() {
                        inv.is_synthetic_null_check = true;
                      }
                    }
                  }
                }
              }
            }
          }
        }
        OPC_POP2 => {
          if self.stack_size_at(ctx, data, -1)? == 1 {
            // Since value at the top of the stack is a value of category 1 (JVMS9 2.11.1)
            // we should remove one more item from the stack.
            data.stack.pop()?;
          }
          data.stack.pop()?;
        }
        _ => {}
      }
    }
    Ok(())
  }

  fn stack_size_at(&self, ctx: &Ctx, data: &PrimitiveExprsList, offset: i32) -> Result<i32> {
    let e = *data.stack.get_by_offset(offset)?;
    Ok(get_expr_type(ctx, e)?.stack_size)
  }
}

/// `copyEntries(stack)`: replaces every element with a copy of it.
pub fn copy_entries(ctx: &mut Ctx, stack: &mut [ExprId]) -> Result<()> {
  for slot in stack.iter_mut() {
    *slot = ops::copy(ctx, *slot)?;
  }
  Ok(())
}

fn collect_catch_vars(
  ctx: &Ctx,
  stat: StatId,
  flat_helper: &FlattenStatementsHelper,
  dgraph: &crate::modules::decompiler::flow::direct_graph::DirectGraph,
  map: &mut HashMap<u32, ExprId>,
) -> Result<()> {
  let _g = depth::guard()?;
  let lst: Option<Vec<ExprId>> = match &ctx.s(stat)?.kind {
    StatKind::CatchAll(d) => {
      if !d.is_finally {
        Some(d.vars.clone())
      } else {
        None
      }
    }
    StatKind::TryCatch(d) => Some(d.vars.clone()),
    _ => None,
  };

  let stats = ctx.stats_of(stat)?;
  if let Some(lst) = lst {
    for i in 1..stats.len() {
      let st = *stats.get(i).ok_or_else(|| DecompError::index("catch index"))?;
      let node = flat_helper.get_direct_node(st).ok_or_else(|| DecompError::null("catch block without direct node"))?;
      let var = *lst.get(i - 1).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i - 1, lst.len())))?;
      map.insert(dgraph.node(node)?.key, var);
    }
  }

  for st in stats {
    collect_catch_vars(ctx, st, flat_helper, dgraph, map)?;
  }
  Ok(())
}

fn init_statement_exprents(ctx: &mut Ctx, stat: StatId) -> Result<()> {
  let _g = depth::guard()?;
  ctx.init_exprents(stat)?;
  for st in ctx.stats_of(stat)? {
    init_statement_exprents(ctx, st)?;
  }
  Ok(())
}

/// `getExpressionData(var)`: the initial expression data of a catch block.
pub fn get_expression_data(ctx: &mut Ctx, var: ExprId) -> Result<PrimitiveExprsList> {
  let mut prlst = PrimitiveExprsList::new();
  let t = get_expr_type(ctx, var)?;
  let processor = ctx.e(var)?.as_var().and_then(|v| v.processor);
  let vartmp = cons::new_var(ctx, STACK_BASE, Some(t), processor, None);
  if let Some(v) = ctx.em(vartmp)?.as_var_mut() {
    v.stack = true;
  }

  let catch_var = ops::copy(ctx, var)?;
  if let Some(v) = ctx.em(catch_var)?.as_var_mut() {
    v.is_catch_temp_var = true;
  }
  let assign = cons::new_assignment(ctx, vartmp, catch_var, None, None);
  prlst.lst_exprents.push(assign);
  let copy = ops::copy(ctx, vartmp)?;
  prlst.stack.push(copy);
  Ok(prlst)
}

/// `endsWithSemicolon(expr)`
pub fn ends_with_semicolon(ctx: &Ctx, expr: ExprId) -> Result<bool> {
  Ok(!match &ctx.e(expr)?.kind {
    ExprKind::SwitchHead(_) | ExprKind::Monitor(_) | ExprKind::If(_) => true,
    ExprKind::Var(v) => v.class_def,
    _ => false,
  })
}

/// `canonicalizeCasts(root)`
pub fn canonicalize_casts(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  let mut res = false;
  let mut guard = 0usize;
  while canonicalize_casts_rec(ctx, root)? {
    res = true;
    guard += 1;
    if guard > 100_000 {
      return Err(DecompError::illegal_state("cast canonicalization does not terminate"));
    }
  }
  Ok(res)
}

fn canonicalize_casts_rec(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;
  for st in ctx.stats_of(stat)? {
    res |= canonicalize_casts_rec(ctx, st)?;
  }

  if ctx.s(stat)?.type_ == StatementType::BasicBlock {
    let exprents = ctx.s(stat)?.exprents.clone().unwrap_or_default();
    for exprent in exprents {
      for ex in ops::get_all_exprents_self(ctx, exprent, true)? {
        // Remove Checkcast(Type, Checkcast(Type, ...)) and turn it just into Checkcast(Type, ...) where both have the same type
        // The extra checkcast causes issues with generic type decompilation
        let (inner, cast) = match ctx.e(ex)?.as_function() {
          Some(f) if f.func_type == FunctionType::Cast => (f.operand(0)?, f.operand(1)?),
          _ => continue,
        };
        let (inner2, cast2) = match ctx.e(inner)?.as_function() {
          Some(f) if f.func_type == FunctionType::Cast => (f.operand(0)?, f.operand(1)?),
          _ => continue,
        };

        if get_expr_type(ctx, cast)? == get_expr_type(ctx, cast2)? {
          ops::replace_exprent(ctx, ex, inner, inner2)?;
          let b2 = ctx.e(inner2)?.bytecode.clone();
          let b1 = ctx.e(inner)?.bytecode.clone();
          ctx.em(ex)?.add_bytecode_offsets(b2.as_ref());
          ctx.em(ex)?.add_bytecode_offsets(b1.as_ref());
          res = true;
        }
      }
    }
  }
  Ok(res)
}

/// `ExprProcessor.markExprOddities(root)`: marks oddities in the decompiled code (left behind
/// monitors, `<unknown>` variables, etc.) with comments.
pub fn mark_expr_oddities(ctx: &mut Ctx, root: StatId) -> Result<()> {
  // We shouldn't have to do this, but turns out getting cast names is not pure. Sigh.
  ctx.with_imports_locked(|ctx| mark_expr_oddities_rec(ctx, root, root))
}

fn mark_expr_oddities_rec(ctx: &mut Ctx, root: StatId, stat: StatId) -> Result<()> {
  let _g = crate::util::depth::guard()?;
  for st in ctx.stats_of(stat)? {
    mark_expr_oddities_rec(ctx, root, st)?;
  }

  for ex in ctx.s(stat)?.var_definitions.clone() {
    mark_expr_oddity(ctx, root, ex, true)?;
  }

  if ctx.s(stat)?.type_ == crate::modules::decompiler::stats::StatementType::BasicBlock {
    if ctx.is_labeled(stat)? {
      ctx.root_add_comment(root, "$VF: Made invalid labels!", true)?;
    }

    for ex in ctx.s(stat)?.exprents.clone().unwrap_or_default() {
      mark_expr_oddity(ctx, root, ex, true)?;
    }
  }

  if let Some(d) = ctx.s(stat)?.as_if() {
    let head = d.head.ok_or_else(|| DecompError::null("if statement without head"))?;
    mark_expr_oddity(ctx, root, head, false)?;
  }
  Ok(())
}

fn mark_expr_oddity(ctx: &mut Ctx, root: StatId, ex: ExprId, block: bool) -> Result<()> {
  if ctx.e(ex)?.as_monitor().is_some() {
    ctx.root_add_comment(root, "$VF: Could not create synchronized statement, marking monitor enters and exits", true)?;
  }
  if block && ctx.e(ex)?.as_if().is_some() {
    ctx.root_add_comment(root, "$VF: Accidentally destroyed if statement, the decompiled code is not correct!", true)?;
  }

  let wrapper = crate::modules::decompiler::assert_processor::get_holding_class(ctx)?;
  let (prop_mt, assert_field) = match ctx.wrapper(wrapper)?.get_method_properties("<clinit>", "()V") {
    Some(p) => (Some(p.mt.clone()), p.assert_field.clone()),
    None => (None, None),
  };
  let holding_name = ctx.wrapper(wrapper)?.class_struct.qualified_name.clone();
  let root_mt = ctx.s(root)?.as_root().map(|r| r.mt.clone()).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;

  // only what is needed of the expressions (no copies of whole expressions)
  enum Shape {
    Var { definition: bool },
    NeededCast,
    UnresugaredAssert,
    Other,
  }
  for e in ops::get_all_exprents_self(ctx, ex, true)? {
    let shape = match &ctx.e(e)?.kind {
      ExprKind::Var(v) => Shape::Var { definition: v.definition },
      ExprKind::Function(f) if f.func_type == FunctionType::Cast && f.needs_cast => Shape::NeededCast,
      ExprKind::Field(field) => match (&prop_mt, &assert_field) {
        (Some(pmt), Some(af)) if !Arc::ptr_eq(&root_mt, pmt) && field.name == af.name && field.classname == holding_name => Shape::UnresugaredAssert,
        _ => Shape::Other,
      },
      _ => Shape::Other,
    };
    match shape {
      Shape::Var { definition } => {
        let invalid_def = definition && {
          let name = type_names::get_cast_type_name(ctx, &var::get_definition_var_type(ctx, e)?, true)?;
          let name = if name == type_names::UNREPRESENTABLE_TYPE_STRING { "var".to_string() } else { name };
          type_names::is_invalid_type_name(&name)
        };
        if invalid_def || var::get_var_type(ctx, e)?.is_constant(&VARTYPE_UNKNOWN) {
          ctx.root_add_comment(root, "$VF: Could not properly define all variable types!", true)?;
        }
      }
      Shape::NeededCast => {
        let op1 = ctx.e(e)?.as_function().ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))?.operand(1)?;
        // `operands.get(1).toString()`: for a constant this is "const(...)", which is never an invalid type name
        let s = crate::modules::decompiler::exps::to_java::exprent_to_string(ctx, op1)?;
        if type_names::is_invalid_type_name(&s) {
          ctx.root_add_comment(root, "$VF: Could not properly define all variable types!", true)?;
        }
      }
      Shape::UnresugaredAssert => {
        ctx.root_add_comment(root, "$VF: Could not resugar all assert statements!", true)?;
      }
      Shape::Other => {}
    }
  }
  Ok(())
}
