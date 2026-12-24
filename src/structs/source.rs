//! Ports of `IContextSource` (with `Entries` / `Entry`), `DirectoryContextSource`,
//! `JarContextSource` and `SingleFileContextSource`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::result_saver::{OutputSink, ResultSaver};

pub const CLASS_SUFFIX: &str = ".class";
pub const MANIFEST: &str = "META-INF/MANIFEST.MF";
pub(crate) const ABSTRACT_PARAMETER_NAMES: &str = "fernflower_abstract_parameter_names.txt";

/// An entry in a context unit, which may be a multirelease variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
  pub base_path: String,
  /// Multirelease target version, or [`Entry::BASE_VERSION`].
  pub multirelease: i32,
}

impl Entry {
  pub const BASE_VERSION: i32 = -1;
  const MULTIRELEASE_PREFIX: &'static str = "META-INF/versions/";

  /// `Entry.parse`: parses a raw jar path, detecting multirelease resources.
  pub fn parse(path: &str) -> Entry {
    if let Some(rest) = path.strip_prefix(Self::MULTIRELEASE_PREFIX) {
      if let Some(next_slash) = rest.find('/') {
        let version = rest.get(..next_slash).unwrap_or("");
        if let Ok(v) = version.parse::<i32>() {
          if v >= 9 {
            return Entry { base_path: rest.get(next_slash..).unwrap_or("").to_string(), multirelease: v };
          }
        }
      }
    }
    Entry::at_base(path)
  }

  pub fn at_base(path: &str) -> Entry {
    Entry { base_path: path.to_string(), multirelease: Self::BASE_VERSION }
  }

  pub fn path(&self) -> String {
    if self.multirelease == Self::BASE_VERSION {
      self.base_path.clone()
    } else {
      format!("{}{}/{}", Self::MULTIRELEASE_PREFIX, self.multirelease, self.base_path)
    }
  }
}

/// All entries in a context unit.
#[derive(Default)]
pub struct Entries {
  pub classes: Vec<Entry>,
  pub directories: Vec<String>,
  pub others: Vec<Entry>,
  pub child_contexts: Vec<Arc<dyn ContextSource>>,
}

/// `IContextSource`
pub trait ContextSource: Send + Sync {
  /// A human-readable name to identify this context source.
  fn name(&self) -> String;

  /// A listing of all entries in this context unit.
  fn entries(&self) -> Result<Entries>;

  /// Entries needed to register the source as a library: classes, child sources and abstract
  /// parameter metadata. Output directories and other resources may be omitted.
  fn library_entries(&self) -> Result<Entries> {
    self.entries()
  }

  /// Whether this source is lazy (may return empty entries).
  fn is_lazy(&self) -> bool {
    false
  }

  fn has_class(&self, class_name: &str) -> Result<bool> {
    Ok(self.get_class_bytes(class_name)?.is_some())
  }

  /// Does the source find its classes by name itself (with [`ContextSource::has_class`])? Its
  /// classes are then not listed (see `StructContext`).
  fn finds_classes_by_name(&self) -> bool {
    false
  }

  fn get_class_bytes(&self, class_name: &str) -> Result<Option<Vec<u8>>> {
    self.get_bytes(&format!("{}{}", class_name, CLASS_SUFFIX))
  }

  /// Contents of a resource, `None` if it does not exist.
  fn get_bytes(&self, resource: &str) -> Result<Option<Vec<u8>>>;

  /// Creates a sink that can write the decompiled output of this source.
  fn create_output_sink(&self, _saver: Arc<dyn ResultSaver>) -> Option<Box<dyn OutputSink>> {
    None
  }
}

// ---------------------------------------------------------------------------
// DirectoryContextSource
// ---------------------------------------------------------------------------

pub struct DirectoryContextSource {
  base_directory: PathBuf,
}

impl DirectoryContextSource {
  pub fn new(base_directory: &Path) -> Self {
    let abs = std::path::absolute(base_directory).unwrap_or_else(|_| base_directory.to_path_buf());
    DirectoryContextSource { base_directory: abs }
  }

  fn relativize(&self, current: &Path) -> String {
    let rel = current.strip_prefix(&self.base_directory).map(|p| p.to_path_buf()).unwrap_or_default();
    rel.to_string_lossy().replace('\\', "/")
  }

