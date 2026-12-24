//! Constructors of expressions (the Java constructors, including their side effects such as
//! looking up class nodes or popping operands from the simulated stack).

use crate::code::code_constants::*;
use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::NodeType;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, MdId, StatId, VarProcId};
use crate::modules::decompiler::exps::*;
use crate::structs::consts::{ConstValue, LinkConstant, PooledConstant};
use crate::structs::gen::descriptor::{FieldDescriptor, MethodDescriptor};
use crate::structs::gen::var_type::{self as vt, CodeType, VarType, VARTYPE_BOOLEAN, VARTYPE_BYTE, VARTYPE_BYTECHAR, VARTYPE_CHAR, VARTYPE_CLASS, VARTYPE_INT, VARTYPE_NULL, VARTYPE_SHORT, VARTYPE_SHORTCHAR, WILDCARD_NO};
use crate::util::list_stack::ListStack;
use crate::util::OffsetSet;

fn add(ctx: &mut Ctx, kind: ExprKind, bytecode: Option<&OffsetSet>) -> ExprId {
  let mut e = Exprent::new(kind);
  e.add_bytecode_offsets(bytecode);
  ctx.add_expr(e)
}

/// `new AnnotationExprent(className, parNames, parValues)`
pub fn new_annotation(ctx: &mut Ctx, class_name: &str, par_names: Vec<String>, par_values: Vec<ExprId>) -> ExprId {
  add(
    ctx,
    ExprKind::Annotation(Box::new(AnnotationExprent { class_name: class_name.to_string(), par_names, par_values, did_write_already: false })),
    None,
  )
}

/// `new ArrayExprent(array, index, hardType, bytecode)`
pub fn new_array(ctx: &mut Ctx, array: ExprId, index: ExprId, hard_type: VarType, bytecode: Option<&OffsetSet>) -> ExprId {
  add(ctx, ExprKind::Array(ArrayExprent { array, index, hard_type }), bytecode)
}

/// `new AssertExprent(parameters)`
pub fn new_assert(ctx: &mut Ctx, parameters: Vec<Option<ExprId>>) -> ExprId {
  add(ctx, ExprKind::Assert(AssertExprent { parameters }), None)
}

/// `new AssignmentExprent(left, right, condType, bytecode)`
pub fn new_assignment(ctx: &mut Ctx, left: ExprId, right: ExprId, cond_type: Option<FunctionType>, bytecode: Option<&OffsetSet>) -> ExprId {
  add(ctx, ExprKind::Assignment(AssignmentExprent { left, right, cond_type }), bytecode)
}

/// `ConstExprent.guessType(val, boolPermitted)`
pub fn guess_type(val: i32, bool_permitted: bool) -> VarType {
  if bool_permitted && (val == 0 || val == 1) {
    VARTYPE_BOOLEAN
  } else if (0..=127).contains(&val) {
    VARTYPE_BYTECHAR
  } else if (-128..=127).contains(&val) {
    VARTYPE_BYTE
  } else if (0..=32767).contains(&val) {
    VARTYPE_SHORTCHAR
  } else if (-32768..=32767).contains(&val) {
    VARTYPE_SHORT
  } else if (0..=0xFFFF).contains(&val) {
    VARTYPE_CHAR
  } else {
    VARTYPE_INT
  }
}

fn const_data(const_type: VarType, value: ConstValue, bool_permitted: bool, was_condy: bool) -> Result<ConstExprent> {
  let mut const_type = const_type;
  if const_type == VARTYPE_CLASS {
    if let ConstValue::Str(s) = &value {
      let args = vec![Some(VarType::from_signature_cl(s, !s.starts_with('['))?)];
      const_type = VarType::new_generic(const_type.type_, const_type.array_dim, const_type.value.as_deref(), None, args, WILDCARD_NO);
    }
  }
  Ok(ConstExprent { const_type, value, bool_permitted, was_condy })
}

