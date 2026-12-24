//! Java hash codes and the iteration order of `java.util.HashMap` / `HashSet`.
//!
//! A few passes pick "the first" element of a Java hash map whose keys have value-based hash
//! codes; reproducing the Java iteration order keeps the output identical.

use crate::util::java_chars::JavaUnits;

/// `String.hashCode()` (over UTF-16 code units).
pub fn string_hash(s: &str) -> i32 {
  s.java_units().fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(i32::from(c)))
}

/// `Long.hashCode(v)`
pub fn long_hash(v: i64) -> i32 {
  (v ^ ((v as u64) >> 32) as i64) as i32
}

/// `Float.hashCode(v)` (`floatToIntBits`, NaN canonicalized).
pub fn float_hash(v: f32) -> i32 {
  if v.is_nan() {
    0x7fc0_0000
  } else {
    v.to_bits() as i32
  }
}

/// `Double.hashCode(v)` (`doubleToLongBits`, NaN canonicalized).
pub fn double_hash(v: f64) -> i32 {
  let bits = if v.is_nan() { 0x7ff8_0000_0000_0000u64 as i64 } else { v.to_bits() as i64 };
  long_hash(bits)
}

/// `HashMap.hash(key)`: spreads the higher bits downwards.
fn spread(h: i32) -> u32 {
  let h = h as u32;
  h ^ (h >> 16)
}

/// `HashMap.tableSizeFor(cap)`
fn table_size_for(cap: usize) -> usize {
  cap.max(1).checked_next_power_of_two().unwrap_or(1 << 30).min(1 << 30)
}

const TREEIFY_THRESHOLD: usize = 8;
const MIN_TREEIFY_CAPACITY: usize = 64;

/// Iteration order of a `java.util.HashMap` after inserting distinct keys with the given hash
/// codes in order. Returns the insertion indices in iteration order.
///
/// `initial_capacity` is the constructor argument (`None` for the default constructor).
/// Tree bins (more than 8 colliding keys in a table of at least 64 buckets) keep insertion
/// order, which is only an approximation of the Java red-black tree bins.
pub fn hash_map_iteration_order(hashes: &[i32], initial_capacity: Option<usize>) -> Vec<usize> {
  let mut table: Vec<Vec<usize>> = Vec::new();
  let mut threshold: usize = match initial_capacity {
    Some(c) => table_size_for(c),
    None => 0,
  };

  fn resize(table: &mut Vec<Vec<usize>>, threshold: &mut usize, hashes: &[i32]) {
    let old_cap = table.len();
    let old_thr = *threshold;
    let mut new_thr = 0usize;
    let new_cap;
    if old_cap > 0 {
      new_cap = old_cap.saturating_mul(2);
      if old_cap >= 16 {
        new_thr = old_thr.saturating_mul(2);
      }
    } else if old_thr > 0 {
      // initial capacity was placed in threshold
      new_cap = old_thr;
    } else {
      // zero initial threshold signifies using defaults
      new_cap = 16;
      new_thr = 12;
    }
    if new_thr == 0 {
      new_thr = (new_cap as f32 * 0.75) as usize;
    }
    *threshold = new_thr;

    let mut new_table: Vec<Vec<usize>> = vec![Vec::new(); new_cap];
    // splitting a bin preserves the relative order of its entries
    for bin in table.iter() {
      for &k in bin {
        let h = hashes.get(k).copied().unwrap_or(0);
        let idx = (spread(h) as usize) & (new_cap - 1);
        if let Some(b) = new_table.get_mut(idx) {
          b.push(k);
        }
      }
    }
    *table = new_table;
  }

  for (i, h) in hashes.iter().enumerate() {
    if table.is_empty() {
      resize(&mut table, &mut threshold, hashes);
    }
    let cap = table.len();
    let idx = (spread(*h) as usize) & (cap - 1);
    let bin_count = table.get(idx).map(|b| b.len()).unwrap_or(0);
    if let Some(b) = table.get_mut(idx) {
      b.push(i);
    }
    // putVal: `binCount >= TREEIFY_THRESHOLD - 1` with binCount = existing nodes - 1
    if bin_count >= TREEIFY_THRESHOLD && cap < MIN_TREEIFY_CAPACITY {
      // treeifyBin resizes small tables instead of creating a tree bin
      resize(&mut table, &mut threshold, hashes);
    }
    if i + 1 > threshold {
      resize(&mut table, &mut threshold, hashes);
    }
  }

  table.into_iter().flatten().collect()
}

