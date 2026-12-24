//! Type names on text buffers: `TextBuffer.appendCastTypeName` / `appendTypeName` /
//! `addTypeNameToken` / `addGenericTypeTokens` and `TypeAnnotation.appendCastTypeName`.
//!
//! The Java versions live on `TextBuffer`, which has implicit access to the import collector
//! and the class tree through the decompiler context; here they take the [`Ctx`] explicitly.

use std::collections::VecDeque;
use foldhash::HashSet;
use crate::util::java_chars::JavaUnits;

use crate::code::code_constants::ACC_STATIC;
use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::NodeId;
use crate::modules::decompiler::exps::to_java;
use crate::modules::decompiler::type_names::{self, build_java_class_name};
use crate::structs::annotation::{Annotation, PathKind, PathValue};
use crate::structs::gen::var_type::{CodeType, VarType, WILDCARD_EXTENDS, WILDCARD_NO, WILDCARD_SUPER};
use crate::util::depth;
use crate::util::java_chars::utf16_len;
use crate::util::text_buffer::TextBuffer;

fn len16(s: &str) -> i32 {
  utf16_len(s) as i32
}

/// `buffer.appendCastTypeName(type)`
pub fn append_cast_type_name(ctx: &mut Ctx, buf: &mut TextBuffer, t: &VarType) -> Result<()> {
  let name = type_names::get_cast_type_name(ctx, t, true)?;
  append_cast_type_name_str(ctx, buf, &name, t)
}

/// `buffer.appendCastTypeName(castName, type)`
pub fn append_cast_type_name_str(ctx: &mut Ctx, buf: &mut TextBuffer, cast_name: &str, t: &VarType) -> Result<()> {
  if t.type_ != CodeType::Object {
    buf.append(cast_name);
    return Ok(());
  }
  if t.array_dim > 0 {
    let units: Vec<u16> = cast_name.java_units().collect();
    let suffix = (t.array_dim as usize).saturating_mul(2);
    let cut = units
      .len()
      .checked_sub(suffix)
      .ok_or_else(|| DecompError::index(format!("begin 0, end -{}, length {}", suffix, units.len())))?;
    let name = crate::util::java_chars::string_from_units(units.get(..cut).unwrap_or(&[]));
    let rest = crate::util::java_chars::string_from_units(units.get(cut..).unwrap_or(&[]));
    buf.append_all_classes(&name, t.val());
    let index = buf.length() - len16(&name);
    add_generic_type_tokens(ctx, buf, index, &name, t)?;
    buf.append(&rest);
  } else {
    buf.append_all_classes(cast_name, t.val());
    let index = buf.length() - len16(cast_name);
    add_generic_type_tokens(ctx, buf, index, cast_name, t)?;
  }
  Ok(())
}

/// `buffer.appendTypeName(type)`
pub fn append_type_name(ctx: &mut Ctx, buf: &mut TextBuffer, t: &VarType) -> Result<()> {
  let name = type_names::get_type_name(ctx, t, true)?;
  append_type_name_str(ctx, buf, &name, t)
}

/// `buffer.appendTypeName(name, type)`
pub fn append_type_name_str(ctx: &mut Ctx, buf: &mut TextBuffer, name: &str, t: &VarType) -> Result<()> {
  if t.type_ == CodeType::Object {
    buf.append_all_classes(name, t.val());
    let index = buf.length() - len16(name);
    add_generic_type_tokens(ctx, buf, index, name, t)?;
    return Ok(());
  }
  buf.append(name);
  Ok(())
}

/// `buffer.addTypeNameToken(type, index)`
pub fn add_type_name_token(ctx: &mut Ctx, buf: &mut TextBuffer, t: &VarType, index: i32) -> Result<()> {
  if t.type_ == CodeType::Object {
    let name = type_names::get_type_name(ctx, t, true)?;
    buf.add_all_class_tokens(index, &name, t.val());
    add_generic_type_tokens(ctx, buf, index, &name, t)?;
  }
  Ok(())
}

/// `buffer.addGenericTypeTokens(index, text, type)`
pub fn add_generic_type_tokens(ctx: &mut Ctx, buf: &mut TextBuffer, index: i32, text: &str, t: &VarType) -> Result<()> {
  if !t.is_generic() {
    return Ok(());
  }
  let _g = depth::guard()?;

  // index += text.indexOf("<") + 1
  let lt = text.java_units().position(|c| c == u16::from(b'<')).map(|p| p as i32).unwrap_or(-1);
  let index = index + lt + 1;
  let mut offset = 0i32;
  for arg in t.arguments().to_vec() {
    match &arg {
      None => offset += 1, // skip '?'
      Some(gt) if gt.is_generic() => {
        match gt.wildcard() {
          WILDCARD_EXTENDS => offset += 10, // skip "? extends "
          WILDCARD_SUPER => offset += 8,    // skip "? super "
          _ => {}
        }
        let name = type_names::get_generic_cast_type_name(ctx, gt)?;
        if gt.type_ == CodeType::Object {
          buf.add_all_class_tokens(index + offset, &name, gt.val());
        }
        add_generic_type_tokens(ctx, buf, index + offset, &name, gt)?;
        offset += len16(&name);
      }
      Some(a) => {
        if a.type_ == CodeType::Object {
          add_type_name_token(ctx, buf, a, index + offset)?;
        }
        offset += len16(&type_names::get_cast_type_name(ctx, a, true)?);
      }
    }
    offset += 2; // skip ", "
  }
  Ok(())
}

