//! Packaged Java applications: Spring Boot executable jars and wars and plain wars, also unpacked
//! into a directory (at any depth of it). Their application classes and their dependency jars that
//! are not public libraries (see [`public_libraries`]) are decompiled, each where it is in the
//! archive (a dependency into a directory named like the jar); public libraries only serve as
//! libraries.
//!
//! The layouts are those of the official launchers. Spring Boot's `JarLauncher` puts the directory
//! `BOOT-INF/classes/` and the jars under `BOOT-INF/lib/` on the class path, its `WarLauncher`
//! `WEB-INF/classes/` and the jars under `WEB-INF/lib/` and `WEB-INF/lib-provided/` (a servlet
//! container: `WEB-INF/classes/` and `WEB-INF/lib/*.jar`); the launcher itself is at the root
//! (`org/springframework/boot/loader/`). Up to Spring Boot 1.3 the `JarLauncher` (the `Main-Class`)
//! put the archive itself and the jars under `lib/` on the class path. Spring Boot stores the
//! nested jars uncompressed: they are read where they are; compressed ones are inflated into a
//! temporary directory.
//!
//! Every part (the classes of an application, an own dependency jar) is decompiled on its own, with
//! all others as libraries: one unit at a time is decompiled in batches (see `parallel`).

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler::public_libraries::{self, Verdict};
use crate::fernflower::extern_::logger::{Logger, Severity};
use crate::fernflower::extern_::preferences as prefs;
use crate::fernflower::extern_::result_saver::ResultSaver;
use crate::fernflower::fernflower::Fernflower;
use crate::structs::source::{ContextSource, JarContextSource, PartReader, PartSource, CLASS_SUFFIX, MANIFEST};
use crate::util::java_manifest::Manifest;

/// The class path of a packaged application.
pub(crate) struct Layout {
  name: &'static str,
  /// The directory of the application classes ("": the root).
  classes: &'static str,
  /// The directories of the dependency jars.
  pub(crate) libraries: &'static [&'static str],
}

/// A Spring Boot executable jar (`JarLauncher`).
const BOOT_JAR: Layout = Layout { name: "Spring Boot jar", classes: "BOOT-INF/classes/", libraries: &["BOOT-INF/lib/"] };
/// A war: a Spring Boot executable one (`WarLauncher`) or one of a servlet container.
const WAR: Layout = Layout { name: "war", classes: "WEB-INF/classes/", libraries: &["WEB-INF/lib/", "WEB-INF/lib-provided/"] };
/// A Spring Boot executable jar up to 1.3: the classes at the root.
const BOOT_JAR_1_3: Layout = Layout { name: "Spring Boot 1.3 jar", classes: "", libraries: &["lib/"] };
/// The Spring Boot launcher classes of an executable jar or war (not of the application).
const LOADER: &str = "org/springframework/boot/loader/";
const LOADER_MAIN_CLASS: &str = "org.springframework.boot.loader.";

impl Layout {
  fn is_dependency(&self, name: &str) -> bool {
    name.ends_with(".jar") && self.libraries.iter().any(|l| name.starts_with(l))
  }

  pub(crate) fn with_manifest(&self, read: impl FnOnce() -> Result<Option<Vec<u8>>>) -> Result<bool> {
    if !self.classes.is_empty() {
      return Ok(true);
    }
    // Boot up to 1.3 places classes at the root and specifies a launcher in the manifest.
    Ok(read()?.is_some_and(|bytes| {
      Manifest::read(&bytes).ok().is_some_and(|m| m.main_value("Main-Class").is_some_and(|c| c.trim().starts_with(LOADER_MAIN_CLASS)))
    }))
  }
}

pub(crate) fn layout_candidate(names: impl IntoIterator<Item = impl AsRef<str>>) -> Option<&'static Layout> {
  let mut war = false;
  let mut legacy = false;
  for name in names {
    let name = name.as_ref();
    if name.starts_with(BOOT_JAR.classes) || BOOT_JAR.is_dependency(name) {
      return Some(&BOOT_JAR);
    }
    war |= name.starts_with(WAR.classes) || WAR.is_dependency(name);
    legacy |= BOOT_JAR_1_3.is_dependency(name);
  }
  if war { Some(&WAR) } else { legacy.then_some(&BOOT_JAR_1_3) }
}

/// A dependency jar of a packaged application.
struct Dependency {
  /// Its path in the archive or the directory.
  path: String,
  jar: Arc<JarContextSource>,
  sha1: String,
}

