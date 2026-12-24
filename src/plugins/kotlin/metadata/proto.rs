//! The protobuf messages of the Kotlin metadata (`ProtoBuf` and `JvmProtoBuf` of
//! `kotlinx-metadata`, the `metadata.jar` of the plugin), decoded with `prost`.
//!
//! The schema (tags, value types, defaults) is the one of the generated classes of `metadata.jar`.
//! The `JvmProtoBuf` extensions are plain fields of the extended messages (tags 100 and up).
//! Strings are `bytes` (protobuf-lite decodes them leniently, replacing invalid UTF-8).
//! Enum values that are unknown count as absent (like protobuf-lite, which keeps them as unknown fields).

#![allow(clippy::derive_partial_eq_without_eq)]

/// `ProtoBuf.Visibility`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum Visibility {
  Internal = 0,
  Private = 1,
  Protected = 2,
  Public = 3,
  PrivateToThis = 4,
  Local = 5,
}

impl Visibility {
  /// `name()` of the Java enum constant
  pub fn java_name(self) -> &'static str {
    match self {
      Visibility::Internal => "INTERNAL",
      Visibility::Private => "PRIVATE",
      Visibility::Protected => "PROTECTED",
      Visibility::Public => "PUBLIC",
      Visibility::PrivateToThis => "PRIVATE_TO_THIS",
      Visibility::Local => "LOCAL",
    }
  }
}

/// `ProtoBuf.Modality`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum Modality {
  Final = 0,
  Open = 1,
  Abstract = 2,
  Sealed = 3,
}

impl Modality {
  /// `name()` of the Java enum constant
  pub fn java_name(self) -> &'static str {
    match self {
      Modality::Final => "FINAL",
      Modality::Open => "OPEN",
      Modality::Abstract => "ABSTRACT",
      Modality::Sealed => "SEALED",
    }
  }
}

/// `ProtoBuf.MemberKind`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum MemberKind {
  Declaration = 0,
  FakeOverride = 1,
  Delegation = 2,
  Synthesized = 3,
}

/// `ProtoBuf.ReturnValueStatus`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum ReturnValueStatus {
  Unspecified = 0,
  MustUse = 1,
  ExplicitlyIgnorable = 2,
}

/// `ProtoBuf.Class.Kind`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum ClassKind {
  Class = 0,
  Interface = 1,
  EnumClass = 2,
  EnumEntry = 3,
  AnnotationClass = 4,
  Object = 5,
  CompanionObject = 6,
}

/// `ProtoBuf.Type.Argument.Projection`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum Projection {
  In = 0,
  Out = 1,
  Inv = 2,
  Star = 3,
}

/// `ProtoBuf.TypeParameter.Variance`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum Variance {
  In = 0,
  Out = 1,
  Inv = 2,
}

/// `ProtoBuf.Effect.EffectType`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum EffectType {
  ReturnsConstant = 0,
  Calls = 1,
  ReturnsNotNull = 2,
}

/// `ProtoBuf.Effect.InvocationKind`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum InvocationKind {
  AtMostOnce = 0,
  ExactlyOnce = 1,
  AtLeastOnce = 2,
}

impl InvocationKind {
  /// `name()` of the Java enum constant
  pub fn java_name(self) -> &'static str {
    match self {
      InvocationKind::AtMostOnce => "AT_MOST_ONCE",
      InvocationKind::ExactlyOnce => "EXACTLY_ONCE",
      InvocationKind::AtLeastOnce => "AT_LEAST_ONCE",
    }
  }
}

/// `ProtoBuf.Effect.EffectConditionKind`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum EffectConditionKind {
  ConclusionCondition = 0,
  ReturnsCondition = 1,
  HoldsinCondition = 2,
}

/// `ProtoBuf.Expression.ConstantValue`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum ConstantValue {
  True = 0,
  False = 1,
  Null = 2,
}

impl ConstantValue {
  /// `name()` of the Java enum constant
  pub fn java_name(self) -> &'static str {
    match self {
      ConstantValue::True => "TRUE",
      ConstantValue::False => "FALSE",
      ConstantValue::Null => "NULL",
    }
  }
}

