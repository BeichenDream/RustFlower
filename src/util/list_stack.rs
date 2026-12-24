//! Port of `ListStack`: a vector used as a stack with offset based access.

use crate::error::{DecompError, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct ListStack<T> {
  pub items: Vec<T>,
}

impl<T> Default for ListStack<T> {
  fn default() -> Self {
    ListStack { items: Vec::new() }
  }
}

impl<T: Clone> ListStack<T> {
  pub fn new() -> Self {
    ListStack { items: Vec::new() }
  }

  pub fn from_vec(items: Vec<T>) -> Self {
    ListStack { items }
  }

  pub fn len(&self) -> usize {
    self.items.len()
  }

  pub fn is_empty(&self) -> bool {
    self.items.is_empty()
  }

  pub fn push(&mut self, item: T) {
    self.items.push(item);
  }

  pub fn peek(&self) -> Result<&T> {
    self.items.last().ok_or_else(|| DecompError::index("peek on empty stack"))
  }

  pub fn pop(&mut self) -> Result<T> {
    self.items.pop().ok_or_else(|| DecompError::index("pop on empty stack"))
  }

  /// Pops `count` elements, returning the last popped one.
  pub fn pop_n(&mut self, count: usize) -> Result<Option<T>> {
    let mut o = None;
    for _ in 0..count {
      o = Some(self.pop()?);
    }
    Ok(o)
  }

  pub fn remove_multiple(&mut self, count: usize) -> Result<()> {
    self.pop_n(count)?;
    Ok(())
  }

  /// Element at `size + offset` (offset is negative).
  pub fn get_by_offset(&self, offset: i32) -> Result<&T> {
    let idx = self.items.len() as i64 + offset as i64;
    if idx < 0 {
      return Err(DecompError::index(format!("stack offset {} out of range", offset)));
    }
    self.items.get(idx as usize).ok_or_else(|| DecompError::index(format!("stack offset {} out of range", offset)))
  }

  /// Inserts an element at `size + offset`.
  pub fn insert_by_offset(&mut self, offset: i32, item: T) -> Result<()> {
    let idx = self.items.len() as i64 + offset as i64;
    if idx < 0 || idx as usize > self.items.len() {
      return Err(DecompError::index(format!("stack offset {} out of range", offset)));
    }
    self.items.insert(idx as usize, item);
    Ok(())
  }

  pub fn get(&self, index: usize) -> Result<&T> {
    self.items.get(index).ok_or_else(|| DecompError::index(format!("stack index {} out of range", index)))
  }

  pub fn clear(&mut self) {
    self.items.clear();
  }

  pub fn iter(&self) -> std::slice::Iter<'_, T> {
    self.items.iter()
  }
}
