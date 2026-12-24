//! Port of `KotlinWriter`: writes Kotlin classes, their members and annotations.

use foldhash::{HashSet, HashSetExt};
use std::sync::Arc;

use crate::api::javadoc::JavadocProvider;
use crate::api::plugin::StatementWriter;
use crate::code::code_constants::*;
use crate::error::{DecompError, Result};
use crate::fernflower::class_writer::{self, append_deprecation, append_rename_comment, contains_deprecated_annotation, get_error_comment, parse_method_descriptor, MType};
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, MethodId, NodeId, WrapperId};
use crate::modules::decompiler::exps::to_java::to_java as expr_to_java;
use crate::modules::decompiler::exps::{helpers, ExprKind};
use crate::modules::decompiler::stats::to_java::to_java as stat_to_java;
use crate::modules::decompiler::text_types;
use crate::modules::decompiler::type_names;
use crate::modules::decompiler::vars::var_processor::FinalType;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::modules::decompiler::{class_reference14_processor, expr_output, initializer_processor, record_helper};
use crate::modules::decompiler::exps::to_java::{annotation_data_to_java, annotation_to_expr};
use crate::structs::annotation as anno;
use crate::structs::attr::Attributes;
use crate::structs::gen::generics::{GenericMethodDescriptor, GenericsChecker};
use crate::structs::gen::var_type::{VarType, VARTYPE_OBJECT, VARTYPE_VOID};
use crate::structs::struct_class::{StructClass, StructField, StructMethod};
use crate::util::interpreter_util::make_unique_key;
use crate::util::text_buffer::TextBuffer;

use super::chooser;
use super::expr::{self, UseSiteTarget};
use super::imports;
use super::kstruct::{self, KElement, MethodRef};
use super::ktypes::{self, java_split};
use super::kutils::{append_visibility, to_valid_kotlin_identifier};
use super::members::{self, stringify_type, DefaultArgsMap};
use super::metadata::flags::*;
use super::metadata::proto::{ClassKind, Modality, Visibility};
use super::objects;
use super::{DECOMPILE_FACADES, SHOW_PUBLIC_VISIBILITY};

const NOT_NULL_ANN_NAME: &str = "org/jetbrains/annotations/NotNull";
const NULLABLE_ANN_NAME: &str = "org/jetbrains/annotations/Nullable";
const REPEATABLE_ANN_NAME: &str = "java/lang/annotation/Repeatable";

/// `KotlinWriter`
pub struct KotlinWriter;

impl StatementWriter for KotlinWriter {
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

  fn ends_with_semicolon(&self, _ctx: &Ctx, _expr: ExprId) -> Result<bool> {
    Ok(false)
  }
}

fn javadoc_provider() -> Option<Arc<dyn JavadocProvider>> {
  decompiler_context::current().and_then(|c| c.extensions.read().ok().and_then(|e| e.javadoc_provider.clone()))
}

