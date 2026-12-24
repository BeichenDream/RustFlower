//! Port of `KUtils` and small helpers of the Kotlin writer (`toValidKotlinIdentifier`,
//! `searchForMethod`).

use crate::code::code_constants::ACC_STATIC;
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::stats::StatKind;
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::var_type::VarType;
use crate::structs::struct_class::StructClass;
use crate::util::java_chars::{self, JavaUnits};
use crate::util::text_buffer::TextBuffer;
use crate::util::OffsetSet;

use super::kstruct;
use super::metadata::proto::Visibility;
use super::SHOW_PUBLIC_VISIBILITY;

pub use super::expr::{replace_exprent, replace_exprents};

/// `KotlinWriter.KT_HARD_KEYWORDS`
const KT_HARD_KEYWORDS: [&str; 28] = [
  "as", "break", "class", "continue", "do", "else", "false", "for", "fun", "if", "in", "interface", "is", "null", "object", "package", "return", "super", "this",
  "throw", "true", "try", "typealias", "typeof", // Reserved for future use
  "val", "var", "when", "while",
];

/// `KotlinWriter.toValidKotlinIdentifier(name)`
pub fn to_valid_kotlin_identifier(name: Option<&str>) -> Option<String> {
  let name = match name {
    None => return None,
    Some("") => return Some(String::new()),
    Some(n) => n,
  };

  if KT_HARD_KEYWORDS.contains(&name) {
    return Some(format!("`{}`", name));
  }

  let units: Vec<u16> = name.java_units().collect();
  let first = units.first().copied().unwrap_or(0);
  let mut requires_backticks = !java_chars::is_java_identifier_start(first) || first == u16::from(b'$');
  for &c in units.iter().skip(1) {
    if !java_chars::is_java_identifier_part(c) || c == u16::from(b'$') {
      requires_backticks = true;
      break;
    }
  }
  let mut name = name.to_string();
  let mut needs_comment = false;
  if name.contains('`') {
    name = name.replace('`', "_");
    needs_comment = true;
  }

  if requires_backticks {
    name = format!("`{}`", name);
  }
  let comment = if needs_comment { format!(" /* $VF was: {} */", name) } else { String::new() };
  Some(format!("{}{}", name, comment))
}

/// `KUtils.appendVisibility(buf, visibility)`
pub fn append_visibility(buf: &mut TextBuffer, visibility: Option<Visibility>) -> Result<()> {
  match visibility.ok_or_else(|| DecompError::null("unknown visibility"))? {
    Visibility::Local => {
      buf.append("// $VF: local visibility outside of methodSupplier").append_line_separator().append("internal ");
    }
    Visibility::PrivateToThis => {
      buf.append("private ");
    }
    Visibility::Public => {
      if decompiler_context::get_option(SHOW_PUBLIC_VISIBILITY) {
        buf.append("public ");
      }
    }
    v => {
      buf.append(&v.java_name().to_lowercase()).append_char(' ');
    }
  }
  Ok(())
}

/// `KUtils.removeArguments(expr, toRemove, replaceReturnType)`
pub fn remove_arguments(ctx: &mut Ctx, expr: ExprId, to_remove: &VarType, replace_return_type: Option<&VarType>) -> Result<()> {
  let inv = ctx.e(expr)?.as_invocation().cloned().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?;
  if inv.lst_parameters.is_empty() {
    return Ok(());
  }

  if inv.lst_parameters.len() == 1 {
    // `expr.getDescriptor().params[0]`
    let arg_type = inv.descriptor.params.first().ok_or_else(|| DecompError::array_index(0, 0))?;
    if arg_type == to_remove {
      if let Some(i) = ctx.em(expr)?.as_invocation_mut() {
        i.lst_parameters.clear();
      }
    }
    return Ok(());
  }

  let mut lst: Vec<Option<ExprId>> = inv.lst_parameters.iter().map(|e| Some(*e)).collect();
  for (i, arg_type) in inv.descriptor.params.iter().enumerate() {
    if arg_type == to_remove {
      let len = lst.len();
      let slot = lst.get_mut(i).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i, len)))?;
      *slot = None;
    }
  }
  let lst: Vec<ExprId> = lst.into_iter().flatten().collect();

  let mut new_desc = inv.string_descriptor.replace(&to_remove.to_string(), "");

  if new_desc.ends_with(')') {
    match replace_return_type {
      None => return Err(DecompError::illegal_state(format!("Invalid descriptor: {}", new_desc))),
      Some(r) => new_desc.push_str(&r.to_string()),
    }
  }

  if let Some(i) = ctx.em(expr)?.as_invocation_mut() {
    i.lst_parameters = lst;
    i.string_descriptor = arcstr::ArcStr::from(new_desc);
  }
  Ok(())
}

/// `KotlinWriter.searchForMethod(cl, name, md, search)`: whether a method with the name and
/// descriptor is in the inheritance tree of the superclass.
pub fn search_for_method(cl: Option<&StructClass>, name: &str, md: &MethodDescriptor, search: bool) -> Result<bool> {
  let _g = crate::util::depth::guard()?;
  // Didn't find the class or the library containing the class wasn't loaded, can't search
  let cl = match cl {
    Some(c) => c,
    None => return Ok(false),
  };

  if search {
    // If we're allowed to search, iterate through the methods and try to find matches
    for method in kstruct::class_methods(cl) {
      // Match against name, descriptor, and whether or not the found method is static.
      // TODO: We are not handling generics or superclass parameters and return types
      if *md == MethodDescriptor::parse(&method.descriptor)? && name == method.name && !method.has_modifier(ACC_STATIC) {
        return Ok(true);
      }
    }
  }

  let sctx = decompiler_context::struct_context();

  // If we have a superclass that's not Object, search that as well
  if let Some(sc) = &cl.super_class {
    let super_class = sctx.as_ref().and_then(|c| c.get_class(sc.get_string()));
    if search_for_method(super_class.as_deref(), name, md, true)? {
      return Ok(true);
    }
  }

  // Search all of the interfaces implemented by this class for the method
  for iface_name in cl.get_interface_names() {
    let iface = sctx.as_ref().and_then(|c| c.get_class(iface_name));
    if search_for_method(iface.as_deref(), name, md, true)? {
      return Ok(true);
    }
  }

  // We didn't manage to find anything, return
  Ok(false)
}

/// `root.getDummyExit().bytecode`
pub fn dummy_exit_bytecode(ctx: &Ctx, root: StatId) -> Result<Option<OffsetSet>> {
  let dummy_exit = ctx.s(root)?.as_root().map(|r| r.dummy_exit).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;
  match &ctx.s(dummy_exit)?.kind {
    StatKind::DummyExit { bytecode } => Ok(bytecode.clone()),
    _ => Ok(None),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn kotlin_identifiers() {
    assert_eq!(to_valid_kotlin_identifier(Some("in")).as_deref(), Some("`in`"));
    assert_eq!(to_valid_kotlin_identifier(Some("foo")).as_deref(), Some("foo"));
    assert_eq!(to_valid_kotlin_identifier(Some("$foo")).as_deref(), Some("`$foo`"));
    assert_eq!(to_valid_kotlin_identifier(Some("a b")).as_deref(), Some("`a b`"));
    // '`' is no identifier part either (the comment shows the escaped name)
    assert_eq!(to_valid_kotlin_identifier(Some("a`b")).as_deref(), Some("`a_b` /* $VF was: `a_b` */"));
    assert_eq!(to_valid_kotlin_identifier(None), None);
  }
}
