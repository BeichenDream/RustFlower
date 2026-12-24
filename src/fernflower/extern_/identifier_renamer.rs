//! Port of `IIdentifierRenamer`: decides which identifiers get renamed and proposes new names.

/// `IIdentifierRenamer.Type`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ElementType {
  Class,
  Field,
  Method,
}

/// `IIdentifierRenamer`
///
/// Renamers keep counters, so the methods take `&self` and implementations use interior mutability.
pub trait IdentifierRenamer: Send + Sync {
  /// `toBeRenamed(elementType, className, element, descriptor)`: for classes `class_name` is the simple
  /// name and `element`/`descriptor` are `None`.
  fn to_be_renamed(&self, element_type: ElementType, class_name: &str, element: Option<&str>, descriptor: Option<&str>) -> bool;

  /// `getNextClassName(fullName, shortName)`
  fn get_next_class_name(&self, full_name: &str, short_name: Option<&str>) -> String;

  /// `getNextFieldName(className, field, descriptor)`
  fn get_next_field_name(&self, class_name: &str, field: &str, descriptor: &str) -> String;

  /// `getNextMethodName(className, method, descriptor)`
  fn get_next_method_name(&self, class_name: &str, method: &str, descriptor: &str) -> String;
}
