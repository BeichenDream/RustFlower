//! Replacement of `SFormsFastMapDirect`: live variable versions per variable index.
//!
//! Keys are variable indices; negative keys are field accesses and keys at or above
//! `STACK_BASE` are stack variables. Iteration (`entry_list`) follows the Java segment
//! order: fields, then stack variables, then regular variables.

use smallvec::SmallVec;
use triomphe::ThinArc;

use crate::modules::decompiler::exps::STACK_BASE;

/// Set of versions of one variable (`FastSparseSet<Integer>`), iterated in ascending order like the
/// Java bit set. Almost every set holds one or two versions and the SSA construction copies whole
/// maps all the time (e.g. the live variables of every read): one or two versions are stored inline
/// and copied as they are, more are a shared sorted slice (copies share it, a change makes a new
/// one). The form is canonical (it follows from the number of versions), so equal sets are equal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct VersionSet(Repr);

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
enum Repr {
  #[default]
  Empty,
  One([i32; 1]),
  Two([i32; 2]),
  // Keep the length in the allocation so even inline sets don't pay for a fat pointer.
  Many(ThinArc<(), i32>),
}

/// The versions of a set while it is changed.
type Versions = SmallVec<[i32; 8]>;

impl Repr {
  /// The canonical form of sorted, distinct versions.
  fn of(versions: &[i32]) -> Repr {
    match versions {
      [] => Repr::Empty,
      [a] => Repr::One([*a]),
      [a, b] => Repr::Two([*a, *b]),
      _ => Repr::Many(ThinArc::from_header_and_slice((), versions)),
    }
  }

  fn as_slice(&self) -> &[i32] {
    match self {
      Repr::Empty => &[],
      Repr::One(v) => v,
      Repr::Two(v) => v,
      Repr::Many(v) => &v.slice,
    }
  }
}

impl VersionSet {
  pub fn new() -> Self {
    Self::default()
  }

  /// The set of one version.
  pub fn single(version: i32) -> Self {
    VersionSet(Repr::One([version]))
  }

  fn as_slice(&self) -> &[i32] {
    self.0.as_slice()
  }

  pub fn len(&self) -> usize {
    self.as_slice().len()
  }

  pub fn is_empty(&self) -> bool {
    self.as_slice().is_empty()
  }

  /// Adds a version, returns whether it was absent.
  pub fn insert(&mut self, version: i32) -> bool {
    // the sets of (almost) all variables: no copy through a buffer
    match self.0 {
      Repr::Empty => {
        self.0 = Repr::One([version]);
        return true;
      }
      Repr::One([v]) => {
        if v == version {
          return false;
        }
        self.0 = Repr::Two(if version < v { [version, v] } else { [v, version] });
        return true;
      }
      _ => {}
    }
    let versions = self.as_slice();
    match versions.binary_search(&version) {
      Ok(_) => false,
      Err(pos) => {
        let mut changed = Versions::with_capacity(versions.len() + 1);
        changed.extend_from_slice(versions.get(..pos).unwrap_or(&[]));
        changed.push(version);
        changed.extend_from_slice(versions.get(pos..).unwrap_or(&[]));
        self.0 = Repr::of(&changed);
        true
      }
    }
  }

  /// Removes a version, returns whether it was present.
  pub fn remove(&mut self, version: &i32) -> bool {
    let versions = self.as_slice();
    match versions.binary_search(version) {
      Ok(pos) => {
        let mut changed = Versions::with_capacity(versions.len());
        changed.extend_from_slice(versions.get(..pos).unwrap_or(&[]));
        changed.extend_from_slice(versions.get(pos + 1..).unwrap_or(&[]));
        self.0 = Repr::of(&changed);
        true
      }
      Err(_) => false,
    }
  }

  pub fn contains(&self, version: &i32) -> bool {
    self.as_slice().binary_search(version).is_ok()
  }

  /// The smallest version.
  pub fn first(&self) -> Option<&i32> {
    self.as_slice().first()
  }

