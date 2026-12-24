//! An insertion ordered set ([`IndexSet`]) that is one pointer and allocates nothing while it is
//! empty: the label edges and continue sets of most statements stay empty.

use std::hash::Hash;

use super::IndexSet;

#[derive(Debug, Clone)]
pub struct LazyIndexSet<T>(Option<Box<IndexSet<T>>>);

impl<T> Default for LazyIndexSet<T> {
  fn default() -> Self {
    LazyIndexSet(None)
  }
}

/// The iterator of a set (`&IndexSet` behind the optional box).
pub type Iter<'a, T> = std::iter::FlatMap<std::option::Iter<'a, Box<IndexSet<T>>>, &'a IndexSet<T>, fn(&'a Box<IndexSet<T>>) -> &'a IndexSet<T>>;

#[allow(clippy::borrowed_box)]
fn unbox<T>(set: &Box<IndexSet<T>>) -> &IndexSet<T> {
  set
}

impl<T: Hash + Eq> LazyIndexSet<T> {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn len(&self) -> usize {
    self.0.as_ref().map(|s| s.len()).unwrap_or(0)
  }

  pub fn is_empty(&self) -> bool {
    self.len() == 0
  }

  pub fn contains(&self, value: &T) -> bool {
    self.0.as_ref().is_some_and(|s| s.contains(value))
  }

  /// Adds a value (at the end), returns whether it was absent.
  pub fn insert(&mut self, value: T) -> bool {
    self.0.get_or_insert_with(Default::default).insert(value)
  }

  /// Removes a value keeping the order of the others, returns whether it was present.
  pub fn shift_remove(&mut self, value: &T) -> bool {
    match &mut self.0 {
      Some(set) => {
        let removed = set.shift_remove(value);
        if set.is_empty() {
          self.0 = None;
        }
        removed
      }
      None => false,
    }
  }

  pub fn clear(&mut self) {
    self.0 = None;
  }

  pub fn iter<'a>(&'a self) -> Iter<'a, T> {
    let unboxed: fn(&'a Box<IndexSet<T>>) -> &'a IndexSet<T> = unbox;
    self.0.iter().flat_map(unboxed)
  }
}

impl<T: Hash + Eq> From<IndexSet<T>> for LazyIndexSet<T> {
  fn from(set: IndexSet<T>) -> Self {
    if set.is_empty() {
      LazyIndexSet(None)
    } else {
      LazyIndexSet(Some(Box::new(set)))
    }
  }
}

impl<T: Hash + Eq> FromIterator<T> for LazyIndexSet<T> {
  fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
    LazyIndexSet::from(iter.into_iter().collect::<IndexSet<T>>())
  }
}

impl<'a, T: Hash + Eq> IntoIterator for &'a LazyIndexSet<T> {
  type Item = &'a T;
  type IntoIter = Iter<'a, T>;

  fn into_iter(self) -> Self::IntoIter {
    self.iter()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn ordered() {
    let mut s: LazyIndexSet<u32> = LazyIndexSet::new();
    assert!(s.is_empty());
    assert!(s.insert(3));
    assert!(s.insert(1));
    assert!(!s.insert(3));
    assert!(s.insert(2));
    assert!(s.shift_remove(&1));
    assert_eq!(s.iter().copied().collect::<Vec<_>>(), vec![3, 2]);
    assert!(s.contains(&2));
    s.clear();
    assert_eq!(s.len(), 0);
    let c: LazyIndexSet<u32> = [5, 4, 5].into_iter().collect();
    assert_eq!((&c).into_iter().copied().collect::<Vec<_>>(), vec![5, 4]);
  }
}
