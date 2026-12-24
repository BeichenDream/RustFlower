//! Port of `ClassWriter`: writes classes, fields, methods and lambdas.

use std::collections::VecDeque;
use foldhash::{HashSet, HashSetExt};
use std::sync::Arc;

use crate::api::javadoc::{JavadocProvider, JavadocStyle};
use crate::api::plugin::{self, JavaPassLocation, PassContext, StatementWriter};
use crate::code::code_constants::*;
use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, MethodId, NodeId, WrapperId};
use crate::modules::decompiler::expr_output::{self, ends_with_semicolon};
use crate::modules::decompiler::exps::expr_util::to_valid_java_identifier;
use crate::modules::decompiler::exps::inferred::get_inferred_expr_type;
use crate::modules::decompiler::exps::to_java::{self, annotation_data_to_java, annotation_value_to_expr, convert_string_to_java};
use crate::modules::decompiler::exps::{constructors, helpers, ExitType, FunctionType};
use crate::modules::decompiler::stats::{StatKind, StatementType};
use crate::modules::decompiler::text_types::{self, TypeAnnoEntry};
use crate::modules::decompiler::type_names::{self, build_java_class_name, UNDEFINED_TYPE_STRING};
use crate::modules::decompiler::vars::var_processor::FinalType;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::modules::decompiler::{
  class_reference14_processor, enum_processor, if_helper, initializer_processor, record_helper, switch_helper,
};
use crate::structs::annotation::{self, Annotation, TypeAnnotationData};
use crate::structs::attr::{Attributes, ModuleAttribute};
use crate::structs::consts::{ConstValue, LinkConstant, PooledConstant};
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::generics::{GenericMethodDescriptor, GenericsChecker};
use crate::structs::gen::var_type::{CodeType, VarType, VARTYPE_INT, VARTYPE_OBJECT};
use crate::structs::struct_class::{Outline, StructClass, StructField, StructMethod};
use crate::util::interpreter_util::make_unique_key;
use crate::util::java_fmt::{double_to_string, float_to_string};
use crate::util::text_buffer::TextBuffer;
use crate::util::text_util::get_instruction_name;

// ----------------------------------------------------------------------------
// helpers
// ----------------------------------------------------------------------------

/// Separates cancellation (always propagated) from other errors (handled like a caught `Throwable`).
fn caught<T>(r: Result<T>) -> Result<std::result::Result<T, DecompError>> {
  match r {
    Ok(v) => Ok(Ok(v)),
    Err(e) if e.is_cancelled() => Err(e),
    Err(e) => Ok(Err(e)),
  }
}

fn javadoc_provider() -> Option<Arc<dyn JavadocProvider>> {
  decompiler_context::current().and_then(|c| c.extensions.read().ok().and_then(|e| e.javadoc_provider.clone()))
}

fn wrapper_of(ctx: &Ctx, node: NodeId) -> Result<WrapperId> {
  ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("class node without wrapper"))
}

fn pool_string(cl: &StructClass, index: i32) -> Result<String> {
  Ok(cl.pool().get_primitive_constant(index)?.get_string().to_string())
}

/// `MethodDescriptor.parseDescriptor(struct, node)`
pub fn parse_method_descriptor(ctx: &Ctx, mt: &StructMethod, node: Option<NodeId>) -> Result<MethodDescriptor> {
  let mut md = MethodDescriptor::parse(&mt.descriptor)?;

  let sig = match mt.signature() {
    Some(s) => s,
    None => return Ok(md),
  };
  // a corrected copy, if the struct's signature (shared otherwise) had to be adjusted
  let mut corrected: Option<GenericMethodDescriptor> = None;

  if let Some(n) = node {
    let w = wrapper_of(ctx, n)?;
    let method_wrapper = ctx.wrapper(w)?.get_method_wrapper(&mt.name, &mt.descriptor);
    let init = mt.name == INIT_NAME && ctx.node(n)?.type_ != NodeType::Anonymous;
    let mut actual_params = md.params.len() as i64;
    let sig_fields = match method_wrapper {
      Some(m) => ctx.method(m)?.synth_parameters.clone(),
      None => None,
    };
    if let Some(sf) = &sig_fields {
      actual_params = sf.iter().filter(|x| x.is_none()).count() as i64;
    } else if init {
      // && isEnum
      if decompiler_context::get_option(prefs::DECOMPILE_ENUM) {
        let mut class_name = mt.class_qualified_name.to_string();
        if decompiler_context::get_option(prefs::RENAME_ENTITIES) {
          let interceptor = decompiler_context::pool_interceptor().ok_or_else(|| DecompError::null("no pool interceptor"))?;
          class_name = interceptor.get_old_name(&class_name).unwrap_or_else(|| mt.class_qualified_name.to_string());
        }

        let cls = decompiler_context::struct_context()
          .and_then(|c| c.get_class(&class_name))
          .ok_or_else(|| DecompError::null(format!("class {} not found", class_name)))?;
        if cls.has_modifier(ACC_ENUM) {
          actual_params -= 2;
        }
      }
    }
    if actual_params != sig.parameter_types.len() as i64 {
      match &sig_fields {
        Some(sf) if sf.len() == sig.parameter_types.len() => {
          let message = format!(
            "Descriptor and signature parameter counts mismatch, attempting to correct: {} {}{}",
            mt.class_qualified_name, mt.name, mt.descriptor
          );
          decompiler_context::log(&message, Severity::Warn);
          let mut new_var_types = Vec::new();
          for (i, f) in sf.iter().enumerate() {
            if f.is_none() {
              new_var_types.push(sig.parameter_types.get(i).cloned().ok_or_else(|| DecompError::index("parameter type"))?);
            }
          }
          corrected = Some(GenericMethodDescriptor {
            type_parameters: sig.type_parameters.clone(),
            type_parameter_bounds: sig.type_parameter_bounds.clone(),
            parameter_types: new_var_types,
            return_type: sig.return_type.clone(),
            exception_types: sig.exception_types.clone(),
          });
        }
        _ => {
          //TODO: figure out why scala, guava, and likely other libraries encounter this
          let message =
            format!("Descriptor and signature parameter counts mismatch, assuming ok: {} {}{}", mt.class_qualified_name, mt.name, mt.descriptor);
          decompiler_context::log(&message, Severity::Warn);
          md.add_shared_generic_descriptor(mt.signature_handle());
          return Ok(md);
        }
      }
    }
  }
  match corrected {
    Some(c) => md.add_generic_descriptor(c),
    None => md.add_shared_generic_descriptor(mt.signature_handle()),
  }
  Ok(md)
}

// ----------------------------------------------------------------------------
// the Java writer
// ----------------------------------------------------------------------------

/// The Java `StatementWriter`.
pub struct JavaWriter;

impl StatementWriter for JavaWriter {
  fn write_class_header(&self, ctx: &mut Ctx, cl: &StructClass, buffer: &mut TextBuffer) -> Result<()> {
    write_class_header(ctx, cl, buffer)
  }

  fn write_class(&self, ctx: &mut Ctx, node: NodeId, buffer: &mut TextBuffer, indent: i32) -> Result<()> {
    write_class(ctx, node, buffer, indent)
  }

  fn write_field(&self, ctx: &mut Ctx, wrapper: WrapperId, cl: &StructClass, fd: &StructField, buffer: &mut TextBuffer, indent: i32) -> Result<()> {
    write_field(ctx, wrapper, cl, fd, buffer, indent)
  }

  fn write_method(&self, ctx: &mut Ctx, node: NodeId, mt: &Arc<StructMethod>, method_index: usize, buffer: &mut TextBuffer, indent: i32) -> Result<bool> {
    write_method(ctx, node, mt, method_index, buffer, indent)
  }

  fn ends_with_semicolon(&self, ctx: &Ctx, expr: ExprId) -> Result<bool> {
    ends_with_semicolon(ctx, expr)
  }
}

fn invoke_processors(ctx: &mut Ctx, buffer: &mut TextBuffer, node: NodeId) -> Result<bool> {
  let wrapper = match ctx.node_wrapper(node)? {
    Some(w) => w,
    None => {
      let qn = ctx.node(node)?.class_struct.qualified_name.clone();
      if decompiler_context::get_option(prefs::PROPAGATE_CLASS_ERRORS) {
        return Err(DecompError::illegal_state(format!("class {qn} was not processed")));
      }
      buffer.append(&format!("/* $VF: Couldn't be decompiled. Class {} wasn't processed yet! */", qn));
      for line in get_error_comment() {
        buffer.append("//");
        if !line.is_empty() {
          buffer.append_char(' ').append(&line);
        }
        buffer.append_line_separator();
      }
      return Ok(false); // Doesn't make sense! how is this null? referencing an anonymous class in another object?
    }
  };
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();

  // Very late switch processing, needs entire class to be decompiled for eclipse switchmap style switch-on-enum
  let methods: Vec<MethodId> = ctx.wrapper(wrapper)?.methods.iter().copied().collect();
  for method in &methods {
    let method = *method;
    ctx.reset_method(method)?;

    let root = match ctx.method(method)?.root {
      Some(r) => r,
      None => continue,
    };
    let mt = ctx.method(method)?.method_struct.clone();
    let res = caught((|| -> Result<()> {
      switch_helper::simplify_switches(ctx, root, &mt, root)?;

      // This is awful and really doesn't belong here, but this breaks simplify switches (for some reason...) so it needs to go after
      if decompiler_context::get_option(prefs::PRETTIFY_IFS) {
        if_helper::prettify_ifs(ctx, root)?;
      }

      let vp = ctx.method(method)?.varproc;
      let md = parse_method_descriptor(ctx, &mt, None)?;
      let mut pctx = PassContext { root: Some(root), graph: None, mt: mt.clone(), cl: ctx.method(method)?.class_struct.clone(), var_proc: vp, md };
      plugin::run_passes(ctx, JavaPassLocation::LateProcessing, &mut pctx)?;
      Ok(())
    })())?;
    if let Err(e) = res {
      let qn = ctx.node(node)?.class_struct.qualified_name.clone();
      decompiler_context::log_err(
        &format!("Method {} {} in class {} couldn't be written.", mt.name, mt.descriptor, qn),
        Severity::Warn,
        &e,
      );
      ctx.method_mut(method)?.decompile_error = Some(e);
    }
  }

  let res = caught((|| -> Result<()> {
    initializer_processor::extract_initializers(ctx, wrapper)?;
    initializer_processor::hide_initializers(ctx, wrapper)?;

    if ctx.node(node)?.type_ == NodeType::Root && cl.get_version().has_14_class_references() && decompiler_context::get_option(prefs::DECOMPILE_CLASS_1_4) {
      class_reference14_processor::process_class_references(ctx, node)?;
    }

    if cl.has_modifier(ACC_ENUM) && decompiler_context::get_option(prefs::DECOMPILE_ENUM) {
      enum_processor::clear_enum(ctx, wrapper)?;
    }

    for mw in &methods {
      ctx.reset_method(*mw)?;
      record_helper::fixup_canonical_constructor(ctx, *mw, &cl)?;
      if let Some(root) = ctx.method(*mw)?.root {
        let vp = ctx.method(*mw)?.varproc;
        crate::modules::decompiler::vars::var_definition_helper::rerun_clashing(ctx, vp, root)?;
      }
    }
    Ok(())
  })())?;

  if let Err(t) = res {
    if decompiler_context::get_option(prefs::PROPAGATE_CLASS_ERRORS) {
      return Err(t);
    }
    let sn = ctx.node(node)?.simple_name.clone().unwrap_or_else(|| "null".to_string());
    decompiler_context::log_err(&format!("Class {} couldn't be written.", sn), Severity::Warn, &t);
    write_exception(buffer, &t);
    return Ok(false);
  }

  Ok(true)
}

/// `ClassWriter.writeException(buffer, t)`: the comment of a class that couldn't be written, on its
/// first line why (see [`error_comment_lines`]).
pub fn write_exception(buffer: &mut TextBuffer, t: &DecompError) {
  append_comment_lines(buffer, &error_comment_lines("$VF: Couldn't be decompiled", Some(t)), 0);
}