  /// The largest version.
  pub fn last(&self) -> Option<&i32> {
    self.as_slice().last()
  }

  /// The versions in ascending order.
  pub fn iter(&self) -> std::slice::Iter<'_, i32> {
    self.as_slice().iter()
  }

  pub fn retain(&mut self, mut keep: impl FnMut(&i32) -> bool) {
    if let Repr::One([v]) = self.0 {
      if !keep(&v) {
        self.0 = Repr::Empty;
      }
      return;
    }
    let versions = self.as_slice();
    let kept: Versions = versions.iter().copied().filter(|v| keep(v)).collect();
    if kept.len() != versions.len() {
      self.0 = Repr::of(&kept);
    }
  }

  fn is_subset_of(&self, other: &Self) -> bool {
    match self.len().cmp(&other.len()) {
      std::cmp::Ordering::Equal => self == other,
      std::cmp::Ordering::Less => self.iter().all(|v| other.contains(v)),
      std::cmp::Ordering::Greater => false,
    }
  }

  /// Adds the versions of another set (both are sorted: merged in one pass).
  pub fn union_with(&mut self, other: &VersionSet) {
    if let Repr::One([v]) = other.0 {
      self.insert(v);
      return;
    }
    if other.is_subset_of(self) {
      return;
    }
    if self.len() < other.len() && self.is_subset_of(other) {
      *self = other.clone();
      return;
    }
    let (mut own, mut more) = (self.as_slice(), other.as_slice());
    let mut merged = Versions::with_capacity(own.len() + more.len());
    while let (Some((&a, left)), Some((&b, right))) = (own.split_first(), more.split_first()) {
      merged.push(a.min(b));
      if a <= b {
        own = left;
      }
      if b <= a {
        more = right;
      }
    }
    merged.extend_from_slice(own);
    merged.extend_from_slice(more);
    self.0 = Repr::of(&merged);
  }

  /// Adds all versions (one change of the set).
  fn add_all(&mut self, versions: impl IntoIterator<Item = i32>) {
    let mut changed: Versions = self.as_slice().iter().copied().collect();
    let before = changed.len();
    changed.extend(versions);
    if changed.len() == before {
      return;
    }
    changed.sort_unstable();
    changed.dedup();
    if changed.len() != before {
      self.0 = Repr::of(&changed);
    }
  }
}

impl Extend<i32> for VersionSet {
  fn extend<I: IntoIterator<Item = i32>>(&mut self, iter: I) {
    self.add_all(iter);
  }
}

impl<'a> Extend<&'a i32> for VersionSet {
  fn extend<I: IntoIterator<Item = &'a i32>>(&mut self, iter: I) {
    self.add_all(iter.into_iter().copied());
  }
}

impl FromIterator<i32> for VersionSet {
  fn from_iter<I: IntoIterator<Item = i32>>(iter: I) -> Self {
    let mut set = VersionSet::new();
    set.add_all(iter);
    set
  }
}

impl<'a> IntoIterator for &'a VersionSet {
  type Item = &'a i32;
  type IntoIter = std::slice::Iter<'a, i32>;

  fn into_iter(self) -> Self::IntoIter {
    self.as_slice().iter()
  }
}

/// The versions of a set, in ascending order.
pub struct IntoIter {
  set: VersionSet,
  next: usize,
}

impl Iterator for IntoIter {
  type Item = i32;

  fn next(&mut self) -> Option<i32> {
    let v = self.set.as_slice().get(self.next).copied();
    self.next += 1;
    v
  }
}

impl IntoIterator for VersionSet {
  type Item = i32;
  type IntoIter = IntoIter;

  fn into_iter(self) -> Self::IntoIter {
    IntoIter { set: self, next: 0 }
  }
}

/// The entries of a map, sorted by variable index. Shared copy-on-write; the reference count, the
/// capacity and the entries are one allocation.
type Entries = ecow::EcoVec<(i32, VersionSet)>;

