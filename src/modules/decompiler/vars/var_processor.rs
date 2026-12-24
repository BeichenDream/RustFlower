//! Port of `VarProcessor` (data / bookkeeping part) together with the state of
//! `VarVersionsProcessor` and `VarTypeProcessor` that other components query.

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::sync::Arc;

use crate::fernflower::collectors::var_names_collector::VarNamesCollector;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::attr::LocalVariable;
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::var_type::VarType;
use crate::structs::struct_class::StructMethod;

/// `VarTypeProcessor.FinalType`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FinalType {
  NonFinal,
  ExplicitFinal,
  Final,
}

/// Type information computed by `VarTypeProcessor`.
#[derive(Debug, Clone, Default)]
pub struct VarTypeInfo {
  pub lower_bounds: HashMap<VarVersionPair, VarType>,
  pub upper_bounds: HashMap<VarVersionPair, VarType>,
  pub map_final_vars: HashMap<VarVersionPair, FinalType>,
}

impl VarTypeInfo {
  pub fn set_var_type(&mut self, pair: VarVersionPair, t: VarType) {
    self.lower_bounds.insert(pair, t);
  }

  pub fn get_var_type(&self, pair: VarVersionPair) -> Option<VarType> {
    self.lower_bounds.get(&pair).cloned()
  }
}

/// State of `VarVersionsProcessor`.
#[derive(Debug, Clone, Default)]
pub struct VarVersionsInfo {
  pub map_original_var_indices: HashMap<i32, VarVersionPair>,
  pub type_processor: VarTypeInfo,
}

impl VarVersionsInfo {
  pub fn get_var_type(&self, pair: VarVersionPair) -> Option<VarType> {
    self.type_processor.get_var_type(pair)
  }

  pub fn set_var_type(&mut self, pair: VarVersionPair, t: VarType) {
    self.type_processor.set_var_type(pair, t);
  }

  pub fn get_var_final(&self, pair: VarVersionPair) -> FinalType {
    self.type_processor.map_final_vars.get(&pair).copied().unwrap_or(FinalType::Final)
  }

  pub fn set_var_final(&mut self, pair: VarVersionPair, f: FinalType) {
    self.type_processor.map_final_vars.insert(pair, f);
  }
}

#[derive(Debug, Clone)]
pub struct VarProcessor {
  pub var_names_collector: VarNamesCollector,
  pub method: Arc<StructMethod>,
  pub method_descriptor: MethodDescriptor,
  /// `mapVarNames` (a `null` name is a present key with a `None` value, as in Java)
  pub map_var_names: HashMap<VarVersionPair, Option<String>>,
  pub params: Vec<VarVersionPair>,
  pub map_var_lvts: HashMap<VarVersionPair, LocalVariable>,
  pub var_versions: Option<VarVersionsInfo>,
  pub this_vars: HashMap<VarVersionPair, String>,
  pub external_vars: HashSet<VarVersionPair>,
  pub clashing_names: HashMap<VarVersionPair, String>,
  pub inherited_names: HashMap<VarVersionPair, Option<String>>,
  pub synthetic_semaphores: HashSet<i32>,
  /// var -> (method key, var in method)
  pub var_sources: HashMap<VarVersionPair, (String, VarVersionPair)>,
  pub nested_processed: bool,
}

impl VarProcessor {
  pub fn new(mt: Arc<StructMethod>, md: MethodDescriptor) -> Self {
    VarProcessor {
      var_names_collector: VarNamesCollector::new(),
      method: mt,
      method_descriptor: md,
      map_var_names: HashMap::new(),
      params: Vec::new(),
      map_var_lvts: HashMap::new(),
      var_versions: None,
      this_vars: HashMap::new(),
      external_vars: HashSet::new(),
      clashing_names: HashMap::new(),
      inherited_names: HashMap::new(),
      synthetic_semaphores: HashSet::new(),
      var_sources: HashMap::new(),
      nested_processed: false,
    }
  }

  pub fn get_var_original_index(&self, index: i32) -> Option<i32> {
    self.var_versions.as_ref().and_then(|v| v.map_original_var_indices.get(&index)).map(|p| p.var)
  }

  pub fn get_var_type(&self, pair: VarVersionPair) -> Option<VarType> {
    self.var_versions.as_ref().and_then(|v| v.get_var_type(pair))
  }