/// Keys with a Java `hashCode()`.
pub trait JavaHash {
  fn java_hash(&self) -> i32;
}

impl JavaHash for i32 {
  /// `Integer.hashCode()`
  fn java_hash(&self) -> i32 {
    *self
  }
}

impl JavaHash for String {
  fn java_hash(&self) -> i32 {
    string_hash(self)
  }
}

impl JavaHash for crate::modules::decompiler::vars::var_version_pair::VarVersionPair {
  /// `VarVersionPair.hashCode()`
  fn java_hash(&self) -> i32 {
    self.var.wrapping_mul(31).wrapping_add(self.version)
  }
}

/// A map with Rust storage that iterates in the order a `java.util.HashMap` with the same
/// history of insertions and removals would.
///
/// Within one bucket Java keeps insertion order (also across resizes), so the iteration order
/// is the insertion order stably sorted by bucket index of the current table size.
#[derive(Debug, Clone)]
pub struct JavaHashMap<K: JavaHash + std::hash::Hash + Eq, V> {
  map: crate::util::IndexMap<K, V>,
  table_len: usize,
  threshold: usize,
}

impl<K: JavaHash + std::hash::Hash + Eq, V> Default for JavaHashMap<K, V> {
  fn default() -> Self {
    Self::new()
  }
}

impl<K: JavaHash + std::hash::Hash + Eq, V> JavaHashMap<K, V> {
  /// `new HashMap<>()`
  pub fn new() -> Self {
    JavaHashMap { map: crate::util::IndexMap::default(), table_len: 0, threshold: 0 }
  }

  /// `new HashMap<>(initialCapacity)`
  pub fn with_capacity(initial_capacity: usize) -> Self {
    JavaHashMap { map: crate::util::IndexMap::default(), table_len: 0, threshold: table_size_for(initial_capacity) }
  }

  /// Capacity used by the copy constructors `new HashSet<>(collection)` (`set`) or
  /// `new HashMap<>(map)` for `n` elements.
  pub fn for_copy_of(n: usize, set: bool) -> Self {
    if set {
      // HashSet(Collection c): new HashMap<>(Math.max((int) (c.size()/.75f) + 1, 16))
      let cap = (((n as f32) / 0.75f32) as usize + 1).max(16);
      Self::with_capacity(cap)
    } else {
      // HashMap(Map m) -> putMapEntries: threshold = tableSizeFor((int) (s / loadFactor + 1.0F))
      let ft = ((n as f32) / 0.75f32 + 1.0f32) as usize;
      let mut m = Self::new();
      if n > 0 {
        m.threshold = table_size_for(ft);
      }
      m
    }
  }

  fn bucket(&self, k: &K) -> usize {
    if self.table_len == 0 {
      0
    } else {
      (spread(k.java_hash()) as usize) & (self.table_len - 1)
    }
  }

  fn resize(&mut self) {
    let old_cap = self.table_len;
    let old_thr = self.threshold;
    let mut new_thr = 0usize;
    let new_cap;
    if old_cap > 0 {
      new_cap = old_cap.saturating_mul(2).min(1 << 30);
      if old_cap >= 16 {
        new_thr = old_thr.saturating_mul(2);
      }
    } else if old_thr > 0 {
      new_cap = old_thr;
    } else {
      new_cap = 16;
      new_thr = 12;
    }
    if new_thr == 0 {
      new_thr = (new_cap as f32 * 0.75) as usize;
    }
    self.threshold = new_thr;
    self.table_len = new_cap;
  }

