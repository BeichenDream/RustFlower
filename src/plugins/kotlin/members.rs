//! The output of the Kotlin elements: `KType.stringify`, `KParameter.stringify`,
//! `KFunction.stringify`, `KProperty.stringify`, `KConstructor.stringify`/`writePrimaryConstructor`,
//! `KContract.stringify` and `DefaultArgsMap`.

use foldhash::{HashMap, HashMapExt};

use crate::code::code_constants::{ACC_INTERFACE, ACC_STATIC};
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, MethodId, WrapperId};
use crate::modules::decompiler::exps::to_java::to_java as expr_to_java;
use crate::modules::decompiler::exps::{invocation_java, ops, var, ExprKind};
use crate::modules::decompiler::flow::flatten_statements_helper::FlattenStatementsHelper;
use crate::modules::decompiler::stats::to_java::to_java as stat_to_java;
use crate::modules::decompiler::stats::StatementType;
use crate::modules::decompiler::exps::to_java::{annotation_data_to_java, annotation_value_to_expr};
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::var_type::{VarType, VARTYPE_VOID};
use crate::structs::struct_class::StructClass;
use crate::util::interpreter_util::make_unique_key;
use crate::util::text_buffer::TextBuffer;

use super::expr::{self, KExpr};
use super::kstruct::{
  self, DefaultArgsSource, KConstructor, KContract, KEffect, KElement, KExpression, KFunction, KInitializer, KParameter, KProperty, KType, MethodRef, ParamRef,
  TypeArgument,
};
use super::kutils::{self, append_visibility, to_valid_kotlin_identifier};
use super::metadata::flags::*;
use super::metadata::proto::{ClassKind, EffectType, Modality, Projection, Visibility};
use super::writer::{self, append_annotations, append_jvm_annotations, Target};
use super::{SHOW_PUBLIC_VISIBILITY, UNKNOWN_DEFAULT_ARG_STRING};

fn ident(name: &str) -> String {
  to_valid_kotlin_identifier(Some(name)).unwrap_or_default()
}

fn modality_name(m: Option<Modality>) -> Result<String> {
  Ok(m.ok_or_else(|| DecompError::null("unknown modality"))?.java_name().to_lowercase())
}

// ----------------------------------------------------------------------------
// types and parameters
// ----------------------------------------------------------------------------

/// `KType.stringify(indent)`
pub fn stringify_type(ctx: &mut Ctx, t: &KType, indent: i32) -> Result<TextBuffer> {
  let _g = crate::util::depth::guard()?;
  let mut buf = TextBuffer::new();

  if let Some(name) = &t.type_parameter_name {
    buf.append(name);
    if t.is_nullable {
      buf.append("?");
    }

    return Ok(buf);
  }

  if !t.kotlin_type.starts_with("kotlin/Function") {
    // Non-functions are essentially equivalent to Java generic types
    let type_name = t.kotlin_type.replace('/', ".");
    let short = ctx.get_short_name(&type_name)?;
    buf.append(&short);

    if let Some(type_arguments) = &t.type_arguments {
      buf.append("<");
      buf.push_newline_group(indent, 1);
      buf.append_possible_newline();
      let mut first = true;
      for type_argument in type_arguments {
        if !first {
          buf.append(",").append_possible_newline_str(" ");
        }
        let a = stringify_type_argument(ctx, type_argument, indent + 1)?;
        buf.append_buffer(a)?;
        first = false;
      }
      buf.append_possible_newline_alt("", true);
      buf.append(">");
      buf.pop_newline_group()?;
    }

    if t.is_nullable {
      buf.append("?");
    }
  } else {
    // Metadata-defined function types always have all param types listed instead of defaulting to `FunctionN`
    let type_arguments = t.type_arguments.as_ref().ok_or_else(|| DecompError::null("function type without type arguments"))?;
    buf.append(if t.is_nullable { "((" } else { "(" });
    buf.push_newline_group(indent, 1);
    buf.append_possible_newline();
    let n = type_arguments.len();
    for (i, a) in type_arguments.iter().take(n.saturating_sub(1)).enumerate() {
      if i != 0 {
        buf.append(",").append_possible_newline_str(" ");
      }
      let s = stringify_type_argument(ctx, a, indent + 1)?;
      buf.append_buffer(s)?;
    }
    buf.append_possible_newline_alt("", true);
    buf.pop_newline_group()?;
    buf.append(") -> ");
    let last = type_arguments.last().ok_or_else(|| DecompError::index("Index -1 out of bounds for length 0"))?;
    let s = stringify_type_argument(ctx, last, indent + 1)?;
    buf.append_buffer(s)?;
    if t.is_nullable {
      buf.append(")?");
    }
  }

  Ok(buf)
}

/// `KType.TypeArgument.stringify(indent)`
fn stringify_type_argument(ctx: &mut Ctx, a: &TypeArgument, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();
  match a.type_projection {
    Projection::In => {
      buf.append("in ");
    }
    Projection::Out => {
      buf.append("out ");
    }
    Projection::Star => {
      buf.append("*");
      return Ok(buf);
    }
    Projection::Inv => {}
  }
  let t = stringify_type(ctx, &a.type_, indent)?;
  buf.append_buffer(t)?;
  Ok(buf)
}