  pub fn set_var_type(&mut self, pair: VarVersionPair, t: VarType) {
    if let Some(v) = &mut self.var_versions {
      v.set_var_type(pair, t);
    }
  }

  pub fn mark_param(&mut self, pair: VarVersionPair) {
    self.params.push(pair);
  }

  pub fn get_var_name(&self, pair: VarVersionPair) -> Option<&String> {
    self.map_var_names.get(&pair).and_then(|n| n.as_ref())
  }

  /// `getVarNames()`: all values, `None` for `null` names.
  pub fn get_var_names(&self) -> impl Iterator<Item = Option<&String>> {
    self.map_var_names.values().map(|n| n.as_ref())
  }

  pub fn get_clashing_name(&self, pair: VarVersionPair) -> Option<&String> {
    self.clashing_names.get(&pair)
  }

  pub fn set_clashing_name(&mut self, pair: VarVersionPair, name: &str) {
    self.clashing_names.insert(pair, name.to_string());
  }

  pub fn set_var_name(&mut self, pair: VarVersionPair, name: &str) {
    self.map_var_names.insert(pair, Some(name.to_string()));
  }

  /// `setVarName(pair, name)` with a nullable name.
  pub fn set_var_name_opt(&mut self, pair: VarVersionPair, name: Option<String>) {
    self.map_var_names.insert(pair, name);
  }

  pub fn set_var_source(&mut self, pair: VarVersionPair, method: &str, original: VarVersionPair) {
    self.var_sources.insert(pair, (method.to_string(), original));
  }

  pub fn set_inherited_name(&mut self, pair: VarVersionPair, name: &str) {
    self.set_inherited_name_opt(pair, Some(name.to_string()));
  }

  /// `setInheritedName(pair, name)` with a nullable name.
  pub fn set_inherited_name_opt(&mut self, pair: VarVersionPair, name: Option<String>) {
    self.set_var_name_opt(pair, name.clone());
    self.inherited_names.insert(pair, name);
  }

  pub fn get_var_final(&self, pair: VarVersionPair) -> FinalType {
    match &self.var_versions {
      None => FinalType::Final,
      Some(v) => v.get_var_final(pair),
    }
  }

  pub fn set_var_final(&mut self, pair: VarVersionPair, f: FinalType) {
    if let Some(v) = &mut self.var_versions {
      v.set_var_final(pair, f);
    }
  }

  pub fn get_var_source(&self, pair: VarVersionPair) -> Option<&(String, VarVersionPair)> {
    self.var_sources.get(&pair)
  }

  pub fn has_lvt(&self) -> bool {
    self.method.local_variable_attr().is_some()
  }

  pub fn get_candidates(&self, origindex: i32) -> Option<Vec<LocalVariable>> {
    let lvt = self.method.local_variable_attr()?;
    Some(lvt.matching_vars(origindex).cloned().collect())
  }

  pub fn set_var_lvt(&mut self, var: VarVersionPair, lvt: LocalVariable) {
    self.map_var_lvts.insert(var, lvt);
  }

  pub fn get_var_lvt(&self, var: VarVersionPair) -> Option<&LocalVariable> {
    self.map_var_lvts.get(&var)
  }
  /// Keys of `mapVarNames` in the iteration order of a Java `HashMap` copy of the map
  /// (keys with equal buckets are ordered by var / version).
  pub fn var_name_keys_java_order(&self) -> Vec<VarVersionPair> {
    use crate::util::java_hash::JavaHash;
    let mut keys: Vec<VarVersionPair> = self.map_var_names.keys().copied().collect();
    keys.sort_by(|a, b| a.var.cmp(&b.var).then(a.version.cmp(&b.version)));
    let hashes: Vec<i32> = keys.iter().map(|k| k.java_hash()).collect();
    // new HashMap<>(map): initial capacity for the size of the copied map
    let cap = ((keys.len() as f64 / 0.75) + 1.0) as usize;
    crate::util::java_hash::hash_map_iteration_order(&hashes, Some(cap)).into_iter().filter_map(|i| keys.get(i).copied()).collect()
  }

  /// `refreshVarNames(vc)`: renames vars so that no one has the same name as a field
  pub fn refresh_var_names(&mut self, vc: &mut VarNamesCollector) {
    for k in self.var_name_keys_java_order() {
      if let Some(n) = self.map_var_names.get(&k).cloned() {
        let free = vc.get_free_name_opt(n.as_deref());
        self.map_var_names.insert(k, free);
      }
    }
  }
}