/// The member whose attributes and flags an annotation writer looks at (`StructMember`).
#[derive(Clone, Copy)]
pub enum Target<'a> {
  Class(&'a StructClass),
  Field(&'a StructField),
  Method(&'a StructMethod),
}

impl Target<'_> {
  fn attrs(&self) -> &Attributes {
    match self {
      Target::Class(c) => &c.attributes,
      Target::Field(f) => &f.attributes,
      Target::Method(m) => &m.attributes,
    }
  }

  fn has_modifier(&self, modifier: i32) -> bool {
    match self {
      Target::Class(c) => c.has_modifier(modifier),
      Target::Field(f) => f.has_modifier(modifier),
      Target::Method(m) => m.has_modifier(modifier),
    }
  }

  /// The runtime visible class annotations the writer removed (`getAnnotations().remove(...)`).
  fn removed_annotations(&self) -> Vec<usize> {
    match self {
      Target::Class(c) => c.plugin_data.get_as::<Vec<usize>>(kstruct::REMOVED_ANNOTATIONS_KEY).map(|v| (*v).clone()).unwrap_or_default(),
      _ => Vec::new(),
    }
  }
}

/// The method wrapper of a supplier (`methodSupplier.apply(wrapper)`).
pub fn method_of(ctx: &Ctx, wrapper: WrapperId, m: Option<&MethodRef>) -> Result<Option<MethodId>> {
  match m {
    Some(m) => Ok(ctx.wrapper(wrapper)?.get_method_wrapper(&m.name, &m.desc)),
    None => Ok(None),
  }
}

fn is_cancelled(e: &DecompError) -> bool {
  e.is_cancelled()
}

fn error_lines(buffer: &mut TextBuffer, lines: &[String]) {
  for line in lines {
    buffer.append("//");
    if !line.is_empty() {
      buffer.append_char(' ').append(line);
    }
    buffer.append_line_separator();
  }
}

/// `KotlinWriter.invokeProcessors(buffer, node)`
fn invoke_processors(ctx: &mut Ctx, buffer: &mut TextBuffer, node: NodeId) -> Result<bool> {
  let wrapper = match ctx.node_wrapper(node)? {
    Some(w) => w,
    None => {
      let qn = ctx.node(node)?.class_struct.qualified_name.clone();
      if decompiler_context::get_option(prefs::PROPAGATE_CLASS_ERRORS) {
        return Err(DecompError::illegal_state(format!("class {qn} was not processed")));
      }
      buffer.append(&format!("/* $VF: Couldn't be decompiled. Class {} wasn't processed yet! */", qn));
      error_lines(buffer, &get_error_comment());
      return Ok(false); // Doesn't make sense! how is this null? referencing an anonymous class in another object?
    }
  };
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();

  let r = (|| -> Result<()> {
    initializer_processor::extract_initializers(ctx, wrapper)?;
    initializer_processor::hide_initializers(ctx, wrapper)?;

    if ctx.node(node)?.type_ == NodeType::Root && cl.get_version().has_14_class_references() && decompiler_context::get_option(prefs::DECOMPILE_CLASS_1_4) {
      class_reference14_processor::process_class_references(ctx, node)?;
    }

    if cl.has_modifier(ACC_ENUM) && decompiler_context::get_option(prefs::DECOMPILE_ENUM) {
      objects::clear_enum(ctx, wrapper)?;
    }

    objects::parse_with_companion(ctx, node)?;
    objects::mark_object_instance(ctx, wrapper)?;
    Ok(())
  })();

  if let Err(t) = r {
    if is_cancelled(&t) || decompiler_context::get_option(prefs::PROPAGATE_CLASS_ERRORS) {
      return Err(t);
    }
    let sn = ctx.node(node)?.simple_name.clone().unwrap_or_else(|| "null".to_string());
    decompiler_context::log_err(&format!("Class {} couldn't be written.", sn), Severity::Warn, &t);
    class_writer::write_exception(buffer, &t);

    return Ok(false);
  }

  Ok(true)
}

/// `KotlinWriter.writeClassHeader(cl, buffer, importCollector)`
pub fn write_class_header(ctx: &mut Ctx, cl: &StructClass, buffer: &mut TextBuffer) -> Result<()> {
  let index = cl.qualified_name.rfind('/');
  let has_package = index.is_some();

  let kt_data = kstruct::kelement_of_class(cl);
  if let Some(KElement::File(file)) = kt_data.as_deref() {
    if let Some(multifile_name) = &file.multifile_name {
      buffer.append("@file:JvmMultifileClass").append_line_separator();

      if let Some(i) = index {
        let pkg = cl.qualified_name.get(..i).unwrap_or("");
        buffer.append("@file:JvmName(\"");
        if multifile_name.starts_with(pkg) {
          let rest = multifile_name.get(pkg.len() + 1..).ok_or_else(|| DecompError::index("String index out of range"))?;
          buffer.append(rest);
        } else {
          buffer.append(multifile_name);
        }
        buffer.append("\")").append_line_separator();
      } else {
        buffer.append("@file:JvmName(\"").append(multifile_name).append("\")").append_line_separator();
      }
    }

    for visible in [true, false] {
      if let Some(list) = cl.attributes.annotations(visible).map(|l| l.to_vec()) {
        for a in list {
          if a.class_name == "kotlin/Metadata" {
            continue;
          }

          let e = annotation_to_expr(ctx, &a)?;
          let k = expr::k_annotation_from(ctx, e, Some(UseSiteTarget::File))?;
          let t = expr_to_java(ctx, k, 0)?;
          buffer.append_buffer(t)?.append_line_separator();
        }
      }
    }

    if !buffer.contains_only_whitespaces() {
      buffer.append_line_separator();
    }
  }

  if let Some(i) = index {
    buffer.append("package ");

    let package = cl.qualified_name.get(..i).unwrap_or("");
    for (p, part) in java_split(package, '/').into_iter().enumerate() {
      if p > 0 {
        buffer.append_char('.');
      }
      buffer.append(&to_valid_kotlin_identifier(Some(part)).unwrap_or_default());
    }

    buffer.append_line_separator().append_line_separator();
  }

  let _ = has_package;
  imports::write_imports(&ctx.imports, buffer);

  if let Some(KElement::Class(cls)) = kt_data.as_deref() {
    if !cls.proto.type_alias.is_empty() {
      for type_alias in &cls.proto.type_alias {
        buffer.append("typealias ");
        let name = cls.resolver()?.resolve(type_alias.name())?;
        buffer.append(&to_valid_kotlin_identifier(Some(&name)).unwrap_or_default());
        buffer.append(" = ");
        let default_type = super::metadata::proto::Type::default();
        let underlying = type_alias.underlying_type.as_ref().unwrap_or(&default_type);
        let underlying_name = cls.resolver()?.resolve(underlying.class_name())?;
        buffer.append(&to_valid_kotlin_identifier(Some(&underlying_name)).unwrap_or_default());
        buffer.append_line_separator();
      }

      buffer.append_line_separator();
    }
  }
  Ok(())
}

/// Runs `f` with the IR of `node` accessible: Kotlin reuses (anonymous) classes of other files,
/// whose decompiled code lives in the arena of their own top-level class.
pub fn in_node_arena<T>(ctx: &mut Ctx, node: NodeId, f: impl FnOnce(&mut Ctx) -> Result<T>) -> Result<T> {
  ctx.with_node_arena(node, f, |_, _, t| Ok(t))
}

/// `new KotlinWriter().writeClass(node, buffer, indent)` for a class of any top-level class.
pub fn write_class_of(ctx: &mut Ctx, node: NodeId, buffer: &mut TextBuffer, indent: i32) -> Result<()> {
  in_node_arena(ctx, node, |ctx| write_class(ctx, node, buffer, indent))
}

/// `KotlinWriter.writeClass(node, buffer, indent)`
pub fn write_class(ctx: &mut Ctx, node: NodeId, buffer: &mut TextBuffer, indent: i32) -> Result<()> {
  let outer_node = ctx.cur.node;
  ctx.cur.node = Some(node);
  imports::use_kotlin_imports(ctx);

  let r = write_class_inner(ctx, node, buffer, indent);

  ctx.cur.node = outer_node;
  decompiler_context::logger().end_write_class();
  r
}

/// Pointer identity of a Kotlin element (`visitedProperties` compares the records).
fn element_id(e: &Arc<KElement>) -> usize {
  Arc::as_ptr(e) as usize
}

fn write_class_inner(ctx: &mut Ctx, node: NodeId, buffer: &mut TextBuffer, indent: i32) -> Result<()> {
  let mut indent = indent;
  // last minute processing
  let ok = invoke_processors(ctx, buffer, node)?;

  if !ok {
    return Ok(());
  }

  let wrapper = ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("class without wrapper"))?;
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();

  chooser::parse_metadata_for(&cl);
  let kt_data = kstruct::kelement_of_class(&cl);

  decompiler_context::logger().start_write_class(&cl.qualified_name);

  if let Some(KElement::MultifileFacade(files)) = kt_data.as_deref() {
    buffer.append("/*").append_line_separator().append(" * This is a multifile facade. The actual implementations of the functions are in the following files:").append_line_separator();

    for file in files {
      buffer.append(" * ").append(file).append_line_separator();
    }

    buffer.append(" */").append_line_separator();

    if !decompiler_context::get_option(DECOMPILE_FACADES) {
      return Ok(());
    }
  }

  let kotlin_flags = match kt_data.as_deref() {
    None => {
      append_comment(buffer, "Class flags could not be determined", indent);
      0
    }
    Some(KElement::Class(cls)) => cls.flags(),
    Some(_) => 0,
  };

  if decompiler_context::get_option(prefs::SOURCE_FILE_COMMENTS) {
    let ncs = ctx.node(node)?.class_struct.clone();
    if let Some(sf) = ncs.attributes.source_file() {
      let source_file = ncs.pool().get_primitive_constant(sf)?.get_string().to_string();
      buffer.append_indent(indent).append(&format!("// $VF: Compiled from {}", source_file)).append_line_separator();
    }
  }

  if CLASS_KIND.get(kotlin_flags) == Some(ClassKind::AnnotationClass) || cl.has_modifier(ACC_ANNOTATION) {
    // Kotlin's annotation classes are treated quite differently from other classes
    write_annotation_definition(ctx, node, buffer, indent)?;
    return Ok(());
  }

  if let Some(KElement::Function(function)) = kt_data.as_deref() {
    write_lambda(ctx, node, buffer, indent, function)?;
    return Ok(());
  }

  let mut companion: Option<NodeId> = None;
  if let Some(KElement::Class(cls)) = kt_data.as_deref() {
    if cls.proto.companion_object_name.is_some() {
      let name = cls.resolver()?.resolve(cls.proto.companion_object_name())?;
      for n in ctx.node(node)?.nested.clone() {
        let sn = ctx.node(n)?.simple_name.clone().ok_or_else(|| DecompError::null("nested class without simple name"))?;
        if sn == name {
          companion = Some(n);
          break;
        }
      }
    }
  }

  let is_file = matches!(kt_data.as_deref(), Some(KElement::File(_)));

  // write class definition
  if !is_file {
    write_class_definition(ctx, node, buffer, indent, kt_data.as_deref(), kotlin_flags)?;
    indent += 1;
  }

  let mut inner_buffer = TextBuffer::new();

  let mut has_content = false;

  // fields
  let components = cl.get_record_components();

  let fields = kstruct::class_fields(&cl);
  let enum_fields: Vec<Arc<StructField>> =
    fields.iter().filter(|fd| fd.has_modifier(ACC_ENUM) && decompiler_context::get_option(prefs::DECOMPILE_ENUM)).cloned().collect();

  let mut enums = false;
  for fd in &enum_fields {
    if enums {
      inner_buffer.append_char(',').append_line_separator();
    }
    enums = true;

    write_enum_field(ctx, &mut inner_buffer, indent, fd, wrapper)?;
    has_content = true;
  }

  let primary_constructor = kstruct::primary_constructor(&cl);
  let constructor_key = match primary_constructor.as_deref() {
    Some(KElement::Constructor(c)) => {
      let m = c.method.as_ref().ok_or_else(|| DecompError::null("primary constructor without method"))?;
      format!("<init> {}", m.desc)
    }
    _ => "<init> ()V".to_string(),
  };

  let mut visited_properties: HashSet<usize> = HashSet::new();
  let mut has_newline = false;

  for fd in &fields {
    if enums {
      inner_buffer.append_char(';').append_line_separator().append_line_separator();
      enums = false;
      has_newline = true;
    }

    if fd.has_modifier(ACC_ENUM) {
      continue; // Already handled
    }

    let el = kstruct::kelement_of_field(fd);
    match el.as_deref() {
      Some(KElement::Property(prop)) => {
        let el = el.clone().ok_or_else(|| DecompError::null("property"))?;
        if prop.class_name != cl.qualified_name || !visited_properties.insert(element_id(&el)) {
          continue;
        }

        let prop_buffer = members::stringify_property(ctx, prop, wrapper, indent)?;
        let is_multiline = prop_buffer.count_lines() > 0; // countLines counts the number of newline separators, which is one less than the number of lines of text

        if is_multiline && has_content && !has_newline {
          inner_buffer.append_line_separator();
        }

        let initializer = if fd.has_modifier(ACC_STATIC) { "<clinit> ()V".to_string() } else { constructor_key.clone() };
        inner_buffer.append_buffer_with(prop_buffer, Some(&cl.qualified_name), Some(&initializer))?.append_line_separator();

        if is_multiline {
          inner_buffer.append_line_separator();
          has_newline = true;
        } else {
          has_newline = false;
        }

        has_content = true;
      }
      Some(KElement::Hidden(_)) => {}
      other => {
        if fd.is_synthetic() && decompiler_context::get_option(prefs::REMOVE_SYNTHETIC) {
          continue;
        }

        if ctx.wrapper(wrapper)?.hidden_members.contains(&make_unique_key(&fd.name, &fd.descriptor)) {
          continue;
        }

        if let Some(cs) = &components {
          if fd.access_flags == (ACC_FINAL | ACC_PRIVATE) && cs.iter().any(|c| c.name == fd.name && c.descriptor == fd.descriptor) {
            // Record component field: skip it
            continue;
          }
        }

        if let Some(el) = other {
          decompiler_context::log(&format!("Unexpected Kotlin type for field {}: {:?}", fd.name, el), Severity::Warn);
        } else {
          decompiler_context::log(&format!("Non-enum field {} is not associated with Kotlin property", fd.name), Severity::Warn);
        }

        let mut field_buffer = TextBuffer::new();
        write_field(ctx, wrapper, &cl, fd, &mut field_buffer, indent)?;
        let initializer = if fd.has_modifier(ACC_STATIC) { "<clinit> ()V".to_string() } else { constructor_key.clone() };
        inner_buffer.append_buffer_with(field_buffer, Some(&cl.qualified_name), Some(&initializer))?;
        has_newline = false;
        has_content = true;
      }
    }
  }

  if has_newline {
    // Drop trailing newline, methods add their own lines
    let sep = crate::util::java_chars::utf16_len(decompiler_context::get_new_line_separator()) as i32;
    inner_buffer.set_length(inner_buffer.length() - sep);
  }

  // methods
  let methods = kstruct::class_methods(&cl);
  let companion_wrapper = match companion {
    Some(c) => Some(ctx.node_wrapper(c)?.ok_or_else(|| DecompError::null("companion without wrapper"))?),
    None => None,
  };
  for (i, mt) in methods.iter().enumerate() {
    let el = kstruct::kelement_of_method(mt);
    let key = make_unique_key(&mt.name, &mt.descriptor);

    let in_companion = match companion_wrapper {
      Some(cw) => ctx.wrapper(cw)?.methods.contains_key(&key),
      None => false,
    };
    let hide = mt.is_synthetic() && decompiler_context::get_option(prefs::REMOVE_SYNTHETIC)
      || mt.has_modifier(ACC_BRIDGE) && decompiler_context::get_option(prefs::REMOVE_BRIDGE)
      || ctx.wrapper(wrapper)?.hidden_members.contains(&key)
      || mt.name == "<init>" && mt.descriptor == "(Lkotlin/jvm/internal/DefaultConstructorMarker;)V"
      || in_companion && mt.has_modifier(ACC_STATIC)
      || mt.name.contains("$lambda$")
      || match (&el, el.as_deref()) {
        (Some(e), Some(KElement::Property(_))) => !visited_properties.insert(element_id(e)),
        _ => false,
      }
      || matches!(el.as_deref(), Some(KElement::Hidden(_)));
    if hide {
      continue;
    }

    if enums {
      inner_buffer.append(";").append_line_separator();
    }

    match el.as_deref() {
      Some(KElement::Property(prop)) => {
        if prop.class_name != cl.qualified_name {
          continue;
        }

        if has_content {
          inner_buffer.append_line_separator();
        }
        has_content = true;
        let p = members::stringify_property(ctx, prop, wrapper, indent)?;
        inner_buffer.append_buffer_with(p, Some(&cl.qualified_name), Some(&key))?.append_line_separator();
      }
      Some(KElement::Function(function)) => {
        if function.class_name.as_deref() != Some(cl.qualified_name.as_str()) {
          continue;
        }

        if has_content {
          inner_buffer.append_line_separator();
        }
        has_content = true;
        let f = members::stringify_function(ctx, function, wrapper, indent)?;
        inner_buffer.append_buffer_with(f, Some(&cl.qualified_name), Some(&key))?;
      }
      Some(KElement::Constructor(constructor)) => {
        let mut ctor_buffer = TextBuffer::new();
        let ctor_skipped = !members::stringify_constructor(ctx, constructor, wrapper, &mut ctor_buffer, indent)?;
        if ctor_skipped {
          ctor_buffer.clear_unassigned_bytecode_mapping_data();
        } else {
          if has_content {
            inner_buffer.append_line_separator();
          }
          has_content = true;
          inner_buffer.append_buffer_with(ctor_buffer, Some(&cl.qualified_name), Some(&key))?;
        }
      }
      other => {
        if let Some(el) = other {
          decompiler_context::log(&format!("Unexpected Kotlin type for method {}: {:?}", mt.name, el), Severity::Warn);
        } else {
          decompiler_context::log(&format!("Method {} is not associated with Kotlin property or function", mt.name), Severity::Warn);
        }

        let mut method_buffer = TextBuffer::new();
        let method_skipped = !write_method(ctx, node, mt, i, &mut method_buffer, indent)?;
        if !method_skipped {
          if has_content {
            inner_buffer.append_line_separator();
          }
          has_content = true;
          inner_buffer.append_buffer(method_buffer)?;
        }
      }
    }
  }

  // member classes
  for inner in ctx.node(node)?.nested.clone() {
    if ctx.node(inner)?.type_ == NodeType::Member {
      let inner_cl = ctx.node(inner)?.class_struct.clone();
      let is_synthetic = (ctx.node(inner)?.access & ACC_SYNTHETIC) != 0 || inner_cl.is_synthetic();
      let hide = is_synthetic && decompiler_context::get_option(prefs::REMOVE_SYNTHETIC) || ctx.wrapper(wrapper)?.hidden_members.contains(&inner_cl.qualified_name);
      if hide {
        continue;
      }

      if has_content {
        inner_buffer.append_line_separator();
      }
      write_class(ctx, inner, &mut inner_buffer, indent)?;

      has_content = true;
    }
  }

  if is_file {
    buffer.append_buffer(inner_buffer)?;
    return Ok(());
  }

  if !inner_buffer.contains_only_whitespaces() {
    indent -= 1;
    buffer.append(" {").append_line_separator().append_buffer(inner_buffer)?.append_indent(indent).append("}");
  }

  if ctx.node(node)?.type_ != NodeType::Anonymous {
    buffer.append_line_separator();
  }
  Ok(())
}

