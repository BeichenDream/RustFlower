//! `Exprent.toJava(indent)` for all expression kinds, `getPrecedence()`,
//! `allowNewlineAfterQualifier()` and `toString()`.
//!
//! Invocations, functions and `new` expressions have their own modules
//! ([`super::invocation_java`], [`super::function_java`], [`super::new_java`]).

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::sync::{Arc, OnceLock};
use crate::util::java_chars::JavaUnits;

use crate::code::code_constants::{ACC_ENUM, ACC_FINAL, ACC_STATIC};
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context::{self, instance_of};
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::expr_output::{self, NullCastType};
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::expr_util;
use crate::modules::decompiler::exps::inferred::get_inferred_expr_type;
use crate::modules::decompiler::exps::{
  constructors, function_java, helpers, invocation_java, new_java, ops, pattern, var, AnnotationType, ExitType, ExprKind, ExprType, FieldExprent,
  FunctionType, MonitorType, VAR_NAMELESS_ENCLOSURE,
};
use crate::modules::decompiler::stat_edge::TYPE_BREAK;
use crate::modules::decompiler::stats::{self, StatementType};
use crate::modules::decompiler::text_types;
use crate::modules::decompiler::type_names::{self, build_java_class_name, UNREPRESENTABLE_TYPE_STRING};
use crate::modules::decompiler::vars::var_processor::FinalType;
use crate::structs::annotation::{Annotation, AnnotationValue};
use crate::structs::consts::ConstValue;
use crate::structs::gen::descriptor::{FieldDescriptor, MethodDescriptor};
use crate::structs::gen::var_type::{
  self as vt, CodeType, VarType, VARTYPE_BOOLEAN, VARTYPE_CLASS, VARTYPE_METHODTYPE, VARTYPE_NULL, VARTYPE_OBJECT, VARTYPE_STRING,
};
use crate::structs::struct_class::StructClass;
use crate::util::depth;
use crate::util::java_fmt::{double_to_string, float_to_string};
use crate::util::java_hash::{double_hash, hash_map_iteration_order};
use crate::util::text_buffer::TextBuffer;
use crate::util::text_util::{char_to_unicode_literal, is_printable_unicode};
use crate::util::OffsetSet;

fn struct_class(name: &str) -> Option<Arc<StructClass>> {
  decompiler_context::struct_context().and_then(|c| c.get_class(name))
}

/// `exprent.toJava(indent)`
pub fn to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let _g = depth::guard()?;
  if let Some(ext) = ctx.e(id)?.ext.clone() {
    return ext.to_java(ctx, id, indent);
  }
  base_to_java(ctx, id, indent)
}

/// `super.toJava(indent)` of an expression subclass: the implementation of the expression kind.
pub fn base_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  match ctx.e(id)?.type_() {
    ExprType::Annotation => annotation_to_java(ctx, id, indent),
    ExprType::Array => array_to_java(ctx, id, indent),
    ExprType::Assert => assert_to_java(ctx, id, indent),
    ExprType::Assignment => assignment_to_java(ctx, id, indent),
    ExprType::Const => const_to_java(ctx, id),
    ExprType::Exit => exit_to_java(ctx, id, indent),
    ExprType::Field => field_to_java(ctx, id, indent),
    ExprType::Function => function_java::to_java(ctx, id, indent),
    ExprType::If => if_to_java(ctx, id, indent),
    ExprType::Invocation => invocation_java::to_java(ctx, id, indent),
    ExprType::Monitor => monitor_to_java(ctx, id, indent),
    ExprType::New => new_java::to_java(ctx, id, indent),
    ExprType::Pattern => pattern_to_java(ctx, id),
    ExprType::Switch => switch_to_java(ctx, id, indent),
    ExprType::SwitchHead => switch_head_to_java(ctx, id, indent),
    ExprType::Var => var_to_java(ctx, id, indent),
    ExprType::Yield => yield_to_java(ctx, id, indent),
    ExprType::Other => Err(DecompError::runtime("not implemented")),
  }
}

/// `exprent.toString()` (with the import collector locked)
pub fn exprent_to_string(ctx: &mut Ctx, id: ExprId) -> Result<String> {
  ctx.with_imports_locked(|ctx| {
    let s = to_java(ctx, id, 0)?.convert_to_string();
    Ok(match &ctx.e(id)?.kind {
      ExprKind::Const(_) => format!("const({})", s),
      ExprKind::Var(v) => format!("VarExprent[{},{}{}]: {{{}}}", v.index, v.version, if v.definition { " Def" } else { "" }, s),
      _ => s,
    })
  })
}

/// `exprent.getPrecedence()`
pub fn get_precedence(ctx: &mut Ctx, id: ExprId) -> Result<i32> {
  let _g = depth::guard()?;
  if let Some(ext) = ctx.e(id)?.ext.clone() {
    if let Some(p) = ext.precedence(ctx, id)? {
      return Ok(p);
    }
  }
  base_precedence(ctx, id)
}

/// `super.getPrecedence()` of an expression subclass.
pub fn base_precedence(ctx: &mut Ctx, id: ExprId) -> Result<i32> {
  match &ctx.e(id)?.kind {
    ExprKind::Assignment(_) => Ok(13),
    ExprKind::Const(_) => const_precedence(ctx, id),
    ExprKind::Function(f) => {
      let (ft, needs_cast, op0) = (f.func_type, f.needs_cast, f.lst_operands.first().copied());
      if (ft == FunctionType::Cast || ft.cast_type().is_some()) && !needs_cast {
        let op0 = op0.ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
        return get_precedence(ctx, op0);
      }
      if ft == FunctionType::Other {
        return Err(DecompError::plugin("cannot determine the Java precedence of a plugin-only function"));
      }
      Ok(ft.precedence())
    }
    ExprKind::New(_) => Ok(1),    // precedence of new
    ExprKind::Switch(_) => Ok(1), // Should enclose in case of invocation
    _ => Ok(0),                   // the highest precedence
  }
}

/// `exprent.allowNewlineAfterQualifier()`
pub fn allow_newline_after_qualifier(ctx: &Ctx, id: ExprId) -> Result<bool> {
  let _g = depth::guard()?;
  match &ctx.e(id)?.kind {
    ExprKind::Field(f) => Ok(!(f.is_static && !use_qualified_static(ctx, f)?)),
    ExprKind::Function(f) if f.func_type == FunctionType::Cast && !f.needs_cast => allow_newline_after_qualifier(ctx, f.operand(0)?),
    ExprKind::Var(_) => Ok(false),
    _ => Ok(true),
  }
}

/// `Exprent.appendParameters(buf, genericArgs)`
pub fn append_parameters(ctx: &mut Ctx, buf: &mut TextBuffer, generic_args: &[VarType]) -> Result<()> {
  if generic_args.is_empty() {
    return Ok(());
  }
  buf.append("<");
  //TODO: Check target output level and use <> operator?
  for (i, a) in generic_args.iter().enumerate() {
    text_types::append_cast_type_name(ctx, buf, a)?;
    if i + 1 < generic_args.len() {
      buf.append(", ");
    }
  }
  buf.append(">");
  Ok(())
}

// ----------------------------------------------------------------------------
// annotations
// ----------------------------------------------------------------------------

/// Converts class file annotation data into an `AnnotationExprent` of the active arena.
pub fn annotation_to_expr(ctx: &mut Ctx, a: &Annotation) -> Result<ExprId> {
  let mut values = Vec::with_capacity(a.par_values.len());
  for v in &a.par_values {
    values.push(annotation_value_to_expr(ctx, v)?);
  }
  Ok(constructors::new_annotation(ctx, &a.class_name, a.par_names.clone(), values))
}

/// Converts an annotation element value into the expression `StructAnnotationAttribute.parseAnnotationElement` creates.
pub fn annotation_value_to_expr(ctx: &mut Ctx, v: &AnnotationValue) -> Result<ExprId> {
  let _g = depth::guard()?;
  match v {
    AnnotationValue::Const { type_, value } => constructors::new_const(ctx, type_.clone(), value.clone(), None),
    AnnotationValue::Class { value } => constructors::new_const(ctx, VARTYPE_CLASS, ConstValue::str(value.clone()), None),
    AnnotationValue::Enum { const_name, class_name, descriptor } => {
      let d = FieldDescriptor::parse(descriptor)?;
      Ok(constructors::new_field(ctx, const_name, class_name, true, None, d, None))
    }
    AnnotationValue::Array { new_type, elements } => {
      let mut els = Vec::with_capacity(elements.len());
      for e in elements {
        els.push(annotation_value_to_expr(ctx, e)?);
      }
      let n = constructors::new_new(ctx, new_type.clone(), Vec::new(), None)?;
      if let Some(nm) = ctx.em(n)?.as_new_mut() {
        nm.direct_array_init = true;
        nm.lst_array_elements = els;
      }
      Ok(n)
    }
    AnnotationValue::Annotation(a) => annotation_to_expr(ctx, a),
  }
}

