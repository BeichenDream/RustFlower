//! Ports of `MethodDescriptor` and `FieldDescriptor`.

use std::cell::RefCell;
use std::fmt;
use std::sync::Arc;

use arcstr::ArcStr;
use foldhash::{HashMap, HashMapExt};
use smallvec::SmallVec;

use crate::error::{DecompError, Result};

use crate::structs::gen::generics::GenericMethodDescriptor;
use crate::structs::gen::var_type::{CodeType, VarType};
use crate::structs::shared_signature::SharedSignature;

/// A parsed method descriptor. The parameter types and the descriptor string never change after
/// parsing and are shared between copies (descriptors are copied with every invocation).
#[derive(Debug, Clone)]
pub struct MethodDescriptor {
  pub params: Arc<[VarType]>,
  pub ret: VarType,
  descriptor: Arc<str>,
  /// `genericInfo`: usually the method's own (shared) signature object, which `verifyTypes`
  /// repairs in place while the method is written.
  pub generic_info: Option<SharedSignature<GenericMethodDescriptor>>,
}

impl PartialEq for MethodDescriptor {
  fn eq(&self, other: &Self) -> bool {
    self.ret == other.ret && self.params == other.params
  }
}

/// Upper bound of the descriptors kept by [`MethodDescriptor::parse`] (per thread); the cache is
/// emptied when full.
const PARSED_LIMIT: usize = 4096;

thread_local! {
  /// Recently parsed descriptors: the same descriptors are parsed over and over (every invocation,
  /// every overriding check), a copy of a parsed one allocates nothing.
  static PARSED: RefCell<HashMap<Arc<str>, MethodDescriptor>> = RefCell::new(HashMap::new());
}

thread_local! {
  /// The placeholder descriptor of the thread (copies share it; of the thread, so that the copies
  /// of all threads do not count the references of one).
  static EMPTY: MethodDescriptor = MethodDescriptor::new_empty();
}

impl MethodDescriptor {
  fn new_empty() -> MethodDescriptor {
    MethodDescriptor {
      params: Arc::from(Vec::new()),
      ret: crate::structs::gen::var_type::VARTYPE_VOID,
      descriptor: Arc::from("()V"),
      generic_info: None,
    }
  }

  /// Placeholder descriptor `()V`.
  pub fn empty() -> MethodDescriptor {
    EMPTY.try_with(MethodDescriptor::clone).unwrap_or_else(|_| MethodDescriptor::new_empty())
  }

  /// `MethodDescriptor.parseDescriptor(String)`
  pub fn parse(descriptor: &str) -> Result<MethodDescriptor> {
    let cached = PARSED.with(|cell| cell.try_borrow().ok().and_then(|parsed| parsed.get(descriptor).cloned()));
    if let Some(md) = cached {
      return Ok(md);
    }
    let md = Self::parse_uncached(descriptor)?;
    PARSED.with(|cell| {
      if let Ok(mut parsed) = cell.try_borrow_mut() {
        if parsed.len() >= PARSED_LIMIT {
          parsed.clear();
        }
        parsed.insert(md.descriptor.clone(), md.clone());
      }
    });
    Ok(md)
  }

