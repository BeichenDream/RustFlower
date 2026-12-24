//! The Kotlin view of classes and members, parsed from the metadata (the `struct` package of the
//! plugin: `KElement`, `KType`, `KFunction`, `KProperty`, `KConstructor`, `KContract`, ...).
//!
//! The parsed elements are attached to the class structures as plugin data (`KElement.KEY`).
//! Members are referenced by name and descriptor: the Java suppliers (`ClassWrapper ->
//! MethodWrapper`) look them up in the wrapper of the class being written.

use std::sync::{Arc, RwLock};

use crate::code::code_constants::ACC_STATIC;
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::structs::annotation::Annotation;
use crate::structs::consts::ConstValue;
use crate::structs::gen::var_type::{CodeType, VarType};
use crate::structs::struct_class::{StructClass, StructField, StructMethod};
use crate::util::interpreter_util::make_unique_key;

use super::ktypes;
use super::metadata::flags::*;
use super::metadata::proto::{self, ClassKind, ConstantValue, EffectType, InvocationKind, Modality, Projection, Variance, Visibility};
use super::metadata::MetadataNameResolver;

/// `KElement.KEY`
pub const KELEMENT_KEY: &str = "KElement";
/// `KConstructor.PRIMARY_CONSTRUCTOR`
pub const PRIMARY_CONSTRUCTOR_KEY: &str = "primary-constructor";
/// `KProperty.PropertyMethod.KEY`
pub const PROPERTY_METHOD_KEY: &str = "org.vineflower.kotlin.struct.KProperty$PropertyMethod";
/// Members of another class that are part of a (companion) class (`classStruct.getFields().addWithKey`).
pub const ADDED_MEMBERS_KEY: &str = "kotlin:added-members";
/// Indices of runtime visible class annotations removed by the writer (`getAnnotations().remove`).
pub const REMOVED_ANNOTATIONS_KEY: &str = "kotlin:removed-annotations";

/// `KElement`
#[derive(Debug)]
pub enum KElement {
  Class(KClass),
  Constructor(KConstructor),
  File(KFile),
  Function(KFunction),
  FunctionReference,
  Hidden(KHiddenElement),
  MultifileFacade(Vec<String>),
  Property(KProperty),
}

/// `KHiddenElement`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KHiddenElement {
  Generic,
  /// The single instance for a companion object. This is a static field in the associated class.
  CompanionInstance,
  /// A method or field that a companion object declared but which is implemented in or forwarded from the associated class.
  CompanionItem,
  /// The single instance for an object. This is a static field in the object itself.
  ObjectInstance,
  /// A default method or constructor implementation.
  DefaultImpl,
}

/// `KProperty.PropertyMethod`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyMethod {
  Getter,
  Setter,
}

/// `KClass`
#[derive(Debug)]
pub struct KClass {
  pub proto: proto::Class,
  pub resolver: Option<Arc<MetadataNameResolver>>,
}

impl KClass {
  pub fn flags(&self) -> i32 {
    self.proto.flags()
  }

  pub fn resolver(&self) -> Result<&MetadataNameResolver> {
    self.resolver.as_deref().ok_or_else(|| DecompError::null("class metadata without strings"))
  }
}

/// `KFile`
#[derive(Debug)]
pub struct KFile {
  pub proto: proto::Package,
  pub resolver: Option<Arc<MetadataNameResolver>>,
  pub multifile_name: Option<String>,
}

/// A method of a class by name and descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodRef {
  pub name: String,
  pub desc: String,
}

impl MethodRef {
  pub fn of(mt: &StructMethod) -> Self {
    MethodRef { name: mt.name.to_string(), desc: mt.descriptor.to_string() }
  }

  pub fn key(&self) -> String {
    make_unique_key(&self.name, &self.desc)
  }
}

/// `KType`: a Kotlin type and its JVM type (the Java class extends `VarType`).
#[derive(Debug, Clone)]
pub struct KType {
  pub var_type: VarType,
  pub kotlin_type: String,
  pub is_nullable: bool,
  pub type_arguments: Option<Vec<TypeArgument>>,
  pub is_unsigned_type: bool,
  pub type_parameter_name: Option<String>,
  pub type_alias_name: Option<String>,
}

/// `KType.TypeArgument`
#[derive(Debug, Clone)]
pub struct TypeArgument {
  pub type_: KType,
  pub type_projection: Projection,
}

/// The unsigned `KType` constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsignedType {
  UByte,
  UShort,
  UInt,
  ULong,
}

impl KType {
  /// A type of the `KType` constants (a new `VarType` object with the fields of the given type).
  fn constant(t: CodeType, value: &str, kotlin_type: &str, is_unsigned_type: bool) -> KType {
    KType {
      var_type: VarType::new(t, 0, Some(value)),
      kotlin_type: kotlin_type.to_string(),
      is_nullable: false,
      type_arguments: None,
      is_unsigned_type,
      type_parameter_name: None,
      type_alias_name: None,
    }
  }

  /// `KType.UNIT`
  pub fn unit() -> KType {
    Self::constant(CodeType::Void, "V", "kotlin/Unit", false)
  }

  /// `KType.NOTHING`
  pub fn nothing() -> KType {
    Self::constant(CodeType::Object, "java/lang/Void", "kotlin/Nothing", false)
  }

