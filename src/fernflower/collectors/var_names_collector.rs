//! Port of `VarNamesCollector`.
//!
//! The Java set of used names may contain `null` (e.g. for parameters whose `MethodParameters`
//! entry has no name); that is tracked separately by `has_null`.

use foldhash::HashSet;

#[derive(Debug, Clone, Default)]
pub struct VarNamesCollector {
  used_names: HashSet<String>,
  /// `usedNames.contains(null)`
  has_null: bool,
}

impl VarNamesCollector {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn with_names<I: IntoIterator<Item = String>>(names: I) -> Self {
    VarNamesCollector { used_names: names.into_iter().collect(), has_null: false }
  }

  /// `new VarNamesCollector(names)` for a Java set that may contain `null`.
  pub fn with_names_and_null<I: IntoIterator<Item = String>>(names: I, has_null: bool) -> Self {
    VarNamesCollector { used_names: names.into_iter().collect(), has_null }
  }

  pub fn add_name(&mut self, value: &str) {
    self.used_names.insert(value.to_string());
  }

  /// `addName(value)` with a nullable value.
  pub fn add_name_opt(&mut self, value: Option<&str>) {
    match value {
      Some(v) => self.add_name(v),
      None => self.has_null = true,
    }
  }

  pub fn add_names<'a, I: IntoIterator<Item = &'a String>>(&mut self, names: I) {
    for n in names {
      self.used_names.insert(n.clone());
    }
  }

  /// `addNames(other.getUsedNames())` (including a used `null`).
  pub fn add_names_of(&mut self, other: &VarNamesCollector) {
    self.add_names(other.used_names.iter());
    self.has_null |= other.has_null;
  }

  /// `getFreeName(int)`: `var<index>` with `x` suffixes until unused.
  pub fn get_free_name_index(&mut self, index: i32) -> String {
    self.get_free_name(&format!("var{}", index))
  }

  pub fn get_free_name(&mut self, proposition: &str) -> String {
    let mut p = proposition.to_string();
    while self.used_names.contains(&p) {
      p.push('x');
    }
    self.add_name(&p);
    p
  }

  /// `getFreeName(proposition)` with a nullable proposition: an unused `null` stays `null`,
  /// otherwise string concatenation turns it into `"nullx"`.
  pub fn get_free_name_opt(&mut self, proposition: Option<&str>) -> Option<String> {
    match proposition {
      Some(p) => Some(self.get_free_name(p)),
      None if !self.has_null => {
        self.has_null = true;
        None
      }
      None => Some(self.get_free_name("nullx")),
    }
  }

  /// The used names except `null` (see [`VarNamesCollector::has_null`]).
  pub fn used_names(&self) -> &HashSet<String> {
    &self.used_names
  }

  /// `getUsedNames().contains(null)`
  pub fn has_null(&self) -> bool {
    self.has_null
  }

  pub fn contains(&self, name: &str) -> bool {
    self.used_names.contains(name)
  }
}
