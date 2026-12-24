//! Result savers of the console front end: `DirectoryResultSaver`, `SingleFileSaver`,
//! `ConsoleFileSaver` and the legacy saving of `ConsoleDecompiler`.

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::fernflower::extern_::result_saver::{get_code_line_data, ResultSaver};
// output is written like `String.getBytes(UTF_8)` (lone surrogates become `?`)
use crate::util::java_chars::to_java_utf8;

const MANIFEST: &str = "META-INF/MANIFEST.MF";

fn io_err(context: &str, e: impl std::fmt::Display) -> DecompError {
  DecompError::io(format!("{}: {}", context, e))
}

/// `ZipFileCache`: source archives stay open while entries are copied (opening an archive reads its
/// whole central directory, which would make copying all entries quadratic).
#[derive(Default)]
struct ZipCache {
  open: Mutex<HashMap<String, zip::ZipArchive<File>>>,
}

impl ZipCache {
  fn read_entry(&self, source: &str, entry_name: &str) -> Result<Option<Vec<u8>>> {
    let mut open = self.open.lock()?;
    if !open.contains_key(source) {
      let file = File::open(source).map_err(|e| io_err(source, e))?;
      let zip = zip::ZipArchive::new(file).map_err(|e| io_err(source, e))?;
      open.insert(source.to_string(), zip);
    }
    let zip = open.get_mut(source).ok_or_else(|| DecompError::illegal_state("zip cache entry missing"))?;
    let mut entry = match zip.by_name(entry_name) {
      Ok(e) => e,
      Err(zip::result::ZipError::FileNotFound) => return Ok(None),
      Err(e) => return Err(io_err(source, e)),
    };
    let mut buf = Vec::new();
    entry.read_to_end(&mut buf).map_err(|e| io_err(source, e))?;
    Ok(Some(buf))
  }
}

type ZipOut = zip::ZipWriter<File>;

fn entry_options(mapping: Option<&[i32]>) -> zip::write::FullFileOptions<'static, 'static> {
  let mut options = zip::write::FullFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
  if decompiler_context::get_option(prefs::DUMP_CODE_LINES) {
    if let Some(data) = get_code_line_data(mapping) {
      if let Some(payload) = data.get(4..) {
        // the header id (0x4646) and the length are written by the zip library
        let _ = options.add_extra_field(0x4646, payload, false);
      }
    }
  }
  options
}

fn write_entry(out: &mut ZipOut, entry_name: &str, content: Option<&[u8]>, mapping: Option<&[i32]>) -> Result<()> {
  out.start_file(entry_name, entry_options(mapping)).map_err(|e| io_err(entry_name, e))?;
  if let Some(c) = content {
    out.write_all(c).map_err(|e| io_err(entry_name, e))?;
  }
  Ok(())
}

// ----------------------------------------------------------------------------
// DirectoryResultSaver
// ----------------------------------------------------------------------------

/// `DirectoryResultSaver`: writes all output into a directory.
pub struct DirectoryResultSaver {
  root: PathBuf,
  zips: ZipCache,
  /// The directories this saver created already (the classes of a package share one).
  created_dirs: Mutex<HashSet<PathBuf>>,
}

impl DirectoryResultSaver {
  pub fn new(root: &Path) -> Self {
    DirectoryResultSaver { root: root.to_path_buf(), zips: ZipCache::default(), created_dirs: Mutex::new(HashSet::new()) }
  }

  fn write_file(&self, path: &Path, content: &str) -> Result<()> {
    self.create_parent(path)?;
    std::fs::write(path, to_java_utf8(content).as_bytes()).map_err(|e| DecompError::io(format!("Failed to save class {}: {}", path.display(), e)))
  }

  /// Creates the directory of `path` (once).
  fn create_parent(&self, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
      let known = self.created_dirs.lock().map(|d| d.contains(parent)).unwrap_or(false);
      if !known {
        std::fs::create_dir_all(parent).map_err(|e| io_err(&parent.display().to_string(), e))?;
        if let Ok(mut d) = self.created_dirs.lock() {
          d.insert(parent.to_path_buf());
        }
      }
    }
    Ok(())
  }
}