/// `annotation.toJava(indent)` of a class file annotation.
pub fn annotation_data_to_java(ctx: &mut Ctx, a: &Annotation, indent: i32) -> Result<TextBuffer> {
  let e = annotation_to_expr(ctx, a)?;
  to_java(ctx, e, indent)
}

fn is_array_value(ctx: &Ctx, id: ExprId) -> Result<bool> {
  Ok(matches!(ctx.e(id)?.as_new(), Some(n) if n.direct_array_init))
}

fn annotation_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let a = ctx.e(id)?.as_annotation().cloned().ok_or_else(|| DecompError::class_cast("not an AnnotationExprent"))?;
  let mut buffer = TextBuffer::new();

  buffer.append_char('@');
  let short = ctx.get_short_name(&build_java_class_name(&a.class_name))?;
  buffer.append_all_classes(&short, &a.class_name);

  let t = a.annotation_type();

  if t != AnnotationType::Marker {
    buffer.append_char('(');
    buffer.push_newline_group(indent, 1);
    buffer.append_possible_newline();
    let n = a.par_names.len();
    for (i, name) in a.par_names.iter().enumerate() {
      let par_value = *a.par_values.get(i).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
      if t != AnnotationType::SingleElement {
        // make sure the attribute name ends up as a token
        let method_desc = struct_class(&a.class_name).and_then(|c| c.get_methods().iter().find(|m| m.name == *name).map(|m| m.descriptor.to_string()));
        let desc = match method_desc {
          Some(d) => d,
          None => {
            let t = get_expr_type(ctx, par_value)?;
            format!("(){}", crate::modules::decompiler::type_names::java_to_string(ctx, &t)?)
          }
        };
        buffer.append_method(name, false, &a.class_name, name, &desc);
        buffer.append(" = ");
      }

      let single = match ctx.e(par_value)?.as_new() {
        Some(nw) if nw.direct_array_init && nw.lst_array_elements.len() == 1 => nw.lst_array_elements.first().copied(),
        _ => None,
      };
      let target = match single {
        Some(el) if !is_array_value(ctx, el)? => el,
        _ => par_value,
      };
      let tb = to_java(ctx, target, indent)?;
      buffer.append_buffer(tb)?;

      if i + 1 < n {
        buffer.append(",");
        buffer.append_possible_newline_str(" ");
      } else {
        buffer.append_possible_newline_alt("", true);
      }
    }
    buffer.append_char(')');
    buffer.pop_newline_group()?;
  }

  Ok(buffer)
}

// ----------------------------------------------------------------------------
// array / assert / if / monitor / pattern / switch head / yield
// ----------------------------------------------------------------------------

fn array_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let a = ctx.e(id)?.as_array().cloned().ok_or_else(|| DecompError::class_cast("not an ArrayExprent"))?;
  let bc = ctx.e(id)?.bytecode.clone();
  let mut res = to_java(ctx, a.array, indent)?;

  // array precedence equals 0
  let skip = match ctx.e(a.array)?.as_new() {
    Some(n) => n.direct_array_init || !n.lst_array_elements.is_empty(),
    None => false,
  };
  if get_precedence(ctx, a.array)? > 0 && !skip {
    res.enclose_with_parens();
  }

  let arr_type = get_expr_type(ctx, a.array)?;
  if arr_type.array_dim == 0 {
    let obj_arr = VARTYPE_OBJECT.resize_array_dim(1); // type family does not change
    let name = type_names::get_cast_type_name(ctx, &obj_arr, true)?;
    res.enclose(&format!("(({})", name), ")");
    text_types::add_type_name_token(ctx, &mut res, &obj_arr, 2)?;
  }

  res.add_bytecode_mapping_set(bc.as_ref());

  res.append_char('[');
  let idx = to_java(ctx, a.index, indent)?;
  res.append_buffer(idx)?;
  res.append_char(']');
  Ok(res)
}

fn assert_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let a = ctx.e(id)?.as_assert().cloned().ok_or_else(|| DecompError::class_cast("not an AssertExprent"))?;
  let bc = ctx.e(id)?.bytecode.clone();
  let mut buffer = TextBuffer::new();

  buffer.append("assert ");
  buffer.add_bytecode_mapping_set(bc.as_ref());

  match a.parameters.first() {
    None => return Err(DecompError::index("Index 0 out of bounds for length 0")),
    Some(None) => {
      buffer.append("false");
    }
    Some(Some(p)) => {
      let t = to_java(ctx, *p, indent)?;
      buffer.append_buffer(t)?;
    }
  }

  if a.parameters.len() > 1 {
    buffer.append(" : ");
    match a.parameters.get(1) {
      Some(Some(p)) => {
        let t = to_java(ctx, *p, indent)?;
        buffer.append_buffer(t)?;
      }
      _ => return Err(DecompError::null("assert message is null")),
    }
  }

  Ok(buffer)
}

fn if_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let cond = ctx.e(id)?.as_if().map(|i| i.condition).ok_or_else(|| DecompError::class_cast("not an IfExprent"))?;
  let bc = ctx.e(id)?.bytecode.clone();
  // The general context of if conditions is that they must always return booleans
  get_inferred_expr_type(ctx, cond, Some(&VARTYPE_BOOLEAN))?;

  let mut buf = to_java(ctx, cond, indent)?;
  buf.push_newline_group(indent, 1);
  buf.append_possible_newline();
  buf.enclose("if (", ")");
  buf.append_possible_newline_alt("", true);
  buf.pop_newline_group()?;
  buf.add_start_bytecode_mapping_set(bc.as_ref());
  Ok(buf)
}

fn monitor_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let m = ctx.e(id)?.as_monitor().cloned().ok_or_else(|| DecompError::class_cast("not a MonitorExprent"))?;
  let bc = ctx.e(id)?.bytecode.clone();
  let mut buf = TextBuffer::new();
  buf.add_bytecode_mapping_set(bc.as_ref());

  if m.mon_type == MonitorType::Enter {
    // Warn if the synchronized method is synchronizing on null, as that is invalid [https://docs.oracle.com/javase/specs/jls/se16/html/jls-14.html#jls-14.19]
    if ctx.e(m.value)?.is_const() && get_expr_type(ctx, m.value)?.is_constant(&VARTYPE_NULL) {
      decompiler_context::log("Created invalid synchronize on null!", Severity::Warn);
    }
    let t = to_java(ctx, m.value, indent)?;
    buf.append_buffer(t)?;
    buf.enclose("synchronized (", ")");
    Ok(buf)
  } else {
    buf.append("// $VF: monitorexit");
    Ok(buf)
  }
}

fn pattern_to_java(ctx: &mut Ctx, id: ExprId) -> Result<TextBuffer> {
  let p = ctx.e(id)?.as_pattern().cloned().ok_or_else(|| DecompError::class_cast("not a PatternExprent"))?;
  let mut buf = TextBuffer::new();
  text_types::append_cast_type_name(ctx, &mut buf, &p.var_type)?;
  buf.append("(");

  for (i, e) in p.exprents.iter().enumerate() {
    let t = to_java(ctx, *e, 0)?;
    buf.append_buffer(t)?;
    if i + 1 < p.exprents.len() {
      buf.append(", ");
    }
  }

  buf.append(")");
  Ok(buf)
}

fn switch_head_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let value = ctx.e(id)?.as_switch_head().map(|s| s.value).ok_or_else(|| DecompError::class_cast("not a SwitchHeadExprent"))?;
  let bc = ctx.e(id)?.bytecode.clone();
  let mut buf = to_java(ctx, value, indent)?;
  buf.enclose("switch (", ")");
  buf.add_start_bytecode_mapping_set(bc.as_ref());
  Ok(buf)
}

fn yield_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let y = ctx.e(id)?.as_yield().cloned().ok_or_else(|| DecompError::class_cast("not a YieldExprent"))?;
  let mut buf = TextBuffer::new();
  buf.append("yield ");
  expr_output::get_casted_exprent(ctx, y.content, &y.ret_type, &mut buf, indent, NullCastType::DontCastAtAll, false, false, false)?;
  Ok(buf)
}

// ----------------------------------------------------------------------------
// assignment
// ----------------------------------------------------------------------------