/// `KotlinWriter.writeLambda(node, buffer, indent, function)`
fn write_lambda(ctx: &mut Ctx, node: NodeId, buffer: &mut TextBuffer, indent: i32, function: &kstruct::KFunction) -> Result<()> {
  if function.failed_lambda {
    let sn = ctx.node(node)?.simple_name.clone().unwrap_or_else(|| "null".to_string());
    decompiler_context::log(&format!("No Kotlin function information for lambda class {}", sn), Severity::Warn);
    buffer.append("{").append_line_separator();
    append_comment(buffer, "Could not decompile lambda - root function was not found. Is this a suspend lambda?", indent + 1);
    buffer.append_indent(indent).append("}");
    return Ok(());
  }
  let mref = function.method.clone().ok_or_else(|| DecompError::null("lambda without method"))?;
  let cl = ctx.node(node)?.class_struct.clone();

  buffer.append("{");

  let mut index = 0;
  for param in &function.parameters {
    if index > 0 {
      buffer.append(", ");
    } else {
      buffer.append(" ");
    }

    buffer.append_variable(&param.name, true, true, &cl.qualified_name, &mref.name, &mref.desc, index, &mref.name);
    let t = stringify_type(ctx, &param.type_, indent + 1)?;
    buffer.append(": ").append_buffer(t)?;
    index += param.type_.var_type.stack_size;
  }

  if !function.parameters.is_empty() {
    buffer.append(" ->");
  }

  buffer.append_line_separator();

  let wrapper = ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("lambda class without wrapper"))?;
  let method_wrapper = method_of(ctx, wrapper, Some(&mref))?.ok_or_else(|| DecompError::null("lambda method wrapper"))?;
  let root = ctx.method(method_wrapper)?.root;

  if let (Some(root), true) = (root, ctx.method(method_wrapper)?.decompile_error.is_none()) {
    // check for existence
    let r = (|| -> Result<()> {
      // Avoid generating imports for ObjectMethods during root.toJava(...)
      let mut code = stat_to_java(ctx, root, indent + 1)?;
      code.add_bytecode_mapping_set(super::kutils::dummy_exit_bytecode(ctx, root)?.as_ref());
      buffer.append_buffer_with(code, Some(&cl.qualified_name), Some(&make_unique_key(&mref.name, &mref.desc)))?;
      Ok(())
    })();
    if let Err(t) = r {
      if is_cancelled(&t) {
        return Err(t);
      }
      let message = format!("Method {} {} in class {} couldn't be written.", mref.name, mref.desc, cl.qualified_name);
      decompiler_context::log_err(&message, Severity::Warn, &t);
      ctx.method_mut(method_wrapper)?.decompile_error = Some(t);
    }
  }

  if ctx.method(method_wrapper)?.decompile_error.is_some() {
    dump_error(ctx, buffer, method_wrapper, indent + 1)?;
  }

  buffer.append_indent(indent).append("}");
  Ok(())
}

/// `(ConstExprent) parameter).getValue().toString()`
fn const_param_string(ctx: &Ctx, params: &[ExprId], index: usize) -> Result<String> {
  let p = *params.get(index).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index, params.len())))?;
  let c = ctx.e(p)?.as_const().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?;
  Ok(match &c.value {
    crate::structs::consts::ConstValue::Str(s) => s.to_string(),
    crate::structs::consts::ConstValue::Int(i) => i.to_string(),
    crate::structs::consts::ConstValue::Long(l) => l.to_string(),
    crate::structs::consts::ConstValue::Float(f) => crate::util::java_fmt::float_to_string(*f),
    crate::structs::consts::ConstValue::Double(d) => crate::util::java_fmt::double_to_string(*d),
    crate::structs::consts::ConstValue::None => return Err(DecompError::null("null constant value")),
  })
}

