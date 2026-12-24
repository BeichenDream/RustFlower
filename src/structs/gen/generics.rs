//! Ports of `GenericClassDescriptor`, `GenericFieldDescriptor`, `GenericMethodDescriptor`,
//! `GenericMain` (signature parsing) and `GenericsChecker`.

use foldhash::{HashMap, HashMapExt};

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::structs::gen::var_type::{self as vt, CodeType, VarType};

#[derive(Debug, Clone)]
pub struct GenericClassDescriptor {
  pub superclass: Option<VarType>,
  pub generic_type: VarType,
  pub superinterfaces: Vec<VarType>,
  pub fparameters: Vec<String>,
  pub fbounds: Vec<Vec<VarType>>,
}

impl GenericClassDescriptor {
  pub fn get_checker(&self) -> GenericsChecker {
    GenericsChecker::new(&self.fparameters, &self.fbounds)
  }

  pub fn verify_types(&mut self, actual_superclass: &VarType, actual_super_interfaces: &[VarType]) {
    let checker = self.get_checker();
    if let Some(sc) = &self.superclass {
      if !checker.is_properly_bounded(actual_superclass, sc) {
        decompiler_context::log(
          &format!("Mismatched superclass signature, expected: {}, actual: {}", actual_superclass, sc.val()),
          Severity::Warn,
        );
        self.superclass = Some(actual_superclass.clone());
      }
    }
    for i in 0..self.superinterfaces.len() {
      let actual = match actual_super_interfaces.get(i) {
        Some(a) => a.clone(),
        None => {
          decompiler_context::log("Actual superinterface count is less than expected", Severity::Warn);
          break;
        }
      };
      let super_interface = match self.superinterfaces.get(i) {
        Some(s) => s.clone(),
        None => break,
      };
      if !checker.is_properly_bounded(&actual, &super_interface) {
        decompiler_context::log(
          &format!("Mismatched superinterface signature, expected: {}, actual: {}", actual, super_interface.val()),
          Severity::Warn,
        );
        if let Some(slot) = self.superinterfaces.get_mut(i) {
          *slot = actual;
        }
      }
    }
  }
}

#[derive(Debug, Clone)]
pub struct GenericFieldDescriptor {
  pub type_: VarType,
}

impl GenericFieldDescriptor {
  pub fn new(type_: VarType) -> Self {
    GenericFieldDescriptor { type_ }
  }

  pub fn verify_type(&mut self, containing_class_generics: Option<&GenericClassDescriptor>, real_type: &VarType) {
    let containing = match containing_class_generics {
      None => {
        self.verify_loosely(real_type);
        return;
      }
      Some(c) => c,
    };
    let checker = containing.get_checker();
    if !checker.is_properly_bounded(&self.type_, real_type) {
      decompiler_context::log(
        &format!("Mismatched field signature, expected: {}, actual: {}", real_type.val(), self.type_.val()),
        Severity::Warn,
      );
      self.type_ = real_type.clone();
    }
  }

  pub fn verify_loosely(&mut self, actual_type: &VarType) {
    if actual_type.higher_equal_in_lattice_than(&self.type_) {
      return;
    }
    if self.type_.type_ == CodeType::GenVar {
      return; // Impossible to verify
    }
    decompiler_context::log(
      &format!("Mismatched field signature, expected: {}, actual: {}", self.type_.val(), actual_type.val()),
      Severity::Warn,
    );
    self.type_ = actual_type.clone();
  }
}

#[derive(Debug, Clone)]
pub struct GenericMethodDescriptor {
  pub type_parameters: Vec<String>,
  pub type_parameter_bounds: Vec<Vec<VarType>>,
  pub parameter_types: Vec<VarType>,
  pub return_type: VarType,
  pub exception_types: Vec<VarType>,
}