fn assignment_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let a = ctx.e(id)?.as_assignment().cloned().ok_or_else(|| DecompError::class_cast("not an AssignmentExprent"))?;
  let bc = ctx.e(id)?.bytecode.clone();
  let left_type = get_inferred_expr_type(ctx, a.left, None)?;

  let mut field_in_class_init = false;
  let mut hidden_field = false;
  if let Some(field) = ctx.e(a.left)?.as_field().cloned() {
    // first assignment to a final field. Field name without "this" in front of it
    if let Some(node) = ctx.cur.node {
      let cs = ctx.node(node)?.class_struct.clone();
      if let Some(fd) = cs.get_field(&field.name, &field.descriptor.descriptor_string) {
        if field.is_static && fd.has_modifier(ACC_FINAL) {
          field_in_class_init = true;
        }
        if let Some(w) = ctx.node_wrapper(node)? {
          if ctx.wrapper(w)?.hidden_members.contains(&crate::util::interpreter_util::make_unique_key(&fd.name, &fd.descriptor)) {
            hidden_field = true;
          }
        }
      }
    }
  }

  if hidden_field {
    return Ok(TextBuffer::new());
  }

  let mut buffer = TextBuffer::new();

  if field_in_class_init {
    let field = ctx.e(a.left)?.as_field().cloned().ok_or_else(|| DecompError::class_cast("not a FieldExprent"))?;
    buffer.append_field(&field.name, false, &field.classname, &field.name, &field.descriptor.descriptor_string);
  } else {
    let t = to_java(ctx, a.left, indent)?;
    buffer.append_buffer(t)?;
  }

  if ctx.e(a.right)?.is_const() {
    helpers::adjust_const_type(ctx, a.right, &left_type)?;
  }

  optimize_cast_for_assign(ctx, a.left, a.right)?;

  match a.cond_type {
    None => {
      buffer.append(" = ");

      // We must lock the collector: this prevents the retrieval of the cast type name to impact the import list.
      // This is fine as we're only using the cast type name to ensure that it's not the unrepresentable type.
      let cast_name = ctx.with_imports_locked(|ctx| type_names::get_cast_type_name(ctx, &left_type, true))?;

      if cast_name == UNREPRESENTABLE_TYPE_STRING {
        // Unrepresentable, go ahead and just put the type on the right. The lhs (if a variable) should know about its type and change itself to "var" accordingly.
        let t = to_java(ctx, a.right, indent)?;
        buffer.append_buffer(t)?;
      } else {
        // Cast with the left type
        expr_output::get_casted_exprent(ctx, a.right, &left_type, &mut buffer, indent, NullCastType::DontCastAtAll, false, false, false)?;
      }
    }
    Some(ct) => {
      buffer.append(" ").append(ct.operator()).append("= ");
      let t = to_java(ctx, a.right, indent)?;
      buffer.append_buffer(t)?;
    }
  }

  buffer.add_start_bytecode_mapping_set(bc.as_ref());

  if decompiler_context::get_option(prefs::DECOMPILER_COMMENTS) {
    if let Some(var_left) = ctx.e(a.left)?.as_var() {
      if var_left.definition {
        if let Some(p) = var_left.processor {
          if ctx.varproc(p)?.synthetic_semaphores.contains(&var_left.index) {
            buffer.append(" /* VF: Semaphore variable */");
          }
        }
      }
    }
  }

  Ok(buffer)
}

/// `AssignmentExprent.optimizeCastForAssign()`: `E var = (T)expr; -> E var = (E)expr;` when E extends T & A
///
/// The Java version appends the class bounds to the (shared) bound list of the method signature;
/// the bounds are extended on a copy here.
fn optimize_cast_for_assign(ctx: &mut Ctx, left: ExprId, right: ExprId) -> Result<()> {
  let func = match ctx.e(right)?.as_function() {
    Some(f) if f.func_type == FunctionType::Cast => f.clone(),
    _ => return Ok(()),
  };

  let cast = func.operand(1)?;

  // Fix for Object[] arr = (Object[])o; where is o is of type Object
  if !func.needs_cast && ctx.e(left)?.is_var() {
    // Same logic as FunctionExprent#getInferredExprType
    let rt = get_expr_type(ctx, right)?;
    let ct = get_expr_type(ctx, cast)?;
    if instance_of(rt.val(), ct.val()) {
      let cast_val = func.operand(0)?;
      if get_expr_type(ctx, left)?.array_dim > get_expr_type(ctx, cast_val)?.array_dim {
        if let Some(f) = ctx.em(right)?.as_function_mut() {
          f.needs_cast = true;
        }
        return Ok(());
      }
    }
  }

  let left_type = get_inferred_expr_type(ctx, left, None)?;

  // leftType instanceof GenericType
  if left_type.generic.is_none() {
    return Ok(());
  }

  let method = match ctx.cur.method {
    Some(m) => m,
    None => return Ok(()),
  };

  let mw = ctx.method(method)?;
  let mt = mw.method_struct.clone();
  let class_struct = mw.class_struct.clone();
  let descriptor = match mt.signature() {
    Some(d) if !d.type_parameters.is_empty() => d,
    _ => return Ok(()),
  };

  let index = match descriptor.type_parameters.iter().position(|p| Some(p.as_str()) == left_type.value.as_deref()) {
    Some(i) => i,
    None => return Ok(()),
  };

  let mut types: Vec<VarType> = descriptor.type_parameter_bounds.get(index).cloned().ok_or_else(|| DecompError::index("type parameter bounds"))?;

  if let Some(class_descriptor) = &class_struct.signature() {
    for t in types.clone() {
      if let Some(idex) = class_descriptor.fparameters.iter().position(|p| Some(p.as_str()) == t.value.as_deref()) {
        types.extend(class_descriptor.fbounds.get(idex).cloned().unwrap_or_default());
      }
    }
  }

  let right_type = get_inferred_expr_type(ctx, cast, Some(&left_type))?;

  // Check if type bound includes the type that we are attempting to cast to
  let mut did_reset = false;
  for t in &types {
    if right_type.value == t.value {
      match ctx.em(cast)?.as_const_mut() {
        Some(c) => c.const_type = left_type.clone(),
        None => return Err(DecompError::class_cast("cast type is not a ConstExprent")),
      }
      did_reset = true;
    }
  }

  if did_reset {
    // Reset cast state
    get_inferred_expr_type(ctx, right, None)?;
  }
  Ok(())
}

// ----------------------------------------------------------------------------
// constants
// ----------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum UOp {
  Append(String),
  Prepend(String),
  /// `if (doubleValue.count(" ", 0) > 0) doubleValue.encloseWithParens()`
  ParensIfSpaced,
}

/// A value function of `UNINLINED_DOUBLES` / `UNINLINED_FLOATS`: a static field access and text edits.
#[derive(Debug, Clone)]
struct Recipe {
  name: &'static str,
  class: &'static str,
  float_descriptor: bool,
  ops: Vec<UOp>,
}

impl Recipe {
  fn field(name: &'static str, class: &'static str, float_descriptor: bool) -> Recipe {
    Recipe { name, class, float_descriptor, ops: Vec::new() }
  }

  fn pi() -> Recipe {
    Recipe::field("PI", "java/lang/Math", false)
  }

  fn append(mut self, s: impl Into<String>) -> Recipe {
    self.ops.push(UOp::Append(s.into()));
    self
  }

  fn prepend(mut self, s: impl Into<String>) -> Recipe {
    self.ops.push(UOp::Prepend(s.into()));
    self
  }
}

struct Uninlined {
  doubles: HashMap<u64, Recipe>,
  floats: HashMap<u32, Recipe>,
  no_paren_doubles: HashSet<u64>,
  no_paren_floats: HashSet<u32>,
}

/// Insertion ordered map with Java `put` semantics (an existing key keeps its position).
struct OrderedDoubles {
  keys: Vec<f64>,
  values: Vec<Recipe>,
  index: HashMap<u64, usize>,
}

impl OrderedDoubles {
  fn put(&mut self, k: f64, v: Recipe) {
    match self.index.get(&k.to_bits()) {
      Some(&i) => {
        if let Some(slot) = self.values.get_mut(i) {
          *slot = v;
        }
      }
      None => {
        self.index.insert(k.to_bits(), self.keys.len());
        self.keys.push(k);
        self.values.push(v);
      }
    }
  }
}

fn gcd(a: f64, b: f64) -> f64 {
  let (mut a, mut b) = (a, b);
  while b != 0.0 {
    let t = a % b;
    a = b;
    b = t;
  }
  a
}