  fn collect_entries(&self, current: &Path, entries: &mut Entries) -> Result<()> {
    let relative_path = self.relativize(current);
    if current.is_dir() {
      entries.directories.push(relative_path);
      // `File.listFiles()` order: the order of the file system (both use the OS directory listing,
      // e.g. FindFirstFile/FindNextFile on Windows, readdir elsewhere). It is significant, e.g. for
      // the numbering of renamed identifiers.
      let children: Vec<PathBuf> = std::fs::read_dir(current)
        .map_err(|e| DecompError::io(format!("{}: {}", current.display(), e)))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
      for child in children {
        self.collect_entries(&child, entries)?;
      }
    } else if let Some(stripped) = relative_path.strip_suffix(CLASS_SUFFIX) {
      entries.classes.push(Entry::at_base(stripped));
    } else if relative_path.ends_with(".jar") || relative_path.ends_with(".zip") {
      let parent = current.parent().map(|p| p.to_path_buf()).unwrap_or_default();
      let relative_to = parent
        .strip_prefix(&self.base_directory)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
      let relative_to = if relative_to.is_empty() { String::new() } else { format!("/{}", relative_to) };
      let child = JarContextSource::with_relative_path(current, &relative_to)?;
      entries.child_contexts.push(Arc::new(child));
    } else {
      entries.others.push(Entry::at_base(&relative_path));
    }
    Ok(())
  }
}

impl ContextSource for DirectoryContextSource {
  fn name(&self) -> String {
    format!("directory {}", self.base_directory.display())
  }

  fn entries(&self) -> Result<Entries> {
    let mut entries = Entries::default();
    self.collect_entries(&self.base_directory.clone(), &mut entries)?;
    Ok(entries)
  }

  fn get_bytes(&self, resource: &str) -> Result<Option<Vec<u8>>> {
    let target = self.base_directory.join(resource);
    if !target.is_file() {
      return Ok(None);
    }
    std::fs::read(&target).map(Some).map_err(|e| DecompError::io(format!("{}: {}", target.display(), e)))
  }

  fn create_output_sink(&self, saver: Arc<dyn ResultSaver>) -> Option<Box<dyn OutputSink>> {
    Some(Box::new(DirectorySink { base: self.base_directory.clone(), saver }))
  }
}

struct DirectorySink {
  base: PathBuf,
  saver: Arc<dyn ResultSaver>,
}

impl OutputSink for DirectorySink {
  fn begin(&mut self) -> Result<()> {
    // FIXME: ugly but needs to exist for folder->jar saving to work properly
    if !self.saver.is_console_decompiler() {
      self.saver.create_archive(&self.base.to_string_lossy(), "", None)?;
    }
    self.saver.save_folder("")
  }

  fn accept_class(&mut self, qualified_name: &str, file_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()> {
    self.saver.save_class_file("", qualified_name, file_name, content, mapping)
  }

  fn concurrent_classes(&self) -> bool {
    self.saver.concurrent_class_saves()
  }

  fn accept_class_shared(&self, qualified_name: &str, file_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()> {
    self.saver.save_class_file("", qualified_name, file_name, content, mapping)
  }

  fn accept_directory(&mut self, directory: &str) -> Result<()> {
    self.saver.save_folder(directory)
  }

  fn accept_other(&mut self, path: &str) -> Result<()> {
    self.accept_other_shared(path)
  }

  fn accept_other_shared(&self, path: &str) -> Result<()> {
    let source = self.base.join(path);
    self.saver.copy_file(&source.to_string_lossy(), "", path)
  }

  fn close(&mut self) -> Result<()> {
    let name = self.base.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    self.saver.close_archive("", &format!("{}.jar", name))
  }
}

// ---------------------------------------------------------------------------
// JarContextSource
// ---------------------------------------------------------------------------

/// A file that is opened again for every copy: copies of an archive read independently (the
/// archive metadata is shared by the copies). It may read a part of the file only (an archive
/// stored in an archive, see [`JarContextSource::nested`]): its positions are then those in the part.
pub(crate) struct ReopenedFile {
  path: PathBuf,
  file: Option<File>,
  /// The part of the file: its start and length (`None`: all of it).
  range: Option<(u64, u64)>,
  /// The position in `range`.
  pos: u64,
}

impl Clone for ReopenedFile {
  fn clone(&self) -> Self {
    ReopenedFile { path: self.path.clone(), file: File::open(&self.path).ok(), range: self.range, pos: 0 }
  }
}

impl ReopenedFile {
  pub(crate) fn open(path: PathBuf, range: Option<(u64, u64)>) -> Result<Self> {
    let file = File::open(&path).map_err(|e| DecompError::io(format!("{}: {}", path.display(), e)))?;
    Ok(ReopenedFile { path, file: Some(file), range, pos: 0 })
  }

  fn file(&mut self) -> std::io::Result<&mut File> {
    self.file.as_mut().ok_or_else(|| std::io::Error::other(format!("{} could not be opened again", self.path.display())))
  }
}

impl Read for ReopenedFile {
  fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
    let Some((start, length)) = self.range else {
      return self.file()?.read(buf);
    };
    let remaining = usize::try_from(length.saturating_sub(self.pos)).unwrap_or(usize::MAX);
    let Some(part) = buf.get_mut(..remaining.min(buf.len())) else {
      return Ok(0);
    };
    if part.is_empty() {
      return Ok(0);
    }
    let at = start.saturating_add(self.pos);
    let file = self.file()?;
    file.seek(SeekFrom::Start(at))?;
    let read = file.read(part)?;
    self.pos += read as u64;
    Ok(read)
  }
}

impl Seek for ReopenedFile {
  fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
    let Some((_, length)) = self.range else {
      return self.file()?.seek(pos);
    };
    let target = match pos {
      SeekFrom::Start(p) => Some(p),
      SeekFrom::End(d) => length.checked_add_signed(d),
      SeekFrom::Current(d) => self.pos.checked_add_signed(d),
    };
    let target = target.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before the start of the archive"))?;
    self.pos = target;
    Ok(target)
  }
}

