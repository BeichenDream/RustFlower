//! The fields or methods of a class (the keyed `VBStyleCollection<StructMember, String>` of the
//! Java class): in class file order and found by name and descriptor, without key strings — the
//! lookup table holds positions and hashes the names and descriptors of the members themselves.

use std::hash::BuildHasher;
use std::sync::Arc;

use hashbrown::HashTable;

use crate::error::{DecompError, Result};

/// A field or method: its name and descriptor identify it in its class.
pub trait Member {
  fn name(&self) -> &str;
  fn descriptor(&self) -> &str;
}

#[derive(Debug)]
pub struct Members<T> {
  list: Vec<Arc<T>>,
  /// Positions in `list` by name and descriptor. Of members with the same name and descriptor the
  /// last one is found (like the map of the keyed collection).
  index: HashTable<u32>,
}

impl<T> Default for Members<T> {
  fn default() -> Self {
    Members { list: Vec::new(), index: HashTable::new() }
  }
}

fn hash(name: &str, descriptor: &str) -> u64 {
  foldhash::fast::FixedState::default().hash_one((name, descriptor))
}

fn is<T: Member>(member: Option<&Arc<T>>, name: &str, descriptor: &str) -> bool {
  member.is_some_and(|m| m.name() == name && m.descriptor() == descriptor)
}

impl<T: Member> Members<T> {
  pub fn with_capacity(capacity: usize) -> Self {
    Members { list: Vec::with_capacity(capacity), index: HashTable::with_capacity(capacity) }
  }

  /// Appends a member. Returns whether there already was one of the same name and descriptor
  /// (which the new one replaces in lookups).
  pub fn push(&mut self, member: Arc<T>) -> bool {
    let position = self.list.len() as u32;
    let h = hash(member.name(), member.descriptor());
    let list = &self.list;
    let duplicate = match self.index.find_mut(h, |&i| is(list.get(i as usize), member.name(), member.descriptor())) {
      Some(slot) => {
        *slot = position;
        true
      }
      None => {
        self.index.insert_unique(h, position, |&i| list.get(i as usize).map(|m| hash(m.name(), m.descriptor())).unwrap_or(0));
        false
      }
    };
    self.list.push(member);
    duplicate
  }

  pub fn len(&self) -> usize {
    self.list.len()
  }

  pub fn is_empty(&self) -> bool {
    self.list.is_empty()
  }

  pub fn iter(&self) -> std::slice::Iter<'_, Arc<T>> {
    self.list.iter()
  }

  pub fn get(&self, index: usize) -> Option<&Arc<T>> {
    self.list.get(index)
  }

  pub fn at(&self, index: usize) -> Result<&Arc<T>> {
    let len = self.list.len();
    self.list.get(index).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index, len)))
  }

  pub fn first(&self) -> Option<&Arc<T>> {
    self.list.first()
  }

  pub fn last(&self) -> Option<&Arc<T>> {
    self.list.last()
  }

  /// The position of the member with the given name and descriptor.
  pub fn position(&self, name: &str, descriptor: &str) -> Option<usize> {
    let list = &self.list;
    self.index.find(hash(name, descriptor), |&i| is(list.get(i as usize), name, descriptor)).map(|&i| i as usize)
  }

  /// The member with the given name and descriptor.
  pub fn find(&self, name: &str, descriptor: &str) -> Option<&Arc<T>> {
    self.position(name, descriptor).and_then(|i| self.list.get(i))
  }

  /// The position of the member with the given key (`InterpreterUtil.makeUniqueKey(name,
  /// descriptor)`; names may contain spaces, every split is tried).
  pub fn position_by_key(&self, key: &str) -> Option<usize> {
    key.match_indices(' ').find_map(|(i, _)| match (key.get(..i), key.get(i + 1..)) {
      (Some(name), Some(descriptor)) => self.position(name, descriptor),
      _ => None,
    })
  }

  /// `getWithKey(key)`
  pub fn get_with_key(&self, key: &str) -> Option<&Arc<T>> {
    self.position_by_key(key).and_then(|i| self.list.get(i))
  }

  /// `getIndexByKey(key)`
  pub fn index_of_key(&self, key: &str) -> Result<usize> {
    self.position_by_key(key).ok_or_else(|| DecompError::null("key not found in VBStyleCollection"))
  }
}

impl<'a, T> IntoIterator for &'a Members<T> {
  type Item = &'a Arc<T>;
  type IntoIter = std::slice::Iter<'a, Arc<T>>;

  fn into_iter(self) -> Self::IntoIter {
    self.list.iter()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  struct M(&'static str, &'static str, u32);

  impl Member for M {
    fn name(&self) -> &str {
      self.0
    }
    fn descriptor(&self) -> &str {
      self.1
    }
  }

  #[test]
  fn lookups() {
    let mut members = Members::with_capacity(1);
    assert!(!members.push(Arc::new(M("a", "()V", 0))));
    assert!(!members.push(Arc::new(M("a b", "I", 1))));
    assert!(!members.push(Arc::new(M("b", "()V", 2))));
    assert!(members.push(Arc::new(M("a", "()V", 3))));
    assert_eq!(members.len(), 4);
    assert_eq!(members.find("a", "()V").map(|m| m.2), Some(3));
    assert_eq!(members.get_with_key("a b I").map(|m| m.2), Some(1));
    assert_eq!(members.index_of_key("b ()V").ok(), Some(2));
    assert!(members.find("a", "I").is_none());
    assert!(members.index_of_key("c ()V").is_err());
  }
}
