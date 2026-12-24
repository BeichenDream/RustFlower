use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use arcstr::ArcStr;
use dunce::simplified;
use serde::Serialize;
use sha1::{Digest, Sha1};
use sha2::Sha256;
use crate::error::Result as EngineResult;
use crate::fernflower::class_writer;
use crate::fernflower::extern_::logger::NoOpLogger;
use crate::fernflower::extern_::preferences as prefs;
use crate::fernflower::extern_::result_saver::{OutputSink, ResultSaver};
use crate::fernflower::fernflower::Fernflower;
use crate::structs::source::{ContextSource, Entries, Entry, JarContextSource, CLASS_SUFFIX};
use crate::structs::struct_class::ReadMode;
use crate::util::text_buffer::TextBuffer;
use crate::DecompError;

use super::flat::FlatCollection;
use super::input::{indexed_files, open_nested, read_directory_entry, read_zip_entry, relative_input, NestedArchive};
use super::model::{read_class, Result};

#[cfg(feature = "search-mcp")]
#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DecompileClass {
  /// Server-side path to an archive or class directory containing the class. Example `D:/apps/app.jar`.
  input: PathBuf,
  /// Exact dotted name, slash-separated JVM name, or .class entry. Use `$` for nested classes and keep the `!/` separator for nested archive entries.
  class: String,
}

#[cfg(feature = "search-mcp")]
#[derive(Serialize)]
pub(super) struct DirectClass {
  input: PathBuf,
  #[serde(skip_serializing_if = "Option::is_none")]
  sha256: Option<Arc<str>>,
  #[serde(flatten)]
  class: DecompiledClass,
}

pub(super) fn normalize_class_lookup(class: &str) -> Cow<'_, str> {
  if class.contains('.') && !class.ends_with(CLASS_SUFFIX) {
    Cow::Owned(class.replace('.', "/"))
  } else {
    Cow::Borrowed(class)
  }
}

#[cfg(feature = "search-mcp")]
pub(super) fn decompile(request: DecompileClass, cancelled: impl Fn() -> bool) -> Result<DirectClass> {
  if cancelled() {
    return Err(DecompError::cancelled().into());
  }
  if request.class.is_empty() {
    return Err(DecompError::illegal_argument("class must not be empty").into());
  }
  let input = request.input.canonicalize().map_err(|error| DecompError::io(format!("{}: {error}", simplified(&request.input).display())))?;
  let stamp = ArchiveStamp::read(&input)?;
  let sha256 = stamp.sha256(&input)?;
  let index = FlatCollection::build_catalog(&input, &cancelled)?;
  let entry = index.catalog()?.class_entry(&normalize_class_lookup(&request.class))
    .ok_or_else(|| DecompError::illegal_argument(format!("unknown class {:?} in {}", request.class, simplified(&input).display())))?
    .to_owned();
  if cancelled() {
    return Err(DecompError::cancelled().into());
  }
  let shown = simplified(&input).to_path_buf();
  let archive = Arc::new(ArchiveSource::new(input, Arc::new(index), stamp, sha256.clone())?);
  let class = get_class(&entry, archive, std::iter::empty())?;
  Ok(DirectClass { input: shown, sha256, class })
}

#[derive(PartialEq, Eq)]
pub enum ArchiveStamp {
  File {
    size: u64,
    modified: Option<SystemTime>,
    #[cfg(windows)]
    identity: (u64, u64),
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
  },
  ClassDirectory([u8; 20]),
}

