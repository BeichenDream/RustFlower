//! Port of `TinyNameProvider` (adapted by Vineflower from FabricMC's tiny-remapper): short
//! names for primitives (`i`, `j`, `bl`, ...) and the lowercase simple type name for objects.

use std::any::Any;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::sync::Arc;

use crate::code::code_constants::ACC_STATIC;
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::variable_naming::{default_rename_parameter, RenameInput, VariableNameProvider, VariableNamingFactory};
use crate::ir::ctx::Ctx;
use crate::modules::decompiler::type_names;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::gen::var_type::{CodeType, VarType};
use crate::structs::struct_class::StructMethod;
use crate::util::text_util;

use super::{parameter_slots, RENAME_PARAMETERS};

/// `TinyNameProvider`
pub struct TinyNameProvider {
  parameters: HashMap<i32, String>,
  method: Arc<StructMethod>,
  rename_parameters: bool,
  used_names: HashSet<String>,
}

impl TinyNameProvider {
  pub fn new(rename_parameters: bool, method: Arc<StructMethod>) -> Self {
    TinyNameProvider { parameters: HashMap::new(), method, rename_parameters, used_names: HashSet::new() }
  }

  /// `getNewName(Pair.of(type, typeName))`; `None` for types without a naming scheme.
  fn get_new_name(&mut self, var_type: Option<&VarType>, type_name: &str) -> Result<Option<String>> {
    self.used_names.insert(type_name.to_string());
    let var_type = var_type.ok_or_else(|| DecompError::null("the variable has no type"))?;

    let mut increment = true;
    let mut name = match var_type.type_ {
      CodeType::ByteChar | CodeType::ShortChar | CodeType::Int => "i".to_string(),
      CodeType::Long => "l".to_string(),
      CodeType::Byte => "b".to_string(),
      CodeType::Short => "s".to_string(),
      CodeType::Char => "c".to_string(),
      CodeType::Float => "f".to_string(),
      CodeType::Double => "d".to_string(),
      CodeType::Boolean => {
        increment = false;
        "bl".to_string()
      }
      CodeType::Object | CodeType::GenVar => {
        // Lowercase first letter
        let mut name = lowercase_first_char(type_name)?;

        if var_type.array_dim > 0 && !name.ends_with('s') {
          name.push('s');
        }

        increment = false;
        name
      }
      _ => return Ok(None),
    };

    if increment {
      // Must be of length 1
      let mut idx_start = name.chars().next().map(|c| c as i32 - 'a' as i32).unwrap_or(0);
      while self.used_names.contains(&name) {
        name = convert_to_name(idx_start);
        idx_start = idx_start.wrapping_add(1);
      }
    } else {
      // Increment via numbers
      let oname = name.clone();
      let mut idx: i32 = 0;
      while self.used_names.contains(&name) {
        idx = idx.wrapping_add(1);
        name = format!("{}{}", oname, idx);
      }
    }

    if text_util::is_keyword(&name, self.method.bytecode_version.has_enums(), (self.method.access_flags & ACC_STATIC) != 0) {
      name.push('_');
    }

    self.used_names.insert(name.clone());

    Ok(Some(name))
  }

  /// `parameters.computeIfAbsent(index, k -> getNewName(Pair.of(type, typeName)))`
  fn parameter_name(&mut self, index: i32, var_type: Option<&VarType>, type_name: &str) -> Result<Option<String>> {
    if let Some(name) = self.parameters.get(&index) {
      return Ok(Some(name.clone()));
    }
    let name = self.get_new_name(var_type, type_name)?;
    if let Some(n) = &name {
      self.parameters.insert(index, n.clone());
    }
    Ok(name)
  }
}

impl VariableNameProvider for TinyNameProvider {
  fn rename(&mut self, entries: &RenameInput) -> Result<Option<HashMap<VarVersionPair, String>>> {
    let params = parameter_slots(&self.method)?;

    let mut keys: Vec<VarVersionPair> = entries.keys().copied().collect();
    keys.sort();

    let mut result = HashMap::new();
    for ver in keys {
      let (var_type, cast) = match entries.get(&ver) {
        Some(entry) => entry,
        None => continue,
      };
      let type_name = clean_type(cast);

      // a null name keeps the variable name
      let name = if ver.var >= params {
        self.get_new_name(var_type.as_ref(), &type_name)?
      } else if self.rename_parameters {
        self.parameter_name(ver.var, var_type.as_ref(), &type_name)?
      } else {
        None
      };
      if let Some(name) = name {
        result.insert(ver, name);
      }
    }

    Ok(Some(result))
  }