/// `KParameter.stringify(indent, buf)`
pub fn stringify_parameter(ctx: &mut Ctx, p: &KParameter, indent: i32, buf: &mut TextBuffer) -> Result<()> {
  if IS_CROSSINLINE.get(p.flags) {
    buf.append("crossinline ");
  }

  if IS_NOINLINE.get(p.flags) {
    buf.append("noinline ");
  }

  // Vararg types are a bit odd to say the least
  let is_vararg = p.vararg_type.is_some() && p.type_.kotlin_type == "kotlin/Array";

  if is_vararg {
    buf.append("vararg ");
  }

  buf.append(&ident(&p.name)).append(": ");

  let t = match (&p.vararg_type, is_vararg) {
    (Some(v), true) => v,
    _ => &p.type_,
  };
  let s = stringify_type(ctx, t, indent + 1)?;
  buf.append_buffer(s)?;
  Ok(())
}

// ----------------------------------------------------------------------------
// default arguments
// ----------------------------------------------------------------------------

/// `DefaultArgsMap`: the default values of parameters, by parameter index.
pub struct DefaultArgsMap {
  map: HashMap<usize, ExprId>,
}

fn method_wrapper(ctx: &Ctx, wrapper: WrapperId, m: &MethodRef) -> Result<Option<MethodId>> {
  Ok(ctx.wrapper(wrapper)?.get_method_wrapper(&m.name, &m.desc))
}

/// `MethodWrapper.getOrBuildGraph()`
fn get_or_build_graph(ctx: &mut Ctx, m: MethodId) -> Result<crate::modules::decompiler::flow::direct_graph::DirectGraph> {
  if let Some(g) = ctx.method(m)?.graph.clone() {
    return Ok(g);
  }
  let root = ctx.method(m)?.root.ok_or_else(|| DecompError::null("method without graph"))?;
  let g = FlattenStatementsHelper::build(ctx, root)?;
  ctx.method_mut(m)?.graph = Some(g.clone());
  Ok(g)
}

impl DefaultArgsMap {
  /// The default arguments of a supplier (`defaultArgsSupplier.apply(wrapper)`).
  pub fn of(ctx: &mut Ctx, wrapper: WrapperId, source: &DefaultArgsSource, params: &[KParameter]) -> Result<DefaultArgsMap> {
    match source {
      DefaultArgsSource::Method { defaults, calling } => {
        let defaults = method_wrapper(ctx, wrapper, defaults)?;
        let calling = method_wrapper(ctx, wrapper, calling)?;
        Self::from(ctx, defaults, calling, params)
      }
      DefaultArgsSource::Annotation { class_name } => {
        let cl = decompiler_context::struct_context().and_then(|c| c.get_class(class_name)).ok_or_else(|| DecompError::null("annotation class not found"))?;
        Self::from_annotation(ctx, &cl)
      }
      DefaultArgsSource::Failed => Err(DecompError::illegal_state("Attempted to read default arguments for failed lambda")),
    }
  }

  /// `DefaultArgsMap.from(defaults, calling, params)`
  fn from(ctx: &mut Ctx, defaults: Option<MethodId>, calling: Option<MethodId>, params: &[KParameter]) -> Result<DefaultArgsMap> {
    let defaults = match defaults {
      Some(d) => d,
      None => return Ok(DefaultArgsMap { map: HashMap::new() }),
    };
    let calling = calling.ok_or_else(|| DecompError::null("calling method of default arguments"))?;

    let mut map = HashMap::new();

    let mut start_of_bitmasks = 0;

    let calling_mt = ctx.method(calling)?.method_struct.clone();
    if !calling_mt.has_modifier(ACC_STATIC) {
      // "this" fills the first variable slot
      start_of_bitmasks += 1;
    }

    for v in MethodDescriptor::parse(&calling_mt.descriptor)?.params.iter() {
      start_of_bitmasks += v.stack_size;
    }

    let graph = get_or_build_graph(ctx, defaults)?;
    for index in 0..graph.nodes.len() {
      let node = match graph.nodes.get(index) {
        Some(n) => *n,
        None => break,
      };
      let statement = graph.node(node)?.statement;
      if ctx.s(statement)?.type_ != StatementType::If {
        continue;
      }
      let head = ctx.s(statement)?.as_if().and_then(|d| d.head).ok_or_else(|| DecompError::null("if statement without head"))?;
      let condition = ctx.e(head)?.as_if().map(|i| i.condition).ok_or_else(|| DecompError::class_cast("not an IfExprent"))?;

      let function_op0 = match ctx.e(condition)?.as_function() {
        Some(f) => f.operand(0)?,
        None => continue,
      };
      let (check, mask) = match ctx.e(function_op0)?.as_function() {
        Some(bitmask) if bitmask.lst_operands.len() == 2 => (bitmask.operand(0)?, bitmask.operand(1)?),
        _ => continue,
      };

      let var_index = match (ctx.e(check)?.as_var(), ctx.e(mask)?.as_const()) {
        (Some(v), Some(_)) => v.index,
        _ => continue,
      };

      let mask_value = ctx.e(mask)?.as_const().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?.int_value()?;
      let mut mask_index = (var_index - start_of_bitmasks).wrapping_mul(32);
      for i in 0..32 {
        if (mask_value & (1i32 << i)) != 0 {
          mask_index += i;
          break;
        }
      }

      let ifstat = ctx.s(statement)?.as_if().and_then(|d| d.ifstat).ok_or_else(|| DecompError::null("if statement without if branch"))?;
      let expr = *ctx
        .s(ifstat)?
        .exprents
        .as_ref()
        .ok_or_else(|| {
          DecompError::null(
            "Cannot invoke \"java.util.List.get(int)\" because the return value of \"org.jetbrains.java.decompiler.modules.decompiler.stats.Statement.getExprents()\" is null",
          )
        })?
        .first()
        .ok_or_else(|| DecompError::list_index(0, 0))?;
      if let Some(right) = ctx.e(expr)?.as_assignment().map(|a| a.right) {
        let right = ops::copy(ctx, right)?;
        update_exprent(ctx, right, calling)?;
        let index = usize::try_from(mask_index).ok().filter(|i| *i < params.len()).ok_or_else(|| {
          DecompError::index(format!("Index {} out of bounds for length {}", mask_index, params.len()))
        })?;
        map.insert(index, right);
      }
    }

    Ok(DefaultArgsMap { map })
  }

