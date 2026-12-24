//! Port of `net.fabricmc.fernflower.api` (javadoc provider).

use crate::structs::struct_class::{StructClass, StructField, StructMethod};

/// `IFabricJavadocProvider.PROPERTY_NAME`
pub const PROPERTY_NAME: &str = "fabric:javadoc";

/// `FabricJavadocStyle`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JavadocStyle {
  /// The traditional Javadoc style (default)
  Html,
  /// The Markdown Javadoc style introduced in Java 23
  Markdown,
}

/// `IFabricJavadocProvider`: optional javadoc for classes, methods and fields.
pub trait JavadocProvider: Send + Sync {
  fn get_class_doc(&self, struct_class: &StructClass) -> Option<String>;
  fn get_field_doc(&self, struct_class: &StructClass, struct_field: &StructField) -> Option<String>;
  fn get_method_doc(&self, struct_class: &StructClass, struct_method: &StructMethod) -> Option<String>;

  fn get_class_javadoc_style(&self, _struct_class: &StructClass) -> JavadocStyle {
    JavadocStyle::Html
  }

  fn get_field_javadoc_style(&self, struct_class: &StructClass, _struct_field: &StructField) -> JavadocStyle {
    self.get_class_javadoc_style(struct_class)
  }

  fn get_method_javadoc_style(&self, struct_class: &StructClass, _struct_method: &StructMethod) -> JavadocStyle {
    self.get_class_javadoc_style(struct_class)
  }
}