/// `ClassWriter.classLambdaToJava(node, buffer, method_object, indent)`
pub fn class_lambda_to_java(ctx: &mut Ctx, node: NodeId, buffer: &mut TextBuffer, method_object: Option<ExprId>, indent: i32) -> Result<()> {
  let wrapper = match ctx.node_wrapper(node)? {
    Some(w) => w,
    None => return Ok(()),
  };

  let lambda_to_anonymous = decompiler_context::get_option(prefs::LAMBDA_TO_ANONYMOUS_CLASS);

  let outer_node = ctx.cur.node;
  ctx.cur.node = Some(node);

  let res = class_lambda_to_java_inner(ctx, node, wrapper, buffer, method_object, indent, lambda_to_anonymous);
  ctx.cur.node = outer_node;
  res?;

  decompiler_context::logger().end_write_class();
  Ok(())
}

#[allow(clippy::too_many_arguments)]
fn class_lambda_to_java_inner(
  ctx: &mut Ctx,
  node: NodeId,
  wrapper: WrapperId,
  buffer: &mut TextBuffer,
  method_object: Option<ExprId>,
  indent: i32,
  lambda_to_anonymous: bool,
) -> Result<()> {
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
  let n = ctx.node(node)?.clone();
  let li = n.lambda()?.clone();

  decompiler_context::logger().start_write_class(n.simple_name.as_deref().unwrap_or("null"));

  if li.is_method_reference {
    match method_object {
      Some(mo) if !li.is_content_method_static => {
        // reference to a virtual method
        get_inferred_expr_type(ctx, mo, Some(&VarType::new(CodeType::Object, 0, Some(&li.content_class_name))))?;
        let instance = to_java::to_java(ctx, mo, indent)?;
        // If the instance is casted, then we need to wrap it
        let casted = matches!(ctx.e(mo)?.as_function(), Some(f) if f.func_type == FunctionType::Cast && f.needs_cast);
        if casted {
          buffer.append_char('(').append_buffer(instance)?.append_char(')');
        } else {
          buffer.append_buffer(instance)?;
        }
      }
      _ => {
        // reference to a static method
        text_types::append_cast_type_name(ctx, buffer, &VarType::from_signature_cl(&li.content_class_name, true)?)?;
      }
    }

    buffer.append("::");
    let name = if li.content_method_name == INIT_NAME { "new" } else { li.content_method_name.as_str() };
    buffer.append_method(name, false, &li.content_class_name, &li.content_method_name, &li.content_method_descriptor);
    return Ok(());
  }

  // lambda method
  let mt = cl.get_method_by_key(&li.content_method_key).cloned().ok_or_else(|| DecompError::null(format!("lambda method {} not found", li.content_method_key)))?;
  let method_wrapper = ctx
    .wrapper(wrapper)?
    .get_method_wrapper(&mt.name, &mt.descriptor)
    .ok_or_else(|| DecompError::null(format!("method wrapper of {} not found", mt.name)))?;
  let md_content = MethodDescriptor::parse(&li.content_method_descriptor)?;
  let md_lambda = MethodDescriptor::parse(&li.method_descriptor)?;

  let mut simple_lambda = false;
  let mut written = false;

  if !lambda_to_anonymous {
    let root = ctx.method(method_wrapper)?.root;
    if decompiler_context::get_option(prefs::MARK_CORRESPONDING_SYNTHETICS) {
      buffer.append("/* ");
      buffer.append_method(&li.content_method_name, true, &li.content_class_name, &li.content_method_name, &li.content_method_descriptor);
      buffer.append(" */ ");
    }
    // Array constructor lambda
    if md_lambda.params.len() == 1 && md_lambda.params.first() == Some(&VARTYPE_INT) && md_lambda.ret.array_dim > 0 {
      let root = root.ok_or_else(|| DecompError::null("lambda method root is null"))?;
      if let Some(first) = ctx.s(root)?.first {
        let fs = ctx.s(first)?;
        if fs.type_ == StatementType::BasicBlock {
          if let Some([exp]) = fs.exprents.as_deref() {
            if let Some(exit) = ctx.e(*exp)?.as_exit() {
              if let Some(rv) = exit.value {
                if let Some(new_exp) = ctx.e(rv)?.as_new() {
                  if new_exp.new_type.array_dim > 0 && !new_exp.direct_array_init && new_exp.lst_array_elements.is_empty() && !new_exp.lst_dims.is_empty() {
                    if let Some(size) = new_exp.lst_dims.last() {
                      if let Some(size_var) = ctx.e(*size)?.as_var() {
                        if size_var.index == if li.is_content_method_static { 0 } else { 1 } {
                          let return_type = md_lambda.ret.clone();
                          text_types::append_cast_type_name(ctx, buffer, &return_type)?;
                          buffer.append("::new");
                          written = true;
                        }
                      }
                    }
                  }
                }
              }
            }
          }
        }
      }
    }
    if !written {
      let lambda_parameters_need_parentheses = md_lambda.params.len() != 1;

      if lambda_parameters_need_parentheses {
        buffer.append_char('(');
      }

      let mut first_parameter = true;
      let mut index: i32 = if li.is_content_method_static { 0 } else { 1 };
      let start_index = md_content.params.len() as i64 - md_lambda.params.len() as i64;

      let mvp = ctx.method(method_wrapper)?.varproc;
      let mstruct = ctx.method(method_wrapper)?.method_struct.clone();
      for (i, t) in md_content.params.iter().enumerate() {
        if i as i64 >= start_index {
          if !first_parameter {
            buffer.append(", ");
          }

          let pair = VarVersionPair::new(index, 0);
          let clashing_name = ctx.varproc(mvp)?.get_clashing_name(pair).cloned();
          let mut parameter_name = ctx.varproc(mvp)?.get_var_name(pair).cloned().unwrap_or_else(|| format!("param{}", index)); // null iff decompiled with errors
          // Must use clashing name if it exists
          if let Some(c) = clashing_name {
            parameter_name = c;
          }
          // appendVariable fails on a null name
          parameter_name = ctx
            .rename_parameter(&mstruct, mt.access_flags, t, Some(&parameter_name), index)?
            .ok_or_else(|| DecompError::null("renamed lambda parameter name"))?;
          buffer.append_variable(
            &parameter_name,
            true,
            true,
            &li.content_class_name,
            &li.content_method_name,
            &md_content.to_string(),
            index,
            &parameter_name,
          );

          first_parameter = false;
        }

        index += t.stack_size;
      }

      if lambda_parameters_need_parentheses {
        buffer.append(")");
      }
      buffer.append(" ->");

      let has_error = ctx.method(method_wrapper)?.decompile_error.is_some();
      if decompiler_context::get_option(prefs::INLINE_SIMPLE_LAMBDAS) && !has_error {
        if let Some(root) = root {
          let first_stat = ctx.s(root)?.first.ok_or_else(|| DecompError::null("root without first statement"))?;
          let fs = ctx.s(first_stat)?;
          let is_bb = fs.type_ == StatementType::BasicBlock;
          let exprents = fs.exprents.clone();
          match exprents.as_deref() {
            Some([first_expr]) if is_bb => {
              let first_expr = *first_expr;
              let is_var_definition = match ctx.e(first_expr)?.as_assignment() {
                Some(a) => matches!(ctx.e(a.left)?.as_var(), Some(v) if v.definition),
                None => false,
              };

              let is_throw = matches!(ctx.e(first_expr)?.as_exit(), Some(x) if x.exit_type == ExitType::Throw);

              if !is_var_definition && !is_throw {
                simple_lambda = true;
                let outer_wrapper = ctx.cur.method;
                ctx.cur.method = Some(method_wrapper);
                let res = caught((|| -> Result<TextBuffer> {
                  let mut code_buffer = to_java::to_java(ctx, first_expr, indent)?;

                  if ctx.e(first_expr)?.as_exit().is_some() {
                    code_buffer.set_start(6); // skip return
                  } else {
                    code_buffer.prepend(" ");
                  }

                  let dummy_exit = ctx.s(root)?.as_root().map(|r| r.dummy_exit).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;
                  if let StatKind::DummyExit { bytecode } = &ctx.s(dummy_exit)?.kind {
                    code_buffer.add_bytecode_mapping_set(bytecode.as_ref());
                  }
                  Ok(code_buffer)
                })());
                ctx.cur.method = outer_wrapper;
                match res? {
                  Ok(code_buffer) => {
                    let key = make_unique_key(&mstruct.name, &mstruct.descriptor);
                    buffer.append_buffer_with(code_buffer, Some(&n.class_struct.qualified_name), Some(&key))?;
                  }
                  Err(ex) => {
                    decompiler_context::log_err(
                      &format!("Method {} {} in class {} couldn't be written.", mt.name, mt.descriptor, n.class_struct.qualified_name),
                      Severity::Warn,
                      &ex,
                    );
                    ctx.method_mut(method_wrapper)?.decompile_error = Some(ex);
                    // a block (see below) with the comment of a method that couldn't be
                    // decompiled (why, and its bytecode): a comment at the end of the expression
                    // would also comment out the code after the lambda on its line
                    simple_lambda = false;
                  }
                }
              }
            }
            Some([]) if is_bb => {
              buffer.append(" {}");
              simple_lambda = true;
            }
            _ => {}
          }
        }
      }
    }
  }

  if (!simple_lambda && !written) || lambda_to_anonymous {
    buffer.append(" {").append_line_separator();

    method_lambda_to_java(ctx, node, wrapper, &mt, buffer, indent + 1, !lambda_to_anonymous)?;

    buffer.append_indent(indent).append("}");
  }
  Ok(())
}

/// `ClassWriter.writeClassHeader(cl, buffer, importCollector)`
pub fn write_class_header(ctx: &mut Ctx, cl: &StructClass, buffer: &mut TextBuffer) -> Result<()> {
  if let Some(index) = cl.qualified_name.rfind('/') {
    let package_name = cl.qualified_name.get(..index).unwrap_or("").replace('/', ".");
    buffer.append("package ").append(&package_name).append_char(';').append_line_separator().append_line_separator();
  }

  ctx.imports.write_imports(buffer, true);
  Ok(())
}

/// `ClassWriter.writeClass(node, buffer, indent)`
pub fn write_class(ctx: &mut Ctx, node: NodeId, buffer: &mut TextBuffer, indent: i32) -> Result<()> {
  let outer_node = ctx.cur.node;
  ctx.cur.node = Some(node);

  let res = write_class_inner(ctx, node, buffer, indent);
  ctx.cur.node = outer_node;
  if res? {
    decompiler_context::logger().end_write_class();
  }
  Ok(())
}

fn have_content(buffer: &mut TextBuffer, has_content: &mut bool, node_type: NodeType) {
  if !*has_content && node_type == NodeType::Anonymous {
    buffer.append_line_separator();
  }
  *has_content = true;
}

