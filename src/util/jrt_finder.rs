//! Port of `JrtFinder` and `ClasspathScanner`: adds the classes of a Java runtime to the context.
//!
//! Instead of the `jrt:/` file system of a running JVM, the `jmods` of a JDK installation are
//! read (JDK 9+); for older runtimes all jars of `lib` and `jre/lib` are added.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::structs::context::StructContext;
use crate::structs::source::{ContextSource, Entries, Entry, JarContextSource};
use crate::util::runtime_pack::{self, RuntimePack};

/// `JrtFinder.CURRENT`
pub const CURRENT: &str = "current";

/// A file whose logical start lies `base` bytes into the physical file (jmod files start with a
/// 4 byte `JM` header followed by a zip archive).
pub(crate) struct OffsetFile {
  file: File,
  base: u64,
}

impl OffsetFile {
  /// Opens a file whose logical start lies `base` bytes into it.
  pub(crate) fn open(path: &Path, base: u64) -> std::io::Result<OffsetFile> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(base))?;
    Ok(OffsetFile { file, base })
  }
}

impl Read for OffsetFile {
  fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
    self.file.read(buf)
  }
}

impl Seek for OffsetFile {
  fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
    let p = match pos {
      SeekFrom::Start(n) => self.file.seek(SeekFrom::Start(n.saturating_add(self.base)))?,
      other => self.file.seek(other)?,
    };
    Ok(p.saturating_sub(self.base))
  }
}

/// One module (`jmods/<module>.jmod`) of a Java runtime. The archive (with the metadata of all its
/// entries) is dropped once the entries are listed and opened again when a class is read: most
/// modules of a runtime are never read.
pub struct JmodContextSource {
  name: String,
  path: PathBuf,
  base: u64,
  archive: Mutex<Option<zip::ZipArchive<OffsetFile>>>,
}

const CLASSES_PREFIX: &str = "classes/";

/// The bytes before the zip archive of a module file (jmod files start with a 4 byte `JM` header).
fn jmod_base(path: &Path) -> Result<u64> {
  let mut file = File::open(path).map_err(|e| DecompError::io(format!("{}: {}", path.display(), e)))?;
  let mut magic = [0u8; 4];
  file.read_exact(&mut magic).map_err(|e| DecompError::io(format!("{}: {}", path.display(), e)))?;
  Ok(if magic.get(..2) == Some(b"JM") { 4 } else { 0 })
}

/// The archive of a module file (`jmods/<module>.jmod`).
pub(crate) fn open_jmod(path: &Path) -> Result<zip::ZipArchive<OffsetFile>> {
  JmodContextSource::open_archive(path, jmod_base(path)?)
}

impl JmodContextSource {
  pub fn open(path: &Path) -> Result<Self> {
    let base = jmod_base(path)?;
    let archive = Self::open_archive(path, base)?;
    let module = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    Ok(JmodContextSource { name: format!("module {}", module), path: path.to_path_buf(), base, archive: Mutex::new(Some(archive)) })
  }

  fn open_archive(path: &Path, base: u64) -> Result<zip::ZipArchive<OffsetFile>> {
    let file = OffsetFile::open(path, base).map_err(|e| DecompError::io(format!("{}: {}", path.display(), e)))?;
    zip::ZipArchive::new(file).map_err(|e| DecompError::io(format!("Invalid module archive {}: {}", path.display(), e)))
  }
}

impl ContextSource for JmodContextSource {
  fn name(&self) -> String {
    self.name.clone()
  }

  fn entries(&self) -> Result<Entries> {
    let mut entries = Entries::default();
    // the archive is not kept: the entries of a library are listed once (see `ContextUnit::entries`)
    let archive = match self.archive.lock()?.take() {
      Some(a) => a,
      None => Self::open_archive(&self.path, self.base)?,
    };
    for name in archive.file_names().filter_map(|n| n.ok()) {
      let name = match name.strip_prefix(CLASSES_PREFIX) {
        Some(n) => n,
        None => continue,
      };
      if let Some(d) = name.strip_suffix('/') {
        entries.directories.push(d.to_string());
      } else if let Some(c) = name.strip_suffix(".class") {
        entries.classes.push(Entry::at_base(c));
      } else {
        entries.others.push(Entry::at_base(name));
      }
    }
    Ok(entries)
  }

  fn get_bytes(&self, resource: &str) -> Result<Option<Vec<u8>>> {
    let mut guard = self.archive.lock()?;
    let zip = match guard.as_mut() {
      Some(z) => z,
      None => guard.insert(Self::open_archive(&self.path, self.base)?),
    };
    let mut entry = match zip.by_name(&format!("{}{}", CLASSES_PREFIX, resource)) {
      Ok(e) => e,
      Err(zip::result::ZipError::FileNotFound) => return Ok(None),
      Err(e) => return Err(DecompError::io(format!("{}!{}: {}", self.name, resource, e))),
    };
    let mut buf = Vec::new();
    entry.read_to_end(&mut buf).map_err(|e| DecompError::io(format!("{}!{}: {}", self.name, resource, e)))?;
    Ok(Some(buf))
  }
}

/// The Java home of the current runtime (`JAVA_HOME`).
pub fn current_java_home() -> Option<PathBuf> {
  std::env::var_os("JAVA_HOME").map(PathBuf::from)
}

