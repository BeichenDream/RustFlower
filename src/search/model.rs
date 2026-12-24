use std::sync::Arc;

use fixedbitset::FixedBitSet;
use serde::{Deserialize, Serialize};
use crate::code::code_constants::*;
use crate::structs::attr::CodeLocation;
use crate::structs::consts::{ConstantPool, ConstantPoolScratch, PooledConstant};
use crate::structs::struct_class::ReadMode;
use crate::structs::struct_class::StructClass;
use crate::util::data_input::DataInput;
use crate::DecompError;

use super::method_query::MethodSearch;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const STRING: i64 = 0;
pub const METHOD: i64 = 1;
const FIELD: i64 = 2;
const TYPE: i64 = 3;
pub(super) const DYNAMIC: i64 = 4;

pub(super) fn normalize_owner(owner: String) -> String {
  if owner.contains('.') {
    owner.replace('.', "/")
  } else {
    owner
  }
}

/// A symbol resolves to a different constant pool index in each class.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Target<'a> {
  pub kind: i64,
  pub owner: &'a str,
  pub name: &'a str,
  pub descriptor: &'a str,
}

impl<'a> Target<'a> {
  pub fn family(self) -> (i64, &'a str, &'a str) {
    (self.kind, self.owner, self.name)
  }

  fn member(kind: i64, owner: &'a str, name: &'a str, descriptor: &'a str) -> Self {
    Self { kind, owner, name, descriptor }
  }

  pub fn string(value: &'a str) -> Self {
    Self::member(STRING, "", value, "")
  }

  pub(super) fn class(name: &'a str) -> Self {
    Self::member(TYPE, name, "", "")
  }

  pub fn result_target(self) -> Result<Arc<ReferencedTarget>> {
    let target = match self.kind {
      STRING => ReferencedTarget::String { value: self.name.to_owned() },
      TYPE => ReferencedTarget::Type { owner: self.owner.to_owned() },
      METHOD => ReferencedTarget::Method {
        owner: self.owner.to_owned(),
        name: self.name.to_owned(),
        descriptor: self.descriptor.to_owned(),
      },
      FIELD => ReferencedTarget::Field {
        owner: self.owner.to_owned(),
        name: self.name.to_owned(),
        descriptor: self.descriptor.to_owned(),
      },
      _ => return Err(DecompError::illegal_state("invalid reference target kind").into()),
    };
    Ok(Arc::new(target))
  }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DescriptorMatch {
  Exact,
  Parameters,
  Any,
}

#[derive(Clone, Copy)]
pub struct ReferencePattern<'a> {
  pub target: Target<'a>,
  pub descriptor_match: DescriptorMatch,
}

impl<'a> ReferencePattern<'a> {
  fn exact(target: Target<'a>) -> Self {
    Self {
      target,
      descriptor_match: DescriptorMatch::Exact,
    }
  }

  pub fn matches_descriptor(self, descriptor: &str) -> bool {
    match self.descriptor_match {
      DescriptorMatch::Exact => descriptor == self.target.descriptor,
      DescriptorMatch::Parameters => descriptor.starts_with(self.target.descriptor),
      DescriptorMatch::Any => true,
    }
  }