// ----------------------------------------------------------------------------
// type annotations
// ----------------------------------------------------------------------------

/// One element of the `List<Pair<Queue<PathValue>, AnnotationExprent>>` of a type annotation
/// target; `written` is the `didWriteAlready` flag of the annotation.
#[derive(Debug, Clone)]
pub struct TypeAnnoEntry {
  pub path: VecDeque<PathValue>,
  pub annotation: Annotation,
  pub written: bool,
}

fn is_static_in_context(ctx: &Ctx, node: NodeId, current: Option<NodeId>, outermost: Option<NodeId>) -> Result<bool> {
  // Don't check for parents if there are no non-static members here
  let mut any_static = false;
  let mut o = outermost;
  let mut guard = 0usize;
  while let Some(n) = o {
    let cn = ctx.node(n)?;
    if cn.has_modifier(ACC_STATIC) {
      any_static = true;
    }
    o = cn.parent;
    guard += 1;
    if guard > ctx.nodes.len() + 1 {
      return Err(DecompError::illegal_state("cyclic class nodes"));
    }
  }

  if any_static {
    // If there are any static classes, then we need to check for
    let mut cur = current;
    guard = 0;
    loop {
      if Some(node) == cur {
        return Ok(true);
      }
      let c = cur.ok_or_else(|| DecompError::null("current class node is null"))?;
      cur = ctx.node(c)?.parent;
      if cur.is_none() {
        break;
      }
      guard += 1;
      if guard > ctx.nodes.len() + 1 {
        return Err(DecompError::illegal_state("cyclic class nodes"));
      }
    }
  }

  Ok(ctx.node(node)?.has_modifier(ACC_STATIC))
}

