//! Ports of `ConstantPool`, `PooledConstant`, `PrimitiveConstant` and `LinkConstant`.

use std::sync::Arc;

use arcstr::ArcStr;

use crate::code::code_constants::*;
use crate::error::{DecompError, Result};
use crate::modules::renamer::pool_interceptor::PoolInterceptor;
use crate::structs::gen::descriptor::{FieldDescriptor, MethodDescriptor};
use crate::structs::gen::var_type::VarType;
use crate::util::data_input::DataInput;

pub const FIELD: i32 = 1;
pub const METHOD: i32 = 2;

/// The `value` of a `PrimitiveConstant` (Java `Object`). Strings are shared: the class and
/// string constants, the link constants and the expressions made of them all refer to the text of
/// the UTF8 constant.
#[derive(Debug, Clone, PartialEq)]
pub enum ConstValue {
  None,
  Int(i32),
  Float(f32),
  Long(i64),
  Double(f64),
  Str(ArcStr),
}

impl ConstValue {
  /// A string value.
  pub fn str(s: impl Into<ArcStr>) -> ConstValue {
    ConstValue::Str(s.into())
  }
}

impl ConstValue {
  pub fn as_str(&self) -> Option<&str> {
    match self {
      ConstValue::Str(s) => Some(s),
      _ => None,
    }
  }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrimitiveConstant {
  pub type_: i32,
  /// The UTF8 constant of a class, string, method type, module or package constant.
  pub index: u16,
  pub is_array: bool,
  pub value: ConstValue,
}

impl PrimitiveConstant {
  pub fn new_value(type_: i32, value: ConstValue) -> Self {
    let mut c = PrimitiveConstant { type_, index: 0, value, is_array: false };
    c.init_constant();
    c
  }

  fn new_index(type_: i32, index: u16) -> Self {
    PrimitiveConstant { type_, index, value: ConstValue::None, is_array: false }
  }

  fn init_constant(&mut self) {
    if self.type_ == CONSTANT_CLASS {
      self.is_array = self.get_string().starts_with('[');
    }
  }

  /// `getString()` (empty string when the value is not a string).
  pub fn get_string(&self) -> &str {
    self.value.as_str().unwrap_or("")
  }

  /// The string value, shared (empty when the value is not a string).
  pub fn shared_string(&self) -> ArcStr {
    match &self.value {
      ConstValue::Str(s) => s.clone(),
      _ => ArcStr::new(),
    }
  }
}

/// The fields are in this order (`repr(C)`) so that the primitive constants fit before the niche of
/// `elementname` in a [`PooledConstant`] (an entry of the pool is not bigger than a link constant).
#[derive(Debug, Clone)]
#[repr(C)]
pub struct LinkConstant {
  pub type_: i32,
  /// The class (`CONSTANT_Class`, the bootstrap method for (invoke)dynamic constants, the
  /// reference kind for method handles) or name constant.
  pub index1: u16,
  /// The name-and-type (descriptor, reference for method handles) constant.
  pub index2: u16,
  pub classname: Option<ArcStr>,
  pub descriptor: ArcStr,
  pub elementname: ArcStr,
}

impl PartialEq for LinkConstant {
  fn eq(&self, other: &Self) -> bool {
    self.type_ == other.type_
      && self.elementname == other.elementname
      && self.descriptor == other.descriptor
      && (self.type_ != CONSTANT_NAME_AND_TYPE || self.classname == other.classname)
  }
}

impl LinkConstant {
  pub fn new(type_: i32, classname: &str, elementname: &str, descriptor: &str) -> Result<Self> {
    let c = LinkConstant {
      type_,
      index1: 0,
      index2: 0,
      classname: Some(ArcStr::from(classname)),
      elementname: ArcStr::from(elementname),
      descriptor: ArcStr::from(descriptor),
    };
    c.init_constant()?;
    Ok(c)
  }

  fn new_index(type_: i32, index1: u16, index2: u16) -> Self {
    LinkConstant { type_, index1, index2, classname: None, elementname: ArcStr::new(), descriptor: ArcStr::new() }
  }