  /// The unsigned constant (`UBYTE`, ...) this type equals, by `VarType.equals`.
  pub fn unsigned_constant(&self) -> Option<UnsignedType> {
    if !self.is_unsigned_type {
      return None;
    }
    let candidates = [
      (UnsignedType::ULong, Self::constant(CodeType::Long, "J", "kotlin/ULong", true)),
      (UnsignedType::UByte, Self::constant(CodeType::Byte, "B", "kotlin/UByte", true)),
      (UnsignedType::UShort, Self::constant(CodeType::Short, "S", "kotlin/UShort", true)),
      (UnsignedType::UInt, Self::constant(CodeType::Int, "I", "kotlin/UInt", true)),
    ];
    candidates.into_iter().find(|(_, c)| c.var_type == self.var_type).map(|(u, _)| u)
  }

  /// `KType.from(type, resolver)`
  pub fn from(t: &proto::Type, resolver: &MetadataNameResolver) -> Result<KType> {
    let kotlin_type = match t.class_name {
      Some(n) => resolver.resolve(n)?,
      None => "kotlin/Any".to_string(),
    };
    let is_nullable = t.nullable();

    // short-circuit for known types
    if !is_nullable {
      let existing = match kotlin_type.as_str() {
        "kotlin/Unit" => Some(Self::unit()),
        "kotlin/Nothing" => Some(Self::nothing()),
        "kotlin/UByte" => Some(Self::constant(CodeType::Byte, "B", "kotlin/UByte", true)),
        "kotlin/UShort" => Some(Self::constant(CodeType::Short, "S", "kotlin/UShort", true)),
        "kotlin/UInt" => Some(Self::constant(CodeType::Int, "I", "kotlin/UInt", true)),
        "kotlin/ULong" => Some(Self::constant(CodeType::Long, "J", "kotlin/ULong", true)),
        _ => None,
      };
      if let Some(existing) = existing {
        return Ok(existing);
      }
    }

    let type_arguments = if !t.argument.is_empty() {
      let mut args = Vec::with_capacity(t.argument.len());
      for argument in &t.argument {
        let at = match &argument.r#type {
          Some(at) => KType::from(at, resolver)?,
          None => KType::from(&proto::Type::default(), resolver)?,
        };
        args.push(TypeArgument { type_: at, type_projection: proto::enum_or(argument.projection, Projection::Inv) });
      }
      Some(args)
    } else {
      None
    };

    let mut jvm_desc = ktypes::get_java_signature(&kotlin_type, is_nullable)?;
    if kotlin_type == "kotlin/Array" {
      let array_type = type_arguments.as_ref().and_then(|a| a.first()).ok_or_else(|| DecompError::null("array type without type argument"))?;
      if array_type.type_projection == Projection::In {
        jvm_desc = "[Ljava/lang/Object;".to_string(); // `in` variance is erased to `Object` (to allow any supertype to be passed in)
      } else {
        jvm_desc = format!("[{}", array_type.type_.var_type);
      }
    }
    let var_type = VarType::from_signature(&jvm_desc)?;

    let type_parameter_name = match t.type_parameter_name {
      Some(n) => Some(resolver.resolve(n)?),
      None => None,
    };
    let type_alias_name = match t.type_alias_name {
      Some(n) => Some(resolver.resolve(n)?),
      None => None,
    };

    Ok(KType { var_type, kotlin_type, is_nullable, type_arguments, is_unsigned_type: false, type_parameter_name, type_alias_name })
  }

  /// `KType.from(type, resolver)` of an optional message field (the default instance if absent).
  pub fn from_opt(t: Option<&proto::Type>, resolver: &MetadataNameResolver) -> Result<KType> {
    match t {
      Some(t) => KType::from(t, resolver),
      None => KType::from(&proto::Type::default(), resolver),
    }
  }

  /// `KType.from(tableIndex, resolver, typeTable)`
  pub fn from_table(table_index: i32, resolver: &MetadataNameResolver, type_table: Option<&proto::TypeTable>) -> Result<KType> {
    let types: &[proto::Type] = type_table.map(|t| t.r#type.as_slice()).unwrap_or(&[]);
    let t = usize::try_from(table_index)
      .ok()
      .and_then(|i| types.get(i))
      .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", table_index, types.len())))?;
    KType::from(t, resolver)
  }
}

/// `KTypeParameter`
#[derive(Debug, Clone)]
pub struct KTypeParameter {
  pub reified: bool,
  pub variance: Variance,
  pub upper_bounds: Vec<KType>,
  pub name: String,
  pub id: i32,
}

impl KTypeParameter {
  pub fn from(p: &proto::TypeParameter, resolver: &MetadataNameResolver) -> Result<KTypeParameter> {
    let mut upper_bounds = Vec::with_capacity(p.upper_bound.len());
    for t in &p.upper_bound {
      upper_bounds.push(KType::from(t, resolver)?);
    }
    Ok(KTypeParameter {
      reified: p.reified(),
      variance: proto::enum_or(p.variance, Variance::Inv),
      upper_bounds,
      name: resolver.resolve(p.name())?,
      id: p.id(),
    })
  }
}

/// `KParameter`
#[derive(Debug, Clone)]
pub struct KParameter {
  pub flags: i32,
  pub name: String,
  pub type_: KType,
  pub vararg_type: Option<KType>,
  pub type_id: i32,
}