/// `ProtoBuf.Annotation.Argument.Value.Type`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum ValueType {
  Byte = 0,
  Char = 1,
  Short = 2,
  Int = 3,
  Long = 4,
  Float = 5,
  Double = 6,
  Boolean = 7,
  String = 8,
  Class = 9,
  Enum = 10,
  Annotation = 11,
  Array = 12,
}

/// `ProtoBuf.VersionRequirement.Level`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum Level {
  Warning = 0,
  Error = 1,
  Hidden = 2,
}

/// `ProtoBuf.VersionRequirement.VersionKind`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum VersionKind {
  LanguageVersion = 0,
  CompilerVersion = 1,
  ApiVersion = 2,
}

/// `ProtoBuf.QualifiedNameTable.QualifiedName.Kind`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum QualifiedNameKind {
  Class = 0,
  Package = 1,
  Local = 2,
}

/// `JvmProtoBuf.StringTableTypes.Record.Operation`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum Operation {
  None = 0,
  InternalToClassId = 1,
  DescToClassId = 2,
}

/// `ProtoBuf.StringTable`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct StringTable {
  #[prost(bytes = "vec", repeated, tag = "1")]
  pub string: Vec<Vec<u8>>,
}

/// `ProtoBuf.QualifiedNameTable`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct QualifiedNameTable {
  #[prost(message, repeated, tag = "1")]
  pub qualified_name: Vec<QualifiedName>,
}

/// `ProtoBuf.QualifiedNameTable.QualifiedName`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct QualifiedName {
  #[prost(int32, optional, tag = "1", default = "-1")]
  pub parent_qualified_name: Option<i32>,
  #[prost(int32, optional, tag = "2")]
  pub short_name: Option<i32>,
  #[prost(enumeration = "QualifiedNameKind", optional, tag = "3", default = "Package")]
  pub kind: Option<i32>,
}

/// `ProtoBuf.Annotation`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Annotation {
  #[prost(int32, optional, tag = "1")]
  pub id: Option<i32>,
  #[prost(message, repeated, tag = "2")]
  pub argument: Vec<AnnotationArgument>,
}

/// `ProtoBuf.Annotation.Argument`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct AnnotationArgument {
  #[prost(int32, optional, tag = "1")]
  pub name_id: Option<i32>,
  #[prost(message, optional, tag = "2")]
  pub value: Option<AnnotationValue>,
}

/// `ProtoBuf.Annotation.Argument.Value`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct AnnotationValue {
  #[prost(enumeration = "ValueType", optional, tag = "1", default = "Byte")]
  pub r#type: Option<i32>,
  #[prost(sint64, optional, tag = "2")]
  pub int_value: Option<i64>,
  #[prost(float, optional, tag = "3")]
  pub float_value: Option<f32>,
  #[prost(double, optional, tag = "4")]
  pub double_value: Option<f64>,
  #[prost(int32, optional, tag = "5")]
  pub string_value: Option<i32>,
  #[prost(int32, optional, tag = "6")]
  pub class_id: Option<i32>,
  #[prost(int32, optional, tag = "7")]
  pub enum_value_id: Option<i32>,
  #[prost(message, optional, tag = "8")]
  pub annotation: Option<Annotation>,
  #[prost(message, repeated, tag = "9")]
  pub array_element: Vec<AnnotationValue>,
  #[prost(int32, optional, tag = "10")]
  pub flags: Option<i32>,
  #[prost(int32, optional, tag = "11")]
  pub array_dimension_count: Option<i32>,
}

