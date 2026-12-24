use std::io::{self, BufRead, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dunce::simplified;
use foldhash::HashMap;
use indexmap::IndexMap;
use rayon::prelude::*;
use rayon::ThreadPoolBuilder;
use memchr::memmem::Finder;
use serde::{Deserialize, Serialize};
use crate::DecompError;

use super::call_chain::{self, CallChains, FindCallChains};
use super::class_source::{decompile_unit, get_class, method_bytecode, normalize_class_lookup, ArchiveSource, ArchiveStamp, DecompiledClass};
use super::flat::{catalog::ClassFilter, FlatCollection};
use super::hierarchy::{ClassInfo, Hierarchy, MethodInfo};
use super::inspection::{CallsFrom, ClassDetails, FindTypeUses, InspectClass, InspectMethod, OutgoingCall, ResolvedCall, TypeUse};
use super::input::check_cancelled;
use super::jar_directory::{self, ScanError};
use super::model::{normalize_owner, Hit, Query, Result};
use super::refresh::{Refresh, RefreshOutcome, RefreshReport};
use super::routes::{match_url, ListRoutes, MatchUrl, RouteHit, RouteWarning, UrlMatches};
use super::scope::{ArchivePager, Scope};
use super::workspace::{ListWorkspaces, Workspace, WorkspaceInfo, WorkspaceName, WorkspaceOpen};

type Archives = IndexMap<usize, Arc<ArchiveSource>>;
type PreparedArchive = std::result::Result<Arc<ArchiveSource>, String>;
type IndexSlot = Mutex<Option<Arc<FlatCollection>>>;

fn index_workers(jobs: Option<NonZeroUsize>) -> usize {
  let available = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
  jobs.map_or(available, NonZeroUsize::get).min(available)
}

#[derive(Default)]
struct PendingIndexes(Mutex<HashMap<Arc<str>, Arc<IndexSlot>>>);

impl PendingIndexes {
  fn slot(&self, digest: &Arc<str>) -> crate::Result<Arc<IndexSlot>> {
    let mut indexes = self.0.lock()?;
    if let Some(slot) = indexes.get(digest) {
      return Ok(slot.clone());
    }
    let slot = Arc::new(IndexSlot::default());
    indexes.insert(digest.clone(), slot.clone());
    Ok(slot)
  }
}

pub(super) enum PreparedAdd {
  Archive(Arc<ArchiveSource>),
  Directory { report: DirectoryAddReport, inputs: Vec<(PathBuf, PreparedArchive)> },
}

pub struct Session {
  archives: Arc<Archives>,
  next_jar: usize,
  hierarchy: Option<Hierarchy>,
  unavailable: IndexMap<usize, PathBuf>,
  workspace: Option<Workspace>,
}

impl Session {
  #[cfg(feature = "search-cli")]
  pub(super) fn jar_ids(&self) -> impl Iterator<Item = usize> + '_ {
    self.archives.keys().copied()
  }

  #[cfg(feature = "search-cli")]
  pub(super) fn class_candidates<'a>(
    &'a self, jar: Option<usize>, prefix: &'a str, entries: bool,
  ) -> Result<impl Iterator<Item = &'a str> + 'a> {
    let catalogs = self
      .archives
      .iter()
      .filter(move |(id, _)| jar.is_none_or(|jar| jar == **id))
      .map(|(_, archive)| archive.index.catalog())
      .collect::<crate::Result<Vec<_>>>()?;
    Ok(catalogs.into_iter().flat_map(move |catalog| catalog.candidates(prefix, entries)))
  }

  fn new() -> Self {
    Self {
      archives: Arc::default(),
      next_jar: 0,
      hierarchy: None,
      unavailable: IndexMap::new(),
      workspace: None,
    }
  }

  pub fn open(jars: &[PathBuf]) -> Result<Self> {
    Self::open_workspace(jars, None)
  }

  pub(super) fn open_workspace(jars: &[PathBuf], name: Option<&str>) -> Result<Self> {
    let mut session = Self::new();
    if let Some(name) = name {
      session.select_workspace(name, WorkspaceOpen::OpenOrCreate, || false)?;
    }
    session.persist_additions(|session, added| {
      for jar in jars {
        let archive = Self::prepare_file(&session.archives, jar, 1, None, &|| false)?;
        session.register_archive(archive, added)?;
      }
      Ok(())
    })?;
    Ok(session)
  }

  pub(super) fn workspace_name(&self) -> Option<&str> {
    self.workspace.as_ref().map(|workspace| workspace.name.as_str())
  }

  #[cfg(feature = "search-mcp")]
  pub(super) fn archive_snapshot(&self) -> Arc<Archives> {
    self.archives.clone()
  }

  fn select_workspace(&mut self, name: &str, mode: WorkspaceOpen, cancelled: impl Fn() -> bool + Sync) -> Result<Reply<'_>> {
    let name = Workspace::name(name)?;
    if self.workspace_name() == Some(name) {
      if mode == WorkspaceOpen::Create {
        return Err(Workspace::already_exists(name).into());
      }
    } else {
      let selected = Self::load_workspace(name, mode, cancelled)?;
      *self = selected;
    }
    let name = self.workspace_name().ok_or_else(|| DecompError::illegal_state("missing selected workspace"))?;
    Ok(Reply::WorkspaceSelected { name, loaded: self.archives.len(), unavailable: self.unavailable.len() })
  }

  fn load_workspace(name: &str, mode: WorkspaceOpen, cancelled: impl Fn() -> bool + Sync) -> Result<Self> {
    let (mut workspace, next_jar, paths) = Workspace::open(name, mode)?;
    // Keep the old session usable if opening, indexing or saving the new workspace fails.
    let mut selected = Self { next_jar, ..Self::new() };
    let inputs = Self::prepare_archive_batch(paths.into_iter().collect(), index_workers(None), &cancelled,
      |(_, path), workers, pending| Self::prepare_path(&selected.archives, path.clone(), workers, Some(pending), &cancelled))?;
    let archives = Arc::make_mut(&mut selected.archives);
    for ((jar, path), result) in inputs {
      match result {
        Ok(source) => { archives.insert(jar, source); }
        Err(error) => {
          let _ = writeln!(io::stderr().lock(), "warning: could not restore JAR [{jar}] {}: {error}", simplified(&path).display());
          selected.unavailable.insert(jar, path);
        }
      }
    }
    check_cancelled(&cancelled)?;
    workspace.mark_opened()?;
    selected.save_workspace(&workspace, None)?;
    selected.workspace = Some(workspace);
    Ok(selected)
  }

  fn prepare_archive(
    path: PathBuf, stamp: ArchiveStamp, previous: Option<&Arc<ArchiveSource>>, workers: usize, cancelled: &(impl Fn() -> bool + Sync),
  ) -> Result<(Arc<ArchiveSource>, bool)> {
    let sha256 = Self::hash_archive(&path, &stamp, cancelled)?;
    let result = Self::source_with_hash(path, stamp, sha256, previous, |path| Self::build_index(path, workers, cancelled))?;
    result.0.index.warm_catalog()?;
    Ok(result)
  }

  fn source_with_hash(
    path: PathBuf, stamp: ArchiveStamp, sha256: Option<Arc<str>>, previous: Option<&Arc<ArchiveSource>>,
    load: impl FnOnce(&Path) -> Result<Arc<FlatCollection>>,
  ) -> Result<(Arc<ArchiveSource>, bool)> {
    if let Some(previous) = previous.filter(|archive| archive.matches_content(&stamp, sha256.as_deref())) {
      if previous.matches_stamp(&stamp) {
        return Ok((previous.clone(), false));
      }
      // Reopen archive readers for the new file, while keeping the identical mapped index.
      let source = ArchiveSource::new(path, previous.index.clone(), stamp, sha256)?;
      return Ok((Arc::new(source), false));
    }
    // Build first so an unreadable replacement cannot evict the existing index.
    let index = load(&path)?;
    let source = ArchiveSource::new(path, index, stamp, sha256)?;
    Ok((Arc::new(source), true))
  }

  fn hash_archive(path: &Path, stamp: &ArchiveStamp, cancelled: &impl Fn() -> bool) -> crate::Result<Option<Arc<str>>> {
    check_cancelled(cancelled)?;
    let sha256 = stamp.sha256(path)?;
    check_cancelled(cancelled)?;
    Ok(sha256)
  }

  fn build_index(path: &Path, workers: usize, cancelled: &(impl Fn() -> bool + Sync)) -> Result<Arc<FlatCollection>> {
    Ok(Arc::new(FlatCollection::build_input(path, workers, cancelled)?))
  }

  fn prepare_file(
    archives: &Archives, path: &Path, workers: usize, pending: Option<&PendingIndexes>, cancelled: &(impl Fn() -> bool + Sync),
  ) -> Result<Arc<ArchiveSource>> {
    check_cancelled(cancelled)?;
    let path = path.canonicalize().map_err(|error| DecompError::io(format!("{}: {error}", simplified(path).display())))?;
    Self::prepare_path(archives, path, workers, pending, cancelled)
  }

  fn prepare_path(
    archives: &Archives, path: PathBuf, workers: usize, pending: Option<&PendingIndexes>, cancelled: &(impl Fn() -> bool + Sync),
  ) -> Result<Arc<ArchiveSource>> {
    check_cancelled(cancelled)?;
    let previous = archives.values().find(|archive| archive.path == path);
    let stamp = ArchiveStamp::read(&path)?;
    let sha256 = Self::hash_archive(&path, &stamp, cancelled)?;
    let known = sha256.as_ref().and_then(|hash| archives.values().find(|archive| archive.sha256.as_ref() == Some(hash)));
    let slot = pending.zip(sha256.as_ref()).map(|(pending, hash)| pending.slot(hash)).transpose()?;
    // Different digests build independently. A failed input leaves its slot available to another copy.
    let mut cached = slot.as_deref().map(Mutex::lock).transpose().map_err(DecompError::from)?;
    check_cancelled(cancelled)?;
    let (source, _) = Self::source_with_hash(path, stamp, sha256, previous, |path| {
      if let Some(index) = cached.as_deref().and_then(Option::as_ref).or_else(|| known.map(|archive| &archive.index)) {
        return Ok(index.clone());
      }
      Self::build_index(path, workers, cancelled)
    })?;
    if pending.is_none() {
      source.index.warm_catalog()?;
    }
    if let Some(index) = cached.as_deref_mut().filter(|index| index.is_none()) {
      *index = Some(source.index.clone());
    }
    Ok(source)
  }

  fn register_archive(&mut self, source: Arc<ArchiveSource>, added: &mut Vec<usize>) -> Result<AddedJar> {
    let path = &source.path;
    // Preserve the canonical path for archive identity and file access.
    let shown = simplified(path).to_path_buf();
    if let Some((&jar, archive)) = self.archives.iter().find(|(_, archive)| &archive.path == path) {
      let changed = !archive.same_content_as(&source);
      let reply = AddedJar { jar, path: shown, changed, sha256: source.sha256.clone() };
      // A canonical path can occur more than once in one scan. Keep the index already
      // registered earlier in this batch when a result describes the same snapshot.
      if changed || Arc::ptr_eq(&archive.index, &source.index) {
        Arc::make_mut(&mut self.archives).insert(jar, source);
      }
      if changed {
        self.hierarchy = None;
      }
      return Ok(reply);
    }

    let jar = self.unavailable.iter().find_map(|(&jar, old)| (old == path).then_some(jar)).unwrap_or(self.next_jar);
    let next_jar = if jar == self.next_jar {
      jar.checked_add(1).ok_or_else(|| DecompError::illegal_state("JAR IDs exhausted"))?
    } else {
      self.next_jar
    };
    let sha256 = source.sha256.clone();
    Arc::make_mut(&mut self.archives).insert(jar, source);
    self.next_jar = next_jar;
    self.hierarchy = None;
    if self.workspace.is_some() {
      added.push(jar);
    }
    Ok(AddedJar { jar, path: shown, changed: true, sha256 })
  }

  fn save_workspace(&self, workspace: &Workspace, removed: Option<usize>) -> Result<()> {
    let active = self.archives.iter().map(|(&jar, archive)| (jar, archive.path.as_path()));
    let unavailable = self.unavailable.iter().filter(|(jar, _)| !self.archives.contains_key(*jar)).map(|(&jar, path)| (jar, path.as_path()));
    workspace.save(self.next_jar, active.chain(unavailable).filter(|(jar, _)| Some(*jar) != removed))
  }

  fn persist_additions<T>(&mut self, load: impl FnOnce(&mut Self, &mut Vec<usize>) -> Result<T>) -> Result<T> {
    let next_jar = self.next_jar;
    let mut added = Vec::new();
    let result = load(self, &mut added);
    if let Some(workspace) = &self.workspace {
      if !added.is_empty() {
        if let Err(error) = self.save_workspace(workspace, None) {
          for jar in added {
            Arc::make_mut(&mut self.archives).shift_remove(&jar);
          }
          self.next_jar = next_jar;
          return Err(error);
        }
        // A previously unavailable JAR keeps its place on the classpath.
        if added.into_iter().any(|jar| self.unavailable.contains_key(&jar)) {
          self.unavailable.retain(|jar, _| !self.archives.contains_key(jar));
          Arc::make_mut(&mut self.archives).sort_unstable_keys();
        }
      }
    }
    result
  }

  pub(super) fn prepare_addition(
    archives: &Archives, AddJar { path, jobs }: AddJar, cancelled: &(impl Fn() -> bool + Sync),
  ) -> Result<PreparedAdd> {
    let workers = index_workers(jobs);
    if !path.is_dir() {
      return Self::prepare_file(archives, &path, workers, None, cancelled).map(PreparedAdd::Archive);
    }

    let path = path.canonicalize().map_err(|error| DecompError::io(format!("{}: {error}", simplified(&path).display())))?;
    let mut report = DirectoryAddReport { path: simplified(&path).to_path_buf(), ..DirectoryAddReport::default() };
    let mut paths = Vec::new();
    report.scan_errors = jar_directory::scan_search(&path, cancelled, |path| paths.push(path))?;
    let inputs = Self::prepare_archive_batch(paths, workers, cancelled,
      |path, workers, pending| Self::prepare_file(archives, path, workers, Some(pending), cancelled))?;
    Ok(PreparedAdd::Directory { report, inputs })
  }

  fn prepare_archive_batch<T: Send>(
    inputs: Vec<T>, workers: usize, cancelled: &(impl Fn() -> bool + Sync),
    prepare: impl Fn(&T, usize, &PendingIndexes) -> Result<Arc<ArchiveSource>> + Sync,
  ) -> Result<Vec<(T, PreparedArchive)>> {
    let archive_workers = if inputs.len() == 1 { workers } else { 1 };
    let pending = PendingIndexes::default();
    let prepare = |input: T| {
      let result = prepare(&input, archive_workers, &pending).map_err(|error| error.to_string());
      (input, result)
    };
    // Finish all builders before faulting catalog pages in. Search can use the warmed
    // catalogs as soon as this batch is registered.
    let warm = |(_, result): &mut (T, PreparedArchive)| -> crate::Result<()> {
      check_cancelled(cancelled)?;
      if let Ok(source) = result {
        if let Err(error) = source.index.warm_catalog() {
          *result = Err(error.to_string());
        }
      }
      Ok(())
    };
    if workers > 1 && inputs.len() > 1 {
      let pool = ThreadPoolBuilder::new().num_threads(workers.min(inputs.len()))
        .thread_name(|id| format!("rustflower-index-{id}")).build()?;
      pool.install(|| -> crate::Result<_> {
        // Indexed collection preserves the caller's input order.
        let mut inputs: Vec<_> = inputs.into_par_iter().map(prepare).collect();
        inputs.par_iter_mut().try_for_each(warm)?;
        Ok(inputs)
      }).map_err(Into::into)
    } else {
      let mut inputs: Vec<_> = inputs.into_iter().map(prepare).collect();
      inputs.iter_mut().try_for_each(warm)?;
      Ok(inputs)
    }
  }

  pub(super) fn apply_addition(&mut self, pending: PreparedAdd, cancelled: &impl Fn() -> bool) -> Result<Reply<'static>> {
    check_cancelled(cancelled)?;
    self.persist_additions(|session, added| match pending {
      PreparedAdd::Archive(source) => session.register_archive(source, added).map(Reply::Added),
      PreparedAdd::Directory { mut report, inputs } => {
        // Keep IDs, classpath priority and the report in the original scan order.
        for (path, result) in inputs {
          report.record(&path, result.and_then(|source| session.register_archive(source, added).map_err(|error| error.to_string())));
        }
        Ok(Reply::AddedDirectory(report))
      }
    })
  }

  fn remove(&mut self, jar: usize) -> Result<Reply<'static>> {
    let path = self.archives.get(&jar).map(|archive| &archive.path).or_else(|| self.unavailable.get(&jar))
      .ok_or_else(|| DecompError::illegal_argument(format!("unknown JAR ID: {jar}")))?;
    let path = simplified(path).to_path_buf();
    if let Some(workspace) = &self.workspace {
      self.save_workspace(workspace, Some(jar))?;
    }
    self.unavailable.shift_remove(&jar);
    if Arc::make_mut(&mut self.archives).shift_remove(&jar).is_some() {
      self.hierarchy = None;
    }
    Ok(Reply::Removed {
      jar,
      path,
    })
  }

  fn refresh(&mut self, request: Refresh, cancelled: impl Fn() -> bool + Sync) -> Result<Reply<'static>> {
    if request.jar.is_some() && request.path.is_some() {
      return Err(DecompError::illegal_argument("specify a JAR ID or a path to refresh").into());
    }
    if let Some(jar) = request.jar {
      if !self.archives.contains_key(&jar) && !self.unavailable.contains_key(&jar) {
        return Err(DecompError::illegal_argument(format!("unknown JAR ID: {jar}")).into());
      }
    }
    let root = request.path.map(|path| path.canonicalize()).transpose()?;
    let mut candidates = IndexMap::new();
    let current = self.archives.iter().map(|(&id, archive)| (id, &archive.path))
      .chain(self.unavailable.iter().map(|(&id, path)| (id, path)));
    for (id, path) in current {
      if request.jar.is_none_or(|jar| id == jar) && root.as_ref().is_none_or(|root| path.starts_with(root)) {
        candidates.insert(path.clone(), Some(id));
      }
    }

    let mut report = RefreshReport::default();
    if let Some(root) = root {
      if root.is_dir() {
        report.scan_errors = jar_directory::scan_search(&root, &cancelled, |path| {
          match path.canonicalize() {
            Ok(path) => { candidates.entry(path).or_insert(None); }
            Err(error) => report.record(None, simplified(&path).to_path_buf(), RefreshOutcome::Failed { error: error.to_string() }),
          }
        })?;
      } else {
        candidates.entry(root).or_insert(None);
      }
    }

    let mut changed = IndexMap::new();
    let mut removed = indexmap::IndexSet::new();
    let mut rebuild_hierarchy = false;
    let mut next = self.next_jar;
    for (path, id) in candidates {
      if cancelled() {
        return Err(DecompError::cancelled().into());
      }
      let shown = simplified(&path).to_path_buf();
      match std::fs::metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
          if let Some(jar) = id {
            removed.insert(jar);
            report.record(id, shown, RefreshOutcome::Removed);
          }
          continue;
        }
        Err(error) => {
          report.record(id, shown, RefreshOutcome::Failed { error: error.to_string() });
          continue;
        }
        Ok(_) => {}
      }
      let stamp = match ArchiveStamp::read(&path) {
        Ok(stamp) => stamp,
        Err(error) => {
          report.record(id, shown, RefreshOutcome::Failed { error: error.to_string() });
          continue;
        }
      };
      let jar = id.unwrap_or(next);
      let next_id = if id.is_none() { next.checked_add(1).ok_or_else(|| DecompError::illegal_state("JAR IDs exhausted"))? } else { next };
      let previous = self.archives.get(&jar);
      let result = Self::prepare_archive(path, stamp, previous, 1, &cancelled);
      match result {
        Ok((source, reindexed)) => {
          if previous.is_none_or(|previous| !Arc::ptr_eq(previous, &source)) {
            changed.insert(jar, source);
          }
          rebuild_hierarchy |= reindexed;
          next = next_id;
          let outcome = match (id, reindexed) {
            (_, false) => RefreshOutcome::Unchanged,
            (Some(_), true) => RefreshOutcome::Updated,
            (None, true) => RefreshOutcome::Added,
          };
          report.record(Some(jar), shown, outcome);
        }
        Err(error) => report.record(id, shown, RefreshOutcome::Failed { error: error.to_string() }),
      }
    }

    check_cancelled(&cancelled)?;
    if let Some(workspace) = &self.workspace {
      if next != self.next_jar || !removed.is_empty() {
        let saved = self.archives.iter().map(|(&jar, source)| (jar, source.path.as_path()))
          .chain(self.unavailable.iter().map(|(&jar, path)| (jar, path.as_path())))
          .filter(|(id, _)| !removed.contains(id) && !changed.contains_key(id));
        let updated = changed.iter().map(|(&jar, source)| (jar, source.path.as_path()));
        workspace.save(next, saved.chain(updated))?;
      }
    }
    if rebuild_hierarchy || !removed.is_empty() {
      self.hierarchy = None;
    }
    if !changed.is_empty() || !removed.is_empty() {
      let archives = Arc::make_mut(&mut self.archives);
      for jar in removed {
        archives.shift_remove(&jar);
        self.unavailable.shift_remove(&jar);
      }
      for (jar, source) in changed {
        self.unavailable.shift_remove(&jar);
        archives.insert(jar, source);
      }
      archives.sort_unstable_keys();
      self.next_jar = next;
    }
    Ok(Reply::Refreshed(report))
  }

  fn ensure_hierarchy(&mut self) -> Result<()> {
    if self.hierarchy.is_none() {
      // Only merge the parsed class metadata. Each live archive retains its own postings.
      let mut hierarchy = Hierarchy::default();
      let catalogs = self.archives.iter().map(|(&jar, archive)| archive.index.catalog().map(|catalog| (jar, archive, catalog)))
        .collect::<crate::Result<Vec<_>>>()?;
      hierarchy.reserve_catalogs(catalogs.iter().map(|(_, _, catalog)| catalog.active_count()))?;
      for (jar, archive, catalog) in catalogs {
        hierarchy.append_catalog(jar, &archive.index, &catalog)?;
      }
      self.hierarchy = Some(hierarchy.finish()?);
    }
    Ok(())
  }

  fn query_archives(&self, query: &Query, scope: &Scope, page: &mut ArchivePager<'_>) -> Result<Vec<Hit<&str>>> {
    let hierarchy = || self.hierarchy.as_ref().ok_or_else(|| DecompError::illegal_state("missing class hierarchy"));
    let mut hits = Vec::new();
    let mut filter = scope.location_filter();
    if let Query::Subtypes { owner, direct, include_interfaces } = query {
      let mut groups = hierarchy()?.subtype_classes(owner, *direct, *include_interfaces)?;
      for (jar, archive) in self.selected(scope.jar)? {
        let Some(ids) = groups.get_mut(&jar) else { continue };
        if !scope.includes_path(&archive.path) {
          continue;
        }
        if let Some(selected) = filter.select(&archive.index)? {
          ids.retain(|&id| selected.contains(id as usize));
        }
        let start = hits.len();
        if page.skip(start, || Ok(ids.len()))? {
          continue;
        }
        let catalog = archive.index.catalog()?;
        for &id in ids.iter() {
          hits.push(catalog.subtype(jar, id)?);
        }
        page.sort_archive(&mut hits, start)?;
      }
      return Ok(hits);
    }

    let pattern = query.reference();
    let finder = pattern.is_none().then(|| Finder::new(query.needle()));
    let aliases = match query {
      Query::DispatchReferences(method) => hierarchy()?.dispatch_targets(method.reference()),
      _ => Vec::new(),
    };
    for (jar, archive) in self.selected(scope.jar)? {
      if !scope.includes_path(&archive.path) {
        continue;
      }
      let selected = filter.select(&archive.index)?;
      if selected.is_some_and(|ids| ids.is_clear()) {
        continue;
      }
      let start = hits.len();
      if let Some(pattern) = pattern {
        if page.skip(start, || archive.index.reference_count(pattern, &aliases, selected))? {
          continue;
        }
        archive.index.references_into(pattern, &aliases, jar, selected, &mut hits)?;
      } else if let Some(finder) = &finder {
        archive.index.query_literals(finder, Some(jar), selected, page, &mut hits, std::convert::identity)?;
      }
      page.sort_archive(&mut hits, start)?;
    }
    // Each query returns one hit kind, ordered first by JAR. IDs grow in insertion order.
    Ok(hits)
  }

  fn query(&mut self, query: &Query, scope: Scope) -> Result<Reply<'_>> {
    query.validate()?;
    let scope = scope.normalize();
    if let Some(jar) = scope.jar {
      self.archive(jar)?;
    }
    if query.needs_hierarchy() {
      self.ensure_hierarchy()?;
    }
    let mut page = scope.pager();
    let results = self.query_archives(query, &scope, &mut page)?;
    let (hits, next_offset, results) = page.finish(results);
    Ok(Reply::Results { hits, next_offset, results })
  }

  fn call_chains(&mut self, options: FindCallChains) -> Result<Reply<'static>> {
    self.ensure_hierarchy()?;
    let hierarchy = self.hierarchy.as_ref().ok_or_else(|| DecompError::illegal_state("missing class hierarchy"))?;
    let polymorphic = options.polymorphic;
    let chains = call_chain::find(options, |method| {
      let pattern = method.reference();
      let aliases = if polymorphic { hierarchy.dispatch_targets(pattern) } else { Vec::new() };
      let mut hits = Vec::new();
      for (&jar, archive) in self.archives.iter() {
        archive.index.call_references(pattern, &aliases, jar, &mut hits)?;
      }
      Ok(call_chain::group_calls(&hits, pattern.target, hierarchy, polymorphic, |jar, class_id| {
        self.archives.get(&jar)?.index.class_name(class_id)
      }))
    })?;
    Ok(Reply::CallChains { chains })
  }

  fn outgoing(&mut self, request: CallsFrom) -> Result<Reply<'_>> {
    let scope = request.scope.normalize();
    let mut results = Vec::new();
    self.ensure_hierarchy()?;
    let hierarchy = self.hierarchy.as_ref().ok_or_else(|| DecompError::illegal_state("missing class hierarchy"))?;
    for (jar, archive) in self.selected(scope.jar)? {
      if !scope.includes_path(&archive.path) {
        continue;
      }
      archive.index.outgoing(jar, &request.from, &mut results)?;
    }
    if scope.has_filters() {
      results.retain(|call| self.archives.get(&call.jar).is_some_and(|archive| scope.includes(call.jar, &archive.path, call.entry, Some(call.owner))));
    }
    let (hits, next_offset, mut results) = scope.page(results);
    for call in results.iter_mut().filter(|call| !call.dynamic) {
      call.resolved = hierarchy.call_declaration(call.target_owner, call.target_method, call.target_descriptor)
        .and_then(|(jar, entry, owner)| Some(ResolvedCall { jar, path: simplified(&self.archives.get(&jar)?.path), entry, owner }));
    }
    Ok(Reply::OutgoingCalls { hits, next_offset, results })
  }

  fn type_uses(&self, request: FindTypeUses) -> Result<Reply<'_>> {
    let owner = normalize_owner(request.owner);
    if owner.is_empty() {
      return Err(DecompError::illegal_argument("type must not be empty").into());
    }
    let scope = request.scope.normalize();
    let mut results = Vec::new();
    let mut page = scope.pager();
    let mut filter = scope.location_filter();
    for (jar, archive) in self.selected(scope.jar)? {
      if !scope.includes_path(&archive.path) {
        continue;
      }
      let selected = filter.select(&archive.index)?;
      if selected.is_some_and(|ids| ids.is_clear()) || page.skip(results.len(), || archive.index.type_use_count(&owner, request.kind, selected))? {
        continue;
      }
      let start = results.len();
      archive.index.type_uses(jar, &owner, request.kind, selected, &mut results)?;
      page.sort_archive(&mut results, start)?;
    }
    let (hits, next_offset, results) = page.finish(results);
    Ok(Reply::TypeUses { hits, next_offset, results })
  }

  fn class_info(&mut self, request: InspectClass) -> Result<Reply<'_>> {
    self.ensure_hierarchy()?;
    let hierarchy = self.hierarchy.as_ref().ok_or_else(|| DecompError::illegal_state("missing class hierarchy"))?;
    let lookup = normalize_class_lookup(&request.class);
    let mut results = Vec::new();
    for (jar, archive) in self.selected(request.jar)? {
      let catalog = archive.index.catalog()?;
      for class in catalog.definitions(&lookup) {
        let active = hierarchy.is_active_call_site(class.name, jar, class.id, class.entry);
        results.push(catalog.details(jar, simplified(&archive.path), class, active));
      }
    }
    Ok(Reply::ClassInfo { hits: results.len(), results })
  }

  fn inspect_method(&self, request: InspectMethod, bytecode: bool) -> Result<Reply<'static>> {
    let pattern = request.method.reference();
    let lookup = request.entry.as_deref().unwrap_or(pattern.target.owner);
    let mut options = Vec::new();
    for (jar, archive) in self.selected(request.jar)? {
      let catalog = archive.index.catalog()?;
      for class in catalog.definitions(lookup).filter(|class| class.name == pattern.target.owner) {
        for (_, member) in catalog.method_rows(class) {
          if member.name == pattern.target.name && pattern.matches_descriptor(member.descriptor) {
            options.push((jar, archive, class.entry, member.descriptor));
          }
        }
      }
    }
    let Some(&(jar, archive, entry, descriptor)) = options.first() else {
      return Err(DecompError::illegal_argument(format!("no declaration for {}.{}", pattern.target.owner, pattern.target.name)).into());
    };
    let multiple = options.len() > 1;
    if multiple && (bytecode || options.iter().any(|&(id, _, path, _)| id != jar || path != entry)) {
      let choices = options.iter().map(|(jar, _, entry, descriptor)| format!("[{jar}] {entry}::{descriptor}")).collect::<Vec<_>>().join(", ");
      return Err(DecompError::illegal_argument(format!("ambiguous method; specify its full descriptor, JAR ID or entry: {choices}")).into());
    }
    let method = request.method.name;
    if bytecode {
      let (has_code, instructions) = method_bytecode(archive, entry, &method, descriptor)?;
      Ok(Reply::MethodBytecode { jar, entry: entry.to_owned(), method, descriptor: descriptor.to_owned(), has_code, instructions })
    } else {
      let descriptors = options.iter().map(|&(_, _, _, descriptor)| descriptor);
      let class = decompile_unit(entry, archive.clone(), self.archives.values().cloned(), Some((&method, descriptors)))?;
      Ok(Reply::MethodSource {
        jar,
        method,
        descriptor: (!multiple).then(|| descriptor.to_owned()),
        descriptors: if multiple { options.into_iter().map(|(_, _, _, descriptor)| descriptor.to_owned()).collect() } else { Vec::new() },
        class,
      })
    }
  }

  fn selected(&self, jar: Option<usize>) -> Result<impl Iterator<Item = (usize, &Arc<ArchiveSource>)>> {
    let single = jar.map(|id| self.archive(id).map(|archive| (id, archive))).transpose()?;
    let all = jar.is_none().then(|| self.archives.iter().map(|(&id, archive)| (id, archive)));
    Ok(single.into_iter().chain(all.into_iter().flatten()))
  }

  fn archive(&self, jar: usize) -> Result<&Arc<ArchiveSource>> {
    self
      .archives
      .get(&jar)
      .ok_or_else(|| DecompError::illegal_argument(format!("unknown JAR ID: {jar}")).into())
  }

  fn list_routes(&self, request: ListRoutes) -> Result<Reply<'_>> {
    let request = request.normalize();
    let mut hits = 0;
    let mut results = Vec::new();
    let mut warnings = Vec::new();
    for (jar, archive) in self.selected(request.scope.jar)? {
      if request.scope.includes_path(&archive.path) {
        archive.index.collect_routes(jar, &archive.path, &request, &mut hits, &mut results, &mut warnings)?;
      }
    }
    let end = request.scope.offset.saturating_add(results.len());
    let next_offset = (end < hits).then_some(end);
    Ok(Reply::Routes { hits, next_offset, results, warnings })
  }

  fn list_classes(&self, options: ListClasses) -> Result<Reply<'_>> {
    let prefix = options.prefix.map(normalize_owner);
    let mut name = options.name.filter(|name| !name.is_empty()).map(normalize_owner);
    if let Some(name) = &mut name {
      name.make_ascii_lowercase();
    }
    let mut filter = name.as_deref().map(ClassFilter::new);
    let mut results = Vec::new();
    for (jar, archive) in self.selected(options.jar)? {
      archive.index.catalog()?.list_classes(jar, prefix.as_deref().unwrap_or(""), filter.as_mut(), &mut results)?;
    }
    results.sort_unstable_by_key(|row| (row.jar, row.name, row.entry));
    Ok(Reply::Classes { hits: results.len(), results })
  }

  fn list_methods(&self, options: ListMethods) -> Result<Reply<'_>> {
    let owner = options.class_name.map(normalize_owner);
    let filter = options.filter.as_deref().filter(|name| !name.is_empty()).map(str::to_lowercase);
    let finder = filter.as_deref().map(Finder::new);
    let mut results = Vec::new();
    for (jar, archive) in self.selected(options.jar)? {
      archive.index.catalog()?
        .list_methods(jar, owner.as_deref(), options.entry.as_deref(), finder.as_ref(), &mut results);
    }
    results.sort_unstable_by_key(|row| (row.jar, row.owner, row.entry, row.name, row.descriptor));
    Ok(Reply::Methods { hits: results.len(), results })
  }

  fn class_source(&self, options: GetClass) -> Result<Reply<'_>> {
    let entry = &options.entry;
    let lookup = normalize_class_lookup(entry);
    let mut first = None;
    let mut duplicates = Vec::new();
    for (jar, archive) in self.selected(options.jar)? {
      if let Some(path) = archive.index.catalog()?.class_entry(&lookup) {
        if first.is_none() {
          first = Some((jar, archive, path));
        } else {
          duplicates.push(jar);
        }
      }
    }
    let (jar, archive, path) = first.ok_or_else(|| match options.jar {
      Some(jar) => DecompError::illegal_argument(format!("JAR ID {jar} does not contain {entry:?}")),
      None => DecompError::illegal_argument(format!("no loaded JAR contains {entry:?}")),
    })?;
    if !duplicates.is_empty() {
      duplicates.insert(0, jar);
      return Err(DecompError::illegal_argument(format!("class {entry:?} is present in JAR IDs {duplicates:?}. Specify a JAR ID.")).into());
    }
    Ok(Reply::Class { jar, class: get_class(path, archive.clone(), self.archives.values().cloned())? })
  }

  pub fn command(&mut self, command: Command) -> Result<Reply<'_>> {
    self.command_with_cancel(command, || false)
  }

  pub(super) fn command_with_cancel(&mut self, command: Command, cancelled: impl Fn() -> bool + Sync) -> Result<Reply<'_>> {
    match command {
      Command::CurrentWorkspace => Ok(Reply::CurrentWorkspace {
        current: self.workspace_name(),
        loaded: self.archives.len(),
        unavailable: self.unavailable.len(),
      }),
      Command::ListWorkspaces(ListWorkspaces { limit }) => {
        let (total, workspaces) = Workspace::recent(limit)?;
        Ok(Reply::Workspaces { current: self.workspace_name(), total, workspaces })
      }
      Command::CreateWorkspace(WorkspaceName { name }) => self.select_workspace(&name, WorkspaceOpen::Create, cancelled),
      Command::SwitchWorkspace(WorkspaceName { name }) => self.select_workspace(&name, WorkspaceOpen::OpenOrCreate, cancelled),
      Command::Add(request) => {
        let pending = Self::prepare_addition(&self.archives, request, &cancelled)?;
        self.apply_addition(pending, &cancelled)
      }
      Command::Remove(RemoveJar { jar }) => self.remove(jar),
      Command::Refresh(request) => self.refresh(request, cancelled),
      Command::Query(Search { query, scope }) => self.query(&query, scope),
      Command::FindCallChains(options) => self.call_chains(options),
      Command::CallsFrom(request) => self.outgoing(request),
      Command::TypeUses(request) => self.type_uses(request),
      Command::ClassInfo(request) => self.class_info(request),
      Command::MethodSource(request) => self.inspect_method(request, false),
      Command::MethodBytecode(request) => self.inspect_method(request, true),
      Command::ListClasses(options) => self.list_classes(options),
      Command::ListRoutes(options) => self.list_routes(options),
      Command::MatchUrl(request) => {
        let inputs = self.archives.iter().map(|(&jar, archive)| (jar, archive.as_ref()));
        Ok(Reply::UrlMatches(match_url(request, inputs)?))
      }
      Command::ListMethods(options) => self.list_methods(options),
      Command::GetClass(options) => self.class_source(options),
      Command::List => Ok(Reply::Jars {
        jars: self
          .archives
          .iter()
          .map(|(&jar, archive)| JarInfo {
            jar,
            path: simplified(&archive.path).to_path_buf(),
            sha256: archive.sha256.clone(),
          })
          .collect(),
      }),
    }
  }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
  CurrentWorkspace,
  ListWorkspaces(ListWorkspaces),
  CreateWorkspace(WorkspaceName),
  SwitchWorkspace(WorkspaceName),
  Add(AddJar),
  Remove(RemoveJar),
  Refresh(Refresh),
  Query(Search),
  CallsFrom(CallsFrom),
  TypeUses(FindTypeUses),
  ClassInfo(InspectClass),
  MethodSource(InspectMethod),
  MethodBytecode(InspectMethod),
  List,
  ListClasses(ListClasses),
  ListRoutes(ListRoutes),
  MatchUrl(MatchUrl),
  ListMethods(ListMethods),
  GetClass(GetClass),
  FindCallChains(FindCallChains),
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AddJar {
  /// Path on the server to a JAR, Spring Boot fat JAR, WAR, or directory. Example `D:/apps/webapp`.
  /// Directory scans detect JARs, WARs, and packaged application class roots recursively. Pass `WEB-INF/classes` directly to index just that class directory.
  pub(super) path: PathBuf,
  /// Maximum number of indexing workers. Defaults to the number of available logical CPUs and is capped at that number. Set 1 for serial indexing.
  pub(super) jobs: Option<NonZeroUsize>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RemoveJar {
  /// Stable numeric workspace ID returned by `add_jar` or `list_jars`. All entries in that input are unloaded together.
  pub(super) jar: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Search {
  pub(super) query: Query,
  #[serde(default)]
  pub(super) scope: Scope,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ListClasses {
  /// Restrict the search to one loaded input ID. Omit to include every input.
  pub(super) jar: Option<usize>,
  /// Case-sensitive qualified class or package prefix. Accepts dotted or JVM slash-separated names, such as `com.example.auth.`.
  pub(super) prefix: Option<String>,
  /// Case-insensitive substring of the qualified class name. `License` matches `pkg/LicenseManager`.
  /// When combined with `prefix`, both conditions apply.
  pub(super) name: Option<String>,
}

impl ListClasses {
  pub(super) fn with_term(mut self, term: Option<String>) -> Self {
    if let Some(term) = term {
      if self.prefix.is_none() && term.contains('.') {
        self.prefix = Some(term);
      } else {
        self.name = Some(term);
      }
    }
    self
  }
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ListMethods {
  /// Restrict results to this loaded input ID, typically from `list_classes` or a search hit.
  pub(super) jar: Option<usize>,
  /// Exact class that declares the method. Accepts dotted or slash-separated JVM names and `$` for nested classes.
  pub(super) class_name: Option<String>,
  /// Exact class entry as returned by `list_classes`. Keep packaged prefixes and nested archive separators, such as `WEB-INF/lib/lib.jar!/pkg/Owner.class`.
  pub(super) entry: Option<String>,
  /// Case-insensitive substring of the JVM method name. Example `load`. Each matching overload has its own descriptor.
  pub(super) filter: Option<String>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GetClass {
  /// Loaded input ID from a search result or `list_jars`. Specify it when several loaded inputs contain the selected class.
  pub(super) jar: Option<usize>,
  /// Exact dotted or JVM class name, or the .class entry from a hit. Use `$` for nested classes.
  /// Prefer the exact entry to select a nested dependency or a multi-release variant within one archive.
  pub(super) entry: String,
}

#[derive(Serialize)]
pub struct JarInfo {
  pub(super) jar: usize,
  pub(super) path: PathBuf,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub(super) sha256: Option<Arc<str>>,
}

#[derive(Serialize)]
pub struct AddedJar {
  pub(super) jar: usize,
  pub(super) path: PathBuf,
  pub(super) changed: bool,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub(super) sha256: Option<Arc<str>>,
}

#[derive(Default, Serialize)]
pub struct DirectoryAddReport {
  pub(super) path: PathBuf,
  pub(super) added: usize,
  pub(super) already_loaded: usize,
  pub(super) failed: usize,
  pub(super) results: Vec<DirectoryJarResult>,
  pub(super) scan_errors: Vec<ScanError>,
}

impl DirectoryAddReport {
  fn record(&mut self, path: &Path, result: std::result::Result<AddedJar, String>) {
    let result = match result {
      Ok(jar) => {
        if jar.changed {
          self.added += 1;
        } else {
          self.already_loaded += 1;
        }
        DirectoryJarResult::Added(jar)
      }
      Err(error) => {
        self.failed += 1;
        DirectoryJarResult::Failed { path: simplified(path).to_path_buf(), error }
      }
    };
    self.results.push(result);
  }
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum DirectoryJarResult {
  Added(AddedJar),
  Failed { path: PathBuf, error: String },
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Reply<'a> {
  CurrentWorkspace {
    current: Option<&'a str>,
    loaded: usize,
    unavailable: usize,
  },
  Workspaces {
    current: Option<&'a str>,
    total: usize,
    workspaces: Vec<WorkspaceInfo>,
  },
  WorkspaceSelected {
    name: &'a str,
    loaded: usize,
    unavailable: usize,
  },
  Added(AddedJar),
  AddedDirectory(DirectoryAddReport),
  Refreshed(RefreshReport),
  Removed {
    jar: usize,
    path: PathBuf,
  },
  Jars {
    jars: Vec<JarInfo>,
  },
  Results {
    hits: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    results: Vec<Hit<&'a str>>,
  },
  OutgoingCalls {
    hits: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    results: Vec<OutgoingCall<'a>>,
  },
  TypeUses {
    hits: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    results: Vec<TypeUse<'a>>,
  },
  UrlMatches(UrlMatches<'a>),
  Routes {
    hits: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    results: Vec<RouteHit<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<RouteWarning<'a>>,
  },
  ClassInfo {
    hits: usize,
    results: Vec<ClassDetails<'a>>,
  },
  MethodSource {
    jar: usize,
    method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    descriptor: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    descriptors: Vec<String>,
    #[serde(flatten)]
    class: DecompiledClass,
  },
  MethodBytecode {
    jar: usize,
    entry: String,
    method: String,
    descriptor: String,
    has_code: bool,
    instructions: Vec<String>,
  },
  Classes {
    hits: usize,
    results: Vec<ClassInfo<'a>>,
  },
  Methods {
    hits: usize,
    results: Vec<MethodInfo<'a>>,
  },
  Class {
    jar: usize,
    #[serde(flatten)]
    class: DecompiledClass,
  },
  CallChains {
    #[serde(flatten)]
    chains: CallChains,
  },
  Error {
    error: String,
  },
}

pub fn run(jars: &[PathBuf], mut input: impl BufRead, mut output: impl Write) -> Result<()> {
  let mut session = Session::open(jars)?;

  let mut line = Vec::new();
  loop {
    line.clear();
    if input.read_until(b'\n', &mut line)? == 0 {
      return Ok(());
    }
    if line.iter().all(u8::is_ascii_whitespace) {
      continue;
    }
    let reply = match serde_json::from_slice(&line).map_err(Into::into).and_then(|command| session.command(command)) {
      Ok(reply) => reply,
      Err(error) => Reply::Error { error: error.to_string() },
    };
    serde_json::to_writer(&mut output, &reply)?;
    writeln!(output)?;
    output.flush()?;
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_directory_reuses_the_index_for_identical_archives() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/search/dispatch.jar");
    std::fs::copy(&fixture, folder.path().join("a.jar"))?;
    std::fs::copy(&fixture, folder.path().join("b.jar"))?;
    let mut session = Session::open(&[])?;
    let request = AddJar { path: folder.path().to_path_buf(), jobs: NonZeroUsize::new(2) };
    let Reply::AddedDirectory(report) = session.command(Command::Add(request))? else {
      return Err(DecompError::illegal_state("expected a directory report").into());
    };
    assert_eq!(report.added, 2);
    let first = session.archives.get(&0).ok_or_else(|| DecompError::illegal_state("first input is missing"))?;
    let second = session.archives.get(&1).ok_or_else(|| DecompError::illegal_state("second input is missing"))?;
    assert_ne!(first.path, second.path);
    assert!(Arc::ptr_eq(&first.index, &second.index));
    let same_index_size = second.index.disk_bytes();
    session.command(Command::Remove(RemoveJar { jar: 0 }))?;
    assert_eq!(session.archives.get(&1).map(|archive| archive.index.disk_bytes()), Some(same_index_size));
    Ok(())
  }
}
