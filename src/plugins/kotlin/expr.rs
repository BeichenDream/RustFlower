//! Ports of the Kotlin expression classes (`KFunctionExprent`, `KVarExprent`, ...): the Java
//! subclasses become an extension of the expression ([`KExpr`]) with the overridden methods.
//!
//! The constructors of the Java classes build new expressions (copying some fields of the
//! expression they replace); the replacing passes put them in place of the old ones.

use std::any::Any;
use std::sync::Arc;

use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, MethodId, NodeId};
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::ext::ExprExt;
use crate::modules::decompiler::exps::function_java::wrap_operand_string;
use crate::modules::decompiler::exps::to_java::{base_to_java, convert_string_to_java, get_precedence, to_java as expr_to_java};
use crate::modules::decompiler::exps::{constructors as cons, expr_util, helpers, invocation_java, new_java, ops, var, ExitType, ExprKind, FunctionType};
use crate::modules::decompiler::stat_edge::TYPE_BREAK;
use crate::modules::decompiler::text_types;
use crate::modules::decompiler::vars::var_processor::FinalType;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::consts::ConstValue;
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::var_type::{CodeType, TypeFamily, VarType, VARTYPE_BOOLEAN, VARTYPE_CHAR, VARTYPE_CLASS, VARTYPE_INT, VARTYPE_NULL, VARTYPE_OBJECT, VARTYPE_STRING, VARTYPE_VOID};
use crate::util::interpreter_util::make_unique_key;
use crate::util::text_buffer::TextBuffer;

use super::chooser;
use super::kstruct::{self, KElement, KType, PropertyMethod, UnsignedType};
use super::ktypes;
use super::kutils::to_valid_kotlin_identifier;
use super::metadata::flags::IS_INFIX;
use super::writer;

/// `KFunctionExprent.KFunctionType`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KFunctionType {
  None,
  Equals3,
  IfNull,
  GetKClass,
  StrTemplate,
}

/// `KVarExprent.DeclarationType`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclarationType {
  Definition,
  Usage,
  ForLoopVariable,
  ExceptionType,
}

/// `KAnnotationExprent.UseSiteTarget`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UseSiteTarget {
  File,
  Property,
  Field,
  Get,
  Set,
  Receiver,
  Param,
  SetParam,
  Delegate,
}

impl UseSiteTarget {
  fn lower_name(self) -> &'static str {
    match self {
      UseSiteTarget::File => "file",
      UseSiteTarget::Property => "property",
      UseSiteTarget::Field => "field",
      UseSiteTarget::Get => "get",
      UseSiteTarget::Set => "set",
      UseSiteTarget::Receiver => "receiver",
      UseSiteTarget::Param => "param",
      UseSiteTarget::SetParam => "setparam",
      UseSiteTarget::Delegate => "delegate",
    }
  }
}

/// The Kotlin subclass of an expression and its own fields.
#[derive(Debug, Clone)]
pub enum KExpr {
  Function { k_type: KFunctionType },
  Var { declaration_type: DeclarationType },
  Invocation { calling_data: Option<Arc<KElement>>, property_method: Option<PropertyMethod> },
  /// `constType instanceof KType ktype && ktype.isUnsignedType`
  Const { unsigned: Option<UnsignedType> },
  Field,
  Annotation { use_site_target: Option<UseSiteTarget> },
  SwitchHead,
  New { in_annotation: bool },
  Exit { lambda_name: Option<String> },
}

/// The Kotlin subclass of an expression (`ex instanceof KExprent`).
pub fn kexpr(ctx: &Ctx, id: ExprId) -> Result<Option<KExpr>> {
  Ok(ctx.e(id)?.ext.as_ref().and_then(|e| e.as_any().downcast_ref::<KExpr>()).cloned())
}

pub fn is_kexprent(ctx: &Ctx, id: ExprId) -> Result<bool> {
  Ok(kexpr(ctx, id)?.is_some())
}

fn set_kexpr(ctx: &mut Ctx, id: ExprId, k: KExpr) -> Result<()> {
  ctx.em(id)?.ext = Some(Arc::new(k));
  Ok(())
}

fn bytecode_of(ctx: &Ctx, id: ExprId) -> Result<Option<crate::util::OffsetSet>> {
  Ok(ctx.e(id)?.bytecode.clone())
}

fn add_bytecode(ctx: &Ctx, buf: &mut TextBuffer, id: ExprId) -> Result<()> {
  buf.add_bytecode_mapping_set(ctx.e(id)?.bytecode.as_ref());
  Ok(())
}

// ----------------------------------------------------------------------------
// KUtils.replaceExprent: the constructors of the Kotlin expressions
// ----------------------------------------------------------------------------

/// `KUtils.replaceExprent(ex)`: the Kotlin version of an expression, `None` for kinds without one.
pub fn replace_exprent(ctx: &mut Ctx, ex: ExprId) -> Result<Option<ExprId>> {
  if is_kexprent(ctx, ex)? {
    return Ok(Some(ex));
  }

  let r = match &ctx.e(ex)?.kind {
    ExprKind::Function(_) => {
      let t = get_expr_type(ctx, ex)?;
      k_function_from(ctx, ex, KFunctionType::None, t)?
    }
    ExprKind::Var(_) => k_var_from(ctx, ex)?,
    ExprKind::Invocation(_) => k_invocation_from(ctx, ex)?,
    ExprKind::Const(_) => k_const_from(ctx, ex)?,
    ExprKind::Field(_) => k_field_from(ctx, ex)?,
    ExprKind::Annotation(_) => k_annotation_from(ctx, ex, None)?,
    ExprKind::SwitchHead(_) => k_switch_head_from(ctx, ex)?,
    ExprKind::New(_) => k_new_from(ctx, ex)?,
    ExprKind::Exit(_) => k_exit_from(ctx, ex)?,
    _ => return Ok(None),
  };
  Ok(Some(r))
}

/// `KUtils.replaceExprents(exprs)`
pub fn replace_exprents(ctx: &mut Ctx, exprs: &[ExprId]) -> Result<Vec<ExprId>> {
  let mut res = Vec::with_capacity(exprs.len());
  for e in exprs {
    res.push(replace_exprent(ctx, *e)?.unwrap_or(*e));
  }
  Ok(res)
}

/// `new KFunctionExprent(func, kType, exprType)`
fn k_function_from(ctx: &mut Ctx, func: ExprId, k_type: KFunctionType, expr_type: VarType) -> Result<ExprId> {
  let f = ctx.e(func)?.as_function().cloned().ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))?;
  let bytecode = bytecode_of(ctx, func)?;
  let operands = replace_exprents(ctx, &f.lst_operands)?;
  let n = cons::new_function(ctx, f.func_type, operands, bytecode.as_ref());
  set_kexpr(ctx, n, KExpr::Function { k_type })?;
  if let Some(nf) = ctx.em(n)?.as_function_mut() {
    nf.implicit_type = Some(expr_type);
    nf.needs_cast = f.needs_cast;
  }
  init_equals3(ctx, n)?;
  Ok(n)
}

/// If one (or both) sides is null, Kotlin uses == instead of === for strict equality
fn init_equals3(ctx: &mut Ctx, n: ExprId) -> Result<()> {
  let (func_type, left, right) = {
    let f = ctx.e(n)?.as_function().ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))?;
    (f.func_type, f.operand(0), f.operand(1))
  };
  if func_type == FunctionType::Eq {
    let left = left?;
    let right = right?;
    if !get_expr_type(ctx, left)?.is_constant(&VARTYPE_NULL) && !get_expr_type(ctx, right)?.is_constant(&VARTYPE_NULL) {
      set_func_type_k(ctx, n, KFunctionType::Equals3)?;
    }
  }
  Ok(())
}

/// `new KFunctionExprent(FunctionType funcType, operands, bytecodeOffsets)`
pub fn new_k_function(ctx: &mut Ctx, func_type: FunctionType, operands: &[ExprId], bytecode: Option<&crate::util::OffsetSet>) -> Result<ExprId> {
  let operands = replace_exprents(ctx, operands)?;
  let n = cons::new_function(ctx, func_type, operands, bytecode);
  set_kexpr(ctx, n, KExpr::Function { k_type: KFunctionType::None })?;
  Ok(n)
}

