//! Port of `VarVersionPair`.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VarVersionPair {
  pub var: i32,
  pub version: i32,
}

impl VarVersionPair {
  pub const fn new(var: i32, version: i32) -> Self {
    VarVersionPair { var, version }
  }

  pub fn is(&self, var: i32, version: i32) -> bool {
    self.var == var && self.version == version
  }
}

impl fmt::Display for VarVersionPair {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "({},{})", self.var, self.version)
  }
}