/// `KotlinWriter.stringifyReference(indent, node, bytecode, receiver)`
pub fn stringify_reference(ctx: &mut Ctx, indent: i32, node: NodeId, bytecode: Option<&crate::util::OffsetSet>, receiver: Option<ExprId>) -> Result<Option<TextBuffer>> {
  // Attempt to extract the real reference from <init>
  let wrapper = ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("reference class without wrapper"))?;
  let init = match ctx.wrapper(wrapper)?.get_method_wrapper("<init>", if receiver.is_some() { "(Ljava/lang/Object;)V" } else { "()V" }) {
    Some(i) => i,
    None => return Ok(None),
  };

  // the constructor of the reference class (possibly of another top-level class)
  let refs = in_node_arena(ctx, node, |ctx| -> Result<Option<(String, String, String)>> {
    let root = ctx.method(init)?.root.ok_or_else(|| DecompError::null("constructor without body"))?;
    let first = ctx.first(root)?;
    let exprents = match &ctx.s(first)?.exprents {
      Some(e) if e.len() == 1 => e.clone(),
      _ => return Ok(None),
    };

    let super_call = *exprents.first().ok_or_else(|| DecompError::index("Index 0 out of bounds"))?;
    let parameters = ctx.e(super_call)?.as_invocation().map(|i| i.lst_parameters.clone()).ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?;

    let mut parameter_index = if receiver.is_none() { 1 } else { 2 };
    let class_ref = const_param_string(ctx, &parameters, parameter_index)?;
    parameter_index += 1;
    let method_ref = const_param_string(ctx, &parameters, parameter_index)?;
    parameter_index += 1;
    let method_and_desc = const_param_string(ctx, &parameters, parameter_index)?;
    Ok(Some((class_ref, method_ref, method_and_desc)))
  })?;
  let (class_ref, method_ref, method_and_desc) = match refs {
    Some(r) => r,
    None => return Ok(None),
  };

  let mut buf = TextBuffer::new();
  buf.add_bytecode_mapping_set(bytecode);

  let cl = decompiler_context::struct_context().and_then(|c| c.get_class(&class_ref));

  let desc = method_and_desc.get(method_ref.len()..).ok_or_else(|| DecompError::index("String index out of range"))?.to_string();

  if method_ref == "<init>" {
    buf.append("::");
    let class_type = VarType::from_signature_cl(&class_ref, true)?;
    let s = ktypes::get_kotlin_type(ctx, Some(&class_type))?;
    buf.append_method(&s, false, &class_ref, &method_ref, &desc);
    return Ok(Some(buf));
  }

  if let Some(r) = receiver {
    let t = expr_to_java(ctx, r, indent)?;
    buf.append_buffer(t)?;
  } else {
    // Add class name, unless it is top-level
    let top_level = match &cl {
      Some(c) => matches!(kstruct::kelement_of_class(c).as_deref(), Some(KElement::File(_))),
      None => false,
    };
    if !top_level {
      let class_type = VarType::from_signature_cl(&class_ref, true)?;
      let s = ktypes::get_kotlin_type(ctx, Some(&class_type))?;
      text_types::append_type_name_str(ctx, &mut buf, &s, &class_type)?;
    }
  }

  buf.append("::");
  buf.append_method(&method_ref, false, &class_ref, &method_ref, &desc);
  Ok(Some(buf))
}

//TODO pull this into main class definition
/// `KotlinWriter.writeAnnotationDefinition(node, buffer, indent, ktData)`
fn write_annotation_definition(ctx: &mut Ctx, node: NodeId, buffer: &mut TextBuffer, indent: i32) -> Result<()> {
  let wrapper = ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("class without wrapper"))?;
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();

  let runtime_annotations = cl.attributes.runtime_visible_annotations().ok_or_else(|| DecompError::null("annotation class without runtime visible annotations"))?;
  let removed = Target::Class(&cl).removed_annotations();
  let repeatable = runtime_annotations.iter().enumerate().find(|(i, a)| !removed.contains(i) && a.class_name == REPEATABLE_ANN_NAME).map(|(i, a)| (i, a.clone()));

  let mut repeatable_container: Option<String> = None;

  if let Some((i, a)) = repeatable {
    repeatable_container = Some(match a.par_values.first() {
      Some(crate::structs::annotation::AnnotationValue::Class { value }) => value.clone(),
      Some(crate::structs::annotation::AnnotationValue::Const { value: crate::structs::consts::ConstValue::Str(s), .. }) => s.to_string(),
      Some(_) => return Err(DecompError::class_cast("the Repeatable value is no ConstExprent")),
      None => return Err(DecompError::index("Index 0 out of bounds for length 0")),
    });
    // runtimeAnnotations.getAnnotations().remove(repeatableAnnotation)
    let mut removed = removed;
    removed.push(i);
    cl.plugin_data.put(kstruct::REMOVED_ANNOTATIONS_KEY, Arc::new(removed));
  }

  append_annotations(ctx, buffer, indent, Target::Class(&cl), -1)?;
  append_jvm_annotations(ctx, buffer, indent, Target::Class(&cl), true, false, &cl, anno::CLASS_TYPE_PARAMETER)?;

  buffer.append_indent(indent);
  append_modifiers(buffer, cl.access_flags, CLASS_ALLOWED, true, CLASS_EXCLUDED);

  let class_type = VarType::from_signature_cl(&cl.qualified_name, true)?;

  let s = ktypes::get_kotlin_type_outer(ctx, Some(&class_type), false)?;
  buffer.append("annotation class ").append(&s).append("(").append_line_separator();

  if let Some(primary) = kstruct::primary_constructor(&cl) {
    if let KElement::Constructor(primary) = &*primary {
      let map = DefaultArgsMap::of(ctx, wrapper, &primary.default_args, &primary.parameters)?;

      let mut first = true;
      for (i, param) in primary.parameters.iter().enumerate() {
        if !first {
          buffer.append(",").append_line_separator();
        }
        first = false;
        let t = stringify_type(ctx, &param.type_, indent + 1)?;
        buffer
          .append_indent(indent + 1)
          .append("val ")
          .append(&to_valid_kotlin_identifier(Some(&param.name)).unwrap_or_default())
          .append(": ")
          .append_buffer(t)?;

        if DECLARES_DEFAULT_VALUE.get(param.flags) {
          let d = map.to_java(ctx, i, indent + 1)?;
          buffer.append_buffer(d)?;
        }
      }
    } else {
      return Err(DecompError::class_cast("primary constructor is no KConstructor"));
    }
  }

  buffer.append_line_separator().append_indent(indent).append(")");

  let mut appended = false;

  let mut inner_buffer = TextBuffer::new();

  let mut first = true;
  for inner in ctx.node(node)?.nested.clone() {
    if ctx.node(inner)?.type_ == NodeType::Member {
      if Some(&ctx.node(inner)?.class_struct.qualified_name) == repeatable_container.as_ref() {
        // Skip the container class
        continue;
      }

      if !first || appended {
        inner_buffer.append_line_separator();
      }
      first = false;

      write_class(ctx, inner, &mut inner_buffer, indent + 1)?;
      appended = true;
    }
  }

  if appended {
    buffer.append(" {").append_line_separator().append_buffer(inner_buffer)?.append_indent(indent).append("}");
  }

  buffer.append_line_separator();
  Ok(())
}