/// `new KFunctionExprent(KFunctionType funcType, operands, bytecodeOffsets)`
pub fn new_k_function_k(ctx: &mut Ctx, k_type: KFunctionType, operands: &[ExprId], bytecode: Option<&crate::util::OffsetSet>) -> Result<ExprId> {
  let n = new_k_function(ctx, FunctionType::Other, operands, bytecode)?;
  set_kexpr(ctx, n, KExpr::Function { k_type })?;
  Ok(n)
}

/// `KFunctionExprent.setFuncType(FunctionType)`: also removes the Kotlin function type.
pub fn set_func_type(ctx: &mut Ctx, id: ExprId, func_type: FunctionType) -> Result<()> {
  if let Some(f) = ctx.em(id)?.as_function_mut() {
    f.func_type = func_type;
  }
  set_kexpr(ctx, id, KExpr::Function { k_type: KFunctionType::None })
}

/// `KFunctionExprent.setFuncType(KFunctionType)`
pub fn set_func_type_k(ctx: &mut Ctx, id: ExprId, k_type: KFunctionType) -> Result<()> {
  if let Some(f) = ctx.em(id)?.as_function_mut() {
    f.func_type = FunctionType::Other;
  }
  set_kexpr(ctx, id, KExpr::Function { k_type })
}

/// The Kotlin function type of a `KFunctionExprent`.
fn k_function_type(ctx: &Ctx, id: ExprId) -> Result<KFunctionType> {
  match kexpr(ctx, id)? {
    Some(KExpr::Function { k_type }) => Ok(k_type),
    _ => Ok(KFunctionType::None),
  }
}

/// `KFunctionExprent.getAnyFunctionType()`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnyFunctionType {
  Java(FunctionType),
  Kotlin(KFunctionType),
}

pub fn any_function_type(ctx: &Ctx, id: ExprId) -> Result<AnyFunctionType> {
  let func_type = ctx.e(id)?.as_function().map(|f| f.func_type).ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))?;
  if func_type == FunctionType::Other {
    let k_type = k_function_type(ctx, id)?;
    if k_type == KFunctionType::None {
      return Err(DecompError::illegal_state("No function type at all set!"));
    }
    return Ok(AnyFunctionType::Kotlin(k_type));
  }
  Ok(AnyFunctionType::Java(func_type))
}

/// `new KVarExprent(ex)`
fn k_var_from(ctx: &mut Ctx, ex: ExprId) -> Result<ExprId> {
  let v = ctx.e(ex)?.as_var().cloned().ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
  let declaration_type = match kexpr(ctx, ex)? {
    Some(KExpr::Var { declaration_type }) => declaration_type,
    _ => {
      if v.definition {
        DeclarationType::Definition
      } else {
        DeclarationType::Usage
      }
    }
  };
  let var_type = var::get_var_type(ctx, ex)?;
  let bytecode = bytecode_of(ctx, ex)?;
  let n = cons::new_var(ctx, v.index, Some(var_type), v.processor, bytecode.as_ref());
  if let Some(nv) = ctx.em(n)?.as_var_mut() {
    nv.stack = v.stack;
    nv.class_def = v.class_def;
    nv.version = v.version;
    // FIXME: breaks tests by replacing name with "<set-?>" (the LVT is not copied)
    nv.is_effectively_final = v.is_effectively_final;
    nv.definition = v.definition;
  }
  set_kexpr(ctx, n, KExpr::Var { declaration_type })?;
  Ok(n)
}

/// `new KVarExprent(ex)`
pub fn k_var_copy(ctx: &mut Ctx, ex: ExprId) -> Result<ExprId> {
  k_var_from(ctx, ex)
}

/// `new KConstExprent(c)`
pub fn k_const_copy(ctx: &mut Ctx, ex: ExprId) -> Result<ExprId> {
  let unsigned = match kexpr(ctx, ex)? {
    Some(KExpr::Const { unsigned }) => unsigned,
    _ => None,
  };
  let c = ctx.e(ex)?.as_const().cloned().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?;
  let bytecode = bytecode_of(ctx, ex)?;
  new_k_const(ctx, c.const_type, unsigned, c.value, c.bool_permitted, bytecode.as_ref())
}

/// `new KVarExprent(ex)` with the given declaration type (`setDeclarationType`).
pub fn new_k_var(ctx: &mut Ctx, ex: ExprId, declaration_type: DeclarationType) -> Result<ExprId> {
  let n = k_var_from(ctx, ex)?;
  set_declaration_type(ctx, n, declaration_type)?;
  Ok(n)
}

/// `KVarExprent.setDeclarationType(declarationType)`
pub fn set_declaration_type(ctx: &mut Ctx, id: ExprId, declaration_type: DeclarationType) -> Result<()> {
  set_kexpr(ctx, id, KExpr::Var { declaration_type })
}

/// The calling data of `new KInvocationExprent(expr)`.
fn invocation_calling_data(ctx: &Ctx, id: ExprId) -> Result<KExpr> {
  let (classname, name, desc) = {
    let i = ctx.e(id)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?;
    (i.classname.clone(), i.name.clone(), i.string_descriptor.clone())
  };
  let none = KExpr::Invocation { calling_data: None, property_method: None };
  let cl = match decompiler_context::struct_context().and_then(|c| c.get_class(&classname)) {
    Some(c) => c,
    None => return Ok(none),
  };

  let method = match kstruct::find_method(&cl, &name, &desc) {
    Some(m) => m,
    None => return Ok(none),
  };

  chooser::parse_metadata_for(&cl);
  Ok(KExpr::Invocation { calling_data: kstruct::kelement_of_method(&method), property_method: kstruct::property_method(&method) })
}

/// `new KInvocationExprent(expr)`: a copy of the invocation.
fn k_invocation_from(ctx: &mut Ctx, ex: ExprId) -> Result<ExprId> {
  let n = ops::copy(ctx, ex)?;
  let k = invocation_calling_data(ctx, n)?;
  set_kexpr(ctx, n, k)?;
  Ok(n)
}

/// `new KConstExprent(exprent)`
fn k_const_from(ctx: &mut Ctx, ex: ExprId) -> Result<ExprId> {
  let c = ctx.e(ex)?.as_const().cloned().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?;
  let bytecode = bytecode_of(ctx, ex)?;
  new_k_const(ctx, c.const_type, None, c.value, c.bool_permitted, bytecode.as_ref())
}

/// `new KConstExprent(new ConstExprent(constType, value, boolPermitted, bytecode))`
pub fn new_k_const(
  ctx: &mut Ctx,
  const_type: VarType,
  unsigned: Option<UnsignedType>,
  value: ConstValue,
  bool_permitted: bool,
  bytecode: Option<&crate::util::OffsetSet>,
) -> Result<ExprId> {
  let n = cons::new_const(ctx, const_type, value, bytecode)?;
  if let Some(nc) = ctx.em(n)?.as_const_mut() {
    nc.bool_permitted = bool_permitted;
  }
  set_kexpr(ctx, n, KExpr::Const { unsigned })?;
  Ok(n)
}

/// `new KFieldExprent(field)`
fn k_field_from(ctx: &mut Ctx, ex: ExprId) -> Result<ExprId> {
  let f = ctx.e(ex)?.as_field().cloned().ok_or_else(|| DecompError::class_cast("not a FieldExprent"))?;
  let bytecode = bytecode_of(ctx, ex)?;
  let n = cons::new_field(ctx, &f.name, &f.classname, f.is_static, f.instance, f.descriptor, bytecode.as_ref());
  set_kexpr(ctx, n, KExpr::Field)?;
  Ok(n)
}

