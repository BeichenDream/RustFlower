use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::sync_channel;

use walkdir::{DirEntry, WalkDir};
use zip::{result::ZipError, CompressionMethod, ZipArchive};

use crate::fernflower::decompiler::packaged_app::layout_candidate;
use crate::structs::source::{ReopenedFile, CLASS_SUFFIX, MANIFEST};
use crate::{DecompError, Result as EngineResult};

use super::model::Result;
use super::routes::{is_descriptor, MAX_DESCRIPTOR_BYTES};

pub(super) trait ArchiveReader: Read + Seek + Send {}
impl<T: Read + Seek + Send> ArchiveReader for T {}

pub(super) type NestedArchive = ZipArchive<BufReader<Box<dyn ArchiveReader>>>;

pub(super) fn open_nested<R: Read + Seek>(path: &Path, archive: &mut ZipArchive<R>, name: &str) -> EngineResult<NestedArchive> {
  let io_error = |error: io::Error| invalid_entry(path, name, error);
  let mut entry = archive.by_name(name).map_err(|error| invalid_entry(path, name, error))?;
  let range = entry.data_start().filter(|_| entry.compression() == CompressionMethod::Stored).map(|start| (start, entry.size()));
  let file: Box<dyn ArchiveReader> = if let Some(range) = range {
    Box::new(ReopenedFile::open(path.to_path_buf(), Some(range))?)
  } else {
    let mut file = tempfile::tempfile().map_err(io_error)?;
    io::copy(&mut entry, &mut file).map_err(io_error)?;
    file.rewind().map_err(io_error)?;
    Box::new(file)
  };
  ZipArchive::new(BufReader::new(file)).map_err(|error| invalid_entry(path, name, error))
}

pub(super) fn read_zip_entry<R: Read + Seek>(path: &Path, archive: &mut ZipArchive<R>, entry: &str) -> EngineResult<Option<Vec<u8>>> {
  let mut bytes = Vec::new();
  match archive.by_name(entry) {
    Ok(mut file) => {
      file.read_to_end(&mut bytes).map_err(|error| invalid_entry(path, entry, error))?;
      Ok(Some(bytes))
    }
    Err(ZipError::FileNotFound) => Ok(None),
    Err(error) => Err(invalid_entry(path, entry, error)),
  }
}

pub(super) fn is_application_classes(path: &Path) -> bool {
  path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("classes"))
    && path.parent().and_then(Path::file_name).is_some_and(|name| name.eq_ignore_ascii_case("WEB-INF") || name.eq_ignore_ascii_case("BOOT-INF"))
}

fn web_inf(path: &Path) -> bool {
  path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("WEB-INF"))
}

pub(super) fn descriptor_only_war(path: &Path) -> bool {
  web_inf(path) && !path.join("classes").is_dir() && (path.join("web.xml").is_file()
    || indexed_files(path).any(|file| file.is_ok_and(|f| f.path().extension().is_some_and(|ext| ext == "xml"))))
}

fn descriptor_file(entry: &DirEntry) -> bool {
  entry.file_name().to_str().is_some_and(is_descriptor)
}

pub(super) fn indexed_files(root: &Path) -> impl Iterator<Item = std::result::Result<DirEntry, walkdir::Error>> + '_ {
  let in_classes = (!web_inf(root)).then_some(root).into_iter()
    .flat_map(|root| WalkDir::new(root).sort_by_file_name())
    .filter(|entry| entry.as_ref().ok().is_none_or(|entry| entry.file_type().is_file() && (
      entry.path().extension().is_some_and(|ext| ext == "class") || descriptor_file(entry)
    )));
  // Associate deployment descriptors with WEB-INF/classes, or with WEB-INF
  // itself if the application packages all its classes in libraries.
  let web = if web_inf(root) { Some(root) } else { root.parent().filter(|parent| is_application_classes(root) && web_inf(parent)) };
  let descriptors = web.into_iter().flat_map(|web| {
    WalkDir::new(web).sort_by_file_name().into_iter().filter_entry(|entry| {
      entry.depth() != 1 || !entry.file_type().is_dir()
        || !["classes", "lib", "lib-provided"].iter().any(|name| entry.file_name().eq_ignore_ascii_case(name))
    })
  }).filter(|entry| entry.as_ref().ok().is_none_or(|entry| entry.file_type().is_file() && descriptor_file(entry)));
  in_classes.chain(descriptors)
}

