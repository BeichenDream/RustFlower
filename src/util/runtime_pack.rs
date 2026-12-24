//! The Java runtime built into the decompiler: what the decompiler reads of the classes of a JDK
//! (`resources/runtime.vfr`, made by the `pack_runtime` tool from the jmods of a JDK). No JDK is
//! needed to decompile, and no modules are opened and listed at every start.
//!
//! The classes are kept as class files without what the decompiler does not read of library
//! classes: the code of the methods (with the tables of the code) and the attributes its reader
//! skips. The constant pool entries only the dropped parts referred to are replaced by empty UTF8
//! entries, so that all indices stay the same and the kept parts are copied byte for byte: a class
//! read from the pack has the same structure as read from its module (checked for every class
//! when the pack is made). The classes of a package are compressed together in blocks; a class is
//! found by its name in a table sorted by name.
//!
//! Layout (little endian):
//! - `VFRT`, format (u32)
//! - Java version: length (u16), UTF-8
//! - modules: count (u16), each: name length (u16), name, flags (u8; 1: the boot class loader
//!   defines its classes)
//! - blocks: count (u32), each: offset in the data (u32), compressed length (u32), length (u32)
//! - classes, sorted by name: count (u32), each: offset of the name (u32), name length (u16),
//!   module (u16), block (u32), offset in the block (u32), length (u32)
//! - names: length (u32), the names
//! - data: length (u32), the blocks (raw deflate streams)

use std::cmp::Ordering;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use foldhash::{HashSet, HashSetExt};

use crate::error::{DecompError, Result};
use crate::structs::struct_class::StructClass;

/// The pack built into the decompiler (empty: none).
static BUILT_IN: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/resources/runtime.vfr"));

const MAGIC: &[u8] = b"VFRT";
const FORMAT: u32 = 1;
const CLASS_ENTRY: usize = 20;
const BLOCK_ENTRY: usize = 12;
/// The classes of a package are compressed together, in blocks of at most this many bytes.
const BLOCK_MAX: usize = 256 * 1024;
/// Uncompressed blocks kept for the next classes read (the classes of a package are often read
/// one after the other).
const CACHED_BLOCKS: usize = 8;

/// Modules defined to the boot class loader (whose classes `ClasspathHelper` sees through
/// `new ClassLoader(null) {}`).
pub const BOOT_MODULES: &[&str] = &[
  "java.base",
  "java.datatransfer",
  "java.desktop",
  "java.instrument",
  "java.logging",
  "java.management",
  "java.management.rmi",
  "java.naming",
  "java.prefs",
  "java.rmi",
  "java.security.sasl",
  "java.xml",
  "jdk.internal.vm.ci",
  "jdk.jfr",
  "jdk.management",
  "jdk.management.agent",
  "jdk.management.jfr",
  "jdk.naming.rmi",
  "jdk.net",
  "jdk.nio.mapmode",
  "jdk.sctp",
  "jdk.unsupported",
];

fn truncated() -> DecompError {
  DecompError::io("truncated runtime pack")
}

/// Reads the little endian fields of a pack.
struct Cursor<'a> {
  data: &'a [u8],
  pos: usize,
}

impl<'a> Cursor<'a> {
  fn take(&mut self, n: usize) -> Result<&'a [u8]> {
    let end = self.pos.checked_add(n).ok_or_else(truncated)?;
    let s = self.data.get(self.pos..end).ok_or_else(truncated)?;
    self.pos = end;
    Ok(s)
  }

  fn u8(&mut self) -> Result<u8> {
    self.take(1)?.first().copied().ok_or_else(truncated)
  }

  fn u16(&mut self) -> Result<u16> {
    let b = self.take(2)?;
    Ok(u16::from_le_bytes([b.first().copied().unwrap_or(0), b.get(1).copied().unwrap_or(0)]))
  }

  fn u32(&mut self) -> Result<u32> {
    le_u32(self.take(4)?, 0)
  }
}

fn le_u32(b: &[u8], at: usize) -> Result<u32> {
  let s = b.get(at..at + 4).ok_or_else(truncated)?;
  Ok(u32::from_le_bytes([s.first().copied().unwrap_or(0), s.get(1).copied().unwrap_or(0), s.get(2).copied().unwrap_or(0), s.get(3).copied().unwrap_or(0)]))
}