  /// `DefaultArgsMap.fromAnnotation(cl)`
  fn from_annotation(ctx: &mut Ctx, cl: &StructClass) -> Result<DefaultArgsMap> {
    let primary = match kstruct::primary_constructor(cl) {
      Some(p) => p,
      None => return Ok(DefaultArgsMap { map: HashMap::new() }),
    };
    let primary = match &*primary {
      KElement::Constructor(c) => c,
      _ => return Err(DecompError::class_cast("primary constructor is no KConstructor")),
    };

    let mut defaults_by_name: HashMap<String, crate::structs::annotation::AnnotationValue> = HashMap::new();
    for mt in kstruct::class_methods(cl) {
      let name = match kstruct::kelement_of_method(&mt).as_deref() {
        Some(KElement::Property(p)) => p.name.clone(),
        _ => continue,
      };
      if let Some(default) = mt.attributes.annotation_default() {
        if defaults_by_name.insert(name.clone(), default.clone()).is_some() {
          return Err(DecompError::illegal_state(format!("Duplicate key {}", name)));
        }
      }
    }

    let mut map = HashMap::new();
    for (i, param) in primary.parameters.iter().enumerate() {
      let attr = match defaults_by_name.get(&param.name) {
        Some(a) => a.clone(),
        None => continue,
      };

      let default_value = annotation_value_to_expr(ctx, &attr)?;
      let e = kutils::replace_exprent(ctx, default_value)?.unwrap_or(default_value);
      if matches!(expr::kexpr(ctx, e)?, Some(KExpr::New { .. })) {
        expr::set_in_annotation(ctx, e, true)?;
      }

      map.insert(i, e);
    }

    Ok(DefaultArgsMap { map })
  }

  /// `DefaultArgsMap.toJava(parameter, indent)`
  pub fn to_java(&self, ctx: &mut Ctx, parameter: usize, indent: i32) -> Result<TextBuffer> {
    let mut buffer = TextBuffer::new();
    let arg_string = decompiler_context::get_property_str(UNKNOWN_DEFAULT_ARG_STRING);

    match self.map.get(&parameter) {
      None => {
        if !arg_string.is_empty() {
          buffer.append(" = ").append(&arg_string);
        }
      }
      Some(e) => {
        let t = expr_to_java(ctx, *e, indent)?;
        buffer.append(" = ").append_buffer(t)?;
      }
    }

    Ok(buffer)
  }
}

/// `DefaultArgsMap.updateExprent(expr, calling)`
fn update_exprent(ctx: &mut Ctx, expr: ExprId, calling: MethodId) -> Result<()> {
  let _g = crate::util::depth::guard()?;
  if let Some(index) = ctx.e(expr)?.as_var().map(|v| v.index) {
    let mt = ctx.method(calling)?.method_struct.clone();
    if let Some(table) = mt.local_variable_attr() {
      // calling.varproc.findLVT(varExpr, 0)
      let lvt = table.variables().iter().find(|v| v.version.var == index && v.get_start() == 0).cloned();
      if let Some(l) = lvt {
        var::set_lvt(ctx, expr, Some(l))?;
      }
    }
  }

  for child in ops::get_all_exprents(ctx, expr)? {
    update_exprent(ctx, child, calling)?;
  }
  Ok(())
}

// ----------------------------------------------------------------------------
// functions
// ----------------------------------------------------------------------------

fn method_body(ctx: &mut Ctx, buf: &mut TextBuffer, method_wrapper: MethodId, class_name: &str, method_key: &str, indent: i32, contract: bool) -> Result<()> {
  let root = ctx.method(method_wrapper)?.root;
  if let (Some(root), true) = (root, ctx.method(method_wrapper)?.decompile_error.is_none()) {
    let r = (|| -> Result<()> {
      let mut body = stat_to_java(ctx, root, indent + 1)?;
      body.add_bytecode_mapping_set(kutils::dummy_exit_bytecode(ctx, root)?.as_ref());
      if body.length() != 0 && contract {
        buf.append_line_separator();
      }

      buf.append_buffer_with(body, Some(class_name), Some(method_key))?;
      Ok(())
    })();
    if let Err(t) = r {
      if t.is_cancelled() {
        return Err(t);
      }
      let mt = ctx.method(method_wrapper)?.method_struct.clone();
      let message = format!("Method {} {} in class {} couldn't be written.", mt.name, mt.descriptor, class_name);
      decompiler_context::log_err(&message, Severity::Warn, &t);
      ctx.method_mut(method_wrapper)?.decompile_error = Some(t);
    }
  }

  if ctx.method(method_wrapper)?.decompile_error.is_some() {
    writer::dump_error(ctx, buf, method_wrapper, indent + 1)?;
  }
  Ok(())
}

