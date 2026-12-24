//! Data plugins attach to classes and their members after loading (the plugin specific keys of
//! `StructMember.getAttributes().put(key, value)`), keyed by the name of the key.
//!
//! Clones share the data, like the Java attribute map of the one member object. The map is
//! created by the first datum put (only plugin languages put data: the classes and members of
//! all other code have none, and allocate nothing for it); a clone made before that has a map of
//! its own.

use std::any::Any;
use foldhash::HashMap;
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};

/// A value plugins attach.
pub type PluginValue = Arc<dyn Any + Send + Sync>;

type Map = Arc<RwLock<HashMap<String, PluginValue>>>;

/// The plugin data of a class, field or method.
#[derive(Default)]
pub struct PluginData {
  map: OnceLock<Map>,
}

impl Clone for PluginData {
  fn clone(&self) -> Self {
    let map = OnceLock::new();
    if let Some(m) = self.map.get() {
      let _ = map.set(m.clone());
    }
    PluginData { map }
  }
}

impl PluginData {
  /// `getAttribute(key)`
  pub fn get(&self, key: &str) -> Option<PluginValue> {
    self.map.get()?.read().ok().and_then(|m| m.get(key).cloned())
  }

  /// `getAttribute(key)` with the value type of the key.
  pub fn get_as<T: Any + Send + Sync>(&self, key: &str) -> Option<Arc<T>> {
    self.get(key).and_then(|v| v.downcast::<T>().ok())
  }

  /// `getAttributes().put(key, value)`
  pub fn put(&self, key: &str, value: PluginValue) {
    let map = self.map.get_or_init(Map::default);
    if let Ok(mut m) = map.write() {
      m.insert(key.to_string(), value);
    }
  }

  /// `hasAttribute(key)`
  pub fn contains(&self, key: &str) -> bool {
    match self.map.get() {
      Some(map) => map.read().map(|m| m.contains_key(key)).unwrap_or(false),
      None => false,
    }
  }
}

impl fmt::Debug for PluginData {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let keys: Vec<String> = match self.map.get() {
      Some(map) => map.read().map(|m| m.keys().cloned().collect()).unwrap_or_default(),
      None => Vec::new(),
    };
    f.debug_struct("PluginData").field("keys", &keys).finish()
  }
}