/// `KotlinWriter.writeClassDefinition(node, buffer, indent, ktData, kotlinFlags)`
fn write_class_definition(ctx: &mut Ctx, node: NodeId, buffer: &mut TextBuffer, indent: i32, kt_data: Option<&KElement>, kotlin_flags: i32) -> Result<()> {
  if ctx.node(node)?.type_ == NodeType::Anonymous {
    let cls = match kt_data {
      Some(KElement::Class(cls)) => cls,
      _ => return Err(DecompError::illegal_state("Anonymous class does not have Class Kotlin metadata")),
    };

    buffer.append("object");

    let mut first = true;
    for supertype in &cls.proto.supertype {
      let k_type = kstruct::KType::from(supertype, cls.resolver()?)?;
      if k_type.var_type == VARTYPE_OBJECT {
        // skip Any / Object supertype
        continue;
      }

      if first {
        buffer.append(" : ");
        first = false;
      } else {
        buffer.append(", ");
      }

      let s = stringify_type(ctx, &k_type, indent)?;
      buffer.append_buffer(s)?;
    }

    return Ok(());
  }

  let wrapper = ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("class without wrapper"))?;
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();

  let flags = if ctx.node(node)?.type_ == NodeType::Root { cl.access_flags } else { ctx.node(node)?.access };
  let is_deprecated = cl.attributes.deprecated();
  let is_enum = decompiler_context::get_option(prefs::DECOMPILE_ENUM) && (flags & ACC_ENUM) != 0;
  let is_interface = (flags & ACC_INTERFACE) != 0;
  let is_annotation = (flags & ACC_ANNOTATION) != 0;

  if is_deprecated && !contains_deprecated_annotation(&cl.attributes) {
    append_deprecation(buffer, indent);
  }

  if let Some(interceptor) = decompiler_context::pool_interceptor() {
    let old_name = interceptor.get_old_name(&cl.qualified_name);
    append_rename_comment(ctx, buffer, old_name.as_deref(), MType::Class, indent)?;
  }

  if let Some(jp) = javadoc_provider() {
    append_javadoc(buffer, jp.get_class_doc(&cl).as_deref(), indent);
  }

  append_annotations(ctx, buffer, indent, Target::Class(&cl), -1)?;
  append_jvm_annotations(ctx, buffer, indent, Target::Class(&cl), is_interface, false, &cl, anno::CLASS_TYPE_PARAMETER)?;

  buffer.append_indent(indent);

  if VISIBILITY.get(kotlin_flags) != Some(Visibility::Public) || decompiler_context::get_option(SHOW_PUBLIC_VISIBILITY) {
    append_visibility(buffer, VISIBILITY.get(kotlin_flags))?;
  }

  if IS_EXPECT_CLASS.get(kotlin_flags) {
    buffer.append("expect ");
  }

  buffer.append(match MODALITY.get(kotlin_flags).ok_or_else(|| DecompError::null("unknown modality"))? {
    Modality::Final => {
      if is_interface {
        "final "
      } else {
        ""
      }
    }
    Modality::Open => {
      if is_interface {
        ""
      } else {
        "open "
      }
    }
    Modality::Abstract => {
      if is_interface {
        ""
      } else {
        "abstract "
      }
    }
    Modality::Sealed => "sealed ",
  });

  if IS_EXTERNAL_CLASS.get(kotlin_flags) {
    buffer.append("external ");
  }
  if IS_INNER.get(kotlin_flags) {
    buffer.append("inner ");
  }
  if IS_FUN_INTERFACE.get(kotlin_flags) {
    buffer.append("fun ");
  }
  if IS_VALUE_CLASS.get(kotlin_flags) {
    buffer.append("value ");
  }
  if IS_DATA.get(kotlin_flags) {
    buffer.append("data ");
  }

  let kind = CLASS_KIND.get(kotlin_flags);
  if is_enum {
    buffer.append("enum class");
  } else if is_interface {
    buffer.append("interface");
  } else if is_annotation {
    buffer.append("annotation class");
  } else if kind == Some(ClassKind::Object) {
    buffer.append("object");
  } else if kind == Some(ClassKind::CompanionObject) {
    buffer.append("companion object");
  } else {
    buffer.append("class");
  }

  let simple_name = ctx.node(node)?.simple_name.clone();
  let is_default_companion = kind == Some(ClassKind::CompanionObject) && simple_name.as_deref().ok_or_else(|| DecompError::null("class without simple name"))? == "Companion";
  if !is_default_companion {
    buffer.append(" ").append(&to_valid_kotlin_identifier(simple_name.as_deref()).unwrap_or_else(|| "null".to_string()));
  }

  let mut descriptor = cl.signature().map(|s| (*s).clone());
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

  buffer.push_newline_group(indent, 1);

  let mut appended_colon = false;
  let wrote_supertype = match kstruct::primary_constructor(&cl).as_deref() {
    Some(KElement::Constructor(c)) => members::write_primary_constructor(ctx, c, wrapper, buffer, indent)?,
    _ => false,
  };
  if wrote_supertype {
    appended_colon = true;
  } else if !is_enum && !is_interface {
    if let Some(sc) = &cl.super_class {
      let supertype = VarType::from_signature_cl(sc.get_string(), true)?;
      if supertype != VARTYPE_OBJECT {
        buffer.append_possible_newline_str(" ");
        buffer.append(": ");
        let t = match &descriptor {
          None => supertype,
          Some(d) => d.superclass.clone().ok_or_else(|| DecompError::null("signature without superclass"))?,
        };
        let s = type_names::get_cast_type_name(ctx, &t, true)?;
        buffer.append(&s);
        appended_colon = true;
      }
    }
  }

  if !is_annotation {
    let interfaces = cl.get_interfaces().to_vec();
    for i in 0..interfaces.len() {
      if !appended_colon {
        buffer.append(" :");
        appended_colon = true;
      } else {
        buffer.append(",");
      }
      buffer.append_possible_newline_str(" ");

      match &descriptor {
        None => {
          let name = cl.get_interface(i).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
          let s = type_names::get_cast_type_name(ctx, &VarType::from_signature_cl(name, true)?, true)?;
          buffer.append(&s);
        }
        Some(d) => {
          if d.superinterfaces.len() > i {
            let t = d.superinterfaces.get(i).cloned().ok_or_else(|| DecompError::index("superinterface"))?;
            let s = type_names::get_cast_type_name(ctx, &t, true)?;
            buffer.append(&s);
          }
        }
      }
    }
  }

  buffer.pop_newline_group()?;
  Ok(())
}

/// `KotlinWriter.writeField(buffer, indent, fd, wrapper)` (enum constants)
fn write_enum_field(ctx: &mut Ctx, buffer: &mut TextBuffer, indent: i32, fd: &StructField, wrapper: WrapperId) -> Result<()> {
  let mut field_buffer = TextBuffer::new();
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
  write_field(ctx, wrapper, &cl, fd, &mut field_buffer, indent)?;
  let initializer = if fd.has_modifier(ACC_STATIC) { "<clinit> ()V" } else { "<init> ()V" };
  buffer.append_buffer_with(field_buffer, Some(&cl.qualified_name), Some(initializer))?;
  Ok(())
}