impl ArchiveStamp {
  pub fn read(path: &Path) -> EngineResult<Self> {
    let io_error = |error: std::io::Error| DecompError::io(format!("{}: {error}", simplified(path).display()));
    let metadata = std::fs::metadata(path).map_err(io_error)?;
    if !metadata.is_dir() {
      // Detect replacement even if copying preserved size and modification time.
      #[cfg(windows)]
      let identity = {
        let handle = winapi_util::Handle::from_path_any(path).map_err(io_error)?;
        let info = winapi_util::file::information(&handle).map_err(io_error)?;
        (info.volume_serial_number(), info.file_index())
      };
      #[cfg(unix)]
      let identity = (metadata.dev(), metadata.ino(), metadata.ctime(), metadata.ctime_nsec());
      return Ok(Self::File {
        size: metadata.len(),
        modified: metadata.modified().ok(),
        #[cfg(any(windows, unix))]
        identity,
      });
    }
    let mut hash = Sha1::new();
    for entry in indexed_files(path) {
      let entry = entry.map_err(|error| DecompError::io(error.to_string()))?;
      let relative = relative_input(path, entry.path())?;
      let components = relative.as_os_str().as_encoded_bytes();
      let metadata = entry.metadata().map_err(|error| DecompError::io(error.to_string()))?;
      hash.update((components.len() as u64).to_le_bytes());
      hash.update(components);
      hash.update(metadata.len().to_le_bytes());
      hash.update(timestamp(metadata.modified().map_err(io_error)?));
    }
    Ok(Self::ClassDirectory(hash.finalize().into()))
  }

  pub(super) fn sha256(&self, path: &Path) -> EngineResult<Option<Arc<str>>> {
    if matches!(self, Self::ClassDirectory(_)) {
      return Ok(None);
    }
    let io_error = |error: std::io::Error| DecompError::io(format!("{}: {error}", simplified(path).display()));
    let mut file = std::fs::File::open(path).map_err(io_error)?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).map_err(io_error)?;
    self.check(path)?;
    Ok(Some(format!("{:x}", hash.finalize()).into()))
  }

  fn check(&self, path: &Path) -> EngineResult<()> {
    if &Self::read(path)? != self {
      return Err(DecompError::io(format!(
        "{} changed since it was indexed; re-add it or refresh the workspace",
        simplified(path).display()
      )));
    }
    Ok(())
  }
}

fn timestamp(time: SystemTime) -> [u8; 16] {
  // A Duration is bounded by u64 seconds, so its nanoseconds fit in i128.
  let nanos = match time.duration_since(std::time::UNIX_EPOCH) {
    Ok(value) => value.as_nanos() as i128,
    Err(error) => -(error.duration().as_nanos() as i128),
  };
  nanos.to_le_bytes()
}

#[derive(Default)]
struct Readers {
  parent: Option<Arc<JarContextSource>>,
  nested: Option<Box<(String, NestedArchive)>>,
}

pub struct ArchiveSource {
  pub path: PathBuf,
  pub index: Arc<FlatCollection>,
  pub(super) sha256: Option<Arc<str>>,
  stamp: ArchiveStamp,
  readers: Mutex<Readers>,
}

impl ArchiveSource {
  pub fn new(path: PathBuf, index: Arc<FlatCollection>, stamp: ArchiveStamp, sha256: Option<Arc<str>>) -> EngineResult<Self> {
    let source = Self {
      path,
      index,
      sha256,
      stamp,
      readers: Mutex::default(),
    };
    source.check_stamp()?;
    Ok(source)
  }

  fn check_stamp(&self) -> EngineResult<()> {
    self.stamp.check(&self.path)
  }

  pub(super) fn matches_stamp(&self, stamp: &ArchiveStamp) -> bool {
    &self.stamp == stamp
  }

  pub(super) fn matches_content(&self, stamp: &ArchiveStamp, sha256: Option<&str>) -> bool {
    sha256.map_or_else(|| self.matches_stamp(stamp), |hash| self.sha256.as_deref() == Some(hash))
  }

  pub(super) fn same_content_as(&self, other: &Self) -> bool {
    self.matches_content(&other.stamp, other.sha256.as_deref())
  }

