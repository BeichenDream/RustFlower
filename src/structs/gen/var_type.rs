//! Ports of `CodeType`, `TypeFamily`, `VarType` and `GenericType`.
//!
//! In Java `GenericType` is a subclass of `VarType`. Here a single value type is used:
//! `generic` is `Some` exactly when the Java object would be a `GenericType` instance.
//! Equality and hashing follow `VarType.equals`, i.e. generic arguments are ignored.

use arcstr::ArcStr;
use foldhash::{HashMap, HashMapExt, HashSet};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;

/// `CodeType` (ordinal order matters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CodeType {
  Byte = 0,
  Char,
  Double,
  Float,
  Int,
  Long,
  Short,
  Boolean,
  Object,
  Address,
  Void,
  Any,
  Group2Empty,
  Null,
  NotInitialized,
  ByteChar,
  ShortChar,
  Unknown,
  GenVar,
}

/// `TypeFamily` (ordinal order matters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TypeFamily {
  Unknown = 0,
  Boolean,
  Integer,
  Float,
  Long,
  Double,
  Object,
}

impl TypeFamily {
  pub fn is_numeric(self) -> bool {
    matches!(self, TypeFamily::Integer | TypeFamily::Float | TypeFamily::Long | TypeFamily::Double)
  }

  pub fn int_or_bool(self) -> bool {
    self == TypeFamily::Integer || self == TypeFamily::Boolean
  }

  pub fn is_greater(self, other: TypeFamily) -> bool {
    self > other
  }

  pub fn is_lesser(self, other: TypeFamily) -> bool {
    self < other
  }
}

/// Storage of type names: one pointer, static (no allocation, built in `const` context) for the
/// names of the constant types.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct JStr(ArcStr);

/// Names that are never allocated: the type codes of the primitive types and the most common
/// classes.
fn static_name(s: &str) -> Option<ArcStr> {
  Some(match s {
    "B" => arcstr::literal!("B"),
    "C" => arcstr::literal!("C"),
    "D" => arcstr::literal!("D"),
    "F" => arcstr::literal!("F"),
    "I" => arcstr::literal!("I"),
    "J" => arcstr::literal!("J"),
    "S" => arcstr::literal!("S"),
    "Z" => arcstr::literal!("Z"),
    "V" => arcstr::literal!("V"),
    "java/lang/Object" => arcstr::literal!("java/lang/Object"),
    "java/lang/String" => arcstr::literal!("java/lang/String"),
    "java/lang/Class" => arcstr::literal!("java/lang/Class"),
    _ => return None,
  })
}

/// Upper bound of the names kept by [`JStr::new`] (per thread); the set is emptied when full.
const SHARED_NAMES_LIMIT: usize = 8192;

thread_local! {
  /// Recently created names: type names are created all the time (every parsed descriptor) and
  /// mostly repeat, sharing them saves an allocation per type.
  static SHARED_NAMES: std::cell::RefCell<foldhash::HashSet<ArcStr>> = std::cell::RefCell::new(foldhash::HashSet::default());
}

thread_local! {
  /// The interner of the strings of the class being parsed: the type names of its signatures are
  /// shared with those of all other classes (see [`ClassNames`]).
  static CLASS_NAMES: std::cell::RefCell<Option<Arc<crate::structs::interner::StringInterner>>> = const { std::cell::RefCell::new(None) };
}

/// While alive, the type names created on this thread are taken from the interner (the parsing of a
/// class: the names of the signatures of all classes are shared, also when classes are parsed by
/// several threads).
pub struct ClassNames {
  previous: Option<Arc<crate::structs::interner::StringInterner>>,
}

impl ClassNames {
  pub fn new(interner: Option<&Arc<crate::structs::interner::StringInterner>>) -> ClassNames {
    let previous = CLASS_NAMES.with(|c| c.try_borrow_mut().map(|mut b| std::mem::replace(&mut *b, interner.cloned())).unwrap_or(None));
    ClassNames { previous }
  }
}

impl Drop for ClassNames {
  fn drop(&mut self) {
    let previous = self.previous.take();
    CLASS_NAMES.with(|c| {
      if let Ok(mut b) = c.try_borrow_mut() {
        *b = previous;
      }
    });
  }
}

impl JStr {
  pub fn new(s: &str) -> JStr {
    if let Some(name) = static_name(s) {
      return JStr(name);
    }
    if let Some(name) = CLASS_NAMES.with(|c| c.try_borrow().ok().and_then(|i| i.as_ref().map(|i| i.intern(s)))) {
      return JStr(name);
    }
    SHARED_NAMES.with(|cell| match cell.try_borrow_mut() {
      Ok(mut names) => {
        if let Some(name) = names.get(s) {
          return JStr(name.clone());
        }
        if names.len() >= SHARED_NAMES_LIMIT {
          names.clear();
        }
        let name = ArcStr::from(s);
        names.insert(name.clone());
        JStr(name)
      }
      Err(_) => JStr(ArcStr::from(s)),
    })
  }

  pub fn as_str(&self) -> &str {
    &self.0
  }
}

impl Deref for JStr {
  type Target = str;
  fn deref(&self) -> &str {
    self.as_str()
  }
}

impl fmt::Debug for JStr {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{:?}", self.as_str())
  }
}

impl fmt::Display for JStr {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(self.as_str())
  }
}

pub const WILDCARD_EXTENDS: i32 = 1;
pub const WILDCARD_SUPER: i32 = 2;
pub const WILDCARD_UNBOUND: i32 = 3;
pub const WILDCARD_NO: i32 = 4;

/// Extra data of a `GenericType` instance.
#[derive(Debug, Clone, PartialEq)]
pub struct GenericData {
  pub parent: Option<VarType>,
  /// `null` entries are unbound wildcards (`?`).
  pub arguments: Vec<Option<VarType>>,
  pub wildcard: i32,
}

#[derive(Clone)]
pub struct VarType {
  pub type_: CodeType,
  pub array_dim: i32,
  pub value: Option<JStr>,
  pub type_family: TypeFamily,
  pub stack_size: i32,
  pub generic: Option<Arc<GenericData>>,
  /// Identity of the `VarType.VARTYPE_*` constant objects (0 for every other object), for the
  /// reference comparisons of the Java code (see [`VarType::is_constant`]). Not part of equality.
  const_id: u8,
}

impl PartialEq for VarType {
  fn eq(&self, other: &Self) -> bool {
    self.type_ == other.type_ && self.array_dim == other.array_dim && self.value == other.value
  }
}

impl Eq for VarType {}

impl VarType {
  /// Reference equality with one of the `VarType.VARTYPE_*` constants (`type == VarType.VARTYPE_INT`
  /// in Java): true only for the constant object itself (copies of the reference keep it), not for
  /// an equal type created elsewhere (e.g. by parsing a descriptor).
  pub fn is_constant(&self, constant: &VarType) -> bool {
    self.const_id != 0 && self.const_id == constant.const_id
  }
}

impl Hash for VarType {
  fn hash<H: Hasher>(&self, state: &mut H) {
    self.type_.hash(state);
    self.array_dim.hash(state);
    self.value.hash(state);
  }
}