fn le_u16(b: &[u8], at: usize) -> Result<u16> {
  let s = b.get(at..at + 2).ok_or_else(truncated)?;
  Ok(u16::from_le_bytes([s.first().copied().unwrap_or(0), s.get(1).copied().unwrap_or(0)]))
}

/// A class of the pack (an entry of the class table).
struct ClassEntry {
  name_offset: usize,
  name_length: usize,
  module: usize,
  block: u32,
  offset: usize,
  length: usize,
}

// Install a slot before decompressing. Threads requesting other classes from
// the same block share both the work and the decoder's output allocation.
type CachedBlock = Arc<OnceLock<Result<Vec<u8>>>>;

#[cfg(test)]
#[path = "../../tests/runtime/blocks.rs"]
mod block_tests;

/// The classes of a Java runtime (see the module documentation).
pub struct RuntimePack {
  version: String,
  /// name, boot module
  modules: Vec<(String, bool)>,
  block_table: &'static [u8],
  block_count: usize,
  class_table: &'static [u8],
  class_count: usize,
  names: &'static [u8],
  data: &'static [u8],
  /// the latest uncompressed blocks, the latest first
  cache: Mutex<Vec<(u32, CachedBlock)>>,
}

/// The pack built into the decompiler, `None` without one (or if it cannot be read).
pub fn built_in() -> Option<&'static RuntimePack> {
  static PACK: OnceLock<Option<RuntimePack>> = OnceLock::new();
  PACK
    .get_or_init(|| {
      if BUILT_IN.is_empty() {
        return None;
      }
      RuntimePack::parse(BUILT_IN).ok()
    })
    .as_ref()
}

impl RuntimePack {
  pub fn parse(bytes: &'static [u8]) -> Result<RuntimePack> {
    let mut c = Cursor { data: bytes, pos: 0 };
    if c.take(4)? != MAGIC || c.u32()? != FORMAT {
      return Err(DecompError::io("not a runtime pack of this version"));
    }
    let len = c.u16()? as usize;
    let version = String::from_utf8_lossy(c.take(len)?).into_owned();
    let module_count = c.u16()? as usize;
    let mut modules = Vec::with_capacity(module_count);
    for _ in 0..module_count {
      let len = c.u16()? as usize;
      let name = String::from_utf8_lossy(c.take(len)?).into_owned();
      let flags = c.u8()?;
      modules.push((name, flags & 1 != 0));
    }
    let block_count = c.u32()? as usize;
    let block_table = c.take(block_count.checked_mul(BLOCK_ENTRY).ok_or_else(truncated)?)?;
    let class_count = c.u32()? as usize;
    let class_table = c.take(class_count.checked_mul(CLASS_ENTRY).ok_or_else(truncated)?)?;
    let len = c.u32()? as usize;
    let names = c.take(len)?;
    let len = c.u32()? as usize;
    let data = c.take(len)?;
    Ok(RuntimePack { version, modules, block_table, block_count, class_table, class_count, names, data, cache: Mutex::new(Vec::new()) })
  }

  /// The version of the Java runtime.
  pub fn version(&self) -> &str {
    &self.version
  }

  pub fn class_count(&self) -> usize {
    self.class_count
  }

  fn entry(&self, i: usize) -> Result<ClassEntry> {
    let at = i.checked_mul(CLASS_ENTRY).ok_or_else(truncated)?;
    let t = self.class_table;
    Ok(ClassEntry {
      name_offset: le_u32(t, at)? as usize,
      name_length: le_u16(t, at + 4)? as usize,
      module: le_u16(t, at + 6)? as usize,
      block: le_u32(t, at + 8)?,
      offset: le_u32(t, at + 12)? as usize,
      length: le_u32(t, at + 16)? as usize,
    })
  }