/// Merges sorted entries into `merged`: the versions of a variable in both are united.
fn merge_entries(merged: &mut Entries, own: impl Iterator<Item = (i32, VersionSet)>, mut other: &[(i32, VersionSet)]) {
  for (key, mut versions) in own {
    while let Some((entry, rest)) = other.split_first() {
      if entry.0 > key {
        break;
      }
      other = rest;
      if entry.0 == key {
        versions.union_with(&entry.1);
        break;
      }
      merged.push(entry.clone());
    }
    merged.push((key, versions));
  }
  merged.extend_from_slice(other);
}

/// The map is shared copy-on-write: the SSA construction copies maps all the time (e.g. the live
/// variables of every read), while most copies are never changed. The entries are a sorted vector:
/// a copy is a single allocation, and an empty map allocates nothing.
#[derive(Debug, Clone, Default)]
pub struct VarMap {
  map: Entries,
}

impl PartialEq for VarMap {
  fn eq(&self, other: &Self) -> bool {
    self.same_entries(other) || self.entries() == other.entries()
  }
}

impl Eq for VarMap {}

impl VarMap {
  pub fn new() -> Self {
    Self::default()
  }

  pub(super) fn with_capacity(capacity: usize) -> Self {
    Self { map: Entries::with_capacity(capacity) }
  }

  fn entries(&self) -> &[(i32, VersionSet)] {
    self.map.as_slice()
  }

  /// Whether both maps share their entries (copies of each other that were not changed).
  fn same_entries(&self, other: &VarMap) -> bool {
    std::ptr::eq(self.map.as_ptr(), other.map.as_ptr()) && self.map.len() == other.map.len()
  }

  /// The entries for changing them in place (copied first if they are shared).
  fn entries_mut(&mut self) -> &mut [(i32, VersionSet)] {
    self.map.make_mut()
  }

  /// The entries if they are not shared (they can be changed in place).
  fn own_entries(&mut self) -> Option<&mut Entries> {
    if self.map.capacity() != 0 && self.map.is_unique() {
      Some(&mut self.map)
    } else {
      None
    }
  }

  /// Replaces shared entries by a copy made of the given parts of them (and `middle`): one
  /// allocation, no copy of the parts that are dropped.
  fn rebuild(&mut self, head: std::ops::Range<usize>, middle: Option<(i32, VersionSet)>, tail: std::ops::RangeFrom<usize>) {
    let old = self.entries();
    let head = old.get(head).unwrap_or(&[]);
    let tail = old.get(tail).unwrap_or(&[]);
    let mut new = Entries::with_capacity(head.len() + usize::from(middle.is_some()) + tail.len());
    new.extend_from_slice(head);
    if let Some(entry) = middle {
      new.push(entry);
    }
    new.extend_from_slice(tail);
    self.map = new;
  }

  fn find(&self, key: i32) -> Result<usize, usize> {
    self.entries().binary_search_by_key(&key, |(k, _)| *k)
  }

  pub fn len(&self) -> usize {
    self.entries().len()
  }

  pub fn is_empty(&self) -> bool {
    self.entries().is_empty()
  }

  pub fn put(&mut self, key: i32, value: VersionSet) {
    let position = self.find(key);
    self.put_at(position, key, value);
  }

  fn put_at(&mut self, position: Result<usize, usize>, key: i32, value: VersionSet) {
    if let Some(own) = self.own_entries() {
      match position {
        Ok(i) => {
          // not shared: no copy
          if let Some(slot) = own.make_mut().get_mut(i) {
            slot.1 = value;
          }
        }
        Err(i) => own.insert(i, (key, value)),
      }
      return;
    }
    match position {
      Ok(i) => self.rebuild(0..i, Some((key, value)), i + 1..),
      Err(i) => self.rebuild(0..i, Some((key, value)), i..),
    }
  }

  pub fn remove(&mut self, key: i32) {
    if let Ok(i) = self.find(key) {
      match self.own_entries() {
        Some(own) => {
          own.remove(i);
        }
        None => self.rebuild(0..i, None, i + 1..),
      }
    }
  }