impl fmt::Debug for VarType {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{}", self.to_generic_debug_string())
  }
}

const fn family_of(t: CodeType, array_dim: i32) -> TypeFamily {
  if array_dim > 0 {
    return TypeFamily::Object;
  }
  match t {
    CodeType::Byte | CodeType::ByteChar | CodeType::ShortChar | CodeType::Char | CodeType::Short | CodeType::Int => {
      TypeFamily::Integer
    }
    CodeType::Double => TypeFamily::Double,
    CodeType::Float => TypeFamily::Float,
    CodeType::Long => TypeFamily::Long,
    CodeType::Boolean => TypeFamily::Boolean,
    CodeType::Null | CodeType::Object | CodeType::GenVar => TypeFamily::Object,
    _ => TypeFamily::Unknown,
  }
}

const fn stack_size_of(t: CodeType, array_dim: i32) -> i32 {
  if array_dim > 0 {
    return 1;
  }
  match t {
    CodeType::Double | CodeType::Long => 2,
    CodeType::Void | CodeType::Group2Empty => 0,
    _ => 1,
  }
}

const fn basic(t: CodeType, c: ArcStr, const_id: u8) -> VarType {
  VarType {
    type_: t,
    array_dim: 0,
    value: Some(JStr(c)),
    type_family: family_of(t, 0),
    stack_size: stack_size_of(t, 0),
    generic: None,
    const_id,
  }
}

const fn object(name: ArcStr, const_id: u8) -> VarType {
  VarType {
    type_: CodeType::Object,
    array_dim: 0,
    value: Some(JStr(name)),
    type_family: TypeFamily::Object,
    stack_size: 1,
    generic: None,
    const_id,
  }
}

pub const VARTYPE_UNKNOWN: VarType = basic(CodeType::Unknown, arcstr::literal!("U"), 1);
pub const VARTYPE_INT: VarType = basic(CodeType::Int, arcstr::literal!("I"), 2);
pub const VARTYPE_FLOAT: VarType = basic(CodeType::Float, arcstr::literal!("F"), 3);
pub const VARTYPE_LONG: VarType = basic(CodeType::Long, arcstr::literal!("J"), 4);
pub const VARTYPE_DOUBLE: VarType = basic(CodeType::Double, arcstr::literal!("D"), 5);
pub const VARTYPE_BYTE: VarType = basic(CodeType::Byte, arcstr::literal!("B"), 6);
pub const VARTYPE_CHAR: VarType = basic(CodeType::Char, arcstr::literal!("C"), 7);
pub const VARTYPE_SHORT: VarType = basic(CodeType::Short, arcstr::literal!("S"), 8);
pub const VARTYPE_BOOLEAN: VarType = basic(CodeType::Boolean, arcstr::literal!("Z"), 9);
pub const VARTYPE_BYTECHAR: VarType = basic(CodeType::ByteChar, arcstr::literal!("X"), 10);
pub const VARTYPE_SHORTCHAR: VarType = basic(CodeType::ShortChar, arcstr::literal!("Y"), 11);
pub const VARTYPE_VOID: VarType = basic(CodeType::Void, arcstr::literal!("V"), 12);

pub const VARTYPE_NULL: VarType = VarType {
  type_: CodeType::Null,
  array_dim: 0,
  value: None,
  type_family: TypeFamily::Object,
  stack_size: 1,
  generic: None,
  const_id: 100,
};
pub const VARTYPE_STRING: VarType = object(arcstr::literal!("java/lang/String"), 13);
pub const VARTYPE_CLASS: VarType = object(arcstr::literal!("java/lang/Class"), 14);
pub const VARTYPE_OBJECT: VarType = object(arcstr::literal!("java/lang/Object"), 15);
pub const VARTYPE_INTEGER: VarType = object(arcstr::literal!("java/lang/Integer"), 16);
pub const VARTYPE_CHARACTER: VarType = object(arcstr::literal!("java/lang/Character"), 17);
pub const VARTYPE_BYTE_OBJ: VarType = object(arcstr::literal!("java/lang/Byte"), 18);
pub const VARTYPE_SHORT_OBJ: VarType = object(arcstr::literal!("java/lang/Short"), 19);
pub const VARTYPE_BOOLEAN_OBJ: VarType = object(arcstr::literal!("java/lang/Boolean"), 20);
pub const VARTYPE_FLOAT_OBJ: VarType = object(arcstr::literal!("java/lang/Float"), 21);
pub const VARTYPE_DOUBLE_OBJ: VarType = object(arcstr::literal!("java/lang/Double"), 22);
pub const VARTYPE_LONG_OBJ: VarType = object(arcstr::literal!("java/lang/Long"), 23);
pub const VARTYPE_METHODTYPE: VarType = object(arcstr::literal!("java/lang/invoke/MethodType"), 24);

/// `GenericType.DUMMY_VAR`
pub fn dummy_var() -> VarType {
  VarType::new_generic(CodeType::GenVar, 0, Some(""), None, Vec::new(), WILDCARD_NO)
}

/// `VarType.UNBOXING_TYPES.get(type)`
pub fn unboxing_type(t: &VarType) -> Option<VarType> {
  if t.type_ != CodeType::Object || t.array_dim != 0 {
    return None;
  }
  match t.value.as_deref() {
    Some("java/lang/Integer") => Some(VARTYPE_INT),
    Some("java/lang/Character") => Some(VARTYPE_CHAR),
    Some("java/lang/Byte") => Some(VARTYPE_BYTE),
    Some("java/lang/Short") => Some(VARTYPE_SHORT),
    Some("java/lang/Boolean") => Some(VARTYPE_BOOLEAN),
    Some("java/lang/Float") => Some(VARTYPE_FLOAT),
    Some("java/lang/Double") => Some(VARTYPE_DOUBLE),
    Some("java/lang/Long") => Some(VARTYPE_LONG),
    _ => None,
  }
}

/// Boxed object types that have an unboxing (the keys of `UNBOXING_TYPES`).
pub fn is_boxed_type(t: &VarType) -> bool {
  unboxing_type(t).is_some()
}

/// The boxed class name for a primitive (inverse of `UNBOXING_TYPES`).
pub fn boxing_type(t: &VarType) -> Option<VarType> {
  if t.array_dim != 0 {
    return None;
  }
  let v = t.value.as_deref();
  match (t.type_, v) {
    (CodeType::Int, Some("I")) => Some(VARTYPE_INTEGER),
    (CodeType::Char, Some("C")) => Some(VARTYPE_CHARACTER),
    (CodeType::Byte, Some("B")) => Some(VARTYPE_BYTE_OBJ),
    (CodeType::Short, Some("S")) => Some(VARTYPE_SHORT_OBJ),
    (CodeType::Boolean, Some("Z")) => Some(VARTYPE_BOOLEAN_OBJ),
    (CodeType::Float, Some("F")) => Some(VARTYPE_FLOAT_OBJ),
    (CodeType::Double, Some("D")) => Some(VARTYPE_DOUBLE_OBJ),
    (CodeType::Long, Some("J")) => Some(VARTYPE_LONG_OBJ),
    _ => None,
  }
}