  fn name_of(&self, e: &ClassEntry) -> Result<&'static [u8]> {
    self.names.get(e.name_offset..e.name_offset + e.name_length).ok_or_else(truncated)
  }

  /// The class of the name (internal name), by binary search.
  fn find(&self, name: &str) -> Option<ClassEntry> {
    let key = name.as_bytes();
    let (mut lo, mut hi) = (0usize, self.class_count);
    while lo < hi {
      let mid = lo + (hi - lo) / 2;
      let e = self.entry(mid).ok()?;
      match self.name_of(&e).ok()?.cmp(key) {
        Ordering::Less => lo = mid + 1,
        Ordering::Greater => hi = mid,
        Ordering::Equal => return Some(e),
      }
    }
    None
  }

  /// Does the runtime have the class (internal name)?
  pub fn contains(&self, name: &str) -> bool {
    self.find(name).is_some()
  }

  /// The class file of the class (internal name), `None` if the runtime does not have it.
  pub fn class_bytes(&self, name: &str) -> Result<Option<Vec<u8>>> {
    match self.find(name) {
      Some(e) => self.bytes_of(&e).map(Some),
      None => Ok(None),
    }
  }

  /// [`RuntimePack::class_bytes`] of a class of a module of the boot class loader.
  pub fn boot_class_bytes(&self, name: &str) -> Result<Option<Vec<u8>>> {
    match self.find(name) {
      Some(e) if self.modules.get(e.module).is_some_and(|m| m.1) => self.bytes_of(&e).map(Some),
      _ => Ok(None),
    }
  }

  fn bytes_of(&self, e: &ClassEntry) -> Result<Vec<u8>> {
    let slot = self.block_slot(e.block);
    let block = slot.get_or_init(|| self.decode_block(e.block)).as_ref().map_err(Clone::clone)?;
    Ok(block.get(e.offset..e.offset + e.length).ok_or_else(truncated)?.to_vec())
  }

  /// Only the LRU update takes the cache lock. Never wait for a decoder while
  /// holding it: unrelated blocks can be loaded in parallel.
  fn block_slot(&self, b: u32) -> CachedBlock {
    let Ok(mut cache) = self.cache.lock() else { return CachedBlock::default() };
    if let Some(pos) = cache.iter().position(|(i, _)| *i == b) {
      let hit = cache.remove(pos);
      let slot = Arc::clone(&hit.1);
      cache.insert(0, hit);
      return slot;
    }
    let slot = CachedBlock::default();
    if cache.len() == CACHED_BLOCKS {
      cache.pop();
    }
    cache.insert(0, (b, Arc::clone(&slot)));
    slot
  }

  fn decode_block(&self, b: u32) -> Result<Vec<u8>> {
    let i = b as usize;
    if i >= self.block_count {
      return Err(truncated());
    }
    let at = i * BLOCK_ENTRY;
    let offset = le_u32(self.block_table, at)? as usize;
    let compressed = le_u32(self.block_table, at + 4)? as usize;
    let length = le_u32(self.block_table, at + 8)? as usize;
    let input = self.data.get(offset..offset + compressed).ok_or_else(truncated)?;
    let mut out = Vec::with_capacity(length);
    flate2::read::DeflateDecoder::new(input).read_to_end(&mut out).map_err(|e| DecompError::io(format!("runtime pack: {}", e)))?;
    if out.len() != length {
      return Err(truncated());
    }
    Ok(out)
  }
}

// ---------------------------------------------------------------------------------------------
// making a pack
// ---------------------------------------------------------------------------------------------

/// What [`build`] did.
#[derive(Debug, Default)]
pub struct BuildReport {
  pub version: String,
  pub modules: usize,
  pub classes: usize,
  pub blocks: usize,
  /// the size of the class files
  pub class_bytes: usize,
  /// the size of the kept parts of the class files
  pub kept_bytes: usize,
  /// the size of the pack
  pub pack_bytes: usize,
  /// classes kept whole (they could not be reduced)
  pub kept_whole: Vec<String>,
  /// classes whose reduced class file has another structure than the class file (kept whole)
  pub mismatches: Vec<String>,
}

/// A class of a pack being made.
struct PackedClass {
  name: String,
  module: usize,
  bytes: Vec<u8>,
}

