//! Port of `VBStyleCollection`: an ordered list whose elements may additionally be
//! addressed by a key.

use foldhash::{HashMap, HashMapExt};
use std::hash::Hash;

use crate::error::{DecompError, Result};

#[derive(Debug, Clone)]
pub struct VBStyleCollection<E, K: Eq + Hash + Clone> {
  elements: Vec<E>,
  keys: Vec<Option<K>>,
  /// Positions by key; allocated with the first key (e.g. the children of most statements: none).
  map: Option<Box<HashMap<K, usize>>>,
}

impl<E, K: Eq + Hash + Clone> Default for VBStyleCollection<E, K> {
  fn default() -> Self {
    VBStyleCollection { elements: Vec::new(), keys: Vec::new(), map: None }
  }
}

impl<E: Clone, K: Eq + Hash + Clone> VBStyleCollection<E, K> {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn with_capacity(cap: usize) -> Self {
    let map = if cap > 0 { Some(Box::new(HashMap::with_capacity(cap))) } else { None };
    VBStyleCollection { elements: Vec::with_capacity(cap), keys: Vec::with_capacity(cap), map }
  }

  fn map_mut(&mut self) -> &mut HashMap<K, usize> {
    self.map.get_or_insert_with(Default::default)
  }

  fn position(&self, key: &K) -> Option<usize> {
    self.map.as_ref().and_then(|m| m.get(key).copied())
  }

  fn forget_key(&mut self, key: &K) {
    if let Some(m) = &mut self.map {
      m.remove(key);
    }
  }

  pub fn len(&self) -> usize {
    self.elements.len()
  }

  pub fn is_empty(&self) -> bool {
    self.elements.is_empty()
  }

  /// Adds an element without key.
  pub fn add(&mut self, element: E) {
    self.keys.push(None);
    self.elements.push(element);
  }

  pub fn add_all(&mut self, elements: impl IntoIterator<Item = E>) {
    for e in elements {
      self.add(e);
    }
  }

  pub fn add_all_with_key(&mut self, elements: Vec<E>, keys: Vec<K>) {
    let base = self.elements.len();
    for (offset, key) in keys.iter().enumerate() {
      self.map_mut().insert(key.clone(), base + offset);
    }
    self.elements.extend(elements);
    self.keys.extend(keys.into_iter().map(Some));
  }

  pub fn add_with_key(&mut self, element: E, key: K) {
    let position = self.elements.len();
    self.map_mut().insert(key.clone(), position);
    self.elements.push(element);
    self.keys.push(Some(key));
  }

  /// Replaces the element with the given key, or appends it. Returns the old element.
  pub fn put_with_key(&mut self, element: E, key: K) -> Option<E> {
    match self.position(&key) {
      None => {
        self.add_with_key(element, key);
        None
      }
      Some(index) => self.elements.get_mut(index).map(|slot| std::mem::replace(slot, element)),
    }
  }

  /// Inserts an element without key at the given index.
  pub fn insert(&mut self, index: usize, element: E) -> Result<()> {
    if index > self.elements.len() {
      return Err(DecompError::index(format!("insert index {} out of bounds for length {}", index, self.elements.len())));
    }
    self.add_to_list_index(index, 1);
    self.keys.insert(index, None);
    self.elements.insert(index, element);
    Ok(())
  }

  pub fn add_with_key_and_index(&mut self, index: usize, element: E, key: K) -> Result<()> {
    if index > self.elements.len() {
      return Err(DecompError::index(format!("insert index {} out of bounds for length {}", index, self.elements.len())));
    }
    self.add_to_list_index(index, 1);
    self.map_mut().insert(key.clone(), index);
    self.elements.insert(index, element);
    self.keys.insert(index, Some(key));
    Ok(())
  }

  pub fn remove_with_key(&mut self, key: &K) {
    let index = match self.position(key) {
      Some(i) => i,
      None => return,
    };
    if index >= self.elements.len() {
      return;
    }
    self.add_to_list_index(index + 1, -1);
    self.elements.remove(index);
    self.keys.remove(index);
    self.forget_key(key);
  }