/// `new ConstExprent(int val, boolPermitted, bytecode)`
pub fn new_const_int(ctx: &mut Ctx, val: i32, bool_permitted: bool, bytecode: Option<&OffsetSet>) -> Result<ExprId> {
  let data = const_data(guess_type(val, bool_permitted), ConstValue::Int(val), bool_permitted, false)?;
  Ok(add(ctx, ExprKind::Const(data), bytecode))
}

/// `new ConstExprent(constType, value, bytecode)`
pub fn new_const(ctx: &mut Ctx, const_type: VarType, value: ConstValue, bytecode: Option<&OffsetSet>) -> Result<ExprId> {
  let data = const_data(const_type, value, false, false)?;
  Ok(add(ctx, ExprKind::Const(data), bytecode))
}

/// `new ConstExprent(constType, value, bytecode, wasCondy)`
pub fn new_const_condy(ctx: &mut Ctx, const_type: VarType, value: ConstValue, bytecode: Option<&OffsetSet>, was_condy: bool) -> Result<ExprId> {
  let data = const_data(const_type, value, false, was_condy)?;
  Ok(add(ctx, ExprKind::Const(data), bytecode))
}

/// `new ConstExprent(VarType.VARTYPE_NULL, null, null)`
pub fn new_null(ctx: &mut Ctx) -> Result<ExprId> {
  new_const(ctx, VARTYPE_NULL, ConstValue::None, None)
}

/// `ConstExprent.getZeroConstant(type)`
pub fn zero_constant(ctx: &mut Ctx, t: CodeType) -> Result<ExprId> {
  match t {
    CodeType::Int => new_const(ctx, VARTYPE_INT, ConstValue::Int(0), None),
    CodeType::Long => new_const(ctx, vt::VARTYPE_LONG, ConstValue::Long(0), None),
    CodeType::Double => new_const(ctx, vt::VARTYPE_DOUBLE, ConstValue::Double(0.0), None),
    CodeType::Float => new_const(ctx, vt::VARTYPE_FLOAT, ConstValue::Float(0.0), None),
    other => Err(DecompError::runtime(format!("Invalid argument: {:?}", other))),
  }
}

/// `new ExitExprent(exitType, value, retType, bytecode, methodDescriptor)`
pub fn new_exit(
  ctx: &mut Ctx,
  exit_type: ExitType,
  value: Option<ExprId>,
  ret_type: VarType,
  bytecode: Option<&OffsetSet>,
  method_descriptor: Option<MdId>,
) -> Result<ExprId> {
  // ValidationHelper.validateExitExprent is a no-op unless debugging validation is enabled
  Ok(add(ctx, ExprKind::Exit(ExitExprent { exit_type, value, ret_type, method_descriptor }), bytecode))
}

/// `new FieldExprent(name, classname, isStatic, instance, descriptor, bytecode, forceQualified, wasCondy)`
#[allow(clippy::too_many_arguments)]
pub fn new_field_full(
  ctx: &mut Ctx,
  name: impl Into<arcstr::ArcStr>,
  classname: impl Into<arcstr::ArcStr>,
  is_static: bool,
  instance: Option<ExprId>,
  descriptor: FieldDescriptor,
  bytecode: Option<&OffsetSet>,
  force_qualified: bool,
  was_condy: bool,
) -> ExprId {
  add(
    ctx,
    ExprKind::Field(FieldExprent {
      name: name.into(),
      classname: classname.into(),
      is_static,
      instance,
      descriptor,
      force_qualified,
      is_qualifier: false,
      was_condy,
    }),
    bytecode,
  )
}

/// `new FieldExprent(name, classname, isStatic, instance, descriptor, bytecode)`
pub fn new_field(
  ctx: &mut Ctx,
  name: impl Into<arcstr::ArcStr>,
  classname: impl Into<arcstr::ArcStr>,
  is_static: bool,
  instance: Option<ExprId>,
  descriptor: FieldDescriptor,
  bytecode: Option<&OffsetSet>,
) -> ExprId {
  new_field_full(ctx, name, classname, is_static, instance, descriptor, bytecode, false, false)
}