impl VarType {
  /// `VarType.getChar(type)`
  pub fn char_of(t: CodeType) -> Option<&'static str> {
    match t {
      CodeType::Byte => Some("B"),
      CodeType::Char => Some("C"),
      CodeType::Double => Some("D"),
      CodeType::Float => Some("F"),
      CodeType::Int => Some("I"),
      CodeType::Long => Some("J"),
      CodeType::Short => Some("S"),
      CodeType::Boolean => Some("Z"),
      CodeType::Void => Some("V"),
      CodeType::Group2Empty => Some("G"),
      CodeType::NotInitialized => Some("N"),
      CodeType::Address => Some("A"),
      CodeType::ByteChar => Some("X"),
      CodeType::ShortChar => Some("Y"),
      CodeType::Unknown => Some("U"),
      _ => None,
    }
  }

  /// [`VarType::char_of`] as a (static) name.
  fn char_name(t: CodeType) -> Option<JStr> {
    Some(JStr(match t {
      CodeType::Byte => arcstr::literal!("B"),
      CodeType::Char => arcstr::literal!("C"),
      CodeType::Double => arcstr::literal!("D"),
      CodeType::Float => arcstr::literal!("F"),
      CodeType::Int => arcstr::literal!("I"),
      CodeType::Long => arcstr::literal!("J"),
      CodeType::Short => arcstr::literal!("S"),
      CodeType::Boolean => arcstr::literal!("Z"),
      CodeType::Void => arcstr::literal!("V"),
      CodeType::Group2Empty => arcstr::literal!("G"),
      CodeType::NotInitialized => arcstr::literal!("N"),
      CodeType::Address => arcstr::literal!("A"),
      CodeType::ByteChar => arcstr::literal!("X"),
      CodeType::ShortChar => arcstr::literal!("Y"),
      CodeType::Unknown => arcstr::literal!("U"),
      _ => return None,
    }))
  }

  /// `new VarType(type)`
  pub fn of(t: CodeType) -> VarType {
    Self::with_dim(t, 0)
  }

  /// `new VarType(type, arrayDim)`
  pub fn with_dim(t: CodeType, array_dim: i32) -> VarType {
    VarType {
      type_: t,
      array_dim,
      value: Self::char_name(t),
      type_family: family_of(t, array_dim),
      stack_size: stack_size_of(t, array_dim),
      generic: None,
      const_id: 0,
    }
  }

  /// `new VarType(type, arrayDim, value)`
  pub fn new(t: CodeType, array_dim: i32, value: Option<&str>) -> VarType {
    VarType {
      type_: t,
      array_dim,
      value: value.map(JStr::new),
      type_family: family_of(t, array_dim),
      stack_size: stack_size_of(t, array_dim),
      generic: None,
      const_id: 0,
    }
  }

  /// `new VarType(type, arrayDim, value)` sharing an existing name.
  pub fn new_shared(t: CodeType, array_dim: i32, value: Option<JStr>) -> VarType {
    VarType {
      type_: t,
      array_dim,
      value,
      type_family: family_of(t, array_dim),
      stack_size: stack_size_of(t, array_dim),
      generic: None,
      const_id: 0,
    }
  }

  /// `new GenericType(type, arrayDim, value, parent, arguments, wildcard)`
  pub fn new_generic(
    t: CodeType,
    array_dim: i32,
    value: Option<&str>,
    parent: Option<VarType>,
    arguments: Vec<Option<VarType>>,
    wildcard: i32,
  ) -> VarType {
    VarType {
      type_: t,
      array_dim,
      value: value.map(JStr::new),
      type_family: family_of(t, array_dim),
      stack_size: stack_size_of(t, array_dim),
      generic: Some(Arc::new(GenericData { parent, arguments, wildcard })),
      const_id: 0,
    }
  }

  fn new_generic_shared(
    t: CodeType,
    array_dim: i32,
    value: Option<JStr>,
    parent: Option<VarType>,
    arguments: Vec<Option<VarType>>,
    wildcard: i32,
  ) -> VarType {
    VarType {
      type_: t,
      array_dim,
      value,
      type_family: family_of(t, array_dim),
      stack_size: stack_size_of(t, array_dim),
      generic: Some(Arc::new(GenericData { parent, arguments, wildcard })),
      const_id: 0,
    }
  }

  /// `new VarType(signature)`
  pub fn from_signature(signature: &str) -> Result<VarType> {
    Self::from_signature_cl(signature, false)
  }

  /// `new VarType(signature, clType)`
  pub fn from_signature_cl(signature: &str, cl_type: bool) -> Result<VarType> {
    let mut t = CodeType::Byte;
    let mut array_dim = 0;
    let mut value: Option<JStr> = None;

    // '[', 'L' and ';' are ASCII: byte positions of them are character boundaries
    let bytes = signature.as_bytes();
    let mut i = 0usize;
    while let Some(&c) = bytes.get(i) {
      if c == b'[' {
        array_dim += 1;
        i += 1;
        continue;
      }
      if c == b'L' && bytes.last() == Some(&b';') {
        t = CodeType::Object;
        value = Some(JStr::new(signature.get(i + 1..bytes.len().saturating_sub(1)).unwrap_or("")));
        break;
      }
      let s = signature.get(i..).unwrap_or("");
      let mut chars = s.chars();
      let first = chars.next().unwrap_or('\0');
      if (cl_type && i == 0) || chars.next().is_some() {
        t = CodeType::Object;
      } else {
        t = Self::get_type(first)?;
      }
      value = Some(JStr::new(s));
      break;
    }

    Ok(VarType {
      type_: t,
      array_dim,
      value,
      type_family: family_of(t, array_dim),
      stack_size: stack_size_of(t, array_dim),
      generic: None,
      const_id: 0,
    })
  }

  /// `VarType.getType(char)`
  pub fn get_type(c: char) -> Result<CodeType> {
    Ok(match c {
      'B' => CodeType::Byte,
      'C' => CodeType::Char,
      'D' => CodeType::Double,
      'F' => CodeType::Float,
      'I' => CodeType::Int,
      'J' => CodeType::Long,
      'S' => CodeType::Short,
      'Z' => CodeType::Boolean,
      'V' => CodeType::Void,
      'G' => CodeType::Group2Empty,
      'N' => CodeType::NotInitialized,
      'A' => CodeType::Address,
      'X' => CodeType::ByteChar,
      'Y' => CodeType::ShortChar,
      'U' => CodeType::Unknown,
      _ => return Err(DecompError::illegal_argument(format!("Invalid type: {}", c))),
    })
  }

  /// The type name (`value`), empty if `null`.
  pub fn val(&self) -> &str {
    self.value.as_deref().unwrap_or("")
  }

  pub fn is_generic_instance(&self) -> bool {
    self.generic.is_some()
  }

  /// `isGeneric()`
  pub fn is_generic(&self) -> bool {
    match &self.generic {
      None => false,
      Some(g) => {
        self.type_ == CodeType::GenVar || !g.arguments.is_empty() || g.parent.is_some() || g.wildcard != WILDCARD_NO
      }
    }
  }

  /// `getArguments()` (empty for non-generic types).
  pub fn arguments(&self) -> &[Option<VarType>] {
    match &self.generic {
      Some(g) => &g.arguments,
      None => &[],
    }
  }

  /// `getParent()`
  pub fn parent(&self) -> Option<&VarType> {
    self.generic.as_ref().and_then(|g| g.parent.as_ref())
  }

  /// `getWildcard()` (`WILDCARD_NO` for non-generic types).
  pub fn wildcard(&self) -> i32 {
    self.generic.as_ref().map(|g| g.wildcard).unwrap_or(WILDCARD_NO)
  }

  /// `decreaseArrayDim()`
  pub fn decrease_array_dim(&self) -> VarType {
    if self.array_dim > 0 {
      match &self.generic {
        Some(g) => VarType::new_generic_shared(
          self.type_,
          self.array_dim - 1,
          self.value.clone(),
          g.parent.clone(),
          g.arguments.clone(),
          g.wildcard,
        ),
        None => VarType::new_shared(self.type_, self.array_dim - 1, self.value.clone()),
      }
    } else {
      self.clone()
    }
  }

  /// `resizeArrayDim(newArrayDim)`
  pub fn resize_array_dim(&self, new_array_dim: i32) -> VarType {
    match &self.generic {
      Some(g) => VarType::new_generic_shared(
        self.type_,
        new_array_dim,
        self.value.clone(),
        g.parent.clone(),
        g.arguments.clone(),
        g.wildcard,
      ),
      None => VarType {
        type_: self.type_,
        array_dim: new_array_dim,
        value: self.value.clone(),
        // the Java implementation keeps family and stack size of the original type here
        type_family: self.type_family,
        stack_size: self.stack_size,
        generic: None,
        const_id: 0,
      },
    }
  }

  /// `VarType.isPrimitive(type)`
  pub fn is_primitive(t: &VarType) -> bool {
    [VARTYPE_INT, VARTYPE_CHAR, VARTYPE_BYTE, VARTYPE_SHORT, VARTYPE_BOOLEAN, VARTYPE_FLOAT, VARTYPE_DOUBLE, VARTYPE_LONG]
      .iter()
      .any(|p| p == t)
  }

  /// Base `VarType.toString()` (descriptor-like form).
  pub fn base_string(&self) -> String {
    let mut res = String::new();
    for _ in 0..self.array_dim.max(0) {
      res.push('[');
    }
    if self.type_ == CodeType::Object {
      res.push('L');
      res.push_str(self.val());
      res.push(';');
    } else {
      match &self.value {
        Some(v) => res.push_str(v),
        None => res.push_str("--null--"),
      }
    }
    res
  }

  fn to_generic_debug_string(&self) -> String {
    let mut s = String::new();
    match self.wildcard() {
      WILDCARD_EXTENDS if self.generic.is_some() => s.push_str("? extends "),
      WILDCARD_SUPER if self.generic.is_some() => s.push_str("? super "),
      _ => {}
    }
    s.push_str(&self.base_string());
    if !self.arguments().is_empty() {
      s.push('<');
      for (i, a) in self.arguments().iter().enumerate() {
        if i > 0 {
          s.push_str(", ");
        }
        match a {
          None => s.push('?'),
          Some(a) => s.push_str(&a.to_generic_debug_string()),
        }
      }
      s.push('>');
    }
    s
  }

  /// `remap(map)`; returns `None` when the key maps to `null`.
  pub fn remap(&self, map: &HashMap<VarType, Option<VarType>>) -> Option<VarType> {
    if self.generic.is_some() {
      return self.remap_generic(map);
    }
    self.remap_base(map)
  }

  fn remap_base(&self, map: &HashMap<VarType, Option<VarType>>) -> Option<VarType> {
    let key = if self.array_dim == 0 { self.clone() } else { self.resize_array_dim(0) };
    if let Some(ret) = map.get(&key) {
      return match ret {
        None => None,
        Some(r) if self.array_dim == 0 => Some(r.clone()),
        Some(r) => Some(r.resize_array_dim(r.array_dim + self.array_dim)),
      };
    }
    Some(self.clone())
  }

  /// A copy that is a new object for the identity of [`VarType::same_object_impl`] (as a new
  /// parse of it in Java): its generic data and those of its parts are new, the names are shared
  /// (they are compared by their text only).
  fn fresh_copy(&self) -> VarType {
    let mut t = self.clone();
    t.generic = self.generic.as_ref().map(|g| {
      Arc::new(GenericData {
        parent: g.parent.as_ref().map(VarType::fresh_copy),
        arguments: g.arguments.iter().map(|a| a.as_ref().map(VarType::fresh_copy)).collect(),
        wildcard: g.wildcard,
      })
    });
    t
  }

  /// Identity-ish comparison used to emulate Java's `main != this` checks in `remap`.
  fn same_object_impl(a: &VarType, b: &VarType) -> bool {
    a == b
      && a.wildcard() == b.wildcard()
      && match (&a.generic, &b.generic) {
        (None, None) => true,
        (Some(x), Some(y)) => Arc::ptr_eq(x, y),
        _ => false,
      }
  }

  fn remap_generic(&self, map: &HashMap<VarType, Option<VarType>>) -> Option<VarType> {
    let main = self.remap_base(map);
    let unchanged = match &main {
      Some(m) => Self::same_object_impl(m, self),
      None => false,
    };
    if !unchanged {
      let wild = match &main {
        Some(m) if m.is_generic() => m.wildcard(),
        _ => WILDCARD_NO,
      };
      if let Some(m) = &main {
        if self.wildcard() != WILDCARD_NO && wild != self.wildcard() {
          return Some(with_wildcard(m, self.wildcard()));
        }
      }
      return main;
    }

    let mut changed = false;
    let mut parent = self.parent().cloned();
    if let Some(p) = &parent {
      if let Some(mapped) = map.get(p) {
        parent = mapped.clone();
        changed = true;
      }
    }

    let mut new_args = Vec::with_capacity(self.arguments().len());
    for arg in self.arguments() {
      match arg {
        Some(a) => {
          let new_arg = a.remap(map);
          let same = match &new_arg {
            Some(n) => Self::same_object_impl(n, a),
            None => false,
          };
          if !same {
            changed = true;
          }
          new_args.push(new_arg);
        }
        None => new_args.push(None),
      }
    }

    if changed {
      return Some(VarType::new_generic_shared(
        self.type_,
        self.array_dim,
        self.value.clone(),
        parent,
        new_args,
        self.wildcard(),
      ));
    }
    Some(self.clone())
  }

  // ==========================================================================
  //                            THE VARTYPE LATTICE
  // ==========================================================================

  /// `higherEqualInLatticeThan`
  pub fn higher_equal_in_lattice_than(&self, val: &VarType) -> bool {
    self == val || self.higher_in_lattice_than(val) || unboxing_type(val).map(|u| &u == self).unwrap_or(false)
  }

  /// Is `self` higher in the lattice when compared to `other`?
  pub fn higher_in_lattice_than(&self, other: &VarType) -> bool {
    if other.type_ == CodeType::Unknown && self.type_ != CodeType::Unknown {
      return true;
    }

    if self.array_dim > 0 && self.array_dim == other.array_dim {
      return self.resize_array_dim(0).higher_in_lattice_than(&other.resize_array_dim(0));
    } else if other.array_dim > 0 {
      return *self == VARTYPE_OBJECT;
    } else if self.array_dim > 0 {
      return other.type_ == CodeType::Null;
    }

    let o = other.type_;
    match self.type_ {
      CodeType::Int => {
        o == CodeType::Short
          || o == CodeType::Char
          || o == CodeType::Byte
          || o == CodeType::ShortChar
          || o == CodeType::ByteChar
          || o == CodeType::Boolean
      }
      CodeType::Short => o == CodeType::Byte || o == CodeType::ShortChar || o == CodeType::ByteChar || o == CodeType::Boolean,
      CodeType::Char => o == CodeType::ShortChar || o == CodeType::ByteChar || o == CodeType::Boolean,
      CodeType::Byte | CodeType::ShortChar => o == CodeType::ByteChar || o == CodeType::Boolean,
      CodeType::ByteChar => o == CodeType::Boolean,
      CodeType::Object => {
        if o == CodeType::Null {
          return true;
        } else if *self == VARTYPE_OBJECT {
          return *other != VARTYPE_OBJECT;
        }

        let mut check_base = true;
        if self.is_generic() && other.is_generic() {
          check_base = should_check_generic_base(self, other);
        }

        if check_base && o == CodeType::Object && other.value != self.value {
          if let Some(ctx) = decompiler_context::struct_context() {
            if ctx.instance_of(other.val(), self.val()) {
              return true;
            }
          }
        }
        false
      }
      _ => false,
    }
  }

  /// `higherCrossFamilyThan`
  pub fn higher_cross_family_than(&self, other: &VarType, equal: bool) -> bool {
    if equal {
      if self.higher_equal_in_lattice_than(other) {
        return true;
      }
    } else if self.higher_in_lattice_than(other) {
      return true;
    }

    let f = other.type_family;
    match self.type_ {
      CodeType::Double => f == TypeFamily::Float || f == TypeFamily::Long || f == TypeFamily::Integer,
      CodeType::Float => f == TypeFamily::Long || f == TypeFamily::Integer,
      CodeType::Long => f == TypeFamily::Integer,
      _ => false,
    }
  }

  /// `meet(type1, type2)`
  pub fn meet(type1: &VarType, type2: &VarType) -> Option<VarType> {
    if type1.higher_equal_in_lattice_than(type2) {
      Some(type2.clone())
    } else if type2.higher_equal_in_lattice_than(type1) {
      Some(type1.clone())
    } else if type1.type_family == type2.type_family {
      match type1.type_family {
        TypeFamily::Integer => {
          if (type1.type_ == CodeType::Char && type2.type_ == CodeType::Short)
            || (type1.type_ == CodeType::Short && type2.type_ == CodeType::Char)
          {
            Some(VARTYPE_SHORTCHAR)
          } else {
            Some(VARTYPE_BYTECHAR)
          }
        }
        TypeFamily::Object => Some(VARTYPE_NULL),
        _ => None,
      }
    } else {
      None
    }
  }

  /// `join(type1, type2)`
  pub fn join(type1: &VarType, type2: &VarType) -> Option<VarType> {
    if type1.higher_equal_in_lattice_than(type2) {
      Some(type1.clone())
    } else if type2.higher_equal_in_lattice_than(type1) {
      Some(type2.clone())
    } else if type1.type_family == type2.type_family {
      match type1.type_family {
        TypeFamily::Integer => {
          if (type1.type_ == CodeType::ShortChar && type2.type_ == CodeType::Byte)
            || (type1.type_ == CodeType::Byte && type2.type_ == CodeType::ShortChar)
          {
            Some(VARTYPE_SHORT)
          } else {
            Some(VARTYPE_INT)
          }
        }
        TypeFamily::Object => {
          if type1.type_ == CodeType::Null {
            return Some(type2.clone());
          } else if type2.type_ == CodeType::Null {
            return Some(type1.clone());
          }
          if let Some(ctx) = decompiler_context::struct_context() {
            if let Some(cl) = ctx.find_common_ancestor(type1.val(), type2.val()) {
              if let Ok(t) = VarType::from_signature_cl(&cl, true) {
                return Some(t);
              }
            }
          }
          Some(VARTYPE_OBJECT)
        }
        _ => None,
      }
    } else {
      None
    }
  }

  /// `findFamilyBottom(family)`
  pub fn find_family_bottom(family: TypeFamily) -> VarType {
    match family {
      TypeFamily::Boolean => VARTYPE_BOOLEAN,
      TypeFamily::Integer => VARTYPE_BYTECHAR,
      TypeFamily::Object => VARTYPE_NULL,
      TypeFamily::Float => VARTYPE_FLOAT,
      TypeFamily::Long => VARTYPE_LONG,
      TypeFamily::Double => VARTYPE_DOUBLE,
      TypeFamily::Unknown => VARTYPE_UNKNOWN,
    }
  }
}