/// `new KAnnotationExprent(expr, useSiteTarget)`
pub fn k_annotation_from(ctx: &mut Ctx, ex: ExprId, use_site_target: Option<UseSiteTarget>) -> Result<ExprId> {
  let a = ctx.e(ex)?.as_annotation().cloned().ok_or_else(|| DecompError::class_cast("not an AnnotationExprent"))?;
  let bytecode = bytecode_of(ctx, ex)?;
  let values = replace_exprents(ctx, &a.par_values)?;
  let n = cons::new_annotation(ctx, &a.class_name, a.par_names.clone(), values);
  ctx.em(n)?.bytecode = bytecode;
  set_kexpr(ctx, n, KExpr::Annotation { use_site_target })?;
  Ok(n)
}

/// `new KSwitchHeadExprent(ex)`
fn k_switch_head_from(ctx: &mut Ctx, ex: ExprId) -> Result<ExprId> {
  let s = ctx.e(ex)?.as_switch_head().cloned().ok_or_else(|| DecompError::class_cast("not a SwitchHeadExprent"))?;
  let bytecode = bytecode_of(ctx, ex)?;
  let n = cons::new_switch_head(ctx, s.value, bytecode.as_ref());
  if let Some(ns) = ctx.em(n)?.as_switch_head_mut() {
    // setCaseValues(ex.getCaseValues()): the same list
    ns.case_values = s.case_values;
    ns.case_values_from = s.case_values_from;
  }
  set_kexpr(ctx, n, KExpr::SwitchHead)?;
  Ok(n)
}

/// `new KNewExprent(expr)`
fn k_new_from(ctx: &mut Ctx, ex: ExprId) -> Result<ExprId> {
  let nw = ctx.e(ex)?.as_new().cloned().ok_or_else(|| DecompError::class_cast("not a NewExprent"))?;
  let bytecode = bytecode_of(ctx, ex)?;
  let n = cons::new_new(ctx, nw.new_type.clone(), nw.lst_dims.clone(), bytecode.as_ref())?;
  if let Some(nn) = ctx.em(n)?.as_new_mut() {
    nn.constructor = nw.constructor;
    nn.lst_array_elements = nw.lst_array_elements;
    nn.direct_array_init = nw.direct_array_init;
    nn.is_var_arg_param = nw.is_var_arg_param;
    nn.anonymous = nw.anonymous;
  }
  set_kexpr(ctx, n, KExpr::New { in_annotation: false })?;
  Ok(n)
}

/// `KNewExprent.setInAnnotation(inAnnotation)`
pub fn set_in_annotation(ctx: &mut Ctx, id: ExprId, in_annotation: bool) -> Result<()> {
  set_kexpr(ctx, id, KExpr::New { in_annotation })
}

/// `new KExitExprent(expr)`
fn k_exit_from(ctx: &mut Ctx, ex: ExprId) -> Result<ExprId> {
  let x = ctx.e(ex)?.as_exit().cloned().ok_or_else(|| DecompError::class_cast("not an ExitExprent"))?;
  let bytecode = bytecode_of(ctx, ex)?;
  let n = cons::new_exit(ctx, x.exit_type, x.value, x.ret_type, bytecode.as_ref(), x.method_descriptor)?;
  set_kexpr(ctx, n, KExpr::Exit { lambda_name: None })?;
  Ok(n)
}

/// `KExitExprent.setLambdaName(name)`
pub fn set_lambda_name(ctx: &mut Ctx, id: ExprId, name: &str) -> Result<()> {
  set_kexpr(ctx, id, KExpr::Exit { lambda_name: Some(name.to_string()) })
}

// ----------------------------------------------------------------------------
// the overrides
// ----------------------------------------------------------------------------

impl ExprExt for KExpr {
  fn to_java(&self, ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
    match self {
      KExpr::Function { .. } => function_to_java(ctx, id, indent),
      KExpr::Var { declaration_type } => var_to_java(ctx, id, *declaration_type),
      KExpr::Invocation { calling_data, property_method } => invocation_to_java(ctx, id, indent, calling_data.as_deref(), *property_method),
      KExpr::Const { unsigned } => const_to_java(ctx, id, indent, *unsigned),
      KExpr::Field => field_to_java(ctx, id, indent),
      KExpr::Annotation { use_site_target } => annotation_to_java(ctx, id, indent, *use_site_target),
      KExpr::SwitchHead => switch_head_to_java(ctx, id, indent),
      KExpr::New { in_annotation } => new_to_java(ctx, id, indent, *in_annotation),
      KExpr::Exit { lambda_name } => exit_to_java(ctx, id, indent, lambda_name.as_deref()),
    }
  }

  fn precedence(&self, ctx: &mut Ctx, _id: ExprId) -> Result<Option<i32>> {
    match self {
      KExpr::Function { k_type } => Ok(match k_type {
        KFunctionType::Equals3 => Some(6),
        KFunctionType::IfNull => Some(11),
        KFunctionType::GetKClass => Some(1),
        KFunctionType::StrTemplate => Some(FunctionType::StrConcat.precedence()),
        KFunctionType::None => None,
      }),
      KExpr::Invocation { calling_data: Some(cd), .. } => {
        if let KElement::Function(function) = &**cd {
          if IS_INFIX.get(function.flags) {
            return Ok(Some(9));
          }
        }
        let _ = ctx;
        Ok(None)
      }
      // Kotlin treats constructors as not much more than slightly fancy functions
      KExpr::New { .. } => Ok(Some(0)),
      _ => Ok(None),
    }
  }

  fn expr_type(&self, ctx: &Ctx, id: ExprId) -> Result<Option<VarType>> {
    match self {
      KExpr::Function { k_type } => Ok(match k_type {
        KFunctionType::Equals3 => Some(VARTYPE_BOOLEAN),
        KFunctionType::IfNull => {
          let (p1, p2) = {
            let f = ctx.e(id)?.as_function().ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))?;
            (f.operand(0)?, f.operand(1)?)
          };
          let supertype = VarType::join(&get_expr_type(ctx, p1)?, &get_expr_type(ctx, p2)?);

          // TODO: Needs a better default!
          Some(supertype.unwrap_or(VARTYPE_OBJECT))
        }
        KFunctionType::GetKClass => Some(VARTYPE_CLASS),
        KFunctionType::StrTemplate => Some(VARTYPE_STRING),
        KFunctionType::None => None,
      }),
      _ => Ok(None),
    }
  }

  fn var_name(&self, _ctx: &Ctx, _id: ExprId, name: String) -> Result<String> {
    match self {
      KExpr::Var { .. } => {
        if name.starts_with("this@") || name == "this" {
          return Ok(name);
        }
        Ok(to_valid_kotlin_identifier(Some(&name)).unwrap_or_default())
      }
      _ => Ok(name),
    }
  }

  fn copied(&self, ctx: &mut Ctx, original: ExprId, copy: ExprId) -> Result<ExprId> {
    match self {
      // new KFunctionExprent((FunctionExprent) super.copy(), kType, getExprType())
      KExpr::Function { k_type } => {
        let t = get_expr_type(ctx, original)?;
        k_function_from(ctx, copy, *k_type, t)
      }
      // new KVarExprent((VarExprent) super.copy())
      KExpr::Var { .. } => k_var_from(ctx, copy),
      // new KInvocationExprent(this)
      KExpr::Invocation { .. } => {
        let k = invocation_calling_data(ctx, copy)?;
        set_kexpr(ctx, copy, k)?;
        Ok(copy)
      }
      // new KNewExprent((NewExprent) super.copy())
      KExpr::New { .. } => k_new_from(ctx, copy),
      // new KExitExprent((ExitExprent) super.copy())
      KExpr::Exit { .. } => k_exit_from(ctx, copy),
      // no copy() override: the copy is the Java expression
      _ => Ok(copy),
    }
  }

  fn as_any(&self) -> &dyn Any {
    self
  }
}

fn operands(ctx: &Ctx, id: ExprId) -> Result<Vec<ExprId>> {
  ctx.e(id)?.as_function().map(|f| f.lst_operands.clone()).ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))
}