pub(super) fn relative_input<'a>(root: &Path, file: &'a Path) -> EngineResult<&'a Path> {
  let base = if web_inf(root) {
    root.parent()
  } else if file.starts_with(root) {
    Some(root)
  } else {
    root.parent().filter(|path| web_inf(path)).and_then(Path::parent)
  };
  base.and_then(|base| file.strip_prefix(base).ok()).ok_or_else(|| DecompError::io("invalid search input path"))
}

pub(super) fn read_directory_entry(root: &Path, entry: &str) -> EngineResult<Option<Vec<u8>>> {
  let relative = Path::new(entry);
  let invalid = || DecompError::illegal_argument(format!("invalid class entry {entry:?} in {}", root.display()));
  if relative.components().any(|part| !matches!(part, Component::Normal(_))) {
    return Err(invalid());
  }
  let path = match root.join(relative).canonicalize() {
    Ok(path) => path,
    Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
    Err(error) => return Err(invalid_entry(root, entry, error)),
  };
  if !path.starts_with(root) {
    return Err(invalid());
  }
  fs::read(path).map(Some).map_err(|error| invalid_entry(root, entry, error))
}

pub(super) fn visit_classes(jars: &[PathBuf], mut visit: impl FnMut(usize, &str, &[u8]) -> Result<()>) -> Result<()> {
  visit_class_buffers(jars, false, |path, jar, entry, bytes| visit(jar, entry, bytes).map_err(|error| invalid_entry(path, entry, error).into()))
}

pub(super) fn visit_index_entries(path: &Path, mut visit: impl FnMut(&str, &[u8]) -> Result<()>) -> Result<()> {
  visit_class_buffers(&[path.to_path_buf()], true, |path, _, entry, bytes| {
    visit(entry, bytes).map_err(|error| invalid_entry(path, entry, error).into())
  })
}

fn read_buffer(mut file: impl Read, class: bool, buffer: &mut Vec<u8>) -> io::Result<()> {
  buffer.clear();
  if class {
    file.read_to_end(buffer)?;
  } else {
    file.take(MAX_DESCRIPTOR_BYTES as u64 + 1).read_to_end(buffer)?;
  }
  Ok(())
}

fn visit_class_buffers(
  jars: &[PathBuf], descriptors: bool, mut visit: impl FnMut(&Path, usize, &str, &mut Vec<u8>) -> Result<()>,
) -> Result<()> {
  let mut buffer = Vec::new();
  for (jar, path) in jars.iter().enumerate() {
    let mut index = |entry: &str, bytes: &mut Vec<u8>| visit(path, jar, entry, bytes);
    if path.is_dir() {
      for file in indexed_files(path) {
        let file = file?;
        let relative = relative_input(path, file.path())?;
        let name = relative.to_str().ok_or_else(|| DecompError::io(format!("invalid class entry name: {}", file.path().display())))?;
        #[cfg(windows)]
        let name = &name.replace('\\', "/");
        let class = name.ends_with(CLASS_SUFFIX);
        if !class && !descriptors {
          continue;
        }
        read_buffer(File::open(file.path())?, class, &mut buffer)?;
        index(name, &mut buffer)?;
      }
      continue;
    }

    let mut zip = ZipArchive::new(BufReader::new(File::open(path)?))?;
    let candidate = layout_candidate(zip.file_names().filter_map(std::result::Result::ok));
    visit_zip_classes(&mut zip, "", descriptors, &mut buffer, &mut index)?;
    if let Some(layout) = candidate {
      if !layout.with_manifest(|| read_zip_entry(path, &mut zip, MANIFEST))? {
        continue;
      }
      for directory in layout.libraries {
        let names: Vec<_> = zip.file_names().filter_map(std::result::Result::ok)
          .filter(|name| name.starts_with(directory) && name.ends_with(".jar")).map(|name| name.into_owned()).collect();
        for name in names {
          let mut nested = open_nested(path, &mut zip, &name)?;
          visit_zip_classes(&mut nested, &format!("{name}!/"), descriptors, &mut buffer, &mut index)?;
        }
      }
    }
  }
  Ok(())
}