/// `KFunction.stringify(wrapper, indent)`
pub fn stringify_function(ctx: &mut Ctx, f: &KFunction, wrapper: WrapperId, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();
  let class_name = f.class_name.clone().ok_or_else(|| DecompError::null("function without class"))?;
  let mref = f.method.clone().ok_or_else(|| DecompError::null("function without method"))?;
  let class_struct = decompiler_context::struct_context().and_then(|c| c.get_class(&class_name)).ok_or_else(|| DecompError::null("class of the function"))?;
  let method_struct = kstruct::find_method(&class_struct, &mref.name, &mref.desc).ok_or_else(|| DecompError::null("method of the function"))?;

  append_annotations(ctx, &mut buf, indent, Target::Method(&method_struct), crate::structs::annotation::METHOD_RETURN_TYPE)?;
  let is_in_file = matches!(kstruct::kelement_of_class(&class_struct).as_deref(), Some(KElement::File(_)));
  append_jvm_annotations(ctx, &mut buf, indent, Target::Method(&method_struct), false, is_in_file, &class_struct, crate::structs::annotation::METHOD_RETURN_TYPE)?;

  let method_key = make_unique_key(&method_struct.name, &method_struct.descriptor);

  buf.append_indent(indent);

  if !f.context_receiver_types.is_empty() {
    buf.append("context(");
    let mut first = true;
    for t in &f.context_receiver_types {
      if !first {
        buf.append(", ");
      }

      let s = stringify_type(ctx, t, indent + 1)?;
      buf.append_buffer(s)?;
      first = false;
    }
    buf.append(")").append_line_separator().append_indent(indent);
  }

  if VISIBILITY.get(f.flags) != Some(Visibility::Public) || decompiler_context::get_option(SHOW_PUBLIC_VISIBILITY) {
    append_visibility(&mut buf, VISIBILITY.get(f.flags))?;
  }

  if IS_EXPECT_FUNCTION.get(f.flags) {
    buf.append("expect ");
  }

  if MODALITY.get(f.flags) != Some(Modality::Final) {
    if !f.known_override || MODALITY.get(f.flags) != Some(Modality::Open) {
      buf.append(&modality_name(MODALITY.get(f.flags))?).append_char(' ');
    }
  }

  if IS_EXTERNAL_FUNCTION.get(f.flags) {
    buf.append("external ");
  }

  if f.known_override {
    buf.append("override ");
  }

  if IS_TAILREC.get(f.flags) {
    buf.append("tailrec ");
  }

  if IS_SUSPEND.get(f.flags) {
    buf.append("suspend ");
  }

  if IS_INLINE.get(f.flags) {
    buf.append("inline ");
  }

  if IS_INFIX.get(f.flags) {
    buf.append("infix ");
  }

  if IS_OPERATOR.get(f.flags) {
    buf.append("operator ");
  }

  buf.append("fun ");

  let complex_type_params: Vec<&kstruct::KTypeParameter> = f.type_parameters.iter().filter(|tp| tp.upper_bounds.len() > 1).collect();

  if !f.type_parameters.is_empty() {
    buf.append_char('<');

    for (i, tp) in f.type_parameters.iter().enumerate() {
      if tp.reified {
        buf.append("reified ");
      }

      buf.append(&ident(&tp.name));

      if tp.upper_bounds.len() == 1 {
        let b = tp.upper_bounds.first().ok_or_else(|| DecompError::index("Index 0 out of bounds"))?;
        let s = stringify_type(ctx, b, indent + 1)?;
        buf.append(" : ").append_buffer(s)?;
      }

      if i + 1 < f.type_parameters.len() {
        buf.append(", ");
      }
    }

    buf.append("> ");
  }

  if let Some(receiver_type) = &f.receiver_type {
    // Function types need parentheses around the receiver type, but that happens in KType.stringify only if it's nullable
    // so we need to wrap in the case of non-nullable function types
    let wrap = !receiver_type.is_nullable && receiver_type.kotlin_type.starts_with("kotlin/Function");
    if wrap {
      buf.append("(");
    }
    let s = stringify_type(ctx, receiver_type, indent + 1)?;
    buf.append_buffer(s)?;
    if wrap {
      buf.append(")");
    }

    buf.append(".");
  }

  buf.append(&ident(&f.name)).append_char('(').push_newline_group(indent, 1).append_possible_newline_str("");

  let mut first = true;
  for (i, parameter) in f.parameters.iter().enumerate() {
    if !first {
      buf.append(",").append_possible_newline_str(" ");
    }

    first = false;

    stringify_parameter(ctx, parameter, indent + 1, &mut buf)?;
    if DECLARES_DEFAULT_VALUE.get(parameter.flags) {
      let map = DefaultArgsMap::of(ctx, wrapper, &f.default_args, &f.parameters)?;
      let d = map.to_java(ctx, i, indent + 1)?;
      buf.append_buffer_with(d, Some(&class_name), Some(&method_key))?;
    }
  }

  buf.append_possible_newline_alt("", true);
  buf.pop_newline_group()?;
  buf.append_char(')');

  if f.return_type.var_type.type_ != VARTYPE_VOID.type_ {
    let s = stringify_type(ctx, &f.return_type, indent + 1)?;
    buf.append(": ").append_buffer(s)?;
  }

  if complex_type_params.is_empty() {
    buf.append_char(' ');
  } else {
    buf.push_newline_group(indent, 1).append_possible_newline_str(" ").append("where ");

    first = true;
    for tp in &complex_type_params {
      for upper_bound in &tp.upper_bounds {
        if !first {
          buf.append_possible_newline_str(",").append_possible_newline_str(" ");
        }

        let s = stringify_type(ctx, upper_bound, indent + 1)?;
        buf.append(&ident(&tp.name)).append(" : ").append_buffer(s)?;

        first = false;
      }
    }

    buf.append_possible_newline_alt(" ", true);
    buf.pop_newline_group()?;
  }

  buf.append_char('{').append_line_separator();

  if let Some(contract) = &f.contract {
    let c = stringify_contract(ctx, contract, indent + 1)?;
    buf.append_buffer(c)?;
  }

  let method_wrapper = method_wrapper(ctx, wrapper, &mref)?.ok_or_else(|| DecompError::null("method wrapper of the function"))?;
  method_body(ctx, &mut buf, method_wrapper, &class_name, &method_key, indent, f.contract.is_some())?;

  buf.append_indent(indent).append_char('}').append_line_separator();

  Ok(buf)
}