impl KParameter {
  fn from_proto(p: &proto::ValueParameter, resolver: &MetadataNameResolver, always_vararg_type: bool) -> Result<KParameter> {
    let vararg_type = if always_vararg_type || p.vararg_element_type.is_some() {
      Some(KType::from_opt(p.vararg_element_type.as_ref(), resolver)?)
    } else {
      None
    };
    Ok(KParameter {
      flags: p.flags(),
      name: resolver.resolve(p.name())?,
      type_: KType::from_opt(p.r#type.as_ref(), resolver)?,
      vararg_type,
      type_id: p.type_id(),
    })
  }
}

/// `KPropertyAccessor`
#[derive(Debug, Clone)]
pub struct KPropertyAccessor {
  pub flags: i32,
  pub method: MethodRef,
}

/// The `initializer` supplier of a `KProperty`.
#[derive(Debug, Clone)]
pub enum KInitializer {
  /// `wrapper.getStaticFieldInitializers().getWithKey(key)`
  Static(String),
  /// `wrapper.getDynamicFieldInitializers().getWithKey(key)`
  Dynamic(String),
  /// `new KConstExprent(new ConstExprent(constType, constant.value, null))`
  Constant { const_type: VarType, unsigned: Option<UnsignedType>, value: ConstValue },
}

/// `KProperty`
#[derive(Debug)]
pub struct KProperty {
  pub name: String,
  pub type_: Option<KType>,
  pub flags: i32,
  pub getter: Option<KPropertyAccessor>,
  pub setter: Option<KPropertyAccessor>,
  pub setter_param_name: Option<String>,
  pub initializer: Option<KInitializer>,
  pub annotations: Vec<Annotation>,
  pub class_name: String,
}

/// Where the default arguments of a function or constructor come from (`defaultArgsSupplier`).
#[derive(Debug, Clone)]
pub enum DefaultArgsSource {
  /// `DefaultArgsMap.from(wrapper.getMethodWrapper(defaults), wrapper.getMethodWrapper(calling), parameters)`
  Method { defaults: MethodRef, calling: MethodRef },
  /// `DefaultArgsMap.fromAnnotation(classStruct)`
  Annotation { class_name: String },
  /// `KFunction.FAILED_LAMBDA` throws when asked for its default arguments
  Failed,
}

/// `KFunction`
#[derive(Debug)]
pub struct KFunction {
  pub name: String,
  pub parameters: Vec<KParameter>,
  pub type_parameters: Vec<KTypeParameter>,
  pub return_type: KType,
  pub flags: i32,
  pub context_receiver_types: Vec<KType>,
  /// `methodSupplier`/`methodStruct`, `None` for `FAILED_LAMBDA`
  pub method: Option<MethodRef>,
  pub receiver_type: Option<KType>,
  pub contract: Option<KContract>,
  pub known_override: bool,
  pub default_args: DefaultArgsSource,
  /// `classStruct`, `None` for `FAILED_LAMBDA`
  pub class_name: Option<String>,
  /// `this == KFunction.FAILED_LAMBDA`
  pub failed_lambda: bool,
}

impl KFunction {
  /// `KFunction.FAILED_LAMBDA`
  pub fn failed_lambda() -> KFunction {
    KFunction {
      name: "failed-lambda".to_string(),
      parameters: Vec::new(),
      type_parameters: Vec::new(),
      return_type: KType::nothing(),
      flags: 0,
      context_receiver_types: Vec::new(),
      method: None,
      receiver_type: None,
      contract: None,
      known_override: false,
      default_args: DefaultArgsSource::Failed,
      class_name: None,
      failed_lambda: true,
    }
  }
}

/// `KConstructor`
#[derive(Debug)]
pub struct KConstructor {
  pub parameters: Vec<KParameter>,
  pub flags: i32,
  /// `methodSupplier`/`methodStruct`, `None` for annotation classes
  pub method: Option<MethodRef>,
  pub is_primary: bool,
  pub default_args: DefaultArgsSource,
  pub class_name: String,
  pub class_flags: i32,
}

/// `KContract`
#[derive(Debug, Clone)]
pub struct KContract {
  pub effects: Vec<KEffect>,
}

/// `KContract.KEffect`
#[derive(Debug, Clone)]
pub struct KEffect {
  pub type_: Option<EffectType>,
  pub expressions: Vec<KExpression>,
  pub conditional_conclusion: Option<KExpression>,
  pub kind: Option<InvocationKind>,
}

/// The parameter a contract expression refers to (`THIS_TYPE` is the receiver placeholder).
#[derive(Debug, Clone)]
pub enum ParamRef {
  This,
  Param(Box<KParameter>),
}

impl ParamRef {
  /// The `KParameter` (`new KParameter(0, "this", KType.NOTHING, null, 0)` for the receiver).
  pub fn param(&self) -> KParameter {
    match self {
      ParamRef::This => KParameter { flags: 0, name: "this".to_string(), type_: KType::nothing(), vararg_type: None, type_id: 0 },
      ParamRef::Param(p) => (**p).clone(),
    }
  }
}

/// `KContract.KExpression`
#[derive(Debug, Clone)]
pub struct KExpression {
  pub flags: i32,
  pub value_parameter_reference: Option<ParamRef>,
  pub constant_value: Option<ConstantValue>,
  pub instanceof_type: Option<KType>,
  pub and_arguments: Vec<KExpression>,
  pub or_arguments: Vec<KExpression>,
}

impl KContract {
  pub fn from(p: &proto::Contract, params: &[KParameter], resolver: &MetadataNameResolver, type_table: Option<&proto::TypeTable>) -> Result<KContract> {
    let mut effects = Vec::with_capacity(p.effect.len());
    for e in &p.effect {
      effects.push(KEffect::from(e, params, resolver, type_table)?);
    }
    Ok(KContract { effects })
  }
}

impl KEffect {
  fn from(p: &proto::Effect, params: &[KParameter], resolver: &MetadataNameResolver, type_table: Option<&proto::TypeTable>) -> Result<KEffect> {
    let type_ = proto::known_enum(p.effect_type);
    let mut expressions = Vec::with_capacity(p.effect_constructor_argument.len());
    for e in &p.effect_constructor_argument {
      expressions.push(KExpression::from(e, params, resolver, type_table)?);
    }
    let conditional_conclusion = match &p.conclusion_of_conditional_effect {
      Some(e) => Some(KExpression::from(e, params, resolver, type_table)?),
      None => None,
    };
    let kind = proto::known_enum(p.kind);
    Ok(KEffect { type_, expressions, conditional_conclusion, kind })
  }
}

impl KExpression {
  fn from(p: &proto::Expression, params: &[KParameter], resolver: &MetadataNameResolver, type_table: Option<&proto::TypeTable>) -> Result<KExpression> {
    let _g = crate::util::depth::guard()?;
    let flags = p.flags();
    let value_parameter_reference = match p.value_parameter_reference {
      Some(0) => Some(ParamRef::This),
      Some(index) => {
        let param = usize::try_from(index - 1)
          .ok()
          .and_then(|i| params.get(i))
          .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index - 1, params.len())))?;
        Some(ParamRef::Param(Box::new(param.clone())))
      }
      None => None,
    };

    let constant_value = proto::known_enum(p.constant_value);
    let instanceof_type = if let Some(t) = &p.is_instance_type {
      Some(KType::from(t, resolver)?)
    } else if let Some(id) = p.is_instance_type_id {
      Some(KType::from_table(id, resolver, type_table)?)
    } else {
      None
    };
    let mut and_arguments = Vec::with_capacity(p.and_argument.len());
    for a in &p.and_argument {
      and_arguments.push(KExpression::from(a, params, resolver, type_table)?);
    }
    let mut or_arguments = Vec::with_capacity(p.or_argument.len());
    for a in &p.or_argument {
      or_arguments.push(KExpression::from(a, params, resolver, type_table)?);
    }
    Ok(KExpression { flags, value_parameter_reference, constant_value, instanceof_type, and_arguments, or_arguments })
  }
}