pub struct JarContextSource {
  relative_path: String,
  jar_file: PathBuf,
  /// The entry of `jar_file` this archive is stored in (see [`JarContextSource::nested`]).
  nested_in: Option<String>,
  archive: zip::ZipArchive<ReopenedFile>,
  /// Copies of `archive` not in use: the entries are read by several threads at a time.
  readers: Mutex<Vec<zip::ZipArchive<ReopenedFile>>>,
  names: Vec<String>,
}

impl JarContextSource {
  pub fn new(archive: &Path) -> Result<Self> {
    Self::with_relative_path(archive, "")
  }

  pub fn with_relative_path(archive: &Path, relative_path: &str) -> Result<Self> {
    let file = File::open(archive).map_err(|e| DecompError::io(format!("{}: {}", archive.display(), e)))?;
    let abs = std::path::absolute(archive).unwrap_or_else(|_| archive.to_path_buf());
    let file = ReopenedFile { path: abs, file: Some(file), range: None, pos: 0 };
    let mut source = Self::open(file, None, &archive.display().to_string())?;
    source.relative_path = relative_path.to_string();
    Ok(source)
  }

  /// The archive stored uncompressed as the entry `entry` of the archive `archive`, its bytes at
  /// `start` (`length` of them): read where it is, without a copy (Spring Boot stores the jars of
  /// an executable jar so).
  pub fn nested(archive: &Path, entry: &str, start: u64, length: u64) -> Result<Self> {
    let abs = std::path::absolute(archive).unwrap_or_else(|_| archive.to_path_buf());
    let file = ReopenedFile::open(abs, Some((start, length)))?;
    Self::open(file, Some(entry.to_string()), &format!("{}!/{}", archive.display(), entry))
  }

  /// `shown`: the archive in messages.
  fn open(file: ReopenedFile, nested_in: Option<String>, shown: &str) -> Result<Self> {
    let jar_file = file.path.clone();
    let zip = zip::ZipArchive::new(file).map_err(|e| DecompError::io(format!("Invalid archive {}: {}", shown, e)))?;
    let names: Vec<String> = zip.file_names().filter_map(|n| n.ok().map(|s| s.to_string())).collect();
    let readers = Mutex::new(vec![zip.clone()]);
    Ok(JarContextSource { relative_path: String::new(), jar_file, nested_in, archive: zip, readers, names })
  }

  fn archive_name(&self) -> String {
    self.jar_file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
  }

  /// The names of the entries of the archive (directories end with `/`).
  pub fn names(&self) -> &[String] {
    &self.names
  }