// ----------------------------------------------------------------------------
// properties
// ----------------------------------------------------------------------------

/// `initializer.apply(classWrapper)`
fn property_initializer(ctx: &mut Ctx, wrapper: WrapperId, initializer: &KInitializer) -> Result<Option<ExprId>> {
  match initializer {
    KInitializer::Static(key) => Ok(ctx.wrapper(wrapper)?.static_field_initializers.get_with_key(key).copied()),
    KInitializer::Dynamic(key) => Ok(ctx.wrapper(wrapper)?.dynamic_field_initializers.get_with_key(key).copied()),
    KInitializer::Constant { const_type, unsigned, value } => Ok(Some(expr::new_k_const(ctx, const_type.clone(), *unsigned, value.clone(), false, None)?)),
  }
}

/// `KProperty.stringify(classWrapper, indent)`
pub fn stringify_property(ctx: &mut Ctx, p: &KProperty, wrapper: WrapperId, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();
  let class_struct = decompiler_context::struct_context().and_then(|c| c.get_class(&p.class_name)).ok_or_else(|| DecompError::null("class of the property"))?;

  if HAS_ANNOTATIONS.get(p.flags) {
    for anno in &p.annotations {
      let a = annotation_data_to_java(ctx, anno, indent)?;
      buf.append_indent(indent).append_buffer(a)?.append_line_separator();
    }
  }

  buf.append_indent(indent);

  // Modifiers in the order that Kotlin's coding conventions specify
  append_visibility(&mut buf, VISIBILITY.get(p.flags))?;

  if IS_EXPECT_PROPERTY.get(p.flags) {
    buf.append("expect ");
  }

  if MODALITY.get(p.flags) == Some(Modality::Final) {
    buf.append(if IS_CONST.get(p.flags) { "const " } else { "final " });
  } else if !class_struct.has_modifier(ACC_INTERFACE) || MODALITY.get(p.flags) != Some(Modality::Abstract) {
    buf.append(&modality_name(MODALITY.get(p.flags))?).append_char(' ');
  }

  if IS_EXTERNAL_PROPERTY.get(p.flags) {
    buf.append("external ");
  }

  if IS_LATEINIT.get(p.flags) {
    buf.append("lateinit ");
  }

  let t = p.type_.as_ref().ok_or_else(|| DecompError::null("property without type"))?;
  let ts = stringify_type(ctx, t, indent)?;
  buf.append(if IS_VAR.get(p.flags) { "var " } else { "val " }).append(&ident(&p.name)).append(": ").append_buffer(ts)?;

  if let Some(initializer) = &p.initializer {
    if let Some(e) = property_initializer(ctx, wrapper, initializer)? {
      let initializer_buf = expr_to_java(ctx, e, indent)?;
      if IS_DELEGATED.get(p.flags) {
        buf.append(" by ").append_buffer(initializer_buf)?;
      } else {
        buf.append(" =").push_newline_group(indent, 1).append_possible_newline_str(" ").append_buffer(initializer_buf)?;
        buf.pop_newline_group()?;
      }
    }
  }

  // Custom getters and setters, and possible modifier differences
  match &p.getter {
    Some(getter) if IS_NOT_DEFAULT.get(getter.flags) => {
      buf.push_newline_group(indent, 1).append_line_separator().append_indent(indent + 1);

      append_visibility(&mut buf, VISIBILITY.get(getter.flags))?;

      buf.append(&modality_name(MODALITY.get(getter.flags))?).append_char(' ');

      if IS_EXTERNAL_ACCESSOR.get(getter.flags) {
        buf.append("external ");
      }

      if IS_INLINE_ACCESSOR.get(getter.flags) {
        buf.append("inline ");
      }

      buf.append("get() ");

      let mw = method_wrapper(ctx, wrapper, &getter.method)?.ok_or_else(|| DecompError::null("getter method wrapper"))?;
      writer::write_method_body(ctx, &class_struct, mw, &mut buf, indent + 1, false)?;

      buf.pop_newline_group()?;
    }
    Some(getter) if IS_EXTERNAL_ACCESSOR.get(getter.flags) => {
      buf.append_line_separator().append_indent(indent + 1).append("external get");
    }
    _ => {}
  }

  match &p.setter {
    Some(setter) if IS_NOT_DEFAULT.get(setter.flags) => {
      buf.push_newline_group(indent, 1).append_line_separator().append_indent(indent + 1);

      append_visibility(&mut buf, VISIBILITY.get(setter.flags))?;

      buf.append(&modality_name(MODALITY.get(setter.flags))?).append_char(' ');

      if IS_EXTERNAL_ACCESSOR.get(setter.flags) {
        buf.append("external ");
      }

      if IS_INLINE_ACCESSOR.get(setter.flags) {
        buf.append("inline ");
      }

      buf.append("set(").append(p.setter_param_name.as_deref().unwrap_or("null")).append(") ");

      let mw = method_wrapper(ctx, wrapper, &setter.method)?.ok_or_else(|| DecompError::null("setter method wrapper"))?;
      writer::write_method_body(ctx, &class_struct, mw, &mut buf, indent + 1, false)?;

      buf.pop_newline_group()?;
    }
    Some(setter)
      if IS_EXTERNAL_ACCESSOR.get(setter.flags) || VISIBILITY.get(setter.flags) != VISIBILITY.get(p.flags) || MODALITY.get(setter.flags) != MODALITY.get(p.flags) =>
    {
      buf.append_line_separator().append_indent(indent + 1);

      if VISIBILITY.get(setter.flags) != VISIBILITY.get(p.flags) {
        append_visibility(&mut buf, VISIBILITY.get(setter.flags))?;
      }

      if MODALITY.get(setter.flags) != MODALITY.get(p.flags) {
        buf.append(&modality_name(MODALITY.get(setter.flags))?).append_char(' ');
      }

      if IS_EXTERNAL_ACCESSOR.get(setter.flags) {
        buf.append("external ");
      }

      buf.append("set");
    }
    Some(_) => {}
    None => {
      if IS_VAR.get(p.flags) && VISIBILITY.get(p.flags) != Some(Visibility::Private) {
        // Special case: no setter is generated if it's a var with a private setter
        buf.append_line_separator().append_indent(indent + 1).append("private set");
      }
    }
  }

  Ok(buf)
}

