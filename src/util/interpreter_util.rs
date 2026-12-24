//! Port of `InterpreterUtil`.

use foldhash::HashSet;
use std::hash::Hash;
use std::io::Read;

use crate::error::{DecompError, Result};

/// `name + ' ' + descriptor`
pub fn make_unique_key(name: &str, descriptor: &str) -> String {
  let mut s = String::with_capacity(name.len() + descriptor.len() + 1);
  s.push_str(name);
  s.push(' ');
  s.push_str(descriptor);
  s
}

/// `name + ' ' + descriptor1 + ' ' + descriptor2`
pub fn make_unique_key3(name: &str, descriptor1: &str, descriptor2: &str) -> String {
  format!("{} {} {}", name, descriptor1, descriptor2)
}

/// Set equality of two collections (ignoring order and duplicates, like the Java version).
pub fn equal_sets<T: Eq + Hash>(c1: &[T], c2: &[T]) -> bool {
  if c1.len() != c2.len() {
    return false;
  }
  let set: HashSet<&T> = c1.iter().collect();
  let other: HashSet<&T> = c2.iter().collect();
  set.iter().all(|e| other.contains(e))
}

/// Element-wise list equality.
pub fn equal_lists<T: PartialEq>(first: &[T], second: &[T]) -> bool {
  first == second
}

/// Reads exactly `length` bytes from the stream.
pub fn read_bytes<R: Read>(stream: &mut R, length: usize) -> Result<Vec<u8>> {
  let mut buf = vec![0u8; length];
  stream.read_exact(&mut buf).map_err(|_| DecompError::io("premature end of stream"))?;
  Ok(buf)
}

/// Reads a whole file.
pub fn get_bytes(path: &std::path::Path) -> Result<Vec<u8>> {
  std::fs::read(path).map_err(|e| DecompError::io(format!("{}: {}", path.display(), e)))
}

/// Copies a file.
pub fn copy_file(source: &std::path::Path, target: &std::path::Path) -> Result<()> {
  std::fs::copy(source, target).map_err(|e| DecompError::io(format!("{} -> {}: {}", source.display(), target.display(), e)))?;
  Ok(())
}
