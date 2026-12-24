use serde::Serializer;

use crate::code::code_constants::{
  ACC_ANNOTATION, ACC_BRIDGE, ACC_ENUM, ACC_INTERFACE, ACC_MODULE, ACC_PRIVATE, ACC_PROTECTED, ACC_PUBLIC, ACC_STATIC, ACC_SYNTHETIC, ACC_VARARGS,
};
use crate::fernflower::class_writer::{modifier_names, CLASS_ALLOWED, FIELD_ALLOWED, METHOD_ALLOWED};
use crate::structs::attr::InnerClassEntry;

pub(super) fn class_flags(flags: i32, inner: Option<&InnerClassEntry>) -> i32 {
  // Nested class visibility and static are recorded in InnerClasses.
  let mask = ACC_PUBLIC | ACC_PROTECTED | ACC_PRIVATE | ACC_STATIC;
  inner.map_or(flags, |entry| (flags & !mask) | (entry.access_flags & mask))
}

pub(super) fn class_names(flags: i32) -> impl Iterator<Item = &'static str> {
  let kinds = [(ACC_ANNOTATION, "@interface"), (ACC_INTERFACE, "interface"), (ACC_ENUM, "enum"), (ACC_MODULE, "module")];
  let kind = kinds.into_iter().find(|(flag, _)| flag & flags != 0).map(|(_, name)| name);
  modifier_names(flags & CLASS_ALLOWED)
    .chain((flags & ACC_SYNTHETIC != 0).then_some("synthetic"))
    .chain(kind)
}

pub(super) fn field_names(flags: i32) -> impl Iterator<Item = &'static str> {
  modifier_names(flags & FIELD_ALLOWED)
    .chain((flags & ACC_SYNTHETIC != 0).then_some("synthetic"))
    .chain((flags & ACC_ENUM != 0).then_some("enum"))
}

pub(super) fn method_names(flags: i32) -> impl Iterator<Item = &'static str> {
  let jvm_flags = [(ACC_BRIDGE, "bridge"), (ACC_VARARGS, "varargs"), (ACC_SYNTHETIC, "synthetic")];
  modifier_names(flags & METHOD_ALLOWED)
    .chain(jvm_flags.into_iter().filter_map(move |(flag, name)| (flag & flags != 0).then_some(name)))
}

pub(super) fn serialize_class<S: Serializer>(flags: &i32, serializer: S) -> Result<S::Ok, S::Error> {
  serializer.collect_seq(class_names(*flags))
}

pub(super) fn serialize_field<S: Serializer>(flags: &i32, serializer: S) -> Result<S::Ok, S::Error> {
  serializer.collect_seq(field_names(*flags))
}

pub(super) fn serialize_method<S: Serializer>(flags: &i32, serializer: S) -> Result<S::Ok, S::Error> {
  serializer.collect_seq(method_names(*flags))
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::code::code_constants::{ACC_ABSTRACT, ACC_NATIVE, ACC_SUPER, ACC_TRANSIENT, ACC_VOLATILE};

  #[test]
  fn reused_bits_have_the_names_for_their_declaration_kind() {
    assert!(class_names(ACC_PUBLIC | ACC_SUPER).eq(["public"]));
    assert!(class_names(ACC_INTERFACE | ACC_ANNOTATION | ACC_ABSTRACT).eq(["abstract", "@interface"]));
    assert!(field_names(ACC_PRIVATE | ACC_STATIC | ACC_TRANSIENT | ACC_VOLATILE).eq(["private", "static", "transient", "volatile"]));
    assert!(method_names(ACC_PRIVATE | ACC_STATIC | ACC_NATIVE).eq(["private", "static", "native"]));
    assert!(method_names(ACC_PROTECTED | ACC_ABSTRACT).eq(["protected", "abstract"]));
    assert!(method_names(ACC_PUBLIC | ACC_BRIDGE | ACC_VARARGS | ACC_SYNTHETIC).eq(["public", "bridge", "varargs", "synthetic"]));
    assert!(method_names(0).next().is_none());
  }
}