/// `ProtoBuf.Type`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Type {
  #[prost(int32, optional, tag = "1")]
  pub flags: Option<i32>,
  #[prost(message, repeated, tag = "2")]
  pub argument: Vec<TypeArgument>,
  #[prost(bool, optional, tag = "3")]
  pub nullable: Option<bool>,
  #[prost(int32, optional, tag = "4")]
  pub flexible_type_capabilities_id: Option<i32>,
  #[prost(message, optional, boxed, tag = "5")]
  pub flexible_upper_bound: Option<Box<Type>>,
  #[prost(int32, optional, tag = "6")]
  pub class_name: Option<i32>,
  #[prost(int32, optional, tag = "7")]
  pub type_parameter: Option<i32>,
  #[prost(int32, optional, tag = "8")]
  pub flexible_upper_bound_id: Option<i32>,
  #[prost(int32, optional, tag = "9")]
  pub type_parameter_name: Option<i32>,
  #[prost(message, optional, boxed, tag = "10")]
  pub outer_type: Option<Box<Type>>,
  #[prost(int32, optional, tag = "11")]
  pub outer_type_id: Option<i32>,
  #[prost(int32, optional, tag = "12")]
  pub type_alias_name: Option<i32>,
  #[prost(message, optional, boxed, tag = "13")]
  pub abbreviated_type: Option<Box<Type>>,
  #[prost(int32, optional, tag = "14")]
  pub abbreviated_type_id: Option<i32>,
  #[prost(message, repeated, tag = "100")]
  pub annotation: Vec<Annotation>,
  /// `JvmProtoBuf.isRaw`
  #[prost(bool, optional, tag = "101")]
  pub is_raw: Option<bool>,
}

/// `ProtoBuf.Type.Argument`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct TypeArgument {
  #[prost(enumeration = "Projection", optional, tag = "1", default = "Inv")]
  pub projection: Option<i32>,
  #[prost(message, optional, tag = "2")]
  pub r#type: Option<Type>,
  #[prost(int32, optional, tag = "3")]
  pub type_id: Option<i32>,
}

/// `ProtoBuf.TypeParameter`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct TypeParameter {
  #[prost(int32, optional, tag = "1")]
  pub id: Option<i32>,
  #[prost(int32, optional, tag = "2")]
  pub name: Option<i32>,
  #[prost(bool, optional, tag = "3")]
  pub reified: Option<bool>,
  #[prost(enumeration = "Variance", optional, tag = "4", default = "Inv")]
  pub variance: Option<i32>,
  #[prost(message, repeated, tag = "5")]
  pub upper_bound: Vec<Type>,
  #[prost(int32, repeated, packed = "false", tag = "6")]
  pub upper_bound_id: Vec<i32>,
  #[prost(message, repeated, tag = "100")]
  pub annotation: Vec<Annotation>,
}

/// `ProtoBuf.Class`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Class {
  #[prost(int32, optional, tag = "1", default = "6")]
  pub flags: Option<i32>,
  #[prost(int32, optional, tag = "3")]
  pub fq_name: Option<i32>,
  #[prost(int32, optional, tag = "4")]
  pub companion_object_name: Option<i32>,
  #[prost(message, repeated, tag = "5")]
  pub type_parameter: Vec<TypeParameter>,
  #[prost(message, repeated, tag = "6")]
  pub supertype: Vec<Type>,
  #[prost(int32, repeated, packed = "false", tag = "2")]
  pub supertype_id: Vec<i32>,
  #[prost(int32, repeated, packed = "false", tag = "7")]
  pub nested_class_name: Vec<i32>,
  #[prost(message, repeated, tag = "20")]
  pub context_receiver_type: Vec<Type>,
  #[prost(int32, repeated, packed = "false", tag = "21")]
  pub context_receiver_type_id: Vec<i32>,
  #[prost(message, repeated, tag = "8")]
  pub constructor: Vec<Constructor>,
  #[prost(message, repeated, tag = "9")]
  pub function: Vec<Function>,
  #[prost(message, repeated, tag = "10")]
  pub property: Vec<Property>,
  #[prost(message, repeated, tag = "11")]
  pub type_alias: Vec<TypeAlias>,
  #[prost(message, repeated, tag = "13")]
  pub enum_entry: Vec<EnumEntry>,
  #[prost(int32, repeated, packed = "false", tag = "16")]
  pub sealed_subclass_fq_name: Vec<i32>,
  #[prost(int32, optional, tag = "17")]
  pub inline_class_underlying_property_name: Option<i32>,
  #[prost(message, optional, tag = "18")]
  pub inline_class_underlying_type: Option<Type>,
  #[prost(int32, optional, tag = "19")]
  pub inline_class_underlying_type_id: Option<i32>,
  #[prost(message, repeated, tag = "25")]
  pub annotation: Vec<Annotation>,
  #[prost(message, optional, tag = "30")]
  pub type_table: Option<TypeTable>,
  #[prost(int32, repeated, packed = "false", tag = "31")]
  pub version_requirement: Vec<i32>,
  #[prost(message, optional, tag = "32")]
  pub version_requirement_table: Option<VersionRequirementTable>,
  #[prost(message, repeated, tag = "33")]
  pub compiler_plugin_data: Vec<CompilerPluginData>,
  /// `JvmProtoBuf.classModuleName`
  #[prost(int32, optional, tag = "101")]
  pub class_module_name: Option<i32>,
  /// `JvmProtoBuf.classLocalVariable`
  #[prost(message, repeated, tag = "102")]
  pub class_local_variable: Vec<Property>,
  /// `JvmProtoBuf.anonymousObjectOriginName`
  #[prost(int32, optional, tag = "103")]
  pub anonymous_object_origin_name: Option<i32>,
  /// `JvmProtoBuf.jvmClassFlags`
  #[prost(int32, optional, tag = "104")]
  pub jvm_class_flags: Option<i32>,
}