  pub fn get(&self, key: i32) -> Option<&VersionSet> {
    match self.find(key) {
      Ok(i) => self.entries().get(i).map(|(_, v)| v),
      Err(_) => None,
    }
  }

  pub fn get_mut(&mut self, key: i32) -> Option<&mut VersionSet> {
    match self.find(key) {
      Ok(i) => self.entries_mut().get_mut(i).map(|(_, v)| v),
      Err(_) => None,
    }
  }

  pub fn contains_key(&self, key: i32) -> bool {
    self.find(key).is_ok()
  }

  /// `removeAllFields()`
  pub fn remove_all_fields(&mut self) {
    // fields have the negative keys: they come first
    let fields = self.entries().partition_point(|(k, _)| *k < 0);
    if fields > 0 {
      match self.own_entries() {
        Some(own) => {
          own.drain(..fields);
        }
        None => self.rebuild(0..0, None, fields..),
      }
    }
  }

  /// `removeAllStacks()`
  pub fn remove_all_stacks(&mut self) {
    // stack variables have the keys from STACK_BASE: they come last
    let others = self.entries().partition_point(|(k, _)| *k < STACK_BASE);
    let len = self.len();
    if others < len {
      match self.own_entries() {
        Some(own) => own.truncate(others),
        None => self.rebuild(0..others, None, len..),
      }
    }
  }

  /// State passed to an exception handler. Throwing clears the operand stack and invalidates
  /// field values, so only the regular variables are copied if the map needs filtering.
  pub(super) fn regular_vars_only(&self) -> Self {
    let entries = self.entries();
    let start = entries.partition_point(|(k, _)| *k < 0);
    let end = entries.partition_point(|(k, _)| *k < STACK_BASE);
    if start == 0 && end == entries.len() {
      return self.clone();
    }
    Self { map: Entries::from(entries.get(start..end).unwrap_or_default()) }
  }

  /// `complement(map)`: removes the versions of `other` from the own entries.
  pub fn complement(&mut self, other: &VarMap) {
    if other.is_empty() || self.is_empty() {
      return;
    }
    self.map.retain(|(k, own)| {
      if let Some(second) = other.get(*k) {
        own.retain(|v| !second.contains(v));
        !own.is_empty()
      } else {
        true
      }
    });
  }

  /// `intersection(map)`
  pub fn intersection(&mut self, other: &VarMap) {
    if self.is_empty() || self.same_entries(other) {
      return;
    }
    self.map.retain(|(k, own)| match other.get(*k) {
      Some(second) => {
        own.retain(|v| second.contains(v));
        !own.is_empty()
      }
      None => false,
    });
  }

  /// After inlining a variable, drop keys absent at the use site and remove
  /// the versions already live there. Compact the sorted entries in one pass.
  pub(in crate::modules::decompiler) fn remove_live_versions(&mut self, at_use: &VarMap) {
    if at_use.is_empty() || self.same_entries(at_use) {
      self.map = Entries::new();
      return;
    }
    self.map.retain(|(k, own)| {
      let Some(versions) = at_use.get(*k) else { return false };
      own.retain(|v| !versions.contains(v));
      !own.is_empty()
    });
  }

  /// `union(map)`
  pub fn union(&mut self, other: &VarMap) {
    if other.is_empty() || self.same_entries(other) {
      return;
    }
    if self.is_empty() {
      self.map = other.map.clone();
      return;
    }
    // Branches often carry the same variables. Keep an unchanged map shared and
    // merge changed versions in place, without allocating space for duplicate keys.
    if self.len() == other.len() && self.keys().eq(other.keys()) {
      let mut pairs = self.entries().iter().zip(other.entries());
      if let Some(first) = pairs.position(|((_, a), (_, b))| !b.is_subset_of(a)) {
        for ((_, a), (_, b)) in self.entries_mut().iter_mut().zip(other.entries()).skip(first) {
          a.union_with(b);
        }
      }
      return;
    }
    if other.len() < self.len() && other.entries().iter().all(|(k, b)| self.get(*k).is_some_and(|a| b.is_subset_of(a))) {
      return;
    }
    let mut merged = Entries::with_capacity(self.len() + other.len());
    // the own entries are moved if they are not shared (cloned one by one otherwise)
    merge_entries(&mut merged, std::mem::take(&mut self.map).into_iter(), other.entries());
    self.map = merged;
  }