  pub fn matches(self, candidate: Target<'_>) -> bool {
    candidate.family() == self.target.family() && self.matches_descriptor(candidate.descriptor)
  }
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema), schemars(with = "QueryInput"))]
#[serde(try_from = "QueryInput")]
pub enum Query {
  Strings {
    value: String,
  },
  StringReferences {
    value: String,
  },
  MethodReferences(MethodSearch),
  FieldReferences {
    owner: String,
    name: String,
    descriptor: String,
  },
  TypeReferences {
    owner: String,
  },
  Subtypes {
    owner: String,
    #[serde(default)]
    direct: bool,
    #[serde(default)]
    include_interfaces: bool,
  },
  DispatchReferences(MethodSearch),
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum QueryInput {
  /// Search string constants by substring and return each containing class and full match value.
  Strings {
    /// Nonempty, case-sensitive substring. Example `License`.
    value: String,
  },
  /// Find instructions that load an exact string constant. Use `strings` to discover the full text first.
  StringReferences {
    /// Complete string value, with case and whitespace preserved.
    value: String,
  },
  /// Find instructions that read or write an exact field symbol.
  FieldReferences {
    /// Field owner encoded in the operand, in dotted or JVM internal form.
    owner: String,
    /// Exact JVM field name. Use `class_info` to find declared fields.
    name: String,
    /// JVM field descriptor, such as `I`, `Ljava/lang/String;` or `[B`.
    descriptor: String,
  },
  /// Find explicit class operands in bytecode. Use `type_uses` to also search declaration metadata.
  TypeReferences {
    /// Exact type name in dotted or JVM internal form. Example `java.lang.String`.
    owner: String,
  },
  /// Find subclasses, interface implementors and optionally subinterfaces using the loaded classpath.
  Subtypes {
    /// Base class or interface in dotted or JVM internal form.
    owner: String,
    /// Limit the traversal to one extends or implements edge. Defaults to false for transitive descendants.
    #[serde(default)]
    direct: bool,
    /// Include matching interface definitions in the output. Defaults to false, which returns class definitions.
    #[serde(default)]
    include_interfaces: bool,
  },
  // The method shapes declare their own kind so it is optional and appears beside the other fields in the schema.
  #[serde(untagged)]
  MethodSymbol {
    /// Defaults to `method_references` for exact bytecode owners. Select `dispatch_references` for possible virtual or interface dispatch.
    #[serde(default)]
    kind: MethodReferenceKind,
    /// `java.lang.String.length` matches overloads, `java.lang.String.length()` matches zero parameters,
    /// and `java/lang/String.length()I` matches the full JVM descriptor, including the return type.
    symbol: String,
  },
  #[serde(untagged)]
  MethodDescriptor {
    /// Defaults to `method_references`. Select `dispatch_references` when checking inherited or overridden methods or interface calls.
    #[serde(default)]
    kind: MethodReferenceKind,
    /// Method owner in dotted or JVM internal form. For direct references use the owner encoded in the operand.
    owner: String,
    /// Exact JVM method name, including `<init>` for a constructor.
    name: String,
    /// Full JVM method descriptor including the return type, for example `(Ljava/lang/String;)V`.
    descriptor: String,
  },
}

#[derive(Default, Deserialize, Serialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
enum MethodReferenceKind {
  #[default]
  MethodReferences,
  DispatchReferences,
}

impl MethodReferenceKind {
  fn query(self, method: MethodSearch) -> Query {
    match self {
      Self::MethodReferences => Query::MethodReferences(method),
      Self::DispatchReferences => Query::DispatchReferences(method),
    }
  }
}

impl TryFrom<QueryInput> for Query {
  type Error = Box<dyn std::error::Error>;

  fn try_from(input: QueryInput) -> Result<Self> {
    Ok(match input {
      QueryInput::Strings { value } => Self::Strings { value },
      QueryInput::StringReferences { value } => Self::StringReferences { value },
      QueryInput::FieldReferences { owner, name, descriptor } => Self::FieldReferences { owner: normalize_owner(owner), name, descriptor },
      QueryInput::TypeReferences { owner } => Self::TypeReferences { owner: normalize_owner(owner) },
      QueryInput::Subtypes { owner, direct, include_interfaces } => Self::Subtypes { owner: normalize_owner(owner), direct, include_interfaces },
      QueryInput::MethodSymbol { kind, symbol } => kind.query(MethodSearch::parse(&symbol)?),
      QueryInput::MethodDescriptor { kind, owner, name, descriptor } => kind.query(MethodSearch::from_jvm(owner, name, descriptor)?),
    })
  }
}

impl Query {
  pub fn needle(&self) -> &str {
    match self {
      Self::Strings { value } | Self::StringReferences { value } => value,
      Self::MethodReferences(method) | Self::DispatchReferences(method) => &method.owner,
      Self::FieldReferences { owner, .. } | Self::TypeReferences { owner } | Self::Subtypes { owner, .. } => owner,
    }
  }

