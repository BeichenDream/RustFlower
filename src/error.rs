//! Error handling for the decompiler.
//!
//! Fallible decompiler operations return a [`Result`] carrying a [`DecompError`].

use std::fmt;

/// Classification of a decompiler error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
  /// General processing failure.
  Runtime,
  /// An unexpected state, usually malformed IR.
  IllegalState,
  /// An invalid argument.
  IllegalArgument,
  /// An invalid index or missing arena entry.
  IndexOutOfBounds,
  /// An invalid array index.
  ArrayIndexOutOfBounds,
  /// An expected value was absent.
  NullPointer,
  /// A value or IR node had an unexpected type.
  ClassCast,
  /// An I/O operation failed.
  Io,
  /// Decompilation was cancelled by the user.
  Cancelled,
  /// A method exceeded its time budget.
  Timeout,
  /// An unsupported operation.
  Unsupported,
  /// Validation failure (`ValidationHelper`).
  Validation,
  /// Recursion reached the depth limit.
  StackOverflow,
  /// A numeric value could not be parsed.
  NumberFormat,
  /// A plugin node reached code that only handles Java nodes.
  PluginImplementation,
}

impl ErrorKind {
  fn label(self) -> &'static str {
    match self {
      ErrorKind::Runtime => "decompilation error",
      ErrorKind::IllegalState => "invalid state",
      ErrorKind::IllegalArgument => "invalid argument",
      ErrorKind::IndexOutOfBounds => "index error",
      ErrorKind::ArrayIndexOutOfBounds => "array index error",
      ErrorKind::NullPointer => "missing value",
      ErrorKind::ClassCast => "unexpected type",
      ErrorKind::Io => "I/O error",
      ErrorKind::Cancelled => "decompilation canceled",
      ErrorKind::Timeout => "decompilation timed out",
      ErrorKind::Unsupported => "unsupported operation",
      ErrorKind::Validation => "validation failed",
      ErrorKind::StackOverflow => "recursion limit exceeded",
      ErrorKind::NumberFormat => "invalid number",
      ErrorKind::PluginImplementation => "plugin error",
    }
  }
}

/// The single error type used throughout the crate.
#[derive(Debug, Clone)]
pub struct DecompError {
  pub kind: ErrorKind,
  pub message: String,
  /// Additional context frames, innermost first.
  pub context: Vec<String>,
}

impl DecompError {
  pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
    DecompError { kind, message: message.into(), context: Vec::new() }
  }

  pub fn runtime(message: impl Into<String>) -> Self {
    Self::new(ErrorKind::Runtime, message)
  }

  pub fn illegal_state(message: impl Into<String>) -> Self {
    Self::new(ErrorKind::IllegalState, message)
  }

  pub fn illegal_argument(message: impl Into<String>) -> Self {
    Self::new(ErrorKind::IllegalArgument, message)
  }

  pub fn index(message: impl Into<String>) -> Self {
    Self::new(ErrorKind::IndexOutOfBounds, message)
  }

  /// Reports an invalid list index.
  pub fn list_index(index: i64, length: usize) -> Self {
    Self::index(format!("Index {} out of bounds for length {}", index, length))
  }

  /// Reports an invalid array index.
  pub fn array_index(index: i64, length: usize) -> Self {
    Self::new(ErrorKind::ArrayIndexOutOfBounds, format!("Index {} out of bounds for length {}", index, length))
  }

  pub fn null(message: impl Into<String>) -> Self {
    Self::new(ErrorKind::NullPointer, message)
  }

  pub fn class_cast(message: impl Into<String>) -> Self {
    Self::new(ErrorKind::ClassCast, message)
  }

  pub fn io(message: impl Into<String>) -> Self {
    Self::new(ErrorKind::Io, message)
  }

  pub fn cancelled() -> Self {
    Self::new(ErrorKind::Cancelled, "")
  }

  pub fn timeout() -> Self {
    Self::new(ErrorKind::Timeout, "")
  }

  pub fn validation(message: impl Into<String>) -> Self {
    Self::new(ErrorKind::Validation, message)
  }

  pub fn number_format(message: impl Into<String>) -> Self {
    Self::new(ErrorKind::NumberFormat, message)
  }

  pub fn plugin(message: impl Into<String>) -> Self {
    Self::new(ErrorKind::PluginImplementation, message)
  }

  pub fn unsupported(message: impl Into<String>) -> Self {
    Self::new(ErrorKind::Unsupported, message)
  }

  pub fn stack_overflow() -> Self {
    Self::new(ErrorKind::StackOverflow, "")
  }

  pub fn is_cancelled(&self) -> bool {
    self.kind == ErrorKind::Cancelled
  }

  /// Adds a context frame to the error.
  pub fn with_context(mut self, ctx: impl Into<String>) -> Self {
    self.context.push(ctx.into());
    self
  }

  /// Displays the error kind and message without its context frames.
  pub fn summary(&self) -> impl fmt::Display + '_ {
    struct Summary<'a>(&'a DecompError);

    impl fmt::Display for Summary<'_> {
      fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.kind.label())?;
        if !self.0.message.is_empty() {
          write!(f, ": {}", self.0.message)?;
        }
        Ok(())
      }
    }

    Summary(self)
  }
}

impl fmt::Display for DecompError {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{}", self.summary())?;
    for c in &self.context {
      write!(f, "\n  while {c}")?;
    }
    Ok(())
  }
}

impl std::error::Error for DecompError {}

impl From<std::io::Error> for DecompError {
  fn from(e: std::io::Error) -> Self {
    DecompError::io(e.to_string())
  }
}

