//! [`OffsetSet`]: the bytecode offsets of an expression or statement.

use smallvec::SmallVec;

/// Ordered set of bytecode offsets (`java.util.BitSet` in the original code), iterated in
/// ascending order. Nearly every expression has one to three offsets: they are kept sorted inline,
/// without memory of their own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct OffsetSet(SmallVec<[i32; 3]>);

impl OffsetSet {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn len(&self) -> usize {
    self.0.len()
  }

  pub fn is_empty(&self) -> bool {
    self.0.is_empty()
  }

  /// Adds an offset, returns whether it was absent.
  pub fn insert(&mut self, offset: i32) -> bool {
    match self.0.binary_search(&offset) {
      Ok(_) => false,
      Err(pos) => {
        // `pos <= len` (binary search insertion point)
        self.0.insert(pos, offset);
        true
      }
    }
  }

  pub fn contains(&self, offset: &i32) -> bool {
    self.0.binary_search(offset).is_ok()
  }

  /// The smallest offset.
  pub fn first(&self) -> Option<&i32> {
    self.0.first()
  }

  /// The largest offset.
  pub fn last(&self) -> Option<&i32> {
    self.0.last()
  }

  /// The offsets in ascending order.
  pub fn iter(&self) -> std::slice::Iter<'_, i32> {
    self.0.iter()
  }

  /// Restores the order after appending (sorted, without duplicates).
  fn normalize(&mut self, appended_from: usize) {
    let sorted = self.0.get(appended_from.saturating_sub(1)..).is_some_and(|tail| tail.windows(2).all(|w| matches!(w, [a, b] if a < b)));
    if !sorted {
      self.0.sort_unstable();
      self.0.dedup();
    }
  }
}

impl Extend<i32> for OffsetSet {
  fn extend<I: IntoIterator<Item = i32>>(&mut self, iter: I) {
    let start = self.0.len();
    self.0.extend(iter);
    self.normalize(start);
  }
}

impl<'a> Extend<&'a i32> for OffsetSet {
  fn extend<I: IntoIterator<Item = &'a i32>>(&mut self, iter: I) {
    self.extend(iter.into_iter().copied());
  }
}

impl FromIterator<i32> for OffsetSet {
  fn from_iter<I: IntoIterator<Item = i32>>(iter: I) -> Self {
    let mut set = OffsetSet::new();
    set.extend(iter);
    set
  }
}

impl<'a> IntoIterator for &'a OffsetSet {
  type Item = &'a i32;
  type IntoIter = std::slice::Iter<'a, i32>;

  fn into_iter(self) -> Self::IntoIter {
    self.0.iter()
  }
}

impl IntoIterator for OffsetSet {
  type Item = i32;
  type IntoIter = smallvec::IntoIter<[i32; 3]>;

  fn into_iter(self) -> Self::IntoIter {
    self.0.into_iter()
  }
}