impl fmt::Display for VarType {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.base_string())
  }
}

/// For generic types `t` and `other`, should we check the base type to determine if `t <: other`?
fn should_check_generic_base(t: &VarType, other: &VarType) -> bool {
  if arguments_equal(t, other) {
    return t.wildcard() == other.wildcard();
  }
  if t.arguments().len() == other.arguments().len() {
    for (a1, a2) in t.arguments().iter().zip(other.arguments().iter()) {
      if let (Some(a1), Some(a2)) = (a1, a2) {
        if a1.is_generic_instance() && a1.wildcard() != WILDCARD_NO && a1.value == a2.value && !a2.is_generic() {
          return true;
        }
      }
    }
  }
  false
}

// ==========================================================================
//                            GenericType helpers
// ==========================================================================

/// `GenericType.withWildcard(var, wildcard)`
pub fn with_wildcard(var: &VarType, wildcard: i32) -> VarType {
  if var.is_generic() {
    return VarType::new_generic_shared(
      var.type_,
      var.array_dim,
      var.value.clone(),
      var.parent().cloned(),
      var.arguments().to_vec(),
      wildcard,
    );
  }
  VarType::new_generic_shared(var.type_, var.array_dim, var.value.clone(), None, Vec::new(), wildcard)
}

/// `GenericType.equalsExact(o)` (self is a generic type instance).
pub fn equals_exact(this: &VarType, o: &VarType) -> bool {
  if !o.is_generic_instance() {
    return this.parent().is_none() && this.arguments().is_empty() && this.wildcard() == WILDCARD_NO && o == this;
  }
  if this.type_ != o.type_ || this.array_dim != o.array_dim || this.wildcard() != o.wildcard() || this.value != o.value {
    return false;
  }
  arguments_equal(this, o)
}

