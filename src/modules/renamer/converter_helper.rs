//! Port of `ConverterHelper`: the default identifier renamer.

use foldhash::HashSet;
use std::sync::{Mutex, OnceLock};
use crate::util::java_chars::JavaUnits;

use regex::Regex;

use crate::code::code_constants::{CLINIT_NAME, INIT_NAME};
use crate::fernflower::extern_::identifier_renamer::{ElementType, IdentifierRenamer};
use crate::util::java_chars;

const KEYWORDS: [&str; 53] = [
  "abstract", "do", "if", "package", "synchronized", "boolean", "double", "implements", "private", "this", "break", "else", "import",
  "protected", "throw", "byte", "extends", "instanceof", "public", "throws", "case", "false", "int", "return", "transient", "catch",
  "final", "interface", "short", "true", "char", "finally", "long", "static", "try", "class", "float", "native", "strictfp", "void",
  "const", "for", "new", "super", "volatile", "continue", "goto", "null", "switch", "while", "default", "assert", "enum",
];

const RESERVED_WINDOWS_NAMESPACE: [&str; 22] = [
  "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4",
  "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// `OBF_REGEX = ^(?:.{1,3}(?:$|\$))+` used with `matches()` (a full match).
fn obf_regex() -> Option<&'static Regex> {
  static RE: OnceLock<Option<Regex>> = OnceLock::new();
  RE.get_or_init(|| Regex::new(r"\A(?:.{1,3}(?:\z|\$))+\z").ok()).as_ref()
}

#[derive(Debug, Default)]
struct State {
  class_counter: i32,
  field_counter: i32,
  method_counter: i32,
  set_non_standard_class_names: HashSet<String>,
}

/// `ConverterHelper`
#[derive(Debug, Default)]
pub struct ConverterHelper {
  state: Mutex<State>,
}

impl ConverterHelper {
  pub fn new() -> Self {
    Self::default()
  }

  fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
  }

  fn next_class_counter(state: &mut State) -> i32 {
    let c = state.class_counter;
    state.class_counter = c.wrapping_add(1);
    c
  }

  /// `ConverterHelper.getSimpleClassName(fullName)`
  pub fn get_simple_class_name(full_name: &str) -> &str {
    match full_name.rfind('/') {
      Some(i) => full_name.get(i + 1..).unwrap_or(""),
      None => full_name,
    }
  }

  /// `ConverterHelper.replaceSimpleClassName(fullName, newName)`
  pub fn replace_simple_class_name(full_name: &str, new_name: &str) -> String {
    let prefix = match full_name.rfind('/') {
      Some(i) => full_name.get(..i + 1).unwrap_or(""),
      None => "",
    };
    format!("{}{}", prefix, new_name)
  }
}

/// Return `true` if, and only if the identifier is compliant to JLS9 section 3.8 AND does not contain
/// so-called "ignorable" characters (which javac removes silently, so they can only appear in
/// specially crafted obfuscated classes, see JDK-7144981).
fn is_valid_identifier(is_method: bool, identifier: &str) -> bool {
  if is_method && (identifier == INIT_NAME || identifier == CLINIT_NAME) {
    return true;
  }

  let mut units = identifier.java_units();
  match units.next() {
    Some(first) if java_chars::is_java_identifier_start(first) => {}
    _ => return false,
  }

  units.all(|ch| java_chars::is_java_identifier_part(ch) && !java_chars::is_identifier_ignorable(ch))
}

impl IdentifierRenamer for ConverterHelper {
  fn to_be_renamed(&self, element_type: ElementType, class_name: &str, element: Option<&str>, _descriptor: Option<&str>) -> bool {
    let value = if element_type == ElementType::Class { Some(class_name) } else { element };
    let value = match value {
      None => return true,
      Some(v) => v,
    };
    if value.is_empty() || !is_valid_identifier(element_type == ElementType::Method, value) || KEYWORDS.contains(&value) {
      return true;
    }
    let is_windows_reserved = RESERVED_WINDOWS_NAMESPACE.contains(&value.to_lowercase().as_str());
    if !is_windows_reserved && obf_regex().map(|re| re.is_match(value)).unwrap_or(false) {
      return true;
    }
    // account for .class
    element_type == ElementType::Class && (is_windows_reserved || java_chars::utf16_len(value) > 255 - 6)
  }

  // TODO: consider possible conflicts with not renamed classes, fields and methods!
  // We should get all relevant information here.
  fn get_next_class_name(&self, _full_name: &str, short_name: Option<&str>) -> String {
    self.with_state(|state| {
      let short_name = match short_name {
        None => return format!("class_{}", Self::next_class_counter(state)),
        Some(s) => s,
      };

      // leading digits (Character.isDigit on UTF-16 units; surrogates are no digits)
      let units: Vec<u16> = short_name.java_units().collect();
      let index = units.iter().take_while(|u| java_chars::category(**u) == unicode_general_category::GeneralCategory::DecimalNumber).count();

      if index == 0 || index == units.len() {
        format!("class_{}", Self::next_class_counter(state))
      } else {
        let name = crate::util::java_chars::string_from_units(units.get(index..).unwrap_or(&[]));
        if state.set_non_standard_class_names.contains(&name) {
          format!("Inner{}_{}", name, Self::next_class_counter(state))
        } else {
          state.set_non_standard_class_names.insert(name.clone());
          format!("Inner{}", name)
        }
      }
    })
  }

  fn get_next_field_name(&self, _class_name: &str, _field: &str, _descriptor: &str) -> String {
    self.with_state(|state| {
      let c = state.field_counter;
      state.field_counter = c.wrapping_add(1);
      format!("field_{}", c)
    })
  }

  fn get_next_method_name(&self, _class_name: &str, _method: &str, _descriptor: &str) -> String {
    self.with_state(|state| {
      let c = state.method_counter;
      state.method_counter = c.wrapping_add(1);
      format!("method_{}", c)
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn obfuscated_names_are_renamed() {
    let h = ConverterHelper::new();
    assert!(h.to_be_renamed(ElementType::Class, "a", None, None));
    assert!(h.to_be_renamed(ElementType::Class, "ab$c", None, None));
    assert!(h.to_be_renamed(ElementType::Field, "x", Some("abc"), Some("I")));
    assert!(!h.to_be_renamed(ElementType::Field, "x", Some("abcd"), Some("I")));
    assert!(h.to_be_renamed(ElementType::Method, "x", Some("int"), Some("()V")));
    assert!(!h.to_be_renamed(ElementType::Method, "x", Some("<init>"), Some("()V")));
    // windows reserved names: classes only
    assert!(h.to_be_renamed(ElementType::Class, "Con", None, None));
    assert!(!h.to_be_renamed(ElementType::Field, "x", Some("con"), Some("I")));
  }

  #[test]
  fn class_names() {
    let h = ConverterHelper::new();
    assert_eq!(h.get_next_class_name("a/b", Some("b")), "class_0");
    assert_eq!(h.get_next_class_name("a/1Foo", Some("1Foo")), "InnerFoo");
    assert_eq!(h.get_next_class_name("a/2Foo", Some("2Foo")), "InnerFoo_1");
    assert_eq!(h.get_next_class_name("a/12", Some("12")), "class_2");
    assert_eq!(ConverterHelper::get_simple_class_name("a/b/C"), "C");
    assert_eq!(ConverterHelper::replace_simple_class_name("a/b/C", "D"), "a/b/D");
    assert_eq!(ConverterHelper::replace_simple_class_name("C", "D"), "D");
  }
}