// ----------------------------------------------------------------------------
// plugin data of the class structures
// ----------------------------------------------------------------------------

/// `getAttribute(KElement.KEY)`
pub fn kelement_of_class(cl: &StructClass) -> Option<Arc<KElement>> {
  cl.plugin_data.get_as::<KElement>(KELEMENT_KEY)
}

pub fn kelement_of_method(mt: &StructMethod) -> Option<Arc<KElement>> {
  mt.plugin_data.get_as::<KElement>(KELEMENT_KEY)
}

pub fn kelement_of_field(fd: &StructField) -> Option<Arc<KElement>> {
  fd.plugin_data.get_as::<KElement>(KELEMENT_KEY)
}

fn put_class(cl: &StructClass, el: Arc<KElement>) {
  cl.plugin_data.put(KELEMENT_KEY, el);
}

fn put_method(mt: &StructMethod, el: Arc<KElement>) {
  mt.plugin_data.put(KELEMENT_KEY, el);
}

fn put_field(fd: &StructField, el: Arc<KElement>) {
  fd.plugin_data.put(KELEMENT_KEY, el);
}

fn hidden(h: KHiddenElement) -> Arc<KElement> {
  Arc::new(KElement::Hidden(h))
}

/// `cl.getAttributes().put(KElement.KEY, element)`
pub fn put_class_element(cl: &StructClass, el: KElement) {
  put_class(cl, Arc::new(el));
}

/// `getAttribute(KConstructor.PRIMARY_CONSTRUCTOR)`
pub fn primary_constructor(cl: &StructClass) -> Option<Arc<KElement>> {
  cl.plugin_data.get_as::<KElement>(PRIMARY_CONSTRUCTOR_KEY)
}

/// `getAttribute(KProperty.PropertyMethod.KEY)`
pub fn property_method(mt: &StructMethod) -> Option<PropertyMethod> {
  mt.plugin_data.get_as::<PropertyMethod>(PROPERTY_METHOD_KEY).map(|p| *p)
}

/// Fields and methods added to a class after loading.
#[derive(Debug, Default)]
pub struct AddedMembers {
  pub fields: RwLock<Vec<Arc<StructField>>>,
  pub methods: RwLock<Vec<Arc<StructMethod>>>,
}

fn added_members(cl: &StructClass) -> Option<Arc<AddedMembers>> {
  cl.plugin_data.get_as::<AddedMembers>(ADDED_MEMBERS_KEY)
}

