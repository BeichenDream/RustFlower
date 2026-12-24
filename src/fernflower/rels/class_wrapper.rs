//! Port of `ClassWrapper` (data part; method decompilation lives in `class_wrapper_init`).

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::sync::Arc;

use crate::code::method_properties::MethodProperties;
use crate::ir::{ExprId, MethodId, NodeId};
use crate::structs::struct_class::StructClass;
use crate::util::interpreter_util::make_unique_key;
use crate::util::vbstyle::VBStyleCollection;

pub struct ClassWrapper {
  pub class_struct: Arc<StructClass>,
  pub node: NodeId,
  /// The top-level class whose arena holds the decompiled code of this wrapper (the class that
  /// was processed when the wrapper was created).
  pub arena_owner: Option<NodeId>,
  pub hidden_members: HashSet<String>,
  pub static_field_initializers: VBStyleCollection<ExprId, String>,
  pub dynamic_field_initializers: VBStyleCollection<ExprId, String>,
  pub methods: VBStyleCollection<MethodId, String>,
  pub method_properties: HashMap<String, MethodProperties>,
}

impl ClassWrapper {
  pub fn new(node: NodeId, class_struct: Arc<StructClass>) -> Self {
    ClassWrapper {
      class_struct,
      node,
      arena_owner: None,
      hidden_members: HashSet::new(),
      static_field_initializers: VBStyleCollection::new(),
      dynamic_field_initializers: VBStyleCollection::new(),
      methods: VBStyleCollection::new(),
      method_properties: HashMap::new(),
    }
  }

  /// `getMethodWrapper(name, descriptor)`
  pub fn get_method_wrapper(&self, name: &str, descriptor: &str) -> Option<MethodId> {
    self.methods.get_with_key(&make_unique_key(name, descriptor)).copied()
  }

  pub fn get_method_wrapper_by_key(&self, key: &str) -> Option<MethodId> {
    self.methods.get_with_key(&key.to_string()).copied()
  }

  pub fn get_method_properties(&self, name: &str, descriptor: &str) -> Option<&MethodProperties> {
    self.method_properties.get(&make_unique_key(name, descriptor))
  }
}
