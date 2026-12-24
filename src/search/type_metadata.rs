use crate::code::code_constants::ACC_INTERFACE;
use crate::structs::annotation::{Annotation, AnnotationValue};
use crate::structs::attr::Attributes;
use crate::structs::gen::generics;
use crate::structs::gen::var_type::{CodeType, VarType};
use crate::structs::struct_class::StructClass;

use super::inspection::TypeUseKind;
use super::model::Result;

#[derive(Clone, Copy)]
pub(super) enum UseSite {
  Class,
  Field(usize),
  Method(usize),
}

pub(super) fn visit_types(
  class: &StructClass, mut visit: impl FnMut(TypeUseKind, &str, UseSite) -> Result<()>,
) -> Result<()> {
  let interface = class.access_flags & ACC_INTERFACE != 0;
  if !interface {
    if let Some(parent) = class.super_class_name() {
      visit(TypeUseKind::Extends, parent, UseSite::Class)?;
    }
  }
  for parent in class.get_interface_names() {
    visit(if interface { TypeUseKind::Extends } else { TypeUseKind::Implements }, parent, UseSite::Class)?;
  }
  if let Some(signature) = class.attributes.signature().and_then(|sig| generics::parse_class_signature(&class.qualified_name, sig)) {
    for ty in signature.fbounds.iter().flatten().chain(signature.superclass.iter()).chain(&signature.superinterfaces) {
      type_tree(ty, &mut |owner| visit(TypeUseKind::ClassSignature, owner, UseSite::Class))?;
    }
  }
  annotations(&class.attributes, &mut |owner| visit(TypeUseKind::Annotation, owner, UseSite::Class))?;

  for (ordinal, field) in class.get_fields().iter().enumerate() {
    let member = UseSite::Field(ordinal);
    let mut emit = |owner: &str| visit(TypeUseKind::FieldType, owner, member);
    descriptor_types(&field.descriptor, &mut emit)?;
    if let Some(signature) = field.attributes.signature().and_then(generics::parse_field_signature) {
      type_tree(&signature.type_, &mut emit)?;
    }
    annotations(&field.attributes, &mut |owner| visit(TypeUseKind::Annotation, owner, member))?;
  }
  for (ordinal, method) in class.get_methods().iter().enumerate() {
    let member = UseSite::Method(ordinal);
    let mut emit = |owner: &str| visit(TypeUseKind::MethodSignature, owner, member);
    descriptor_types(&method.descriptor, &mut emit)?;
    if let Some(signature) = method.attributes.signature().and_then(generics::parse_method_signature) {
      let types = signature.parameter_types.iter().chain(&signature.exception_types)
        .chain(signature.type_parameter_bounds.iter().flatten()).chain(Some(&signature.return_type));
      for ty in types {
        type_tree(ty, &mut emit)?;
      }
    }
    if let Some(exceptions) = method.attributes.exceptions() {
      for &index in exceptions {
        if let Ok(owner) = class.pool().get_str(index) {
          emit(&owner)?;
        }
      }
    }
    annotations(&method.attributes, &mut |owner| visit(TypeUseKind::Annotation, owner, member))?;
  }
  Ok(())
}

fn descriptor_types(descriptor: &str, visit: &mut impl FnMut(&str) -> Result<()>) -> Result<()> {
  // A JVM descriptor places each object name between L and the next semicolon.
  for part in descriptor.split_terminator(';') {
    if let Some((_, name)) = part.split_once('L') {
      if !name.is_empty() {
        visit(name)?;
      }
    }
  }
  Ok(())
}

fn type_tree(ty: &VarType, visit: &mut impl FnMut(&str) -> Result<()>) -> Result<()> {
  if ty.type_ == CodeType::Object && !ty.val().is_empty() {
    visit(ty.val())?;
  }
  if let Some(generic) = &ty.generic {
    for ty in generic.parent.iter().chain(generic.arguments.iter().flatten()) {
      type_tree(ty, visit)?;
    }
  }
  Ok(())
}

fn annotations(attributes: &Attributes, visit: &mut impl FnMut(&str) -> Result<()>) -> Result<()> {
  for visible in [true, false] {
    let annotations = attributes.annotations(visible).into_iter().flatten()
      .chain(attributes.type_annotations(visible).into_iter().flatten().map(|item| &item.annotation))
      .chain(attributes.parameter_annotations(visible).into_iter().flatten().flatten());
    for annotation in annotations {
      visit_annotation(annotation, visit)?;
    }
  }
  if let Some(value) = attributes.annotation_default() {
    visit_annotation_value(value, visit)?;
  }
  Ok(())
}

fn visit_annotation(annotation: &Annotation, visit: &mut impl FnMut(&str) -> Result<()>) -> Result<()> {
  visit(&annotation.class_name)?;
  for value in &annotation.par_values {
    visit_annotation_value(value, visit)?;
  }
  Ok(())
}

fn visit_annotation_value(value: &AnnotationValue, visit: &mut impl FnMut(&str) -> Result<()>) -> Result<()> {
  match value {
    AnnotationValue::Class { value } => {
      if value.starts_with('[') {
        descriptor_types(value, visit)?;
      } else if !matches!(value.as_str(), "" | "byte" | "char" | "double" | "float" | "int" | "long" | "short" | "boolean" | "void") {
        visit(value)?;
      }
    }
    AnnotationValue::Enum { class_name, .. } => visit(class_name)?,
    AnnotationValue::Array { elements, .. } => {
      for element in elements {
        visit_annotation_value(element, visit)?;
      }
    }
    AnnotationValue::Annotation(annotation) => visit_annotation(annotation, visit)?,
    AnnotationValue::Const { .. } => {}
  }
  Ok(())
}