  fn parse_uncached(descriptor: &str) -> Result<MethodDescriptor> {
    let invalid = || DecompError::illegal_argument(format!("Invalid descriptor: {}", descriptor));
    // '(', ')', '[', 'L' and ';' are ASCII: byte positions of them are character boundaries
    let bytes = descriptor.as_bytes();
    let parenth = match bytes.iter().rposition(|&c| c == b')') {
      Some(p) if bytes.len() >= 2 && bytes.first() == Some(&b'(') => p,
      _ => return Err(invalid()),
    };

    let mut params: Vec<VarType> = Vec::new();
    if parenth > 1 {
      let parameters = descriptor.get(1..parenth).unwrap_or("");
      let pb = parameters.as_bytes();
      // all parameter types are split off before any of them is parsed (the order of the errors)
      let mut lst: SmallVec<[&str; 8]> = SmallVec::new();
      let mut index_from: Option<usize> = None;
      let mut index = 0usize;
      while let Some(&c) = pb.get(index) {
        match c {
          b'[' => {
            if index_from.is_none() {
              index_from = Some(index);
            }
            index += 1;
          }
          b'L' => {
            let ind = pb.get(index..).and_then(|rest| rest.iter().position(|&c| c == b';')).map(|p| p + index).ok_or_else(invalid)?;
            let start = index_from.unwrap_or(index);
            lst.push(parameters.get(start..ind + 1).unwrap_or(""));
            index = ind + 1;
            index_from = None;
          }
          _ => {
            let start = index_from.unwrap_or(index);
            let width = parameters.get(index..).and_then(|rest| rest.chars().next()).map(char::len_utf8).unwrap_or(1);
            lst.push(parameters.get(start..index + width).unwrap_or(""));
            index += width;
            index_from = None;
          }
        }
      }
      params.reserve_exact(lst.len());
      for p in lst {
        params.push(VarType::from_signature(p)?);
      }
    }

    let ret = VarType::from_signature(descriptor.get(parenth + 1..).unwrap_or(""))?;
    Ok(MethodDescriptor { params: Arc::from(params), ret, descriptor: Arc::from(descriptor), generic_info: None })
  }

  /// `addGenericDescriptor(desc)` with a new descriptor object.
  pub fn add_generic_descriptor(&mut self, desc: GenericMethodDescriptor) {
    self.generic_info = Some(SharedSignature::new(Some(desc)));
  }

  /// `addGenericDescriptor(desc)` with an existing (shared) descriptor object.
  pub fn add_shared_generic_descriptor(&mut self, desc: SharedSignature<GenericMethodDescriptor>) {
    self.generic_info = Some(desc);
  }

  /// The current `genericInfo`.
  pub fn generic_info(&self) -> Option<Arc<GenericMethodDescriptor>> {
    self.generic_info.as_ref().and_then(|g| g.get())
  }

  /// `buildNewDescriptor(builder)`: returns the renamed descriptor, if anything changed.
  pub fn build_new_descriptor(&self, builder: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let mut updated = false;
    let mut new_params = self.params.to_vec();
    for p in new_params.iter_mut() {
      if let Some(s) = build_new_type(p, builder) {
        *p = s;
        updated = true;
      }
    }
    let mut new_ret = self.ret.clone();
    if let Some(s) = build_new_type(&self.ret, builder) {
      new_ret = s;
      updated = true;
    }
    if updated {
      let mut res = String::from("(");
      for p in &new_params {
        res.push_str(&p.to_string());
      }
      res.push(')');
      res.push_str(&new_ret.to_string());
      return Some(res);
    }
    None
  }

  /// The descriptor string this descriptor was parsed from.
  pub fn descriptor(&self) -> &str {
    &self.descriptor
  }
}

impl fmt::Display for MethodDescriptor {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.descriptor)
  }
}

fn build_new_type(t: &VarType, builder: &dyn Fn(&str) -> Option<String>) -> Option<VarType> {
  if t.type_ == CodeType::Object {
    if let Some(new_name) = builder(t.val()) {
      return Some(VarType::new(t.type_, t.array_dim, Some(&new_name)));
    }
  }
  None
}

#[derive(Debug, Clone)]
pub struct FieldDescriptor {
  pub type_: VarType,
  pub descriptor_string: ArcStr,
}

impl PartialEq for FieldDescriptor {
  fn eq(&self, other: &Self) -> bool {
    self.type_ == other.type_
  }
}

impl FieldDescriptor {
  pub fn parse(descriptor: &str) -> Result<FieldDescriptor> {
    Ok(FieldDescriptor { type_: VarType::from_signature(descriptor)?, descriptor_string: ArcStr::from(descriptor) })
  }

  /// [`FieldDescriptor::parse`] keeping the given (shared) descriptor string.
  pub fn parse_shared(descriptor: &ArcStr) -> Result<FieldDescriptor> {
    Ok(FieldDescriptor { type_: VarType::from_signature(descriptor)?, descriptor_string: descriptor.clone() })
  }

  pub fn build_new_descriptor(&self, builder: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if self.type_.type_ == CodeType::Object {
      if let Some(new_name) = builder(self.type_.val()) {
        return Some(VarType::new(self.type_.type_, self.type_.array_dim, Some(&new_name)).to_string());
      }
    }
    None
  }
}
