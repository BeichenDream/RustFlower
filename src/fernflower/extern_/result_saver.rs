//! Port of `IResultSaver` and `IContextSource.IOutputSink`.

use crate::error::Result;

/// Receives the decompiled output.
pub trait ResultSaver: Send + Sync {
  fn save_folder(&self, path: &str) -> Result<()>;
  fn copy_file(&self, source: &str, path: &str, entry_name: &str) -> Result<()>;
  fn save_class_file(&self, path: &str, qualified_name: &str, entry_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()>;
  /// `manifest` holds the raw bytes of the source `META-INF/MANIFEST.MF`, if any.
  fn create_archive(&self, path: &str, archive_name: &str, manifest: Option<&[u8]>) -> Result<()>;
  fn save_dir_entry(&self, path: &str, archive_name: &str, entry_name: &str) -> Result<()>;
  fn copy_entry(&self, source: &str, path: &str, archive_name: &str, entry: &str) -> Result<()>;
  fn save_class_entry(
    &self,
    path: &str,
    archive_name: &str,
    qualified_name: &str,
    entry_name: &str,
    content: &str,
    mapping: Option<&[i32]>,
  ) -> Result<()>;
  fn close_archive(&self, path: &str, archive_name: &str) -> Result<()>;
  fn close(&self) -> Result<()> {
    Ok(())
  }
  /// Saves `data` as the file `entry_name` of the output, as it is (a resource of a part of a
  /// packaged application, see `PartSource`).
  fn save_entry(&self, _entry_name: &str, _data: &[u8]) -> Result<()> {
    Err(crate::error::DecompError::unsupported("the saver does not save entries"))
  }
  /// Whether this saver is the console decompiler itself (affects directory sinks).
  fn is_console_decompiler(&self) -> bool {
    false
  }

  /// Whether classes may be saved (`save_class_file`, `save_class_entry`) from several threads
  /// at once, in any order (e.g. as separate files).
  fn concurrent_class_saves(&self) -> bool {
    false
  }
}

/// `IResultSaver.getCodeLineData`: zip extra field payload holding a line mapping.
pub fn get_code_line_data(mappings: Option<&[i32]>) -> Option<Vec<u8>> {
  let mappings = mappings?;
  if mappings.is_empty() {
    return None;
  }
  let mut buf = Vec::with_capacity(5 + mappings.len() * 2);
  // Zip Extra entry header, described in http://www.info-zip.org/doc/appnote-19970311-iz.zip
  buf.extend_from_slice(&0x4646u16.to_le_bytes()); // FF - ForgeFlower
  buf.extend_from_slice(&((mappings.len() * 2 + 1) as u16).to_le_bytes()); // Mapping data + our version marker
  buf.push(1); // Version code, in case we want to change it in the future.
  for &line in mappings {
    buf.extend_from_slice(&(line as i16).to_le_bytes());
  }
  Some(buf)
}

/// A collector for output derived from a specific context source.
pub trait OutputSink: Send + Sync {
  fn begin(&mut self) -> Result<()>;
  fn accept_class(&mut self, qualified_name: &str, file_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()>;
  fn accept_directory(&mut self, directory: &str) -> Result<()>;
  fn accept_other(&mut self, path: &str) -> Result<()>;
  fn close(&mut self) -> Result<()>;

  /// Whether [`OutputSink::accept_class_shared`] may be called from several threads at once.
  fn concurrent_classes(&self) -> bool {
    false
  }

  /// `accept_class` for sinks that save their classes independently of each other (see
  /// [`OutputSink::concurrent_classes`]).
  fn accept_class_shared(&self, _qualified_name: &str, _file_name: &str, _content: &str, _mapping: Option<&[i32]>) -> Result<()> {
    Err(crate::error::DecompError::unsupported("the sink does not save classes concurrently"))
  }

  /// `accept_other` for sinks that save their entries independently of each other (see
  /// [`OutputSink::concurrent_classes`]).
  fn accept_other_shared(&self, _path: &str) -> Result<()> {
    Err(crate::error::DecompError::unsupported("the sink does not copy entries concurrently"))
  }
}