  /// `put(key, value)`
  pub fn insert(&mut self, k: K, v: V) -> Option<V> {
    if let Some(slot) = self.map.get_mut(&k) {
      return Some(std::mem::replace(slot, v));
    }
    if self.table_len == 0 {
      self.resize();
    }
    let mut treeify_resize = false;
    if self.table_len < MIN_TREEIFY_CAPACITY {
      let idx = self.bucket(&k);
      let bin_count = self.map.keys().filter(|x| self.bucket(x) == idx).count();
      treeify_resize = bin_count >= TREEIFY_THRESHOLD;
    }
    self.map.insert(k, v);
    if treeify_resize {
      self.resize();
    }
    if self.map.len() > self.threshold {
      self.resize();
    }
    None
  }

  /// `remove(key)`
  pub fn remove(&mut self, k: &K) -> Option<V> {
    self.map.shift_remove(k)
  }

  pub fn get(&self, k: &K) -> Option<&V> {
    self.map.get(k)
  }

  pub fn get_mut(&mut self, k: &K) -> Option<&mut V> {
    self.map.get_mut(k)
  }

  pub fn contains_key(&self, k: &K) -> bool {
    self.map.contains_key(k)
  }

  pub fn len(&self) -> usize {
    self.map.len()
  }

  pub fn is_empty(&self) -> bool {
    self.map.is_empty()
  }

  /// `clear()` keeps the table size.
  pub fn clear(&mut self) {
    self.map.clear();
  }

  /// Entries in Java iteration order.
  pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
    let mut idx: Vec<(usize, usize)> = self.map.keys().enumerate().map(|(i, k)| (self.bucket(k), i)).collect();
    idx.sort_unstable();
    idx.into_iter().filter_map(move |(_, i)| self.map.get_index(i))
  }

  /// Keys in Java iteration order.
  pub fn keys(&self) -> impl Iterator<Item = &K> {
    self.iter().map(|(k, _)| k)
  }

  /// Values in Java iteration order.
  pub fn values(&self) -> impl Iterator<Item = &V> {
    self.iter().map(|(_, v)| v)
  }
}

/// A set iterating in `java.util.HashSet` order.
#[derive(Debug, Clone, Default)]
pub struct JavaHashSet<K: JavaHash + std::hash::Hash + Eq> {
  map: JavaHashMap<K, ()>,
}

impl<K: JavaHash + std::hash::Hash + Eq> JavaHashSet<K> {
  pub fn new() -> Self {
    JavaHashSet { map: JavaHashMap::new() }
  }

  /// `new HashSet<>(collection)` filled from `items` (in their iteration order).
  pub fn copy_of<I: IntoIterator<Item = K>>(items: I, n: usize) -> Self {
    let mut s = JavaHashSet { map: JavaHashMap::for_copy_of(n, true) };
    for k in items {
      s.insert(k);
    }
    s
  }

  pub fn insert(&mut self, k: K) -> bool {
    self.map.insert(k, ()).is_none()
  }

  pub fn remove(&mut self, k: &K) -> bool {
    self.map.remove(k).is_some()
  }

  pub fn contains(&self, k: &K) -> bool {
    self.map.contains_key(k)
  }

  pub fn len(&self) -> usize {
    self.map.len()
  }

  pub fn is_empty(&self) -> bool {
    self.map.is_empty()
  }

  pub fn iter(&self) -> impl Iterator<Item = &K> {
    self.map.keys()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn small_integers_iterate_in_bucket_order() {
    // Integer keys 17, 1, 33 in a default HashMap: buckets 1, 1, 1 -> insertion order
    assert_eq!(hash_map_iteration_order(&[17, 1, 33], None), vec![0, 1, 2]);
    // keys 20, 3 -> bucket 4 and 3
    assert_eq!(hash_map_iteration_order(&[20, 3], None), vec![1, 0]);
  }

  #[test]
  fn java_hash_map_orders_by_bucket() {
    let mut m: JavaHashMap<i32, ()> = JavaHashMap::new();
    for k in [20, 3, 17] {
      m.insert(k, ());
    }
    let keys: Vec<i32> = m.keys().copied().collect();
    assert_eq!(keys, vec![17, 3, 20]);
  }

  #[test]
  fn string_hash_matches_java() {
    assert_eq!(string_hash("I"), 73);
    assert_eq!(string_hash("hello"), 99162322);
  }
}