impl GenericMethodDescriptor {
  pub fn verify_types(
    &mut self,
    checker: Option<&GenericsChecker>,
    real_param_types: &[VarType],
    real_return_type: &VarType,
    real_exception_types: &[VarType],
  ) -> Result<()> {
    let checker = match checker {
      None => GenericsChecker::new(&self.type_parameters, &self.type_parameter_bounds),
      Some(c) => c.copy_with(&self.type_parameters, &self.type_parameter_bounds),
    };

    for i in 0..self.parameter_types.len() {
      let parameter_type = self.parameter_types.get(i).cloned().ok_or_else(|| DecompError::index("parameter index"))?;
      let real_type = real_param_types
        .get(i)
        .cloned()
        .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i, real_param_types.len())))?;
      if !checker.is_properly_bounded(&parameter_type, &real_type) {
        decompiler_context::log(
          &format!("Mismatched method parameter signature, expected: {}, actual: {}", real_type.val(), parameter_type.val()),
          Severity::Warn,
        );
        if let Some(slot) = self.parameter_types.get_mut(i) {
          *slot = real_type;
        }
      }
    }

    if !checker.is_properly_bounded(&self.return_type, real_return_type) {
      decompiler_context::log(
        &format!(
          "Mismatched method return signature, expected: {}, actual: {}",
          real_return_type.val(),
          self.return_type.val()
        ),
        Severity::Warn,
      );
      self.return_type = real_return_type.clone();
    }

    for i in 0..self.exception_types.len() {
      let exception_type = self.exception_types.get(i).cloned().ok_or_else(|| DecompError::index("exception index"))?;
      let real_type = real_exception_types
        .get(i)
        .cloned()
        .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i, real_exception_types.len())))?;
      if !checker.is_properly_bounded(&exception_type, &real_type) {
        decompiler_context::log(
          &format!("Mismatched method exception signature, expected: {}, actual: {}", real_type.val(), exception_type.val()),
          Severity::Warn,
        );
      }
    }
    Ok(())
  }
}

/// `GenericsChecker`
#[derive(Debug, Clone, Default)]
pub struct GenericsChecker {
  bounds_map: HashMap<String, Vec<VarType>>,
}

impl GenericsChecker {
  pub fn empty() -> Self {
    Self::default()
  }

  pub fn new(type_variables: &[String], bounds: &[Vec<VarType>]) -> Self {
    let mut bounds_map = HashMap::new();
    for (i, tv) in type_variables.iter().enumerate() {
      bounds_map.insert(tv.clone(), bounds.get(i).cloned().unwrap_or_default());
    }
    GenericsChecker { bounds_map }
  }

  pub fn copy_with(&self, type_variables: &[String], bounds: &[Vec<VarType>]) -> Self {
    let mut new_bounds = self.bounds_map.clone();
    for (i, tv) in type_variables.iter().enumerate() {
      new_bounds.insert(tv.clone(), bounds.get(i).cloned().unwrap_or_default());
    }
    GenericsChecker { bounds_map: new_bounds }
  }

  pub fn copy_parent(&self, parent: &GenericsChecker) -> Self {
    let mut new_bounds = self.bounds_map.clone();
    for (k, v) in &parent.bounds_map {
      new_bounds.entry(k.clone()).or_insert_with(|| v.clone());
    }
    GenericsChecker { bounds_map: new_bounds }
  }

  pub fn is_properly_bounded(&self, t: &VarType, bound: &VarType) -> bool {
    if t.higher_equal_in_lattice_than(bound) {
      return true;
    }
    let bound = bound.resize_array_dim(0);
    if t.type_ == CodeType::GenVar && t.is_generic_instance() {
      if let Some(type_bounds) = self.bounds_map.get(t.val()) {
        for tb in type_bounds {
          if self.is_properly_bounded(tb, &bound) {
            return true;
          }
        }
      }
    }
    false
  }
}

fn invalid_signature(signature: &str) {
  decompiler_context::log(&format!("Invalid signature: {}", signature), Severity::Warn);
}

/// `GenericMain.parseClassSignature`
pub fn parse_class_signature(qualified_name: &str, signature: &str) -> Option<GenericClassDescriptor> {
  match try_parse_class_signature(qualified_name, signature) {
    Ok(d) => Some(d),
    Err(_) => {
      invalid_signature(signature);
      None
    }
  }
}

fn try_parse_class_signature(qualified_name: &str, signature: &str) -> Result<GenericClassDescriptor> {
  let mut fparameters = Vec::new();
  let mut fbounds = Vec::new();
  let mut sig = parse_formal_parameters(signature, &mut fparameters, &mut fbounds)?;

  let super_cl = vt::get_next_type(&sig)?;
  let superclass = vt::parse(&super_cl)?;
  sig = sig.chars().skip(super_cl.chars().count()).collect();

  let mut superinterfaces = Vec::new();
  while !sig.is_empty() {
    let super_if = vt::get_next_type(&sig)?;
    superinterfaces.push(vt::parse(&super_if)?);
    sig = sig.chars().skip(super_if.chars().count()).collect();
  }

  let mut buf = String::new();
  buf.push('L');
  buf.push_str(qualified_name);
  buf.push('<');
  for t in &fparameters {
    buf.push('T');
    buf.push_str(t);
    buf.push(';');
  }
  buf.push_str(">;");
  let generic_type = vt::parse(&buf)?;
  if !generic_type.is_generic_instance() {
    return Err(DecompError::class_cast("class signature did not produce a generic type"));
  }

  Ok(GenericClassDescriptor { superclass: Some(superclass), generic_type, superinterfaces, fparameters, fbounds })
}