fn operand_at(ops: &[ExprId], i: usize) -> Result<ExprId> {
  ops.get(i).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i, ops.len())))
}

fn wrap(ctx: &mut Ctx, this: ExprId, expr: ExprId, eq: bool, indent: i32) -> Result<TextBuffer> {
  wrap_operand_string(ctx, this, expr, eq, indent, false)
}

fn binary(ctx: &mut Ctx, id: ExprId, buf: &mut TextBuffer, op: &str, indent: i32) -> Result<()> {
  let ops = operands(ctx, id)?;
  let l = wrap(ctx, id, operand_at(&ops, 0)?, true, indent)?;
  let r = wrap(ctx, id, operand_at(&ops, 1)?, true, indent)?;
  buf.append_buffer(l)?.append(op).append_buffer(r)?;
  Ok(())
}

/// `KFunctionExprent.optimizeType()`
fn optimize_type(ctx: &mut Ctx, id: ExprId) -> Result<()> {
  if any_function_type(ctx, id)? == AnyFunctionType::Kotlin(KFunctionType::Equals3) {
    let ops = operands(ctx, id)?;
    let l = operand_at(&ops, 0)?;
    let r = operand_at(&ops, 1)?;

    if get_expr_type(ctx, l)?.type_family != TypeFamily::Object || get_expr_type(ctx, r)?.type_family != TypeFamily::Object {
      set_func_type(ctx, id, FunctionType::Eq)?;
    }
  }
  Ok(())
}

/// `KFunctionExprent.toJava(indent)`
fn function_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();
  add_bytecode(ctx, &mut buf, id)?;

  optimize_type(ctx, id)?;

  let lst_operands = operands(ctx, id)?;
  let func_type = ctx.e(id)?.as_function().map(|f| f.func_type).ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))?;

  match func_type {
    FunctionType::Other => {
      match k_function_type(ctx, id)? {
        KFunctionType::Equals3 => {
          binary(ctx, id, &mut buf, " === ", indent)?;
          return Ok(buf);
        }
        KFunctionType::IfNull => {
          binary(ctx, id, &mut buf, " ?: ", indent)?;
          return Ok(buf);
        }
        KFunctionType::GetKClass => {
          let operand = operand_at(&lst_operands, 0)?;
          match &ctx.e(operand)?.kind {
            ExprKind::Var(_) => {
              if var::get_var_type(ctx, operand)? != VARTYPE_CLASS {
                return Err(DecompError::illegal_argument("Variable accessing KClass is not a Class"));
              }
              let v = expr_to_java(ctx, operand, 0)?;
              buf.append_buffer(v)?.append(".kotlin");
              return Ok(buf);
            }
            ExprKind::Const(c) => {
              let value = const_value_string(&c.value);
              let t = VarType::from_signature_cl(&value, !value.starts_with('['))?;
              let s = ktypes::get_kotlin_type(ctx, Some(&t))?;
              buf.append(&s);
            }
            ExprKind::Field(f) => {
              let primitive_type = f.classname.clone();
              let t = VarType::from_signature_cl(&primitive_type, true)?;
              let s = ktypes::get_kotlin_type(ctx, Some(&t))?;
              buf.append(&s);
            }
            _ => {
              // TODO: can end up being 'this.getClass()::class'!
              let o = expr_to_java(ctx, operand, 0)?;
              buf.append_buffer(o)?;
            }
          }
          buf.append("::class");
          return Ok(buf);
        }
        KFunctionType::StrTemplate => {
          buf.append_char('"');
          for expr in lst_operands {
            match ctx.e(expr)?.kind.clone() {
              ExprKind::Const(c) => {
                // Strings can be directly placed into the resulting string, but other constants are a little more touchy.
                // Kotlin will inline any primitive constants. If any are found, warn on the presence of such cases as that
                // implies that either the compiler or decompiler is not working as expected.
                if c.const_type == VARTYPE_STRING {
                  let ascii = decompiler_context::get_option(prefs::ASCII_STRING_CHARACTERS);
                  let s = match &c.value {
                    ConstValue::Str(s) => s.clone(),
                    _ => return Err(DecompError::class_cast("string constant without String value")),
                  };
                  let value = convert_string_to_java(&s, ascii);
                  buf.append(&value.replace('$', "\\$"));
                } else if c.const_type == VARTYPE_CHAR {
                  // The compiler uses `StringBuilder.append(char)` on single characters when using StringBuilder
                  // instead of makeConcatWithConstants. Inline the character directly - intentional behavior.
                  let v = match &c.value {
                    ConstValue::Int(i) => *i,
                    _ => return Err(DecompError::class_cast("char constant without Integer value")),
                  };
                  buf.append_units(&[v as u16]);
                } else {
                  if VarType::is_primitive(&c.const_type) {
                    decompiler_context::log(&format!("Primitive constant type in string concatenation: {}", c.const_type), Severity::Warn);
                  }
                  let t = expr_to_java(ctx, expr, indent)?;
                  buf.append("${").append_buffer(t)?.append("}");
                }
              }
              ExprKind::Var(_) => {
                let t = expr_to_java(ctx, expr, indent)?;
                buf.append("$").append_buffer(t)?;
              }
              _ => {
                let t = expr_to_java(ctx, expr, indent)?;
                buf.append("${").append_buffer(t)?.append("}");
              }
            }
          }
          buf.append_char('"');
          return Ok(buf);
        }
        KFunctionType::None => {}
      }

      Err(DecompError::illegal_state("Unknown function type: NONE"))
    }
    FunctionType::Ternary => {
      let condition = operand_at(&lst_operands, 0)?;
      let if_true = operand_at(&lst_operands, 1)?;
      let if_false = operand_at(&lst_operands, 2)?;

      let cond_is_instanceof = is_kexprent(ctx, condition)? && ctx.e(condition)?.is_function_type(FunctionType::Instanceof);
      let true_is_cast = is_kexprent(ctx, if_true)? && ctx.e(if_true)?.is_function_type(FunctionType::Cast);
      if cond_is_instanceof && true_is_cast && get_expr_type(ctx, if_false)?.is_constant(&VARTYPE_NULL) {
        // Safe cast
        let cast_ops = operands(ctx, if_true)?;
        let a = expr_to_java(ctx, operand_at(&cast_ops, 0)?, indent)?;
        buf.append_buffer(a)?;
        buf.append(" as? ");
        let b = expr_to_java(ctx, operand_at(&cast_ops, 1)?, indent)?;
        buf.append_buffer(b)?;
        return Ok(buf);
      }

      buf.push_newline_group(indent, 1);
      buf.append("if (");
      let c = wrap(ctx, id, condition, true, indent)?;
      buf.append_buffer(c)?.append(")").append_possible_newline_str(" ");
      let t = wrap(ctx, id, if_true, true, indent)?;
      buf.append_buffer(t)?.append_possible_newline_str(" ").append("else").append_possible_newline_str(" ");
      let f = wrap(ctx, id, if_false, true, indent)?;
      buf.append_buffer(f)?;
      buf.pop_newline_group()?;

      Ok(buf)
    }
    FunctionType::Instanceof => {
      binary(ctx, id, &mut buf, " is ", indent)?;
      Ok(buf)
    }
    FunctionType::BoolNot => {
      // Special cases for `is` and `!is`
      // TODO: do the same for `in` and `!in`
      let op0 = operand_at(&lst_operands, 0)?;
      if is_kexprent(ctx, op0)? && ctx.e(op0)?.is_function_type(FunctionType::Instanceof) {
        let inner = operands(ctx, op0)?;
        // `this.wrapOperandString(...)`: the precedence of the negation decides the parentheses
        let a = wrap(ctx, id, operand_at(&inner, 0)?, true, indent)?;
        let b = wrap(ctx, id, operand_at(&inner, 1)?, true, indent)?;
        buf.append_buffer(a)?.append(" !is ").append_buffer(b)?;
        return Ok(buf);
      }
      let base = base_to_java(ctx, id, indent)?;
      buf.append_buffer(base)?;
      Ok(buf)
    }
    FunctionType::Cast => {
      let needs_cast = ctx.e(id)?.as_function().map(|f| f.needs_cast).unwrap_or(false);
      let op0 = operand_at(&lst_operands, 0)?;
      if !needs_cast {
        let a = expr_to_java(ctx, op0, indent)?;
        buf.append_buffer(a)?;
        return Ok(buf);
      }
      let a = wrap(ctx, id, op0, true, indent)?;
      buf.append_buffer(a)?.append(" as ");
      let b = expr_to_java(ctx, operand_at(&lst_operands, 1)?, indent)?;
      buf.append_buffer(b)?;
      Ok(buf)
    }
    FunctionType::BitNot => {
      let a = wrap(ctx, id, operand_at(&lst_operands, 0)?, true, indent)?;
      buf.append_buffer(a)?.append(".inv()");
      Ok(buf)
    }
    FunctionType::And => {
      // Bitwise AND
      binary(ctx, id, &mut buf, " and ", indent)?;
      Ok(buf)
    }
    FunctionType::Or => {
      binary(ctx, id, &mut buf, " or ", indent)?;
      Ok(buf)
    }
    FunctionType::Xor => {
      binary(ctx, id, &mut buf, " xor ", indent)?;
      Ok(buf)
    }
    FunctionType::Shl => {
      binary(ctx, id, &mut buf, " shl ", indent)?;
      Ok(buf)
    }
    FunctionType::Shr => {
      binary(ctx, id, &mut buf, " shr ", indent)?;
      Ok(buf)
    }
    FunctionType::Ushr => {
      binary(ctx, id, &mut buf, " ushr ", indent)?;
      Ok(buf)
    }
    _ => {
      let base = base_to_java(ctx, id, indent)?;
      buf.append_buffer(base)?;
      Ok(buf)
    }
  }
}

