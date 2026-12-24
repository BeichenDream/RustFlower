//! Port of `StartEndPair`.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StartEndPair {
  pub start: i32,
  pub end: i32,
}

impl StartEndPair {
  pub fn new(start: i32, end: i32) -> Self {
    StartEndPair { start, end }
  }

  pub fn join(pairs: &[Option<StartEndPair>]) -> StartEndPair {
    let mut start = i32::MAX;
    let mut end = i32::MIN;
    for pair in pairs.iter().flatten() {
      start = start.min(pair.start);
      end = end.max(pair.end);
    }
    StartEndPair::new(start, end)
  }
}

impl fmt::Display for StartEndPair {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{}->{}", self.start, self.end)
  }
}