/// Makes the pack of the Java runtime at `java_home` (from its `jmods`). With `verify`, every
/// reduced class file is read like a library class (see [`StructClass::create`]) and compared
/// with its class file (a decompiler context with the options to read them with must be set).
pub fn build(java_home: &Path, verify: bool) -> Result<(Vec<u8>, BuildReport)> {
  let mut report = BuildReport { version: java_version(java_home), ..BuildReport::default() };
  let jmods = java_home.join("jmods");
  let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&jmods)
    .map_err(|e| DecompError::io(format!("{}: {}", jmods.display(), e)))?
    .filter_map(|e| e.ok().map(|e| e.path()))
    .filter(|p| p.extension().is_some_and(|x| x == "jmod"))
    .collect();
  // the order the runtime is added in (see `jrt_finder::add_runtime`): of classes in several
  // modules the first one counts
  files.sort();

  let mut modules: Vec<(String, bool)> = Vec::with_capacity(files.len());
  let mut classes: Vec<PackedClass> = Vec::new();
  let mut seen: HashSet<String> = HashSet::new();
  for file in &files {
    let module = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let module_index = modules.len();
    modules.push((module.clone(), BOOT_MODULES.contains(&module.as_str())));
    let mut archive = crate::util::jrt_finder::open_jmod(file)?;
    for i in 0..archive.len() {
      let mut entry = archive.by_index(i).map_err(|e| DecompError::io(format!("{}: {}", file.display(), e)))?;
      let entry_name: String = entry.name().map(|n| n.into_owned()).map_err(|e| DecompError::io(format!("{}: {}", file.display(), e)))?;
      let name = match entry_name.strip_prefix("classes/").and_then(|n| n.strip_suffix(".class")) {
        Some(n) if !entry.is_dir() => n.to_string(),
        _ => continue,
      };
      if !seen.insert(name.clone()) {
        continue;
      }
      let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
      entry.read_to_end(&mut bytes).map_err(|e| DecompError::io(format!("{}!{}: {}", file.display(), name, e)))?;
      report.classes += 1;
      report.class_bytes += bytes.len();
      let kept: Option<Vec<u8>> = if name.ends_with("module-info") {
        // (read as a whole, with its module attribute)
        None
      } else {
        match reduce_class(&bytes) {
          Ok(r) => Some(r),
          Err(_) => {
            report.kept_whole.push(name.clone());
            None
          }
        }
      };
      let kept = match kept {
        Some(r) if verify => match same_structure(&bytes, &r) {
          Ok(true) => r,
          _ => {
            report.mismatches.push(name.clone());
            bytes
          }
        },
        Some(r) => r,
        None => bytes,
      };
      report.kept_bytes += kept.len();
      classes.push(PackedClass { name, module: module_index, bytes: kept });
    }
  }
  report.modules = modules.len();

  // blocks: the classes of a package (in their modules), at most `BLOCK_MAX` bytes each
  let package = |n: &str| -> String { n.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default() };
  classes.sort_by(|a, b| (a.module, package(&a.name), &a.name).cmp(&(b.module, package(&b.name), &b.name)));
  // name -> (block, offset, length, module)
  let mut table: Vec<(String, usize, u32, usize, usize)> = Vec::with_capacity(classes.len());
  let mut blocks: Vec<(usize, usize, usize)> = Vec::new();
  let mut data: Vec<u8> = Vec::new();
  let mut current: Vec<u8> = Vec::new();
  let mut current_key: Option<(usize, String)> = None;
  let flush = |current: &mut Vec<u8>, data: &mut Vec<u8>, blocks: &mut Vec<(usize, usize, usize)>| -> Result<()> {
    if current.is_empty() {
      return Ok(());
    }
    let offset = data.len();
    zopfli::compress(zopfli::Options::default(), zopfli::Format::Deflate, current.as_slice(), &mut *data)
      .map_err(|e| DecompError::io(e.to_string()))?;
    blocks.push((offset, data.len() - offset, current.len()));
    current.clear();
    Ok(())
  };
  for c in &classes {
    let key = (c.module, package(&c.name));
    if current_key.as_ref() != Some(&key) || current.len() + c.bytes.len() > BLOCK_MAX {
      flush(&mut current, &mut data, &mut blocks)?;
      current_key = Some(key);
    }
    table.push((c.name.clone(), c.module, blocks.len() as u32, current.len(), c.bytes.len()));
    current.extend_from_slice(&c.bytes);
  }
  flush(&mut current, &mut data, &mut blocks)?;
  report.blocks = blocks.len();
  table.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

  let mut out: Vec<u8> = Vec::new();
  out.extend_from_slice(MAGIC);
  out.extend_from_slice(&FORMAT.to_le_bytes());
  push_str16(&mut out, &report.version)?;
  out.extend_from_slice(&u16::try_from(modules.len()).map_err(|_| DecompError::io("too many modules"))?.to_le_bytes());
  for (name, boot) in &modules {
    push_str16(&mut out, name)?;
    out.push(u8::from(*boot));
  }
  out.extend_from_slice(&u32_of(blocks.len())?.to_le_bytes());
  for (offset, compressed, length) in &blocks {
    out.extend_from_slice(&u32_of(*offset)?.to_le_bytes());
    out.extend_from_slice(&u32_of(*compressed)?.to_le_bytes());
    out.extend_from_slice(&u32_of(*length)?.to_le_bytes());
  }
  let mut names: Vec<u8> = Vec::new();
  out.extend_from_slice(&u32_of(table.len())?.to_le_bytes());
  for (name, module, block, offset, length) in &table {
    out.extend_from_slice(&u32_of(names.len())?.to_le_bytes());
    out.extend_from_slice(&u16::try_from(name.len()).map_err(|_| DecompError::io("class name too long"))?.to_le_bytes());
    out.extend_from_slice(&u16::try_from(*module).map_err(|_| DecompError::io("too many modules"))?.to_le_bytes());
    out.extend_from_slice(&block.to_le_bytes());
    out.extend_from_slice(&u32_of(*offset)?.to_le_bytes());
    out.extend_from_slice(&u32_of(*length)?.to_le_bytes());
    names.extend_from_slice(name.as_bytes());
  }
  out.extend_from_slice(&u32_of(names.len())?.to_le_bytes());
  out.extend_from_slice(&names);
  out.extend_from_slice(&u32_of(data.len())?.to_le_bytes());
  out.extend_from_slice(&data);
  report.pack_bytes = out.len();
  Ok((out, report))
}