// ----------------------------------------------------------------------------
// constructors
// ----------------------------------------------------------------------------

/// `KConstructor.shouldHideConstructor()`
fn should_hide_constructor(c: &KConstructor) -> bool {
  if !c.is_primary || !c.parameters.is_empty() || !decompiler_context::get_option(prefs::HIDE_DEFAULT_CONSTRUCTOR) {
    return false;
  }

  if VISIBILITY.get(c.flags) != VISIBILITY.get(c.class_flags) && CLASS_KIND.get(c.class_flags) != Some(ClassKind::EnumClass) {
    return false;
  }

  true
}

/// `methodWrapper.getOrBuildGraph().first.exprents`
fn graph_first_exprents(ctx: &mut Ctx, mw: MethodId) -> Result<(crate::modules::decompiler::flow::direct_graph::DirectGraph, Vec<ExprId>)> {
  let graph = get_or_build_graph(ctx, mw)?;
  let first = graph.first()?;
  let exprents = graph.exprents(ctx, first)?;
  Ok((graph, exprents))
}

/// `methodWrapper.getOrBuildGraph().first.exprents.remove(0)`
fn graph_first_remove(ctx: &mut Ctx, mw: MethodId) -> Result<()> {
  let mut graph = get_or_build_graph(ctx, mw)?;
  let first = graph.first()?;
  graph.remove_exprent(ctx, first, 0)?;
  ctx.method_mut(mw)?.graph = Some(graph);
  Ok(())
}

fn write_constructor_parameters(ctx: &mut Ctx, c: &KConstructor, wrapper: WrapperId, buf: &mut TextBuffer, indent: i32, method_key: &str) -> Result<()> {
  let mut first = true;
  for (i, parameter) in c.parameters.iter().enumerate() {
    if !first {
      buf.append(",").append_possible_newline_str(" ");
    }

    first = false;

    stringify_parameter(ctx, parameter, indent + 1, buf)?;

    if DECLARES_DEFAULT_VALUE.get(parameter.flags) {
      let map = DefaultArgsMap::of(ctx, wrapper, &c.default_args, &c.parameters)?;
      let d = map.to_java(ctx, i, indent + 1)?;
      buf.append_buffer_with(d, Some(&c.class_name), Some(method_key))?;
    }
  }
  Ok(())
}

/// `KConstructor.stringify(wrapper, buffer, indent)`: returns whether the constructor was written.
pub fn stringify_constructor(ctx: &mut Ctx, c: &KConstructor, wrapper: WrapperId, buffer: &mut TextBuffer, indent: i32) -> Result<bool> {
  if should_hide_constructor(c) {
    return Ok(false);
  }

  let mut buf = TextBuffer::new();
  let mref = c.method.clone().ok_or_else(|| DecompError::null("constructor without method"))?;
  let method_wrapper = method_wrapper(ctx, wrapper, &mref)?.ok_or_else(|| DecompError::null("constructor method wrapper"))?;
  let root = ctx.method(method_wrapper)?.root;
  let mstruct = ctx.method(method_wrapper)?.method_struct.clone();
  let mclass = ctx.method(method_wrapper)?.class_struct.clone();

  let method_key = make_unique_key(&mstruct.name, &mstruct.descriptor);

  if !c.is_primary {
    if HAS_ANNOTATIONS.get(c.flags) {
      append_annotations(ctx, &mut buf, indent, Target::Method(&mstruct), crate::structs::annotation::METHOD_RETURN_TYPE)?;
      append_jvm_annotations(ctx, &mut buf, indent, Target::Method(&mstruct), false, false, &mclass, crate::structs::annotation::METHOD_RETURN_TYPE)?;
    }

    buf.append_indent(indent);

    if VISIBILITY.get(c.flags) != Some(Visibility::Public) || decompiler_context::get_option(SHOW_PUBLIC_VISIBILITY) {
      append_visibility(&mut buf, VISIBILITY.get(c.flags))?;
    }

    buf.append("constructor");

    buf.append("(").push_newline_group(indent, 1);

    write_constructor_parameters(ctx, c, wrapper, &mut buf, indent, &method_key)?;

    buf.append_possible_newline_alt("", true);
    buf.pop_newline_group()?;

    let method_descriptor = format!("{}{}", mref.name, mref.desc);
    let containing_class = c.class_name.clone();

    let (_, exprents) = graph_first_exprents(ctx, method_wrapper)?;
    if exprents.is_empty() {
      decompiler_context::log(&format!("Unexpected empty constructor body in {} {}", containing_class, method_descriptor), Severity::Warn);
      return Ok(true);
    }

    buf.append(") ");

    let first_expr = *exprents.first().ok_or_else(|| DecompError::index("Index 0 out of bounds"))?;
    if !matches!(ctx.e(first_expr)?.kind, ExprKind::Invocation(_)) {
      // no detected super / this constructor call (something isn't right)
      decompiler_context::log(&format!("Unexpected missing super/this constructor call in {} {}", containing_class, method_descriptor), Severity::Warn);
    } else {
      buf.append(": ");

      let f = expr_to_java(ctx, first_expr, indent + 1)?;
      buf.append_buffer_with(f, Some(&c.class_name), Some(&method_key))?;

      graph_first_remove(ctx, method_wrapper)?;
    }
  }

  let (_, exprents) = graph_first_exprents(ctx, method_wrapper)?;
  if exprents.is_empty() {
    // There is no extra body so all done!
    if c.is_primary {
      return Ok(false); // avoid extra empty line
    }

    buffer.append_buffer(buf)?;
    return Ok(true);
  }

  if c.is_primary {
    buf.append_indent(indent).append("init");
  }

  buf.append(" {").append_line_separator();

  let root = root.ok_or_else(|| DecompError::null("constructor without body"))?;
  let mut body = stat_to_java(ctx, root, indent + 1)?;
  body.add_bytecode_mapping_set(kutils::dummy_exit_bytecode(ctx, root)?.as_ref());

  buf.append_buffer_with(body, Some(&c.class_name), Some(&method_key))?;

  buf.append_indent(indent).append("}").append_line_separator();

  buffer.append_buffer(buf)?;
  Ok(true)
}