  #[cfg(feature = "search-mcp")]
  pub(crate) fn validate_folder_entries(&self) -> Result<()> {
    use std::path::Component;

    for index in 0..self.archive.len() {
      let invalid = |error| DecompError::io(format!("{}: {error}", self.jar_file.display()));
      let entry = self.archive.by_index_data(index).map_err(invalid)?;
      let name = entry.name().map_err(invalid)?;
      if name.contains('\\')
        || Path::new(name.as_ref()).components().any(|part| !matches!(part, Component::Normal(_)))
        || entry.enclosed_name().is_none_or(|path| path.as_os_str().is_empty())
      {
        return Err(DecompError::illegal_argument(format!("invalid output entry {:?} in {}", name, self.jar_file.display())));
      }
    }
    Ok(())
  }

  /// Runs `f` with a copy of the archive not in use by another thread.
  pub(crate) fn with_reader<T>(&self, f: impl FnOnce(&mut zip::ZipArchive<ReopenedFile>) -> T) -> Result<T> {
    let reader = self.readers.lock()?.pop();
    let mut zip = match reader {
      Some(zip) => zip,
      None => self.archive.clone(),
    };
    let res = f(&mut zip);
    self.readers.lock()?.push(zip);
    Ok(res)
  }

  /// Reads an entry of the archive.
  pub fn read_entry(&self, name: &str) -> Result<Option<Vec<u8>>> {
    self.with_reader(|zip| Self::read_entry_with(zip, &self.jar_file, name))?
  }

  /// Where the bytes of the entry `name` are in the file, if the entry is stored uncompressed: their
  /// start and length (`None` for a compressed entry).
  pub fn stored_range(&self, name: &str) -> Result<Option<(u64, u64)>> {
    self.with_reader(|zip| {
      let entry = zip.by_name(name).map_err(|e| DecompError::io(format!("{}!{}: {}", self.jar_file.display(), name, e)))?;
      if entry.compression() != zip::CompressionMethod::Stored {
        return Ok(None);
      }
      // (the start is known once the local header was read, which opening the entry does)
      Ok(entry.data_start().map(|start| (start, entry.size())))
    })?
  }

  /// Runs `f` with a reader of the (uncompressed) contents of the entry `name`.
  pub fn read_entry_with_reader<T>(&self, name: &str, f: impl FnOnce(&mut dyn Read) -> Result<T>) -> Result<T> {
    self.with_reader(|zip| {
      let mut entry = zip.by_name(name).map_err(|e| DecompError::io(format!("{}!{}: {}", self.jar_file.display(), name, e)))?;
      f(&mut entry)
    })?
  }

  fn read_entry_with(zip: &mut zip::ZipArchive<ReopenedFile>, jar_file: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    let mut entry = match zip.by_name(name) {
      Ok(e) => e,
      Err(zip::result::ZipError::FileNotFound) => return Ok(None),
      Err(e) => return Err(DecompError::io(format!("{}!{}: {}", jar_file.display(), name, e))),
    };
    if entry.is_dir() {
      return Ok(None);
    }
    // the size of the header, but not more than a sane class file (the header may be wrong)
    let mut buf = Vec::with_capacity(usize::try_from(entry.size().min(1 << 24)).unwrap_or(0));
    entry.read_to_end(&mut buf).map_err(|e| DecompError::io(format!("{}!{}: {}", jar_file.display(), name, e)))?;
    Ok(Some(buf))
  }
}

fn add_directories<'a>(name: &'a str, is_directory: bool, directories: &mut crate::util::IndexSet<&'a str>) {
  for (idx, _) in name.match_indices('/') {
    if let Some(d) = name.get(..idx) {
      directories.insert(d);
    }
  }
  if is_directory {
    directories.insert(name);
  }
}

/// The entries named `names` (directories end with `/`), as an archive has them (`Entry::parse`:
/// with the versions of a multi-release jar) or a directory (`Entry::at_base`).
fn entries_of(names: &[String], archive: bool, library: bool) -> Entries {
  let entry = if archive { Entry::parse } else { Entry::at_base };
  let mut classes = Vec::new();
  let mut directories = crate::util::IndexSet::default();
  let mut others = Vec::new();
  for name in names {
    let is_dir = name.ends_with('/');
    if !library {
      add_directories(name, is_dir, &mut directories);
    }
    if !is_dir {
      if let Some(stripped) = name.strip_suffix(CLASS_SUFFIX) {
        classes.push(entry(stripped));
      } else if !library || name == ABSTRACT_PARAMETER_NAMES {
        others.push(entry(name));
      }
    }
  }
  Entries { classes, directories: directories.into_iter().map(str::to_owned).collect(), others, child_contexts: Vec::new() }
}