  fn read_entry(&self, entry: &str) -> EngineResult<Option<Vec<u8>>> {
    if matches!(self.stamp, ArchiveStamp::ClassDirectory(_)) {
      return read_directory_entry(&self.path, entry);
    }
    self.check_stamp()?;
    let mut readers = self.readers.lock()?;
    if readers.parent.is_none() {
      readers.parent = Some(Arc::new(JarContextSource::new(&self.path)?));
    }
    let parent = readers.parent.as_ref().ok_or_else(|| DecompError::illegal_state("missing archive reader"))?;
    if let Some((nested, member)) = entry.rsplit_once("!/") {
      // Keep literal outer ZIP paths accessible even if one contains the separator.
      if let Some(bytes) = parent.read_entry(entry)? {
        return Ok(Some(bytes));
      }
      if readers.nested.as_ref().is_none_or(|opened| opened.0 != nested) {
        let archive = parent.with_reader(|zip| open_nested(&self.path, zip, nested))??;
        readers.nested = Some(Box::new((nested.to_owned(), archive)));
      }
      let archive = readers.nested.as_mut().ok_or_else(|| DecompError::illegal_state("missing nested archive reader"))?;
      return read_zip_entry(&self.path, &mut archive.1, member);
    }
    let parent = Arc::clone(parent);
    drop(readers);
    parent.read_entry(entry)
  }
}

impl ContextSource for ArchiveSource {
  fn name(&self) -> String {
    self.path.display().to_string()
  }

  fn entries(&self) -> EngineResult<Entries> {
    Ok(Entries::default())
  }

  fn finds_classes_by_name(&self) -> bool {
    true
  }

  fn has_class(&self, name: &str) -> EngineResult<bool> {
    Ok(self.index.library_entry(name)?.is_some())
  }

  fn get_bytes(&self, resource: &str) -> EngineResult<Option<Vec<u8>>> {
    let Some(class) = resource.strip_suffix(CLASS_SUFFIX) else {
      return Ok(None);
    };
    let Some(entry) = self.index.library_entry(class)? else {
      return Ok(None);
    };
    self.read_entry(entry)
  }
}

#[derive(Serialize)]
pub struct DecompiledClass {
  pub entry: String,
  pub name: String,
  pub source_class: String,
  pub file_name: String,
  pub source: String,
}

pub fn get_class(entry: &str, archive: Arc<ArchiveSource>, libraries: impl IntoIterator<Item = Arc<ArchiveSource>>) -> Result<DecompiledClass> {
  decompile_unit(entry, archive, libraries, None::<(&str, std::iter::Empty<&str>)>)
}