fn u32_of(n: usize) -> Result<u32> {
  u32::try_from(n).map_err(|_| DecompError::io("runtime pack too large"))
}

fn push_str16(out: &mut Vec<u8>, s: &str) -> Result<()> {
  out.extend_from_slice(&u16::try_from(s.len()).map_err(|_| DecompError::io("string too long"))?.to_le_bytes());
  out.extend_from_slice(s.as_bytes());
  Ok(())
}

/// `JAVA_VERSION` of the `release` file of a Java home.
fn java_version(java_home: &Path) -> String {
  std::fs::read_to_string(java_home.join("release"))
    .ok()
    .and_then(|r| r.lines().find_map(|l| l.strip_prefix("JAVA_VERSION=").map(|v| v.trim_matches('"').to_string())))
    .unwrap_or_else(|| "unknown".to_string())
}

/// Is the structure of the reduced class file `reduced` (see [`reduce_class`]) the structure of
/// `original`, both read as library classes?
fn same_structure(original: &[u8], reduced: &[u8]) -> Result<bool> {
  Ok(structure(original)? == structure(reduced)?)
}

/// What the decompiler reads of a library class (all but its constant pool).
fn structure(bytes: &[u8]) -> Result<String> {
  let cl = StructClass::create(bytes, false, None, None)?;
  Ok(format!(
    "{} {} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
    cl.access_flags,
    cl.qualified_name,
    cl.super_class,
    cl.get_interfaces(),
    cl.get_interface_names(),
    cl.signature(),
    cl.get_fields(),
    cl.get_methods(),
    cl.attributes
  ))
}

// ---------------------------------------------------------------------------------------------
// reducing a class file
// ---------------------------------------------------------------------------------------------

/// The attributes the decompiler reads of a library class, field or method (it skips all others;
/// it does not keep the code of a library method).
const KEPT_ATTRIBUTES: &[&[u8]] = &[
  b"InnerClasses",
  b"Signature",
  b"AnnotationDefault",
  b"Exceptions",
  b"EnclosingMethod",
  b"RuntimeVisibleAnnotations",
  b"RuntimeInvisibleAnnotations",
  b"RuntimeVisibleParameterAnnotations",
  b"RuntimeInvisibleParameterAnnotations",
  b"RuntimeVisibleTypeAnnotations",
  b"RuntimeInvisibleTypeAnnotations",
  b"ConstantValue",
  b"BootstrapMethods",
  b"Synthetic",
  b"Deprecated",
  b"MethodParameters",
  b"Module",
  b"Record",
  b"PermittedSubclasses",
  b"SourceFile",
  b"NestHost",
];

