//! Recursion depth guard.
//!
//! Recursive walks over the IR are bounded so that pathological input fails with an
//! error instead of overflowing the native stack (which would abort the process).

use std::cell::Cell;

use crate::error::{DecompError, Result};

/// Maximum nesting of guarded recursive calls.
pub const MAX_DEPTH: u32 = 8000;

thread_local! {
  static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// RAII token of one guarded recursion level.
pub struct DepthGuard(());

impl Drop for DepthGuard {
  fn drop(&mut self) {
    DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
  }
}

/// Enters one recursion level; fails when the maximum depth is exceeded.
pub fn guard() -> Result<DepthGuard> {
  DEPTH.with(|d| {
    let v = d.get().saturating_add(1);
    if v > MAX_DEPTH {
      Err(DecompError::stack_overflow())
    } else {
      d.set(v);
      Ok(DepthGuard(()))
    }
  })
}