/// A packaged application (or several in a directory), ready to be decompiled.
pub struct PackagedApp {
  /// What it is (for the messages).
  description: String,
  reader: Arc<PartReader>,
  /// The application classes: one part per application (a directory can hold several, e.g. the
  /// web applications of a servlet container) and the classes outside of the applications.
  class_parts: Vec<Arc<PartSource>>,
  dependencies: Vec<Dependency>,
  /// The other entries, copied as they are (resources, jars that could not be read).
  resources: Vec<String>,
  /// The inflated nested jars (removed with the application).
  _temp: Option<tempfile::TempDir>,
}

/// The packaged application `path` is, or holds (`None`: no packaged application).
pub fn open(path: &Path, logger: &dyn Logger) -> Result<Option<PackagedApp>> {
  if path.is_dir() {
    open_directory(path, logger)
  } else if crate::structs::source::is_jar_file(path) {
    open_archive(path, logger)
  } else {
    Ok(None)
  }
}

/// The layout of the archive (`None`: no packaged application).
fn archive_layout(jar: &JarContextSource) -> Result<Option<&'static Layout>> {
  let Some(layout) = layout_candidate(jar.names()) else { return Ok(None) };
  Ok(layout.with_manifest(|| jar.read_entry(MANIFEST))?.then_some(layout))
}

/// Where the entries of a packaged application go.
#[derive(Default)]
struct Sorted {
  /// The entries of the application classes directory (without its path).
  classes: Vec<String>,
  /// Class files outside of it.
  loose_classes: Vec<String>,
  dependencies: Vec<String>,
  resources: Vec<String>,
}

fn open_archive(path: &Path, logger: &dyn Logger) -> Result<Option<PackagedApp>> {
  // (an archive that cannot be read is decompiled as before, which reports it)
  let Ok(jar) = JarContextSource::new(path) else {
    return Ok(None);
  };
  let Some(layout) = archive_layout(&jar)? else {
    return Ok(None);
  };
  let mut sorted = Sorted::default();
  for name in jar.names() {
    if name.starts_with(LOADER) {
      continue;
    }
    if layout.is_dependency(name) {
      sorted.dependencies.push(name.clone());
    } else if let Some(rest) = name.strip_prefix(layout.classes) {
      sorted.classes.push(rest.to_string());
    } else if name.ends_with('/') {
      // (directories are created for their files)
    } else if name.ends_with(CLASS_SUFFIX) {
      sorted.loose_classes.push(name.clone());
    } else {
      sorted.resources.push(name.clone());
    }
  }
  let jar = Arc::new(jar);
  let reader = Arc::new(PartReader::Archive(jar.clone()));
  let mut temp = None;
  let mut dependencies = Vec::new();
  for (index, entry) in sorted.dependencies.iter().enumerate() {
    match open_nested(path, &jar, entry, index, &mut temp) {
      Ok(d) => dependencies.push(d),
      Err(e) => {
        logger.write_message_err(&format!("Cannot read {}!/{}: it is copied as it is", path.display(), entry), Severity::Warn, &e);
        sorted.resources.push(entry.clone());
      }
    }
  }
  let mut class_parts = vec![Arc::new(PartSource::new(
    reader.clone(),
    layout.classes,
    sorted.classes,
    layout.classes,
    format!("{} of {} {}", if layout.classes.is_empty() { "the classes" } else { layout.classes }, layout.name, path.display()),
  ))];
  if !sorted.loose_classes.is_empty() {
    class_parts.push(Arc::new(PartSource::new(reader.clone(), "", sorted.loose_classes, "", format!("the other classes of {}", path.display()))));
  }
  Ok(Some(PackagedApp {
    description: format!("{} {}", layout.name, path.display()),
    reader,
    class_parts,
    dependencies,
    resources: sorted.resources,
    _temp: temp,
  }))
}