fn malformed() -> DecompError {
  DecompError::io("malformed class file")
}

fn be_u8(d: &[u8], at: usize) -> Result<u8> {
  d.get(at).copied().ok_or_else(malformed)
}

fn be_u16(d: &[u8], at: usize) -> Result<u16> {
  let s = d.get(at..at + 2).ok_or_else(malformed)?;
  Ok(u16::from_be_bytes([s.first().copied().unwrap_or(0), s.get(1).copied().unwrap_or(0)]))
}

fn be_u32(d: &[u8], at: usize) -> Result<u32> {
  let s = d.get(at..at + 4).ok_or_else(malformed)?;
  Ok(u32::from_be_bytes([s.first().copied().unwrap_or(0), s.get(1).copied().unwrap_or(0), s.get(2).copied().unwrap_or(0), s.get(3).copied().unwrap_or(0)]))
}

/// An entry of a constant pool: tag, bytes in the class file, the entries it refers to.
struct PoolEntry {
  tag: u8,
  start: usize,
  end: usize,
  refs: [u16; 2],
}

/// The entries of the constant pool of a class file (by index; `None`: the second slot of a long
/// or double constant) and the end of the pool.
fn read_pool(d: &[u8]) -> Result<(Vec<Option<PoolEntry>>, usize)> {
  let count = be_u16(d, 8)? as usize;
  let mut entries: Vec<Option<PoolEntry>> = Vec::with_capacity(count);
  entries.push(None);
  let mut pos = 10usize;
  while entries.len() < count {
    let tag = be_u8(d, pos)?;
    let start = pos;
    pos += 1;
    let mut refs = [0u16; 2];
    match tag {
      1 => pos += 2 + be_u16(d, pos)? as usize,
      7 | 8 | 16 | 19 | 20 => {
        refs[0] = be_u16(d, pos)?;
        pos += 2;
      }
      15 => {
        refs[0] = be_u16(d, pos + 1)?;
        pos += 3;
      }
      9..=12 => {
        refs = [be_u16(d, pos)?, be_u16(d, pos + 2)?];
        pos += 4;
      }
      // (the first u2 of a dynamic constant is an index into the bootstrap methods)
      17 | 18 => {
        refs[0] = be_u16(d, pos + 2)?;
        pos += 4;
      }
      3 | 4 => pos += 4,
      5 | 6 => pos += 8,
      _ => return Err(malformed()),
    }
    if pos > d.len() {
      return Err(malformed());
    }
    entries.push(Some(PoolEntry { tag, start, end: pos, refs }));
    if tag == 5 || tag == 6 {
      entries.push(None);
    }
  }
  Ok((entries, pos))
}

fn utf8_of<'d>(d: &'d [u8], entries: &[Option<PoolEntry>], index: u16) -> Option<&'d [u8]> {
  match entries.get(index as usize) {
    Some(Some(e)) if e.tag == 1 => d.get(e.start + 3..e.end),
    _ => None,
  }
}

/// Collects the pool indices an element value refers to; returns its end.
fn element_value(d: &[u8], pos: usize, refs: &mut Vec<u16>) -> Result<usize> {
  let tag = be_u8(d, pos)?;
  let pos = pos + 1;
  match tag {
    b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' | b's' | b'c' => {
      refs.push(be_u16(d, pos)?);
      Ok(pos + 2)
    }
    b'e' => {
      refs.push(be_u16(d, pos)?);
      refs.push(be_u16(d, pos + 2)?);
      Ok(pos + 4)
    }
    b'@' => annotation(d, pos, refs),
    b'[' => {
      let n = be_u16(d, pos)?;
      let mut p = pos + 2;
      for _ in 0..n {
        p = element_value(d, p, refs)?;
      }
      Ok(p)
    }
    _ => Err(malformed()),
  }
}