  /// Class name, empty string when absent.
  pub fn class(&self) -> &str {
    self.classname.as_deref().unwrap_or("")
  }

  fn init_constant(&self) -> Result<()> {
    let t = self.type_;
    if t == CONSTANT_METHODREF
      || t == CONSTANT_INTERFACE_METHODREF
      || t == CONSTANT_INVOKE_DYNAMIC
      || (t == CONSTANT_METHOD_HANDLE
        && i32::from(self.index1) != CONSTANT_METHOD_HANDLE_REF_GET_FIELD
        && i32::from(self.index1) != CONSTANT_METHOD_HANDLE_REF_PUT_FIELD
        && i32::from(self.index1) != CONSTANT_METHOD_HANDLE_REF_GET_STATIC
        && i32::from(self.index1) != CONSTANT_METHOD_HANDLE_REF_PUT_STATIC)
    {
      let d = &self.descriptor;
      if d.len() < 2 || !d.contains(')') || !d.starts_with('(') {
        return Err(DecompError::illegal_argument(format!(
          "Invalid descriptor: {}; type = {}; classname = {}; elementname = {}; kind = {}",
          d,
          t,
          self.classname.as_deref().unwrap_or("null"),
          self.elementname,
          self.index1
        )));
      }
    }
    Ok(())
  }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PooledConstant {
  Primitive(PrimitiveConstant),
  Link(LinkConstant),
}

impl PooledConstant {
  /// The unused entries of a pool (index 0 and the entries after long and double constants): no
  /// constant has the tag 0. (An entry is not bigger than a constant, `Option` would make it.)
  const EMPTY: PooledConstant = PooledConstant::Primitive(PrimitiveConstant { type_: 0, index: 0, is_array: false, value: ConstValue::None });

  fn is_unused(&self) -> bool {
    matches!(self, PooledConstant::Primitive(p) if p.type_ == 0)
  }

  pub fn type_(&self) -> i32 {
    match self {
      PooledConstant::Primitive(p) => p.type_,
      PooledConstant::Link(l) => l.type_,
    }
  }
}

#[derive(Debug, Clone)]
pub struct ConstantPool {
  pool: Vec<PooledConstant>,
  /// A pool that keeps only some of its entries (see [`ConstantPool::retain`]): the indices of the
  /// entries of `pool` (ascending) and the length of the whole pool. `None`: `pool` is the whole
  /// pool, indexed directly.
  retained: Option<Box<(Box<[u16]>, usize)>>,
  interceptor: Option<Arc<PoolInterceptor>>,
}

#[derive(Default)]
pub(crate) struct ConstantPoolScratch {
  entries: Vec<PooledConstant>,
  next_pass: [Vec<u16>; 3],
}

impl ConstantPoolScratch {
  #[cfg(feature = "search-bench-flat")]
  pub(crate) fn recycle(&mut self, pool: ConstantPool) {
    self.entries = pool.pool;
    self.entries.clear();
  }
}

impl ConstantPool {
  pub fn read(
    input: &mut DataInput<'_>,
    interceptor: Option<Arc<PoolInterceptor>>,
    interner: Option<&crate::structs::interner::StringInterner>,
  ) -> Result<ConstantPool> {
    Self::read_with_scratch(input, interceptor, interner, &mut ConstantPoolScratch::default())
  }

