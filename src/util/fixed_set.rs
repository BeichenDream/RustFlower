//! Sets over a fixed universe of elements, backed by [`fixedbitset::FixedBitSet`]
//! (replacement of `FastFixedSet` / `FastFixedSetFactory`).
//!
//! Membership operations on elements outside of the universe fail, like the Java
//! implementation (which throws a `NullPointerException` in that case).

use foldhash::{HashMap, HashMapExt};
use std::hash::Hash;
use std::rc::Rc;

use fixedbitset::FixedBitSet;

use crate::error::{DecompError, Result};

/// The universe of a family of [`FixedSet`]s (`FastFixedSetFactory`).
#[derive(Debug)]
pub struct Universe<T> {
  items: Vec<T>,
  index: HashMap<T, usize>,
}

impl<T: Copy + Eq + Hash> Universe<T> {
  /// Creates the universe; duplicated entries are ignored.
  pub fn new(entries: impl IntoIterator<Item = T>) -> Rc<Self> {
    let mut items = Vec::new();
    let mut index = HashMap::new();
    for e in entries {
      if let std::collections::hash_map::Entry::Vacant(v) = index.entry(e) {
        v.insert(items.len());
        items.push(e);
      }
    }
    Rc::new(Universe { items, index })
  }

  pub fn len(&self) -> usize {
    self.items.len()
  }

  pub fn is_empty(&self) -> bool {
    self.items.is_empty()
  }

  pub fn contains(&self, e: &T) -> bool {
    self.index.contains_key(e)
  }

  fn slot(&self, e: &T) -> Result<usize> {
    self.index.get(e).copied().ok_or_else(|| DecompError::null("element is not part of the fixed set universe"))
  }

  /// `createEmptySet()`
  pub fn empty_set(self: &Rc<Self>) -> FixedSet<T> {
    FixedSet { universe: Rc::clone(self), bits: FixedBitSet::with_capacity(self.items.len()) }
  }

  /// `createCopiedSet()`: a set containing the whole universe.
  pub fn full_set(self: &Rc<Self>) -> FixedSet<T> {
    let mut bits = FixedBitSet::with_capacity(self.items.len());
    bits.insert_range(..);
    FixedSet { universe: Rc::clone(self), bits }
  }
}

/// A set over a fixed [`Universe`] (`FastFixedSet`).
#[derive(Debug, Clone)]
pub struct FixedSet<T> {
  universe: Rc<Universe<T>>,
  bits: FixedBitSet,
}

impl<T: Copy + Eq + Hash> PartialEq for FixedSet<T> {
  fn eq(&self, other: &Self) -> bool {
    self.bits == other.bits
  }
}

impl<T: Copy + Eq + Hash> Eq for FixedSet<T> {}

impl<T: Copy + Eq + Hash> FixedSet<T> {
  pub fn add(&mut self, e: T) -> Result<()> {
    let s = self.universe.slot(&e)?;
    self.bits.insert(s);
    Ok(())
  }

  pub fn remove(&mut self, e: T) -> Result<()> {
    let s = self.universe.slot(&e)?;
    self.bits.set(s, false);
    Ok(())
  }

  pub fn contains(&self, e: T) -> Result<bool> {
    let s = self.universe.slot(&e)?;
    Ok(self.bits.contains(s))
  }

  /// `containsKey(e)`: whether the element is part of the universe.
  pub fn in_universe(&self, e: T) -> bool {
    self.universe.contains(&e)
  }

  /// `contains(set)` / `containsAll(set)`: superset check.
  pub fn is_superset(&self, other: &FixedSet<T>) -> bool {
    self.bits.is_superset(&other.bits)
  }

  /// `union(set)`
  pub fn union_with(&mut self, other: &FixedSet<T>) {
    self.bits.union_with(&other.bits);
  }

  /// `intersection(set)`
  pub fn intersect_with(&mut self, other: &FixedSet<T>) {
    self.bits.intersect_with(&other.bits);
  }

  /// `complement(set)`: removes all elements of `other`.
  pub fn difference_with(&mut self, other: &FixedSet<T>) {
    self.bits.difference_with(&other.bits);
  }

  pub fn is_empty(&self) -> bool {
    self.bits.is_clear()
  }

  pub fn len(&self) -> usize {
    self.bits.count_ones(..)
  }

  /// Elements in universe order.
  pub fn iter(&self) -> impl Iterator<Item = T> + '_ {
    self.bits.ones().filter_map(move |i| self.universe.items.get(i).copied())
  }

  pub fn to_vec(&self) -> Vec<T> {
    self.iter().collect()
  }
}