impl From<std::fmt::Error> for DecompError {
  fn from(e: std::fmt::Error) -> Self {
    DecompError::runtime(e.to_string())
  }
}

impl From<std::num::ParseIntError> for DecompError {
  fn from(e: std::num::ParseIntError) -> Self {
    DecompError::number_format(e.to_string())
  }
}

impl<T> From<std::sync::PoisonError<T>> for DecompError {
  fn from(e: std::sync::PoisonError<T>) -> Self {
    DecompError::illegal_state(format!("lock poisoned: {}", e))
  }
}

impl From<std::cell::BorrowError> for DecompError {
  fn from(e: std::cell::BorrowError) -> Self {
    DecompError::illegal_state(format!("borrow conflict: {}", e))
  }
}

impl From<std::cell::BorrowMutError> for DecompError {
  fn from(e: std::cell::BorrowMutError) -> Self {
    DecompError::illegal_state(format!("borrow conflict: {}", e))
  }
}

/// Crate-wide result type.
pub type Result<T> = std::result::Result<T, DecompError>;

/// Builds a [`DecompError`] of kind `Runtime` from a format string.
#[macro_export]
macro_rules! err {
  ($($arg:tt)*) => { $crate::error::DecompError::runtime(format!($($arg)*)) };
}

/// Returns early with a `Runtime` [`DecompError`] built from a format string.
#[macro_export]
macro_rules! bail {
  ($($arg:tt)*) => { return Err($crate::err!($($arg)*)) };
}

/// Returns early with an `IllegalState` error.
#[macro_export]
macro_rules! bail_state {
  ($($arg:tt)*) => { return Err($crate::error::DecompError::illegal_state(format!($($arg)*))) };
}

/// Returns an error if the condition does not hold (replacement for `assert!`).
#[macro_export]
macro_rules! ensure {
  ($cond:expr, $($arg:tt)*) => {
    if !($cond) {
      return Err($crate::error::DecompError::validation(format!($($arg)*)));
    }
  };
}

/// Extension helpers converting `Option` into `Result`.
pub trait OptionExt<T> {
  /// Converts `None` into a `NullPointer` error with the given message.
  fn ok_or_npe(self, what: &str) -> Result<T>;
  /// Converts `None` into an error produced lazily.
  fn ok_or_else_err<F: FnOnce() -> DecompError>(self, f: F) -> Result<T>;
}

impl<T> OptionExt<T> for Option<T> {
  #[inline]
  fn ok_or_npe(self, what: &str) -> Result<T> {
    match self {
      Some(v) => Ok(v),
      None => Err(DecompError::null(what.to_string())),
    }
  }

  #[inline]
  fn ok_or_else_err<F: FnOnce() -> DecompError>(self, f: F) -> Result<T> {
    match self {
      Some(v) => Ok(v),
      None => Err(f()),
    }
  }
}

/// Safe vector helpers that report errors instead of panicking.
pub trait VecExt<T> {
  /// Fallible `Vec::remove` (`List.remove(index)`).
  fn remove_checked(&mut self, index: usize) -> Result<T>;
  /// Fallible `Vec::insert`.
  fn try_insert(&mut self, index: usize, value: T) -> Result<()>;
  /// Fallible element access.
  fn at(&self, index: usize) -> Result<&T>;
  /// Fallible mutable element access.
  fn at_mut(&mut self, index: usize) -> Result<&mut T>;
  /// Fallible element replacement, returns old value.
  fn try_set(&mut self, index: usize, value: T) -> Result<T>;
  /// Fallible `last()`.
  fn last_ok(&self) -> Result<&T>;
}

impl<T> VecExt<T> for Vec<T> {
  #[inline]
  fn remove_checked(&mut self, index: usize) -> Result<T> {
    if index < self.len() {
      Ok(self.remove(index))
    } else {
      Err(DecompError::list_index(index as i64, self.len()))
    }
  }

  #[inline]
  fn try_insert(&mut self, index: usize, value: T) -> Result<()> {
    if index <= self.len() {
      self.insert(index, value);
      Ok(())
    } else {
      // `ArrayList.add(index, element)`
      Err(DecompError::index(format!("Index: {}, Size: {}", index, self.len())))
    }
  }

  #[inline]
  fn at(&self, index: usize) -> Result<&T> {
    let len = self.len();
    self.get(index).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index, len)))
  }

  #[inline]
  fn at_mut(&mut self, index: usize) -> Result<&mut T> {
    let len = self.len();
    self.get_mut(index).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index, len)))
  }

  #[inline]
  fn try_set(&mut self, index: usize, value: T) -> Result<T> {
    let len = self.len();
    match self.get_mut(index) {
      Some(slot) => Ok(std::mem::replace(slot, value)),
      None => Err(DecompError::index(format!("Index {} out of bounds for length {}", index, len))),
    }
  }

  #[inline]
  fn last_ok(&self) -> Result<&T> {
    // `list.get(list.size() - 1)`
    self.last().ok_or_else(|| DecompError::list_index(-1, 0))
  }
}

/// Slice access helpers.
pub trait SliceExt<T> {
  fn at(&self, index: usize) -> Result<&T>;
  fn at_i(&self, index: i32) -> Result<&T>;
}

impl<T> SliceExt<T> for [T] {
  #[inline]
  fn at(&self, index: usize) -> Result<&T> {
    let len = self.len();
    self.get(index).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index, len)))
  }

  #[inline]
  fn at_i(&self, index: i32) -> Result<&T> {
    if index < 0 {
      return Err(DecompError::index(format!("Index {} out of bounds for length {}", index, self.len())));
    }
    self.at(index as usize)
  }
}