fn write_class_inner(ctx: &mut Ctx, node: NodeId, buffer: &mut TextBuffer, indent: i32) -> Result<bool> {
  // last minute processing
  let ok = invoke_processors(ctx, buffer, node)?;

  if !ok {
    return Ok(false);
  }

  let wrapper = wrapper_of(ctx, node)?;
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
  let node_type = ctx.node(node)?.type_;

  decompiler_context::logger().start_write_class(&cl.qualified_name);

  if decompiler_context::get_option(prefs::SOURCE_FILE_COMMENTS) {
    let ncs = ctx.node(node)?.class_struct.clone();
    if let Some(sf) = ncs.attributes.source_file() {
      let source_file = pool_string(&ncs, sf)?;
      buffer.append_indent(indent).append(&format!("// $VF: Compiled from {}", source_file)).append_line_separator();
    }
  }

  // write class definition
  write_class_definition(ctx, node, buffer, indent)?;

  // writeClassDefinition will skip adding a trailing newline for anonymous classes.
  // This allows us to only add it if we end up writing any content for the class, so something
  // like `new Object() {}` will not have a newline in between `{` and `}`.
  // haveContent should be executed immediately before writing any anonymous class content to the buffer.
  // hasContent also fills a similar purpose, determining whether elements need an extra newline prepended due to previous content being written.
  let mut has_content = false;

  let method_to_decompile = decompiler_context::get_property_str(prefs::METHOD_TO_DECOMPILE);

  // fields
  if method_to_decompile.is_empty() {
    let components = cl.get_record_components();

    let mut enum_fields: Vec<Arc<StructField>> = Vec::new();
    let mut non_enum_fields: Vec<Arc<StructField>> = Vec::new();

    for fd in cl.get_fields().iter() {
      let is_enum = fd.has_modifier(ACC_ENUM) && decompiler_context::get_option(prefs::DECOMPILE_ENUM);
      if is_enum {
        enum_fields.push(fd.clone());
      } else {
        non_enum_fields.push(fd.clone());
      }
    }

    let mut enums = false;
    for fd in &enum_fields {
      if enums {
        buffer.append_char(',').append_line_separator();
      }
      enums = true;

      have_content(buffer, &mut has_content, node_type);
      write_field_wrapped(ctx, buffer, indent, fd, wrapper)?;
    }

    if enums {
      buffer.append_char(';').append_line_separator();
    }

    for fd in &non_enum_fields {
      let hide = fd.is_synthetic() && decompiler_context::get_option(prefs::REMOVE_SYNTHETIC)
        || ctx.wrapper(wrapper)?.hidden_members.contains(&make_unique_key(&fd.name, &fd.descriptor));
      if hide {
        continue;
      }

      if let Some(cs) = &components {
        if fd.access_flags == (ACC_FINAL | ACC_PRIVATE) && cs.iter().any(|c| c.name == fd.name && c.descriptor == fd.descriptor) {
          // Record component field: skip it
          continue;
        }
      }

      if enums {
        // Add an extra line break between enums and non-enum fields
        buffer.append_line_separator();
        enums = false;
      }

      have_content(buffer, &mut has_content, node_type);
      write_field_wrapped(ctx, buffer, indent, fd, wrapper)?;
    }
  }

  // methods
  let methods: Vec<Arc<StructMethod>> = cl.get_methods().iter().cloned().collect();
  for (i, mt) in methods.iter().enumerate() {
    let hide = if method_to_decompile.is_empty() || (node_type != NodeType::Root && node_type != NodeType::Member) {
      mt.is_synthetic() && decompiler_context::get_option(prefs::REMOVE_SYNTHETIC)
        || mt.has_modifier(ACC_BRIDGE) && decompiler_context::get_option(prefs::REMOVE_BRIDGE)
        || ctx.wrapper(wrapper)?.hidden_members.contains(&make_unique_key(&mt.name, &mt.descriptor))
    } else {
      let matches = |selector: &str| selector.strip_prefix(mt.name.as_str()) == Some(mt.descriptor.as_str());
      !method_to_decompile.split('\n').any(|selector| {
        let qualified = selector.strip_prefix(cl.qualified_name.as_str()).and_then(|tail| tail.strip_prefix('.'));
        qualified.is_some_and(matches) || (node_type == NodeType::Root && matches(selector))
      })
    };
    if hide {
      continue;
    }

    let mut method_buffer = TextBuffer::new();
    let method_skipped = !write_method(ctx, node, mt, i, &mut method_buffer, indent + 1)?;
    if !method_skipped {
      if has_content {
        buffer.append_line_separator();
      }
      have_content(buffer, &mut has_content, node_type);
      buffer.append_buffer(method_buffer)?;
    }
  }

  // member classes
  for inner in ctx.node(node)?.nested.clone() {
    let inode = ctx.node(inner)?;
    if inode.type_ != NodeType::Member {
      continue;
    }
    let inner_cl = inode.class_struct.clone();
    let hide = if method_to_decompile.is_empty() {
      let is_synthetic = (inode.access & ACC_SYNTHETIC) != 0 || inner_cl.is_synthetic();
      is_synthetic && decompiler_context::get_option(prefs::REMOVE_SYNTHETIC) || ctx.wrapper(wrapper)?.hidden_members.contains(&inner_cl.qualified_name)
    } else {
      !method_to_decompile.split('\n').any(|selector| {
        selector.strip_prefix(inner_cl.qualified_name.as_str()).is_some_and(|rest| rest.starts_with(['.', '$']))
      })
    };
    if hide {
      continue;
    }

    if has_content {
      buffer.append_line_separator();
    }
    let mut cls_buffer = TextBuffer::new();
    write_class(ctx, inner, &mut cls_buffer, indent + 1)?;
    have_content(buffer, &mut has_content, node_type);
    buffer.append_buffer(cls_buffer)?;
  }

  if has_content || node_type != NodeType::Anonymous {
    // Skip indent for anonymous classes with no content, since we also skipped the newline in the cls definition
    buffer.append_indent(indent);
  }
  buffer.append_char('}');

  if node_type != NodeType::Anonymous {
    buffer.append_line_separator();
  }

  Ok(true)
}

/// `ClassWriter.packageInfoToJava(cl, buffer)`
pub fn package_info_to_java(ctx: &mut Ctx, cl: &StructClass, buffer: &mut TextBuffer) -> Result<()> {
  append_annotations(ctx, buffer, 0, &cl.attributes, -1)?;

  let index = cl.qualified_name.rfind('/').ok_or_else(|| DecompError::index("begin 0, end -1"))?;
  let package_name = cl.qualified_name.get(..index).unwrap_or("").replace('/', ".");
  buffer.append("package ").append(&package_name).append_char(';').append_line_separator().append_line_separator();
  Ok(())
}

/// `ClassWriter.moduleInfoToJava(cl, buffer)`
pub fn module_info_to_java(ctx: &mut Ctx, cl: &StructClass, buffer: &mut TextBuffer) -> Result<()> {
  append_annotations(ctx, buffer, 0, &cl.attributes, -1)?;

  let module_attribute = cl.attributes.module().ok_or_else(|| DecompError::null("module attribute is null"))?;

  if (module_attribute.module_flags & ACC_OPEN) != 0 {
    buffer.append("open ");
  }

  buffer.append("module ").append(&module_attribute.module_name).append(" {").append_line_separator();

  write_module_info_body(buffer, module_attribute);

  buffer.append_char('}').append_line_separator();
  Ok(())
}

fn is_generated(flags: i32) -> bool {
  (flags & (ACC_SYNTHETIC | ACC_MANDATED)) != 0
}

fn write_module_info_body(buffer: &mut TextBuffer, module_attribute: &ModuleAttribute) {
  let mut new_line_needed = false;

  if !module_attribute.requires.is_empty() {
    for requires in &module_attribute.requires {
      if !is_generated(requires.flags) {
        buffer.append_indent(1).append("requires ");
        if (requires.flags & ACC_TRANSITIVE) != 0 {
          buffer.append("transitive ");
        }
        if (requires.flags & ACC_STATIC_PHASE) != 0 {
          buffer.append("static ");
        }
        buffer.append(&requires.module_name.replace('/', ".")).append_char(';').append_line_separator();
        new_line_needed = true;
      }
    }
  }

  if !module_attribute.exports.is_empty() {
    if new_line_needed {
      buffer.append_line_separator();
    }
    for exports in &module_attribute.exports {
      if !is_generated(exports.flags) {
        buffer.append_indent(1).append("exports ").append(&exports.package_name.replace('/', "."));
        if !exports.to_modules.is_empty() {
          buffer.append(" to").append_line_separator();
          append_fq_class_names(buffer, &exports.to_modules);
        }
        buffer.append_char(';').append_line_separator();
        new_line_needed = true;
      }
    }
  }

  if !module_attribute.opens.is_empty() {
    if new_line_needed {
      buffer.append_line_separator();
    }
    for opens in &module_attribute.opens {
      if !is_generated(opens.flags) {
        buffer.append_indent(1).append("opens ").append(&opens.package_name.replace('/', "."));
        if !opens.to_modules.is_empty() {
          buffer.append(" to").append_line_separator();
          append_fq_class_names(buffer, &opens.to_modules);
        }
        buffer.append_char(';').append_line_separator();
        new_line_needed = true;
      }
    }
  }

  if !module_attribute.uses.is_empty() {
    if new_line_needed {
      buffer.append_line_separator();
    }
    for uses in &module_attribute.uses {
      buffer.append_indent(1).append("uses ").append(&build_java_class_name(uses)).append_char(';').append_line_separator();
    }
    new_line_needed = true;
  }

  if !module_attribute.provides.is_empty() {
    if new_line_needed {
      buffer.append_line_separator();
    }
    for provides in &module_attribute.provides {
      buffer.append_indent(1).append("provides ").append(&build_java_class_name(&provides.interface_name)).append(" with").append_line_separator();
      let names: Vec<String> = provides.implementation_names.iter().map(|n| build_java_class_name(n)).collect();
      append_fq_class_names(buffer, &names);
      buffer.append_char(';').append_line_separator();
    }
  }
}