  /// `setCurrentVar(var, version)`
  pub fn set_current_var(&mut self, var: i32, version: i32) {
    let set = VersionSet::single(version);
    let position = self.find(var);
    // unchanged maps stay shared
    if position.ok().and_then(|i| self.entries().get(i)).is_some_and(|(_, current)| *current == set) {
      return;
    }
    self.put_at(position, var, set);
  }

  /// `entryList()` in the Java segment order: fields (from -1 down), stack variables, regular
  /// variables.
  pub fn entry_list(&self) -> impl Iterator<Item = (i32, &VersionSet)> + '_ {
    let entries = self.entries();
    let fields = entries.partition_point(|(k, _)| *k < 0);
    let regular_end = entries.partition_point(|(k, _)| *k < STACK_BASE);
    let field_entries = entries.get(..fields).unwrap_or(&[]).iter().rev();
    let stack_entries = entries.get(regular_end..).unwrap_or(&[]).iter();
    let regular_entries = entries.get(fields..regular_end).unwrap_or(&[]).iter();
    field_entries.chain(stack_entries).chain(regular_entries).map(|(k, v)| (*k, v))
  }

  /// The variables of the map (in index order).
  pub fn keys(&self) -> impl Iterator<Item = i32> + '_ {
    self.entries().iter().map(|(k, _)| *k)
  }
}

#[cfg(test)]
mod tests {
  use super::{VarMap, STACK_BASE};

  #[test]
  fn union_keeps_shared_maps_until_versions_change() {
    let mut input = VarMap::new();
    input.put(-1, [1, 2, 3].into_iter().collect());
    input.set_current_var(0, 4);
    input.set_current_var(STACK_BASE, 2);
    let mut result = input.clone();
    let mut branch = input.clone();
    branch.set_current_var(-1, 1);
    result.union(&branch);
    assert!(result.same_entries(&input));

    branch.set_current_var(0, 6);
    branch.put(STACK_BASE, [1, 2, 3].into_iter().collect());
    result.union(&branch);
    assert_eq!(result.get(0), Some(&[4, 6].into_iter().collect()));
    assert_eq!(result.get(STACK_BASE), branch.get(STACK_BASE));
    assert_eq!(input.get(0), Some(&super::VersionSet::single(4)));
  }

  #[test]
  fn inlining_removes_absent_keys_and_only_the_versions_live_at_use() {
    let mut src = VarMap::new();
    src.set_current_var(-1, 1);
    src.put(0, [1, 2, 3].into_iter().collect());
    src.set_current_var(STACK_BASE, 7);
    let mut at_use = VarMap::new();
    at_use.set_current_var(0, 2);
    at_use.set_current_var(STACK_BASE, 7);
    let mut result = src.clone();
    result.remove_live_versions(&at_use);
    assert_eq!(result.len(), 1);
    assert_eq!(result.get(0), Some(&[1, 3].into_iter().collect()));
    assert_eq!(src.len(), 3);
    result.remove_live_versions(&result.clone());
    assert!(result.is_empty());
    src.remove_live_versions(&VarMap::new());
    assert!(src.is_empty());
  }

  #[test]
  fn exception_map_matches_separate_stack_and_field_removal() {
    let cases: [&[i32]; 6] = [&[], &[-1], &[STACK_BASE], &[0, STACK_BASE - 1], &[-2, STACK_BASE], &[-1, 0, STACK_BASE - 1, STACK_BASE]];
    for keys in cases {
      let mut source = VarMap::new();
      for (version, &key) in (1..).zip(keys) {
        source.set_current_var(key, version);
      }
      let mut expected = source.clone();
      expected.remove_all_stacks();
      expected.remove_all_fields();
      assert_eq!(source.regular_vars_only(), expected);
    }
  }
}
