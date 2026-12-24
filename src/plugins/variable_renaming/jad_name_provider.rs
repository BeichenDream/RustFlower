//! Port of `JADNameProvider`: JAD style variable names (`i`, `j`, `s`, `flag`, `astring`, ...).

use std::any::Any;
use foldhash::{HashMap, HashMapExt};
use std::sync::Arc;

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::variable_naming::{default_rename_parameter, RenameInput, VariableNameProvider, VariableNamingFactory};
use crate::ir::ctx::Ctx;
use crate::modules::decompiler::type_names;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::gen::var_type::VarType;
use crate::structs::struct_class::StructMethod;

use super::{parameter_slots, RENAME_PARAMETERS, USE_JAD_PARAMETER_NAMING};

/// `JADNameProvider.Holder`: the names of a type and how many of them were handed out.
#[derive(Debug, Clone)]
struct Holder {
  id: i32,
  skip_zero: bool,
  names: Vec<String>,
}

impl Holder {
  fn new(id: i32, skip_zero: bool, names: &[&str]) -> Self {
    Holder { id, skip_zero, names: names.iter().map(|n| n.to_string()).collect() }
  }
}

/// `JADNameProvider`
pub struct JadNameProvider {
  last: HashMap<String, Holder>,
  remap: HashMap<String, String>,
  parameters: HashMap<i32, String>,
  method: Arc<StructMethod>,
  rename_parameters: bool,
}

impl JadNameProvider {
  pub fn new(rename_parameters: bool, method: Arc<StructMethod>) -> Self {
    let mut last = HashMap::new();
    let mut add = |ty: &str, holder: Holder| {
      last.insert(ty.to_string(), holder);
    };
    add("int", Holder::new(0, true, &["i", "j", "k", "l"]));
    add("byte", Holder::new(0, false, &["b"]));
    add("char", Holder::new(0, false, &["c"]));
    add("short", Holder::new(1, false, &["short"]));
    add("boolean", Holder::new(0, true, &["flag"]));
    add("double", Holder::new(0, false, &["d"]));
    add("float", Holder::new(0, true, &["f"]));
    add("File", Holder::new(1, true, &["file"]));
    add("String", Holder::new(0, true, &["s"]));
    add("Class", Holder::new(0, true, &["oclass"]));
    add("Long", Holder::new(0, true, &["olong"]));
    add("Byte", Holder::new(0, true, &["obyte"]));
    add("Short", Holder::new(0, true, &["oshort"]));
    add("Boolean", Holder::new(0, true, &["obool"]));
    add("Package", Holder::new(0, true, &["opackage"]));
    add("Enum", Holder::new(0, true, &["oenum"]));

    let mut remap = HashMap::new();
    remap.insert("long".to_string(), "int".to_string());

    JadNameProvider { last, remap, parameters: HashMap::new(), method, rename_parameters }
  }

  /// `getNewName(type)`
  fn get_new_name(&mut self, type_name: &str) -> Result<String> {
    let mut index: Option<String> = None;
    let findtype = collapse_arrays(type_name);

    if self.last.contains_key(&findtype) {
      index = Some(findtype);
    } else {
      let lower = findtype.to_lowercase();
      if self.last.contains_key(&lower) {
        index = Some(lower);
      } else if let Some(mapped) = self.remap.get(type_name) {
        index = Some(mapped.clone());
      }
    }

    let mut type_name = type_name.to_string();
    let no_index = index.as_deref().is_none_or(str::is_empty);
    // CAPS_START "^[A-Z]" or ARRAY "(\[|\.\.\.)"
    if no_index && (type_name.starts_with(|c: char| c.is_ascii_uppercase()) || type_name.contains('[') || type_name.contains("...")) {
      // replace multi things with arrays.
      type_name = collapse_arrays(&type_name.replace("...", "[]"));

      let mut name = type_name.to_lowercase();
      // Strip single dots that might happen because of inner class references
      name = name.replace('.', "");
      let skip_zero = true;

      if type_name.contains('[') {
        name = format!("a{}", name.replace("[]", "").replace("...", ""));
      }

      let key = type_name.to_lowercase();
      self.last.insert(key.clone(), Holder { id: 0, skip_zero, names: vec![name] });
      index = Some(key);
    }

    let index = match index {
      Some(i) if !i.is_empty() => i,
      _ => return Ok(type_name.to_lowercase()),
    };

    let holder = self.last.get_mut(&index).ok_or_else(|| DecompError::null(format!("no names for the type {}", index)))?;
    let id = holder.id;
    let amount = i32::try_from(holder.names.len()).map_err(|_| DecompError::index("too many names"))?;

    let name = if amount == 1 {
      let base = holder.names.first().ok_or_else(|| DecompError::index("Index 0 out of bounds"))?;
      if id == 0 && holder.skip_zero {
        base.clone()
      } else {
        format!("{}{}", base, id)
      }
    } else {
      let num = id.checked_div(amount).ok_or_else(|| DecompError::runtime("/ by zero"))?;
      let slot = id.checked_rem(amount).ok_or_else(|| DecompError::runtime("/ by zero"))?;
      let base = usize::try_from(slot)
        .ok()
        .and_then(|s| holder.names.get(s))
        .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", slot, amount)))?;
      if id < amount && holder.skip_zero {
        base.clone()
      } else {
        format!("{}{}", base, num)
      }
    };

    holder.id = holder.id.wrapping_add(1);
    Ok(name)
  }