/// The dependency jar `entry` of the archive `path`: read where it is if it is stored, else
/// inflated into the temporary directory `temp`.
fn open_nested(path: &Path, jar: &JarContextSource, entry: &str, index: usize, temp: &mut Option<tempfile::TempDir>) -> Result<Dependency> {
  let io = |e: std::io::Error| DecompError::io(format!("{}!/{}: {}", path.display(), entry, e));
  match jar.stored_range(entry)? {
    Some((start, length)) => {
      let mut file = File::open(path).map_err(io)?;
      file.seek(SeekFrom::Start(start)).map_err(io)?;
      let sha1 = public_libraries::sha1_hex(&mut file.take(length), None).map_err(io)?;
      let nested = JarContextSource::nested(path, entry, start, length)?;
      Ok(Dependency { path: entry.to_string(), jar: Arc::new(nested), sha1 })
    }
    None => {
      let dir = match temp {
        Some(t) => t.path().to_path_buf(),
        None => {
          let t = tempfile::Builder::new().prefix("rustflower-").tempdir().map_err(io)?;
          let dir = t.path().to_path_buf();
          *temp = Some(t);
          dir
        }
      };
      let name = entry.rsplit('/').next().unwrap_or("dependency.jar");
      // (the index keeps jars of the same name apart: `WEB-INF/lib/` and `WEB-INF/lib-provided/`)
      let target = dir.join(format!("{}-{}", index, name));
      let mut out = BufWriter::new(File::create(&target).map_err(io)?);
      let sha1 = jar.read_entry_with_reader(entry, |r| public_libraries::sha1_hex(r, Some(&mut out)).map_err(io))?;
      out.flush().map_err(io)?;
      drop(out);
      let nested = JarContextSource::new(&target)?;
      Ok(Dependency { path: entry.to_string(), jar: Arc::new(nested), sha1 })
    }
  }
}