/// `GenericType.argumentsEqual(gt)`
pub fn arguments_equal(this: &VarType, gt: &VarType) -> bool {
  let a = this.arguments();
  let b = gt.arguments();
  if a.len() != b.len() {
    return false;
  }
  for (t, o) in a.iter().zip(b.iter()) {
    match (t, o) {
      (None, None) => continue,
      (Some(t), Some(o)) => {
        if t.is_generic() != o.is_generic() || t != o {
          return false;
        }
        if t.is_generic() && !equals_exact(t, o) {
          return false;
        }
      }
      _ => return false,
    }
  }
  true
}

/// `GenericType.isTypeUnfinished()`
pub fn is_type_unfinished(this: &VarType) -> bool {
  get_all_generic_vars(this).iter().any(|gv| gv.val().is_empty())
}

/// `GenericType.getAllGenericVars()`
pub fn get_all_generic_vars(this: &VarType) -> Vec<VarType> {
  let mut ret = Vec::new();
  if this.type_ == CodeType::GenVar {
    ret.push(this.resize_array_dim(0));
    return ret;
  }
  for arg in this.arguments().iter().flatten() {
    if arg.is_generic() {
      ret.extend(get_all_generic_vars(arg));
    }
  }
  ret
}

/// `GenericType.hasUnknownGenericType(namedGenerics)`
pub fn has_unknown_generic_type(this: &VarType, named_generics: &HashSet<VarType>) -> bool {
  if this.type_ == CodeType::GenVar {
    return !named_generics.contains(&this.resize_array_dim(0));
  }
  this
    .arguments()
    .iter()
    .flatten()
    .any(|arg| arg.is_generic() && has_unknown_generic_type(arg, named_generics))
}