  /// `parameters.computeIfAbsent(index, k -> getNewName(type))`
  fn parameter_name(&mut self, index: i32, type_name: &str) -> Result<String> {
    if let Some(name) = self.parameters.get(&index) {
      return Ok(name.clone());
    }
    let name = self.get_new_name(type_name)?;
    self.parameters.insert(index, name.clone());
    Ok(name)
  }
}

impl VariableNameProvider for JadNameProvider {
  fn rename(&mut self, entries: &RenameInput) -> Result<Option<HashMap<VarVersionPair, String>>> {
    let params = parameter_slots(&self.method)?;

    let mut keys: Vec<VarVersionPair> = entries.keys().copied().collect();
    keys.sort();

    let mut result = HashMap::new();
    for ver in keys {
      let cast = match entries.get(&ver) {
        Some((_, cast)) => cast,
        None => continue,
      };
      let type_name = clean_type(cast);
      if type_name == "this" {
        continue;
      }
      if ver.var >= params {
        result.insert(ver, self.get_new_name(&type_name)?);
      } else if self.rename_parameters {
        let name = self.parameter_name(ver.var, &type_name)?;
        result.insert(ver, name);
      }
    }
    Ok(Some(result))
  }

  fn rename_parameter(&mut self, ctx: &mut Ctx, flags: i32, var_type: &VarType, name: Option<&str>, index: i32) -> Result<Option<String>> {
    let type_name = type_names::get_cast_type_name(ctx, var_type, true)?;
    if !self.rename_parameters {
      return Ok(default_rename_parameter(self, flags, name, index));
    }

    Ok(Some(self.parameter_name(index, &clean_type(&type_name))?))
  }

  fn add_parent_context(&mut self, parent: &dyn VariableNameProvider) -> Result<()> {
    let parent = parent.as_any().downcast_ref::<JadNameProvider>().ok_or_else(|| DecompError::class_cast("the parent name provider is not a JADNameProvider"))?;
    self.last = parent.last.clone();
    self.remap = parent.remap.clone();
    Ok(())
  }

  fn as_any(&self) -> &dyn Any {
    self
  }
}

/// `cleanType(type)`: the simple name of a type, without type arguments.
fn clean_type(type_name: &str) -> String {
  let mut t = type_name;
  if let Some(i) = t.find('<') {
    t = t.get(..i).unwrap_or(t);
  }
  if let Some(i) = t.rfind('.') {
    t = t.get(i + 1..).unwrap_or(t);
  }
  t.to_string()
}

/// Replaces `[][]` with `[]` until there is none left.
fn collapse_arrays(type_name: &str) -> String {
  let mut t = type_name.to_string();
  while t.contains("[][]") {
    t = t.replace("[][]", "[]");
  }
  t
}

/// `JADNameProvider.JADNameProviderFactory`
pub struct JadNameProviderFactory;

impl VariableNamingFactory for JadNameProviderFactory {
  fn create_factory(&self, method: &Arc<StructMethod>) -> Box<dyn VariableNameProvider> {
    let rename_parameters = decompiler_context::get_option(RENAME_PARAMETERS) || decompiler_context::get_option(USE_JAD_PARAMETER_NAMING);
    Box::new(JadNameProvider::new(rename_parameters, method.clone()))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn clean_type_strips_packages_and_arguments() {
    assert_eq!(clean_type("java.util.Map.Entry<K, V>"), "Entry");
    assert_eq!(clean_type("List<String>[]"), "List");
    assert_eq!(clean_type("int[]"), "int[]");
  }

  #[test]
  fn collapse_arrays_keeps_one_dimension() {
    assert_eq!(collapse_arrays("int[][][]"), "int[]");
    assert_eq!(collapse_arrays("String[][]"), "String[]");
  }
}
