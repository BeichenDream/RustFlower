//! Port of `MethodWrapper`: a decompiled method and its processing state.

use foldhash::{HashSet, HashSetExt};
use std::sync::Arc;

use crate::util::IndexSet;

use crate::error::DecompError;
use crate::ir::{CounterId, StatId, VarProcId};
use crate::modules::decompiler::flow::direct_graph::DirectGraph;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::struct_class::{StructClass, StructMethod};

pub struct MethodWrapper {
  pub root: Option<StatId>,
  pub varproc: VarProcId,
  pub method_struct: Arc<StructMethod>,
  pub class_struct: Arc<StructClass>,
  pub counter: CounterId,
  pub set_outer_var_names: HashSet<String>,
  /// `setOuterVarNames.contains(null)`
  pub set_outer_var_names_null: bool,
  pub graph: Option<DirectGraph>,
  /// For constructors of nested classes: which parameters are synthetic (Some) or real (None).
  pub synth_parameters: Option<Vec<Option<VarVersionPair>>>,
  pub decompile_error: Option<DecompError>,
  pub comment_lines: Option<IndexSet<String>>,
  pub add_error_comment: bool,
  pub is_compact_record_constructor: bool,
}

impl MethodWrapper {
  pub fn new(
    root: Option<StatId>,
    varproc: VarProcId,
    method_struct: Arc<StructMethod>,
    class_struct: Arc<StructClass>,
    counter: CounterId,
  ) -> Self {
    MethodWrapper {
      root,
      varproc,
      method_struct,
      class_struct,
      counter,
      set_outer_var_names: HashSet::new(),
      set_outer_var_names_null: false,
      graph: None,
      synth_parameters: None,
      decompile_error: None,
      comment_lines: None,
      add_error_comment: false,
      is_compact_record_constructor: false,
    }
  }

  pub fn add_comment(&mut self, comment: &str) {
    self.comment_lines.get_or_insert_with(IndexSet::default).insert(comment.to_string());
  }
}

impl std::fmt::Display for MethodWrapper {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(f, "{{{}: {}}}", self.class_struct.qualified_name, self.method_struct.name)
  }
}