pub(super) fn decompile_unit<'a>(
  entry: &str, archive: Arc<ArchiveSource>, libraries: impl IntoIterator<Item = Arc<ArchiveSource>>, method: Option<(&str, impl IntoIterator<Item = &'a str>)>,
) -> Result<DecompiledClass> {
  archive.check_stamp()?;
  let catalog = archive.index.catalog()?;
  let requested = catalog
    .entry(entry)
    .ok_or_else(|| DecompError::illegal_argument(format!("unknown class entry in {}: {entry}", simplified(&archive.path).display())))?;
  let name = requested.name;
  let layout = entry.strip_suffix(CLASS_SUFFIX).and_then(|path| path.strip_suffix(name));
  let select = |class: &str| {
    if class == name {
      return Some(requested);
    }
    if let Some(layout) = layout {
      let path = format!("{layout}{class}{CLASS_SUFFIX}");
      if let Some(item) = catalog.entry(&path).filter(|item| item.name == class) {
        return Some(item);
      }
    }
    catalog.named(class)
  };

  let mut source_class = name;
  let mut outer_chain = HashSet::from([name]);
  let mut enclosing = requested.enclosing;
  if method.is_some() && enclosing.is_some() {
    // Local and anonymous classes are normally emitted inside an enclosing method.
    // Render them as the root when the requested method belongs to that class.
    let bytes = archive.read_entry(entry)?.ok_or_else(|| DecompError::io(format!("class entry {entry:?} is unavailable")))?;
    let class = read_class(&bytes, crate::structs::struct_class::ReadMode::Shape)?;
    if class.attributes.enclosing_method().is_some() {
      enclosing = None;
    }
  }
  while let Some(outer) = enclosing {
    let Some(item) = select(outer) else {
      break;
    };
    if !outer_chain.insert(outer) {
      return Err(DecompError::illegal_state("cyclic enclosing class chain").into());
    }
    source_class = outer;
    enclosing = item.enclosing;
  }

  // Use the archive's actual enclosing-class metadata, including local and anonymous classes.
  let mut pending = vec![source_class];
  let mut selected = BTreeMap::new();
  while let Some(class) = pending.pop() {
    if selected.contains_key(class) {
      continue;
    }
    let Some(item) = select(class) else { continue };
    selected.insert(class.to_owned(), ArcStr::from(item.entry));
    pending.extend(catalog.nested_names(item).filter(|child| select(child).and_then(|item| item.enclosing) == Some(class)));
  }
  if !selected.contains_key(name) {
    return Err(DecompError::illegal_state("requested class is outside the selected source unit").into());
  }

  let selection = Arc::new(SelectedSource {
    archive: archive.clone(),
    selected,
  });
  let saver = Arc::new(SourceSaver {
    class: source_class.to_owned(),
    output: Mutex::new(None),
  });
  let mut options = HashMap::from([
    (prefs::THREADS.to_owned(), "1".to_owned()),
    (prefs::PROPAGATE_CLASS_ERRORS.to_owned(), "1".to_owned()),
  ]);
  if let Some((method, descriptors)) = method {
    let mut selectors = String::new();
    for descriptor in descriptors {
      if !selectors.is_empty() {
        selectors.push('\n');
      }
      write!(selectors, "{name}.{method}{descriptor}")?;
    }
    options.insert(prefs::METHOD_TO_DECOMPILE.to_owned(), selectors);
    options.insert(prefs::HIDE_DEFAULT_CONSTRUCTOR.to_owned(), "0".to_owned());
    options.insert(crate::plugins::kotlin::DECOMPILE_KOTLIN.to_owned(), "0".to_owned());
  }
  let mut engine = Fernflower::new(saver.clone(), &options, Arc::new(NoOpLogger::default()))?;
  let result = (|| -> EngineResult<()> {
    engine.add_source(selection)?;
    // The selected archive supplies its own dependencies before other loaded JARs.
    engine.add_library(archive.clone())?;
    for library in libraries {
      if !Arc::ptr_eq(&library, &archive) {
        engine.add_library(library)?;
      }
    }
    engine.decompile_context()
  })();
  engine.clear_context();
  let output = result.and_then(|()| {
    saver.output.lock()?.take().filter(|(_, source)| !source.trim().is_empty())
      .ok_or_else(|| DecompError::illegal_state(format!("no source returned for {source_class}")))
  });
  let (source_class, file_name, source) = match output {
    Ok((file_name, source)) => (source_class, file_name, source),
    Err(error) if error.is_cancelled() => return Err(error.into()),
    Err(error) => {
      let selectors = options.get(prefs::METHOD_TO_DECOMPILE).map(String::as_str);
      let source = class_failure_source(&archive, entry, name, selectors, &error)?;
      (name, format!("{name}.java"), source)
    }
  };
  Ok(DecompiledClass {
    entry: entry.to_owned(),
    name: name.to_owned(),
    source_class: source_class.to_owned(),
    file_name,
    source,
  })
}

fn class_failure_source(archive: &ArchiveSource, entry: &str, name: &str, selectors: Option<&str>, error: &DecompError) -> Result<String> {
  archive.check_stamp()?;
  let bytes = archive.read_entry(entry)?.ok_or_else(|| DecompError::io(format!("class entry {entry:?} is unavailable")))?;
  let mut lines = vec![format!("$VF: Unable to decompile {name}: {}", error.summary())];
  lines.extend(error.context.iter().map(|frame| format!("  while {frame}")));
  lines.push(String::new());
  lines.push("Bytecode:".into());
  match read_class(&bytes, ReadMode::Full) {
    Ok(class) => {
      for method in class.get_methods().iter() {
        if let Some(selectors) = selectors {
          let selected = selectors.lines().any(|selector| {
            selector.strip_prefix(name).and_then(|tail| tail.strip_prefix('.'))
              .and_then(|tail| tail.strip_prefix(method.name.as_str())) == Some(method.descriptor.as_str())
          });
          if !selected {
            continue;
          }
        }
        lines.push(format!("{}{}", method.name, method.descriptor));
        if !method.contains_code() {
          lines.push("No Code attribute".into());
        } else if let Err(error) = class_writer::append_method_bytecode(&class, method, &mut lines, true) {
          if error.is_cancelled() {
            return Err(error.into());
          }
          lines.push("Error collecting bytecode:".into());
          class_writer::collect_error_lines(&error, &mut lines);
        }
      }
    }
    Err(error) => lines.push(format!("Error reading bytecode: {error}")),
  }
  let mut buffer = TextBuffer::new();
  class_writer::append_comment_lines(&mut buffer, &lines, 0);
  Ok(buffer.convert_to_string())
}