/// `ProtoBuf.Package`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Package {
  #[prost(message, repeated, tag = "3")]
  pub function: Vec<Function>,
  #[prost(message, repeated, tag = "4")]
  pub property: Vec<Property>,
  #[prost(message, repeated, tag = "5")]
  pub type_alias: Vec<TypeAlias>,
  #[prost(message, optional, tag = "30")]
  pub type_table: Option<TypeTable>,
  #[prost(message, optional, tag = "32")]
  pub version_requirement_table: Option<VersionRequirementTable>,
  /// `JvmProtoBuf.packageModuleName`
  #[prost(int32, optional, tag = "101")]
  pub package_module_name: Option<i32>,
  /// `JvmProtoBuf.packageLocalVariable`
  #[prost(message, repeated, tag = "102")]
  pub package_local_variable: Vec<Property>,
}

/// `ProtoBuf.TypeTable`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct TypeTable {
  #[prost(message, repeated, tag = "1")]
  pub r#type: Vec<Type>,
  #[prost(int32, optional, tag = "2", default = "-1")]
  pub first_nullable: Option<i32>,
}

/// `ProtoBuf.Constructor`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Constructor {
  #[prost(int32, optional, tag = "1", default = "6")]
  pub flags: Option<i32>,
  #[prost(message, repeated, tag = "2")]
  pub value_parameter: Vec<ValueParameter>,
  #[prost(message, repeated, tag = "3")]
  pub annotation: Vec<Annotation>,
  #[prost(int32, repeated, packed = "false", tag = "31")]
  pub version_requirement: Vec<i32>,
  #[prost(message, repeated, tag = "32")]
  pub compiler_plugin_data: Vec<CompilerPluginData>,
  /// `JvmProtoBuf.constructorSignature`
  #[prost(message, optional, tag = "100")]
  pub constructor_signature: Option<JvmMethodSignature>,
}