/// `constExprent.getValue().toString()`
fn const_value_string(v: &ConstValue) -> String {
  match v {
    ConstValue::None => "null".to_string(),
    ConstValue::Int(i) => i.to_string(),
    ConstValue::Long(l) => l.to_string(),
    ConstValue::Float(f) => crate::util::java_fmt::float_to_string(*f),
    ConstValue::Double(d) => crate::util::java_fmt::double_to_string(*d),
    ConstValue::Str(s) => s.to_string(),
  }
}

/// `KVarExprent.toJava(indent)`
fn var_to_java(ctx: &mut Ctx, id: ExprId, declaration_type: DeclarationType) -> Result<TextBuffer> {
  let mut buffer = TextBuffer::new();

  add_bytecode(ctx, &mut buffer, id)?;

  if declaration_type == DeclarationType::Definition {
    let v = ctx.e(id)?.as_var().cloned().ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
    let is_final = v.is_effectively_final
      || match v.processor {
        Some(p) => ctx.varproc(p)?.get_var_final(v.var_version_pair()) != FinalType::NonFinal,
        None => false,
      };

    buffer.append(if is_final { "val " } else { "var " });
  }

  let name = var::get_name(ctx, id)?;
  buffer.append(&name);

  if declaration_type == DeclarationType::Definition || declaration_type == DeclarationType::ExceptionType {
    buffer.append(": ");
    let t = var::get_definition_var_type(ctx, id)?;
    let s = ktypes::get_kotlin_type(ctx, Some(&t))?;
    buffer.append(&s);
  }

  Ok(buffer)
}

/// `KConstExprent.toJava(indent)`
fn const_to_java(ctx: &mut Ctx, id: ExprId, indent: i32, unsigned: Option<UnsignedType>) -> Result<TextBuffer> {
  let c = ctx.e(id)?.as_const().cloned().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?;
  if matches!(c.value, ConstValue::None) {
    if c.const_type == VARTYPE_NULL {
      return base_to_java(ctx, id, indent);
    }

    let mut buf = TextBuffer::new();
    add_bytecode(ctx, &mut buf, id)?;
    let s = ktypes::get_kotlin_type(ctx, Some(&c.const_type))?;
    buf.append(&s);
    return Ok(buf);
  }

  if c.const_type == VARTYPE_CLASS {
    let mut buf = TextBuffer::new();
    add_bytecode(ctx, &mut buf, id)?;

    let value = const_value_string(&c.value);
    let t = VarType::from_signature_cl(&value, !value.starts_with('['))?;
    text_types::append_cast_type_name(ctx, &mut buf, &t)?;
    buf.append("::class.java");
    if expr_util::primitive_type_of_box(&value).is_some() {
      buf.append("ObjectType"); // Primitive boxes require javaObjectType
    }
    return Ok(buf);
  } else if let Some(u) = unsigned {
    let mut buf = TextBuffer::new();
    add_bytecode(ctx, &mut buf, id)?;
    let int_value = || -> Result<i32> {
      match &c.value {
        ConstValue::Int(i) => Ok(*i),
        _ => Err(DecompError::class_cast("constant value is no Integer")),
      }
    };
    match u {
      UnsignedType::ULong => {
        let l = match &c.value {
          ConstValue::Long(l) => *l,
          _ => return Err(DecompError::class_cast("constant value is no Long")),
        };
        buf.append(&(l as u64).to_string()).append("uL");
      }
      UnsignedType::UByte => {
        buf.append(&(int_value()? & 0xff).to_string()).append("u");
      }
      UnsignedType::UShort => {
        buf.append(&(int_value()? & 0xffff).to_string()).append("u");
      }
      UnsignedType::UInt => {
        buf.append(&(int_value()? as u32).to_string()).append("u");
      }
    }
    return Ok(buf);
  }

  base_to_java(ctx, id, indent)
}

/// `KExitExprent.toJava(indent)`
fn exit_to_java(ctx: &mut Ctx, id: ExprId, indent: i32, lambda_name: Option<&str>) -> Result<TextBuffer> {
  let x = ctx.e(id)?.as_exit().cloned().ok_or_else(|| DecompError::class_cast("not an ExitExprent"))?;
  if x.exit_type == ExitType::Throw {
    return base_to_java(ctx, id, indent);
  }

  if ctx.cur.method.is_some() {
    let mut buf = TextBuffer::new();

    if let Some(name) = lambda_name {
      buf.append("return@").append(name);
      if x.ret_type == VARTYPE_VOID || x.ret_type == KType::unit().var_type {
        return Ok(buf);
      }
      buf.append(" ");
    }

    //TODO check if not casting ever breaks something
    let value = x.value.ok_or_else(|| DecompError::null("return without value"))?;
    let v = expr_to_java(ctx, value, indent)?;
    buf.append_buffer(v)?;
    return Ok(buf);
  }

  base_to_java(ctx, id, indent)
}