/// `KConstructor.DEFAULT_CONSTRUCTOR_MARKER`
fn default_constructor_marker() -> Result<VarType> {
  VarType::from_signature_cl("kotlin/jvm/internal/DefaultConstructorMarker", true)
}

/// `KConstructor.writePrimaryConstructor(wrapper, buffer, indent)`: returns whether the super
/// constructor call was written.
pub fn write_primary_constructor(ctx: &mut Ctx, c: &KConstructor, wrapper: WrapperId, buffer: &mut TextBuffer, indent: i32) -> Result<bool> {
  if !c.is_primary {
    return Ok(false);
  }

  let mut buf = TextBuffer::new();
  let mut appended = false;

  let mref = c.method.clone().ok_or_else(|| DecompError::null("constructor without method"))?;
  let method_key = make_unique_key(&mref.name, &mref.desc);
  let class_struct = decompiler_context::struct_context().and_then(|s| s.get_class(&c.class_name)).ok_or_else(|| DecompError::null("class of the constructor"))?;
  let method_struct = kstruct::find_method(&class_struct, &mref.name, &mref.desc).ok_or_else(|| DecompError::null("constructor method"))?;

  let kind = CLASS_KIND.get(c.class_flags);
  if kind != Some(ClassKind::Object) && kind != Some(ClassKind::CompanionObject) {
    if HAS_ANNOTATIONS.get(c.flags) {
      buf.append(" ");
      // -1 for indent indicates inline
      append_annotations(ctx, &mut buf, -1, Target::Method(&method_struct), crate::structs::annotation::METHOD_RETURN_TYPE)?;
      append_jvm_annotations(ctx, &mut buf, -1, Target::Method(&method_struct), false, false, &class_struct, crate::structs::annotation::METHOD_RETURN_TYPE)?;
      appended = true;
    }

    // For cleanliness, public primary allConstructors are not forced public by the config option
    if (VISIBILITY.get(c.flags) != Some(Visibility::Public) || (appended && decompiler_context::get_option(SHOW_PUBLIC_VISIBILITY))) && kind != Some(ClassKind::EnumClass) {
      // Enum allConstructors are always private implicitly
      buf.append(" ");
      append_visibility(&mut buf, VISIBILITY.get(c.flags))?;
      appended = true;
    }

    if appended {
      buf.append("constructor");
    }

    if !c.parameters.is_empty() || appended {
      buf.append("(").push_newline_group(indent, 1);

      write_constructor_parameters(ctx, c, wrapper, &mut buf, indent, &method_key)?;

      buf.append_possible_newline_alt("", true);
      buf.pop_newline_group()?;
      buf.append(")");
    }
  }

  let method_wrapper = method_wrapper(ctx, wrapper, &mref)?.ok_or_else(|| DecompError::null("constructor method wrapper"))?;

  let (_, exprents) = graph_first_exprents(ctx, method_wrapper)?;
  let first_expr = match exprents.first() {
    Some(e) => *e,
    None => {
      // No ability to declare super constructor call
      buffer.append_buffer(buf)?;
      return Ok(false);
    }
  };

  let invocation = match ctx.e(first_expr)?.as_invocation() {
    Some(i) if i.name == "<init>" => i.clone(),
    _ => {
      // no detected super constructor call
      buffer.append_buffer(buf)?;
      return Ok(false);
      //      throw new IllegalStateException("First expression of constructor is not InvocationExprent");
    }
  };

  if invocation.classname == "java/lang/Object" || kind == Some(ClassKind::EnumClass) {
    // No need to declare super constructor call
    buffer.append_buffer(buf)?;
    return Ok(false);
  }

  let super_class = ctx.get_short_name(&invocation.classname.replace('/', "."))?;
  buf.append(" : ");

  // replace "super" with the actual class name
  buf.append(&super_class).append_char('(');

  kutils::remove_arguments(ctx, first_expr, &default_constructor_marker()?, None)?;

  let params = invocation_java::append_param_list(ctx, first_expr, indent + 1)?;
  buf.append_buffer(params)?;
  buf.append(")");

  buf.add_bytecode_mapping_set(ctx.e(first_expr)?.bytecode.as_ref());

  graph_first_remove(ctx, method_wrapper)?;

  buffer.append_buffer_with(buf, Some(&c.class_name), Some(&method_key))?;
  Ok(true)
}