  pub fn validate(&self) -> Result<()> {
    if self.needle().is_empty() {
      return Err(DecompError::illegal_argument("search term is empty").into());
    }
    if let Self::FieldReferences { name, descriptor, .. } = self {
      if name.is_empty() || descriptor.is_empty() {
        return Err(DecompError::illegal_argument("member queries require a name and a descriptor").into());
      }
    }
    Ok(())
  }

  pub fn reference(&self) -> Option<ReferencePattern<'_>> {
    match self {
      Self::Strings { .. } | Self::Subtypes { .. } => None,
      Self::StringReferences { value } => Some(ReferencePattern::exact(Target::string(value))),
      Self::MethodReferences(method) | Self::DispatchReferences(method) => Some(method.reference()),
      Self::FieldReferences { owner, name, descriptor } => Some(ReferencePattern::exact(Target::member(FIELD, owner, name, descriptor))),
      Self::TypeReferences { owner } => Some(ReferencePattern::exact(Target::class(owner))),
    }
  }

  pub fn needs_hierarchy(&self) -> bool {
    matches!(self, Self::Subtypes { .. } | Self::DispatchReferences(_))
  }
}

#[derive(Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReferencedTarget {
  String { value: String },
  Method { owner: String, name: String, descriptor: String },
  Field { owner: String, name: String, descriptor: String },
  Type { owner: String },
}

#[derive(Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Hit<S = String> {
  String {
    jar: usize,
    entry: S,
    constant: i32,
    value: S,
  },
  Reference {
    jar: usize,
    entry: S,
    method_ordinal: usize,
    name: S,
    descriptor: S,
    pc: i32,
    opcode: i32,
    #[serde(skip_serializing_if = "is_false")]
    via_hierarchy: bool,
    target: Arc<ReferencedTarget>,
    #[serde(skip)]
    class_id: u32,
  },
  Subtype {
    jar: usize,
    entry: S,
    name: S,
    interface: bool,
    #[serde(rename = "abstract")]
    abstract_: bool,
  },
}

impl<S> Hit<S> {
  pub fn set_jar(&mut self, archive: usize) {
    match self {
      Self::String { jar, .. } | Self::Reference { jar, .. } | Self::Subtype { jar, .. } => *jar = archive,
    }
  }
}

fn is_false(value: &bool) -> bool {
  !*value
}

fn check_class_signature(bytes: &[u8]) -> Result<()> {
  if DataInput::new(bytes).read_slice(4)? != b"\xca\xfe\xba\xbe" {
    return Err(DecompError::io("invalid class file signature").into());
  }
  Ok(())
}

pub fn read_class(bytes: &[u8], mode: ReadMode) -> Result<StructClass> {
  check_class_signature(bytes)?;
  Ok(StructClass::create_lite(bytes, true, None, None, mode)?)
}

pub(super) fn read_index_class(bytes: &[u8], locations: &mut Vec<Option<CodeLocation>>, scratch: &mut ConstantPoolScratch) -> Result<StructClass> {
  check_class_signature(bytes)?;
  Ok(StructClass::create_for_search(bytes, locations, scratch)?)
}

fn constant_symbol(pool: &ConstantPool, index: i32) -> Option<Target<'_>> {
  match pool.get_constant_opt(index)? {
    PooledConstant::Primitive(p) if p.type_ == CONSTANT_STRING => p.value.as_str().map(Target::string),
    PooledConstant::Primitive(p) if p.type_ == CONSTANT_CLASS => p.value.as_str().map(Target::class),
    PooledConstant::Link(link) => {
      let kind = match link.type_ {
        CONSTANT_METHODREF | CONSTANT_INTERFACE_METHODREF => METHOD,
        CONSTANT_FIELDREF => FIELD,
        CONSTANT_INVOKE_DYNAMIC => DYNAMIC,
        _ => return None,
      };
      Some(Target::member(kind, link.class(), &link.elementname, &link.descriptor))
    }
    _ => None,
  }
}

