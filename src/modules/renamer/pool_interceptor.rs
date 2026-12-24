//! Port of `PoolInterceptor`: old <-> new name mapping used while renaming identifiers.
//!
//! Constant pools keep a shared reference to the interceptor and observe names that are
//! added later (as in the Java implementation), hence the interior mutability.

use foldhash::HashMap;
use std::sync::RwLock;

#[derive(Debug, Default)]
pub struct PoolInterceptor {
  old_to_new: RwLock<HashMap<String, String>>,
  new_to_old: RwLock<HashMap<String, String>>,
}

impl PoolInterceptor {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn add_name(&self, old_name: &str, new_name: &str) {
    if let Ok(mut m) = self.old_to_new.write() {
      m.insert(old_name.to_string(), new_name.to_string());
    }
    if let Ok(mut m) = self.new_to_old.write() {
      m.insert(new_name.to_string(), old_name.to_string());
    }
  }

  pub fn get_name(&self, old_name: &str) -> Option<String> {
    self.old_to_new.read().ok().and_then(|m| m.get(old_name).cloned())
  }

  pub fn get_old_name(&self, new_name: &str) -> Option<String> {
    self.new_to_old.read().ok().and_then(|m| m.get(new_name).cloned())
  }
}