  /// Removes the element at the given index.
  pub fn remove(&mut self, index: usize) -> Result<E> {
    if index >= self.elements.len() {
      return Err(DecompError::index(format!("remove index {} out of bounds for length {}", index, self.elements.len())));
    }
    self.add_to_list_index(index + 1, -1);
    if let Some(Some(k)) = self.keys.get(index) {
      let k = k.clone();
      self.forget_key(&k);
    }
    self.keys.remove(index);
    Ok(self.elements.remove(index))
  }

  pub fn get_with_key(&self, key: &K) -> Option<&E> {
    self.position(key).and_then(|i| self.elements.get(i))
  }

  pub fn get_with_key_mut(&mut self, key: &K) -> Option<&mut E> {
    match self.position(key) {
      Some(i) => self.elements.get_mut(i),
      None => None,
    }
  }

  pub fn get_index_by_key(&self, key: &K) -> Result<usize> {
    self.position(key).ok_or_else(|| DecompError::null("key not found in VBStyleCollection"))
  }

  pub fn contains_key(&self, key: &K) -> bool {
    self.position(key).is_some()
  }

  pub fn get(&self, index: usize) -> Option<&E> {
    self.elements.get(index)
  }

  pub fn get_mut(&mut self, index: usize) -> Option<&mut E> {
    self.elements.get_mut(index)
  }

  pub fn at(&self, index: usize) -> Result<&E> {
    let len = self.elements.len();
    self.elements.get(index).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index, len)))
  }

  /// `ArrayList.set` – replaces the element, keeps the key association.
  pub fn set(&mut self, index: usize, element: E) -> Result<E> {
    let len = self.elements.len();
    match self.elements.get_mut(index) {
      Some(slot) => Ok(std::mem::replace(slot, element)),
      None => Err(DecompError::index(format!("Index {} out of bounds for length {}", index, len))),
    }
  }

  pub fn first(&self) -> Option<&E> {
    self.elements.first()
  }

  pub fn last(&self) -> Option<&E> {
    self.elements.last()
  }

  pub fn get_last(&self) -> Result<&E> {
    self.elements.last().ok_or_else(|| DecompError::index("getLast on empty collection"))
  }

  pub fn get_key(&self, index: usize) -> Option<&K> {
    self.keys.get(index).and_then(|k| k.as_ref())
  }

  pub fn keys(&self) -> &[Option<K>] {
    &self.keys
  }

  pub fn clear(&mut self) {
    self.map = None;
    self.keys.clear();
    self.elements.clear();
  }

  pub fn iter(&self) -> std::slice::Iter<'_, E> {
    self.elements.iter()
  }

  pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, E> {
    self.elements.iter_mut()
  }

  pub fn as_slice(&self) -> &[E] {
    &self.elements
  }

  pub fn to_vec(&self) -> Vec<E> {
    self.elements.clone()
  }

  fn add_to_list_index(&mut self, index: usize, diff: i64) {
    let len = self.keys.len();
    let mut i = len;
    while i > index {
      i -= 1;
      if let (Some(Some(k)), Some(map)) = (self.keys.get(i), self.map.as_mut()) {
        let new_index = (i as i64 + diff).max(0) as usize;
        map.insert(k.clone(), new_index);
      }
    }
  }
}

impl<E: PartialEq + Clone, K: Eq + Hash + Clone> VBStyleCollection<E, K> {
  pub fn contains(&self, element: &E) -> bool {
    self.elements.contains(element)
  }

  pub fn index_of(&self, element: &E) -> Option<usize> {
    self.elements.iter().position(|e| e == element)
  }
}

impl<'a, E, K: Eq + Hash + Clone> IntoIterator for &'a VBStyleCollection<E, K> {
  type Item = &'a E;
  type IntoIter = std::slice::Iter<'a, E>;

  fn into_iter(self) -> Self::IntoIter {
    self.elements.iter()
  }
}