fn added_members_or_create(cl: &StructClass) -> Arc<AddedMembers> {
  match added_members(cl) {
    Some(m) => m,
    None => {
      let m = Arc::new(AddedMembers::default());
      cl.plugin_data.put(ADDED_MEMBERS_KEY, m.clone());
      m
    }
  }
}

/// `cl.getFields()`, including the fields the Kotlin parsing added.
pub fn class_fields(cl: &StructClass) -> Vec<Arc<StructField>> {
  let mut res: Vec<Arc<StructField>> = cl.get_fields().iter().cloned().collect();
  if let Some(m) = added_members(cl) {
    if let Ok(f) = m.fields.read() {
      res.extend(f.iter().cloned());
    }
  }
  res
}

/// `cl.getMethods()`, including the methods the Kotlin parsing added.
pub fn class_methods(cl: &StructClass) -> Vec<Arc<StructMethod>> {
  let mut res: Vec<Arc<StructMethod>> = cl.get_methods().iter().cloned().collect();
  if let Some(m) = added_members(cl) {
    if let Ok(ms) = m.methods.read() {
      res.extend(ms.iter().cloned());
    }
  }
  res
}

/// `cl.getMethod(name, descriptor)` (an added method with the key is the one found)
pub fn find_method(cl: &StructClass, name: &str, desc: &str) -> Option<Arc<StructMethod>> {
  if let Some(m) = added_members(cl) {
    if let Ok(ms) = m.methods.read() {
      if let Some(mt) = ms.iter().rev().find(|m| m.name == name && m.descriptor == desc) {
        return Some(mt.clone());
      }
    }
  }
  cl.get_method(name, desc).cloned()
}

/// `cl.getField(name, descriptor)` (an added field with the key is the one found)
pub fn find_field(cl: &StructClass, name: &str, desc: &str) -> Option<Arc<StructField>> {
  if let Some(m) = added_members(cl) {
    if let Ok(fs) = m.fields.read() {
      if let Some(fd) = fs.iter().rev().find(|f| f.name == name && f.descriptor == desc) {
        return Some(fd.clone());
      }
    }
  }
  cl.get_field(name, desc).cloned()
}

// ----------------------------------------------------------------------------
// parsing
// ----------------------------------------------------------------------------

/// `KFunction.parse(classStruct, resolver, typeTable, protoFunctions, isSyntheticFunction, companionParent)`
pub fn parse_functions(
  class_struct: &StructClass,
  resolver: Option<&MetadataNameResolver>,
  type_table: Option<&proto::TypeTable>,
  proto_functions: &[proto::Function],
  is_synthetic_function: bool,
  companion_parent: Option<&StructClass>,
) -> Result<()> {
  let resolver = match resolver {
    Some(r) => r,
    None => return Ok(()),
  };

  for function in proto_functions {
    let default_signature = proto::JvmMethodSignature::default();
    let jvm_data = function.method_signature.as_ref().unwrap_or(&default_signature);

    let flags = function.flags();

    let name = resolver.resolve(function.name())?;

    let mut parameters = Vec::with_capacity(function.value_parameter.len());
    for p in &function.value_parameter {
      parameters.push(KParameter::from_proto(p, resolver, false)?);
    }

    let receiver_type = match &function.receiver_type {
      Some(t) => Some(KType::from(t, resolver)?),
      None => None,
    };

    let return_type = KType::from_opt(function.return_type.as_ref(), resolver)?;

    let lookup_name = match jvm_data.name {
      Some(n) => resolver.resolve(n)?,
      None => name.clone(),
    };
    let mut method_lookup = match jvm_data.desc {
      Some(d) => find_method(class_struct, &lookup_name, &resolver.resolve(d)?),
      None => None,
    };

    if method_lookup.is_none() {
      let mut desc = String::from("(");
      if let Some(r) = &receiver_type {
        desc.push_str(&r.var_type.to_string());
      }

      for parameter in &parameters {
        desc.push_str(&parameter.type_.var_type.to_string());
      }

      desc.push(')');
      desc.push_str(&return_type.var_type.to_string());

      method_lookup = find_method(class_struct, &lookup_name, &desc);

      if method_lookup.is_none() {
        if IS_SUSPEND.get(flags) && name == "<anonymous>" {
          //TODO suspend function support at large
          continue;
        }
        decompiler_context::log(&format!("Couldn't find method {} {} in class {}", name, desc, class_struct.qualified_name), Severity::Error);
        continue;
      }

      if let Some(parent) = companion_parent {
        if let Some(in_parent) = find_method(parent, &lookup_name, &desc) {
          put_method(&in_parent, hidden(KHiddenElement::CompanionItem));
        }
      }
    }
    let method = match method_lookup {
      Some(m) => m,
      None => continue,
    };

    let mut type_parameters = Vec::with_capacity(function.type_parameter.len());
    for tp in &function.type_parameter {
      type_parameters.push(KTypeParameter::from(tp, resolver)?);
    }

    let mut context_receiver_types = Vec::with_capacity(function.context_receiver_type.len());
    for t in &function.context_receiver_type {
      context_receiver_types.push(KType::from(t, resolver)?);
    }

    let is_static = method.has_modifier(ACC_STATIC);
    let default_args_name = format!("{}$default", name);
    let mut default_args_desc = String::from("(");
    if !is_static {
      default_args_desc.push('L');
      default_args_desc.push_str(&class_struct.qualified_name);
      default_args_desc.push(';');
    }
    if let Some(r) = &receiver_type {
      default_args_desc.push_str(&r.var_type.to_string());
    }
    for parameter in &parameters {
      if let Some(tp_name) = &parameter.type_.type_parameter_name {
        let bound = type_parameters
          .iter()
          .find(|tp| &tp.name == tp_name)
          .map(|tp| &tp.upper_bounds)
          .filter(|bounds| bounds.len() == 1)
          .and_then(|bounds| bounds.first());
        match bound {
          Some(b) => default_args_desc.push_str(&b.var_type.to_string()),
          None => default_args_desc.push_str("Ljava/lang/Object;"),
        }
      } else {
        default_args_desc.push_str(&parameter.type_.var_type.to_string());
      }
    }

    default_args_desc.push_str(&"I".repeat(parameters.len() / 32 + 1));
    default_args_desc.push_str("Ljava/lang/Object;)");
    default_args_desc.push_str(&return_type.var_type.to_string());

    if let Some(default_method) = find_method(class_struct, &default_args_name, &default_args_desc) {
      put_method(&default_method, hidden(KHiddenElement::DefaultImpl));
    }

    if let Some(parent) = companion_parent {
      if let Some(in_parent) = find_method(parent, &default_args_name, &default_args_desc) {
        put_method(&in_parent, hidden(KHiddenElement::DefaultImpl));
      }
    }

    let default_args = DefaultArgsSource::Method {
      defaults: MethodRef { name: default_args_name, desc: default_args_desc },
      calling: MethodRef::of(&method),
    };

    let visibility = VISIBILITY.get(flags);

    let known_override = visibility != Some(Visibility::Private)
      && visibility != Some(Visibility::PrivateToThis)
      && visibility != Some(Visibility::Local)
      && super::kutils::search_for_method(Some(class_struct), &method.name, &method.method_descriptor()?, false)?;

    let contract = match &function.contract {
      Some(c) => Some(KContract::from(c, &parameters, resolver, type_table)?),
      None => None,
    };

    let k_function = Arc::new(KElement::Function(KFunction {
      name,
      parameters,
      type_parameters,
      return_type,
      flags,
      context_receiver_types,
      method: Some(MethodRef::of(&method)),
      receiver_type,
      contract,
      known_override,
      default_args,
      class_name: Some(class_struct.qualified_name.clone()),
      failed_lambda: false,
    }));

    put_method(&method, k_function.clone());

    if is_synthetic_function {
      put_class(class_struct, k_function);
    }
  }
  Ok(())
}