pub(super) fn method_bytecode(archive: &ArchiveSource, entry: &str, name: &str, descriptor: &str) -> Result<(bool, Vec<String>)> {
  archive.check_stamp()?;
  let bytes = archive.read_entry(entry)?.ok_or_else(|| DecompError::io(format!("class entry {entry:?} is unavailable")))?;
  let class = read_class(&bytes, ReadMode::Full)?;
  let method = class.get_method(name, descriptor).ok_or_else(|| DecompError::io(format!("method {name}{descriptor} is unavailable in {entry}")))?;
  let mut lines = Vec::new();
  let has_code = method.contains_code();
  if has_code {
    class_writer::append_method_bytecode(&class, method, &mut lines, true)?;
  }
  Ok((has_code, lines))
}

struct SelectedSource {
  archive: Arc<ArchiveSource>,
  selected: BTreeMap<String, ArcStr>,
}

impl ContextSource for SelectedSource {
  fn name(&self) -> String {
    self.archive.name()
  }

  fn entries(&self) -> EngineResult<Entries> {
    Ok(Entries {
      classes: self.selected.keys().map(|name| Entry::at_base(name)).collect(),
      ..Entries::default()
    })
  }

  fn get_bytes(&self, resource: &str) -> EngineResult<Option<Vec<u8>>> {
    let Some(entry) = resource.strip_suffix(CLASS_SUFFIX).and_then(|name| self.selected.get(name)) else {
      return Ok(None);
    };
    self.archive.read_entry(entry)
  }

  fn create_output_sink(&self, saver: Arc<dyn ResultSaver>) -> Option<Box<dyn OutputSink>> {
    Some(Box::new(SourceSink(saver)))
  }
}

struct SourceSaver {
  class: String,
  output: Mutex<Option<(String, String)>>,
}

impl ResultSaver for SourceSaver {
  fn save_class_file(&self, _: &str, class: &str, entry: &str, source: &str, _: Option<&[i32]>) -> EngineResult<()> {
    if class == self.class {
      *self.output.lock()? = Some((entry.to_owned(), source.to_owned()));
    }
    Ok(())
  }

  fn save_folder(&self, _: &str) -> EngineResult<()> {
    Ok(())
  }
  fn copy_file(&self, _: &str, _: &str, _: &str) -> EngineResult<()> {
    Ok(())
  }
  fn create_archive(&self, _: &str, _: &str, _: Option<&[u8]>) -> EngineResult<()> {
    Ok(())
  }
  fn save_dir_entry(&self, _: &str, _: &str, _: &str) -> EngineResult<()> {
    Ok(())
  }
  fn copy_entry(&self, _: &str, _: &str, _: &str, _: &str) -> EngineResult<()> {
    Ok(())
  }
  fn save_class_entry(&self, _: &str, _: &str, class: &str, entry: &str, source: &str, mapping: Option<&[i32]>) -> EngineResult<()> {
    self.save_class_file("", class, entry, source, mapping)
  }
  fn close_archive(&self, _: &str, _: &str) -> EngineResult<()> {
    Ok(())
  }
}

struct SourceSink(Arc<dyn ResultSaver>);

impl OutputSink for SourceSink {
  fn accept_class(&mut self, class: &str, entry: &str, source: &str, mapping: Option<&[i32]>) -> EngineResult<()> {
    self.0.save_class_file("", class, entry, source, mapping)
  }

  fn begin(&mut self) -> EngineResult<()> {
    Ok(())
  }
  fn accept_directory(&mut self, _: &str) -> EngineResult<()> {
    Ok(())
  }
  fn accept_other(&mut self, _: &str) -> EngineResult<()> {
    Ok(())
  }
  fn close(&mut self) -> EngineResult<()> {
    Ok(())
  }
}