fn write_class_definition(ctx: &mut Ctx, node: NodeId, buffer: &mut TextBuffer, indent: i32) -> Result<()> {
  let mark_synthetics = decompiler_context::get_option(prefs::MARK_CORRESPONDING_SYNTHETICS);
  let wrapper = wrapper_of(ctx, node)?;
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
  let n = ctx.node(node)?.clone();

  if n.type_ == NodeType::Anonymous {
    if mark_synthetics {
      append_synthetic_class_comment(&cl, buffer);
    }
    buffer.append(" {");
    // Omit trailing newline, will be added by the caller if there is any content in the class
    return Ok(());
  }

  let mut flags = if n.type_ == NodeType::Root { cl.access_flags } else { n.access };
  let is_deprecated = cl.attributes.deprecated();
  let is_synthetic = (flags & ACC_SYNTHETIC) != 0 || cl.attributes.synthetic();
  let is_enum = decompiler_context::get_option(prefs::DECOMPILE_ENUM) && (flags & ACC_ENUM) != 0;
  let is_interface = (flags & ACC_INTERFACE) != 0;
  let is_annotation = (flags & ACC_ANNOTATION) != 0;
  let is_module_info = (flags & ACC_MODULE) != 0 && cl.attributes.module().is_some();
  let permitted_sub_classes: Vec<String> = cl.attributes.permitted_subclasses().map(|v| v.to_vec()).unwrap_or_default();
  let is_sealed = cl.attributes.permitted_subclasses().is_some() && !permitted_sub_classes.is_empty();
  let is_final = (flags & ACC_FINAL) != 0;
  let is_non_sealed = !is_sealed && !is_final && cl.get_version().has_sealed_classes() && is_super_class_sealed(&cl);

  if is_deprecated && !contains_deprecated_annotation(&cl.attributes) {
    append_deprecation(buffer, indent);
  }

  // Classes defined inside of interfaces are implicitly public/static (JLS 9.5 Member Type Declarations)
  if n.type_ == NodeType::Member {
    let parent = n.parent.ok_or_else(|| DecompError::null("member class without parent"))?;
    let pw = wrapper_of(ctx, parent)?;
    if (ctx.wrapper(pw)?.class_struct.access_flags & ACC_INTERFACE) != 0 {
      flags &= !ACC_PUBLIC;
      flags &= !ACC_STATIC;
    }
  }

  if let Some(interceptor) = decompiler_context::pool_interceptor() {
    let old_name = interceptor.get_old_name(&cl.qualified_name);
    append_rename_comment(ctx, buffer, old_name.as_deref(), MType::Class, indent)?;
  }

  if is_synthetic {
    append_comment(buffer, "synthetic class", indent);
  }

  if let Some(jp) = javadoc_provider() {
    append_javadoc(buffer, jp.get_class_javadoc_style(&cl), jp.get_class_doc(&cl).as_deref(), indent);
  }

  append_annotations(ctx, buffer, indent, &cl.attributes, -1)?;

  buffer.append_indent(indent);

  if is_enum {
    // remove abstract and final flags (JLS 8.9 Enums)
    flags &= !ACC_ABSTRACT;
    flags &= !ACC_FINAL;

    // remove implicit static flag for local enums (JLS 14.3 Local class and interface declarations)
    if n.type_ == NodeType::Member || n.type_ == NodeType::Local {
      flags &= !ACC_STATIC;
    }
  }

  let components = cl.get_record_components();

  if components.is_some() {
    // records are implicitly static and final
    flags &= !ACC_FINAL;
    flags &= !ACC_STATIC;
  }

  append_modifiers(buffer, flags, CLASS_ALLOWED, is_interface, CLASS_EXCLUDED);

  if !is_enum && is_sealed {
    buffer.append("sealed ");
  } else if is_non_sealed {
    buffer.append("non-sealed ");
  }
  if is_enum {
    buffer.append("enum ");
  } else if is_interface {
    if is_annotation {
      buffer.append_char('@');
    }
    buffer.append("interface ");
  } else if is_module_info {
    let module_attribute = cl.attributes.module().ok_or_else(|| DecompError::null("module attribute is null"))?;

    if (module_attribute.module_flags & ACC_OPEN) != 0 {
      buffer.append("open ");
    }

    buffer.append("module ");
    buffer.append(&module_attribute.module_name);
  } else if components.is_some() {
    buffer.append("record ");
  } else {
    buffer.append("class ");
  }
  let simple_name = n.simple_name.clone().ok_or_else(|| DecompError::null("class node without simple name"))?;
  buffer.append_class(&simple_name, true, &cl.qualified_name);

  let mut descriptor: Option<crate::structs::gen::generics::GenericClassDescriptor> = cl.signature().map(|s| (*s).clone());
  if let Some(d) = descriptor.as_mut() {
    let sc = cl.super_class.as_ref().ok_or_else(|| DecompError::null("class without super class"))?;
    let superclass = VarType::from_signature_cl(sc.get_string(), true)?;
    let mut interfaces = Vec::new();
    for s in cl.get_interface_names() {
      interfaces.push(VarType::from_signature_cl(s, true)?);
    }

    d.verify_types(&superclass, &interfaces);
    // the repair is visible to all readers of the class signature
    cl.set_signature(Some(d.clone()));
  }

  if let Some(d) = &descriptor {
    if !d.fparameters.is_empty() {
      append_type_parameters(ctx, buffer, &d.fparameters, &d.fbounds)?;
    }
  }

  if let Some(cs) = &components {
    buffer.append_char('(');
    record_helper::append_record_components(ctx, buffer, &cl, cs, indent)?;
    buffer.append_char(')');
  }

  buffer.push_newline_group(indent, 1);

  if !is_enum && !is_interface && components.is_none() {
    if let Some(sc) = &cl.super_class {
      let supertype = VarType::from_signature_cl(sc.get_string(), true)?;
      if VARTYPE_OBJECT != supertype {
        buffer.append_possible_newline_str(" ");
        buffer.append("extends ");
        match &descriptor {
          None => text_types::append_cast_type_name(ctx, buffer, &supertype)?,
          Some(d) => {
            let s = d.superclass.clone().ok_or_else(|| DecompError::null("signature without super class"))?;
            text_types::append_cast_type_name(ctx, buffer, &s)?;
          }
        }
      }
    }
  }

  if !is_annotation {
    let interfaces = cl.get_interface_names().to_vec();
    if !interfaces.is_empty() {
      buffer.append_possible_newline_str(" ");
      buffer.append(if is_interface { "extends " } else { "implements " });
      for (i, iname) in interfaces.iter().enumerate() {
        if i > 0 {
          buffer.append(",");
          buffer.append_possible_newline_str(" ");
        }

        match &descriptor {
          None => text_types::append_cast_type_name(ctx, buffer, &VarType::from_signature_cl(iname, true)?)?,
          Some(d) => {
            if let Some(si) = d.superinterfaces.get(i) {
              text_types::append_cast_type_name(ctx, buffer, si)?;
            }
          }
        }
      }
    }
  }

  if !is_enum && is_sealed {
    buffer.append_possible_newline_str(" ");
    buffer.append("permits ");
    for (i, p) in permitted_sub_classes.iter().enumerate() {
      if i > 0 {
        buffer.append(",");
        buffer.append_possible_newline_str(" ");
      }
      text_types::append_cast_type_name(ctx, buffer, &VarType::from_signature_cl(p, true)?)?;
    }
  }

  buffer.pop_newline_group()?;

  if mark_synthetics && n.type_ == NodeType::Local {
    append_synthetic_class_comment(&cl, buffer);
  }

  buffer.append(" {").append_line_separator();
  Ok(())
}

fn is_super_class_sealed(cl: &StructClass) -> bool {
  let sctx = match decompiler_context::struct_context() {
    Some(s) => s,
    None => return false,
  };
  // (with `LOW_MEMORY` a super type of another batch is known by its outline)
  cl.super_class_name()
    .into_iter()
    .chain(cl.get_interface_names().iter().map(String::as_str))
    .any(|name| sctx.outline(name).is_some_and(|o| o.is_sealed()))
}

fn write_field_wrapped(ctx: &mut Ctx, buffer: &mut TextBuffer, indent: i32, fd: &StructField, wrapper: WrapperId) -> Result<()> {
  let mut field_buffer = TextBuffer::new();
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
  write_field(ctx, wrapper, &cl, fd, &mut field_buffer, indent + 1)?;
  let initializer = if fd.has_modifier(ACC_STATIC) { "<clinit> ()V" } else { "<init> ()V" };
  buffer.append_buffer_with(field_buffer, Some(&cl.qualified_name), Some(initializer))?;
  Ok(())
}

/// `ClassWriter.writeField(wrapper, cl, fd, buffer, indent)`
pub fn write_field(ctx: &mut Ctx, wrapper: WrapperId, cl: &StructClass, fd: &StructField, buffer: &mut TextBuffer, indent: i32) -> Result<()> {
  let components = cl.get_record_components();
  if record_helper::is_hidden_record_field(components.as_deref(), fd) {
    return Ok(());
  }

  let is_interface = cl.has_modifier(ACC_INTERFACE);
  let is_deprecated = fd.attributes.deprecated();
  let is_enum = fd.has_modifier(ACC_ENUM) && decompiler_context::get_option(prefs::DECOMPILE_ENUM);

  if is_deprecated && !contains_deprecated_annotation(&fd.attributes) {
    append_deprecation(buffer, indent);
  }

  let interceptor = decompiler_context::pool_interceptor();
  let mut name = fd.name.to_string();
  if let Some(i) = &interceptor {
    if let Some(new_name) = i.get_name(&format!("{} {} {}", cl.qualified_name, fd.name, fd.descriptor)) {
      name = new_name.split(' ').nth(1).unwrap_or("").to_string();
    }
  }

  if let Some(i) = &interceptor {
    let old_name = i.get_old_name(&format!("{} {} {}", cl.qualified_name, name, fd.descriptor));
    append_rename_comment(ctx, buffer, old_name.as_deref(), MType::Field, indent)?;
  }

  if fd.is_synthetic() {
    append_comment(buffer, "synthetic field", indent);
  }

  if let Some(jp) = javadoc_provider() {
    append_javadoc(buffer, jp.get_field_javadoc_style(cl, fd), jp.get_field_doc(cl, fd).as_deref(), indent);
  }
  let written_annotations = append_annotations(ctx, buffer, indent, &fd.attributes, annotation::FIELD)?;

  buffer.append_indent(indent);

  if !is_enum {
    append_modifiers(buffer, fd.access_flags, FIELD_ALLOWED, is_interface, FIELD_EXCLUDED);
  }

  let field_type = VarType::from_signature_cl(&fd.descriptor, false)?;
  let mut descriptor: Option<crate::structs::gen::generics::GenericFieldDescriptor> = fd.signature().map(|s| (*s).clone());
  if let Some(d) = descriptor.as_mut() {
    d.verify_type(cl.signature().as_deref(), &field_type);
    // the repair is visible to all readers of the field signature
    fd.set_signature(Some(d.clone()));
  }
  let declared_type = match &descriptor {
    None => field_type.clone(),
    Some(d) => d.type_.clone(),
  };

  if !is_enum {
    let mut annos = get_type_annotations(&fd.attributes, annotation::FIELD, -1);
    if !annos.is_empty() {
      text_types::append_cast_type_name_annotated(ctx, buffer, &declared_type, &mut annos, &written_annotations, false, true)?;
    } else {
      text_types::append_cast_type_name(ctx, buffer, &declared_type)?;
    }

    buffer.append_char(' ');
  }

  buffer.append_field(&name, true, &cl.qualified_name, &name, &fd.descriptor);

  let key = make_unique_key(&fd.name, &fd.descriptor);
  let initializer = if fd.has_modifier(ACC_STATIC) {
    ctx.wrapper(wrapper)?.static_field_initializers.get_with_key(&key).copied()
  } else {
    ctx.wrapper(wrapper)?.dynamic_field_initializers.get_with_key(&key).copied()
  };

  match initializer {
    Some(init) => {
      if is_enum && ctx.e(init)?.as_new().is_some() {
        if let Some(n) = ctx.em(init)?.as_new_mut() {
          n.enum_const = true;
        }
        let t = to_java::to_java(ctx, init, indent)?;
        buffer.append_buffer(t)?;
      } else {
        buffer.append(" = ");

        if ctx.e(init)?.is_const() {
          helpers::adjust_const_type(ctx, init, &field_type)?;
        }

        // FIXME: special case field initializer. Can map to more than one method (constructor) and bytecode instruction.
        expr_output::get_casted_exprent_simple(ctx, init, &declared_type, buffer, indent, false)?;
      }
    }
    None => {
      if fd.has_modifier(ACC_FINAL) && fd.has_modifier(ACC_STATIC) {
        if let Some(index) = fd.attributes.constant_value() {
          let constant = cl.pool().get_primitive_constant(index)?;
          buffer.append(" = ");
          let c = constructors::new_const(ctx, field_type.clone(), constant.value.clone(), None)?;
          let t = to_java::to_java(ctx, c, indent)?;
          buffer.append_buffer(t)?;
        }
      }
    }
  }

  if !is_enum {
    buffer.append(";").append_line_separator();
  }
  Ok(())
}

fn method_lambda_to_java(
  ctx: &mut Ctx,
  lambda_node: NodeId,
  class_wrapper: WrapperId,
  mt: &Arc<StructMethod>,
  buffer: &mut TextBuffer,
  indent: i32,
  code_only: bool,
) -> Result<()> {
  let method_wrapper = ctx
    .wrapper(class_wrapper)?
    .get_method_wrapper(&mt.name, &mt.descriptor)
    .ok_or_else(|| DecompError::null(format!("method wrapper of {} not found", mt.name)))?;

  let outer_wrapper = ctx.cur.method;
  ctx.cur.method = Some(method_wrapper);

  let res = method_lambda_to_java_inner(ctx, lambda_node, class_wrapper, method_wrapper, mt, buffer, indent, code_only);
  ctx.cur.method = outer_wrapper;
  res
}