/// `GenericType.cleanLoweredGenericTypes`
pub fn clean_lowered_generic_types<M: GenMap + ?Sized>(
  temp_map: &mut M,
  type1: &VarType,
  type2: &VarType,
  can_clean: Option<&HashSet<VarType>>,
) {
  let a1 = type1.arguments();
  let a2 = type2.arguments();
  if a1.len() == a2.len() {
    for (arg1, arg2) in a1.iter().zip(a2.iter()) {
      if let (Some(arg1), None) = (arg1, arg2) {
        if can_clean.map(|c| c.contains(arg1)).unwrap_or(true) {
          temp_map.gm_remove(arg1);
        }
      }
    }
  }
}

/// `GenericType.findBaseType()`
pub fn find_base_type(this: &VarType) -> Option<VarType> {
  let ctx = decompiler_context::struct_context()?;
  let cl = ctx.get_class(this.val())?;
  let sig = cl.signature()?;
  Some(sig.generic_type.clone())
}

/// `GenericType.mapGenVarsTo(other, map)`
pub fn map_gen_vars_to<M: GenMap + ?Sized>(this: &VarType, other: &VarType, map: &mut M) {
  let this_args = this.arguments();
  let other_args = other.arguments();
  if this_args.len() != other_args.len() {
    return;
  }
  let dummy = dummy_var();
  for (this_arg, other_arg) in this_args.iter().zip(other_args.iter()) {
    let this_arg = match this_arg {
      Some(t) => t.clone(),
      None => continue,
    };
    if other_arg.as_ref() == Some(&dummy) {
      continue;
    }
    let mut this_arg = this_arg;
    let mut other_arg = other_arg.clone();
    if this_arg.type_ == CodeType::GenVar {
      let t_wild = this_arg.wildcard();
      let o_wild = match &other_arg {
        Some(o) if o.is_generic() => o.wildcard(),
        _ => WILDCARD_NO,
      };

      if t_wild == o_wild && t_wild != WILDCARD_NO {
        this_arg = with_wildcard(&this_arg, WILDCARD_NO);
        other_arg = other_arg.map(|o| with_wildcard(&o, WILDCARD_NO));
      }

      match &other_arg {
        None => {
          if this_arg.array_dim == 0 && !map.gm_contains(&this_arg) {
            map.gm_insert(this_arg, None);
          }
        }
        Some(o) => {
          if this_arg.array_dim <= o.array_dim {
            let mut o = o.clone();
            if this_arg.array_dim > 0 {
              o = o.resize_array_dim(o.array_dim - this_arg.array_dim);
              this_arg = this_arg.resize_array_dim(0);
            }
            if !map.gm_contains(&this_arg) {
              map.gm_insert(this_arg, Some(o));
            } else {
              let c_wild = match map.gm_get(&this_arg) {
                Some(Some(curr)) if curr.is_generic() => curr.wildcard(),
                _ => WILDCARD_NO,
              };
              if o_wild != c_wild {
                map.gm_insert(this_arg, Some(with_wildcard(&o, WILDCARD_NO)));
              }
            }
          }
        }
      }
    } else if this_arg.is_generic() {
      if let Some(o) = &other_arg {
        if o.is_generic() {
          map_gen_vars_to(&this_arg, o, map);
        }
      }
    }
  }

  if let Some(other_parent) = other.parent() {
    if other_parent.is_generic() {
      let mut parent = match this.parent() {
        Some(p) if p.is_generic() => Some(p.clone()),
        _ => None,
      };
      if parent.is_none() {
        if let Some(ctx) = decompiler_context::struct_context() {
          if let Some(cls) = ctx.get_class(other_parent.val()) {
            parent = cls.signature().as_ref().map(|s| s.generic_type.clone());
          }
        }
      }
      if let Some(p) = parent {
        map_gen_vars_to(&p, other_parent, map);
      }
    }
  }
}

/// `GenericType.isAssignable(from, to, named)`
pub fn is_assignable(from: &VarType, to: &VarType, named: &HashMap<VarType, Vec<VarType>>) -> bool {
  if from.array_dim != to.array_dim {
    return false;
  }
  let ctx = decompiler_context::struct_context();

  if from.type_ == CodeType::Object && from.type_ == to.type_ {
    let inst = ctx.as_ref().map(|c| c.instance_of(from.val(), to.val())).unwrap_or(false);
    if !inst {
      return false;
    }
  } else if from != to {
    if from.type_ == CodeType::GenVar && from.type_ != to.type_ {
      if let Some(bounds) = named.get(from) {
        return bounds.iter().any(|bound| {
          let mut bound = bound.clone();
          if to.is_generic() && bound.value != to.value {
            let new = get_generic_super_type(&bound, to);
            if !VarType::same_object_impl(&bound, &new) && new.is_generic() {
              bound = new;
            }
          }
          are_arguments_assignable(&bound, to, named)
        });
      }
    }
    return false;
  }

  let mut from = from.clone();
  if to.is_generic() && from.value != to.value {
    let new = get_generic_super_type(&from, to);
    if !VarType::same_object_impl(&from, &new) && new.is_generic() {
      from = new;
    }
  }

  are_arguments_assignable(&from, to, named)
}