  fn rename_parameter(&mut self, ctx: &mut Ctx, flags: i32, var_type: &VarType, name: Option<&str>, index: i32) -> Result<Option<String>> {
    let type_name = ctx.with_imports_locked(|ctx| type_names::get_cast_type_name(ctx, var_type, true))?;
    if !self.rename_parameters {
      return Ok(default_rename_parameter(self, flags, name, index));
    }

    self.parameter_name(index, Some(var_type), &clean_type(&type_name))
  }

  fn add_parent_context(&mut self, parent: &dyn VariableNameProvider) -> Result<()> {
    let parent = parent.as_any().downcast_ref::<TinyNameProvider>().ok_or_else(|| DecompError::class_cast("the parent name provider is not a TinyNameProvider"))?;
    self.used_names.extend(parent.used_names.iter().cloned());
    Ok(())
  }

  fn as_any(&self) -> &dyn Any {
    self
  }
}

/// `Character.toLowerCase(name.charAt(0)) + name.substring(1)` if the first UTF-16 unit is an
/// uppercase letter.
fn lowercase_first_char(name: &str) -> Result<String> {
  let mut chars = name.chars();
  let first = chars.next().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
  // a supplementary character starts with a (never uppercase) high surrogate
  if (first as u32) < 0x10000 && first.is_uppercase() {
    // the simple lowercase mapping: the first character of the full mapping
    let lower = first.to_lowercase().next().unwrap_or(first);
    let mut result = String::with_capacity(name.len());
    result.push(lower);
    result.push_str(chars.as_str());
    return Ok(result);
  }
  Ok(name.to_string())
}

/// `convertToName(idx)`: `Integer.toString(idx, 26)` with the digits mapped to `a` to `z`.
fn convert_to_name(idx: i32) -> String {
  let mut letters: Vec<char> = Vec::new();
  let mut n = idx.unsigned_abs();
  loop {
    // n % 26 < 26
    letters.push(char::from(b'a' + (n % 26) as u8));
    n /= 26;
    if n == 0 {
      break;
    }
  }
  if idx < 0 {
    // the sign is mapped like a digit: 'a' + ('-' - '0')
    letters.push('^');
  }
  // TODO: idx 26 starts at 'ba', when it should start at 'aa'
  letters.iter().rev().collect()
}

/// `cleanType(type)`: the simple name of a type, without type arguments and array brackets.
fn clean_type(type_name: &str) -> String {
  let mut t = type_name;
  if let Some(i) = t.find('<') {
    t = t.get(..i).unwrap_or(t);
  }

  if let Some(i) = t.rfind('.') {
    t = t.get(i + 1..).unwrap_or(t);
  }

  if let Some(i) = t.rfind('$') {
    t = t.get(i + 1..).unwrap_or(t);
  }

  t.replace("[]", "")
}

/// `TinyNameProvider.TinyNameProviderFactory`
pub struct TinyNameProviderFactory;

impl VariableNamingFactory for TinyNameProviderFactory {
  fn create_factory(&self, method: &Arc<StructMethod>) -> Box<dyn VariableNameProvider> {
    Box::new(TinyNameProvider::new(decompiler_context::get_option(RENAME_PARAMETERS), method.clone()))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn names_are_base_26_letters() {
    assert_eq!(convert_to_name(0), "a");
    assert_eq!(convert_to_name(8), "i");
    assert_eq!(convert_to_name(25), "z");
    assert_eq!(convert_to_name(26), "ba");
    assert_eq!(convert_to_name(-1), "^b");
  }

  #[test]
  fn clean_type_strips_outer_classes_and_arrays() {
    assert_eq!(clean_type("Map.Entry<K, V>"), "Entry");
    assert_eq!(clean_type("Outer$Inner[][]"), "Inner");
    assert_eq!(clean_type("int[]"), "int");
  }

  #[test]
  fn first_char_is_lowercased() {
    assert_eq!(lowercase_first_char("String").ok().as_deref(), Some("string"));
    assert_eq!(lowercase_first_char("list").ok().as_deref(), Some("list"));
    assert_eq!(lowercase_first_char("\u{130}x").ok().as_deref(), Some("ix"));
    assert!(lowercase_first_char("").is_err());
  }
}