/// `new FieldExprent(LinkConstant cn, instance, bytecode)`
pub fn new_field_from_constant(ctx: &mut Ctx, cn: &LinkConstant, instance: Option<ExprId>, bytecode: Option<&OffsetSet>) -> Result<ExprId> {
  let descriptor = FieldDescriptor::parse_shared(&cn.descriptor)?;
  Ok(new_field(ctx, &cn.elementname, cn.classname.clone().unwrap_or_default(), instance.is_none(), instance, descriptor, bytecode))
}

/// `new FunctionExprent(funcType, operands, bytecode)`
pub fn new_function(ctx: &mut Ctx, func_type: FunctionType, operands: Vec<ExprId>, bytecode: Option<&OffsetSet>) -> ExprId {
  add(
    ctx,
    ExprKind::Function(FunctionExprent {
      func_type,
      implicit_type: None,
      lst_operands: operands,
      needs_cast: true,
      disable_newline_group_creation: false,
    }),
    bytecode,
  )
}

/// `new FunctionExprent(funcType, operand, bytecode)`
pub fn new_function1(ctx: &mut Ctx, func_type: FunctionType, operand: ExprId, bytecode: Option<&OffsetSet>) -> ExprId {
  new_function(ctx, func_type, vec![operand], bytecode)
}

/// `new FunctionExprent(funcType, ListStack stack, bytecode)`
pub fn new_function_from_stack(
  ctx: &mut Ctx,
  func_type: FunctionType,
  stack: &mut ListStack<ExprId>,
  bytecode: Option<&OffsetSet>,
) -> Result<ExprId> {
  let operands = match func_type.arity() {
    1 => vec![stack.pop()?],
    2 => {
      let expr = stack.pop()?;
      let first = stack.pop()?;
      vec![first, expr]
    }
    _ => return Err(DecompError::runtime(format!("no direct instantiation possible: {:?}", func_type))),
  };
  Ok(new_function(ctx, func_type, operands, bytecode))
}

/// `new IfExprent(ifType, stack, bytecode)`
pub fn new_if_from_stack(ctx: &mut Ctx, if_type: IfType, stack: &mut ListStack<ExprId>, bytecode: Option<&OffsetSet>) -> Result<ExprId> {
  if if_type <= IfType::Le {
    let zero = new_const_int(ctx, 0, true, None)?;
    stack.push(zero);
  } else if if_type <= IfType::NonNull {
    let n = new_null(ctx)?;
    stack.push(n);
  }

  let condition = match if_type.function_type() {
    None => stack.pop()?,
    Some(ft) => new_function_from_stack(ctx, ft, stack, bytecode)?,
  };
  Ok(add(ctx, ExprKind::If(IfExprent { condition }), bytecode))
}

/// `new IfExprent(condition, bytecode)` (private Java constructor, used by `copy()`).
pub fn new_if(ctx: &mut Ctx, condition: ExprId, bytecode: Option<&OffsetSet>) -> ExprId {
  add(ctx, ExprKind::If(IfExprent { condition }), bytecode)
}

/// `new MonitorExprent(monType, value, bytecode)`
pub fn new_monitor(ctx: &mut Ctx, mon_type: MonitorType, value: ExprId, bytecode: Option<&OffsetSet>) -> ExprId {
  add(ctx, ExprKind::Monitor(MonitorExprent { remove: false, mon_type, value }), bytecode)
}