fn annotations_of(attrs: &crate::structs::attr::Attributes, annotations: &mut Vec<Annotation>) {
  if let Some(a) = &attrs.runtime_visible_annotations() {
    annotations.extend(a.iter().cloned());
  }
  if let Some(a) = &attrs.runtime_invisible_annotations() {
    annotations.extend(a.iter().cloned());
  }
}

/// `KProperty.DEPRECATED_ANNOTATION`
fn deprecated_annotation() -> Annotation {
  Annotation {
    class_name: "kotlin/Deprecated".to_string(),
    par_names: vec!["message".to_string()],
    par_values: vec![crate::structs::annotation::AnnotationValue::Const {
      type_: crate::structs::gen::var_type::VARTYPE_STRING,
      value: ConstValue::str("Deprecated by attribute.".to_string()),
    }],
  }
}

/// `KProperty.parse(classStruct, protoProperties, nameResolver, companionParent)`
pub fn parse_properties(
  class_struct: &StructClass,
  proto_properties: &[proto::Property],
  name_resolver: Option<&MetadataNameResolver>,
  companion_parent: Option<&StructClass>,
) -> Result<()> {
  let name_resolver = match name_resolver {
    Some(r) => r,
    None => return Ok(()),
  };

  for property in proto_properties {
    let flags = property.flags();

    let default_signature = proto::JvmPropertySignature::default();
    let jvm_prop = property.property_signature.as_ref().unwrap_or(&default_signature);
    let default_field = proto::JvmFieldSignature::default();
    let jvm_field = jvm_prop.field.as_ref().unwrap_or(&default_field);
    let default_method = proto::JvmMethodSignature::default();

    let mut annotations: Vec<Annotation> = Vec::new();
    if let Some(synthetic_method) = &jvm_prop.synthetic_method {
      // Properties containing annotations receive a synthetic method which has the annotations in place of the property.
      // https://github.com/JetBrains/kotlin/blob/master/core/metadata.jvm/src/jvm_metadata.proto#L84
      let method_name = name_resolver.resolve(synthetic_method.name())?;
      let desc = name_resolver.resolve(synthetic_method.desc())?;
      if let Some(method) = find_method(class_struct, &method_name, &desc) {
        put_method(&method, hidden(KHiddenElement::Generic));
        annotations_of(&method.attributes, &mut annotations);
      }
    }

    let name = name_resolver.resolve(property.name())?;

    let mut prop_desc: Option<String> = None;
    let mut type_: Option<KType> = None;
    if let Some(rt) = &property.return_type {
      let t = KType::from(rt, name_resolver)?;
      prop_desc = Some(ktypes::get_java_signature(&t.kotlin_type, rt.nullable())?);
      type_ = Some(t);
    }

    // Delegates create a hidden field containing the created delegate, so reference that instead
    let mut delegate_supplier: Option<KInitializer> = None;
    let mut delegate_field: Option<Arc<StructField>> = None;
    if IS_DELEGATED.get(flags) {
      let delegate_field_name = name_resolver.resolve(jvm_field.name())?;
      let delegate_desc = name_resolver.resolve(jvm_field.desc())?;
      delegate_field = find_field(class_struct, &delegate_field_name, &delegate_desc);
      if let Some(df) = &delegate_field {
        put_field(df, hidden(KHiddenElement::Generic));
        let key = make_unique_key(&delegate_field_name, &delegate_desc);
        if df.has_modifier(ACC_STATIC) {
          delegate_supplier = Some(KInitializer::Static(key));
        } else {
          delegate_supplier = Some(KInitializer::Dynamic(key));
        }
      }
    }

    let mut getter: Option<KPropertyAccessor> = None;
    let mut getter_method: Option<Arc<StructMethod>> = None;
    if HAS_GETTER.get(flags) {
      let g = jvm_prop.getter.as_ref().unwrap_or(&default_method);
      let method_name = name_resolver.resolve(g.name())?;
      let desc = name_resolver.resolve(g.desc())?;
      getter_method = find_method(class_struct, &method_name, &desc);
      if let Some(gm) = &getter_method {
        getter = Some(KPropertyAccessor { flags: property.getter_flags(), method: MethodRef { name: method_name.clone(), desc: desc.clone() } });

        if prop_desc.is_none() {
          let d = &gm.descriptor;
          prop_desc = Some(d.get(d.find(')').map(|i| i + 1).unwrap_or(0)..).unwrap_or("").to_string());
        }
      }

      if let Some(parent) = companion_parent {
        if let Some(in_parent) = find_method(parent, &method_name, &desc) {
          put_method(&in_parent, hidden(KHiddenElement::CompanionItem));
        }
      }
    }

    let mut setter: Option<KPropertyAccessor> = None;
    let mut setter_method: Option<Arc<StructMethod>> = None;
    let mut setter_param_name: Option<String> = None;
    if HAS_SETTER.get(flags) {
      let s = jvm_prop.setter.as_ref().unwrap_or(&default_method);
      let method_name = name_resolver.resolve(s.name())?;
      let desc = name_resolver.resolve(s.desc())?;
      setter_method = find_method(class_struct, &method_name, &desc);
      if setter_method.is_some() {
        setter = Some(KPropertyAccessor { flags: property.setter_flags(), method: MethodRef { name: method_name.clone(), desc: desc.clone() } });
        let default_parameter = proto::ValueParameter::default();
        let svp = property.setter_value_parameter.as_ref().unwrap_or(&default_parameter);
        setter_param_name = Some(name_resolver.resolve(svp.name())?);
      }

      if let Some(parent) = companion_parent {
        if let Some(in_parent) = find_method(parent, &method_name, &desc) {
          put_method(&in_parent, hidden(KHiddenElement::CompanionItem));
        }
      }
    }

    let mut field: Option<Arc<StructField>> = None;
    let mut field_in_parent = false;
    if jvm_prop.field.is_some() {
      let field_name = match jvm_field.name {
        Some(n) => name_resolver.resolve(n)?,
        None => name.clone(),
      };
      let field_desc = match jvm_field.desc {
        Some(d) => Some(name_resolver.resolve(d)?),
        None => prop_desc.clone(),
      };

      if let Some(field_desc) = field_desc {
        field = find_field(class_struct, &field_name, &field_desc);

        if let Some(parent) = companion_parent {
          // Companion objects put fields in the parent class sometimes
          if let Some(in_parent) = find_field(parent, &field_name, &field_desc) {
            put_field(&in_parent, hidden(KHiddenElement::CompanionItem));

            if field.is_none() {
              field = Some(in_parent);
              field_in_parent = true;
            }
          }
        }
      } else {
        for f in class_fields(class_struct) {
          if f.name == name {
            prop_desc = Some(f.descriptor.to_string());
            field = Some(f);
            break;
          }
        }
      }
    }

    if HAS_ANNOTATIONS.get(flags) && annotations.is_empty() {
      if let Some(f) = &field {
        annotations_of(&f.attributes, &mut annotations);
        if f.attributes.deprecated() {
          annotations.push(deprecated_annotation());
        }
      }
    }

    let var_type = match &prop_desc {
      Some(d) => VarType::from_signature(d)?,
      None => crate::structs::gen::var_type::VARTYPE_OBJECT,
    };

    let key = make_unique_key(&name, &var_type.to_string());
    let initializer: Option<KInitializer>;

    if let Some(ds) = delegate_supplier {
      initializer = Some(ds);
      field = delegate_field;
    } else {
      match &field {
        None => initializer = None,
        Some(f) => {
          if let Some(index) = f.attributes.constant_value() {
            // the constant pool of the class holding the field
            let container = if field_in_parent { companion_parent } else { Some(class_struct) };
            let container = container.ok_or_else(|| DecompError::null("field container"))?;
            let constant = container.pool().get_primitive_constant(index)?;
            let (const_type, unsigned) = match &type_ {
              Some(t) => (t.var_type.clone(), t.unsigned_constant()),
              None => (var_type.clone(), None),
            };
            initializer = Some(KInitializer::Constant { const_type, unsigned, value: constant.value.clone() });
          } else if f.has_modifier(ACC_STATIC) {
            initializer = Some(KInitializer::Static(key));
          } else {
            initializer = Some(KInitializer::Dynamic(key));
          }
        }
      }
    }

    let kprop = Arc::new(KElement::Property(KProperty {
      name,
      type_,
      flags,
      getter,
      setter,
      setter_param_name,
      initializer,
      annotations,
      class_name: class_struct.qualified_name.clone(),
    }));

    if let Some(f) = &field {
      put_field(f, kprop.clone());
    }
    if let Some(gm) = &getter_method {
      put_method(gm, kprop.clone());
      gm.plugin_data.put(PROPERTY_METHOD_KEY, Arc::new(PropertyMethod::Getter));
    }
    if let Some(sm) = &setter_method {
      put_method(sm, kprop.clone());
      sm.plugin_data.put(PROPERTY_METHOD_KEY, Arc::new(PropertyMethod::Setter));
    }

    if field_in_parent {
      // pretend the field is present in the class if it's a companion field in the parent class
      // why do you do this kotlin
      let added = added_members_or_create(class_struct);
      if let Some(f) = &field {
        if let Ok(mut fs) = added.fields.write() {
          fs.push(f.clone());
        }
      }
      let methods = added.methods.write();
      if let Ok(mut ms) = methods {
        if let Some(gm) = &getter_method {
          ms.push(gm.clone());
        }
        if let Some(sm) = &setter_method {
          ms.push(sm.clone());
        }
      };
    }
  }
  Ok(())
}