/// `GenericType.areArgumentsAssignable(from, to, named)`
pub fn are_arguments_assignable(from: &VarType, to: &VarType, named: &HashMap<VarType, Vec<VarType>>) -> bool {
  if !(from.is_generic() && to.is_generic()) {
    return true;
  }
  let gf = from.arguments();
  let gt = to.arguments();
  if gf.len() != gt.len() {
    return gf.is_empty() || gt.is_empty();
  }
  let ctx = decompiler_context::struct_context();
  let instance_of = |a: &str, b: &str| ctx.as_ref().map(|c| c.instance_of(a, b)).unwrap_or(false);

  for (i, (f, t)) in gf.iter().zip(gt.iter()).enumerate() {
    let t = match t {
      Some(t) => t,
      None => continue,
    };
    let t_wild = if t.is_generic() { t.wildcard() } else { WILDCARD_NO };

    let f: VarType = match f {
      None => {
        let cls = ctx.as_ref().and_then(|c| c.get_class(from.val()));
        let bounds = cls
          .as_ref()
          .and_then(|c| c.signature())
          .and_then(|s| s.fbounds.get(i).and_then(|b| b.first()).cloned());
        match bounds {
          Some(b) => {
            if b == VARTYPE_OBJECT {
              return false;
            }
            b
          }
          // Java would throw a NullPointerException here; treat as not assignable
          None => return false,
        }
      }
      Some(f) => {
        if f.type_ == CodeType::GenVar && f.type_ != t.type_ {
          match named.get(f).and_then(|b| b.first()) {
            Some(b) => b.clone(),
            None => f.clone(),
          }
        } else {
          f.clone()
        }
      }
    };

    let f_wild = if f.is_generic() { f.wildcard() } else { WILDCARD_NO };

    if t_wild == WILDCARD_EXTENDS {
      if f_wild == WILDCARD_SUPER || !instance_of(f.val(), t.val()) {
        return false;
      }
    } else if t_wild == WILDCARD_SUPER {
      if f_wild == WILDCARD_EXTENDS || !instance_of(t.val(), f.val()) {
        return false;
      }
    } else if (t_wild == WILDCARD_NO && f_wild != t_wild && from.wildcard() == to.wildcard()) || f.value != t.value {
      return false;
    }

    if !are_arguments_assignable(&f, t, named) {
      return false;
    }
  }
  true
}

/// `GenericType.getGenericSuperType(derivedType, superType)`
pub fn get_generic_super_type(derived_type: &VarType, super_type: &VarType) -> VarType {
  let ctx = match decompiler_context::struct_context() {
    Some(c) => c,
    None => return derived_type.clone(),
  };
  let dcls = ctx.get_class(derived_type.val());
  let scls = ctx.get_class(super_type.val());

  if let (Some(dcls), Some(scls)) = (dcls, scls) {
    let hierarchy = ctx.get_all_generics(&dcls);
    if let (Some(h), Some(ssig)) = (hierarchy.get(&scls.qualified_name), scls.signature().as_ref()) {
      let mut temp_map: HashMap<VarType, Option<VarType>> = HashMap::new();

      if derived_type.is_generic() {
        if let Some(dsig) = dcls.signature().as_ref() {
          map_gen_vars_to(&dsig.generic_type, derived_type, &mut temp_map);
          clean_lowered_generic_types(&mut temp_map, &dsig.generic_type, derived_type, None);
          for (i, fparam) in dsig.fparameters.iter().enumerate() {
            let param = parse_or_dummy(&format!("T{};", fparam));
            let is_null = !matches!(temp_map.get(&param), Some(Some(_)));
            if is_null {
              if let Some(bounds) = dsig.fbounds.get(i) {
                if let Some(first) = bounds.first() {
                  match first.remap(&temp_map) {
                    Some(replacement) => {
                      if replacement != VARTYPE_OBJECT {
                        temp_map.insert(param, Some(replacement));
                      }
                    }
                    // VARTYPE_OBJECT.equals(null) is false, so Java stores the null mapping
                    None => {
                      temp_map.insert(param, None);
                    }
                  }
                }
              }
            }
          }
        }
      }
      let h: HashMap<VarType, Option<VarType>> = h.iter().map(|(k, v)| (k.clone(), Some(v.clone()))).collect();
      return match ssig.generic_type.remap(&h) {
        Some(t) => t.remap(&temp_map).unwrap_or_else(|| derived_type.clone()),
        None => derived_type.clone(),
      };
    }
  }
  derived_type.clone()
}

fn parse_or_dummy(sig: &str) -> VarType {
  parse(sig).unwrap_or_else(|_| dummy_var())
}

/// `GenericType.parse(signature)`
pub fn parse(signature: &str) -> Result<VarType> {
  let cached = PARSED_SIGNATURES.try_with(|c| c.try_borrow().ok().and_then(|m| m.get(signature).map(VarType::fresh_copy))).ok().flatten();
  if let Some(t) = cached {
    return Ok(t);
  }
  let t = parse_wild(signature, WILDCARD_NO)?;
  let _ = PARSED_SIGNATURES.try_with(|c| {
    if let Ok(mut m) = c.try_borrow_mut() {
      if m.len() >= PARSED_SIGNATURES_LIMIT {
        m.clear();
      }
      m.insert(Box::from(signature), t.fresh_copy());
    }
  });
  Ok(t)
}

/// Number of parsed signatures a thread keeps.
const PARSED_SIGNATURES_LIMIT: usize = 256;

thread_local! {
  /// Recently parsed signatures: the same signatures are parsed over and over (the type of every
  /// use of a local variable with a generic type). A parse gives new objects in Java, whose
  /// identity the remapping of generic types compares: a type found here is handed out as a fresh
  /// copy ([`VarType::fresh_copy`]), which is much cheaper than parsing it again.
  static PARSED_SIGNATURES: std::cell::RefCell<HashMap<Box<str>, VarType>> = std::cell::RefCell::new(HashMap::new());
}

/// Frees the parsed signatures the thread keeps.
pub fn release_parsed_signatures() {
  let _ = PARSED_SIGNATURES.try_with(|c| c.try_borrow_mut().map(|mut m| *m = HashMap::new()));
}

fn substring(chars: &[char], from: usize, to: usize) -> Result<String> {
  chars
    .get(from..to)
    .map(|r| r.iter().collect())
    .ok_or_else(|| DecompError::index(format!("substring({}, {}) out of range for length {}", from, to, chars.len())))
}

