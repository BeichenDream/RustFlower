//! A generic signature that is shared between its readers and repaired in place.

use std::sync::{Arc, RwLock};

/// A generic signature of a class, field or method.
///
/// Java verifies signatures against the descriptors while writing (`verifyTypes` / `verifyType`)
/// and repairs mismatches in place, which every later reader of the shared descriptor observes.
/// Readers get a snapshot; clones share the same cell (like Java references).
///
/// Most members have no signature: they have no cell either (no allocation per member). A repair
/// only ever replaces an existing signature (the repaired descriptor is the member's own one), so
/// a member without a signature never needs a cell.
#[derive(Debug)]
pub struct SharedSignature<T> {
  cell: Option<Arc<RwLock<Option<Arc<T>>>>>,
}

impl<T> Clone for SharedSignature<T> {
  fn clone(&self) -> Self {
    SharedSignature { cell: self.cell.clone() }
  }
}

impl<T> SharedSignature<T> {
  pub fn new(value: Option<T>) -> Self {
    SharedSignature { cell: value.map(|v| Arc::new(RwLock::new(Some(Arc::new(v))))) }
  }

  /// The current signature.
  pub fn get(&self) -> Option<Arc<T>> {
    match self.cell.as_ref()?.read() {
      Ok(g) => g.clone(),
      Err(e) => e.into_inner().clone(),
    }
  }

  pub fn is_some(&self) -> bool {
    match &self.cell {
      None => false,
      Some(cell) => match cell.read() {
        Ok(g) => g.is_some(),
        Err(e) => e.into_inner().is_some(),
      },
    }
  }

  /// Replaces the signature (the in-place repair of `verifyTypes` / `verifyType`; only signatures
  /// that exist are repaired, see the type documentation).
  pub fn set(&self, value: Option<T>) {
    if let Some(cell) = &self.cell {
      let value = value.map(Arc::new);
      match cell.write() {
        Ok(mut g) => *g = value,
        Err(e) => *e.into_inner() = value,
      }
    }
  }
}