#[allow(clippy::too_many_arguments)]
fn method_lambda_to_java_inner(
  ctx: &mut Ctx,
  lambda_node: NodeId,
  class_wrapper: WrapperId,
  method_wrapper: MethodId,
  mt: &Arc<StructMethod>,
  buffer: &mut TextBuffer,
  indent: i32,
  code_only: bool,
) -> Result<()> {
  let mut indent = indent;
  let li = ctx.node(lambda_node)?.lambda()?.clone();
  let class_qn = ctx.wrapper(class_wrapper)?.class_struct.qualified_name.clone();
  let method_name = li.method_name.clone();
  let md_content = MethodDescriptor::parse(&li.content_method_descriptor)?;
  let md_lambda = MethodDescriptor::parse(&li.method_descriptor)?;

  if !code_only {
    buffer.append_indent(indent);
    buffer.append("public ");
    buffer.append(&method_name);
    buffer.append("(");

    let mut first_parameter = true;
    let mut index: i32 = if li.is_content_method_static { 0 } else { 1 };
    let start_index = md_content.params.len() as i64 - md_lambda.params.len() as i64;

    let mvp = ctx.method(method_wrapper)?.varproc;
    let mstruct = ctx.method(method_wrapper)?.method_struct.clone();
    for (i, t) in md_content.params.iter().enumerate() {
      if i as i64 >= start_index {
        if !first_parameter {
          buffer.append(", ");
        }

        let mut type_name = type_names::get_cast_type_name(ctx, t, true)?;
        if type_name == UNDEFINED_TYPE_STRING && decompiler_context::get_option(prefs::UNDEFINED_PARAM_TYPE_OBJECT) {
          type_name = type_names::get_cast_type_name(ctx, &VARTYPE_OBJECT, true)?;
        }

        text_types::append_cast_type_name_str(ctx, buffer, &type_name, t)?;
        buffer.append(" ");

        let mut parameter_name = ctx.varproc(mvp)?.get_var_name(VarVersionPair::new(index, 0)).cloned().unwrap_or_else(|| format!("param{}", index)); // null iff decompiled with errors
        // appendVariable fails on a null name
        parameter_name = ctx
          .rename_parameter(&mstruct, mt.access_flags, t, Some(&parameter_name), index)?
          .ok_or_else(|| DecompError::null("renamed parameter name"))?;
        buffer.append_variable(&parameter_name, true, true, &class_qn, &method_name, &md_content.to_string(), index, &parameter_name);

        first_parameter = false;
      }

      index += t.stack_size;
    }

    buffer.append(") {").append_line_separator();

    indent += 1;
  }

  let root = ctx.method(method_wrapper)?.root;
  if ctx.method(method_wrapper)?.decompile_error.is_none() {
    if let Some(root) = root {
      // check for existence
      let res = caught((|| -> Result<TextBuffer> {
        let mut child_buf = crate::modules::decompiler::stats::to_java::to_java(ctx, root, indent)?;
        let dummy_exit = ctx.s(root)?.as_root().map(|r| r.dummy_exit).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;
        if let StatKind::DummyExit { bytecode } = &ctx.s(dummy_exit)?.kind {
          child_buf.add_bytecode_mapping_set(bytecode.as_ref());
        }
        Ok(child_buf)
      })())?;
      match res {
        Ok(child_buf) => {
          buffer.append_buffer_with(child_buf, Some(&class_qn), Some(&make_unique_key(&mt.name, &mt.descriptor)))?;
        }
        Err(t) => {
          let lqn = ctx.node(lambda_node)?.class_struct.qualified_name.clone();
          let message = format!("Method {} {} in class {} couldn't be written.", mt.name, mt.descriptor, lqn);
          decompiler_context::log_err(&message, Severity::Warn, &t);
          ctx.method_mut(method_wrapper)?.decompile_error = Some(t);
        }
      }
    }
  }

  if ctx.method(method_wrapper)?.decompile_error.is_some() {
    dump_error(ctx, buffer, method_wrapper, indent)?;
  }

  if !code_only {
    indent -= 1;
    buffer.append_indent(indent).append_char('}').append_line_separator();
  }
  Ok(())
}

/// `ClassWriter.writeMethod(node, mt, methodIndex, buffer, indent)`
pub fn write_method(ctx: &mut Ctx, node: NodeId, mt: &Arc<StructMethod>, method_index: usize, buffer: &mut TextBuffer, indent: i32) -> Result<bool> {
  let wrapper = wrapper_of(ctx, node)?;
  // Get method by index, this keeps duplicate methods (with the same key) separate
  let method_wrapper = *ctx
    .wrapper(wrapper)?
    .methods
    .get(method_index)
    .ok_or_else(|| DecompError::index(format!("Index {} out of bounds", method_index)))?;

  let outer_wrapper = ctx.cur.method;
  ctx.cur.method = Some(method_wrapper);

  let res = write_method_inner(ctx, node, wrapper, method_wrapper, mt, buffer, indent);
  ctx.cur.method = outer_wrapper;

  // save total lines
  // TODO: optimize
  //tracer.setCurrentSourceLine(buffer.countLines(start_index_method));

  Ok(!res?)
}

/// Returns whether the method is hidden.
fn write_method_inner(
  ctx: &mut Ctx,
  node: NodeId,
  wrapper: WrapperId,
  method_wrapper: MethodId,
  mt: &Arc<StructMethod>,
  buffer: &mut TextBuffer,
  indent: i32,
) -> Result<bool> {
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
  let node_type = ctx.node(node)?.type_;
  let mut hide_method = false;

  let is_interface = cl.has_modifier(ACC_INTERFACE);
  let is_annotation = cl.has_modifier(ACC_ANNOTATION);
  let is_enum = cl.has_modifier(ACC_ENUM) && decompiler_context::get_option(prefs::DECOMPILE_ENUM);
  let is_deprecated = mt.attributes.deprecated();
  let mut cl_init = false;
  let mut init = false;
  let mut d_init = false;

  let md = parse_method_descriptor(ctx, mt, Some(node))?;

  let mut flags = mt.access_flags;
  if (flags & ACC_NATIVE) != 0 {
    flags &= !ACC_STRICT; // compiler bug: a strictfp class sets all methods to strictfp
  }
  if mt.name == CLINIT_NAME {
    flags &= ACC_STATIC; // ignore all modifiers except 'static' in a static initializer
  }

  if is_deprecated && !contains_deprecated_annotation(&mt.attributes) {
    append_deprecation(buffer, indent);
  }

  let interceptor = decompiler_context::pool_interceptor();
  let mut name = mt.name.to_string();
  if let Some(i) = &interceptor {
    if let Some(new_name) = i.get_name(&format!("{} {} {}", cl.qualified_name, mt.name, mt.descriptor)) {
      name = new_name.split(' ').nth(1).unwrap_or("").to_string();
    }
  }

  if let Some(i) = &interceptor {
    let old_name = i.get_old_name(&format!("{} {} {}", cl.qualified_name, name, mt.descriptor));
    append_rename_comment(ctx, buffer, old_name.as_deref(), MType::Method, indent)?;
  }

  let is_synthetic = (flags & ACC_SYNTHETIC) != 0 || mt.attributes.synthetic();
  let is_bridge = (flags & ACC_BRIDGE) != 0;
  if is_synthetic {
    append_comment(buffer, "synthetic method", indent);
  }
  if is_bridge {
    append_comment(buffer, "bridge method", indent);
  }

  {
    let add_error_comment = ctx.method(method_wrapper)?.add_error_comment;
    let has_comments = ctx.method(method_wrapper)?.comment_lines.is_some();
    if decompiler_context::get_option(prefs::DECOMPILER_COMMENTS) && add_error_comment || has_comments {
      if add_error_comment {
        for s in get_error_comment() {
          ctx.method_mut(method_wrapper)?.add_comment(&s);
        }
      }

      let lines: Vec<String> = ctx.method(method_wrapper)?.comment_lines.as_ref().map(|c| c.iter().cloned().collect()).unwrap_or_default();
      for s in lines {
        buffer.append_indent(indent).append(&format!("// {}", s)).append_line_separator();
      }
    }
  }

  if let Some(jp) = javadoc_provider() {
    append_javadoc(buffer, jp.get_method_javadoc_style(&cl, mt), jp.get_method_doc(&cl, mt).as_deref(), indent);
  }

  let written_annotations = append_annotations(ctx, buffer, indent, &mt.attributes, annotation::METHOD_RETURN_TYPE)?;

  let should_apply_override = decompiler_context::get_option(prefs::OVERRIDE_ANNOTATION)
    && mt.bytecode_version.has_override()
    && mt.name != INIT_NAME
    && mt.name != CLINIT_NAME
    && !mt.has_modifier(ACC_STATIC)
    && !mt.has_modifier(ACC_PRIVATE);

  // Try append @Override after all other annotations
  if should_apply_override {
    // Search superclasses for methods that match the name and descriptor of this one.
    // Make sure not to search the current class otherwise it will return the current method itself!
    // TODO: record overrides
    let is_override = search_for_method(Some(&Outline::Class(Arc::clone(&cl))), &mt.name, &md, false)?;
    let already_has_override = mt
      .attributes
      .runtime_visible_annotations()
      .map(|a| a.iter().any(|an| an.class_name == "java/lang/Override"))
      .unwrap_or(false);

    if is_override && !already_has_override {
      buffer.append_indent(indent);
      buffer.append("@Override");
      buffer.append_line_separator();
    }
  }

  buffer.append_indent(indent);

  if name == INIT_NAME {
    // Enum constructors are implicitly private
    if is_enum {
      flags &= !ACC_PRIVATE;
    }

    if node_type == NodeType::Anonymous {
      name = String::new();
      d_init = true;
    } else {
      name = ctx.node(node)?.simple_name.clone().ok_or_else(|| DecompError::null("class node without simple name"))?;
      init = true;
    }
  } else if name == CLINIT_NAME {
    name = String::new();
    cl_init = true;
  }

  if !d_init {
    append_modifiers(buffer, flags, METHOD_ALLOWED, is_interface, METHOD_EXCLUDED);
  }

  if is_interface && !mt.has_modifier(ACC_STATIC) && mt.contains_code() && (flags & ACC_PRIVATE) == 0 {
    // 'default' modifier (Java 8)
    buffer.append("default ");
  }

  let mut descriptor: Option<GenericMethodDescriptor> = md.generic_info().map(|g| (*g).clone());
  if let Some(d) = descriptor.as_mut() {
    let mut params: Vec<VarType> = md.params.to_vec();

    if init && ctx.node(node)?.class_struct.has_modifier(ACC_ENUM) {
      // Enum name and ordinal parameters need to be explicitly excluded
      if params.len() < 2 {
        return Err(DecompError::index("Index 0 out of bounds for length 0"));
      }
      params.remove(0);
      params.remove(0);
    }

    if params.len() != d.parameter_types.len() {
      // Exclude any parameters that the signature itself won't contain
      if let Some(mask) = ctx.method(method_wrapper)?.synth_parameters.clone() {
        let mut j: i64 = 0;
        for m in &mask {
          if m.is_some() {
            if j < 0 || j as usize >= params.len() {
              return Err(DecompError::index(format!("Index {} out of bounds for length {}", j, params.len())));
            }
            params.remove(j as usize);
            j -= 1;
          }
          j += 1;
        }
      }
    }

    let mut exceptions: Vec<VarType> = Vec::new();
    if let Some(attr) = mt.attributes.exceptions() {
      let ncs = ctx.node(node)?.class_struct.clone();
      for idx in attr {
        exceptions.push(VarType::from_signature_cl(&pool_string(&ncs, *idx)?, true)?);
      }
    }

    let mut checker = GenericsChecker::empty();

    let mut current_node = Some(node);
    let mut guard = 0usize;
    'outer: while let Some(cn) = current_node {
      guard += 1;
      if guard > ctx.nodes.len().saturating_mul(4) + 16 {
        return Err(DecompError::illegal_state("cyclic class nodes"));
      }
      let cnode = ctx.node(cn)?.clone();
      if let (Some(em), Some(parent)) = (&cnode.enclosing_method, cnode.parent) {
        let pnode = ctx.node(parent)?.clone();
        if let Some(enclosing_method) = pnode.class_struct.get_method_by_key(em) {
          if let Some(es) = &enclosing_method.signature() {
            checker = checker.copy_with(&es.type_parameters, &es.type_parameter_bounds);
          }

          for child in &pnode.nested {
            let c = ctx.node(*child)?;
            if c.type_ != NodeType::Lambda {
              continue;
            }
            let cli = c.lambda()?;

            // Lambdas lose context because anonymous classes within them are children of the lambda's parent,
            // instead of the fake lambda ClassNode generated by RustFlower.
            // Add the best-guess-lambda to the permitted generics tree by visiting it before parents.
            if *em != cli.content_method_key {
              continue;
            }

            if cli.content_method_invocation_type == CONSTANT_METHOD_HANDLE_REF_NEW_INVOKE_SPECIAL {
              // for ::new references, require the class to also be the same
              if pnode.class_struct.qualified_name != cli.content_class_name {
                continue;
              }
            }

            current_node = Some(*child);
            continue 'outer;
          }
        }
      }

      if let Some(parent_signature) = &cnode.class_struct.signature() {
        checker = checker.copy_parent(&parent_signature.get_checker());
      }

      current_node = cnode.parent;
    }

    d.verify_types(Some(&checker), &params, &mt.method_descriptor()?.ret, &exceptions)?;
    // `genericInfo` is usually the method's own signature object: the repair is visible to all its readers
    if let Some(shared) = &md.generic_info {
      shared.set(Some(d.clone()));
    }
  }

  let mut throws_exceptions = false;
  let mut param_count = 0;

  if !cl_init && !d_init {
    let this_var = !mt.has_modifier(ACC_STATIC);

    if let Some(d) = &descriptor {
      if !d.type_parameters.is_empty() {
        append_type_parameters(ctx, buffer, &d.type_parameters, &d.type_parameter_bounds)?;
        buffer.append_char(' ');
      }
    }

    if !init {
      let ret = match &descriptor {
        None => md.ret.clone(),
        Some(d) => d.return_type.clone(),
      };
      let mut annos = get_type_annotations(&mt.attributes, annotation::METHOD_RETURN_TYPE, -1);
      if !annos.is_empty() {
        text_types::append_cast_type_name_annotated(ctx, buffer, &ret, &mut annos, &written_annotations, false, true)?;
      } else {
        text_types::append_cast_type_name(ctx, buffer, &ret)?;
      }
      buffer.append_char(' ');
    }

    let valid_name = to_valid_java_identifier(&name);
    buffer.append_method(&valid_name, true, &cl.qualified_name, &mt.name, &md.to_string());
    if valid_name != name {
      buffer.append("/* $VF was: ").append(&name).append(" */");
    }

    if !ctx.method(method_wrapper)?.is_compact_record_constructor {
      param_count =
        write_method_parameter_header(ctx, mt, buffer, indent, method_wrapper, &md, is_enum, init, this_var, descriptor.as_ref(), param_count, is_interface, flags, &cl)?;
    }

    let attr = mt.attributes.exceptions().map(|v| v.to_vec());
    let has_desc_exceptions = descriptor.as_ref().map(|d| !d.exception_types.is_empty()).unwrap_or(false);
    if has_desc_exceptions || attr.is_some() {
      throws_exceptions = true;
      buffer.append(" throws ");

      let use_descriptor = has_desc_exceptions;
      let count = match &attr {
        None => descriptor.as_ref().map(|d| d.exception_types.len()).unwrap_or(0),
        Some(a) => a.len(),
      };
      for i in 0..count {
        if i > 0 {
          buffer.append(", ");
        }
        let t = if use_descriptor {
          descriptor
            .as_ref()
            .and_then(|d| d.exception_types.get(i).cloned())
            .ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?
        } else {
          let idx = *attr.as_ref().and_then(|a| a.get(i)).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
          VarType::from_signature_cl(&pool_string(&cl, idx)?, true)?
        };
        text_types::append_cast_type_name(ctx, buffer, &t)?;
      }
    }
  }

  if (flags & (ACC_ABSTRACT | ACC_NATIVE)) != 0 {
    // native or abstract method (explicit or interface)
    if is_annotation {
      if let Some(def) = mt.attributes.annotation_default() {
        buffer.append(" default ");
        let e = annotation_value_to_expr(ctx, def)?;
        let t = to_java::to_java(ctx, e, 0)?;
        buffer.append_buffer(t)?;
      }
    }

    buffer.append_char(';');
    buffer.append_line_separator();
  } else {
    if !cl_init && !d_init {
      buffer.append_char(' ');
    }

    // We do not have line information for method start, lets have it here for now
    buffer.append_char('{').append_line_separator();

    let root = ctx.method(method_wrapper)?.root;

    if let Some(root) = root {
      if ctx.method(method_wrapper)?.decompile_error.is_none() {
        // check for existence
        let res = caught((|| -> Result<Option<TextBuffer>> {
          // Avoid generating imports for ObjectMethods during root.toJava(...)
          if record_helper::is_hidden_record_method(ctx, &cl, mt, root)? {
            return Ok(None);
          }
          let mut code = crate::modules::decompiler::stats::to_java::to_java(ctx, root, indent + 1)?;
          let dummy_exit = ctx.s(root)?.as_root().map(|r| r.dummy_exit).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;
          if let StatKind::DummyExit { bytecode } = &ctx.s(dummy_exit)?.kind {
            code.add_bytecode_mapping_set(bytecode.as_ref());
          }
          Ok(Some(code))
        })())?;
        match res {
          Ok(None) => hide_method = true,
          Ok(Some(code)) => {
            hide_method = code.length() == 0 && (cl_init || d_init || hide_constructor(ctx, node, init, throws_exceptions, param_count, flags, mt)?);
            buffer.append_buffer_with(code, Some(&cl.qualified_name), Some(&make_unique_key(&mt.name, &mt.descriptor)))?;
          }
          Err(t) => {
            let nqn = ctx.node(node)?.class_struct.qualified_name.clone();
            let message = format!("Method {} {} in class {} couldn't be written.", mt.name, mt.descriptor, nqn);
            decompiler_context::log_err(&message, Severity::Warn, &t);
            ctx.method_mut(method_wrapper)?.decompile_error = Some(t);
          }
        }
      }
    }

    if ctx.method(method_wrapper)?.decompile_error.is_some() {
      dump_error(ctx, buffer, method_wrapper, indent + 1)?;
    }
    buffer.append_indent(indent).append_char('}').append_line_separator();
  }

  Ok(hide_method)
}