/// `KConstructor.parse(classStruct, protoClass, resolver)`
pub fn parse_constructors(class_struct: &StructClass, proto_class: &proto::Class, resolver: Option<&MetadataNameResolver>) -> Result<()> {
  let resolver = match resolver {
    Some(r) => r,
    None => return Ok(()),
  };

  let class_flags = proto_class.flags();
  if MODALITY.get(class_flags) == Some(Modality::Abstract) {
    return Ok(());
  }

  if proto_class.constructor.is_empty() {
    return Ok(());
  }

  for constructor in &proto_class.constructor {
    let mut parameters = Vec::with_capacity(constructor.value_parameter.len());
    for p in &constructor.value_parameter {
      // the vararg element type is always read (the default type if absent)
      parameters.push(KParameter::from_proto(p, resolver, true)?);
    }

    let flags = constructor.flags();

    let default_signature = proto::JvmMethodSignature::default();
    let signature = constructor.constructor_signature.as_ref().unwrap_or(&default_signature);
    let desc = resolver.resolve(signature.desc())?;
    let method = match find_method(class_struct, "<init>", &desc) {
      Some(m) => m,
      None => {
        if CLASS_KIND.get(class_flags) == Some(ClassKind::AnnotationClass) {
          // Annotation classes are very odd and don't actually have a constructor under the hood
          let k_constructor = KConstructor {
            parameters,
            flags,
            method: None,
            is_primary: true,
            default_args: DefaultArgsSource::Annotation { class_name: class_struct.qualified_name.clone() },
            class_name: class_struct.qualified_name.clone(),
            class_flags,
          };
          class_struct.plugin_data.put(PRIMARY_CONSTRUCTOR_KEY, Arc::new(KElement::Constructor(k_constructor)));
          return Ok(());
        }

        decompiler_context::log(&format!("Method <init>{} not found in {}", desc, class_struct.qualified_name), Severity::Warn);
        continue;
      }
    };

    let is_primary = !IS_SECONDARY.get(flags);

    let mut default_args_desc = String::from("(");
    if CLASS_KIND.get(class_flags) == Some(ClassKind::EnumClass) {
      // Kotlin drops hidden name/ordinal parameters for enum allConstructors in its metadata
      default_args_desc.push_str("Ljava/lang/String;I");
    }

    for parameter in &parameters {
      default_args_desc.push_str(&parameter.type_.var_type.to_string());
    }

    default_args_desc.push_str(&"I".repeat(parameters.len() / 32 + 1));
    default_args_desc.push_str("Lkotlin/jvm/internal/DefaultConstructorMarker;)V");

    if let Some(default_method) = find_method(class_struct, "<init>", &default_args_desc) {
      put_method(&default_method, hidden(KHiddenElement::DefaultImpl));
    }

    let k_constructor = Arc::new(KElement::Constructor(KConstructor {
      parameters,
      flags,
      method: Some(MethodRef::of(&method)),
      is_primary,
      default_args: DefaultArgsSource::Method { defaults: MethodRef { name: "<init>".to_string(), desc: default_args_desc }, calling: MethodRef::of(&method) },
      class_name: class_struct.qualified_name.clone(),
      class_flags,
    }));
    put_method(&method, k_constructor.clone());

    if is_primary {
      class_struct.plugin_data.put(PRIMARY_CONSTRUCTOR_KEY, k_constructor);
    }
  }
  Ok(())
}