/// `KFieldExprent.toJava(indent)`
fn field_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let f = ctx.e(id)?.as_field().cloned().ok_or_else(|| DecompError::class_cast("not a FieldExprent"))?;
  let mut buf = TextBuffer::new();

  if f.name == "TYPE" && expr_util::primitive_type_of_box(&f.classname).is_some() {
    add_bytecode(ctx, &mut buf, id)?;
    let t = VarType::from_signature_cl(&f.classname, true)?;
    let s = ktypes::get_kotlin_type(ctx, Some(&t))?;
    buf.append(&s);
    buf.append("::class.javaPrimitiveType");
    return Ok(buf);
  }
  if f.name == "INSTANCE" {
    let cl = match decompiler_context::struct_context().and_then(|c| c.get_class(&f.classname)) {
      Some(c) => c,
      None => return base_to_java(ctx, id, indent),
    };

    chooser::parse_metadata_for(&cl);

    let kt_data = match kstruct::kelement_of_class(&cl) {
      Some(k) => k,
      None => return base_to_java(ctx, id, indent),
    };

    match &*kt_data {
      KElement::Class(cls) => {
        if cls.proto.companion_object_name.is_some() {
          let name = match &cls.resolver {
            None => cl.qualified_name.clone(),
            Some(r) => r.resolve(cls.proto.companion_object_name())?,
          };
          let short = ctx.get_short_name(&cl.qualified_name)?;
          buf.append_class(&short, false, &name);
          add_bytecode(ctx, &mut buf, id)?;
          return Ok(buf);
        }
      }
      KElement::Function(function) => {
        let node = ctx.class_node(&f.classname).ok_or_else(|| DecompError::null("class node of the lambda"))?;
        let wrapper = ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("wrapper of the lambda class"))?;
        let method = writer::method_of(ctx, wrapper, function.method.as_ref())?;

        buf.append("{");

        let mut index = 0;
        for param in &function.parameters {
          if index > 0 {
            buf.append(", ");
          } else {
            buf.append(" ");
          }
          let class_name = function.class_name.as_deref().ok_or_else(|| DecompError::null("function without class"))?;
          let mref = function.method.as_ref().ok_or_else(|| DecompError::null("function without method"))?;
          buf.append_variable(&param.name, true, true, class_name, &mref.name, &mref.desc, index, &param.name);
          index += param.type_.var_type.stack_size;
        }

        if !function.parameters.is_empty() {
          buf.append(" ->");
        }

        buf.append_line_separator();

        // `method.decompileError` (the JVM message names the local of the Java build)
        let method = method.ok_or_else(|| DecompError::null("Cannot read field \"decompileError\" because \"<local8>\" is null"))?;
        let outer_method = ctx.cur.method;
        // the body of the lambda class (possibly of another top-level class)
        let r = writer::in_node_arena(ctx, node, |ctx| -> Result<()> {
          if ctx.method(method)?.decompile_error.is_none() {
            if let Some(root) = ctx.method(method)?.root {
              ctx.cur.method = Some(method);
              let mut body = crate::modules::decompiler::stats::to_java::to_java(ctx, root, indent + 1)?;
              body.add_bytecode_mapping_set(super::kutils::dummy_exit_bytecode(ctx, root)?.as_ref());
              let mt = ctx.method(method)?.method_struct.clone();
              buf.append_buffer_with(body, Some(&cl.qualified_name), Some(&make_unique_key(&mt.name, &mt.descriptor)))?;
            }
          }
          Ok(())
        });
        ctx.cur.method = outer_method;
        r?;

        if ctx.method(method)?.decompile_error.is_some() {
          writer::dump_error(ctx, &mut buf, method, indent + 1)?;
        }

        buf.append_indent(indent).append("}");
        add_bytecode(ctx, &mut buf, id)?;
        return Ok(buf);
      }
      KElement::FunctionReference => {
        let node = ctx.class_node(&f.classname).ok_or_else(|| DecompError::null("class node of the function reference"))?;
        let bytecode = bytecode_of(ctx, id)?;
        if let Some(buffer) = writer::stringify_reference(ctx, indent, node, bytecode.as_ref(), None)? {
          return Ok(buffer);
        }
      }
      _ => {}
    }
  }
  base_to_java(ctx, id, indent)
}

/// `KSwitchHeadExprent.toJava(indent)`
fn switch_head_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let value = ctx.e(id)?.as_switch_head().map(|s| s.value).ok_or_else(|| DecompError::class_cast("not a SwitchHeadExprent"))?;
  let mut buf = TextBuffer::new();

  let v = expr_to_java(ctx, value, indent)?;
  buf.append_buffer(v)?.enclose("when (", ")");
  buf.add_start_bytecode_mapping_set(ctx.e(id)?.bytecode.as_ref());

  Ok(buf)
}

/// `KAnnotationExprent.toJava(indent)`
fn annotation_to_java(ctx: &mut Ctx, id: ExprId, indent: i32, use_site_target: Option<UseSiteTarget>) -> Result<TextBuffer> {
  let a = ctx.e(id)?.as_annotation().cloned().ok_or_else(|| DecompError::class_cast("not an AnnotationExprent"))?;
  let mut buffer = TextBuffer::new();
  add_bytecode(ctx, &mut buffer, id)?;

  buffer.append_indent(indent).append_char('@');

  if let Some(t) = use_site_target {
    buffer.append(t.lower_name()).append_char(':');
  }

  let t = VarType::from_signature_cl(&a.class_name, true)?;
  let s = ktypes::get_kotlin_type(ctx, Some(&t))?;
  buffer.append(&s);

  match a.annotation_type() {
    crate::modules::decompiler::exps::AnnotationType::SingleElement => {
      buffer.append_char('(').append_possible_newline();
      let v = a.par_values.first().copied().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
      write_annotation_value(ctx, v, &mut buffer)?;
      buffer.append_char(')');
    }
    crate::modules::decompiler::exps::AnnotationType::Normal => {
      buffer.append_char('(').append_possible_newline();
      let mut first = true;
      for i in 0..a.par_values.len() {
        if first {
          first = false;
        } else {
          buffer.append(",").append_possible_newline_str(" ");
        }
        let name = a.par_names.get(i).cloned().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
        buffer.append(&name).append(" = ");
        let v = a.par_values.get(i).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
        write_annotation_value(ctx, v, &mut buffer)?;
      }
      buffer.append_char(')');
    }
    crate::modules::decompiler::exps::AnnotationType::Marker => {}
  }

  Ok(buffer)
}

/// `KAnnotationExprent.writeAnnotationValue(expr, buffer)`
pub fn write_annotation_value(ctx: &mut Ctx, expr: ExprId, buffer: &mut TextBuffer) -> Result<()> {
  let _g = crate::util::depth::guard()?;
  match ctx.e(expr)?.kind.clone() {
    ExprKind::Field(f) => {
      // Enum value
      let t = VarType::from_signature_cl(&f.classname, true)?;
      ctx.get_short_name_imported(&f.classname, true)?;

      let s = ktypes::get_kotlin_type(ctx, Some(&t))?;
      buffer.append(&s).append(".").append(&f.name);
    }
    ExprKind::New(n) => {
      // Array value
      buffer.append_char('[');
      let mut first = true;
      for e in n.lst_array_elements {
        if first {
          first = false;
        } else {
          buffer.append(", ");
        }
        write_annotation_value(ctx, e, buffer)?;
      }
      buffer.append_char(']');
    }
    ExprKind::Annotation(a) => {
      buffer.append_char('@');
      let t = VarType::from_signature_cl(&a.class_name, true)?;
      let s = ktypes::get_kotlin_type(ctx, Some(&t))?;
      buffer.append(&s);

      match a.annotation_type() {
        crate::modules::decompiler::exps::AnnotationType::SingleElement => {
          buffer.append_char('(');
          let v = a.par_values.first().copied().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
          write_annotation_value(ctx, v, buffer)?;
          buffer.append_char(')');
        }
        crate::modules::decompiler::exps::AnnotationType::Normal => {
          buffer.append_char('(');
          let mut first = true;
          for i in 0..a.par_values.len() {
            if first {
              first = false;
            } else {
              buffer.append(", ");
            }
            let name = a.par_names.get(i).cloned().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
            buffer.append(&name).append(" = ");
            let v = a.par_values.get(i).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
            write_annotation_value(ctx, v, buffer)?;
          }
          buffer.append_char(')');
        }
        crate::modules::decompiler::exps::AnnotationType::Marker => {}
      }
    }
    ExprKind::Const(c) => {
      if c.const_type == VARTYPE_CLASS {
        let value = match &c.value {
          ConstValue::Str(s) => s.clone(),
          _ => return Err(DecompError::class_cast("class constant without String value")),
        };
        let t = VarType::from_signature_cl(&value, true)?;
        ctx.get_short_name_imported(&value, true)?;
        let s = ktypes::get_kotlin_type(ctx, Some(&t))?;
        buffer.append(&s).append("::class");
      } else {
        let t = expr_to_java(ctx, expr, 0)?;
        buffer.append_buffer(t)?;
      }
    }
    _ => {}
  }
  Ok(())
}

