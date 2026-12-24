use std::num::NonZeroUsize;
use std::path::Path;

use fixedbitset::FixedBitSet;
use serde::Deserialize;
use crate::DecompError;

use super::flat::FlatCollection;
use super::model::{normalize_owner, Result};

#[derive(Default, Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "search-cli", derive(clap::Args))]
#[serde(default, deny_unknown_fields)]
pub struct Scope {
  /// Restrict returned locations to this loaded input ID from `list_jars`. Hierarchy-based resolution still uses all loaded inputs.
  #[cfg_attr(feature = "search-cli", arg(long))]
  pub(super) jar: Option<usize>,
  /// Match the case-sensitive package of the result's containing class and its subpackages. Use dotted or slash-separated names.
  /// For a reference or outgoing call, this filter applies to the caller or containing class.
  #[cfg_attr(feature = "search-cli", arg(long))]
  pub(super) package: Option<String>,
  /// Return application locations only. This layout-based filter excludes nested JAR entries, libraries under `WEB-INF/lib`,
  /// `WEB-INF/lib-provided` or `BOOT-INF/lib`, and Spring Boot launcher classes. Standalone JARs outside these layouts remain eligible.
  #[cfg_attr(feature = "search-cli", arg(long))]
  pub(super) app_only: bool,
  /// Positive maximum number of rows in `results`. Omit to return all rows after `offset`. `hits` is the total after filters.
  #[cfg_attr(feature = "search-cli", arg(long))]
  pub(super) limit: Option<NonZeroUsize>,
  /// Zero-based offset in the filtered results. Reuse the previous page's `next_offset` and keep the query, filters and inputs unchanged.
  #[cfg_attr(feature = "search-cli", arg(long, default_value_t = 0))]
  pub(super) offset: usize,
}

impl Scope {
  pub(super) fn has_filters(&self) -> bool {
    self.jar.is_some() || self.package.is_some() || self.app_only
  }

  pub(super) fn normalize(mut self) -> Self {
    self.package = self.package.map(normalize_owner);
    self
  }

  pub(super) fn includes(&self, jar: usize, path: &Path, entry: &str, owner: Option<&str>) -> bool {
    self.jar.is_none_or(|id| id == jar)
      && (!self.app_only || (self.includes_path(path) && application_entry(entry)))
      && self.package.as_deref().is_none_or(|package| {
        let package = package.trim_matches('/');
        package.is_empty() || owner.and_then(|name| name.rsplit_once('/')).is_some_and(|(name, _)| {
          name == package || name.strip_prefix(package).is_some_and(|tail| tail.starts_with('/'))
        })
      })
  }

  pub(super) fn includes_path(&self, path: &Path) -> bool {
    !self.app_only || !path.ancestors().any(|directory| {
      directory.file_name().is_some_and(|name| name.eq_ignore_ascii_case("lib") || name.eq_ignore_ascii_case("lib-provided"))
        && directory.parent().and_then(Path::file_name).is_some_and(|name| name.eq_ignore_ascii_case("WEB-INF") || name.eq_ignore_ascii_case("BOOT-INF"))
    })
  }

  pub(super) fn page<T>(&self, results: Vec<T>) -> (usize, Option<usize>, Vec<T>) {
    self.pager().finish(results)
  }

  pub(super) fn pager(&self) -> ArchivePager<'_> {
    ArchivePager { scope: self, before: 0, after: 0 }
  }

  pub(super) fn location_filter(&self) -> LocationFilter {
    let package = self.package.as_deref().unwrap_or_default().trim_matches('/');
    let prefix = if package.is_empty() { String::new() } else { format!("{package}/") };
    LocationFilter { prefix, app_only: self.app_only, classes: FixedBitSet::new() }
  }
}

pub(super) fn application_entry(entry: &str) -> bool {
  !entry.contains(".jar!/") && !entry.starts_with("org/springframework/boot/loader/")
}

/// Compute membership once per containing class, reusing the same bits across JARs.
pub(super) struct LocationFilter {
  prefix: String,
  app_only: bool,
  classes: FixedBitSet,
}

impl LocationFilter {
  pub(super) fn select(&mut self, index: &FlatCollection) -> crate::Result<Option<&FixedBitSet>> {
    if self.prefix.is_empty() && !self.app_only {
      return Ok(None);
    }
    index.catalog()?.select_classes(&self.prefix, self.app_only.then_some(application_entry), &mut self.classes);
    Ok(Some(&self.classes))
  }
}

/// JARs are visited in result order. Entire JARs outside a requested page need only
/// contribute their posting counts. Inside a crossing JAR only the requested slice needs sorting.
pub(super) struct ArchivePager<'a> {
  scope: &'a Scope,
  before: usize,
  after: usize,
}

impl ArchivePager<'_> {
  pub(super) fn skip(&mut self, collected: usize, count: impl FnOnce() -> Result<usize>) -> Result<bool> {
    let position = self.before + collected;
    if position < self.scope.offset {
      let count = count()?;
      if count <= self.scope.offset - position {
        self.before += count;
        return Ok(true);
      }
    } else if self.scope.limit.is_some_and(|limit| position - self.scope.offset >= limit.get()) {
      self.after += count()?;
      return Ok(true);
    }
    Ok(false)
  }

  pub(super) fn sort_archive<T: Ord>(&self, results: &mut [T], start: usize) -> Result<()> {
    let invalid = || DecompError::index("invalid search page range");
    let rows = results.get_mut(start..).ok_or_else(invalid)?;
    let position = self.before + start;
    let lo = self.scope.offset.saturating_sub(position).min(rows.len());
    let hi = self.scope.limit.map_or(rows.len(), |limit| {
      self.scope.offset.saturating_add(limit.get()).saturating_sub(position).min(rows.len())
    });
    if lo >= hi {
      return Ok(());
    }
    if hi < rows.len() {
      rows.select_nth_unstable(hi);
    }
    let rows = rows.get_mut(..hi).ok_or_else(invalid)?;
    if lo != 0 {
      rows.select_nth_unstable(lo);
    }
    rows.get_mut(lo..).ok_or_else(invalid)?.sort_unstable();
    Ok(())
  }

  pub(super) fn finish<T>(self, mut results: Vec<T>) -> (usize, Option<usize>, Vec<T>) {
    let total = self.before + results.len() + self.after;
    let start = self.scope.offset.min(total);
    let end = self.scope.limit.map_or(total, |limit| start.saturating_add(limit.get()).min(total));
    results.truncate(end - self.before);
    results.drain(..start - self.before);
    (total, (end < total).then_some(end), results)
  }
}