fn annotation(d: &[u8], pos: usize, refs: &mut Vec<u16>) -> Result<usize> {
  refs.push(be_u16(d, pos)?);
  let n = be_u16(d, pos + 2)?;
  let mut p = pos + 4;
  for _ in 0..n {
    refs.push(be_u16(d, p)?);
    p = element_value(d, p + 2, refs)?;
  }
  Ok(p)
}

/// A type annotation outside of code.
fn type_annotation(d: &[u8], pos: usize, refs: &mut Vec<u16>) -> Result<usize> {
  let target = be_u8(d, pos)?;
  let mut p = pos + 1;
  p += match target {
    0x00 | 0x01 | 0x16 => 1,
    0x10 | 0x17 | 0x11 | 0x12 => 2,
    0x13..=0x15 => 0,
    // (targets in code: not in a library class without its code)
    _ => return Err(malformed()),
  };
  let path = be_u8(d, p)? as usize;
  p += 1 + 2 * path;
  annotation(d, p, refs)
}

/// Collects the pool indices an attribute (name, content) refers to.
fn attribute_refs(name: &[u8], c: &[u8], d: &[u8], entries: &[Option<PoolEntry>], refs: &mut Vec<u16>) -> Result<()> {
  match name {
    b"Signature" | b"SourceFile" | b"ConstantValue" | b"NestHost" => refs.push(be_u16(c, 0)?),
    b"Exceptions" | b"PermittedSubclasses" => {
      for k in 0..be_u16(c, 0)? as usize {
        refs.push(be_u16(c, 2 + 2 * k)?);
      }
    }
    b"InnerClasses" => {
      for k in 0..be_u16(c, 0)? as usize {
        for j in 0..3 {
          refs.push(be_u16(c, 2 + 8 * k + 2 * j)?);
        }
      }
    }
    b"EnclosingMethod" => {
      refs.push(be_u16(c, 0)?);
      refs.push(be_u16(c, 2)?);
    }
    b"RuntimeVisibleAnnotations" | b"RuntimeInvisibleAnnotations" => {
      let mut p = 2;
      for _ in 0..be_u16(c, 0)? {
        p = annotation(c, p, refs)?;
      }
    }
    b"RuntimeVisibleParameterAnnotations" | b"RuntimeInvisibleParameterAnnotations" => {
      let mut p = 1;
      for _ in 0..be_u8(c, 0)? {
        let n = be_u16(c, p)?;
        p += 2;
        for _ in 0..n {
          p = annotation(c, p, refs)?;
        }
      }
    }
    b"RuntimeVisibleTypeAnnotations" | b"RuntimeInvisibleTypeAnnotations" => {
      let mut p = 2;
      for _ in 0..be_u16(c, 0)? {
        p = type_annotation(c, p, refs)?;
      }
    }
    b"AnnotationDefault" => {
      element_value(c, 0, refs)?;
    }
    b"MethodParameters" => {
      for k in 0..be_u8(c, 0)? as usize {
        refs.push(be_u16(c, 1 + 4 * k)?);
      }
    }
    b"BootstrapMethods" => {
      let mut p = 2;
      for _ in 0..be_u16(c, 0)? {
        refs.push(be_u16(c, p)?);
        let args = be_u16(c, p + 2)? as usize;
        for k in 0..args {
          refs.push(be_u16(c, p + 4 + 2 * k)?);
        }
        p += 4 + 2 * args;
      }
    }
    b"Record" => {
      let mut p = 2;
      for _ in 0..be_u16(c, 0)? {
        refs.push(be_u16(c, p)?);
        refs.push(be_u16(c, p + 2)?);
        let attributes = be_u16(c, p + 4)?;
        p += 6;
        for _ in 0..attributes {
          let name_index = be_u16(c, p)?;
          let len = be_u32(c, p + 2)? as usize;
          refs.push(name_index);
          let content = c.get(p + 6..p + 6 + len).ok_or_else(malformed)?;
          if let Some(inner) = utf8_of(d, entries, name_index) {
            attribute_refs(inner, content, d, entries, refs)?;
          }
          p += 6 + len;
        }
      }
    }
    // (a module attribute is only read of a module-info, which is kept whole)
    b"Module" => return Err(malformed()),
    _ => {}
  }
  Ok(())
}