/// `KInvocationExprent.toJava(indent)`
fn invocation_to_java(ctx: &mut Ctx, id: ExprId, indent: i32, calling_data: Option<&KElement>, property_method: Option<PropertyMethod>) -> Result<TextBuffer> {
  let inv = ctx.e(id)?.as_invocation().cloned().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?;
  if let Some(KElement::Property(property)) = calling_data {
    let property_method = property_method.ok_or_else(|| DecompError::null("property method of a property accessor"))?;

    let mut buf = TextBuffer::new();
    add_bytecode(ctx, &mut buf, id)?;
    if let Some(instance) = inv.instance {
      let mut instance_buf = expr_to_java(ctx, instance, indent)?;
      if get_precedence(ctx, instance)? > get_precedence(ctx, id)? {
        instance_buf.enclose("(", ")");
      }
      buf.append_buffer(instance_buf)?.append_char('.');
    }
    buf.append(&property.name);
    if property_method == PropertyMethod::Setter {
      buf.append(" = ");
      let new_value = inv.param(0)?;
      let v = expr_to_java(ctx, new_value, indent)?;
      buf.append_buffer(v)?;
    }
    return Ok(buf);
  }

  if let Some(KElement::Function(function)) = calling_data {
    if IS_INFIX.get(function.flags) {
      let mut buf = TextBuffer::new();
      add_bytecode(ctx, &mut buf, id)?;
      let is_extension_function = function.receiver_type.is_some();
      let instance = if is_extension_function { inv.param(0)? } else { inv.instance.ok_or_else(|| DecompError::null("infix call without instance"))? };
      let arg = if is_extension_function { inv.param(1)? } else { inv.param(0)? };
      let mut instance_buf = expr_to_java(ctx, instance, indent)?;
      if get_precedence(ctx, instance)? > get_precedence(ctx, id)? {
        instance_buf.enclose("(", ")");
      }
      buf.append_buffer(instance_buf)?.append(" ").append(&function.name).append(" ");
      let a = expr_to_java(ctx, arg, indent)?;
      buf.append_buffer(a)?;
      return Ok(buf);
    }
  }

  if ktypes::is_function_type(&VarType::from_signature_cl(&inv.classname, true)?)? {
    let mut buf = TextBuffer::new();
    let instance = inv.instance.ok_or_else(|| DecompError::null("function invocation without instance"))?;
    let mut instance_buf = expr_to_java(ctx, instance, indent)?;
    if get_precedence(ctx, instance)? > get_precedence(ctx, id)? {
      instance_buf.enclose("(", ")");
    }
    buf.append_buffer(instance_buf)?;
    let desc = inv.descriptor.to_string();
    if inv.lst_parameters.is_empty() {
      buf.append_method("()", false, &inv.classname, &inv.name, &desc);
      add_bytecode(ctx, &mut buf, id)?;
      return Ok(buf);
    }

    buf.append_method("(", false, &inv.classname, &inv.name, &desc);
    let params = invocation_java::append_param_list(ctx, id, indent)?;
    buf.append_buffer(params)?;
    buf.append_method(")", false, &inv.classname, &inv.name, &desc);
    add_bytecode(ctx, &mut buf, id)?;
    return Ok(buf);
  }

  base_to_java(ctx, id, indent)
}

/// `KNewExprent.toJava(indent)`
fn new_to_java(ctx: &mut Ctx, id: ExprId, indent: i32, in_annotation: bool) -> Result<TextBuffer> {
  let nw = ctx.e(id)?.as_new().cloned().ok_or_else(|| DecompError::class_cast("not a NewExprent"))?;
  let bytecode = bytecode_of(ctx, id)?;
  let mut buf = TextBuffer::new();
  let node = ctx.class_node(nw.new_type.val());
  if let Some(node) = node {
    let cs = ctx.node(node)?.class_struct.clone();
    if chooser::is_language(&cs) {
      let kt_data = kstruct::kelement_of_class(&cs);
      if let Some(KElement::FunctionReference) = kt_data.as_deref() {
        let constructor = nw.constructor.ok_or_else(|| DecompError::null("function reference without constructor"))?;
        let receiver = ctx.e(constructor)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?.param(0)?;
        if let Some(r) = writer::stringify_reference(ctx, indent, node, bytecode.as_ref(), Some(receiver))? {
          return Ok(r);
        }
      }

      if ctx.node(node)?.type_ == NodeType::Local && matches!(kt_data.as_deref(), Some(KElement::Class(_))) {
        // Work around the Java-targeted anonymous class verification
        ctx.node_mut(node)?.type_ = NodeType::Anonymous;
        buf.add_bytecode_mapping_set(bytecode.as_ref());
        writer::write_class_of(ctx, node, &mut buf, indent)?;
        return Ok(buf);
      }
    }
  }

  if nw.lambda {
    let outer_wrapper = ctx.cur.method;
    let r = new_lambda_to_java(ctx, &mut buf, node, indent);
    ctx.cur.method = outer_wrapper;
    if r? {
      return Ok(buf);
    }
  } else if nw.anonymous {
    buf.add_bytecode_mapping_set(bytecode.as_ref());
    let node = node.ok_or_else(|| DecompError::null("class node of the anonymous class"))?;
    writer::write_class_of(ctx, node, &mut buf, indent)?;
    return Ok(buf);
  }

  if nw.new_type.array_dim == 0 {
    if !nw.enum_const {
      let mut type_name = ktypes::get_kotlin_type(ctx, Some(&nw.new_type))?;

      if let Some(constructor) = nw.constructor {
        let params = ctx.e(constructor)?.as_invocation().map(|i| i.lst_parameters.clone()).ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?;
        if let Some(enclosing) = new_java::get_qualified_new_instance(ctx, nw.new_type.val(), &params, indent)? {
          buf.append_buffer(enclosing)?.append_char('.');
          let new_node = ctx.class_node(nw.new_type.val());
          type_name = match new_node {
            Some(n) => ctx.node(n)?.simple_name.clone().unwrap_or_else(|| "null".to_string()),
            None => match type_name.rfind('.') {
              Some(i) => type_name.get(i + 1..).unwrap_or("").to_string(),
              None => type_name,
            },
          };
        }
      }

      text_types::append_type_name_str(ctx, &mut buf, &type_name, &nw.new_type)?;
    }

    if let Some(constructor) = nw.constructor {
      let (param_count, generic_args) = {
        let i = ctx.e(constructor)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?;
        (i.lst_parameters.len(), i.generic_args.clone())
      };
      if !nw.enum_const || param_count > 2 {
        crate::modules::decompiler::exps::to_java::append_parameters(ctx, &mut buf, &generic_args)?;
        let params = invocation_java::append_param_list(ctx, constructor, indent)?;
        buf.append("(").append_buffer(params)?.append_char(')');
      }
    }
  } else if nw.is_var_arg_param {
    let mut first = true;
    for element in &nw.lst_array_elements {
      if !first {
        buf.append(",").append_possible_newline_str(" ");
      }
      let e = expr_to_java(ctx, *element, indent)?;
      buf.append_buffer(e)?;
      first = false;
    }
  } else if in_annotation {
    buf.append_char('[');
    buf.push_newline_group(indent, 1);
    buf.append_possible_newline();
    let mut first = true;
    for element in &nw.lst_array_elements {
      if !first {
        buf.append(",").append_possible_newline_str(" ");
      }
      if matches!(kexpr(ctx, *element)?, Some(KExpr::New { .. })) {
        set_in_annotation(ctx, *element, true)?;
      }
      let e = expr_to_java(ctx, *element, indent)?;
      buf.append_buffer(e)?;
      first = false;
    }
    buf.append_possible_newline_alt("", true);
    buf.pop_newline_group()?;
    buf.append_char(']');
  } else if nw.lst_array_elements.is_empty() {
    //TODO there should never be a multi-dimension new array created here - check if the handling is necessary
    let dims = nw.new_type.array_dim;
    for i in 0..(dims - 1).max(0) {
      buf.append("Array(");
      let dim = nw.lst_dims.get(i as usize).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
      if matches!(ctx.e(dim)?.kind, ExprKind::Const(_)) {
        helpers::adjust_const_type(ctx, dim, &VARTYPE_INT)?;
      }
      let d = expr_to_java(ctx, dim, indent)?;
      buf.append_buffer(d)?;
      buf.append(") {");
      buf.push_newline_group(indent, 1);
      buf.append_possible_newline_str(" ");
    }

    buf.append(match nw.new_type.resize_array_dim(0).type_ {
      CodeType::Boolean => "BooleanArray",
      CodeType::Byte => "ByteArray",
      CodeType::Short => "ShortArray",
      CodeType::Char => "CharArray",
      CodeType::Int => "IntArray",
      CodeType::Float => "FloatArray",
      CodeType::Long => "LongArray",
      CodeType::Double => "DoubleArray",
      _ => "arrayOfNulls",
    })
    .append_char('(');

    let last = usize::try_from(dims - 1).ok().and_then(|i| nw.lst_dims.get(i).copied()).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", dims - 1)))?;
    if matches!(ctx.e(last)?.kind, ExprKind::Const(_)) {
      helpers::adjust_const_type(ctx, last, &VARTYPE_INT)?;
    }
    let d = expr_to_java(ctx, last, indent)?;
    buf.append_buffer(d)?.append_char(')');

    for _ in 0..(dims - 1).max(0) {
      buf.append_possible_newline_alt(" ", true);
      buf.pop_newline_group()?;
      buf.append_char('}');
    }
  } else {
    buf.append(match nw.new_type.decrease_array_dim().type_ {
      CodeType::Boolean => "booleanArrayOf",
      CodeType::Byte => "byteArrayOf",
      CodeType::Short => "shortArrayOf",
      CodeType::Char => "charArrayOf",
      CodeType::Int => "intArrayOf",
      CodeType::Float => "floatArrayOf",
      CodeType::Long => "longArrayOf",
      CodeType::Double => "doubleArrayOf",
      _ => "arrayOf",
    });
    buf.append_char('(');
    buf.push_newline_group(indent, 1);
    buf.append_possible_newline();
    let mut first = true;
    for element in &nw.lst_array_elements {
      if !first {
        buf.append(",").append_possible_newline_str(" ");
      }
      let e = expr_to_java(ctx, *element, indent)?;
      buf.append_buffer(e)?;
      first = false;
    }
    buf.append_possible_newline_alt("", true);
    buf.pop_newline_group()?;
    buf.append_char(')');
  }

  Ok(buf)
}