fn uninlined() -> &'static Uninlined {
  static U: OnceLock<Uninlined> = OnceLock::new();
  U.get_or_init(build_uninlined)
}

fn build_uninlined() -> Uninlined {
  use std::f64::consts::{E, PI};
  let mut d = OrderedDoubles { keys: Vec::new(), values: Vec::new(), index: HashMap::new() };
  let mut floats: HashMap<u32, Recipe> = HashMap::new();
  let put_f = |floats: &mut HashMap<u32, Recipe>, k: f32, v: Recipe| {
    floats.insert(k.to_bits(), v);
  };

  // Positive and negative e
  d.put(E, Recipe::field("E", "java/lang/Math", false));
  d.put(-E, Recipe::field("E", "java/lang/Math", false).prepend("-"));

  // Positive and negative pi
  d.put(PI, Recipe::pi());
  d.put(-PI, Recipe::pi().prepend("-"));

  let mut no_paren_doubles = HashSet::new();
  let mut no_paren_floats = HashSet::new();
  for k in &d.keys {
    no_paren_doubles.insert(k.to_bits());
    no_paren_floats.insert((*k as f32).to_bits());
  }

  // Positive and negative pi divisors
  for i in 2..=20 {
    let fi = f64::from(i);
    d.put(PI / fi, Recipe::pi().append(format!(" / {}", i)));
    d.put(-PI / fi, Recipe::pi().append(format!(" / {}", i)).prepend("-"));
  }

  // Positive and negative pi multipliers
  for i in 2..=20 {
    let fi = f64::from(i);
    d.put(PI * fi, Recipe::pi().append(format!(" * {}", i)));
    d.put(-PI * fi, Recipe::pi().append(format!(" * {}", i)).prepend("-"));
  }

  // Extra pi values on the unit circle
  let mut numerator = 2.0f64;
  while numerator < 13.0 {
    let mut denominator = 2.0f64;
    while denominator < 13.0 {
      if gcd(numerator, denominator) == 1.0 {
        let ns = double_to_string(numerator);
        let ds = double_to_string(denominator);
        d.put(PI * (numerator / denominator), Recipe::pi().append(format!(" * {} / {}", ns, ds)));
        d.put(-PI * (numerator / denominator), Recipe::pi().append(format!(" * {} / {}", ns, ds)).prepend("-"));

        let (pf, nf, df) = (PI as f32, numerator as f32, denominator as f32);
        if pf * nf / df != (PI * numerator / denominator) as f32 {
          put_f(&mut floats, pf * (nf / df), Recipe::pi().append(format!(" * {}F / {}F", ns, ds)).prepend("(float) "));
          put_f(&mut floats, (-PI) as f32 * (nf / df), Recipe::pi().append(format!(" * {}F / {}F", ns, ds)).prepend("(float) -"));
        }
      }
      denominator += 1.0;
    }
    numerator += 1.0;
  }

  // Positive and negative 180 / pi
  d.put(180.0 / PI, Recipe::pi().prepend("180.0 / "));
  d.put(-180.0 / PI, Recipe::pi().prepend("-180.0 / "));

  put_f(&mut floats, (f64::from(180.0f32) / PI) as f32, Recipe::pi().prepend("180.0F / "));
  put_f(&mut floats, (f64::from(-180.0f32) / PI) as f32, Recipe::pi().prepend("-180.0F / "));

  put_f(&mut floats, 180.0f32 / (PI as f32), Recipe::pi().prepend("180.0F / (float)"));
  put_f(&mut floats, -180.0f32 / (PI as f32), Recipe::pi().prepend("-180.0F / (float)"));

  // Positive and negative pi / 180
  d.put(PI / 180.0, Recipe::pi().append(" / 180.0"));
  d.put(-PI / 180.0, Recipe::pi().append(" / 180.0").prepend("-"));

  put_f(&mut floats, (PI / 180.0) as f32, Recipe::pi().append(" / 180.0").prepend("(float) "));
  put_f(&mut floats, (-PI / 180.0) as f32, Recipe::pi().append(" / 180.0").prepend("-").prepend("(float) "));

  // UNINLINED_DOUBLES.forEach(...) in HashMap iteration order
  let hashes: Vec<i32> = d.keys.iter().map(|k| double_hash(*k)).collect();
  for i in hash_map_iteration_order(&hashes, None) {
    if let (Some(k), Some(v)) = (d.keys.get(i), d.values.get(i)) {
      let mut r = v.clone();
      r.ops.push(UOp::ParensIfSpaced);
      r.ops.push(UOp::Prepend("(float) ".to_string()));
      put_f(&mut floats, *k as f32, r);
    }
  }

  // Double and Float constants
  let dc = |n: &'static str| Recipe::field(n, "java/lang/Double", false);
  d.put(f64::INFINITY, dc("POSITIVE_INFINITY"));
  d.put(f64::NEG_INFINITY, dc("NEGATIVE_INFINITY"));
  d.put(f64::MAX, dc("MAX_VALUE"));
  d.put(f64::MIN_POSITIVE, dc("MIN_NORMAL"));
  d.put(f64::from_bits(1), dc("MIN_VALUE"));
  d.put(-f64::MAX, dc("MAX_VALUE").prepend("-"));
  d.put(-f64::MIN_POSITIVE, dc("MIN_NORMAL").prepend("-"));
  d.put(-f64::from_bits(1), dc("MIN_VALUE").prepend("-"));

  let fc = |n: &'static str| Recipe::field(n, "java/lang/Float", true);
  put_f(&mut floats, f32::INFINITY, fc("POSITIVE_INFINITY"));
  put_f(&mut floats, f32::NEG_INFINITY, fc("NEGATIVE_INFINITY"));
  put_f(&mut floats, f32::MAX, fc("MAX_VALUE"));
  put_f(&mut floats, f32::MIN_POSITIVE, fc("MIN_NORMAL"));
  put_f(&mut floats, f32::from_bits(1), fc("MIN_VALUE"));
  put_f(&mut floats, -f32::MAX, fc("MAX_VALUE").prepend("-"));
  put_f(&mut floats, -f32::MIN_POSITIVE, fc("MIN_NORMAL").prepend("-"));
  put_f(&mut floats, -f32::from_bits(1), fc("MIN_VALUE").prepend("-"));

  let mut doubles = HashMap::new();
  for (k, v) in d.keys.iter().zip(d.values) {
    doubles.insert(k.to_bits(), v);
  }

  Uninlined { doubles, floats, no_paren_doubles, no_paren_floats }
}

/// `new FieldExprent(name, className, true, null, descriptor, bytecode).toJava(0)`
fn static_field_to_java(ctx: &mut Ctx, name: &str, class: &str, descriptor: &str, bytecode: Option<&OffsetSet>) -> Result<TextBuffer> {
  let d = FieldDescriptor::parse(descriptor)?;
  let f = constructors::new_field(ctx, name, class, true, None, d, bytecode);
  to_java(ctx, f, 0)
}

fn apply_recipe(ctx: &mut Ctx, r: &Recipe, bytecode: Option<&OffsetSet>) -> Result<TextBuffer> {
  let mut buf = static_field_to_java(ctx, r.name, r.class, if r.float_descriptor { "F" } else { "D" }, bytecode)?;
  for op in &r.ops {
    match op {
      UOp::Append(s) => {
        buf.append(s);
      }
      UOp::Prepend(s) => {
        buf.prepend(s);
      }
      UOp::ParensIfSpaced => {
        // As long as all uninlined double values with more than one expression have a space in it, this'll work.
        if buf.count(" ", 0) > 0 {
          buf.enclose_with_parens();
        }
      }
    }
  }
  Ok(buf)
}

fn count_char(buf: &TextBuffer, c: char) -> usize {
  let u = c as u32;
  buf.units().iter().filter(|&&x| u32::from(x) == u).count()
}