/// The attributes at `pos` that the decompiler reads, with the pool indices they refer to;
/// returns the end of the attributes.
fn kept_attributes(d: &[u8], pos: usize, entries: &[Option<PoolEntry>], out: &mut Vec<u8>, refs: &mut Vec<u16>) -> Result<usize> {
  let count = be_u16(d, pos)?;
  let mut p = pos + 2;
  let mut kept: Vec<&[u8]> = Vec::new();
  for _ in 0..count {
    let name_index = be_u16(d, p)?;
    let len = be_u32(d, p + 2)? as usize;
    let whole = d.get(p..p + 6 + len).ok_or_else(malformed)?;
    if let Some(name) = utf8_of(d, entries, name_index) {
      if KEPT_ATTRIBUTES.contains(&name) {
        refs.push(name_index);
        attribute_refs(name, whole.get(6..).ok_or_else(malformed)?, d, entries, refs)?;
        kept.push(whole);
      }
    }
    p += 6 + len;
  }
  out.extend_from_slice(&u16::try_from(kept.len()).map_err(|_| malformed())?.to_be_bytes());
  for a in kept {
    out.extend_from_slice(a);
  }
  Ok(p)
}

/// The class file without the code of its methods and without the attributes the decompiler
/// does not read of library classes; the constant pool entries only the dropped parts referred
/// to are replaced by empty UTF8 entries (the indices stay the same).
pub fn reduce_class(d: &[u8]) -> Result<Vec<u8>> {
  let (entries, pool_end) = read_pool(d)?;
  let mut refs: Vec<u16> = Vec::new();
  let mut body: Vec<u8> = Vec::with_capacity(d.len() / 2);

  // access flags, this class, super class, interfaces
  let mut p = pool_end;
  body.extend_from_slice(d.get(p..p + 6).ok_or_else(malformed)?);
  refs.push(be_u16(d, p + 2)?);
  refs.push(be_u16(d, p + 4)?);
  p += 6;
  let interfaces = be_u16(d, p)? as usize;
  body.extend_from_slice(d.get(p..p + 2 + 2 * interfaces).ok_or_else(malformed)?);
  for k in 0..interfaces {
    refs.push(be_u16(d, p + 2 + 2 * k)?);
  }
  p += 2 + 2 * interfaces;
  // fields, methods
  for _ in 0..2 {
    let count = be_u16(d, p)?;
    body.extend_from_slice(&count.to_be_bytes());
    p += 2;
    for _ in 0..count {
      body.extend_from_slice(d.get(p..p + 6).ok_or_else(malformed)?);
      refs.push(be_u16(d, p + 2)?);
      refs.push(be_u16(d, p + 4)?);
      p = kept_attributes(d, p + 6, &entries, &mut body, &mut refs)?;
    }
  }
  p = kept_attributes(d, p, &entries, &mut body, &mut refs)?;
  if p != d.len() {
    return Err(malformed());
  }

  // the entries the kept parts refer to (directly or through other entries)
  let mut used = vec![false; entries.len()];
  while let Some(i) = refs.pop() {
    let slot = used.get_mut(i as usize).ok_or_else(malformed)?;
    if i == 0 || *slot {
      continue;
    }
    *slot = true;
    if let Some(Some(e)) = entries.get(i as usize) {
      refs.extend(e.refs.iter().copied().filter(|r| *r != 0));
    }
  }
  let mut out = Vec::with_capacity(body.len() + pool_end / 2);
  out.extend_from_slice(d.get(..10).ok_or_else(malformed)?);
  for (i, e) in entries.iter().enumerate().skip(1) {
    let Some(e) = e else { continue };
    if used.get(i).copied().unwrap_or(false) {
      out.extend_from_slice(d.get(e.start..e.end).ok_or_else(malformed)?);
    } else {
      // an empty UTF8 entry in every slot of the entry
      out.extend_from_slice(&[1, 0, 0]);
      if e.tag == 5 || e.tag == 6 {
        out.extend_from_slice(&[1, 0, 0]);
      }
    }
  }
  out.extend_from_slice(&body);
  Ok(out)
}