/// The lambda part of `KNewExprent.toJava`: returns whether the lambda was written.
fn new_lambda_to_java(ctx: &mut Ctx, buf: &mut TextBuffer, node: Option<NodeId>, indent: i32) -> Result<bool> {
  let node = node.ok_or_else(|| DecompError::null("class node of the lambda"))?;
  let lambda_info = ctx.node(node)?.lambda_information.clone().ok_or_else(|| DecompError::null("lambda information"))?;
  let name = lambda_info.content_method_name.clone();
  if !name.contains("$lambda$") {
    return Ok(false);
  }

  //TODO perform more exhaustive checks
  let referenced_desc = MethodDescriptor::parse(&lambda_info.method_descriptor)?;
  let real_desc = MethodDescriptor::parse(&lambda_info.content_method_descriptor)?;

  let wrapper_id = ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("wrapper of the lambda"))?;
  let wrapper: MethodId = ctx
    .wrapper(wrapper_id)?
    .get_method_wrapper(&name, &lambda_info.content_method_descriptor)
    .ok_or_else(|| DecompError::null("method wrapper of the lambda"))?;
  buf.append("{ ");

  if !referenced_desc.params.is_empty() {
    let mut index: i32 = if lambda_info.is_content_method_static { 0 } else { 1 };
    let start_index = real_desc.params.len() as i64 - referenced_desc.params.len() as i64;
    let real_desc_string = real_desc.to_string();
    for (i, t) in real_desc.params.iter().enumerate() {
      let i = i as i64;
      if i < start_index {
        index += t.stack_size;
        continue;
      } else if i > start_index {
        buf.append(", ");
      }

      let vp = ctx.method(wrapper)?.varproc;
      let pair = VarVersionPair::new(index, 0);
      let clashing_name = ctx.varproc(vp)?.get_clashing_name(pair).cloned();
      let mut parameter_name = ctx.varproc(vp)?.get_var_name(pair).cloned();
      if let Some(c) = clashing_name {
        parameter_name = Some(c);
      } else if parameter_name.is_none() {
        parameter_name = Some(format!("param{}", index));
      }

      let mstruct = ctx.method(wrapper)?.method_struct.clone();
      let parameter_name = ctx
        .rename_parameter(&mstruct, mstruct.access_flags, t, parameter_name.as_deref(), index)?
        .ok_or_else(|| DecompError::null("renamed lambda parameter name"))?;
      buf.append_variable(&parameter_name, true, true, &lambda_info.content_class_name, &lambda_info.content_method_name, &real_desc_string, index, &parameter_name);
      buf.append(": ");
      let type_name = ktypes::get_kotlin_type(ctx, Some(t))?;
      text_types::append_type_name_str(ctx, buf, &type_name, t)?;

      index += t.stack_size;
    }

    buf.append(" ->");
  }

  buf.append_line_separator();

  if ctx.method(wrapper)?.decompile_error.is_none() {
    ctx.cur.method = Some(wrapper);
    if let Some(root) = ctx.method(wrapper)?.root {
      let r = (|| -> Result<()> {
        let dummy_exit = ctx.s(root)?.as_root().map(|r| r.dummy_exit).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;
        let mut exits: Vec<ExprId> = Vec::new();
        for edge in ctx.get_predecessor_edges(dummy_exit, TYPE_BREAK)? {
          let source = ctx.edge(edge)?.source;
          let exprents = ctx.s(source)?.exprents.clone().ok_or_else(|| DecompError::null("exit edge from a statement without expressions"))?;
          for expr in exprents {
            if let Some(KExpr::Exit { .. }) = kexpr(ctx, expr)? {
              if ctx.e(expr)?.as_exit().map(|x| x.exit_type) == Some(ExitType::Return) {
                exits.push(expr);
              }
            }
          }
        }

        if exits.len() > 1 {
          // Possibly multiple distinct exit points, add a name to this lambda
          //TODO: figure out a more robust way to do this
          let lambda_name = name.get(name.find("$lambda$").map(|i| i + 1).unwrap_or(0)..).unwrap_or("").replace('$', "_");
          buf.prepend(&format!("{}@", lambda_name));

          for exit in exits {
            set_lambda_name(ctx, exit, &lambda_name)?;
          }
        }

        let mut child = crate::modules::decompiler::stats::to_java::to_java(ctx, root, indent + 1)?;
        child.add_bytecode_mapping_set(super::kutils::dummy_exit_bytecode(ctx, root)?.as_ref());
        let qn = ctx.node(node)?.class_struct.qualified_name.clone();
        buf.append_buffer_with(child, Some(&qn), Some(&make_unique_key(&name, &lambda_info.content_method_descriptor)))?;
        Ok(())
      })();
      if let Err(t) = r {
        if t.is_cancelled() {
          return Err(t);
        }
        let qn = ctx.node(node)?.class_struct.qualified_name.clone();
        let message = format!("Lambda {} {} in class {} couldn't be written.", name, lambda_info.content_method_descriptor, qn);
        decompiler_context::log_err(&message, Severity::Warn, &t);
        ctx.method_mut(wrapper)?.decompile_error = Some(t);
      }
    }
  }

  if ctx.method(wrapper)?.decompile_error.is_some() {
    // as for a method that couldn't be decompiled: why, and its bytecode (the method is in the
    // class of the lambda node)
    let outer_node = ctx.cur.node;
    ctx.cur.node = Some(node);
    let dumped = writer::dump_error(ctx, buf, wrapper, indent + 1);
    ctx.cur.node = outer_node;
    dumped?;
  }

  buf.append_indent(indent).append("}");

  Ok(true)
}
