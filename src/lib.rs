//! RustFlower is a Java and JVM language decompiler and search engine based on Vineflower.
//!
//! The crate mirrors the package layout of the original Java implementation:
//! * [`util`] - text buffers, helpers and small collections
//! * [`code`] - bytecode instructions and control flow graphs
//! * [`structs`] - class file structures (constant pool, attributes, members)
//! * [`modules`] - the actual decompilation passes
//! * [`fernflower`] - orchestration (Java package `main`): class processing, writing, console front-end
//!
//! Nothing in this crate is allowed to panic: every failure is reported through
//! [`error::Result`].

#![deny(clippy::unwrap_used)]
#![deny(clippy::expect_used)]
#![deny(clippy::panic)]
#![deny(clippy::todo)]
#![deny(clippy::unimplemented)]
#![deny(clippy::unreachable)]
#![deny(clippy::indexing_slicing)]
#![allow(clippy::too_many_arguments)]
#![allow(clippy::type_complexity)]
#![allow(clippy::collapsible_if)]
#![allow(clippy::collapsible_else_if)]
#![allow(clippy::needless_range_loop)]
#![allow(clippy::new_without_default)]
#![allow(clippy::len_zero)]
#![allow(clippy::comparison_chain)]
#![allow(clippy::module_inception)]
#![allow(clippy::nonminimal_bool)]
#![allow(clippy::bool_comparison)]

pub mod error;
pub mod util;
pub mod ir;
pub mod code;
pub mod structs;
pub mod modules;
pub mod fernflower;
pub mod api;
pub mod plugins;
#[cfg(feature = "search-bench-flat")]
#[doc(hidden)]
pub mod search;

pub use error::{DecompError, ErrorKind, Result};

/// Release builds report the pushed version tag. Local builds use the package version.
pub const VERSION: &str = match option_env!("RUSTFLOWER_RELEASE_VERSION") {
  Some(version) => version,
  None => env!("CARGO_PKG_VERSION"),
};