pub fn literals(pool: &ConstantPool) -> impl Iterator<Item = (i32, &str)> {
  (1..pool.len() as i32).filter_map(|index| {
    let Some(PooledConstant::Primitive(p)) = pool.get_constant_opt(index) else {
      return None;
    };
    if p.type_ == CONSTANT_STRING {
      p.value.as_str().map(|value| (index, value))
    } else {
      None
    }
  })
}

pub fn virtual_call(opcode: i32) -> bool {
  matches!(opcode, OPC_INVOKEVIRTUAL | OPC_INVOKEINTERFACE)
}

pub struct Reference<'a> {
  pub target: Target<'a>,
  pub constant: i32,
  pub method_ordinal: usize,
  pub pc: i32,
  pub opcode: i32,
}

pub(super) fn visit_references(
  class: &StructClass, class_bytes: &[u8], locations: &[Option<CodeLocation>], starts: &mut FixedBitSet,
  mut visit: impl FnMut(Reference<'_>) -> Result<()>,
) -> Result<()> {
  let pool = class.pool();
  for (method_ordinal, code) in locations.iter().enumerate().filter_map(|(index, code)| Some((index, code.as_ref()?))) {
    let bytes = class_bytes.get(code.bytes.clone()).ok_or_else(|| DecompError::io("invalid method code span"))?;
    let mut input = DataInput::new(bytes);
    let has_handlers = code.exception_count != 0;
    if has_handlers {
      starts.grow(code.length as usize);
      starts.clear();
    }
    crate::code::bytecode::walk::<false, Box<dyn std::error::Error>>(&mut input, code.length, class.get_version(), |inst| {
      if has_handlers {
        starts.insert(inst.offset as usize);
      }
      let kind = match inst.opcode {
        OPC_LDC | OPC_LDC_W => None,
        OPC_INVOKEVIRTUAL | OPC_INVOKESPECIAL | OPC_INVOKESTATIC | OPC_INVOKEINTERFACE => Some(METHOD),
        OPC_INVOKEDYNAMIC if !inst.operands.is_empty() => Some(DYNAMIC),
        OPC_GETFIELD | OPC_PUTFIELD | OPC_GETSTATIC | OPC_PUTSTATIC => Some(FIELD),
        OPC_NEW | OPC_ANEWARRAY | OPC_MULTIANEWARRAY | OPC_CHECKCAST | OPC_INSTANCEOF => Some(TYPE),
        _ => return Ok(()),
      };
      let constant = inst.operands.first().copied().ok_or_else(|| DecompError::index("reference without operand"))?;
      let Some(target) = constant_symbol(pool, constant) else { return Ok(()) };
      if kind.map_or(target.kind == STRING || target.kind == TYPE, |k| target.kind == k) {
        visit(Reference {
          target,
          constant,
          method_ordinal,
          pc: inst.offset,
          opcode: inst.opcode,
        })?;
      }
      Ok(())
    })?;
    // Preserve exception validation without an offset-to-instruction map.
    let count = input.read_u16()? as usize;
    for _ in 0..count {
      let from = input.read_u16()? as usize;
      if !has_handlers || !starts.contains(from) {
        return Err(DecompError::null(format!("exception range start {from} is not an instruction")).into());
      }
      input.discard(2)?;
      let handler = input.read_u16()? as usize;
      if !starts.contains(handler) {
        return Err(DecompError::null(format!("exception handler {handler} is not an instruction")).into());
      }
      let catch = input.read_u16()? as i32;
      if catch != 0 {
        pool.get_str(catch)?;
      }
    }
  }
  Ok(())
}