  pub(crate) fn read_with_scratch(
    input: &mut DataInput<'_>,
    interceptor: Option<Arc<PoolInterceptor>>,
    interner: Option<&crate::structs::interner::StringInterner>,
    scratch: &mut ConstantPoolScratch,
  ) -> Result<ConstantPool> {
    let size = input.read_u16()? as usize;
    let mut pool = std::mem::take(&mut scratch.entries);
    pool.try_reserve_exact(size.max(1)).map_err(|e| DecompError::io(format!("cannot allocate constant pool: {e}")))?;
    let next_pass = &mut scratch.next_pass;
    for pass in &mut *next_pass {
      pass.clear();
    }

    // first dummy constant
    pool.push(PooledConstant::EMPTY);

    // first pass: read the elements
    let mut i = 1usize;
    while i < size {
      let tag = input.read_u8()? as i8 as i32;
      match tag {
        CONSTANT_UTF8 => {
          pool.push(PooledConstant::Primitive(PrimitiveConstant::new_value(CONSTANT_UTF8, ConstValue::Str(input.read_utf_shared(interner)?))));
        }
        CONSTANT_INTEGER => {
          pool.push(PooledConstant::Primitive(PrimitiveConstant::new_value(CONSTANT_INTEGER, ConstValue::Int(input.read_i32()?))));
        }
        CONSTANT_FLOAT => {
          pool.push(PooledConstant::Primitive(PrimitiveConstant::new_value(CONSTANT_FLOAT, ConstValue::Float(input.read_f32()?))));
        }
        CONSTANT_LONG => {
          pool.push(PooledConstant::Primitive(PrimitiveConstant::new_value(CONSTANT_LONG, ConstValue::Long(input.read_i64()?))));
          pool.push(PooledConstant::EMPTY);
          i += 1;
        }
        CONSTANT_DOUBLE => {
          pool.push(PooledConstant::Primitive(PrimitiveConstant::new_value(CONSTANT_DOUBLE, ConstValue::Double(input.read_f64()?))));
          pool.push(PooledConstant::EMPTY);
          i += 1;
        }
        CONSTANT_CLASS | CONSTANT_STRING | CONSTANT_METHOD_TYPE | CONSTANT_MODULE | CONSTANT_PACKAGE => {
          pool.push(PooledConstant::Primitive(PrimitiveConstant::new_index(tag, input.read_u16()?)));
          next_pass[0].push(i as u16);
        }
        CONSTANT_NAME_AND_TYPE => {
          let a = input.read_u16()?;
          let b = input.read_u16()?;
          pool.push(PooledConstant::Link(LinkConstant::new_index(tag, a, b)));
          next_pass[0].push(i as u16);
        }
        CONSTANT_FIELDREF | CONSTANT_METHODREF | CONSTANT_INTERFACE_METHODREF | CONSTANT_INVOKE_DYNAMIC | CONSTANT_DYNAMIC => {
          let a = input.read_u16()?;
          let b = input.read_u16()?;
          pool.push(PooledConstant::Link(LinkConstant::new_index(tag, a, b)));
          next_pass[1].push(i as u16);
        }
        CONSTANT_METHOD_HANDLE => {
          let a = u16::from(input.read_u8()?);
          let b = input.read_u16()?;
          pool.push(PooledConstant::Link(LinkConstant::new_index(tag, a, b)));
          next_pass[2].push(i as u16);
        }
        _ => return Err(DecompError::runtime(format!("Invalid Constant Pool entry #{} Type: {}", i, tag))),
      }
      i += 1;
    }

    let mut cp = ConstantPool { pool, retained: None, interceptor: None };

    // The reader already appends each index once and in ascending order.
    for pass in &*next_pass {
      for &idx in pass {
        cp.resolve_constant(usize::from(idx))?;
      }
    }

    // get global constant pool interceptor instance, if any available
    cp.interceptor = interceptor;
    Ok(cp)
  }