fn const_precedence(ctx: &mut Ctx, id: ExprId) -> Result<i32> {
  let c = ctx.e(id)?.as_const().cloned().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?;
  if c.value == ConstValue::None || decompiler_context::get_option(prefs::LITERALS_AS_IS) {
    return Ok(0);
  }
  let bc = ctx.e(id)?.bytecode.clone();

  let unboxed = vt::unboxing_type(&c.const_type).unwrap_or_else(|| c.const_type.clone());

  // FIXME: this entire system is terrible, and pi constants need to be fixed to not create field exprents
  let u = uninlined();
  match unboxed.type_ {
    CodeType::Float => {
      let float_val = match c.value {
        ConstValue::Float(f) => f,
        _ => return Err(DecompError::class_cast("constant value is not a Float")),
      };
      if let Some(r) = u.floats.get(&float_val.to_bits()) {
        if !u.no_paren_floats.contains(&float_val.to_bits()) && count_char(&apply_recipe(ctx, r, bc.as_ref())?, '(') < 2 {
          return Ok(4);
        }
      }
    }
    CodeType::Double => {
      let double_val = match c.value {
        ConstValue::Double(d) => d,
        _ => return Err(DecompError::class_cast("constant value is not a Double")),
      };
      if let Some(r) = u.doubles.get(&double_val.to_bits()) {
        if !u.no_paren_doubles.contains(&double_val.to_bits()) && count_char(&apply_recipe(ctx, r, bc.as_ref())?, '(') < 2 {
          return Ok(4);
        }
      }
    }
    _ => {}
  }
  Ok(0)
}

fn is_printable_ascii(c: i32) -> bool {
  (32..127).contains(&c)
}

/// `ConstExprent.convertStringToJava(value, ascii)`
pub fn convert_string_to_java(value: &str, ascii: bool) -> String {
  let mut buffer: Vec<u16> = Vec::with_capacity(value.len());
  for c in value.java_units() {
    match c {
      0x5C => buffer.extend(r"\\".java_units()), //  u005c: backslash \
      0x8 => buffer.extend(r"\b".java_units()),  //  u0008: backspace BS
      0x9 => buffer.extend(r"\t".java_units()),  //  u0009: horizontal tab HT
      0xA => buffer.extend(r"\n".java_units()),  //  u000a: linefeed LF
      0xC => buffer.extend(r"\f".java_units()),  //  u000c: form feed FF
      0xD => buffer.extend(r"\r".java_units()),  //  u000d: carriage return CR
      0x22 => buffer.extend("\\\"".java_units()), // u0022: double quote "
      _ => {
        if is_printable_ascii(i32::from(c)) || (!ascii && is_printable_unicode(c)) {
          buffer.push(c);
        } else {
          buffer.extend(char_to_unicode_literal(i32::from(c)).java_units());
        }
      }
    }
  }
  crate::util::java_chars::string_from_units(&buffer)
}

fn parse_f32(s: &str) -> Result<f32> {
  s.parse::<f32>().map_err(|_| DecompError::number_format(format!("For input string: \"{}\"", s)))
}

fn parse_f64(s: &str) -> Result<f64> {
  s.parse::<f64>().map_err(|_| DecompError::number_format(format!("For input string: \"{}\"", s)))
}

fn sub(s: &str, from: usize, to: usize) -> String {
  s.get(from..to).unwrap_or("").to_string()
}

/// `ConstExprent.trimFloat(value, start)`: trims the representation down to the necessary digits.
fn trim_float(value: &str, start: f32) -> Result<String> {
  // Includes NaN and simple numbers
  if value.len() <= 3 {
    return Ok(value.to_string());
  }

  let mut value = value.to_string();
  let mut exp = String::new();
  if let Some(e_idx) = value.find('E') {
    exp = sub(&value, e_idx, value.len());
    value = sub(&value, 0, e_idx);
  }

  // Cut off digits that don't affect the value
  let mut temp = value.clone();
  let dot_idx = value.find('.');
  loop {
    value = temp.clone();
    temp = sub(&value, 0, value.len().saturating_sub(1));
    if temp.is_empty() || temp == "-" || parse_f32(&format!("{}{}", temp, exp))? != start {
      break;
    }
  }

  match dot_idx {
    Some(_) if !value.contains('.') => value.push_str(".0"),
    Some(dot) => {
      let integer = sub(&value, 0, dot);
      let decimal = sub(&value, dot + 1, value.len());

      let int_val: i32 = integer.parse().map_err(|_| DecompError::number_format(format!("For input string: \"{}\"", integer)))?;
      let rounded = format!("{}.0{}", int_val.wrapping_add(1), exp);
      if parse_f32(&rounded)? == start {
        return Ok(rounded);
      }

      let mut decimal_val: i64 = 1;
      let dbytes = decimal.as_bytes();
      for i in 0..dbytes.len().saturating_sub(1) {
        let digit = i64::from(*dbytes.get(i).unwrap_or(&b'0')) - i64::from(b'0');
        decimal_val = (decimal_val - 1).wrapping_mul(10).wrapping_add(digit).wrapping_add(1);
        let rounded = format!("{}.{}{}", integer, decimal_val, exp);
        if parse_f32(&rounded)? == start {
          return Ok(rounded);
        }
      }
    }
    None => {}
  }

  Ok(value + &exp)
}

/// `ConstExprent.trimDouble(value, start)` (the digit loop compares without the exponent, like the Java code)
fn trim_double(value: &str, start: f64) -> Result<String> {
  // Includes NaN and simple numbers
  if value.len() <= 3 {
    return Ok(value.to_string());
  }

  let mut value = value.to_string();
  let mut exp = String::new();
  if let Some(e_idx) = value.find('E') {
    exp = sub(&value, e_idx, value.len());
    value = sub(&value, 0, e_idx);
  }

  // Cut off digits that don't affect the value
  let mut temp = value.clone();
  let dot_idx = value.find('.');
  loop {
    value = temp.clone();
    temp = sub(&value, 0, value.len().saturating_sub(1));
    if temp.is_empty() || temp == "-" || parse_f64(&temp)? != start {
      break;
    }
  }

  match dot_idx {
    Some(_) if !value.contains('.') => value.push_str(".0"),
    Some(dot) => {
      let integer = sub(&value, 0, dot);
      let decimal = sub(&value, dot + 1, value.len());

      let int_val: i64 = integer.parse().map_err(|_| DecompError::number_format(format!("For input string: \"{}\"", integer)))?;
      let rounded = format!("{}.0{}", int_val.wrapping_add(1), exp);
      if parse_f64(&rounded)? == start {
        return Ok(rounded);
      }

      let mut decimal_val: i64 = 1;
      let dbytes = decimal.as_bytes();
      for i in 0..dbytes.len().saturating_sub(1) {
        let digit = i64::from(*dbytes.get(i).unwrap_or(&b'0')) - i64::from(b'0');
        decimal_val = (decimal_val - 1).wrapping_mul(10).wrapping_add(digit).wrapping_add(1);
        let rounded = format!("{}.{}{}", integer, decimal_val, exp);
        if parse_f64(&rounded)? == start {
          return Ok(rounded);
        }
      }
    }
    None => {}
  }

  Ok(value + &exp)
}

fn int_of(v: &ConstValue) -> Result<i32> {
  match v {
    ConstValue::Int(i) => Ok(*i),
    other => Err(DecompError::class_cast(format!("constant {:?} is not an Integer", other))),
  }
}