/// The Java runtime built into the decompiler (see [`runtime_pack`]): its classes are found by
/// name in the pack (they are not listed).
pub struct BuiltInRuntimeSource {
  pack: &'static RuntimePack,
}

impl ContextSource for BuiltInRuntimeSource {
  fn name(&self) -> String {
    format!("Java runtime {} (built in)", self.pack.version())
  }

  fn entries(&self) -> Result<Entries> {
    Ok(Entries::default())
  }

  fn finds_classes_by_name(&self) -> bool {
    true
  }

  fn has_class(&self, class_name: &str) -> Result<bool> {
    Ok(self.pack.contains(class_name))
  }

  fn get_class_bytes(&self, class_name: &str) -> Result<Option<Vec<u8>>> {
    self.pack.class_bytes(class_name)
  }

  fn get_bytes(&self, resource: &str) -> Result<Option<Vec<u8>>> {
    match resource.strip_suffix(crate::structs::source::CLASS_SUFFIX) {
      Some(class_name) => self.pack.class_bytes(class_name),
      None => Ok(None),
    }
  }
}

/// `JrtFinder.addRuntime(ctx)` (current runtime): the runtime built into the decompiler (or,
/// without one, the runtime at `JAVA_HOME`).
pub fn add_current_runtime(ctx: &StructContext) {
  if let Some(pack) = runtime_pack::built_in() {
    if let Err(e) = ctx.add_space(Arc::new(BuiltInRuntimeSource { pack }), false) {
      decompiler_context::log_err("Failed to add the built-in java runtime", Severity::Error, &e);
    }
    return;
  }
  match current_java_home() {
    Some(home) => add_runtime(ctx, &home),
    None => decompiler_context::log("Failed to open current java runtime for inspection: JAVA_HOME is not set", Severity::Error),
  }
}

/// `JrtFinder.addRuntime(ctx, javaHome)`
pub fn add_runtime(ctx: &StructContext, java_home: &Path) {
  let jmods = java_home.join("jmods");
  if jmods.is_dir() {
    // Java 9+
    let mut files: Vec<PathBuf> = match std::fs::read_dir(&jmods) {
      Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().map(|x| x == "jmod").unwrap_or(false)).collect(),
      Err(e) => {
        decompiler_context::log_err(&format!("Failed to open java runtime at {}", java_home.display()), Severity::Error, &DecompError::io(e.to_string()));
        return;
      }
    };
    files.sort();
    for f in files {
      match JmodContextSource::open(&f) {
        Ok(src) => {
          if let Err(e) = ctx.add_space(Arc::new(src), false) {
            decompiler_context::log_err(&format!("Failed to add module {}", f.display()), Severity::Error, &e);
          }
        }
        Err(e) => decompiler_context::log_err(&format!("Failed to open module {}", f.display()), Severity::Error, &e),
      }
    }
    return;
  } else if java_home.exists() {
    // legacy runtime, add all jars from the lib and jre/lib folders
    let mut any_added = false;
    let mut jrt: Vec<PathBuf> = Vec::new();
    for dir in [java_home.join("jre").join("lib"), java_home.join("lib")] {
      if let Ok(rd) = std::fs::read_dir(&dir) {
        jrt.extend(rd.filter_map(|e| e.ok().map(|e| e.path())));
      }
    }
    for lib in jrt {
      if lib.is_file() && lib.file_name().map(|n| n.to_string_lossy().ends_with(".jar")).unwrap_or(false) {
        match JarContextSource::new(&lib) {
          Ok(src) => {
            if ctx.add_space(Arc::new(src), false).is_ok() {
              any_added = true;
            }
          }
          Err(e) => decompiler_context::log_err(&format!("Failed to open {}", lib.display()), Severity::Error, &e),
        }
      }
    }
    if any_added {
      return;
    }
  }

  // does not exist
  decompiler_context::log(&format!("Unable to detect a java runtime at {}", java_home.display()), Severity::Error);
}

/// `ClasspathScanner.addAllClasspath(ctx)`.
///
/// A native process has no `java.class.path`; its closest equivalent is the `CLASSPATH`
/// environment variable (which the JVM itself falls back to). The system modules
/// (`addAllModulePath`) are those of the current runtime.
pub fn add_all_classpath(ctx: &StructContext) -> Result<()> {
  let mut found: foldhash::HashSet<PathBuf> = <foldhash::HashSet<_> as foldhash::HashSetExt>::new();
  if let Some(class_path) = std::env::var_os("CLASSPATH") {
    for file in std::env::split_paths(&class_path) {
      let absolute = std::path::absolute(&file).unwrap_or_else(|_| file.clone());
      if found.contains(&absolute) {
        continue;
      }
      let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
      if file.exists() && (name.ends_with(".class") || name.ends_with(".jar")) {
        decompiler_context::log(&format!("Adding File to context from classpath: {}", file.display()), Severity::Info);
        let source = crate::fernflower::fernflower::open_source(&file).map_err(|e| {
          let kind = if crate::structs::source::is_jar_file(&file) { "Invalid archive" } else { "Invalid file" };
          let message = format!("{} {}", kind, file.display());
          decompiler_context::log_err(&message, Severity::Error, &e);
          DecompError::io(format!("{message}: {}", e.summary()))
        })?;
        ctx.add_space(source, false)?;
        found.insert(absolute);
      }
    }
  }
  add_current_runtime(ctx);
  Ok(())
}