  fn resolve_constant(&mut self, idx: usize) -> Result<()> {
    let entry = self.pool.get(idx).filter(|c| !c.is_unused()).cloned();
    match entry {
      Some(PooledConstant::Primitive(mut p)) => {
        let t = p.type_;
        if t == CONSTANT_CLASS || t == CONSTANT_STRING || t == CONSTANT_METHOD_TYPE || t == CONSTANT_MODULE || t == CONSTANT_PACKAGE {
          // the text of the UTF8 constant, shared
          p.value = self.raw_primitive(i32::from(p.index))?.value.clone();
          if !matches!(p.value, ConstValue::Str(_)) {
            p.value = ConstValue::str("");
          }
          p.init_constant();
          self.set(idx, PooledConstant::Primitive(p));
        }
      }
      Some(PooledConstant::Link(mut l)) => {
        if l.type_ == CONSTANT_NAME_AND_TYPE {
          l.elementname = self.raw_primitive(i32::from(l.index1))?.shared_string();
          l.descriptor = self.raw_primitive(i32::from(l.index2))?.shared_string();
        } else if l.type_ == CONSTANT_METHOD_HANDLE {
          let ref_info = self.raw_link(i32::from(l.index2))?;
          l.classname = ref_info.classname.clone();
          l.elementname = ref_info.elementname.clone();
          l.descriptor = ref_info.descriptor.clone();
        } else {
          if l.type_ != CONSTANT_INVOKE_DYNAMIC && l.type_ != CONSTANT_DYNAMIC {
            l.classname = Some(self.raw_primitive(i32::from(l.index1))?.shared_string());
          }
          let name_type = self.raw_link(i32::from(l.index2))?;
          l.elementname = name_type.elementname.clone();
          l.descriptor = name_type.descriptor.clone();
        }
        l.init_constant()?;
        self.set(idx, PooledConstant::Link(l));
      }
      None => {}
    }
    Ok(())
  }

  fn set(&mut self, idx: usize, c: PooledConstant) {
    if let Some(slot) = self.pool.get_mut(idx) {
      *slot = c;
    }
  }

  /// The entry at `index` (unused ones included).
  fn slot(&self, index: i32) -> Option<&PooledConstant> {
    let i = usize::try_from(index).ok()?;
    match &self.retained {
      None => self.pool.get(i),
      Some(r) => {
        let pos = r.0.binary_search(&u16::try_from(i).ok()?).ok()?;
        self.pool.get(pos)
      }
    }
  }

  fn raw(&self, index: i32) -> Result<&PooledConstant> {
    if index < 0 {
      return Err(DecompError::index(format!("constant pool index {} out of bounds", index)));
    }
    match self.slot(index) {
      Some(c) if !c.is_unused() => Ok(c),
      Some(_) => Err(DecompError::null(format!("constant pool entry {} is empty", index))),
      None if self.retained.is_some() && (index as usize) < self.len() => {
        Err(DecompError::illegal_state(format!("constant pool entry {} is not kept", index)))
      }
      None => Err(DecompError::index(format!("constant pool index {} out of bounds for length {}", index, self.len()))),
    }
  }

  /// The entries with their indices.
  fn entries(&self) -> impl Iterator<Item = (usize, &PooledConstant)> {
    let indices: Option<&[u16]> = self.retained.as_ref().map(|r| &*r.0);
    self.pool.iter().enumerate().map(move |(pos, c)| (indices.and_then(|ix| ix.get(pos)).map(|i| usize::from(*i)).unwrap_or(pos), c))
  }

  /// A pool with only the entries `keep` accepts (by index and entry; the others are dropped and
  /// reading one is an error). The indices of the kept ones stay the same.
  pub fn retain(&self, keep: impl Fn(usize, &PooledConstant) -> bool) -> ConstantPool {
    let mut kept: Vec<u16> = Vec::new();
    let mut entries: Vec<PooledConstant> = Vec::new();
    for (i, c) in self.entries() {
      if !c.is_unused() && keep(i, c) {
        if let Ok(i) = u16::try_from(i) {
          kept.push(i);
          entries.push(c.clone());
        }
      }
    }
    ConstantPool { pool: entries, retained: Some(Box::new((kept.into_boxed_slice(), self.len()))), interceptor: self.interceptor.clone() }
  }

  fn raw_primitive(&self, index: i32) -> Result<&PrimitiveConstant> {
    match self.raw(index)? {
      PooledConstant::Primitive(p) => Ok(p),
      PooledConstant::Link(_) => Err(DecompError::class_cast(format!("constant {} is not a primitive constant", index))),
    }
  }