impl ContextSource for JarContextSource {
  fn name(&self) -> String {
    match &self.nested_in {
      Some(entry) => format!("archive {}!/{}", self.jar_file.display(), entry),
      None => format!("archive {}", self.jar_file.display()),
    }
  }

  fn entries(&self) -> Result<Entries> {
    Ok(entries_of(&self.names, true, false))
  }

  fn library_entries(&self) -> Result<Entries> {
    Ok(entries_of(&self.names, true, true))
  }

  fn get_bytes(&self, resource: &str) -> Result<Option<Vec<u8>>> {
    self.read_entry(resource)
  }

  fn create_output_sink(&self, saver: Arc<dyn ResultSaver>) -> Option<Box<dyn OutputSink>> {
    // (an archive in an archive is saved as a part of a packaged application, see `PartSource`)
    if self.nested_in.is_some() {
      return None;
    }
    let manifest = Some(self.read_entry(MANIFEST));
    Some(Box::new(JarSink {
      relative_path: self.relative_path.clone(),
      archive_name: self.archive_name(),
      jar_path: self.jar_file.to_string_lossy().to_string(),
      manifest,
      saver,
    }))
  }
}

struct JarSink {
  relative_path: String,
  archive_name: String,
  jar_path: String,
  /// The raw `META-INF/MANIFEST.MF` entry (taken by `begin`)
  manifest: Option<Result<Option<Vec<u8>>>>,
  saver: Arc<dyn ResultSaver>,
}

impl OutputSink for JarSink {
  fn begin(&mut self) -> Result<()> {
    // `new Manifest(in)`; the archive gets the manifest as `Manifest.write` produces it
    let manifest = match self.manifest.take() {
      Some(Ok(Some(bytes))) => match crate::util::java_manifest::Manifest::read(&bytes) {
        Ok(m) => Some(m.write()),
        Err(e) => {
          decompiler_context::log_err(&format!("Failed to read manifest from {}", self.jar_path), Severity::Error, &e);
          None
        }
      },
      Some(Err(e)) => {
        decompiler_context::log_err(&format!("Failed to read manifest from {}", self.jar_path), Severity::Error, &e);
        None
      }
      _ => None,
    };

    self.saver.save_folder(&self.relative_path)?;
    self.saver.create_archive(&self.relative_path, &self.archive_name, manifest.as_deref())
  }