/// `KotlinWriter.writeField(wrapper, cl, fd, buffer, indent)`
pub fn write_field(ctx: &mut Ctx, wrapper: WrapperId, cl: &StructClass, fd: &StructField, buffer: &mut TextBuffer, indent: i32) -> Result<()> {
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

  if let Some(jp) = javadoc_provider() {
    append_javadoc(buffer, jp.get_field_doc(cl, fd).as_deref(), indent);
  }
  append_annotations(ctx, buffer, indent, Target::Field(fd), anno::FIELD)?;

  let is_in_file = matches!(kstruct::kelement_of_class(cl).as_deref(), Some(KElement::File(_)));
  append_jvm_annotations(ctx, buffer, indent, Target::Field(fd), is_interface, is_in_file, cl, anno::FIELD)?;

  buffer.append_indent(indent);

  if !fd.has_modifier(ACC_FINAL) && !fd.has_modifier(ACC_STATIC) && !fd.has_modifier(ACC_PRIVATE) {
    buffer.append("open ");
  }

  if !is_enum {
    append_modifiers(buffer, fd.access_flags, FIELD_ALLOWED, is_interface, FIELD_EXCLUDED);
  }

  let field_type = VarType::from_signature(&fd.descriptor)?;
  let mut descriptor = fd.signature().map(|s| (*s).clone());
  if let Some(d) = descriptor.as_mut() {
    d.verify_type(cl.signature().as_deref(), &field_type);
    fd.set_signature(Some(d.clone()));
  }
  let declared_type = match &descriptor {
    Some(d) => d.type_.clone(),
    None => field_type.clone(),
  };

  if !is_enum {
    let s = type_names::get_cast_type_name(ctx, &declared_type, true)?;
    buffer.append(&s);
    buffer.append_char(' ');
  }

  buffer.append(&name);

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
        let t = expr_to_java(ctx, init, indent)?;
        buffer.append_buffer(t)?;
      } else {
        buffer.append(" = ");

        if matches!(ctx.e(init)?.kind, ExprKind::Const(_)) {
          helpers::adjust_const_type(ctx, init, &field_type)?;
        }

        // FIXME: special case field initializer. Can map to more than one methodSupplier (constructor) and bytecode instruction.
        expr_output::get_casted_exprent_simple(ctx, init, &declared_type, buffer, indent, false)?;
      }
    }
    None => {
      if fd.has_modifier(ACC_FINAL) && fd.has_modifier(ACC_STATIC) {
        if let Some(index) = fd.attributes.constant_value() {
          let constant = cl.pool().get_primitive_constant(index)?;
          buffer.append(" = ");
          let c = crate::modules::decompiler::exps::constructors::new_const(ctx, field_type.clone(), constant.value.clone(), None)?;
          let t = expr_to_java(ctx, c, indent)?;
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

/// `KotlinWriter.writeMethod(node, mt, methodIndex, buffer, indent)`
pub fn write_method(ctx: &mut Ctx, node: NodeId, mt: &Arc<StructMethod>, method_index: usize, buffer: &mut TextBuffer, indent: i32) -> Result<bool> {
  let wrapper = ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("class without wrapper"))?;
  // Get methodSupplier by index, this keeps duplicate methods (with the same key) separate
  let method_wrapper = *ctx.wrapper(wrapper)?.methods.get(method_index).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", method_index)))?;

  let outer_wrapper = ctx.cur.method;
  ctx.cur.method = Some(method_wrapper);

  let r = write_method_inner(ctx, node, wrapper, method_wrapper, mt, buffer, indent);

  ctx.cur.method = outer_wrapper;

  // save total lines
  // TODO: optimize
  //tracer.setCurrentSourceLine(buffer.countLines(start_index_method));

  Ok(!r?)
}

fn write_method_inner(ctx: &mut Ctx, node: NodeId, wrapper: WrapperId, method_wrapper: MethodId, mt: &Arc<StructMethod>, buffer: &mut TextBuffer, indent: i32) -> Result<bool> {
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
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

  let mut name = mt.name.to_string();
  let interceptor = decompiler_context::pool_interceptor();
  if let Some(i) = &interceptor {
    if let Some(new_name) = i.get_name(&format!("{} {} {}", cl.qualified_name, mt.name, mt.descriptor)) {
      name = new_name.split(' ').nth(1).unwrap_or("").to_string();
    }
  }

  if let Some(i) = &interceptor {
    let old_name = i.get_old_name(&format!("{} {} {}", cl.qualified_name, name, mt.descriptor));
    append_rename_comment(ctx, buffer, old_name.as_deref(), MType::Method, indent)?;
  }

  let is_bridge = (flags & ACC_BRIDGE) != 0;
  if is_bridge {
    append_comment(buffer, "bridge methodSupplier", indent);
  }

  if decompiler_context::get_option(prefs::DECOMPILER_COMMENTS) && ctx.method(method_wrapper)?.add_error_comment || ctx.method(method_wrapper)?.comment_lines.is_some() {
    if ctx.method(method_wrapper)?.add_error_comment {
      for s in get_error_comment() {
        ctx.method_mut(method_wrapper)?.add_comment(&s);
      }
    }

    let lines: Vec<String> = ctx.method(method_wrapper)?.comment_lines.as_ref().map(|c| c.iter().cloned().collect()).unwrap_or_default();
    for s in lines {
      buffer.append_indent(indent).append(&format!("// {}", s)).append_line_separator();
    }
  }

  if let Some(jp) = javadoc_provider() {
    append_javadoc(buffer, jp.get_method_doc(&cl, mt).as_deref(), indent);
  }

  append_annotations(ctx, buffer, indent, Target::Method(mt), anno::METHOD_RETURN_TYPE)?;

  let node_cs = ctx.node(node)?.class_struct.clone();
  let is_in_file = matches!(kstruct::kelement_of_class(&node_cs).as_deref(), Some(KElement::File(_)));
  append_jvm_annotations(ctx, buffer, indent, Target::Method(mt), is_interface, is_in_file, &cl, anno::METHOD_RETURN_TYPE)?;

  buffer.append_indent(indent);

  let node_type = ctx.node(node)?.type_;
  if name == INIT_NAME {
    if node_type == NodeType::Anonymous {
      name = String::new();
      d_init = true;
    } else {
      name = ctx.node(node)?.simple_name.clone().unwrap_or_else(|| "null".to_string());
      init = true;
    }
  } else if name == CLINIT_NAME {
    name = String::new();
    cl_init = true;
  }

  let mut did_override = false;
  if mt.name != INIT_NAME && mt.name != CLINIT_NAME && !mt.has_modifier(ACC_STATIC) && !mt.has_modifier(ACC_PRIVATE) {
    // Search superclasses for methods that match the name and descriptor of this one.
    // Make sure not to search the current class otherwise it will return the current methodSupplier itself!
    // TODO: record overrides
    let is_override = super::kutils::search_for_method(Some(&cl), &mt.name, &md, false)?;
    if is_override {
      buffer.append("override ");
      did_override = true;
      if mt.has_modifier(ACC_ABSTRACT) {
        buffer.append("abstract ");
      }
      if mt.has_modifier(ACC_FINAL) {
        buffer.append("final ");
      }
    }
  }

  if !did_override
    && !mt.has_modifier(ACC_FINAL)
    && !mt.has_modifier(ACC_PRIVATE)
    && !mt.has_modifier(ACC_STATIC)
    && !is_interface
    && !is_annotation
    && !is_enum
    && !cl.has_modifier(ACC_FINAL)
  {
    buffer.append(if mt.has_modifier(ACC_ABSTRACT) { "abstract " } else { "open " });
  }

  if !d_init {
    buffer.append("fun ");
  }

  let mut descriptor: Option<GenericMethodDescriptor> = mt.signature().map(|s| (*s).clone());
  if let Some(d) = descriptor.as_mut() {
    let mut params: Vec<VarType> = mt.method_descriptor()?.params.to_vec();
    if (ctx.node(node)?.access & ACC_ENUM) != 0 && init {
      // Signatures skip enum parameters, the checker must as well
      if params.len() < 2 {
        return Err(DecompError::index("Index 0 out of bounds for length 0"));
      }
      params.remove(0);
      params.remove(0);
    }

    let mut exceptions: Vec<VarType> = Vec::new();
    if let Some(attr) = mt.attributes.exceptions() {
      for idx in attr {
        let name = node_cs.pool().get_primitive_constant(*idx)?.get_string().to_string();
        exceptions.push(VarType::from_signature_cl(&name, true)?);
      }
    }

    let class_sig = if (mt.access_flags & ACC_STATIC) == 0 { node_cs.signature() } else { None };
    let mut checker: Option<GenericsChecker> = None;
    if let Some(class_sig) = class_sig {
      let mut c = class_sig.get_checker();

      let mut current_parent = ctx.node(node)?.parent;
      let mut guard = 0usize;
      while let Some(p) = current_parent {
        guard += 1;
        if guard > ctx.nodes.len() + 1 {
          return Err(DecompError::illegal_state("cyclic class nodes"));
        }
        if let Some(parent_signature) = ctx.node(p)?.class_struct.signature() {
          c = c.copy_parent(&parent_signature.get_checker());
        }

        current_parent = ctx.node(p)?.parent;
      }
      checker = Some(c);
    }

    d.verify_types(checker.as_ref(), &params, &mt.method_descriptor()?.ret, &exceptions)?;
    mt.set_signature(Some(d.clone()));
  }

  let throws_exceptions = false;
  let mut param_count = 0;

  if !cl_init && !d_init {
    let this_var = !mt.has_modifier(ACC_STATIC);

    let mut index: i32 = if is_enum && init { 3 } else if this_var { 1 } else { 0 };
    let mut start: usize = if is_enum && init { 2 } else { 0 };

    if let Some(d) = &descriptor {
      if !d.type_parameters.is_empty() {
        append_type_parameters(ctx, buffer, &d.type_parameters, &d.type_parameter_bounds)?;
        buffer.append_char(' ');
      }
    }

    let vp = ctx.method(method_wrapper)?.varproc;

    // TODO: More robust checks for extension functions
    let varproc_name = ctx.varproc(vp)?.get_var_name(VarVersionPair::new(index, 0)).cloned();
    let extension = varproc_name.as_deref().is_some_and(|n| n.starts_with("$this$"));

    if extension {
      let param_type = match &descriptor {
        Some(d) if !d.parameter_types.is_empty() => d.parameter_types.first().cloned().ok_or_else(|| DecompError::index("Index 0 out of bounds"))?,
        _ => md.params.first().cloned().ok_or_else(|| DecompError::array_index(0, 0))?,
      };
      let mut type_name = ktypes::get_kotlin_type(ctx, Some(&param_type))?;
      let is_nullable = process_parameter_annotations(ctx, buffer, mt, 0)?;

      if ktypes::is_function_type(&param_type)? {
        // Extension functions always need parentheses for function types as the receiver
        type_name = format!("({})", type_name);
      }

      buffer.append(&type_name);

      if is_nullable {
        buffer.append_char('?');
      }

      buffer.append(".");

      param_count += 1;
      start += 1;
      index += param_type.stack_size;
    }

    buffer.append(&to_valid_kotlin_identifier(Some(&name)).unwrap_or_default());
    buffer.append_char('(');

    let mask = ctx.method(method_wrapper)?.synth_parameters.clone();

    let is_visible = |i: usize| -> Result<bool> {
      match &mask {
        None => Ok(true),
        Some(m) => Ok(m.get(i).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i, m.len())))?.is_none()),
      }
    };

    let mut last_visible_parameter_index: i64 = -1;
    for i in 0..md.params.len() {
      if is_visible(i)? {
        last_visible_parameter_index = i as i64;
      }
    }
    if last_visible_parameter_index != -1 {
      buffer.push_newline_group(indent, 1);
      buffer.append_possible_newline();
    }

    let method_parameters = if decompiler_context::get_option(prefs::USE_METHOD_PARAMETERS) { mt.attributes.method_parameters().map(|v| v.to_vec()) } else { None };

    let has_descriptor = descriptor.is_some();
    //mask should now have the Outer.this in it... so this *shouldn't* be necessary.
    //if (init && !isEnum && ((classStruct.access & CodeConstants.ACC_STATIC) == 0) && classStruct.type == ClassNode.CLASS_MEMBER)
    //    index++;

    let mut first = true;
    buffer.push_newline_group(indent, 0);
    for i in start..md.params.len() {
      let mut parameter_type = match &descriptor {
        Some(d) if has_descriptor && (param_count as usize) < d.parameter_types.len() => d.parameter_types.get(param_count as usize).cloned().ok_or_else(|| DecompError::index("parameter type"))?,
        _ => md.params.get(i).cloned().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?,
      };
      if is_visible(i)? {
        if !first {
          buffer.append(",");
          buffer.append_possible_newline_str(" ");
        }
        first = false;

        // @PAnn vararg? pName: pTy
        let nullable = process_parameter_annotations(ctx, buffer, mt, param_count as usize)?;

        let is_var_arg = i as i64 == last_visible_parameter_index && mt.has_modifier(ACC_VARARGS) && parameter_type.array_dim > 0;
        if is_var_arg {
          buffer.append("vararg ");
        }

        let mut parameter_name: Option<String> = match &method_parameters {
          Some(mp) if i < mp.len() => mp.get(i).and_then(|p| p.name.clone()),
          _ => ctx.varproc(vp)?.get_var_name(VarVersionPair::new(index, 0)).cloned(),
        };

        if (flags & (ACC_ABSTRACT | ACC_NATIVE)) != 0 {
          let mstruct = ctx.method(method_wrapper)?.method_struct.clone();
          let new_parameter_name = ctx.variable_namer(&mstruct).rename_abstract_parameter(parameter_name.as_deref(), index);
          let new_parameter_name = new_parameter_name.ok_or_else(|| DecompError::null("renamed abstract parameter name"))?;
          parameter_name = if Some(&new_parameter_name) != parameter_name.as_ref() {
            Some(new_parameter_name)
          } else {
            match decompiler_context::struct_context() {
              Some(sctx) => {
                let idx = index - if (flags & ACC_STATIC) == 0 { 1 } else { 0 };
                sctx.rename_abstract_parameter_opt(&mstruct.class_qualified_name, &mt.name, &mt.descriptor, idx.max(0) as usize, parameter_name.as_deref())
              }
              None => parameter_name,
            }
          };
        }

        let parameter_name = to_valid_kotlin_identifier(parameter_name.as_deref());

        buffer.append(&parameter_name.unwrap_or_else(|| format!("param{}", index))); // null iff decompiled with errors
        buffer.append(": ");

        match &method_parameters {
          Some(mp) if i < mp.len() => {
            let access_flags = mp.get(i).map(|p| p.access_flags).unwrap_or(0);
            append_modifiers(buffer, access_flags, ACC_FINAL, is_interface, 0);
          }
          _ => {
            if ctx.varproc(vp)?.get_var_final(VarVersionPair::new(index, 0)) == FinalType::ExplicitFinal {
              buffer.append("final ");
            }
          }
        }

        if is_var_arg {
          parameter_type = parameter_type.decrease_array_dim();
        }
        let mut type_name = ktypes::get_kotlin_type(ctx, Some(&parameter_type))?;

        if ktypes::is_function_type(&parameter_type)? && nullable {
          type_name = format!("({})", type_name);
        }

        buffer.append(&type_name);

        if nullable {
          buffer.append("?");
        }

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

    let ret_type = match &descriptor {
      None => md.ret.clone(),
      Some(d) => d.return_type.clone(),
    };
    if !init && !ret_type.higher_equal_in_lattice_than(&VARTYPE_VOID) {
      buffer.append(": ");
      let mut ret = ktypes::get_kotlin_type(ctx, Some(&ret_type))?;
      if ktypes::is_function_type(&ret_type)? && is_nullable(&mt.attributes) {
        ret = format!("({})", ret);
      }
      buffer.append(&ret);
      if is_nullable(&mt.attributes) {
        buffer.append("?");
      }
    }
  }

  if (flags & (ACC_ABSTRACT | ACC_NATIVE)) != 0 {
    // native or abstract methodSupplier (explicit or interface)
    buffer.append_line_separator();
  } else {
    if !cl_init && !d_init {
      buffer.append_char(' ');
    }

    let hide_if_init = cl_init || d_init || hide_constructor(ctx, node, init, throws_exceptions, param_count, flags)?;

    hide_method = !write_method_body(ctx, &cl, method_wrapper, buffer, indent, hide_if_init)?;
  }

  Ok(hide_method)
}

/// `KotlinWriter.writeMethodBody(cl, methodWrapper, buffer, indent, hideIfInit)`
pub fn write_method_body(ctx: &mut Ctx, cl: &StructClass, method_wrapper: MethodId, buffer: &mut TextBuffer, indent: i32, hide_if_init: bool) -> Result<bool> {
  let mut hide_method = true;
  let mt = ctx.method(method_wrapper)?.method_struct.clone();

  buffer.append_char('{').append_line_separator();

  let root = ctx.method(method_wrapper)?.root;

  if let (Some(root), true) = (root, ctx.method(method_wrapper)?.decompile_error.is_none()) {
    // check for existence
    let r = (|| -> Result<()> {
      // Avoid generating imports for ObjectMethods during root.toJava(...)
      if !record_helper::is_hidden_record_method(ctx, cl, &mt, root)? {
        let mut code = stat_to_java(ctx, root, indent + 1)?;
        code.add_bytecode_mapping_set(super::kutils::dummy_exit_bytecode(ctx, root)?.as_ref());
        hide_method = code.length() == 0 && hide_if_init;
        buffer.append_buffer_with(code, Some(&cl.qualified_name), Some(&make_unique_key(&mt.name, &mt.descriptor)))?;
      }
      Ok(())
    })();
    if let Err(t) = r {
      if is_cancelled(&t) {
        return Err(t);
      }
      let message = format!("Method {} {} in class {} couldn't be written.", mt.name, mt.descriptor, cl.qualified_name);
      decompiler_context::log_err(&message, Severity::Warn, &t);
      ctx.method_mut(method_wrapper)?.decompile_error = Some(t);
    }
  }

  if ctx.method(method_wrapper)?.decompile_error.is_some() {
    dump_error(ctx, buffer, method_wrapper, indent + 1)?;
  }
  buffer.append_indent(indent).append_char('}').append_line_separator();
  Ok(!hide_method)
}

/// `KotlinWriter.dumpError(buffer, wrapper, indent)`: the bytecode without exception handlers.
pub fn dump_error(ctx: &mut Ctx, buffer: &mut TextBuffer, wrapper: MethodId, indent: i32) -> Result<()> {
  class_writer::dump_error_with(ctx, buffer, wrapper, indent, false)
}

/// `KotlinWriter.hideConstructor(node, init, throwsExceptions, paramCount, methodAccessFlags)`
fn hide_constructor(ctx: &Ctx, node: NodeId, init: bool, throws_exceptions: bool, param_count: i32, method_access_flags: i32) -> Result<bool> {
  if !init || throws_exceptions || param_count > 0 || !decompiler_context::get_option(prefs::HIDE_DEFAULT_CONSTRUCTOR) {
    return Ok(false);
  }

  let wrapper = ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("class without wrapper"))?;
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();

  let class_access_flags = if ctx.node(node)?.type_ == NodeType::Root { cl.access_flags } else { ctx.node(node)?.access };
  let is_enum = cl.has_modifier(ACC_ENUM) && decompiler_context::get_option(prefs::DECOMPILE_ENUM);

  // default constructor requires same accessibility flags. Exception: enum constructor which is always private
  if !is_enum && ((class_access_flags & ACCESSIBILITY_FLAGS) != (method_access_flags & ACCESSIBILITY_FLAGS)) {
    return Ok(false);
  }

  let mut count = 0;
  for mt in kstruct::class_methods(&cl) {
    if mt.name == INIT_NAME {
      count += 1;
      if count > 1 {
        return Ok(false);
      }
    }
  }

  Ok(true)
}