/// `ProtoBuf.Function`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Function {
  #[prost(int32, optional, tag = "9", default = "6")]
  pub flags: Option<i32>,
  #[prost(int32, optional, tag = "1", default = "6")]
  pub old_flags: Option<i32>,
  #[prost(int32, optional, tag = "2")]
  pub name: Option<i32>,
  #[prost(message, optional, tag = "3")]
  pub return_type: Option<Type>,
  #[prost(int32, optional, tag = "7")]
  pub return_type_id: Option<i32>,
  #[prost(message, repeated, tag = "4")]
  pub type_parameter: Vec<TypeParameter>,
  #[prost(message, optional, tag = "5")]
  pub receiver_type: Option<Type>,
  #[prost(int32, optional, tag = "8")]
  pub receiver_type_id: Option<i32>,
  #[prost(message, repeated, tag = "10")]
  pub context_receiver_type: Vec<Type>,
  #[prost(int32, repeated, packed = "false", tag = "11")]
  pub context_receiver_type_id: Vec<i32>,
  #[prost(message, repeated, tag = "6")]
  pub value_parameter: Vec<ValueParameter>,
  #[prost(message, repeated, tag = "12")]
  pub annotation: Vec<Annotation>,
  #[prost(message, repeated, tag = "13")]
  pub context_parameter: Vec<ValueParameter>,
  #[prost(message, optional, tag = "30")]
  pub type_table: Option<TypeTable>,
  #[prost(int32, repeated, packed = "false", tag = "31")]
  pub version_requirement: Vec<i32>,
  #[prost(message, optional, tag = "32")]
  pub contract: Option<Contract>,
  #[prost(message, repeated, tag = "33")]
  pub compiler_plugin_data: Vec<CompilerPluginData>,
  #[prost(message, repeated, tag = "34")]
  pub extension_receiver_annotation: Vec<Annotation>,
  /// `JvmProtoBuf.methodSignature`
  #[prost(message, optional, tag = "100")]
  pub method_signature: Option<JvmMethodSignature>,
  /// `JvmProtoBuf.lambdaClassOriginName`
  #[prost(int32, optional, tag = "101")]
  pub lambda_class_origin_name: Option<i32>,
}

/// `ProtoBuf.Property`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Property {
  #[prost(int32, optional, tag = "11", default = "518")]
  pub flags: Option<i32>,
  #[prost(int32, optional, tag = "1", default = "2054")]
  pub old_flags: Option<i32>,
  #[prost(int32, optional, tag = "2")]
  pub name: Option<i32>,
  #[prost(message, optional, tag = "3")]
  pub return_type: Option<Type>,
  #[prost(int32, optional, tag = "9")]
  pub return_type_id: Option<i32>,
  #[prost(message, repeated, tag = "4")]
  pub type_parameter: Vec<TypeParameter>,
  #[prost(message, optional, tag = "5")]
  pub receiver_type: Option<Type>,
  #[prost(int32, optional, tag = "10")]
  pub receiver_type_id: Option<i32>,
  #[prost(message, repeated, tag = "12")]
  pub context_receiver_type: Vec<Type>,
  #[prost(int32, repeated, packed = "false", tag = "13")]
  pub context_receiver_type_id: Vec<i32>,
  #[prost(message, optional, tag = "6")]
  pub setter_value_parameter: Option<ValueParameter>,
  #[prost(int32, optional, tag = "7")]
  pub getter_flags: Option<i32>,
  #[prost(int32, optional, tag = "8")]
  pub setter_flags: Option<i32>,
  #[prost(message, repeated, tag = "14")]
  pub annotation: Vec<Annotation>,
  #[prost(message, repeated, tag = "15")]
  pub getter_annotation: Vec<Annotation>,
  #[prost(message, repeated, tag = "16")]
  pub setter_annotation: Vec<Annotation>,
  #[prost(message, repeated, tag = "17")]
  pub context_parameter: Vec<ValueParameter>,
  #[prost(int32, repeated, packed = "false", tag = "31")]
  pub version_requirement: Vec<i32>,
  #[prost(message, repeated, tag = "32")]
  pub compiler_plugin_data: Vec<CompilerPluginData>,
  #[prost(message, repeated, tag = "33")]
  pub extension_receiver_annotation: Vec<Annotation>,
  #[prost(message, repeated, tag = "34")]
  pub backing_field_annotation: Vec<Annotation>,
  #[prost(message, repeated, tag = "35")]
  pub delegate_field_annotation: Vec<Annotation>,
  #[prost(message, optional, tag = "40")]
  pub getter_contract: Option<Contract>,
  #[prost(message, optional, tag = "41")]
  pub setter_contract: Option<Contract>,
  /// `JvmProtoBuf.propertySignature`
  #[prost(message, optional, tag = "100")]
  pub property_signature: Option<JvmPropertySignature>,
  /// `JvmProtoBuf.flags`
  #[prost(int32, optional, tag = "101")]
  pub jvm_flags: Option<i32>,
}