#[allow(clippy::too_many_arguments)]
fn write_method_parameter_header(
  ctx: &mut Ctx,
  mt: &Arc<StructMethod>,
  buffer: &mut TextBuffer,
  indent: i32,
  method_wrapper: MethodId,
  md: &MethodDescriptor,
  is_enum: bool,
  init: bool,
  this_var: bool,
  descriptor: Option<&GenericMethodDescriptor>,
  param_count: i32,
  is_interface: bool,
  flags: i32,
  cl: &StructClass,
) -> Result<i32> {
  let mut param_count = param_count;
  buffer.append_char('(');

  let mask = ctx.method(method_wrapper)?.synth_parameters.clone();
  let mvp = ctx.method(method_wrapper)?.varproc;
  let mstruct = ctx.method(method_wrapper)?.method_struct.clone();

  let is_masked = |i: usize| -> Result<bool> {
    match &mask {
      None => Ok(false),
      Some(m) => Ok(m.get(i).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?.is_some()),
    }
  };

  let mut last_visible_parameter_index: i64 = -1;
  for i in 0..md.params.len() {
    if !is_masked(i)? {
      last_visible_parameter_index = i as i64;
    }
  }
  if last_visible_parameter_index != -1 {
    buffer.push_newline_group(indent, 1);
    buffer.append_possible_newline();
  }

  let method_parameters = if decompiler_context::get_option(prefs::USE_METHOD_PARAMETERS) { mt.attributes.method_parameters().map(|v| v.to_vec()) } else { None };

  let mut index: i32 = if is_enum && init {
    3
  } else if this_var {
    1
  } else {
    0
  };
  let start = if is_enum && init { 2 } else { 0 };
  //mask should now have the Outer.this in it... so this *shouldn't* be nessasary.
  //if (init && !isEnum && ((node.access & CodeConstants.ACC_STATIC) == 0) && node.type == ClassNode.CLASS_MEMBER)
  //    index++;

  buffer.push_newline_group(indent, 0);
  for i in start..md.params.len() {
    let real = !is_masked(i)?;
    let md_param = md.params.get(i).cloned().ok_or_else(|| DecompError::index("parameter"))?;
    let mut parameter_type = match descriptor {
      Some(d) if real && (param_count as usize) < d.parameter_types.len() => d.parameter_types.get(param_count as usize).cloned().unwrap_or(md_param.clone()),
      _ => md_param.clone(),
    };
    if real {
      if param_count > 0 {
        buffer.append(",");
        buffer.append_possible_newline_str(" ");
      }

      let written_annotations = append_parameter_annotations(ctx, buffer, mt, param_count as usize)?;

      match &method_parameters {
        Some(mp) if i < mp.len() => {
          let af = mp.get(i).map(|p| p.access_flags).unwrap_or(0);
          append_modifiers(buffer, af, ACC_FINAL, is_interface, 0);
        }
        _ => {
          if ctx.varproc(mvp)?.get_var_final(VarVersionPair::new(index, 0)) == FinalType::ExplicitFinal {
            buffer.append("final ");
          }
        }
      }

      let mut is_var_arg = i as i64 == last_visible_parameter_index && mt.has_modifier(ACC_VARARGS) && parameter_type.array_dim > 0;
      if is_var_arg {
        parameter_type = parameter_type.decrease_array_dim();
      }
      let mut type_name = type_names::get_cast_type_name(ctx, &parameter_type, true)?;

      if type_name == UNDEFINED_TYPE_STRING && decompiler_context::get_option(prefs::UNDEFINED_PARAM_TYPE_OBJECT) {
        type_name = type_names::get_cast_type_name(ctx, &VARTYPE_OBJECT, true)?;
      }
      let mut annos = get_type_annotations(&mt.attributes, annotation::METHOD_PARAMETER, param_count);
      if !annos.is_empty() {
        let mut temp_param = parameter_type.clone();
        // Undo varargs change
        if is_var_arg {
          temp_param = temp_param.resize_array_dim(temp_param.array_dim + 1);
        }
        // TODO: does this need typeName?
        text_types::append_cast_type_name_annotated(ctx, buffer, &temp_param, &mut annos, &written_annotations, is_var_arg, true)?;
        is_var_arg = false; // already handled
      } else {
        text_types::append_cast_type_name_str(ctx, buffer, &type_name, &parameter_type)?;
      }

      if is_var_arg {
        buffer.append("...");
      }

      buffer.append_char(' ');

      let pair = VarVersionPair::new(index, 0);
      let clashing_name = ctx.varproc(mvp)?.get_clashing_name(pair).cloned();
      let parameter_name: Option<String> = match clashing_name {
        Some(c) => Some(c),
        None => match method_parameters.as_ref().and_then(|mp| mp.get(i)).and_then(|p| p.name.clone()) {
          Some(n) => Some(n),
          None => ctx.varproc(mvp)?.get_var_name(pair).cloned(),
        },
      };

      let mut new_parameter_name = ctx.rename_parameter(&mstruct, flags, &parameter_type, parameter_name.as_deref(), index)?;
      if (flags & (ACC_ABSTRACT | ACC_NATIVE)) != 0 && new_parameter_name == parameter_name {
        if let Some(sctx) = decompiler_context::struct_context() {
          let idx = index - if (flags & ACC_STATIC) == 0 { 1 } else { 0 };
          new_parameter_name = sctx.rename_abstract_parameter_opt(&mstruct.class_qualified_name, &mt.name, &mt.descriptor, idx.max(0) as usize, parameter_name.as_deref());
        }
      }
      let parameter_name = new_parameter_name;

      let shown = parameter_name.clone().unwrap_or_else(|| format!("param{}", index)); // null iff decompiled with errors
      buffer.append_variable(&shown, true, true, &cl.qualified_name, &mt.name, &md.to_string(), index, parameter_name.as_deref().unwrap_or("null"));

      param_count += 1;
    }

    index += parameter_type.stack_size;
  }
  buffer.pop_newline_group()?;

  if last_visible_parameter_index != -1 {
    buffer.append_possible_newline_alt("", true);
    buffer.pop_newline_group()?;
  }
  buffer.append_char(')');
  Ok(param_count)
}