/// `GenericMain.parseFieldSignature`
pub fn parse_field_signature(signature: &str) -> Option<GenericFieldDescriptor> {
  match vt::parse(signature) {
    Ok(t) => Some(GenericFieldDescriptor::new(t)),
    Err(_) => {
      invalid_signature(signature);
      None
    }
  }
}

/// `GenericMain.parseMethodSignature`
pub fn parse_method_signature(signature: &str) -> Option<GenericMethodDescriptor> {
  match try_parse_method_signature(signature) {
    Ok(d) => Some(d),
    Err(_) => {
      invalid_signature(signature);
      None
    }
  }
}

fn try_parse_method_signature(signature: &str) -> Result<GenericMethodDescriptor> {
  let mut type_parameters = Vec::new();
  let mut type_parameter_bounds = Vec::new();
  let sig = parse_formal_parameters(signature, &mut type_parameters, &mut type_parameter_bounds)?;

  let chars: Vec<char> = sig.chars().collect();
  let to = chars.iter().position(|&c| c == ')').ok_or_else(|| DecompError::index("no ')' in method signature"))?;
  let mut parameters: String = chars.get(1..to).map(|s| s.iter().collect()).ok_or_else(|| DecompError::index("bad method signature"))?;
  let mut rest: String = chars.get(to + 1..).map(|s| s.iter().collect()).unwrap_or_default();

  let mut parameter_types = Vec::new();
  while !parameters.is_empty() {
    let par = vt::get_next_type(&parameters)?;
    parameter_types.push(vt::parse(&par)?);
    parameters = parameters.chars().skip(par.chars().count()).collect();
  }

  let ret = vt::get_next_type(&rest)?;
  let return_type = vt::parse(&ret)?;
  rest = rest.chars().skip(ret.chars().count()).collect();

  let mut exception_types = Vec::new();
  if !rest.is_empty() {
    // Java String.split drops trailing empty strings
    let mut exceptions: Vec<&str> = rest.split('^').collect();
    while exceptions.last().map(|s| s.is_empty()).unwrap_or(false) {
      exceptions.pop();
    }
    for e in exceptions.iter().skip(1) {
      exception_types.push(vt::parse(e)?);
    }
  }

  Ok(GenericMethodDescriptor { type_parameters, type_parameter_bounds, parameter_types, return_type, exception_types })
}

fn parse_formal_parameters(signature: &str, parameters: &mut Vec<String>, bounds: &mut Vec<Vec<VarType>>) -> Result<String> {
  let chars: Vec<char> = signature.chars().collect();
  match chars.first() {
    Some('<') => {}
    Some(_) => return Ok(signature.to_string()),
    None => return Err(DecompError::index("empty signature")),
  }

  let mut counter = 1;
  let mut index = 1usize;
  while index < chars.len() {
    match chars.get(index).copied().unwrap_or('\0') {
      '<' => counter += 1,
      '>' => {
        counter -= 1;
        if counter == 0 {
          break;
        }
      }
      _ => {}
    }
    index += 1;
  }

  let mut value: String = chars.get(1..index).map(|s| s.iter().collect()).ok_or_else(|| DecompError::index("bad formal parameters"))?;
  let rest: String = chars.get(index + 1..).map(|s| s.iter().collect()).ok_or_else(|| DecompError::index("bad formal parameters"))?;

  while !value.is_empty() {
    let vchars: Vec<char> = value.chars().collect();
    let to = vchars.iter().position(|&c| c == ':').ok_or_else(|| DecompError::index("bad formal parameter"))?;
    let param: String = vchars.get(..to).map(|s| s.iter().collect()).unwrap_or_default();
    value = vchars.get(to + 1..).map(|s| s.iter().collect()).unwrap_or_default();

    let mut lst_bounds = Vec::new();
    loop {
      if value.starts_with(':') {
        // empty superclass, skip
        value = value.chars().skip(1).collect();
      }
      if value.is_empty() {
        return Err(DecompError::index("String index out of range: 0"));
      }
      let bound = vt::get_next_type(&value)?;
      lst_bounds.push(vt::parse(&bound)?);
      value = value.chars().skip(bound.chars().count()).collect();

      if value.is_empty() || !value.starts_with(':') {
        break;
      } else {
        value = value.chars().skip(1).collect();
      }
    }
    parameters.push(param);
    bounds.push(lst_bounds);
  }
  Ok(rest)
}

const TYPE_NAMES: [&str; 8] = ["byte", "char", "double", "float", "int", "long", "short", "boolean"];

/// Primitive type name for `GenericMain.getTypeName` (non-object part).
pub fn primitive_type_name(t: CodeType) -> Option<&'static str> {
  if t <= CodeType::Boolean {
    TYPE_NAMES.get(t as usize).copied()
  } else if t == CodeType::Void {
    Some("void")
  } else {
    None
  }
}
