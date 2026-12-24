//! Port of `IntHelper`.

/// Adjusts the string representation of an int to make it easier to read in certain cases,
/// such as values used to mask components of an RGB color.
pub fn adjusted_int_representation(value: i32) -> String {
  match value as u32 {
    0xFF => "0xFF".to_string(),
    0xFF00 => "0xFF00".to_string(),
    0xFF0000 => "0xFF0000".to_string(),
    0xFF000000 => "0xFF000000".to_string(),
    _ => value.to_string(),
  }
}