fn dump_error(ctx: &mut Ctx, buffer: &mut TextBuffer, wrapper: MethodId, indent: i32) -> Result<()> {
  dump_error_with(ctx, buffer, wrapper, indent, true)
}

/// `dumpError(buffer, wrapper, indent)`: the comment in the body of a method that couldn't be
/// decompiled. Its first line says why (`DUMP_EXCEPTION_ON_ERROR`: the error, its context frames
/// and the error message follow), then the bytecode (`DUMP_BYTECODE_ON_ERROR`; it lists the
/// exception handlers if `exception_table`, the Kotlin writer's copy of the method doesn't).
pub fn dump_error_with(ctx: &mut Ctx, buffer: &mut TextBuffer, wrapper: MethodId, indent: i32, exception_table: bool) -> Result<()> {
  let exceptions = decompiler_context::get_option(prefs::DUMP_EXCEPTION_ON_ERROR);
  let bytecode = decompiler_context::get_option(prefs::DUMP_BYTECODE_ON_ERROR);
  let mut lines = error_comment_lines("$VF: Couldn't be decompiled", ctx.method(wrapper)?.decompile_error.as_ref());
  if exceptions && bytecode {
    lines.push(String::new());
  }
  if bytecode {
    lines.push("Bytecode:".to_string());
    let mut bc_lines = Vec::new();
    match collect_bytecode(ctx, wrapper, &mut bc_lines, exception_table) {
      Ok(()) => lines.extend(bc_lines),
      Err(e) if e.is_cancelled() => return Err(e),
      Err(e) => {
        lines.extend(bc_lines);
        lines.push("Error collecting bytecode:".to_string());
        collect_error_lines(&e, &mut lines);
      }
    }
  }
  append_comment_lines(buffer, &lines, indent);
  Ok(())
}

/// The lines of the comment about something that couldn't be decompiled: `header` says what, and
/// with `DUMP_EXCEPTION_ON_ERROR` why, on the same line (the error), followed by the context frames
/// of the error and the error message (`ERROR_MESSAGE`).
pub fn error_comment_lines(header: &str, error: Option<&DecompError>) -> Vec<String> {
  if !decompiler_context::get_option(prefs::DUMP_EXCEPTION_ON_ERROR) {
    return vec![header.to_string()];
  }
  let mut lines = Vec::new();
  match error {
    Some(e) => {
      lines.push(format!("{header}: {}", e.summary()));
      lines.extend(e.context.iter().map(|frame| format!("  while {frame}")));
    }
    None => lines.push(header.to_string()),
  }
  lines.extend(get_error_comment());
  lines
}

/// Writes `lines` as `//` comments. A line break in a line (in a message or a name) would end
/// the comment: every part of such a line is a comment line of its own.
pub fn append_comment_lines(buffer: &mut TextBuffer, lines: &[String], indent: i32) {
  for line in lines {
    let normalized;
    let text = if line.contains('\r') {
      normalized = line.replace("\r\n", "\n").replace('\r', "\n");
      normalized.as_str()
    } else {
      line.as_str()
    };
    for part in text.split('\n') {
      buffer.append_indent(indent);
      buffer.append("//");
      if !part.is_empty() {
        buffer.append_char(' ').append(part);
      }
      buffer.append_line_separator();
    }
  }
}

/// `ClassWriter.collectErrorLines(error, lines)`: the error and its context frames.
pub fn collect_error_lines(error: &DecompError, lines: &mut Vec<String>) {
  lines.push(error.summary().to_string());
  for frame in &error.context {
    lines.push(format!("  while {frame}"));
  }
}

fn collect_bytecode(ctx: &mut Ctx, wrapper: MethodId, lines: &mut Vec<String>, exception_table: bool) -> Result<()> {
  let class_node = ctx.cur.node.ok_or_else(|| DecompError::null("no current class node"))?;
  let cs = ctx.node(class_node)?.class_struct.clone();
  let method = ctx.method(wrapper)?.method_struct.clone();
  append_method_bytecode(&cs, &method, lines, exception_table)
}

pub(crate) fn append_method_bytecode(cs: &StructClass, method: &StructMethod, lines: &mut Vec<String>, exception_table: bool) -> Result<()> {
  let instructions = method.get_instruction_sequence(cs.pool())?.ok_or_else(|| DecompError::null("method without code"))?;
  let last_offset = instructions.get_last()?.start_offset;
  let digits = 8 - (last_offset as u32).leading_zeros() as usize / 4;
  let pool = cs.pool();
  let bootstrap = cs.attributes.bootstrap_methods();

  let hex = |v: i32| -> String {
    let h = format!("{:x}", v as u32);
    let mut s = String::new();
    for _ in h.len()..digits {
      s.push('0');
    }
    s.push_str(&h);
    s
  };

  for instr in instructions.iter() {
    let mut sb = String::new();
    sb.push_str(&hex(instr.start_offset));
    sb.push_str(": ");
    if instr.wide {
      sb.push_str("wide ");
    }
    sb.push_str(get_instruction_name(instr.opcode));
    match instr.group {
      GROUP_INVOCATION => {
        sb.push(' ');
        match (instr.opcode == OPC_INVOKEDYNAMIC, bootstrap) {
          (true, Some(bs)) => append_bootstrap_call(&mut sb, &*pool.get_link_constant(instr.operand(0)?)?, bs)?,
          _ => append_constant(&mut sb, pool.get_constant_opt(instr.operand(0)?)),
        }
        for i in 1..instr.operands_count() {
          sb.push(' ');
          sb.push_str(&instr.operand(i)?.to_string());
        }
      }
      GROUP_FIELDACCESS => {
        sb.push(' ');
        append_constant(&mut sb, pool.get_constant_opt(instr.operand(0)?));
      }
      GROUP_JUMP => {
        sb.push(' ');
        let dest = instr.start_offset.wrapping_add(instr.operand(0)?);
        sb.push_str(&hex(dest));
      }
      _ => match instr.opcode {
        OPC_NEW | OPC_CHECKCAST | OPC_INSTANCEOF | OPC_LDC | OPC_LDC_W | OPC_LDC2_W => {
          sb.push(' ');
          let constant = pool.get_constant_opt(instr.operand(0)?);
          match (constant, bootstrap) {
            (Some(PooledConstant::Link(l)), Some(bs)) if l.type_ == CONSTANT_DYNAMIC => append_bootstrap_call(&mut sb, l, bs)?,
            (c, _) => append_constant(&mut sb, c),
          }
        }
        _ => {
          for i in 0..instr.operands_count() {
            sb.push(' ');
            sb.push_str(&instr.operand(i)?.to_string());
          }
        }
      },
    }
    lines.push(sb);
  }

  for handler in instructions.exception_table.handlers.iter().filter(|_| exception_table) {
    lines.push(format!(
      "try ({} -> {}): {} {}",
      handler.from,
      handler.to,
      handler.handler,
      handler.exception_class.as_deref().unwrap_or("null")
    ));
  }
  Ok(())
}

fn append_bootstrap_call(sb: &mut String, target: &LinkConstant, bootstrap: &crate::structs::attr::BootstrapMethods) -> Result<()> {
  sb.push_str(&target.elementname);
  sb.push(' ');
  sb.push_str(&target.descriptor);

  let idx = usize::from(target.index1);
  let bsm = bootstrap.method_reference(idx)?;
  let bsm_args = bootstrap.method_arguments(idx)?;

  sb.push_str(" bsm=");
  append_link(sb, bsm);
  sb.push_str(" args=[ ");
  let mut first = true;
  for arg in bsm_args {
    if !first {
      sb.push_str(", ");
    }
    first = false;
    append_constant(sb, arg.as_ref());
  }
  sb.push_str(" ]");
  Ok(())
}

fn append_link(sb: &mut String, l: &LinkConstant) {
  sb.push_str(l.classname.as_deref().unwrap_or("null"));
  sb.push('.');
  sb.push_str(&l.elementname);
  sb.push(' ');
  sb.push_str(&l.descriptor);
}

fn append_constant(sb: &mut String, constant: Option<&PooledConstant>) {
  match constant {
    None => sb.push_str("<null constant>"),
    Some(PooledConstant::Primitive(prim)) => {
      let string_value = match &prim.value {
        ConstValue::None => "null".to_string(),
        ConstValue::Int(i) => i.to_string(),
        ConstValue::Long(l) => l.to_string(),
        ConstValue::Float(f) => float_to_string(*f),
        ConstValue::Double(d) => double_to_string(*d),
        ConstValue::Str(s) => s.to_string(),
      };
      if prim.type_ == CONSTANT_STRING {
        sb.push('"');
        sb.push_str(&convert_string_to_java(&string_value, false));
        sb.push('"');
      } else {
        sb.push_str(&string_value);
      }
    }
    Some(PooledConstant::Link(l)) => append_link(sb, l),
  }
}

fn hide_constructor(ctx: &Ctx, node: NodeId, init: bool, throws_exceptions: bool, param_count: i32, method_access_flags: i32, struct_method: &StructMethod) -> Result<bool> {
  if !init || throws_exceptions || param_count > 0 || !decompiler_context::get_option(prefs::HIDE_DEFAULT_CONSTRUCTOR) {
    return Ok(false);
  }

  let wrapper = wrapper_of(ctx, node)?;
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
  let n = ctx.node(node)?;

  let class_access_flags = if n.type_ == NodeType::Root { cl.access_flags } else { n.access };
  let is_enum = cl.has_modifier(ACC_ENUM) && decompiler_context::get_option(prefs::DECOMPILE_ENUM);
  let is_record = cl.get_record_components().is_some();

  // default constructor requires same accessibility flags. Exception: enum constructor which is always private
  // Another exception: record classes can sometimes be generated with a private constructor
  if !is_enum && !is_record && (class_access_flags & ACCESSIBILITY_FLAGS) != (method_access_flags & ACCESSIBILITY_FLAGS) {
    return Ok(false);
  }

  // Constructor with an annotation, we dont want to hide this.
  if is_record && record_helper::has_annotations(struct_method) {
    return Ok(false);
  }

  // We should not run this check in records
  if !is_record {
    let mut count = 0;
    for mt in cl.get_methods().iter() {
      if mt.name == INIT_NAME {
        count += 1;
        if count > 1 {
          return Ok(false);
        }
      }
    }
  }

  Ok(true)
}

pub fn contains_deprecated_annotation(attrs: &Attributes) -> bool {
  for visible in [true, false] {
    if let Some(list) = attrs.annotations(visible) {
      if list.iter().any(|a| a.class_name == "java/lang/Deprecated") {
        return true;
      }
    }
  }
  false
}