impl ResultSaver for DirectoryResultSaver {
  fn save_folder(&self, path: &str) -> Result<()> {
    let p = self.root.join(path);
    std::fs::create_dir_all(&p).map_err(|e| DecompError::io(format!("Failed to save directory {}: {}", p.display(), e)))
  }

  fn copy_file(&self, source: &str, _path: &str, entry_name: &str) -> Result<()> {
    let target = self.root.join(entry_name);
    if let Some(parent) = target.parent() {
      let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::copy(source, &target) {
      decompiler_context::log_err(&format!("Cannot copy {} to {}", source, entry_name), Severity::Error, &io_err(source, e));
    }
    Ok(())
  }

  fn save_class_file(&self, path: &str, _qualified_name: &str, entry_name: &str, content: &str, _mapping: Option<&[i32]>) -> Result<()> {
    self.write_file(&self.root.join(path).join(entry_name), content)
  }

  fn create_archive(&self, _path: &str, _archive_name: &str, _manifest: Option<&[u8]>) -> Result<()> {
    Ok(())
  }

  fn save_dir_entry(&self, _path: &str, _archive_name: &str, entry_name: &str) -> Result<()> {
    let p = self.root.join(entry_name);
    std::fs::create_dir_all(&p).map_err(|e| DecompError::io(format!("Failed to save directory {}: {}", p.display(), e)))
  }

  fn copy_entry(&self, source: &str, _path: &str, _archive_name: &str, entry: &str) -> Result<()> {
    match self.zips.read_entry(source, entry) {
      Ok(Some(data)) => {
        let target = self.root.join(entry);
        if let Some(parent) = target.parent() {
          let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(&target, data) {
          decompiler_context::log_err(&format!("Cannot copy entry {} from {}", entry, source), Severity::Error, &io_err(entry, e));
        }
      }
      Ok(None) => {}
      Err(e) => decompiler_context::log_err(&format!("Cannot copy entry {} from {}", entry, source), Severity::Error, &e),
    }
    Ok(())
  }

  fn save_class_entry(&self, _path: &str, _archive_name: &str, _qualified_name: &str, entry_name: &str, content: &str, _mapping: Option<&[i32]>) -> Result<()> {
    self.write_file(&self.root.join(entry_name), content)
  }

  fn close_archive(&self, _path: &str, _archive_name: &str) -> Result<()> {
    Ok(())
  }

  // every class is a file of its own
  fn concurrent_class_saves(&self) -> bool {
    true
  }

  fn save_entry(&self, entry_name: &str, data: &[u8]) -> Result<()> {
    let target = self.root.join(entry_name);
    if let Err(e) = self.create_parent(&target).and_then(|()| std::fs::write(&target, data).map_err(|e| io_err(entry_name, e))) {
      decompiler_context::log_err(&format!("Cannot save {}", target.display()), Severity::Error, &e);
    }
    Ok(())
  }
}

// ----------------------------------------------------------------------------
// SingleFileSaver
// ----------------------------------------------------------------------------

struct SingleFileState {
  output: Option<ZipOut>,
  is_jar: bool,
  entries: HashSet<String>,
}

/// `SingleFileSaver`: writes all output into one archive.
pub struct SingleFileSaver {
  target: PathBuf,
  state: Mutex<SingleFileState>,
  zips: ZipCache,
}

impl SingleFileSaver {
  pub fn new(target: &Path) -> Result<Self> {
    if target.is_dir() {
      return Err(DecompError::illegal_state(format!(
        "Trying to save {} as a file but there's a directory there already!",
        target.display()
      )));
    }
    Ok(SingleFileSaver {
      target: target.to_path_buf(),
      state: Mutex::new(SingleFileState { output: None, is_jar: false, entries: HashSet::new() }),
      zips: ZipCache::default(),
    })
  }

  fn check_entry(&self, state: &mut SingleFileState, entry_name: &str) -> bool {
    let added = state.entries.insert(entry_name.to_string());
    if !added {
      decompiler_context::log(&format!("Zip entry {} already exists in {}", entry_name, self.target.display()), Severity::Warn);
    }
    added
  }
}

impl ResultSaver for SingleFileSaver {
  fn save_folder(&self, _path: &str) -> Result<()> {
    Ok(())
  }

  fn copy_file(&self, source: &str, _path: &str, entry_name: &str) -> Result<()> {
    let mut state = self.state.lock()?;
    if !self.check_entry(&mut state, entry_name) {
      return Ok(());
    }
    let res = std::fs::read(source).map_err(|e| io_err(source, e)).and_then(|data| match state.output.as_mut() {
      Some(out) => write_entry(out, entry_name, Some(&data), None),
      None => Ok(()),
    });
    if let Err(e) = res {
      decompiler_context::log_err(&format!("Cannot write entry {} to {}", entry_name, self.target.display()), Severity::Error, &e);
    }
    Ok(())
  }

  fn save_class_file(&self, _path: &str, _qualified_name: &str, entry_name: &str, content: &str, _mapping: Option<&[i32]>) -> Result<()> {
    let mut state = self.state.lock()?;
    if !self.check_entry(&mut state, entry_name) {
      return Ok(());
    }
    if let Some(out) = state.output.as_mut() {
      if let Err(e) = write_entry(out, entry_name, Some(to_java_utf8(content).as_bytes()), None) {
        decompiler_context::log_err(&format!("Cannot write entry {} to {}", entry_name, self.target.display()), Severity::Error, &e);
      }
    }
    Ok(())
  }

  fn create_archive(&self, _path: &str, _archive_name: &str, manifest: Option<&[u8]>) -> Result<()> {
    let mut state = self.state.lock()?;
    if state.output.is_some() {
      return Err(DecompError::unsupported("Attempted to write multiple archives at the same time"));
    }
    let res = File::create(&self.target).map_err(|e| io_err(&self.target.display().to_string(), e)).and_then(|f| {
      let mut out = zip::ZipWriter::new(f);
      if let Some(m) = manifest {
        // JarOutputStream writes the manifest first
        write_entry(&mut out, MANIFEST, Some(m), None)?;
      }
      Ok(out)
    });
    match res {
      Ok(out) => {
        state.is_jar = manifest.is_some();
        state.output = Some(out);
      }
      Err(e) => decompiler_context::log_err(&format!("Cannot create archive {}", self.target.display()), Severity::Error, &e),
    }
    Ok(())
  }

  fn save_dir_entry(&self, _path: &str, _archive_name: &str, _entry_name: &str) -> Result<()> {
    //    saveClassEntry(path, archiveName, null, entryName, null);
    Ok(())
  }

  fn copy_entry(&self, source: &str, _path: &str, _archive_name: &str, entry: &str) -> Result<()> {
    let mut state = self.state.lock()?;
    if !self.check_entry(&mut state, entry) {
      return Ok(());
    }
    let is_jar = state.is_jar;
    let res = self.zips.read_entry(source, entry).and_then(|data| match data {
      Some(_) if is_jar && entry == MANIFEST => Ok(()),
      Some(data) => match state.output.as_mut() {
        Some(out) => write_entry(out, entry, Some(&data), None),
        None => Ok(()),
      },
      None => Ok(()),
    });
    if let Err(e) = res {
      decompiler_context::log_err(&format!("Cannot copy entry {} from {} to {}", entry, source, self.target.display()), Severity::Error, &e);
    }
    Ok(())
  }

  fn save_class_entry(&self, _path: &str, _archive_name: &str, _qualified_name: &str, entry_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()> {
    let mut state = self.state.lock()?;
    if !self.check_entry(&mut state, entry_name) {
      return Ok(());
    }
    if let Some(out) = state.output.as_mut() {
      if let Err(e) = write_entry(out, entry_name, Some(to_java_utf8(content).as_bytes()), mapping) {
        decompiler_context::log_err(&format!("Cannot write entry {} to {}", entry_name, self.target.display()), Severity::Error, &e);
      }
    }
    Ok(())
  }

  fn close_archive(&self, _path: &str, _archive_name: &str) -> Result<()> {
    let mut state = self.state.lock()?;
    if let Some(out) = state.output.take() {
      state.entries.clear();
      if out.finish().is_err() {
        decompiler_context::log(&format!("Cannot close {}", self.target.display()), Severity::Warn);
      }
    }
    Ok(())
  }

  fn save_entry(&self, entry_name: &str, data: &[u8]) -> Result<()> {
    let mut state = self.state.lock()?;
    if !self.check_entry(&mut state, entry_name) {
      return Ok(());
    }
    if let Some(out) = state.output.as_mut() {
      if let Err(e) = write_entry(out, entry_name, Some(data), None) {
        decompiler_context::log_err(&format!("Cannot write entry {} to {}", entry_name, self.target.display()), Severity::Error, &e);
      }
    }
    Ok(())
  }
}

// ----------------------------------------------------------------------------
// ConsoleFileSaver
// ----------------------------------------------------------------------------

/// `ConsoleFileSaver`: "saves" a file to the standard out console.
#[derive(Default)]
pub struct ConsoleFileSaver;

impl ConsoleFileSaver {
  fn print(entry_name: &str, content: &str) {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = writeln!(lock, "==== {} ====", entry_name);
    let _ = writeln!(lock, "{}", to_java_utf8(content));
  }
}

impl ResultSaver for ConsoleFileSaver {
  fn save_folder(&self, _path: &str) -> Result<()> {
    Ok(())
  }

  fn copy_file(&self, _source: &str, _path: &str, _entry_name: &str) -> Result<()> {
    Ok(())
  }

  fn save_class_file(&self, _path: &str, _qualified_name: &str, entry_name: &str, content: &str, _mapping: Option<&[i32]>) -> Result<()> {
    Self::print(entry_name, content);
    Ok(())
  }

  fn create_archive(&self, _path: &str, _archive_name: &str, _manifest: Option<&[u8]>) -> Result<()> {
    Ok(())
  }

  fn save_dir_entry(&self, _path: &str, _archive_name: &str, _entry_name: &str) -> Result<()> {
    Ok(())
  }

  fn copy_entry(&self, _source: &str, _path: &str, _archive_name: &str, _entry: &str) -> Result<()> {
    Ok(())
  }

  fn save_class_entry(&self, _path: &str, _archive_name: &str, _qualified_name: &str, entry_name: &str, content: &str, _mapping: Option<&[i32]>) -> Result<()> {
    Self::print(entry_name, content);
    Ok(())
  }

  fn close_archive(&self, _path: &str, _archive_name: &str) -> Result<()> {
    Ok(())
  }
}

// ----------------------------------------------------------------------------
// ConsoleDecompiler (legacy saving)
// ----------------------------------------------------------------------------

/// The `IResultSaver` implementation of `ConsoleDecompiler` (legacy saving): plain files are
/// written below the destination directory, archives are recreated there.
pub struct LegacyConsoleSaver {
  root: PathBuf,
  archives: Mutex<HashMap<String, ZipOut>>,
  archive_entries: Mutex<HashMap<String, HashSet<String>>>,
  /// `openZips`
  zips: ZipCache,
}

impl LegacyConsoleSaver {
  pub fn new(root: &Path) -> Self {
    LegacyConsoleSaver {
      root: root.to_path_buf(),
      archives: Mutex::new(HashMap::new()),
      archive_entries: Mutex::new(HashMap::new()),
      zips: ZipCache::default(),
    }
  }

  fn absolute(&self, path: &str) -> PathBuf {
    let p = self.root.join(path);
    std::path::absolute(&p).unwrap_or(p)
  }

  fn archive_key(&self, path: &str, archive_name: &str) -> String {
    self.absolute(path).join(archive_name).to_string_lossy().to_string()
  }

  fn check_entry(&self, entry_name: &str, file: &str) -> Result<bool> {
    let mut map = self.archive_entries.lock()?;
    let set = map.entry(file.to_string()).or_default();
    let added = set.insert(entry_name.to_string());
    if !added {
      decompiler_context::log(&format!("Zip entry {} already exists in {}", entry_name, file), Severity::Warn);
    }
    Ok(added)
  }
}

impl ResultSaver for LegacyConsoleSaver {
  fn save_folder(&self, path: &str) -> Result<()> {
    let dir = self.absolute(path);
    if std::fs::create_dir_all(&dir).is_err() && !dir.is_dir() {
      return Err(DecompError::runtime(format!("Cannot create directory {}", dir.display())));
    }
    Ok(())
  }

  fn copy_file(&self, source: &str, path: &str, entry_name: &str) -> Result<()> {
    let target = self.absolute(path).join(entry_name);
    if let Some(parent) = target.parent() {
      let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::copy(source, &target) {
      decompiler_context::log_err(&format!("Cannot copy {} to {}", source, entry_name), Severity::Error, &io_err(source, e));
    }
    Ok(())
  }

  fn save_class_file(&self, path: &str, _qualified_name: &str, entry_name: &str, content: &str, _mapping: Option<&[i32]>) -> Result<()> {
    let file = self.absolute(path).join(entry_name);
    if let Some(parent) = file.parent() {
      let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(&file, to_java_utf8(content).as_bytes()) {
      decompiler_context::log_err(&format!("Cannot write class file {}", file.display()), Severity::Error, &io_err(&file.display().to_string(), e));
    }
    Ok(())
  }

  fn create_archive(&self, path: &str, archive_name: &str, manifest: Option<&[u8]>) -> Result<()> {
    let file = self.absolute(path).join(archive_name);
    let res = File::create(&file).map_err(|e| io_err(&file.display().to_string(), e)).and_then(|f| {
      let mut out = zip::ZipWriter::new(f);
      if let Some(m) = manifest {
        // JarOutputStream writes the manifest first
        write_entry(&mut out, MANIFEST, Some(m), None)?;
      }
      Ok(out)
    });
    match res {
      Ok(out) => {
        self.archives.lock()?.insert(file.to_string_lossy().to_string(), out);
      }
      Err(e) => decompiler_context::log_err(&format!("Cannot create archive {}", file.display()), Severity::Error, &e),
    }
    Ok(())
  }

  fn save_dir_entry(&self, path: &str, archive_name: &str, entry_name: &str) -> Result<()> {
    let mut entry_name = entry_name.to_string();
    if !entry_name.ends_with('/') {
      entry_name.push('/');
    }
    let file = self.archive_key(path, archive_name);
    if !self.check_entry(&entry_name, &file)? {
      return Ok(());
    }
    // (`saveClassEntry(path, archiveName, null, entryName, null)`)
    if let Some(out) = self.archives.lock()?.get_mut(&file) {
      if let Err(e) = write_entry(out, &entry_name, None, None) {
        decompiler_context::log_err(&format!("Cannot write entry {} to {}", entry_name, file), Severity::Error, &e);
      }
    }
    Ok(())
  }

  fn copy_entry(&self, source: &str, path: &str, archive_name: &str, entry: &str) -> Result<()> {
    let file = self.archive_key(path, archive_name);
    if !self.check_entry(entry, &file)? {
      return Ok(());
    }
    let res = match self.zips.read_entry(source, entry) {
      Ok(Some(data)) => match self.archives.lock()?.get_mut(&file) {
        Some(out) => write_entry(out, entry, Some(&data), None),
        None => Ok(()),
      },
      Ok(None) => Ok(()),
      Err(e) => Err(e),
    };
    if let Err(e) = res {
      decompiler_context::log_err(&format!("Cannot copy entry {} from {} to {}", entry, source, file), Severity::Error, &e);
    }
    Ok(())
  }

  fn save_class_entry(&self, path: &str, archive_name: &str, _qualified_name: &str, entry_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()> {
    let file = self.archive_key(path, archive_name);
    if !self.check_entry(entry_name, &file)? {
      return Ok(());
    }
    if let Some(out) = self.archives.lock()?.get_mut(&file) {
      if let Err(e) = write_entry(out, entry_name, Some(to_java_utf8(content).as_bytes()), mapping) {
        decompiler_context::log_err(&format!("Cannot write entry {} to {}", entry_name, file), Severity::Error, &e);
      }
    }
    Ok(())
  }

  fn close_archive(&self, path: &str, archive_name: &str) -> Result<()> {
    let file = self.archive_key(path, archive_name);
    self.archive_entries.lock()?.remove(&file);
    // Can be null if saving out of directory context
    if let Some(out) = self.archives.lock()?.remove(&file) {
      if out.finish().is_err() {
        decompiler_context::log(&format!("Cannot close {}", file), Severity::Warn);
      }
    }
    Ok(())
  }

  fn is_console_decompiler(&self) -> bool {
    true
  }
}