fn const_to_java(ctx: &mut Ctx, id: ExprId) -> Result<TextBuffer> {
  let literal = decompiler_context::get_option(prefs::LITERALS_AS_IS);
  let ascii = decompiler_context::get_option(prefs::ASCII_STRING_CHARACTERS);
  let c = ctx.e(id)?.as_const().cloned().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?;
  let bc = ctx.e(id)?.bytecode.clone();
  let bcr = bc.as_ref();

  let mut buf = TextBuffer::new();
  buf.add_bytecode_mapping_set(bcr);

  if c.was_condy {
    buf.append("/* $VF: constant dynamic */ ");
  }

  if c.const_type.type_ != CodeType::Null && c.value == ConstValue::None {
    text_types::append_cast_type_name(ctx, &mut buf, &c.const_type)?;
    return Ok(buf);
  }

  let unboxed = vt::unboxing_type(&c.const_type).unwrap_or_else(|| c.const_type.clone());

  match unboxed.type_ {
    CodeType::Boolean => {
      buf.append(if int_of(&c.value)? != 0 { "true" } else { "false" });
      return Ok(buf);
    }
    CodeType::Char => {
      let val = int_of(&c.value)?;
      let ret = match helpers::char_escape(val) {
        Some(e) => e.to_string(),
        None => {
          let ch = val as u16;
          if is_printable_ascii(i32::from(ch)) || (!ascii && is_printable_unicode(ch)) {
            crate::util::java_chars::string_from_units(&[ch])
          } else {
            char_to_unicode_literal(i32::from(ch))
          }
        }
      };
      buf.append(&ret).enclose("'", "'");
      return Ok(buf);
    }
    // TODO: assert here, we should not be writing higher order types
    CodeType::ByteChar | CodeType::ShortChar | CodeType::Byte | CodeType::Short | CodeType::Int => {
      let int_val = int_of(&c.value)?;
      if !literal {
        if int_val == i32::MAX {
          let t = static_field_to_java(ctx, "MAX_VALUE", "java/lang/Integer", "I", bcr)?;
          buf.append_buffer(t)?;
          return Ok(buf);
        } else if int_val == i32::MIN {
          let t = static_field_to_java(ctx, "MIN_VALUE", "java/lang/Integer", "I", bcr)?;
          buf.append_buffer(t)?;
          return Ok(buf);
        }
      }
      buf.append(&int_val.to_string());
      return Ok(buf);
    }
    CodeType::Long => {
      let long_val = match c.value {
        ConstValue::Long(l) => l,
        _ => return Err(DecompError::class_cast("constant value is not a Long")),
      };
      if !literal {
        if long_val == i64::MAX {
          let t = static_field_to_java(ctx, "MAX_VALUE", "java/lang/Long", "J", bcr)?;
          buf.append_buffer(t)?;
          return Ok(buf);
        } else if long_val == i64::MIN {
          let t = static_field_to_java(ctx, "MIN_VALUE", "java/lang/Long", "J", bcr)?;
          buf.append_buffer(t)?;
          return Ok(buf);
        }
      }
      buf.append(&long_val.to_string()).append_char('L');
      return Ok(buf);
    }
    CodeType::Float => {
      let float_val = match c.value {
        ConstValue::Float(f) => f,
        _ => return Err(DecompError::class_cast("constant value is not a Float")),
      };
      if !literal {
        if float_val.is_nan() {
          let t = static_field_to_java(ctx, "NaN", "java/lang/Float", "F", bcr)?;
          buf.append_buffer(t)?;
          return Ok(buf);
        } else if let Some(r) = uninlined().floats.get(&float_val.to_bits()) {
          let t = apply_recipe(ctx, r, bcr)?;
          buf.append_buffer(t)?;
          return Ok(buf);
        }
      } else {
        // Check for special values that can't be used directly in code
        // (and we can't replace with the constant due to the user requesting not to)
        if float_val.is_nan() {
          buf.append("0.0F / 0.0F");
          return Ok(buf);
        } else if float_val == f32::INFINITY {
          buf.append("1.0F / 0.0F");
          return Ok(buf);
        } else if float_val == f32::NEG_INFINITY {
          buf.append("-1.0F / 0.0F");
          return Ok(buf);
        }
      }
      buf.append(&trim_float(&float_to_string(float_val), float_val)?).append_char('F');
      return Ok(buf);
    }
    CodeType::Double => {
      let double_val = match c.value {
        ConstValue::Double(d) => d,
        _ => return Err(DecompError::class_cast("constant value is not a Double")),
      };
      if !literal {
        if double_val.is_nan() {
          let t = static_field_to_java(ctx, "NaN", "java/lang/Double", "D", bcr)?;
          buf.append_buffer(t)?;
          return Ok(buf);
        } else if let Some(r) = uninlined().doubles.get(&double_val.to_bits()) {
          let t = apply_recipe(ctx, r, bcr)?;
          buf.append_buffer(t)?;
          return Ok(buf);
        }

        // Try to convert the double representation of the value to the float representation, to output the cleanest version of the value.
        // This patch is based on work in ForgeFlower submitted by Pokechu22.
        let float_representation = double_val as f32;
        if f64::from(float_representation) == double_val {
          let fs = trim_float(&float_to_string(float_representation), float_representation)?;
          let ds = trim_double(&double_to_string(double_val), double_val)?;
          if crate::util::java_chars::utf16_len(&fs) < crate::util::java_chars::utf16_len(&ds) {
            // Check the uninlined values to see if we have one of those
            if let Some(r) = uninlined().floats.get(&float_representation.to_bits()) {
              let t = apply_recipe(ctx, r, bcr)?;
              buf.append_buffer(t)?;
            } else {
              // Return the standard representation if the value is not able to be uninlined
              buf.append(&fs).append("F");
            }
            return Ok(buf);
          }
        }
      } else if double_val.is_nan() {
        buf.append("0.0 / 0.0");
        return Ok(buf);
      } else if double_val == f64::INFINITY {
        buf.append("1.0 / 0.0");
        return Ok(buf);
      } else if double_val == f64::NEG_INFINITY {
        buf.append("-1.0 / 0.0");
        return Ok(buf);
      }
      buf.append(&trim_double(&double_to_string(double_val), double_val)?);
      return Ok(buf);
    }
    CodeType::Null => {
      buf.append("null");
      return Ok(buf);
    }
    CodeType::Object => {
      if c.const_type == VARTYPE_STRING {
        let s = match &c.value {
          ConstValue::Str(s) => s.to_string(),
          other => const_value_to_string(other),
        };
        buf.append(&convert_string_to_java(&s, ascii)).enclose("\"", "\"");
        return Ok(buf);
      } else if c.const_type == VARTYPE_CLASS {
        let string_val = const_value_to_string(&c.value);
        let t = VarType::from_signature_cl(&string_val, !string_val.starts_with('['))?;
        text_types::append_cast_type_name(ctx, &mut buf, &t)?;
        buf.append(".class");
        return Ok(buf);
      } else if c.const_type == VARTYPE_METHODTYPE {
        if decompiler_context::get_option(prefs::DECOMPILER_COMMENTS) {
          buf.append("/* $VF: MethodType constant */ ");
        }
        ctx.get_short_name(&c.const_type.val().replace('/', "."))?;
        buf.append(&format!("MethodType.fromMethodDescriptorString(\"{}\", null)", const_value_to_string(&c.value)));
        return Ok(buf);
      }
    }
    _ => {}
  }

  Err(DecompError::runtime(format!("invalid constant type: {} with value {}", c.const_type, const_value_to_string(&c.value))))
}

/// `value.toString()` of a constant value
fn const_value_to_string(v: &ConstValue) -> String {
  match v {
    ConstValue::None => "null".to_string(),
    ConstValue::Int(i) => i.to_string(),
    ConstValue::Long(l) => l.to_string(),
    ConstValue::Float(f) => float_to_string(*f),
    ConstValue::Double(d) => double_to_string(*d),
    ConstValue::Str(s) => s.to_string(),
  }
}

// ----------------------------------------------------------------------------
// exit
// ----------------------------------------------------------------------------

fn exit_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let x = ctx.e(id)?.as_exit().cloned().ok_or_else(|| DecompError::class_cast("not an ExitExprent"))?;
  let bc = ctx.e(id)?.bytecode.clone();
  let mut buf = TextBuffer::new();
  buf.add_bytecode_mapping_set(bc.as_ref());

  if x.exit_type == ExitType::Return {
    buf.append("return");

    if x.ret_type.type_ != CodeType::Void {
      let mut ret = x.ret_type.clone();
      if let Some(md) = x.method_descriptor {
        if let Some(gi) = &ctx.arena.md(md)?.generic_info() {
          ret = gi.return_type.clone();
        }
      }
      buf.append_char(' ');

      let value = x.value.ok_or_else(|| DecompError::null("return value is null"))?;
      expr_output::get_casted_exprent(ctx, value, &ret, &mut buf, indent, NullCastType::DontCastAtAll, false, false, false)?;
    }

    return Ok(buf);
  }

  let value = x.value.ok_or_else(|| DecompError::null("thrown value is null"))?;
  if let (Some(m), Some(n)) = (ctx.cur.method, ctx.cur.node) {
    let mt = ctx.method(m)?.method_struct.clone();
    let cs = ctx.node(n)?.class_struct.clone();

    if let Some(exceptions) = mt.attributes.exceptions() {
      let mut classname: Option<String> = None;

      for idx in exceptions {
        let ex_class_name = cs.pool().get_primitive_constant(*idx)?.get_string().to_string();
        if ex_class_name == "java/lang/Throwable" {
          classname = Some(ex_class_name);
          break;
        } else if ex_class_name == "java/lang/Exception" {
          classname = Some(ex_class_name);
        }
      }

      if let Some(cn) = classname {
        let ex_type = VarType::from_signature_cl(&cn, true)?;
        buf.append("throw ");
        expr_output::get_casted_exprent_simple(ctx, value, &ex_type, &mut buf, indent, false)?;
        return Ok(buf);
      }
    }
  }

  let t = to_java(ctx, value, indent)?;
  buf.append_buffer(t)?;
  buf.prepend("throw ");
  Ok(buf)
}

// ----------------------------------------------------------------------------
// field
// ----------------------------------------------------------------------------