fn append_comment(buffer: &mut TextBuffer, comment: &str, indent: i32) {
  buffer.append_indent(indent).append("// $VF: ").append(comment).append_line_separator();
}

/// `KotlinWriter.appendJavadoc(buffer, javaDoc, indent)`
fn append_javadoc(buffer: &mut TextBuffer, java_doc: Option<&str>, indent: i32) {
  let java_doc = match java_doc {
    Some(d) => d,
    None => return,
  };
  buffer.append_indent(indent).append("/**").append_line_separator();
  for s in java_split(java_doc, '\n') {
    buffer.append_indent(indent).append(" * ").append(s).append_line_separator();
  }
  buffer.append_indent(indent).append(" */").append_line_separator();
}

/// `KotlinWriter.appendAnnotations(buffer, indent, mb, targetType)`
pub fn append_annotations(ctx: &mut Ctx, buffer: &mut TextBuffer, indent: i32, mb: Target<'_>, target_type: i32) -> Result<()> {
  let mut filter: HashSet<String> = HashSet::new();
  let removed = mb.removed_annotations();

  for visible in [true, false] {
    let list = match mb.attrs().annotations(visible) {
      Some(l) => l,
      None => continue,
    };
    for (i, annotation) in list.iter().enumerate() {
      if visible && removed.contains(&i) {
        continue;
      }
      if annotation.class_name == "kotlin/Metadata"
        || annotation.class_name == NOT_NULL_ANN_NAME
        || annotation.class_name == NULLABLE_ANN_NAME
        || annotation.class_name == "kotlin/jvm/JvmStatic"
      {
        continue;
      }

      let e = annotation_to_expr(ctx, annotation)?;
      let k_annotation = expr::k_annotation_from(ctx, e, None)?;

      let text = expr_to_java(ctx, k_annotation, indent)?.convert_to_string();
      filter.insert(text.clone());
      buffer.append(&text);
      if indent < 0 {
        buffer.append_char(' ');
      } else {
        buffer.append_line_separator();
      }
    }
  }

  append_type_annotations(ctx, buffer, indent, mb, target_type, -1, &filter)
}

