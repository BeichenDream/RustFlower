use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::jar_directory::ScanError;

#[derive(Default, Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Refresh {
  /// Check a single loaded input ID. Supply either `jar` or `path`, or omit both to check every known input.
  pub(super) jar: Option<usize>,
  /// Server-side path to an archive or directory. A directory rescan compares currently loaded inputs below it with the archives and class roots found on disk.
  pub(super) path: Option<PathBuf>,
}

#[derive(Default, Serialize)]
pub struct RefreshReport {
  pub(super) added: usize,
  pub(super) updated: usize,
  pub(super) removed: usize,
  pub(super) unchanged: usize,
  pub(super) failed: usize,
  pub(super) results: Vec<RefreshItem>,
  pub(super) scan_errors: Vec<ScanError>,
}

#[derive(Serialize)]
pub(super) struct RefreshItem {
  pub(super) jar: Option<usize>,
  pub(super) path: PathBuf,
  #[serde(flatten)]
  pub(super) outcome: RefreshOutcome,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum RefreshOutcome {
  Added,
  Updated,
  Removed,
  Unchanged,
  Failed { error: String },
}

impl RefreshReport {
  pub(super) fn record(&mut self, jar: Option<usize>, path: PathBuf, outcome: RefreshOutcome) {
    match &outcome {
      RefreshOutcome::Added => self.added += 1,
      RefreshOutcome::Updated => self.updated += 1,
      RefreshOutcome::Removed => self.removed += 1,
      RefreshOutcome::Unchanged => self.unchanged += 1,
      RefreshOutcome::Failed { .. } => self.failed += 1,
    }
    self.results.push(RefreshItem { jar, path, outcome });
  }
}