fn is_ambiguous(ctx: &Ctx, name: &str) -> bool {
  match ctx.current_method() {
    Some(m) => m.method_struct.local_variable_attr().map(|a| a.contains_name(name)).unwrap_or(false),
    None => false,
  }
}

fn use_qualified_static(ctx: &Ctx, f: &FieldExprent) -> Result<bool> {
  Ok(match ctx.cur.node {
    None => true,
    Some(n) => f.classname != ctx.node(n)?.class_struct.qualified_name || is_ambiguous(ctx, &f.name) || f.force_qualified,
  })
}

fn field_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let f = ctx.e(id)?.as_field().cloned().ok_or_else(|| DecompError::class_cast("not a FieldExprent"))?;
  let bc = ctx.e(id)?.bytecode.clone();
  let mut buf = TextBuffer::new();

  if f.was_condy {
    buf.append("/* $VF: constant dynamic */ ");
  }

  if f.is_static {
    if f.name == "TYPE" {
      if let Some(p) = expr_util::primitive_type_of_box(&f.classname) {
        buf.append(p);
        buf.append(".class");
        return Ok(buf);
      }
    }
    if use_qualified_static(ctx, &f)? {
      let short = ctx.get_short_name_in_class_context(&build_java_class_name(&f.classname))?;
      buf.append_all_classes(&short, &f.classname);
      buf.append(".");
    }
  } else {
    let mut super_qualifier: Option<String> = None;

    if let Some(instance) = f.instance {
      if let Some(inst_var) = ctx.e(instance)?.as_var() {
        let pair = inst_var.var_version_pair();
        if let Some(m) = ctx.cur.method {
          // FIXME: remove
          let vp = ctx.method(m)?.varproc;
          if let Some(this_classname) = ctx.varproc(vp)?.this_vars.get(&pair) {
            if f.classname != *this_classname {
              // TODO: direct comparison to the super class?
              super_qualifier = Some(this_classname.clone());
            }
          }
        }
      }
    }

    if let Some(sq) = super_qualifier {
      expr_util::write_qualified_super(ctx, &mut buf, &sq)?;
    } else {
      if !f.is_qualifier {
        buf.push_newline_group(indent, 1);
      }
      let instance = f.instance.ok_or_else(|| DecompError::null("instance of a non static field is null"))?;
      ops::set_is_qualifier(ctx, instance)?;
      let mut buff = TextBuffer::new();
      let casted = expr_output::get_casted_exprent_simple(ctx, instance, &VarType::new(CodeType::Object, 0, Some(&f.classname)), &mut buff, indent, true)?;

      if casted || get_precedence(ctx, instance)? > 0 {
        buff.enclose_with_parens();
      }

      buf.append_buffer(buff)?;
      if allow_newline_after_qualifier(ctx, instance)? {
        buf.append_possible_newline();
      }
      if !f.is_qualifier {
        buf.pop_newline_group()?;
      }
    }

    if buf.content_equals(VAR_NAMELESS_ENCLOSURE) {
      // FIXME: workaround for field access of an anonymous enclosing class. Find a better way.
      buf.set_length(0);
    } else {
      buf.append(".");
    }
  }

  buf.add_bytecode_mapping_set(bc.as_ref());
  buf.append_field(&f.name, false, &f.classname, &f.name, &f.descriptor.descriptor_string);

  Ok(buf)
}

// ----------------------------------------------------------------------------
// var
// ----------------------------------------------------------------------------

fn write_name(buffer: &mut TextBuffer, name: &str, fallback: &str) {
  let write_name = if !var::is_valid_name(name) { fallback } else { name };
  buffer.append(write_name);
  if write_name != name {
    buffer.append("/* $VF was: ").append(name).append(" */");
  }
}

fn var_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let v = ctx.e(id)?.as_var().cloned().ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
  let bc = ctx.e(id)?.bytecode.clone();
  let mut buffer = TextBuffer::new();

  buffer.add_bytecode_mapping_set(bc.as_ref());

  if v.class_def {
    let vt = v.var_type.clone().ok_or_else(|| DecompError::null("class definition without type"))?;
    let child = ctx.class_node(vt.val()).ok_or_else(|| DecompError::null(format!("class node {} not found", vt.val())))?;
    crate::fernflower::class_writer::write_class(ctx, child, &mut buffer, indent)?;
    return Ok(buffer);
  }

  let var_version = v.var_version_pair();
  let fallback = var::var_ver_name(var_version, v.version);

  if v.definition {
    if !v.writing_pattern {
      if let Some(p) = v.processor {
        if ctx.varproc(p)?.get_var_final(var_version) == FinalType::ExplicitFinal {
          buffer.append("final ");
        }
      }
    }
    let definition_type = var::get_definition_var_type(ctx, id)?;
    let name = type_names::get_cast_type_name(ctx, &definition_type, true)?;
    if name == UNREPRESENTABLE_TYPE_STRING || v.is_intersection_type {
      buffer.append("var");
    } else {
      text_types::append_cast_type_name(ctx, &mut buffer, &definition_type)?;
    }

    buffer.append(" ");
  }

  let name = var::get_name(ctx, id)?;
  let method = ctx.cur.method;
  match method {
    Some(mut method) if name != "this" || v.index != 0 => {
      let mut var_index = v.index;
      let mut this_var: Option<String> = None;
      if let Some(p) = v.processor {
        // Resolve the method/varVersion this var came from
        let mut source = ctx.varproc(p)?.get_var_source(var_version).cloned();
        if let Some(node) = ctx.cur.node {
          let mut guard = 0usize;
          while let Some((key, src_pair)) = source {
            let w = ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("class node without wrapper"))?;
            method = ctx.wrapper(w)?.get_method_wrapper_by_key(&key).ok_or_else(|| DecompError::null(format!("method {} not found", key)))?;
            var_index = src_pair.var;
            let mvp = ctx.method(method)?.varproc;
            source = ctx.varproc(mvp)?.get_var_source(src_pair).cloned();
            guard += 1;
            if guard > 100_000 {
              return Err(DecompError::illegal_state("cyclic variable sources"));
            }
          }
        }

        this_var = ctx.varproc(p)?.this_vars.get(&var_version).cloned();
      }

      let mw = ctx.method(method)?;
      let mt = mw.method_struct.clone();
      let class_name = mw.class_struct.qualified_name.clone();
      let mvp = mw.varproc;
      let descriptor = MethodDescriptor::parse(&mt.descriptor)?;
      let original_index = ctx.varproc(mvp)?.get_var_original_index(var_index);
      let i = original_index.unwrap_or(var_index);
      let params_size: i32 = descriptor.params.iter().map(|p| p.stack_size).sum();
      let param = i <= params_size - if mt.has_modifier(ACC_STATIC) { 1 } else { 0 };

      if this_var.is_none() || !name.contains(".this") {
        let write_name = if !var::is_valid_name(&name) && !name.contains(".this") { fallback.clone() } else { name.clone() };

        buffer.append_variable(&write_name, v.definition, param, &class_name, &mt.name, &descriptor.to_string(), var_index, &name);
        if write_name != name {
          buffer.append("/* $VF was: ").append(&name).append(" */");
        }
      } else if let Some(tv) = &this_var {
        let i = name.find(".this").unwrap_or(0);
        buffer.append_class(name.get(..i).unwrap_or(""), false, tv);
        buffer.append(".");
        write_name(&mut buffer, name.get(i + 1..).unwrap_or(""), &fallback);
      }
    }
    _ => {
      let this_var = match v.processor {
        Some(p) => ctx.varproc(p)?.this_vars.get(&var_version).cloned(),
        None => None,
      };

      match this_var {
        Some(tv) if name.contains(".this") => {
          let i = name.find(".this").unwrap_or(0);
          buffer.append_class(name.get(..i).unwrap_or(""), false, &tv);
          buffer.append(".");
          write_name(&mut buffer, name.get(i + 1..).unwrap_or(""), &fallback);
        }
        _ => write_name(&mut buffer, &name, &fallback),
      }
    }
  }

  Ok(buffer)
}

// ----------------------------------------------------------------------------
// switch expressions
// ----------------------------------------------------------------------------

fn is_synthetic_throw_edge(ctx: &Ctx, edge: crate::ir::EdgeId) -> Result<bool> {
  let target = ctx.edge(edge)?.destination;
  if let Some(exprs) = &ctx.s(target)?.exprents {
    if let [target_expr] = exprs.as_slice() {
      if let Some(x) = ctx.e(*target_expr)?.as_exit() {
        if x.exit_type == ExitType::Throw {
          let value = x.value.ok_or_else(|| DecompError::null("thrown value is null"))?;
          let t = get_expr_type(ctx, value)?;
          return Ok(t.val() == "java/lang/IncompatibleClassChangeError" || t.val() == "java/lang/MatchException");
        }
      }
    }
  }
  Ok(false)
}