  fn raw_link(&self, index: i32) -> Result<&LinkConstant> {
    match self.raw(index)? {
      PooledConstant::Link(l) => Ok(l),
      PooledConstant::Primitive(_) => Err(DecompError::class_cast(format!("constant {} is not a link constant", index))),
    }
  }

  /// `getClassElement`: (name, descriptor) of a field or method, honouring renames.
  pub fn get_class_element(&self, element_type: i32, class_name: &str, name_index: i32, descriptor_index: i32) -> Result<(ArcStr, ArcStr)> {
    let mut element_name = self.raw_primitive(name_index)?.shared_string();
    let mut descriptor = self.raw_primitive(descriptor_index)?.shared_string();

    if let Some(interceptor) = &self.interceptor {
      let mut class_name = class_name.to_string();
      if let Some(old) = interceptor.get_old_name(&class_name) {
        class_name = old;
      }
      if let Some(new_element) = interceptor.get_name(&format!("{} {} {}", class_name, element_name, descriptor)) {
        if let Some(n) = new_element.split(' ').nth(1) {
          element_name = ArcStr::from(n);
        }
      }
      if let Some(nd) = self.build_new_descriptor(element_type == FIELD, &descriptor)? {
        descriptor = ArcStr::from(nd);
      }
    }
    Ok((element_name, descriptor))
  }

  pub fn get_constant(&self, index: i32) -> Result<&PooledConstant> {
    self.raw(index)
  }

  /// `getConstant(index)` that may return `null` for empty slots.
  pub fn get_constant_opt(&self, index: i32) -> Option<&PooledConstant> {
    if index < 0 {
      return None;
    }
    self.slot(index).filter(|c| !c.is_unused())
  }

  /// All method references (`CONSTANT_Methodref`, `CONSTANT_InterfaceMethodref`), as the
  /// decompiler sees them.
  pub fn method_refs(&self) -> Vec<LinkConstant> {
    let mut refs = Vec::new();
    for (i, c) in self.entries() {
      if let PooledConstant::Link(l) = c {
        if l.type_ == CONSTANT_METHODREF || l.type_ == CONSTANT_INTERFACE_METHODREF {
          if let Ok(resolved) = self.get_link_constant(i as i32) {
            refs.push(resolved.into_owned());
          }
        }
      }
    }
    refs
  }

  /// The names of all class constants (`CONSTANT_Class`), as the decompiler sees them.
  pub fn class_names(&self) -> Vec<String> {
    let mut names = Vec::new();
    for (i, c) in self.entries() {
      if let PooledConstant::Primitive(p) = c {
        if p.type_ == CONSTANT_CLASS {
          if let Ok(resolved) = self.get_primitive_constant(i as i32) {
            names.push(resolved.get_string().to_string());
          }
        }
      }
    }
    names
  }

  /// `getPrimitiveConstant(index)` (the constant of the pool unless renamed).
  pub fn get_primitive_constant(&self, index: i32) -> Result<std::borrow::Cow<'_, PrimitiveConstant>> {
    let cn = self.raw_primitive(index)?;
    if let Some(interceptor) = &self.interceptor {
      if cn.type_ == CONSTANT_CLASS {
        if let Some(new_name) = self.build_new_classname_with(interceptor, cn.get_string()) {
          return Ok(std::borrow::Cow::Owned(PrimitiveConstant::new_value(CONSTANT_CLASS, ConstValue::str(new_name))));
        }
      }
    }
    Ok(std::borrow::Cow::Borrowed(cn))
  }

  /// `getPrimitiveConstant(index).getString()`
  pub fn get_string(&self, index: i32) -> Result<String> {
    Ok(self.get_str(index)?.into_owned())
  }

  /// `getPrimitiveConstant(index).getString()`, borrowed from the pool unless renamed.
  pub fn get_str(&self, index: i32) -> Result<std::borrow::Cow<'_, str>> {
    let cn = self.raw_primitive(index)?;
    if let Some(interceptor) = &self.interceptor {
      if cn.type_ == CONSTANT_CLASS {
        if let Some(new_name) = self.build_new_classname_with(interceptor, cn.get_string()) {
          return Ok(std::borrow::Cow::Owned(new_name));
        }
      }
    }
    Ok(std::borrow::Cow::Borrowed(cn.get_string()))
  }

