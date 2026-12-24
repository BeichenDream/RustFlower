use rustflower::{DecompError, ErrorKind, Result};

#[test]
fn diagnostics_display_the_error_kind_and_processing_context() {
  let error = DecompError::illegal_argument("invalid JVM descriptor")
    .with_context("reading a method signature")
    .with_context("indexing a JAR");
  assert_eq!(error.summary().to_string(), "invalid argument: invalid JVM descriptor");
  assert_eq!(
    error.to_string(),
    "invalid argument: invalid JVM descriptor\n  while reading a method signature\n  while indexing a JAR"
  );
  assert_eq!(DecompError::timeout().to_string(), "decompilation timed out");
  assert_eq!(DecompError::cancelled().to_string(), "decompilation canceled");
  assert!(DecompError::cancelled().is_cancelled());
  assert_eq!(DecompError::stack_overflow().to_string(), "recursion limit exceeded");
}

#[test]
fn numeric_parse_errors_retain_the_rust_error_message() -> Result<()> {
  let Err(native_error) = "abc".parse::<i32>() else {
    return Err(DecompError::illegal_state("test input unexpectedly parsed as an integer"));
  };
  let expected = format!("invalid number: {native_error}");
  let error = DecompError::from(native_error);
  assert_eq!(error.kind, ErrorKind::NumberFormat);
  assert_eq!(error.to_string(), expected);
  Ok(())
}