/// A directory with unpacked applications: every directory that has the classes or the jars of a
/// Spring Boot jar or a war (`BOOT-INF/`, `WEB-INF/`) is one. All jars in the directory are
/// dependencies (e.g. those of the servlet container too).
fn open_directory(dir: &Path, logger: &dyn Logger) -> Result<Option<PackagedApp>> {
  let mut files: Vec<String> = Vec::new();
  // the applications: their paths in the directory (with a `/` at the end) and layouts
  let mut roots: Vec<(String, &'static Layout)> = Vec::new();
  let mut stack: Vec<(PathBuf, String)> = vec![(dir.to_path_buf(), String::new())];
  while let Some((current, relative)) = stack.pop() {
    for layout in [&BOOT_JAR, &WAR] {
      if std::iter::once(layout.classes).chain(layout.libraries.iter().copied()).any(|p| current.join(p).is_dir()) {
        roots.push((relative.clone(), layout));
      }
    }
    let read = std::fs::read_dir(&current).map_err(|e| DecompError::io(format!("{}: {}", current.display(), e)))?;
    let mut children: Vec<(String, bool)> = Vec::new();
    for child in read {
      let child = child.map_err(|e| DecompError::io(format!("{}: {}", current.display(), e)))?;
      // (links are not followed: no cycles)
      let is_dir = child.file_type().map(|t| t.is_dir()).unwrap_or(false);
      children.push((child.file_name().to_string_lossy().to_string(), is_dir));
    }
    children.sort();
    for (name, is_dir) in children.into_iter().rev() {
      if is_dir {
        stack.push((current.join(&name), format!("{}{}/", relative, name)));
      } else {
        files.push(format!("{}{}", relative, name));
      }
    }
  }
  if roots.is_empty() {
    return Ok(None);
  }
  files.sort();
  let mut sorted: Vec<Sorted> = roots.iter().map(|_| Sorted::default()).collect();
  let mut rest = Sorted::default();
  for file in files {
    if roots.iter().any(|(r, _)| file.strip_prefix(r.as_str()).is_some_and(|f| f.starts_with(LOADER))) {
      continue;
    }
    if file.ends_with(".jar") {
      rest.dependencies.push(file);
      continue;
    }
    let root = roots.iter().position(|(r, layout)| file.strip_prefix(r.as_str()).is_some_and(|f| f.starts_with(layout.classes)));
    match (root.and_then(|i| roots.get(i).zip(sorted.get_mut(i))), file.ends_with(CLASS_SUFFIX)) {
      (Some(((r, layout), s)), _) => s.classes.push(file.get(r.len() + layout.classes.len()..).unwrap_or("").to_string()),
      (None, true) => rest.loose_classes.push(file),
      (None, false) => rest.resources.push(file),
    }
  }
  let reader = Arc::new(PartReader::Directory(dir.to_path_buf()));
  let mut class_parts = Vec::new();
  for ((relative, layout), s) in roots.iter().zip(sorted) {
    let prefix = format!("{}{}", relative, layout.classes);
    class_parts.push(Arc::new(PartSource::new(reader.clone(), &prefix, s.classes, &prefix, format!("{} of {} {}", prefix, layout.name, dir.display()))));
  }
  if !rest.loose_classes.is_empty() {
    class_parts.push(Arc::new(PartSource::new(reader.clone(), "", rest.loose_classes, "", format!("the other classes of {}", dir.display()))));
  }
  let mut dependencies = Vec::new();
  for file in rest.dependencies {
    let full = dir.join(&file);
    let opened = File::open(&full)
      .and_then(|mut f| public_libraries::sha1_hex(&mut f, None))
      .map_err(|e| DecompError::io(format!("{}: {}", full.display(), e)))
      .and_then(|sha1| JarContextSource::new(&full).map(|jar| (sha1, jar)));
    match opened {
      Ok((sha1, jar)) => dependencies.push(Dependency { path: file, jar: Arc::new(jar), sha1 }),
      Err(e) => {
        logger.write_message_err(&format!("Cannot read {}: it is copied as it is", full.display()), Severity::Warn, &e);
        rest.resources.push(file);
      }
    }
  }
  let kinds: Vec<&str> = roots.iter().map(|(r, l)| if r.is_empty() { l.name } else { r.as_str() }).collect();
  Ok(Some(PackagedApp {
    description: format!("unpacked {} in {}", kinds.join(", "), dir.display()),
    reader,
    class_parts,
    dependencies,
    resources: rest.resources,
    _temp: None,
  }))
}

/// The output shared by the parts: closed once, by the application.
struct SharedSaver(Arc<dyn ResultSaver>);

impl ResultSaver for SharedSaver {
  fn save_folder(&self, path: &str) -> Result<()> {
    self.0.save_folder(path)
  }

  fn copy_file(&self, source: &str, path: &str, entry_name: &str) -> Result<()> {
    self.0.copy_file(source, path, entry_name)
  }

  fn save_class_file(&self, path: &str, qualified_name: &str, entry_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()> {
    self.0.save_class_file(path, qualified_name, entry_name, content, mapping)
  }

  fn create_archive(&self, path: &str, archive_name: &str, manifest: Option<&[u8]>) -> Result<()> {
    self.0.create_archive(path, archive_name, manifest)
  }

  fn save_dir_entry(&self, path: &str, archive_name: &str, entry_name: &str) -> Result<()> {
    self.0.save_dir_entry(path, archive_name, entry_name)
  }

  fn copy_entry(&self, source: &str, path: &str, archive_name: &str, entry: &str) -> Result<()> {
    self.0.copy_entry(source, path, archive_name, entry)
  }

  fn save_class_entry(&self, path: &str, archive_name: &str, qualified_name: &str, entry_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()> {
    self.0.save_class_entry(path, archive_name, qualified_name, entry_name, content, mapping)
  }

  fn close_archive(&self, path: &str, archive_name: &str) -> Result<()> {
    self.0.close_archive(path, archive_name)
  }

  fn close(&self) -> Result<()> {
    Ok(())
  }

  fn save_entry(&self, entry_name: &str, data: &[u8]) -> Result<()> {
    self.0.save_entry(entry_name, data)
  }

  fn is_console_decompiler(&self) -> bool {
    self.0.is_console_decompiler()
  }

  fn concurrent_class_saves(&self) -> bool {
    self.0.concurrent_class_saves()
  }
}

/// How the parts are decompiled: the options, libraries and class filter of the command line.
pub struct Settings<'a, S: std::hash::BuildHasher> {
  pub options: &'a std::collections::HashMap<String, String, S>,
  pub logger: Arc<dyn Logger>,
  pub libraries: &'a [PathBuf],
  pub whitelist: &'a [String],
}

impl<S: std::hash::BuildHasher> Settings<'_, S> {
  fn option(&self, key: &str) -> Option<String> {
    self.options.get(key).cloned().or_else(|| prefs::defaults().get(key).cloned())
  }

  pub fn enabled(&self, key: &str) -> bool {
    self.option(key).is_some_and(|v| v == "1")
  }
}

impl PackagedApp {
  /// Decompiles the application into `saver` (which it opens and closes): the parts one after the
  /// other. A part that fails is reported; the error of the first one is returned at the end.
  pub fn decompile<S: std::hash::BuildHasher>(self, saver: Arc<dyn ResultSaver>, settings: &Settings<'_, S>) -> Result<()> {
    let logger = settings.logger.clone();
    // which dependencies are public libraries
    let sha1s: Vec<String> = self.dependencies.iter().map(|d| d.sha1.clone()).collect();
    let cache = settings.option(prefs::LIBRARY_CACHE).filter(|c| !c.is_empty()).map(PathBuf::from);
    let verdicts = public_libraries::classify(&sha1s, settings.enabled(prefs::PUBLIC_LIBRARY_LOOKUP), cache, &*logger);
    let mut own: Vec<&Dependency> = Vec::new();
    for (dependency, verdict) in self.dependencies.iter().zip(&verdicts) {
      match verdict {
        Some(Verdict::Public { repository, gav }) => {
          logger.write_message(&format!("Public library {}: {} ({})", dependency.path, gav.as_deref().unwrap_or("?"), repository), Severity::Info)
        }
        Some(Verdict::NotPublic) => {
          logger.write_message(&format!("Dependency {} is no public library: it is decompiled", dependency.path), Severity::Info);
          own.push(dependency);
        }
        None => {
          logger.write_message(&format!("Dependency {} could not be looked up: it is decompiled", dependency.path), Severity::Info);
          own.push(dependency);
        }
      }
    }
    let classes: usize = self.class_parts.iter().map(|p| p.class_count()).sum();
    logger.write_message(
      &format!(
        "Packaged application: {} ({} application classes, {} dependency jars: {} decompiled, {} public libraries)",
        self.description,
        classes,
        self.dependencies.len(),
        own.len(),
        self.dependencies.len() - own.len()
      ),
      Severity::Info,
    );

    saver.create_archive("", "", None)?;
    let shared: Arc<dyn ResultSaver> = Arc::new(SharedSaver(saver.clone()));
    let mut first_error: Option<DecompError> = None;
    let mut fail = |what: &str, e: DecompError| {
      logger.write_message_err(&format!("Failed to decompile {}", what), Severity::Error, &e);
      if first_error.is_none() {
        first_error = Some(e);
      }
    };

    // the other files, as they are
    if !settings.enabled(prefs::SKIP_EXTRA_FILES) {
      for resource in &self.resources {
        let copied = self.reader.read(resource).and_then(|data| match data {
          Some(d) => saver.save_entry(resource, &d),
          None => Ok(()),
        });
        if let Err(e) = copied {
          fail(resource, e);
        }
      }
    }

    // the parts: the application classes, then the own dependencies; every one with all the
    // others as libraries (the application classes first, then the jars in their order)
    let mut parts: Vec<(String, Arc<dyn ContextSource>, Option<Arc<JarContextSource>>)> = Vec::new();
    for part in &self.class_parts {
      parts.push((part.name(), part.clone(), None));
    }
    for dependency in &own {
      let part = PartSource::new(
        Arc::new(PartReader::Archive(dependency.jar.clone())),
        "",
        dependency.jar.names().to_vec(),
        &format!("{}/", dependency.path),
        format!("dependency {}", dependency.path),
      );
      parts.push((part.name(), Arc::new(part), Some(dependency.jar.clone())));
    }
    let class_libraries: Vec<Arc<dyn ContextSource>> = self.class_parts.iter().map(|p| p.clone() as Arc<dyn ContextSource>).collect();
    for (what, own_source, own_jar) in parts {
      let mut libraries: Vec<Arc<dyn ContextSource>> = class_libraries.iter().filter(|l| !Arc::ptr_eq(l, &own_source)).cloned().collect();
      for dependency in &self.dependencies {
        if own_jar.as_ref().is_none_or(|j| !Arc::ptr_eq(j, &dependency.jar)) {
          libraries.push(dependency.jar.clone());
        }
      }
      logger.write_message(&format!("Decompiling {}", what), Severity::Info);
      match decompile_part(own_source, &libraries, &shared, settings) {
        Ok(()) => {}
        Err(e) if e.is_cancelled() => return Err(e),
        Err(e) => fail(&what, e),
      }
    }

    saver.close_archive("", "")?;
    saver.close()?;
    match first_error {
      Some(e) => Err(e),
      None => Ok(()),
    }
  }
}

/// Decompiles one part, with `libraries` (and those of the command line).
fn decompile_part<S: std::hash::BuildHasher>(
  own: Arc<dyn ContextSource>,
  libraries: &[Arc<dyn ContextSource>],
  saver: &Arc<dyn ResultSaver>,
  settings: &Settings<'_, S>,
) -> Result<()> {
  let mut engine = Fernflower::new(saver.clone(), settings.options, settings.logger.clone())?;
  for library in settings.libraries {
    engine.add_library_file(library)?;
  }
  for library in libraries {
    engine.add_library(library.clone())?;
  }
  engine.add_source(own)?;
  for prefix in settings.whitelist {
    engine.add_whitelist(prefix);
  }
  let res = engine.decompile_context();
  // (also after the last part: its state holds the files of the temporary directory open, which is
  // removed with the application)
  engine.clear_context();
  res
}