/// `ProtoBuf.ValueParameter`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ValueParameter {
  #[prost(int32, optional, tag = "1")]
  pub flags: Option<i32>,
  #[prost(int32, optional, tag = "2")]
  pub name: Option<i32>,
  #[prost(message, optional, tag = "3")]
  pub r#type: Option<Type>,
  #[prost(int32, optional, tag = "5")]
  pub type_id: Option<i32>,
  #[prost(message, optional, tag = "4")]
  pub vararg_element_type: Option<Type>,
  #[prost(int32, optional, tag = "6")]
  pub vararg_element_type_id: Option<i32>,
  #[prost(message, repeated, tag = "7")]
  pub annotation: Vec<Annotation>,
  #[prost(message, optional, tag = "8")]
  pub annotation_parameter_default_value: Option<AnnotationValue>,
}

/// `ProtoBuf.TypeAlias`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct TypeAlias {
  #[prost(int32, optional, tag = "1", default = "6")]
  pub flags: Option<i32>,
  #[prost(int32, optional, tag = "2")]
  pub name: Option<i32>,
  #[prost(message, repeated, tag = "3")]
  pub type_parameter: Vec<TypeParameter>,
  #[prost(message, optional, tag = "4")]
  pub underlying_type: Option<Type>,
  #[prost(int32, optional, tag = "5")]
  pub underlying_type_id: Option<i32>,
  #[prost(message, optional, tag = "6")]
  pub expanded_type: Option<Type>,
  #[prost(int32, optional, tag = "7")]
  pub expanded_type_id: Option<i32>,
  #[prost(message, repeated, tag = "8")]
  pub annotation: Vec<Annotation>,
  #[prost(int32, repeated, packed = "false", tag = "31")]
  pub version_requirement: Vec<i32>,
  #[prost(message, repeated, tag = "32")]
  pub compiler_plugin_data: Vec<CompilerPluginData>,
}

/// `ProtoBuf.EnumEntry`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct EnumEntry {
  #[prost(int32, optional, tag = "1")]
  pub name: Option<i32>,
  #[prost(message, repeated, tag = "2")]
  pub annotation: Vec<Annotation>,
}

/// `ProtoBuf.VersionRequirement`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct VersionRequirement {
  #[prost(int32, optional, tag = "1")]
  pub version: Option<i32>,
  #[prost(int32, optional, tag = "2")]
  pub version_full: Option<i32>,
  #[prost(enumeration = "Level", optional, tag = "3", default = "Error")]
  pub level: Option<i32>,
  #[prost(int32, optional, tag = "4")]
  pub error_code: Option<i32>,
  #[prost(int32, optional, tag = "5")]
  pub message: Option<i32>,
  #[prost(enumeration = "VersionKind", optional, tag = "6", default = "LanguageVersion")]
  pub version_kind: Option<i32>,
}

/// `ProtoBuf.VersionRequirementTable`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct VersionRequirementTable {
  #[prost(message, repeated, tag = "1")]
  pub requirement: Vec<VersionRequirement>,
}

/// `ProtoBuf.CompilerPluginData`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct CompilerPluginData {
  #[prost(int32, optional, tag = "1")]
  pub plugin_id: Option<i32>,
  #[prost(bytes = "vec", optional, tag = "2")]
  pub data: Option<Vec<u8>>,
}

/// `ProtoBuf.Contract`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Contract {
  #[prost(message, repeated, tag = "1")]
  pub effect: Vec<Effect>,
}