fn is_exhaustive(ctx: &Ctx, backing: StatId) -> Result<bool> {
  // exhaustive switches have a synthetic default edge of throw new IncompatibleClassChangeException()
  // see TestInlineSwitchExpression1
  // TODO: extend to exhaustive switch statements - consider MatchException
  let sw = ctx.s(backing)?.as_switch().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))?;
  let mut enum_values_seen: HashSet<String> = HashSet::new();
  for case_value in &sw.case_values {
    for e in case_value.iter().flatten() {
      // only enums
      if let Some(f) = ctx.e(*e)?.as_field() {
        if f.is_static {
          enum_values_seen.insert(f.name.to_string());
        }
      }
    }
  }
  let head = sw.head.ok_or_else(|| DecompError::null("switch head is null"))?;
  let head_type = get_expr_type(ctx, head)?;
  Ok(match struct_class(head_type.val()) {
    Some(c) if c.has_modifier(ACC_ENUM) => {
      c.get_fields().iter().filter(|f| f.has_modifier(ACC_ENUM)).all(|f| enum_values_seen.contains(f.name.as_str()))
    }
    _ => false,
  })
}

fn is_empty_default(ctx: &Ctx, block: StatId) -> Result<bool> {
  match &ctx.s(block)?.exprents {
    Some(e) if !e.is_empty() => return Ok(false),
    None => return Err(DecompError::null("basic block without expressions")),
    _ => {}
  }
  Ok(ctx.get_successor_edge_view(block, TYPE_BREAK)?.len() == 1)
}

fn mark_writing_pattern(ctx: &mut Ctx, value: ExprId) -> Result<ExprId> {
  // Pattern matching variables
  let ops_ = ops::get_all_exprents(ctx, value)?;
  let pat = *ops_.get(2).ok_or_else(|| DecompError::index("Index 2 out of bounds"))?;
  for var in pattern::get_pattern_vars(ctx, pat)? {
    if let Some(v) = ctx.em(var)?.as_var_mut() {
      v.writing_pattern = true;
    }
  }
  Ok(pat)
}

/// Writes a case label value (`case` value of switch statements and expressions).
pub fn write_case_value(ctx: &mut Ctx, buf: &mut TextBuffer, value: ExprId, indent: i32) -> Result<()> {
  if let Some(field) = ctx.e(value)?.as_field().cloned() {
    if field.is_static {
      // enum values
      buf.append_field(&field.name, false, &field.classname, &field.name, &field.descriptor.descriptor_string);
      return Ok(());
    }
  }
  if ctx.e(value)?.is_function_type(FunctionType::Instanceof) {
    let pat = mark_writing_pattern(ctx, value)?;
    let t = to_java(ctx, pat, indent)?;
    buf.append_buffer(t)?;
    return Ok(());
  }
  let t = to_java(ctx, value, indent)?;
  buf.append_buffer(t)?;
  Ok(())
}

/// `value.copy(); setConstType(type)`: a copy of a constant case value with the given type.
pub fn retyped_const_copy(ctx: &mut Ctx, value: ExprId, t: &VarType) -> Result<ExprId> {
  let copy = ops::copy(ctx, value)?;
  if let Some(c) = ctx.em(copy)?.as_const_mut() {
    c.const_type = t.clone();
  }
  Ok(copy)
}

fn switch_to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let se = ctx.e(id)?.as_switch().cloned().ok_or_else(|| DecompError::class_cast("not a SwitchExprent"))?;
  let backing = se.backing;

  // Validity checks
  if !ctx.s(backing)?.phantom {
    return Err(DecompError::illegal_state("Switch expression backing statement isn't phantom!"));
  }

  let mut buf = TextBuffer::new();

  let sw = ctx.s(backing)?.as_switch().cloned().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))?;
  let head = sw.head.ok_or_else(|| DecompError::null("switch head is null"))?;
  let switch_type = get_expr_type(ctx, head)?;
  let exhaustive = is_exhaustive(ctx, backing)?;

  let ht = to_java(ctx, head, indent)?;
  buf.append_buffer(ht)?.append(" {").append_line_separator();

  for (i, stat) in sw.case_statements.iter().enumerate() {
    let stat = *stat;
    let edges = sw.case_edges.get(i).cloned().ok_or_else(|| DecompError::index("case edges"))?;
    let values = sw.case_values.get(i).cloned().ok_or_else(|| DecompError::index("case values"))?;
    let guard = sw.case_guards.get(i).copied().flatten();

    let mut has_default = false;
    // As switch expressions can be compiled to a tableswitch, any gaps will contain a jump to the default element.
    // Switch expressions cannot have a case point to the same statement as the default, so we check for default first and don't check for cases if it exists [TestConstructorSwitchExpression1]
    for edge in &edges {
      if Some(*edge) == sw.default_edge {
        if exhaustive && is_synthetic_throw_edge(ctx, *edge)? {
          break; // just don't mark as default
        }
        has_default = true;
        break;
      }
    }

    let mut has_edge = false;
    for (j, edge) in edges.iter().enumerate() {
      let value = if Some(*edge) == sw.default_edge && values.len() <= j {
        // a total branch in j17 would act as a null branch too
        Some(constructors::new_null(ctx)?)
      } else {
        *values.get(j).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", j, values.len())))?
      };
      let mut value = match value {
        // TODO: how can this be null? Is it trying to inject a synthetic case value in switch-on-string processing? [TestSwitchDefaultBefore]
        None => continue,
        Some(v) => v,
      };

      // only a null label changes `default` label semantics
      if has_default && !get_expr_type(ctx, value)?.is_constant(&VARTYPE_NULL) {
        continue;
      }

      if !has_edge {
        buf.append_indent(indent + 1).append("case ");
      } else {
        buf.append(", ");
      }

      if ctx.e(value)?.is_const() && !se.standalone && get_expr_type(ctx, value)? != VARTYPE_NULL {
        value = retyped_const_copy(ctx, value, &switch_type)?;
      }

      write_case_value(ctx, &mut buf, value, indent)?;

      has_edge = true;
    }

    if let Some(g) = guard {
      let t = to_java(ctx, g, 0)?;
      buf.append(" when ").append_buffer(t)?;
    }

    if has_default {
      if !has_edge {
        // Don't write 'default -> {}'
        if ctx.s(stat)?.type_ == StatementType::BasicBlock && is_empty_default(ctx, stat)? {
          continue;
        }

        buf.append_indent(indent + 1).append("default");
      } else {
        buf.append(", default");
      }
      has_edge = true;
    }

    if !has_edge {
      // if we're the synthetic throw edge, we have no cases
      continue;
    }

    buf.append(" -> ");

    let mut simple = ctx.s(stat)?.type_ == StatementType::BasicBlock;

    if let Some(e) = &ctx.s(stat)?.exprents {
      if e.len() != 1 {
        simple = false;
      }
    }

    // Single yield or throw
    if simple {
      let exprent = *ctx
        .s(stat)?
        .exprents
        .as_ref()
        .and_then(|e| e.first())
        .ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;

      match &ctx.e(exprent)?.kind {
        ExprKind::Yield(y) => {
          let content = y.content;
          if ctx.e(content)?.is_const() && get_expr_type(ctx, content)? != VARTYPE_NULL {
            if let Some(c) = ctx.em(content)?.as_const_mut() {
              c.const_type = se.type_.clone();
            }
          }
          let mut t = to_java(ctx, content, indent + 1)?;
          t.append(";");
          buf.append_buffer(t)?;
        }
        ExprKind::Exit(x) => {
          if x.exit_type == ExitType::Throw {
            let mut t = to_java(ctx, exprent, indent + 1)?;
            t.append(";");
            buf.append_buffer(t)?;
          } else {
            return Err(DecompError::illegal_state("Can't have return in switch expression"));
          }
        }
        _ => {
          // Catchall
          let mut t = to_java(ctx, exprent, indent + 1)?;
          t.append(";");
          buf.append_buffer(t)?;
        }
      }
    } else {
      buf.append("{");
      buf.append_line_separator();
      let stat_buf = stats::to_java::to_java(ctx, stat, indent + 2)?;
      buf.append_buffer(stat_buf)?;
      buf.append_indent(indent + 1).append("}");
    }

    buf.append_line_separator();
  }

  buf.append_indent(indent).append("}");

  Ok(buf)
}
