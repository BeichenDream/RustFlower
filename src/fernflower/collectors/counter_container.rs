//! Port of `CounterContainer`: per-method id counters.

pub const STATEMENT_COUNTER: usize = 0;
pub const EXPRESSION_COUNTER: usize = 1;
pub const VAR_COUNTER: usize = 2;
pub const DOT_FILE_COUNTER: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CounterContainer {
  values: [i32; 4],
}

impl Default for CounterContainer {
  fn default() -> Self {
    CounterContainer { values: [1, 1, 1, 1] }
  }
}

impl CounterContainer {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn set_counter(&mut self, counter: usize, value: i32) {
    if let Some(v) = self.values.get_mut(counter) {
      *v = value;
    }
  }

  pub fn get_counter(&self, counter: usize) -> i32 {
    self.values.get(counter).copied().unwrap_or(0)
  }

  pub fn get_counter_and_increment(&mut self, counter: usize) -> i32 {
    match self.values.get_mut(counter) {
      Some(v) => {
        let r = *v;
        *v = v.wrapping_add(1);
        r
      }
      None => 0,
    }
  }
}
