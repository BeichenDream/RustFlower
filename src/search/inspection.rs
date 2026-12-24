use std::path::Path;

use serde::{Deserialize, Serialize};

use super::method_query::MethodSearch;
use super::scope::Scope;

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CallsFrom {
  /// Method whose body should be inspected. Name its declaring class. A full JVM descriptor selects a single overload.
  pub(super) from: MethodSearch,
  /// Restrict caller locations or paginate returned call sites. Target declaration resolution uses the entire loaded classpath.
  #[serde(default)]
  pub(super) scope: Scope,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct InspectClass {
  /// Exact dotted or JVM class name, or a .class entry from a query hit. Use `$` for nested classes.
  pub(super) class: String,
  /// Restrict displayed definitions to one loaded input ID. The `active` flag still reflects the entire loaded classpath.
  pub(super) jar: Option<usize>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct InspectMethod {
  /// A declared method, given as `{"symbol":"pkg.Owner.run()V"}` or an object with `owner`, `name` and `descriptor`.
  /// A name alone matches overloads in that class. `method_source` can render them together. For `method_bytecode`, select one declaration with the full descriptor.
  /// To inspect an inherited method's body, use the owner that declares it.
  pub(super) method: MethodSearch,
  /// Restrict the declaring class to this loaded input ID. Use the ID returned with the desired definition.
  pub(super) jar: Option<usize>,
  /// Exact .class entry when two definitions share one input ID. Preserve nested JAR and multi-release path prefixes.
  pub(super) entry: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Ord, PartialOrd, Serialize, Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "search-cli", derive(clap::ValueEnum))]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum TypeUseKind {
  Bytecode,
  Extends,
  Implements,
  FieldType,
  MethodSignature,
  Annotation,
  ClassSignature,
}

impl TypeUseKind {
  const VALUES: [Self; 7] = [Self::Bytecode, Self::Extends, Self::Implements, Self::FieldType, Self::MethodSignature, Self::Annotation, Self::ClassSignature];

  pub(super) fn from_tag(tag: u8) -> Option<Self> {
    Self::VALUES.get(usize::from(tag)).copied()
  }

  #[cfg(feature = "search-cli")]
  pub(super) fn label(self) -> &'static str {
    match self {
      Self::Bytecode => "bytecode",
      Self::Extends => "extends",
      Self::Implements => "implements",
      Self::FieldType => "field-type",
      Self::MethodSignature => "method-signature",
      Self::Annotation => "annotation",
      Self::ClassSignature => "class-signature",
    }
  }
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct FindTypeUses {
  /// Exact referenced type. Accepts dotted or slash-separated JVM names, for example `com.example.Token`.
  pub(super) owner: String,
  /// Use category. `bytecode` matches explicit class operands, `extends` matches superclass or extended interface declarations,
  /// and `implements` matches implemented interfaces. `field_type` includes field descriptors and generic types.
  /// `method_signature` includes parameters, returns, generic types and declared exceptions. `annotation` includes types in annotations and their values.
  /// `class_signature` includes generic class bounds and supertypes. Omit to include all categories.
  pub(super) kind: Option<TypeUseKind>,
  /// Restrict containing locations or paginate results. `jar` selects the input that uses the type.
  #[serde(default)]
  pub(super) scope: Scope,
}

#[derive(Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct TypeUse<'a> {
  pub(super) jar: usize,
  pub(super) entry: &'a str,
  pub(super) class: &'a str,
  pub(super) kind: TypeUseKind,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub(super) member: Option<&'a str>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub(super) descriptor: Option<&'a str>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub(super) pc: Option<i32>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub(super) opcode: Option<i32>,
}

#[derive(Serialize)]
pub struct MemberInfo<'a> {
  pub(super) name: &'a str,
  pub(super) descriptor: &'a str,
  #[serde(rename = "modifiers", serialize_with = "super::modifiers::serialize_field")]
  pub(super) access_flags: i32,
}

#[derive(Serialize)]
pub struct MethodMember<'a> {
  pub(super) name: &'a str,
  pub(super) descriptor: &'a str,
  #[serde(rename = "modifiers", serialize_with = "super::modifiers::serialize_method")]
  pub(super) access_flags: i32,
}

#[derive(Serialize)]
pub struct ClassDetails<'a> {
  pub(super) jar: usize,
  pub(super) path: &'a Path,
  pub(super) entry: &'a str,
  pub(super) name: &'a str,
  pub(super) active: bool,
  #[serde(rename = "modifiers", serialize_with = "super::modifiers::serialize_class")]
  pub(super) access_flags: i32,
  pub(super) parent: Option<&'a str>,
  pub(super) interfaces: Vec<&'a str>,
  pub(super) fields: Vec<MemberInfo<'a>>,
  pub(super) methods: Vec<MethodMember<'a>>,
}

#[derive(Serialize)]
pub struct ResolvedCall<'a> {
  pub(super) jar: usize,
  pub(super) path: &'a Path,
  pub(super) entry: &'a str,
  pub(super) owner: &'a str,
}

#[derive(Serialize)]
pub struct OutgoingCall<'a> {
  pub(super) jar: usize,
  pub(super) entry: &'a str,
  pub(super) owner: &'a str,
  pub(super) method: &'a str,
  pub(super) descriptor: &'a str,
  pub(super) pc: i32,
  pub(super) opcode: i32,
  pub(super) target_owner: &'a str,
  pub(super) target_method: &'a str,
  pub(super) target_descriptor: &'a str,
  pub(super) dynamic: bool,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub(super) resolved: Option<ResolvedCall<'a>>,
}