  fn accept_class(&mut self, qualified_name: &str, file_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()> {
    self.saver.save_class_entry(&self.relative_path, &self.archive_name, qualified_name, file_name, content, mapping)
  }

  fn concurrent_classes(&self) -> bool {
    self.saver.concurrent_class_saves()
  }

  fn accept_class_shared(&self, qualified_name: &str, file_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()> {
    self.saver.save_class_entry(&self.relative_path, &self.archive_name, qualified_name, file_name, content, mapping)
  }

  fn accept_directory(&mut self, directory: &str) -> Result<()> {
    self.saver.save_dir_entry(&self.relative_path, &self.archive_name, directory)
  }

  fn accept_other(&mut self, path: &str) -> Result<()> {
    self.accept_other_shared(path)
  }

  fn accept_other_shared(&self, path: &str) -> Result<()> {
    self.saver.copy_entry(&self.jar_path, &self.relative_path, &self.archive_name, path)
  }

  fn close(&mut self) -> Result<()> {
    self.saver.close_archive(&self.relative_path, &self.archive_name)
  }
}

// ---------------------------------------------------------------------------
// PartSource
// ---------------------------------------------------------------------------

/// Where a [`PartSource`] reads its entries: an archive (also one stored in an archive) or a
/// directory.
pub enum PartReader {
  Archive(Arc<JarContextSource>),
  Directory(PathBuf),
}

impl PartReader {
  /// The entry `name` (`None` if there is none).
  pub fn read(&self, name: &str) -> Result<Option<Vec<u8>>> {
    match self {
      PartReader::Archive(jar) => jar.read_entry(name),
      PartReader::Directory(base) => {
        let file = base.join(name);
        if !file.is_file() {
          return Ok(None);
        }
        std::fs::read(&file).map(Some).map_err(|e| DecompError::io(format!("{}: {}", file.display(), e)))
      }
    }
  }
}

/// A part of a packaged application: the entries of an archive or a directory under a prefix (the
/// classes of the application, e.g. `BOOT-INF/classes/`), or all entries of a dependency jar. Its
/// entries are named without the prefix (its classes by their names); its output goes under
/// `output_prefix`, into an output the application opens and closes once for all of its parts.
pub struct PartSource {
  reader: Arc<PartReader>,
  prefix: String,
  /// The entries of the part, without `prefix` (directories end with `/`).
  names: Vec<String>,
  output_prefix: String,
  description: String,
}

impl PartSource {
  pub fn new(reader: Arc<PartReader>, prefix: &str, names: Vec<String>, output_prefix: &str, description: String) -> Self {
    PartSource { reader, prefix: prefix.to_string(), names, output_prefix: output_prefix.to_string(), description }
  }

  pub fn class_count(&self) -> usize {
    self.names.iter().filter(|n| n.ends_with(CLASS_SUFFIX)).count()
  }
}

impl ContextSource for PartSource {
  fn name(&self) -> String {
    self.description.clone()
  }

  fn entries(&self) -> Result<Entries> {
    Ok(entries_of(&self.names, matches!(*self.reader, PartReader::Archive(_)), false))
  }

  fn library_entries(&self) -> Result<Entries> {
    Ok(entries_of(&self.names, matches!(*self.reader, PartReader::Archive(_)), true))
  }

  fn get_bytes(&self, resource: &str) -> Result<Option<Vec<u8>>> {
    if self.prefix.is_empty() {
      self.reader.read(resource)
    } else {
      self.reader.read(&format!("{}{}", self.prefix, resource))
    }
  }

  fn create_output_sink(&self, saver: Arc<dyn ResultSaver>) -> Option<Box<dyn OutputSink>> {
    Some(Box::new(PartSink { reader: self.reader.clone(), prefix: self.prefix.clone(), output_prefix: self.output_prefix.clone(), saver }))
  }
}

/// The output of a [`PartSource`]: its entries under the output prefix (the output itself is
/// opened and closed by the packaged application).
struct PartSink {
  reader: Arc<PartReader>,
  prefix: String,
  output_prefix: String,
  saver: Arc<dyn ResultSaver>,
}

impl OutputSink for PartSink {
  fn begin(&mut self) -> Result<()> {
    Ok(())
  }

  fn accept_class(&mut self, qualified_name: &str, file_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()> {
    self.accept_class_shared(qualified_name, file_name, content, mapping)
  }

  fn concurrent_classes(&self) -> bool {
    self.saver.concurrent_class_saves()
  }

  fn accept_class_shared(&self, qualified_name: &str, file_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()> {
    self.saver.save_class_file("", qualified_name, &format!("{}{}", self.output_prefix, file_name), content, mapping)
  }

  fn accept_directory(&mut self, directory: &str) -> Result<()> {
    self.saver.save_folder(&format!("{}{}", self.output_prefix, directory))
  }

  fn accept_other(&mut self, path: &str) -> Result<()> {
    self.accept_other_shared(path)
  }

  fn accept_other_shared(&self, path: &str) -> Result<()> {
    match self.reader.read(&format!("{}{}", self.prefix, path))? {
      Some(data) => self.saver.save_entry(&format!("{}{}", self.output_prefix, path), &data),
      None => Ok(()),
    }
  }

  fn close(&mut self) -> Result<()> {
    Ok(())
  }
}

// ---------------------------------------------------------------------------
// SingleFileContextSource
// ---------------------------------------------------------------------------

pub struct SingleFileContextSource {
  file: PathBuf,
  qualified_name: Option<String>,
  contents: Option<Vec<u8>>,
}

impl SingleFileContextSource {
  pub fn new(single_file: &Path) -> Result<Self> {
    if !single_file.is_file() {
      return Ok(SingleFileContextSource { file: single_file.to_path_buf(), qualified_name: None, contents: None });
    }
    let contents = std::fs::read(single_file).map_err(|e| DecompError::io(format!("{}: {}", single_file.display(), e)))?;
    let is_class = single_file.to_string_lossy().ends_with(CLASS_SUFFIX);
    let qualified_name = if is_class { Some(read_class_name(&contents)?) } else { None };
    Ok(SingleFileContextSource { file: single_file.to_path_buf(), qualified_name, contents: Some(contents) })
  }

  fn file_name(&self) -> String {
    self.file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
  }
}

/// Reads only the name of a class from its bytes (cheaper than a full parse).
pub fn read_class_name(bytes: &[u8]) -> Result<String> {
  let cl = crate::structs::struct_class::StructClass::create(bytes, false, None, None)?;
  Ok(cl.qualified_name.clone())
}

impl ContextSource for SingleFileContextSource {
  fn name(&self) -> String {
    format!("file {}", self.file.display())
  }

  fn entries(&self) -> Result<Entries> {
    match &self.contents {
      None => Ok(Entries::default()),
      Some(_) => {
        if let Some(qn) = &self.qualified_name {
          Ok(Entries { classes: vec![Entry::at_base(qn)], ..Default::default() })
        } else {
          Ok(Entries { others: vec![Entry::at_base(&self.file_name())], ..Default::default() })
        }
      }
    }
  }

  fn get_bytes(&self, _resource: &str) -> Result<Option<Vec<u8>>> {
    Ok(self.contents.clone())
  }

  fn create_output_sink(&self, saver: Arc<dyn ResultSaver>) -> Option<Box<dyn OutputSink>> {
    Some(Box::new(SingleFileSink { file: self.file.clone(), saver }))
  }
}

struct SingleFileSink {
  file: PathBuf,
  saver: Arc<dyn ResultSaver>,
}

impl OutputSink for SingleFileSink {
  fn begin(&mut self) -> Result<()> {
    Ok(())
  }

  fn accept_class(&mut self, qualified_name: &str, file_name: &str, content: &str, mapping: Option<&[i32]>) -> Result<()> {
    let entry_name = match file_name.rfind('/') {
      Some(p) => file_name.get(p + 1..).unwrap_or(file_name),
      None => file_name,
    };
    self.saver.save_class_file("", qualified_name, entry_name, content, mapping)
  }

  fn accept_directory(&mut self, _directory: &str) -> Result<()> {
    Ok(())
  }

  fn accept_other(&mut self, path: &str) -> Result<()> {
    let abs = std::path::absolute(&self.file).unwrap_or_else(|_| self.file.clone());
    self.saver.copy_file(&abs.to_string_lossy(), "", path)
  }

  fn close(&mut self) -> Result<()> {
    Ok(())
  }
}

/// `StructContext.isJarFile`: checks for a zip end-of-central-directory record.
pub fn is_jar_file(file: &Path) -> bool {
  if !file.is_file() {
    return false;
  }
  let name = file.to_string_lossy();
  if name.ends_with(".jar") || name.ends_with(".zip") {
    return true;
  }
  if name.ends_with(".class") {
    return false;
  }
  // the record is at the end: only the end is read (a war is no `.jar`)
  let tail = match read_tail(file) {
    Some(t) => t,
    None => return false,
  };
  if tail.len() < 22 {
    return false;
  }
  let mut pos = tail.len() - 22;
  loop {
    if tail.get(pos..pos + 4) == Some(&[0x50, 0x4b, 0x05, 0x06]) {
      return true;
    }
    if pos == 0 {
      break;
    }
    pos -= 1;
  }
  false
}

/// The last bytes of `file` in which `is_jar_file` looks for the end of central directory record:
/// the last 1024 bytes, or all of a smaller file (rounded down to a multiple of 4).
fn read_tail(file: &Path) -> Option<Vec<u8>> {
  let mut f = File::open(file).ok()?;
  let size = f.metadata().ok()?.len();
  if size < 22 {
    return None;
  }
  let buffer_size = (size & !3).min(1024);
  f.seek(SeekFrom::Start(size - buffer_size)).ok()?;
  let mut tail = vec![0u8; usize::try_from(buffer_size).ok()?];
  f.read_exact(&mut tail).ok()?;
  Some(tail)
}

#[cfg(test)]
mod tests {
  use super::{entries_of, Entry, ABSTRACT_PARAMETER_NAMES};

  #[test]
  fn library_listing_preserves_classes_and_abstract_parameter_names() {
    let names = ["example/Main.class", "example/Helper.class", "example/settings.properties", ABSTRACT_PARAMETER_NAMES].map(str::to_owned);
    let output = entries_of(&names, true, false);
    let library = entries_of(&names, true, true);
    assert_eq!(output.directories, ["example"]);
    assert_eq!(library.classes, output.classes);
    assert_eq!(library.others, [Entry::at_base(ABSTRACT_PARAMETER_NAMES)]);
    assert!(library.directories.is_empty());
  }
}