/// `KotlinWriter.appendJvmAnnotations(buffer, indent, mb, isInterface, isInFile, pool, targetType)`
pub fn append_jvm_annotations(ctx: &mut Ctx, buffer: &mut TextBuffer, indent: i32, mb: Target<'_>, is_interface: bool, is_in_file: bool, pool_class: &StructClass, target_type: i32) -> Result<()> {
  match target_type {
    anno::METHOD_RETURN_TYPE => {
      if is_interface && !mb.has_modifier(ACC_ABSTRACT) {
        buffer.append_indent(indent).append("@JvmDefault").append_line_separator();
      }
      if mb.has_modifier(ACC_SYNCHRONIZED) {
        buffer.append_indent(indent).append("@Synchronized").append_line_separator();
      }
      if let Some(exceptions) = mb.attrs().exceptions() {
        buffer.append_indent(indent).append("@Throws(");
        buffer.push_newline_group(indent, 1);
        let mut first = true;
        for i in exceptions {
          if !first {
            buffer.append(",").append_possible_newline_str(" ");
          }
          first = false;
          let name = pool_class.pool().get_primitive_constant(*i)?.get_string().to_string();
          buffer.append(&name).append("::class");
        }
        buffer.pop_newline_group()?;
        buffer.append(")").append_line_separator();
      }
    }
    anno::FIELD => {
      // TODO: use site targets
      if mb.has_modifier(ACC_TRANSIENT) {
        buffer.append_indent(indent).append("@Transient").append_line_separator();
      }
      if mb.has_modifier(ACC_VOLATILE) {
        buffer.append_indent(indent).append("@Volatile").append_line_separator();
      }
    }
    anno::CLASS_TYPE_PARAMETER if mb.attrs().record().is_some() => {
      buffer.append_indent(indent).append("@JvmRecord").append_line_separator();
    }
    _ => {}
  }

  if mb.has_modifier(ACC_STATIC) && target_type != anno::CLASS_TYPE_PARAMETER && !is_in_file && !mb.has_modifier(ACC_ENUM) {
    buffer.append_indent(indent).append("@JvmStatic").append_line_separator();
  }
  if mb.has_modifier(ACC_STRICT) {
    buffer.append_indent(indent).append("@Strictfp").append_line_separator();
  }
  if mb.has_modifier(ACC_SYNTHETIC) {
    buffer.append_indent(indent).append("@JvmSynthetic").append_line_separator();
  }
  let _ = ctx;
  Ok(())
}

/// `KotlinWriter.isNullable(mb)`: decided by the first annotation attribute present.
fn is_nullable(attrs: &Attributes) -> bool {
  for visible in [true, false] {
    if let Some(list) = attrs.annotations(visible) {
      return list.iter().any(|a| a.class_name == NULLABLE_ANN_NAME);
    }
  }
  false
}

/// `KotlinWriter.processParameterAnnotations(buffer, mt, param)`: returns whether the parameter is nullable.
fn process_parameter_annotations(ctx: &mut Ctx, buffer: &mut TextBuffer, mt: &StructMethod, param: usize) -> Result<bool> {
  let mut filter: HashSet<String> = HashSet::new();
  let mut ret = false;

  for visible in [true, false] {
    if let Some(annotations) = mt.attributes.parameter_annotations(visible) {
      if let Some(list) = annotations.get(param).cloned() {
        for a in &list {
          if a.class_name == NOT_NULL_ANN_NAME {
            continue;
          } else if a.class_name == NULLABLE_ANN_NAME {
            ret = true;
            continue;
          }
          let text = annotation_data_to_java(ctx, a, -1)?.convert_to_string();
          filter.insert(text.clone());
          buffer.append(&text).append_char(' ');
        }
      }
    }
  }

  append_type_annotations(ctx, buffer, -1, Target::Method(mt), anno::METHOD_PARAMETER, param as i32, &filter)?;
  Ok(ret)
}

/// `KotlinWriter.appendTypeAnnotations(buffer, indent, mb, targetType, index, filter)`
fn append_type_annotations(ctx: &mut Ctx, buffer: &mut TextBuffer, indent: i32, mb: Target<'_>, target_type: i32, index: i32, filter: &HashSet<String>) -> Result<()> {
  for visible in [true, false] {
    let list = match mb.attrs().type_annotations(visible) {
      Some(l) => l,
      None => continue,
    };
    for a in list {
      if a.is_top_level() && a.target_type() == target_type && (index < 0 || a.index() == index) {
        let text = annotation_data_to_java(ctx, &a.annotation, indent)?.convert_to_string();
        if !filter.contains(&text) {
          buffer.append(&text);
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

/// `KotlinWriter.MODIFIERS`
const MODIFIERS: [(i32, &str); 5] = [(ACC_PUBLIC, "public"), (ACC_PROTECTED, "protected"), (ACC_PRIVATE, "private"), (ACC_ABSTRACT, "abstract"), (ACC_NATIVE, "native")];

const CLASS_ALLOWED: i32 = ACC_PROTECTED | ACC_PRIVATE | ACC_ABSTRACT | ACC_STATIC | ACC_STRICT;
const FIELD_ALLOWED: i32 = ACC_PUBLIC | ACC_PROTECTED | ACC_PRIVATE | ACC_STATIC | ACC_FINAL | ACC_TRANSIENT | ACC_VOLATILE;

const CLASS_EXCLUDED: i32 = ACC_ABSTRACT | ACC_STATIC;
const FIELD_EXCLUDED: i32 = ACC_PUBLIC | ACC_STATIC | ACC_FINAL;

const ACCESSIBILITY_FLAGS: i32 = ACC_PUBLIC | ACC_PROTECTED | ACC_PRIVATE;

/// `KotlinWriter.appendModifiers(buffer, flags, allowed, isInterface, excluded)`
fn append_modifiers(buffer: &mut TextBuffer, flags: i32, allowed: i32, is_interface: bool, excluded: i32) {
  let flags = flags & allowed;
  let excluded = if is_interface { excluded } else { 0 };
  for (modifier, name) in MODIFIERS {
    if (flags & modifier) == modifier && (modifier & excluded) == 0 {
      buffer.append(name).append_char(' ');
    }
  }
}

/// `KotlinWriter.appendTypeParameters(buffer, parameters, bounds)`
fn append_type_parameters(ctx: &mut Ctx, buffer: &mut TextBuffer, parameters: &[String], bounds: &[Vec<VarType>]) -> Result<()> {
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
      let s = type_names::get_cast_type_name(ctx, first, true)?;
      buffer.append(&s);
      for b in parameter_bounds.iter().skip(1) {
        buffer.append(" & ");
        let s = type_names::get_cast_type_name(ctx, b, true)?;
        buffer.append(&s);
      }
    }
  }

  buffer.append_char('>');
  Ok(())
}