/// `GenericType.parse(signature, wildcard)`
pub fn parse_wild(signature: &str, wildcard: i32) -> Result<VarType> {
  let mut t = CodeType::Byte;
  let mut array_dim = 0;
  let mut value: Option<String> = None;
  let mut params: Option<Vec<Option<VarType>>> = None;
  let mut parent: Option<VarType> = None;

  let sig_chars: Vec<char> = signature.chars().collect();
  let mut index = 0usize;
  while index < sig_chars.len() {
    let c = sig_chars.get(index).copied().unwrap_or('\0');
    match c {
      '[' => {
        array_dim += 1;
      }
      'T' => {
        t = CodeType::GenVar;
        let end = sig_chars.len().checked_sub(1).ok_or_else(|| DecompError::index("bad signature"))?;
        value = Some(substring(&sig_chars, index + 1, end)?);
        break;
      }
      'L' => {
        t = CodeType::Object;
        let end = sig_chars.len().checked_sub(1).ok_or_else(|| DecompError::index("bad signature"))?;
        let mut sig: String = substring(&sig_chars, index + 1, end)?;
        let mut cl = get_next_class_signature(&sig);

        if cl.chars().count() == sig.chars().count() {
          match cl.find('<') {
            Some(arg_start) => {
              value = Some(cl.get(..arg_start).unwrap_or("").to_string());
              let cl_chars: Vec<char> = cl.chars().collect();
              let arg_start_c = cl.get(..arg_start).map(|s| s.chars().count()).unwrap_or(0);
              let inner = substring(&cl_chars, arg_start_c + 1, cl_chars.len().saturating_sub(1))?;
              params = Some(parse_arguments_list(&inner)?);
            }
            None => value = Some(cl.clone()),
          }
        } else {
          let mut name_buff = String::new();
          while !sig.is_empty() {
            let mut name = cl.clone();
            let mut args: Option<String> = None;

            if let Some(arg_start) = cl.find('<') {
              name = cl.get(..arg_start).unwrap_or("").to_string();
              let cl_chars: Vec<char> = cl.chars().collect();
              let arg_start_c = cl.get(..arg_start).map(|s| s.chars().count()).unwrap_or(0);
              args = Some(substring(&cl_chars, arg_start_c + 1, cl_chars.len().saturating_sub(1))?);
            }

            if !name_buff.is_empty() {
              name_buff.push('$');
            }
            name_buff.push_str(&name);

            value = Some(name_buff.clone());
            params = match &args {
              None => None,
              Some(a) => Some(parse_arguments_list(a)?),
            };

            if cl.chars().count() == sig.chars().count() {
              break;
            } else {
              if parent.is_none() && params.is_none() {
                parent = Some(parse(&format!("L{};", name_buff))?);
              } else {
                parent = Some(VarType::new_generic(
                  CodeType::Object,
                  0,
                  Some(&name_buff),
                  parent.take(),
                  params.clone().unwrap_or_default(),
                  wildcard,
                ));
              }
              let sig_chars2: Vec<char> = sig.chars().collect();
              let cl_len = cl.chars().count();
              sig = substring(&sig_chars2, cl_len + 1, sig_chars2.len())?;
            }
            cl = get_next_class_signature(&sig);
          }
        }
        break;
      }
      _ => {
        let v: String = c.to_string();
        t = VarType::get_type(c)?;
        value = Some(v);
      }
    }
    index += 1;
  }

  if t == CodeType::GenVar {
    return Ok(VarType::new_generic(t, array_dim, value.as_deref(), None, Vec::new(), wildcard));
  } else if t == CodeType::Object {
    if parent.is_none() && params.is_none() && wildcard == WILDCARD_NO {
      return Ok(VarType::new(t, array_dim, value.as_deref()));
    } else {
      return Ok(VarType::new_generic(t, array_dim, value.as_deref(), parent, params.unwrap_or_default(), wildcard));
    }
  }
  Ok(VarType::new(t, array_dim, value.as_deref()))
}

fn get_next_class_signature(value: &str) -> String {
  let mut counter = 0;
  let mut out = String::new();
  for c in value.chars() {
    match c {
      '<' => counter += 1,
      '>' => counter -= 1,
      '.' if counter == 0 => break,
      _ => {}
    }
    out.push(c);
  }
  out
}

fn parse_arguments_list(value: &str) -> Result<Vec<Option<VarType>>> {
  let mut args = Vec::new();
  let mut value: String = value.to_string();
  while !value.is_empty() {
    let type_str = get_next_type(&value)?;
    let len = type_str.chars().count();
    let mut wildcard = WILDCARD_NO;
    match type_str.chars().next() {
      Some('*') => wildcard = WILDCARD_UNBOUND,
      Some('+') => wildcard = WILDCARD_EXTENDS,
      Some('-') => wildcard = WILDCARD_SUPER,
      _ => {}
    }
    let ts: String = if wildcard != WILDCARD_NO { type_str.chars().skip(1).collect() } else { type_str.clone() };
    if ts.is_empty() {
      args.push(None);
    } else {
      args.push(Some(parse_wild(&ts, wildcard)?));
    }
    value = value.chars().skip(len).collect();
  }
  Ok(args)
}

/// `GenericType.getNextType(value)`
pub fn get_next_type(value: &str) -> Result<String> {
  let chars: Vec<char> = value.chars().collect();
  let mut counter = 0;
  let mut index = 0usize;
  let mut cont_mode = false;

  while index < chars.len() {
    let c = chars.get(index).copied().unwrap_or('\0');
    match c {
      '*' => {
        if !cont_mode {
          break;
        }
      }
      'L' | 'T' => {
        if !cont_mode {
          cont_mode = true;
        }
      }
      '[' | '+' | '-' => {}
      '<' => counter += 1,
      '>' => counter -= 1,
      ';' => {
        if counter == 0 {
          break;
        }
      }
      _ => {
        if !cont_mode {
          break;
        }
      }
    }
    index += 1;
  }

  substring(&chars, 0, index + 1)
}

/// Maps from generic variables to (possibly unknown) types; implemented by the Rust map and by
/// [`crate::util::java_hash::JavaHashMap`] (for code that iterates the map afterwards).
pub trait GenMap {
  fn gm_contains(&self, k: &VarType) -> bool;
  fn gm_get(&self, k: &VarType) -> Option<&Option<VarType>>;
  fn gm_insert(&mut self, k: VarType, v: Option<VarType>);
  fn gm_remove(&mut self, k: &VarType);
}

impl GenMap for HashMap<VarType, Option<VarType>> {
  fn gm_contains(&self, k: &VarType) -> bool {
    self.contains_key(k)
  }
  fn gm_get(&self, k: &VarType) -> Option<&Option<VarType>> {
    self.get(k)
  }
  fn gm_insert(&mut self, k: VarType, v: Option<VarType>) {
    self.insert(k, v);
  }
  fn gm_remove(&mut self, k: &VarType) {
    self.remove(k);
  }
}

impl GenMap for crate::util::java_hash::JavaHashMap<VarType, Option<VarType>> {
  fn gm_contains(&self, k: &VarType) -> bool {
    self.contains_key(k)
  }
  fn gm_get(&self, k: &VarType) -> Option<&Option<VarType>> {
    self.get(k)
  }
  fn gm_insert(&mut self, k: VarType, v: Option<VarType>) {
    self.insert(k, v);
  }
  fn gm_remove(&mut self, k: &VarType) {
    self.remove(k);
  }
}

impl crate::util::java_hash::JavaHash for VarType {
  /// `VarType.hashCode()` (not overridden by `GenericType`)
  fn java_hash(&self) -> i32 {
    let mut result: i32 = 1;
    result = result.wrapping_mul(37).wrapping_add(self.type_ as i32);
    result = result.wrapping_mul(37).wrapping_add(self.array_dim);
    let vh = self.value.as_deref().map(crate::util::java_hash::string_hash).unwrap_or(0);
    result.wrapping_mul(37).wrapping_add(vh)
  }
}

/// Emulation of Java reference equality (`a == b`) of types produced by `remap` and friends.
pub fn same_object(a: &VarType, b: &VarType) -> bool {
  VarType::same_object_impl(a, b)
}