/// `new NewExprent(newType, lstDims, bytecode)`
pub fn new_new(ctx: &mut Ctx, new_type: VarType, lst_dims: Vec<ExprId>, bytecode: Option<&OffsetSet>) -> Result<ExprId> {
  let mut anonymous = false;
  let mut lambda = false;
  let mut method_reference = false;

  if new_type.type_ == CodeType::Object && new_type.array_dim == 0 {
    if let Some(node) = ctx.class_node(new_type.val()) {
      let n = ctx.node(node)?;
      if n.type_ == NodeType::Anonymous || n.type_ == NodeType::Lambda {
        anonymous = true;
        if n.type_ == NodeType::Lambda {
          lambda = true;
          method_reference = n.lambda()?.is_method_reference;
        }
      }
    }
  }

  Ok(add(
    ctx,
    ExprKind::New(Box::new(NewExprent {
      constructor: None,
      new_type,
      lst_dims,
      lst_array_elements: Vec::new(),
      direct_array_init: false,
      is_var_arg_param: false,
      anonymous,
      lambda,
      method_reference,
      enum_const: false,
      generic_args: Vec::new(),
      inferred_lambda_type: None,
    })),
    bytecode,
  ))
}

/// `new NewExprent(newType, stack, arrayDim, bytecode)`
pub fn new_new_from_stack(
  ctx: &mut Ctx,
  new_type: VarType,
  stack: &mut ListStack<ExprId>,
  array_dim: i32,
  bytecode: Option<&OffsetSet>,
) -> Result<ExprId> {
  let mut lst_dims = Vec::new();
  for _ in 0..array_dim.max(0) {
    lst_dims.insert(0, stack.pop()?);
  }
  new_new(ctx, new_type, lst_dims, bytecode)
}

/// `new PatternExprent(data, type, exprents)`
pub fn new_pattern(ctx: &mut Ctx, data: PatternData, var_type: VarType, exprents: Vec<ExprId>) -> Result<ExprId> {
  for e in &exprents {
    let ok = matches!(ctx.e(*e)?.kind, ExprKind::Var(_) | ExprKind::Pattern(_));
    if !ok {
      return Err(DecompError::validation("Illegal input for PatternExprent"));
    }
  }
  let bound_types = vec![None; exprents.len()];
  Ok(add(ctx, ExprKind::Pattern(Box::new(PatternExprent { data, var_type, exprents, bound_types })), None))
}

/// `new SwitchExprent(backing, type, fallthrough, standalone)`
pub fn new_switch(ctx: &mut Ctx, backing: StatId, type_: VarType, fallthrough: bool, standalone: bool) -> ExprId {
  add(ctx, ExprKind::Switch(SwitchExprent { backing, type_, fallthrough, standalone }), None)
}

/// `new SwitchHeadExprent(value, bytecode)`
pub fn new_switch_head(ctx: &mut Ctx, value: ExprId, bytecode: Option<&OffsetSet>) -> ExprId {
  add(ctx, ExprKind::SwitchHead(SwitchHeadExprent { value, case_values: Vec::new(), case_values_from: None }), bytecode)
}

/// `new VarExprent(index, varType, processor, bytecode)`
pub fn new_var(ctx: &mut Ctx, index: i32, var_type: Option<VarType>, processor: Option<VarProcId>, bytecode: Option<&OffsetSet>) -> ExprId {
  add(ctx, ExprKind::Var(VarExprent::new(index, var_type, processor)), bytecode)
}

/// `new YieldExprent(content, retType)`
pub fn new_yield(ctx: &mut Ctx, content: ExprId, ret_type: VarType) -> ExprId {
  add(ctx, ExprKind::Yield(YieldExprent { content, ret_type }), None)
}

