//! Port of `MethodProperties`.

use std::sync::Arc;

use crate::structs::struct_class::{StructField, StructMethod};

#[derive(Debug, Clone)]
pub struct MethodProperties {
  pub mt: Arc<StructMethod>,
  pub is_synthetic_reference_lambda: bool,
  pub assert_field: Option<Arc<StructField>>,
}

impl MethodProperties {
  pub fn new(mt: Arc<StructMethod>) -> Self {
    MethodProperties { mt, is_synthetic_reference_lambda: false, assert_field: None }
  }
}