  /// `getPrimitiveConstant(index).getString()`, the text of the pool shared unless renamed.
  pub fn get_shared_string(&self, index: i32) -> Result<ArcStr> {
    let cn = self.raw_primitive(index)?;
    if let Some(interceptor) = &self.interceptor {
      if cn.type_ == CONSTANT_CLASS {
        if let Some(new_name) = self.build_new_classname_with(interceptor, cn.get_string()) {
          return Ok(ArcStr::from(new_name));
        }
      }
    }
    Ok(cn.shared_string())
  }

  /// `getLinkConstant(index)` (the constant of the pool unless renamed).
  pub fn get_link_constant(&self, index: i32) -> Result<std::borrow::Cow<'_, LinkConstant>> {
    let ln = self.raw_link(index)?;
    if let Some(interceptor) = &self.interceptor {
      if ln.type_ == CONSTANT_FIELDREF || ln.type_ == CONSTANT_METHODREF || ln.type_ == CONSTANT_INTERFACE_METHODREF {
        let cls = ln.class();
        let new_class_name = self.build_new_classname_with(interceptor, cls);
        let new_element = interceptor.get_name(&format!("{} {} {}", cls, ln.elementname, ln.descriptor));
        let new_descriptor = self.build_new_descriptor(ln.type_ == CONSTANT_FIELDREF, &ln.descriptor)?;

        if new_class_name.is_some() || new_element.is_some() || new_descriptor.is_some() {
          let class_name = new_class_name.unwrap_or_else(|| cls.to_string());
          let element_name = match &new_element {
            Some(e) => e.split(' ').nth(1).unwrap_or(&ln.elementname).to_string(),
            None => ln.elementname.to_string(),
          };
          let descriptor = new_descriptor.unwrap_or_else(|| ln.descriptor.to_string());
          return LinkConstant::new(ln.type_, &class_name, &element_name, &descriptor).map(std::borrow::Cow::Owned);
        }
      }
    }
    Ok(std::borrow::Cow::Borrowed(ln))
  }

  fn build_new_classname_with(&self, interceptor: &PoolInterceptor, class_name: &str) -> Option<String> {
    let vt = VarType::from_signature_cl(class_name, true).ok()?;
    let new_name = interceptor.get_name(vt.val())?;
    if vt.array_dim > 0 {
      let mut buffer = String::new();
      for _ in 0..vt.array_dim {
        buffer.push('[');
      }
      buffer.push('L');
      buffer.push_str(&new_name);
      buffer.push(';');
      Some(buffer)
    } else {
      Some(new_name)
    }
  }

  /// `buildNewClassname` (NewClassNameBuilder implementation).
  pub fn build_new_classname(&self, class_name: &str) -> Option<String> {
    let interceptor = self.interceptor.as_ref()?;
    self.build_new_classname_with(interceptor, class_name)
  }

  fn build_new_descriptor(&self, is_field: bool, descriptor: &str) -> Result<Option<String>> {
    let builder = |c: &str| self.build_new_classname(c);
    if is_field {
      Ok(FieldDescriptor::parse(descriptor)?.build_new_descriptor(&builder))
    } else {
      Ok(MethodDescriptor::parse(descriptor)?.build_new_descriptor(&builder))
    }
  }

  pub fn len(&self) -> usize {
    match &self.retained {
      Some(r) => r.1,
      None => self.pool.len(),
    }
  }

  pub fn is_empty(&self) -> bool {
    self.len() == 0
  }

  /// A pool without entries (the pool of a read class has at least the unused entry 0): the pool
  /// of a stub (see `StructClass::stub`).
  pub fn empty() -> ConstantPool {
    ConstantPool { pool: Vec::new(), retained: None, interceptor: None }
  }
}