/// `new InvocationExprent(opcode, cn, bootstrapMethod, bootstrapArguments, stack, bytecode)`
pub fn new_invocation_from_stack(
  ctx: &mut Ctx,
  opcode: i32,
  cn: &LinkConstant,
  bootstrap_method: Option<LinkConstant>,
  bootstrap_arguments: Option<Vec<Option<PooledConstant>>>,
  stack: &mut ListStack<ExprId>,
  bytecode: Option<&OffsetSet>,
) -> Result<ExprId> {
  let mut inv = InvocationExprent::empty();
  inv.name = cn.elementname.clone();
  inv.classname = cn.classname.clone().unwrap_or_default();
  inv.bootstrap_method = bootstrap_method.clone().map(Box::new);
  inv.bootstrap_arguments = bootstrap_arguments.clone();

  match opcode {
    OPC_INVOKESTATIC => inv.invocation_type = InvocationType::Static,
    OPC_INVOKESPECIAL => inv.invocation_type = InvocationType::Special,
    OPC_INVOKEVIRTUAL => inv.invocation_type = InvocationType::Virtual,
    OPC_INVOKEINTERFACE => inv.invocation_type = InvocationType::Interface,
    OPC_INVOKEDYNAMIC => {
      inv.invocation_type = InvocationType::Dynamic;
      let bm = bootstrap_method.as_ref().ok_or_else(|| DecompError::null("invokedynamic without bootstrap method"))?;
      inv.classname = bm.classname.clone().unwrap_or_default(); // dummy class name
      inv.invoke_dynamic_class_suffix = Some(format!("##Lambda_{}_{}", cn.index1, cn.index2));
    }
    OPC_LDC | OPC_LDC_W | OPC_LDC2_W => {
      inv.invocation_type = InvocationType::ConstantDynamic;
      let bm = bootstrap_method.as_ref().ok_or_else(|| DecompError::null("condy without bootstrap method"))?;
      inv.classname = bm.classname.clone().unwrap_or_default(); // dummy class name
      inv.invoke_dynamic_class_suffix = Some(format!("##Condy_{}_{}", cn.index1, cn.index2));
    }
    _ => {}
  }

  if inv.name == INIT_NAME {
    inv.functype = InvFuncType::Init;
  } else if inv.name == CLINIT_NAME {
    inv.functype = InvFuncType::Clinit;
  }

  inv.string_descriptor = cn.descriptor.clone();
  if inv.invocation_type == InvocationType::ConstantDynamic {
    inv.string_descriptor = arcstr::ArcStr::from(format!("(){}", inv.string_descriptor));
  }
  inv.descriptor = MethodDescriptor::parse(&inv.string_descriptor)?;

  for _ in 0..inv.descriptor.params.len() {
    let p = stack.pop()?;
    inv.lst_parameters.insert(0, p);
  }

  if opcode == OPC_INVOKEDYNAMIC || inv.invocation_type == InvocationType::ConstantDynamic {
    let bm = bootstrap_method.as_ref().ok_or_else(|| DecompError::null("missing bootstrap method"))?;
    let mut dynamic_invocation_type = i32::from(bm.index1);
    if let Some(args) = &bootstrap_arguments {
      if args.len() > 1 {
        // FIXME: INVOKEDYNAMIC is used not only for lambdas
        if let Some(Some(PooledConstant::Link(link))) = args.get(1) {
          dynamic_invocation_type = i32::from(link.index1);
        }
      }
    }
    if dynamic_invocation_type == CONSTANT_METHOD_HANDLE_REF_INVOKE_STATIC {
      inv.is_static = true;
    } else if let Some(first) = inv.lst_parameters.first() {
      // FIXME: remove the first parameter completely from the list. It's the object type for a virtual lambda method.
      inv.instance = Some(*first);
    }
  } else if opcode == OPC_INVOKESTATIC {
    inv.is_static = true;
  } else {
    inv.instance = Some(stack.pop()?);
  }

  Ok(add(ctx, ExprKind::Invocation(Box::new(inv)), bytecode))
}

/// Adds a fully built invocation.
pub fn add_invocation(ctx: &mut Ctx, inv: InvocationExprent, bytecode: Option<&OffsetSet>) -> ExprId {
  add(ctx, ExprKind::Invocation(Box::new(inv)), bytecode)
}
