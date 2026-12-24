//! Port of `CancelationManager`: lets front-ends cancel a running decompilation.

use std::sync::{Arc, RwLock};

use crate::error::{DecompError, Result};

/// Returns `true` when the decompilation should be canceled.
pub type CancelationChecker = Arc<dyn Fn() -> bool + Send + Sync>;

static CHECKER: RwLock<Option<CancelationChecker>> = RwLock::new(None);

/// `CancelationManager.setCancelationChecker(checker)`
pub fn set_cancelation_checker(checker: Option<CancelationChecker>) {
  if let Ok(mut c) = CHECKER.write() {
    *c = checker;
  }
}

thread_local! {
  /// Processing time limit of the method currently decompiled on this thread
  /// (`IFernflowerPreferences.MAX_PROCESSING_METHOD`).
  static DEADLINE: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

/// Sets (or clears) the processing deadline of the current thread.
pub fn set_deadline(deadline: Option<std::time::Instant>) {
  DEADLINE.with(|d| d.set(deadline));
}

/// `CancelationManager.checkCanceled()`: polled frequently by the decompiler. Also reports an
/// exceeded processing time limit as a timeout error.
pub fn check_canceled() -> Result<()> {
  let checker = CHECKER.read().ok().and_then(|c| c.clone());
  if let Some(f) = checker {
    if f() {
      return Err(DecompError::cancelled());
    }
  }
  if let Some(d) = DEADLINE.with(|d| d.get()) {
    if std::time::Instant::now() >= d {
      return Err(DecompError::timeout());
    }
  }
  Ok(())
}

/// `CancelationManager.cancel()`
pub fn cancel() -> Result<()> {
  Err(DecompError::cancelled())
}