pub fn append_deprecation(buffer: &mut TextBuffer, indent: i32) {
  buffer.append_indent(indent).append("/** @deprecated */").append_line_separator();
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MType {
  Class,
  Field,
  Method,
}

pub fn append_rename_comment(ctx: &mut Ctx, buffer: &mut TextBuffer, old_name: Option<&str>, t: MType, indent: i32) -> Result<()> {
  let old_name = match old_name {
    Some(o) => o,
    None => return Ok(()),
  };

  buffer.append_indent(indent);
  buffer.append("// $VF: renamed from: ");

  match t {
    MType::Class => {
      buffer.append(&build_java_class_name(old_name));
    }
    MType::Field => {
      let parts: Vec<&str> = old_name.split(' ').collect();
      let fd = crate::structs::gen::descriptor::FieldDescriptor::parse(parts.get(2).copied().ok_or_else(|| DecompError::index("Index 2 out of bounds"))?)?;
      buffer.append(parts.get(1).copied().unwrap_or(""));
      buffer.append_char(' ');
      buffer.append(&get_type_print_out(ctx, &fd.type_)?);
    }
    MType::Method => {
      let parts: Vec<&str> = old_name.split(' ').collect();
      let md = MethodDescriptor::parse(parts.get(2).copied().ok_or_else(|| DecompError::index("Index 2 out of bounds"))?)?;
      buffer.append(parts.get(1).copied().unwrap_or(""));
      buffer.append(" (");
      let mut first = true;
      for param_type in md.params.iter() {
        if !first {
          buffer.append(", ");
        }
        first = false;
        buffer.append(&get_type_print_out(ctx, param_type)?);
      }
      buffer.append(") ");
      buffer.append(&get_type_print_out(ctx, &md.ret)?);
    }
  }

  buffer.append_line_separator();
  Ok(())
}

fn get_type_print_out(ctx: &mut Ctx, t: &VarType) -> Result<String> {
  let mut type_text = type_names::get_cast_type_name(ctx, t, false)?;
  if type_text == UNDEFINED_TYPE_STRING && decompiler_context::get_option(prefs::UNDEFINED_PARAM_TYPE_OBJECT) {
    type_text = type_names::get_cast_type_name(ctx, &VARTYPE_OBJECT, false)?;
  }
  Ok(type_text)
}

/// `ClassWriter.getErrorComment()`
pub fn get_error_comment() -> Vec<String> {
  decompiler_context::get_property_str(prefs::ERROR_MESSAGE).split('\n').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect()
}

fn append_comment(buffer: &mut TextBuffer, comment: &str, indent: i32) {
  buffer.append_indent(indent).append("// $VF: ").append(comment).append_line_separator();
}

fn append_javadoc(buffer: &mut TextBuffer, style: JavadocStyle, java_doc: Option<&str>, indent: i32) {
  let java_doc = match java_doc {
    Some(d) => d,
    None => return,
  };
  match style {
    JavadocStyle::Html => {
      buffer.append_indent(indent).append("/**").append_line_separator();
      for s in java_split_newlines(java_doc) {
        buffer.append_indent(indent).append(" * ").append(s).append_line_separator();
      }
      buffer.append_indent(indent).append(" */").append_line_separator();
    }
    JavadocStyle::Markdown => {
      for s in java_split_newlines(java_doc) {
        buffer.append_indent(indent).append("/// ").append(s).append_line_separator();
      }
    }
  }
}

/// `String.split("\n")`: trailing empty strings are removed.
fn java_split_newlines(s: &str) -> Vec<&str> {
  let mut parts: Vec<&str> = s.split('\n').collect();
  while parts.len() > 1 && parts.last().map(|p| p.is_empty()).unwrap_or(false) {
    parts.pop();
  }
  if parts.len() == 1 && parts.first().map(|p| p.is_empty()).unwrap_or(false) && !s.is_empty() {
    parts.clear();
  }
  parts
}

/// `ClassWriter.appendSyntheticClassComment(cl, buffer)`
pub fn append_synthetic_class_comment(cl: &StructClass, buffer: &mut TextBuffer) {
  let class_name = match cl.qualified_name.rfind('/') {
    Some(p) => cl.qualified_name.get(p + 1..).unwrap_or(""),
    None => cl.qualified_name.as_str(),
  };
  buffer.append(" /* ").append_class(class_name, true, &cl.qualified_name).append(" */");
}

/// `ClassWriter.appendAnnotations(buffer, indent, mb, targetType)`
pub fn append_annotations(ctx: &mut Ctx, buffer: &mut TextBuffer, indent: i32, attrs: &Attributes, target_type: i32) -> Result<HashSet<String>> {
  let mut filter: HashSet<String> = HashSet::new();

  for visible in [true, false] {
    let list: Vec<Annotation> = attrs.annotations(visible).map(|l| l.to_vec()).unwrap_or_default();
    for a in &list {
      buffer.append_indent(indent);
      filter.insert(annotation_data_to_java(ctx, a, -1)?.convert_to_string());
      let t = annotation_data_to_java(ctx, a, indent)?;
      buffer.append_buffer(t)?;
      if indent < 0 {
        buffer.append_char(' ');
      } else {
        buffer.append_line_separator();
      }
    }
  }

  // Implemented already
  if target_type == annotation::FIELD || target_type == annotation::METHOD_RETURN_TYPE {
    return Ok(filter);
  }
  // Fallback case... must be removed eventually
  append_top_level_type_annotations(ctx, buffer, indent, attrs, target_type, -1, &filter)?;

  Ok(filter)
}

/// Returns true if a method with the given name and descriptor matches in the inheritance tree of the superclass.
/// (The classes as outlines: with `LOW_MEMORY` a super type of another batch is known by it.)
fn search_for_method(cl: Option<&Outline>, name: &str, md: &MethodDescriptor, search: bool) -> Result<bool> {
  let _g = crate::util::depth::guard()?;
  // Didn't find the class or the library containing the class wasn't loaded, can't search
  let cl = match cl {
    Some(c) => c,
    None => return Ok(false),
  };

  // If we're allowed to search, iterate through the methods and try to find matches
  // Match against name, descriptor, and whether or not the found method is static.
  // TODO: We are not handling generics or superclass parameters and return types
  if search && cl.has_instance_method(name, md)? {
    return Ok(true);
  }

  let sctx = decompiler_context::struct_context();

  // If we have a superclass that's not Object, search that as well
  if let Some(sc) = cl.super_class_name() {
    let super_class = sctx.as_ref().and_then(|c| c.outline(sc));
    if search_for_method(super_class.as_ref(), name, md, true)? {
      return Ok(true);
    }
  }

  // Search all of the interfaces implemented by this class for the method
  for iface_name in cl.interface_names() {
    let iface = sctx.as_ref().and_then(|c| c.outline(iface_name));
    if search_for_method(iface.as_ref(), name, md, true)? {
      return Ok(true);
    }
  }

  // We didn't manage to find anything, return
  Ok(false)
}

fn append_parameter_annotations(ctx: &mut Ctx, buffer: &mut TextBuffer, mt: &StructMethod, param: usize) -> Result<HashSet<String>> {
  let mut filter: HashSet<String> = HashSet::new();

  for visible in [true, false] {
    if let Some(annotations) = mt.attributes.parameter_annotations(visible) {
      if let Some(list) = annotations.get(param).cloned() {
        for a in &list {
          filter.insert(annotation_data_to_java(ctx, a, -1)?.convert_to_string());
          let t = annotation_data_to_java(ctx, a, -1)?;
          buffer.append_buffer(t)?.append_char(' ');
        }
      }
    }
  }

  Ok(filter)
}

fn append_top_level_type_annotations(
  ctx: &mut Ctx,
  buffer: &mut TextBuffer,
  indent: i32,
  attrs: &Attributes,
  target_type: i32,
  index: i32,
  filter: &HashSet<String>,
) -> Result<()> {
  for visible in [true, false] {
    let list: Vec<TypeAnnotationData> = attrs.type_annotations(visible).map(|l| l.to_vec()).unwrap_or_default();
    for a in &list {
      if a.is_top_level() && a.target_type() == target_type && (index < 0 || a.index() == index) {
        let s = annotation_data_to_java(ctx, &a.annotation, -1)?.convert_to_string();
        if !filter.contains(&s) {
          buffer.append_indent(indent);
          let t = annotation_data_to_java(ctx, &a.annotation, indent)?;
          buffer.append_buffer(t)?;
          if indent < 0 {
            buffer.append_char(' ');
          } else {
            buffer.append_line_separator();
          }
        }
      }
    }
  }
  Ok(())
}

/// `ClassWriter.getTypeAnnotations(mb, targetType, index)`
pub fn get_type_annotations(attrs: &Attributes, target_type: i32, index: i32) -> Vec<TypeAnnoEntry> {
  let mut list = Vec::new();
  for visible in [true, false] {
    if let Some(annotations) = attrs.type_annotations(visible) {
      for a in annotations {
        if a.target_type() == target_type && (index < 0 || a.index() == index) {
          list.push(TypeAnnoEntry { path: a.path.iter().copied().collect::<VecDeque<_>>(), annotation: a.annotation.clone(), written: false });
        }
      }
    }
  }
  list
}

const MODIFIERS: [(i32, &str); 11] = [
  (ACC_PUBLIC, "public"),
  (ACC_PROTECTED, "protected"),
  (ACC_PRIVATE, "private"),
  (ACC_ABSTRACT, "abstract"),
  (ACC_STATIC, "static"),
  (ACC_FINAL, "final"),
  (ACC_STRICT, "strictfp"),
  (ACC_TRANSIENT, "transient"),
  (ACC_VOLATILE, "volatile"),
  (ACC_SYNCHRONIZED, "synchronized"),
  (ACC_NATIVE, "native"),
];

pub(crate) const CLASS_ALLOWED: i32 = ACC_PUBLIC | ACC_PROTECTED | ACC_PRIVATE | ACC_ABSTRACT | ACC_STATIC | ACC_FINAL | ACC_STRICT;
pub(crate) const FIELD_ALLOWED: i32 = ACC_PUBLIC | ACC_PROTECTED | ACC_PRIVATE | ACC_STATIC | ACC_FINAL | ACC_TRANSIENT | ACC_VOLATILE;
pub(crate) const METHOD_ALLOWED: i32 = ACC_PUBLIC | ACC_PROTECTED | ACC_PRIVATE | ACC_ABSTRACT | ACC_STATIC | ACC_FINAL | ACC_SYNCHRONIZED | ACC_NATIVE | ACC_STRICT;

const CLASS_EXCLUDED: i32 = ACC_ABSTRACT | ACC_STATIC;
const FIELD_EXCLUDED: i32 = ACC_PUBLIC | ACC_STATIC | ACC_FINAL;
const METHOD_EXCLUDED: i32 = ACC_PUBLIC | ACC_ABSTRACT;

const ACCESSIBILITY_FLAGS: i32 = ACC_PUBLIC | ACC_PROTECTED | ACC_PRIVATE;

fn append_modifiers(buffer: &mut TextBuffer, flags: i32, allowed: i32, is_interface: bool, excluded: i32) {
  let flags = flags & allowed;
  let excluded = if is_interface { excluded } else { 0 };
  for (modifier, name) in MODIFIERS {
    if (flags & modifier) == modifier && (modifier & excluded) == 0 {
      buffer.append(name).append_char(' ');
    }
  }
}

/// `ClassWriter.getModifiers(flags)`
pub fn get_modifiers(flags: i32) -> String {
  modifier_names(flags).collect::<Vec<_>>().join(" ")
}

pub(crate) fn modifier_names(flags: i32) -> impl Iterator<Item = &'static str> {
  MODIFIERS.into_iter().filter_map(move |(flag, name)| (flag & flags != 0).then_some(name))
}

/// `ClassWriter.appendTypeParameters(buffer, parameters, bounds)`
pub fn append_type_parameters(ctx: &mut Ctx, buffer: &mut TextBuffer, parameters: &[String], bounds: &[Vec<VarType>]) -> Result<()> {
  buffer.append_char('<');

  for (i, p) in parameters.iter().enumerate() {
    if i > 0 {
      buffer.append(", ");
    }

    buffer.append(p);

    let parameter_bounds = bounds.get(i).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
    let first = parameter_bounds.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
    if parameter_bounds.len() > 1 || first.val() != "java/lang/Object" {
      buffer.append(" extends ");
      text_types::append_cast_type_name(ctx, buffer, first)?;
      for b in parameter_bounds.iter().skip(1) {
        buffer.append(" & ");
        text_types::append_cast_type_name(ctx, buffer, b)?;
      }
    }
  }

  buffer.append_char('>');
  Ok(())
}

fn append_fq_class_names(buffer: &mut TextBuffer, names: &[String]) {
  for (i, name) in names.iter().enumerate() {
    buffer.append_indent(2).append(name);
    if i + 1 < names.len() {
      buffer.append_char(',').append_line_separator();
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn comment_lines_split_line_breaks() {
    let mut buffer = TextBuffer::new();
    let lines = ["reason\nsecond".to_string(), String::new(), "a\r\nb\rc".to_string()];
    append_comment_lines(&mut buffer, &lines, 0);
    let text = buffer.convert_to_string();
    assert_eq!(text.lines().collect::<Vec<_>>(), ["// reason", "// second", "//", "// a", "// b", "// c"]);
  }
}
