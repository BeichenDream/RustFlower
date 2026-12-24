use std::path::{Path, PathBuf};

use dunce::simplified;
use serde::Serialize;
use walkdir::{DirEntry, WalkDir};
use crate::{DecompError, Result};

use super::input::{descriptor_only_war, is_application_classes};

#[derive(Serialize)]
pub(super) struct ScanError {
  pub(super) path: Option<PathBuf>,
  pub(super) error: String,
}

pub(super) fn is_jar(path: &Path) -> bool {
  path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("jar"))
}

#[cfg(feature = "search-mcp")]
pub(super) fn scan(
  root: &Path,
  exclude: Option<&Path>,
  cancelled: impl Fn() -> bool,
  visit: impl FnMut(PathBuf),
) -> Result<Vec<ScanError>> {
  scan_matching(root, exclude, cancelled, |entry| entry.file_type().is_file() && is_jar(entry.path()), visit)
}

pub(super) fn scan_search(root: &Path, cancelled: impl Fn() -> bool, visit: impl FnMut(PathBuf)) -> Result<Vec<ScanError>> {
  scan_matching(root, None, cancelled, |entry| {
    let path = entry.path();
    if entry.file_type().is_dir() {
      is_application_classes(path) || descriptor_only_war(path)
    } else {
      entry.file_type().is_file() && (is_jar(path) || path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("war")))
    }
  }, visit)
}

fn scan_matching(
  root: &Path, exclude: Option<&Path>, cancelled: impl Fn() -> bool, matches: impl Fn(&DirEntry) -> bool, mut visit: impl FnMut(PathBuf),
) -> Result<Vec<ScanError>> {
  let walker = WalkDir::new(root).sort_by_file_name().into_iter().filter_entry(|entry| entry.depth() == 0 || Some(entry.path()) != exclude);
  let mut errors = Vec::new();
  for entry in walker {
    if cancelled() {
      return Err(DecompError::cancelled());
    }
    match entry {
      Ok(entry) if matches(&entry) => visit(entry.into_path()),
      Ok(_) => {}
      Err(error) => errors.push(ScanError {
        path: error.path().map(|path| simplified(path).to_path_buf()),
        error: error.io_error().map_or_else(|| error.to_string(), ToString::to_string),
      }),
    }
  }
  Ok(errors)
}