/// `ProtoBuf.Effect`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Effect {
  #[prost(enumeration = "EffectType", optional, tag = "1", default = "ReturnsConstant")]
  pub effect_type: Option<i32>,
  #[prost(message, repeated, tag = "2")]
  pub effect_constructor_argument: Vec<Expression>,
  #[prost(message, optional, tag = "3")]
  pub conclusion_of_conditional_effect: Option<Expression>,
  #[prost(enumeration = "InvocationKind", optional, tag = "4", default = "AtMostOnce")]
  pub kind: Option<i32>,
  #[prost(enumeration = "EffectConditionKind", optional, tag = "5", default = "ConclusionCondition")]
  pub condition_kind: Option<i32>,
}

/// `ProtoBuf.Expression`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Expression {
  #[prost(int32, optional, tag = "1")]
  pub flags: Option<i32>,
  #[prost(int32, optional, tag = "2")]
  pub value_parameter_reference: Option<i32>,
  #[prost(enumeration = "ConstantValue", optional, tag = "3", default = "True")]
  pub constant_value: Option<i32>,
  #[prost(message, optional, tag = "4")]
  pub is_instance_type: Option<Type>,
  #[prost(int32, optional, tag = "5")]
  pub is_instance_type_id: Option<i32>,
  #[prost(message, repeated, tag = "6")]
  pub and_argument: Vec<Expression>,
  #[prost(message, repeated, tag = "7")]
  pub or_argument: Vec<Expression>,
}

/// `JvmProtoBuf.StringTableTypes`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct StringTableTypes {
  #[prost(message, repeated, tag = "1")]
  pub record: Vec<StringTableRecord>,
  #[prost(int32, repeated, packed = "false", tag = "5")]
  pub local_name: Vec<i32>,
}

/// `JvmProtoBuf.StringTableTypes.Record`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct StringTableRecord {
  #[prost(int32, optional, tag = "1", default = "1")]
  pub range: Option<i32>,
  #[prost(int32, optional, tag = "2")]
  pub predefined_index: Option<i32>,
  #[prost(enumeration = "Operation", optional, tag = "3", default = "None")]
  pub operation: Option<i32>,
  #[prost(int32, repeated, packed = "false", tag = "4")]
  pub substring_index: Vec<i32>,
  #[prost(int32, repeated, packed = "false", tag = "5")]
  pub replace_char: Vec<i32>,
  #[prost(bytes = "vec", optional, tag = "6")]
  pub string: Option<Vec<u8>>,
}

/// `JvmProtoBuf.JvmMethodSignature`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct JvmMethodSignature {
  #[prost(int32, optional, tag = "1")]
  pub name: Option<i32>,
  #[prost(int32, optional, tag = "2")]
  pub desc: Option<i32>,
}

/// `JvmProtoBuf.JvmFieldSignature`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct JvmFieldSignature {
  #[prost(int32, optional, tag = "1")]
  pub name: Option<i32>,
  #[prost(int32, optional, tag = "2")]
  pub desc: Option<i32>,
}

/// `JvmProtoBuf.JvmPropertySignature`
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct JvmPropertySignature {
  #[prost(message, optional, tag = "1")]
  pub field: Option<JvmFieldSignature>,
  #[prost(message, optional, tag = "2")]
  pub synthetic_method: Option<JvmMethodSignature>,
  #[prost(message, optional, tag = "3")]
  pub getter: Option<JvmMethodSignature>,
  #[prost(message, optional, tag = "4")]
  pub setter: Option<JvmMethodSignature>,
  #[prost(message, optional, tag = "5")]
  pub delegate_method: Option<JvmMethodSignature>,
}

/// A raw enum value if it is a known constant (protobuf-lite drops unknown constants).
pub fn known_enum<E: TryFrom<i32>>(raw: Option<i32>) -> Option<E> {
  raw.and_then(|v| E::try_from(v).ok())
}

/// The value of an optional enum field, or its default (`getX()`).
pub fn enum_or<E: TryFrom<i32>>(raw: Option<i32>, default: E) -> E {
  known_enum(raw).unwrap_or(default)
}

/// `ByteString.toStringUtf8()`
pub fn utf8(bytes: &[u8]) -> String {
  String::from_utf8_lossy(bytes).into_owned()
}