/// `TypeAnnotation.appendCastTypeName(buffer, type, typeAnnotations, filter, vararg, flush)`
pub fn append_cast_type_name_annotated(
  ctx: &mut Ctx,
  buffer: &mut TextBuffer,
  t: &VarType,
  annos: &mut [TypeAnnoEntry],
  filter: &HashSet<String>,
  vararg: bool,
  flush: bool,
) -> Result<()> {
  let _g = depth::guard()?;
  // Before going through the rest of the classes, go through the array. Save the values for later, as we'll need to append them.
  let mut append_buffer = TextBuffer::new();
  if t.array_dim > 0 {
    for i in 0..t.array_dim {
      stepwise_write_annotations(ctx, &mut append_buffer, true, annos, filter, &|v: &PathValue| v.kind == PathKind::DeeperArray)?;

      if i == t.array_dim - 1 && vararg && flush {
        // flush == top level, only check for varargs there
        append_buffer.append("...");
      } else {
        append_buffer.append("[]");
      }
    }
  }

  if t.type_ == CodeType::Object {
    let current_node = ctx.cur.node;
    // Unused getShortName is to make sure that all linked classes here will be properly added to the imports.
    ctx.get_short_name(&build_java_class_name(t.val()))?;

    let string = build_java_class_name(t.val());
    let units: Vec<u16> = string.java_units().collect();
    let dollar = u16::from(b'$');
    let mut full_classes: Vec<String> = Vec::new();
    let mut last = 0usize;

    // Find all the superclass inners
    while let Some(idx) = units.get(last..).and_then(|r| r.iter().position(|&c| c == dollar)) {
      last += idx + 1;
      full_classes.push(crate::util::java_chars::string_from_units(units.get(..last - 1).unwrap_or(&[])));
    }
    full_classes.push(string.clone());

    let outermost_node = ctx.class_node(&string.replace('.', "/"));

    // Find the starting point for the left->right traversal of inner classes, based on whether the current class is static in context or not
    let mut start_idx = 0usize;
    for clazz in full_classes.iter().skip(1) {
      match ctx.class_node(&clazz.replace('.', "/")) {
        Some(node) if is_static_in_context(ctx, node, current_node, outermost_node)? => start_idx += 1,
        _ => break,
      }
    }

    for (i, clazz) in full_classes.iter().enumerate() {
      // Try to find the name, if the node exists use that, otherwise just use the descriptor
      let name = match ctx.class_node(&clazz.replace('.', "/")) {
        Some(node) => ctx.node(node)?.simple_name.clone().ok_or_else(|| DecompError::null("class node without simple name"))?,
        None => {
          let cu: Vec<u16> = clazz.java_units().collect();
          let begin = cu.iter().rposition(|&c| c == u16::from(b'.')).map(|p| p + 1).unwrap_or(0);
          let end = match cu.iter().position(|&c| c == dollar) {
            Some(p) if p > 0 => p,
            _ => cu.len(),
          };
          if begin > end {
            return Err(DecompError::index(format!("begin {}, end {}, length {}", begin, end, cu.len())));
          }
          crate::util::java_chars::string_from_units(cu.get(begin..end).unwrap_or(&[]))
        }
      };

      if i > 0 {
        buffer.append(".");
      }

      // If we're past the point of being allowed to place annotations, start unwinding the queue
      if i >= start_idx {
        stepwise_write_annotations(ctx, buffer, false, annos, filter, &|v: &PathValue| v.kind == PathKind::DeeperNested)?;
      }

      buffer.append_class(&name, false, &clazz.replace('.', "/"));
    }

    // Write generic parameters if the type is generic. Go through the arguments and recurse on the types there.
    if t.is_generic() && !t.arguments().is_empty() {
      buffer.append("<");
      let args = t.arguments().to_vec();
      for (j, arg) in args.iter().enumerate() {
        if j > 0 {
          buffer.append(", ");
        }

        // First, check if this is the argument that we care about
        let jj = j as i32;
        stepwise_write_annotations(ctx, buffer, false, annos, filter, &|v: &PathValue| v.kind == PathKind::GenericArgument && v.type_arg == jj)?;

        // Then, check if this wildcard is applicable for annotations
        let is_wildcard = match arg {
          None => true,
          Some(a) => a.is_generic() && a.wildcard() != WILDCARD_NO,
        };
        if is_wildcard {
          stepwise_write_annotations(ctx, buffer, false, annos, filter, &|v: &PathValue| v.kind == PathKind::OnWildcard)?;
        }

        // Actually write the wildcard
        match arg {
          Some(a) if a.is_generic() => {
            if a.wildcard() == WILDCARD_EXTENDS {
              buffer.append("? extends ");
            } else if a.wildcard() == WILDCARD_SUPER {
              buffer.append("? super ");
            }
          }
          None => {
            buffer.append("?");
            continue;
          }
          _ => {}
        }

        // Recurse on the arg
        if let Some(a) = arg {
          append_cast_type_name_annotated(ctx, buffer, a, annos, filter, vararg, false)?;
        }
      }
      buffer.append(">");
    }

    // Append the array data
    buffer.append_buffer(append_buffer)?;

    if flush {
      dump_unwritten_annotations(ctx, buffer, annos)?;
    }
    return Ok(());
  }

  // Non-class types, primitives and genvars
  // The only thing should be possible here is arrays (handled above) and top level annotations.
  stepwise_write_annotations(ctx, buffer, false, annos, filter, &|_: &PathValue| false)?;

  // Don't write with arrays, we're handling that separately
  let name = type_names::get_cast_type_name(ctx, &t.resize_array_dim(0), true)?;
  append_cast_type_name_str(ctx, buffer, &name, t)?;

  // Append the array data
  buffer.append_buffer(append_buffer)?;

  // If we're unlucky, there's a bug in the implementation and we didn't write annotations properly. Dump them for debugging.
  if flush {
    dump_unwritten_annotations(ctx, buffer, annos)?;
  }
  Ok(())
}

fn stepwise_write_annotations(
  ctx: &mut Ctx,
  buffer: &mut TextBuffer,
  extra_space: bool,
  annos: &mut [TypeAnnoEntry],
  filter: &HashSet<String>,
  can_proceed: &dyn Fn(&PathValue) -> bool,
) -> Result<()> {
  for anno in annos.iter_mut() {
    if anno.path.is_empty() {
      if !anno.written {
        anno.written = true;

        let anno_java = to_java::annotation_data_to_java(ctx, &anno.annotation, -1)?;
        if filter.contains(&anno_java.convert_to_string()) {
          continue;
        }

        if extra_space {
          buffer.append(" ");
        }

        buffer.append_buffer(anno_java)?;
        buffer.append(" ");
      }
    } else if let Some(front) = anno.path.front() {
      if can_proceed(front) {
        anno.path.pop_front();
      }
    }
  }
  Ok(())
}

fn dump_unwritten_annotations(ctx: &mut Ctx, buffer: &mut TextBuffer, annos: &mut [TypeAnnoEntry]) -> Result<()> {
  let mut any = false;
  for anno in annos.iter_mut() {
    if !anno.written {
      if any {
        buffer.append(" ");
      } else {
        buffer.append("/* ");
        any = true;
      }

      anno.written = true;
      let t = to_java::annotation_data_to_java(ctx, &anno.annotation, -1)?;
      buffer.append_buffer(t)?;
    }
  }

  if any {
    buffer.append(" */");
  }
  Ok(())
}
