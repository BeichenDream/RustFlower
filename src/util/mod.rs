//! General purpose helpers (port of `org.jetbrains.java.decompiler.util`).

pub mod interpreter_util;
pub mod text_util;
pub mod text_buffer;
pub mod gap_text;
pub mod token;
pub mod vbstyle;
pub mod list_stack;
pub mod java_fmt;
pub mod start_end_pair;
pub mod int_helper;
pub mod java_chars;
pub mod data_input;
pub mod depth;
pub mod fixed_set;
pub mod java_hash;
pub mod java_manifest;
pub mod jrt_finder;
pub mod runtime_pack;

pub use start_end_pair::StartEndPair;
pub use text_buffer::TextBuffer;
pub use vbstyle::VBStyleCollection;

pub mod lazy_index_set;
pub mod offset_set;
pub use offset_set::OffsetSet;

/// Union of `other` into `target` (equivalent of `BitSet.or`).
pub fn offsets_or(target: &mut OffsetSet, other: &OffsetSet) {
  target.extend(other.iter().copied());
}

/// `IndexMap` with the fast hasher of the hash maps (the iteration order of an `IndexMap` is the
/// insertion order, whatever the hasher).
pub type IndexMap<K, V> = indexmap::IndexMap<K, V, foldhash::fast::RandomState>;

/// `IndexSet` with the fast hasher of the hash sets (see [`IndexMap`]).
pub type IndexSet<T> = indexmap::IndexSet<T, foldhash::fast::RandomState>;