// ----------------------------------------------------------------------------
// contracts
// ----------------------------------------------------------------------------

const INVOCATION_KIND: &str = "kotlin.contracts.InvocationKind";

/// `KContract.stringify(indent)`
pub fn stringify_contract(ctx: &mut Ctx, c: &KContract, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();
  buf.append_indent(indent).append("contract {").append_line_separator();
  for effect in &c.effects {
    stringify_effect(ctx, effect, &mut buf, indent + 1)?;
  }
  buf.append_indent(indent).append("}").append_line_separator();
  Ok(buf)
}

/// `KContract.KEffect.stringify(buf, indent)`
fn stringify_effect(ctx: &mut Ctx, e: &KEffect, buf: &mut TextBuffer, indent: i32) -> Result<()> {
  let type_ = match e.type_ {
    Some(t) => t,
    None => return Ok(()),
  };

  buf.append_indent(indent);

  match type_ {
    EffectType::ReturnsNotNull => {
      buf.append("returnsNotNull()");
      if let Some(cc) = &e.conditional_conclusion {
        buf.append(" implies (");
        stringify_expression(ctx, cc, buf, indent, false)?;
        buf.append_char(')');
      }
    }
    EffectType::Calls => {
      buf.append("callsInPlace(");
      let func = e.expressions.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
      let name = func.value_parameter_reference.as_ref().map(|p| p.param().name).ok_or_else(|| DecompError::null("callsInPlace without parameter"))?;
      buf.append(&ident(&name));
      if let Some(kind) = e.kind {
        let short = ctx.get_short_name(INVOCATION_KIND)?;
        buf.append(", ").append(&short).append(".").append(kind.java_name());
      }
      buf.append(")");
    }
    EffectType::ReturnsConstant => {
      buf.append("returns(");
      if let Some(expr) = e.expressions.first() {
        stringify_expression(ctx, expr, buf, indent, false)?;
      }
      buf.append(")");
      if let Some(cc) = &e.conditional_conclusion {
        buf.append(" implies (");
        stringify_expression(ctx, cc, buf, indent, false)?;
        buf.append_char(')');
      }
    }
  }
  buf.append_line_separator();
  Ok(())
}

/// `KContract.KExpression.stringify(buf, indent, partOfOr)`
fn stringify_expression(ctx: &mut Ctx, e: &KExpression, buf: &mut TextBuffer, indent: i32, part_of_or: bool) -> Result<()> {
  let _g = crate::util::depth::guard()?;
  if !e.and_arguments.is_empty() && (!e.or_arguments.is_empty() || part_of_or) {
    // all `&&` predicates must be evaluated before any `||` predicates
    buf.append_char('(');
  }

  let mut appended = true;

  let param = e.value_parameter_reference.as_ref().map(|p| p.param());
  let param_name: Option<String> = match &e.value_parameter_reference {
    Some(ParamRef::This) => Some("this".to_string()),
    Some(ParamRef::Param(p)) => Some(ident(&p.name)),
    None => None,
  };
  let param_name_str = param_name.clone().unwrap_or_else(|| "null".to_string());

  if let Some(t) = &e.instanceof_type {
    let s = stringify_type(ctx, t, indent)?;
    buf.append(&param_name_str).append_char(' ').append(if IS_NEGATED.get(e.flags) { "!is" } else { "is" }).append_char(' ').append_buffer(s)?;
  } else if IS_NULL_CHECK_PREDICATE.get(e.flags) {
    buf.append(&param_name_str).append_char(' ').append(if IS_NEGATED.get(e.flags) { "!=" } else { "==" }).append_char(' ').append("null");
  } else if let Some(cv) = e.constant_value {
    let constant = cv.java_name().to_lowercase();
    match &param {
      Some(p) if p.type_.is_nullable => {
        buf.append(&param_name_str).append_char(' ').append(if IS_NEGATED.get(e.flags) { "!=" } else { "==" }).append_char(' ').append(&constant);
      }
      _ => {
        let output = match &param {
          Some(p) if p.type_.kotlin_type == "kotlin/Boolean" => param_name_str.clone(),
          _ => constant,
        };

        if IS_NEGATED.get(e.flags) {
          buf.append_char('!');
        }

        buf.append(&output);
      }
    }
  } else if param.is_some() {
    if IS_NEGATED.get(e.flags) {
      buf.append_char('!');
    }
    buf.append(&param_name_str);
  } else {
    appended = false;
  }

  for and_argument in &e.and_arguments {
    if appended {
      buf.append(" && ");
    }
    appended = true;

    stringify_expression(ctx, and_argument, buf, indent, false)?;
  }

  if !e.or_arguments.is_empty() {
    if !e.and_arguments.is_empty() || part_of_or {
      buf.append_char(')');
    }
    for or_argument in &e.or_arguments {
      if appended {
        buf.append(" || ");
      }
      appended = true;

      stringify_expression(ctx, or_argument, buf, indent, true)?;
    }
  }
  Ok(())
}