pub(super) fn check_cancelled(cancelled: &impl Fn() -> bool) -> EngineResult<()> {
  if cancelled() { Err(DecompError::cancelled()) } else { Ok(()) }
}

const BATCH_CLASSES: usize = 32;
const BATCH_BYTES: usize = 512 * 1024;
const RETAIN_CLASS_BYTES: usize = 128 * 1024;

#[derive(Default)]
struct ClassBatch {
  entries: Vec<(String, Vec<u8>)>,
  used: usize,
  bytes: usize,
}

impl ClassBatch {
  fn push(&mut self, entry: &str, buffer: &mut Vec<u8>) {
    self.bytes += buffer.len();
    if let Some((name, bytes)) = self.entries.get_mut(self.used) {
      name.clear();
      name.push_str(entry);
      std::mem::swap(bytes, buffer);
      if buffer.capacity() > RETAIN_CLASS_BYTES {
        *buffer = Vec::new();
      }
    } else {
      self.entries.push((entry.to_owned(), std::mem::take(buffer)));
    }
    self.used += 1;
  }

  fn is_full(&self) -> bool {
    self.used == BATCH_CLASSES || self.bytes >= BATCH_BYTES
  }
}

/// One thread streams and inflates entries while the caller parses and indexes the previous
/// batch. Transfer buffers by ownership and keep only one completed batch queued.
pub(super) fn visit_classes_pipelined(
  path: &Path, cancelled: &(impl Fn() -> bool + Sync), mut visit: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<()> {
  std::thread::scope(|scope| {
    let (send, ready) = sync_channel(1);
    let (recycle, reused) = sync_channel::<ClassBatch>(1);
    let reader = std::thread::Builder::new().name("rustflower-index-reader".into()).spawn_scoped(scope, move || {
      let cancelled_or_closed = |_| DecompError::cancelled();
      let read = || -> Result<()> {
        let mut batch = ClassBatch::default();
        let result = visit_class_buffers(&[path.to_path_buf()], true, |_, _, entry, bytes| {
          check_cancelled(cancelled)?;
          batch.push(entry, bytes);
          if batch.is_full() {
            send.send(std::mem::take(&mut batch)).map_err(cancelled_or_closed)?;
            batch = reused.try_recv().unwrap_or_default();
          }
          Ok(())
        });
        if batch.used != 0 {
          send.send(batch).map_err(cancelled_or_closed)?;
        }
        result
      };
      read().map_err(|error| error.to_string())
    })?;
    let consume = || -> Result<()> {
      for mut batch in ready {
        for (entry, bytes) in batch.entries.iter().take(batch.used) {
          check_cancelled(cancelled)?;
          visit(entry, bytes).map_err(|error| invalid_entry(path, entry, error))?;
        }
        batch.used = 0;
        batch.bytes = 0;
        let _ = recycle.try_send(batch);
      }
      Ok(())
    };
    let result = consume();
    let read = reader.join().map_err(|_| DecompError::illegal_state("the index reader thread failed"))?;
    result?;
    read.map_err(io::Error::other)?;
    Ok(())
  })
}

fn visit_zip_classes<R: Read + Seek>(
  zip: &mut ZipArchive<R>, prefix: &str, descriptors: bool, buffer: &mut Vec<u8>, visit: &mut impl FnMut(&str, &mut Vec<u8>) -> Result<()>,
) -> Result<()> {
  let mut qualified_entry = prefix.to_owned();
  for index in 0..zip.len() {
    let mut file = zip.by_index(index)?;
    if file.is_dir() {
      continue;
    }
    let name = file.name()?;
    let class = name.ends_with(CLASS_SUFFIX);
    if !class && !(descriptors && is_descriptor(&name)) {
      continue;
    }
    read_buffer(&mut file, class, buffer)?;
    let name = file.name()?;
    if prefix.is_empty() {
      visit(&name, buffer)?;
    } else {
      qualified_entry.truncate(prefix.len());
      qualified_entry.push_str(&name);
      visit(&qualified_entry, buffer)?;
    }
  }
  Ok(())
}

fn invalid_entry(path: &Path, entry: &str, error: impl std::fmt::Display) -> DecompError {
  DecompError::io(format!("{}!{entry}: {error}", dunce::simplified(path).display()))
}
