pub(super) mod catalog;
mod methods;
mod routes;
mod symbols;

use std::cmp::Ordering;
use std::fs::File;
use std::hash::{BuildHasher, Hash};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use arcstr::ArcStr;
use fixedbitset::FixedBitSet;
use foldhash::fast::RandomState;
use hashbrown::{hash_table::Entry, HashTable};
use memchr::memmem::Finder;
use memmap2::Mmap;
use crate::code::code_constants::ACC_INTERFACE;
use crate::structs::attr::CodeLocation;
use crate::structs::consts::ConstantPoolScratch;
use crate::structs::struct_class::StructClass;
use crate::DecompError;
use zerocopy::byteorder::little_endian::{U16, U32};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::flat_file::{compact_posting, unpack_posting, GroupView, Groups, Posting, PostingBuffer, Span, Writer};
use super::hierarchy::Hierarchy;
use super::input::{check_cancelled, visit_classes, visit_classes_pipelined, visit_index_entries};
use super::inspection::{OutgoingCall, TypeUse, TypeUseKind};
use super::method_query::MethodSearch;
use super::routes as web;
use super::model::{
  literals, read_index_class, virtual_call, visit_references, DescriptorMatch, Hit, Query, ReferencePattern, ReferencedTarget, Result, Target,
  DYNAMIC, METHOD, STRING,
};
use super::modifiers;
use super::scope::{ArchivePager, Scope};
use super::string_pool::{PoolStats, PoolTables, StringPool, StringPoolBuilder};
use super::type_metadata::{visit_types, UseSite};
use catalog::{Catalog, CatalogTables, ClassMetadata, NO_NAME};
use methods::{MethodRow, MethodTable};
use symbols::SymbolTable;

#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct ClassRow {
  jar: U32,
  entry: U32,
}

#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct FieldRow {
  flags: U16,
  name: U32,
  descriptor: U32,
}

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct CallRow {
  target: U32,
  pc: U16,
  opcode: u8,
}

#[derive(Default)]
struct Calls {
  starts: Vec<U32>,
  pending: Vec<CallRow>,
  written: usize,
}

impl Calls {
  // References are visited in method order. Store the method offset once instead of its ID on every call.
  fn push(&mut self, writer: &mut Writer, method: u32, row: CallRow) -> Result<()> {
    let end = usize::try_from(u64::from(method) + 1)?;
    if self.starts.len() < end {
      self.starts.resize(end, U32::new(u32::try_from(self.written + self.pending.len())?));
    }
    self.pending.push(row);
    if self.pending.len() == 2048 {
      self.flush(writer)?;
    }
    Ok(())
  }

  fn flush(&mut self, writer: &mut Writer) -> Result<()> {
    writer.write(self.pending.as_bytes())?;
    self.written += self.pending.len();
    self.pending.clear();
    Ok(())
  }

  fn write(mut self, writer: &mut Writer, methods: usize) -> Result<Groups> {
    self.flush(writer)?;
    let records = writer.span_from(0);
    let slots = usize::try_from(u64::from(u32::try_from(methods)?) + 1)?;
    self.starts.resize(slots, U32::new(u32::try_from(self.written)?));
    writer.grouped_rows(self.starts, records)
  }
}

#[derive(Clone, Copy, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct TypeUseRow {
  class: U32,
  member: U32,
  /// Lower bits hold TypeUseKind, higher bits select the field or method table.
  tag: u8,
}

const USE_KIND_MASK: u8 = 0x0F;
const USE_FIELD: u8 = 0x10;
const USE_METHOD: u8 = 0x20;

#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct LiteralRow {
  class: U32,
  constant: U16,
}

#[derive(Clone, Copy, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct ReferenceRow {
  method: U32,
  pc: U16,
  opcode: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct Symbol {
  kind: u8,
  owner: U32,
  name: U32,
  descriptor: U32,
}

impl Symbol {
  // Match the build-time sort order. Most comparisons stop before the name or
  // descriptor. The mapped bytes are already in UTF-8 lexicographic order.
  fn compare_family(self, names: &GroupView<'_, u8>, target: Target<'_>) -> Ordering {
    i64::from(self.kind).cmp(&target.kind)
      .then_with(|| names.get(self.owner.get()).cmp(&Some(target.owner.as_bytes())))
      .then_with(|| names.get(self.name.get()).cmp(&Some(target.name.as_bytes())))
  }
}

#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct SymbolRow {
  symbol: Symbol,
  target: U32,
}

#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct Tables {
  classes: Span,
  methods: MethodTable,
  fields: Span,
  symbols: SymbolTable,
  names: Groups,
  literals: Groups,
  references: Groups,
  outgoing: Groups,
  type_uses: Groups,
  routes: Span,
  interceptors: Span,
  security: Span,
  route_warnings: Span,
  catalog: CatalogTables,
  pool: PoolTables,
}

pub struct FlatCollection {
  map: Mmap,
  tables: Tables,
  pool: StringPool,
  catalog_warm: OnceLock<crate::Result<()>>,
  _file: File,
}

pub struct FlatResult<S = String> {
  pub hits: Vec<Hit<S>>,
  pub pool_scan: Option<(usize, Duration)>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ReferenceHit<'a> {
  pub jar: usize,
  pub entry: &'a str,
  pub method_ordinal: usize,
  pub name: &'a str,
  pub descriptor: &'a str,
  pub pc: i32,
  pub opcode: i32,
  pub via_hierarchy: bool,
  pub target: Arc<ReferencedTarget>,
  pub class_id: u32,
}

impl<'a> ReferenceHit<'a> {
  fn into_hit<S>(self, jar: Option<usize>, text: impl Fn(&'a str) -> S) -> Hit<S> {
    Hit::Reference {
      jar: jar.unwrap_or(self.jar),
      entry: text(self.entry),
      method_ordinal: self.method_ordinal,
      name: text(self.name),
      descriptor: text(self.descriptor),
      pc: self.pc,
      opcode: self.opcode,
      via_hierarchy: self.via_hierarchy,
      target: self.target,
      class_id: self.class_id,
    }
  }
}

pub fn query_with_hierarchy(
  query: &Query,
  hierarchy: Option<&Hierarchy>,
  search: impl FnOnce(&Query, &[Target<'_>]) -> Result<FlatResult>,
) -> Result<FlatResult> {
  let hierarchy = || hierarchy.ok_or_else(|| DecompError::illegal_state("missing class hierarchy"));
  match query {
    Query::Subtypes { owner, direct, include_interfaces } => {
      let mut hits = hierarchy()?.subtypes(owner, *direct, *include_interfaces);
      hits.sort_unstable();
      Ok(FlatResult { hits, pool_scan: None })
    }
    Query::DispatchReferences(method) => search(query, &hierarchy()?.dispatch_targets(method.reference())),
    _ => search(query, &[]),
  }
}

impl FlatCollection {
  pub fn build(jars: &[PathBuf], mut hierarchy: Option<&mut Hierarchy>) -> Result<Self> {
    let mut builder = Builder::default();
    let mut scratch = IndexScratch::default();
    let mut writer = Writer::new()?;
    visit_classes(jars, |jar, entry, bytes| builder.index_class(jar, entry, bytes, hierarchy.as_deref_mut(), &mut scratch, &mut writer))?;
    drop(scratch);
    builder.finish(writer)
  }

  pub(super) fn build_input(path: &Path, workers: usize, cancelled: &(impl Fn() -> bool + Sync)) -> Result<Self> {
    let mut builder = Builder::default();
    let mut scratch = IndexScratch::default();
    let mut writer = Writer::new()?;
    let mut index = |entry: &str, bytes: &[u8]| {
      if entry.ends_with(crate::structs::source::CLASS_SUFFIX) {
        builder.index_class(0, entry, bytes, None, &mut scratch, &mut writer)
      } else {
        builder.index_routes(entry, |emit| web::descriptor_routes(entry, bytes, emit))
      }
    };
    if workers > 1 {
      visit_classes_pipelined(path, cancelled, index)?;
    } else {
      visit_index_entries(path, |entry, bytes| {
        check_cancelled(cancelled)?;
        index(entry, bytes)
      })?;
    }
    check_cancelled(cancelled)?;
    drop(scratch);
    builder.finish(writer)
  }

  #[cfg(feature = "search-mcp")]
  pub(super) fn build_catalog(path: &std::path::Path, cancelled: impl Fn() -> bool) -> Result<Self> {
    use super::model::read_class;
    use crate::structs::struct_class::ReadMode;

    let mut builder = Builder::default();
    visit_classes(&[path.to_path_buf()], |jar, entry, bytes| {
      if cancelled() {
        return Err(DecompError::cancelled().into());
      }
      builder.index_definition(jar, entry, &read_class(bytes, ReadMode::Shape)?)?;
      Ok(())
    })?;
    builder.finish(Writer::new()?)
  }

  pub(super) fn catalog(&self) -> crate::Result<Catalog<'_>> {
    Catalog::new(&self.map, &self.tables)
  }

  pub(super) fn library_entry(&self, name: &str) -> crate::Result<Option<&str>> {
    Catalog::lookup_library_entry(&self.map, &self.tables, name)
  }

  pub(super) fn warm_catalog(&self) -> crate::Result<()> {
    self.catalog_warm.get_or_init(|| {
      self.tables.catalog.touch_pages(&self.map)?;
      self.tables.classes.touch_pages(&self.map)?;
      self.tables.methods.touch_pages(&self.map)?;
      self.tables.names.touch_pages(&self.map)
    }).clone()
  }

  pub(super) fn class_name(&self, class_id: u32) -> Option<&str> {
    let class = self.tables.catalog.metadata.rows::<ClassMetadata>(&self.map).ok()?.get(class_id as usize)?;
    text(&self.tables.names.view(&self.map).ok()?, class.name)
  }

  pub(super) fn name_bytes(&self, name: U32) -> Option<&[u8]> {
    self.tables.names.view(&self.map).ok()?.get(name.get())
  }

  pub(super) fn entry_name(&self, class_id: u32) -> Option<&str> {
    let class = self.tables.classes.rows::<ClassRow>(&self.map).ok()?.get(class_id as usize)?;
    text(&self.tables.names.view(&self.map).ok()?, class.entry)
  }

  pub(super) fn outgoing<'a>(&'a self, jar: usize, method: &MethodSearch, output: &mut Vec<OutgoingCall<'a>>) -> Result<()> {
    let catalog = self.catalog()?;
    let names = self.tables.names.view(&self.map)?;
    let calls = self.tables.outgoing.view::<CallRow>(&self.map)?;
    let symbols = self.tables.symbols.view(&self.map)?;
    let position = self.tables.symbols.positions(&self.map)?;
    let pattern = method.reference();
    for class in catalog.definitions(&method.owner) {
      for (index, caller) in catalog.method_rows(class) {
        if caller.name != method.name || !pattern.matches_descriptor(caller.descriptor) {
          continue;
        }
        for site in calls.get(u32::try_from(index)?).ok_or_else(invalid_id)? {
          let pos = position(site.target.get()).ok_or_else(invalid_id)?;
          let symbol = symbols.get(pos).ok_or_else(invalid_id)?;
          let target = member_target(&names, symbol.symbol).ok_or_else(invalid_id)?;
          output.push(OutgoingCall {
            jar, entry: class.entry, owner: class.name, method: caller.name, descriptor: caller.descriptor,
            pc: i32::from(site.pc.get()), opcode: i32::from(site.opcode),
            target_owner: target.owner, target_method: target.name, target_descriptor: target.descriptor,
            dynamic: target.kind == DYNAMIC, resolved: None,
          });
        }
      }
    }
    Ok(())
  }

  pub(super) fn type_use_count(&self, owner: &str, kind: Option<TypeUseKind>, selected: Option<&FixedBitSet>) -> Result<usize> {
    let Some(id) = self.find_symbol(Target::class(owner))? else { return Ok(0) };
    let bytecode = if kind.is_none_or(|kind| kind == TypeUseKind::Bytecode) {
      self.count_rows(id, false, selected)?
    } else {
      0
    };
    if kind == Some(TypeUseKind::Bytecode) {
      return Ok(bytecode);
    }
    let rows = self.tables.type_uses.view::<TypeUseRow>(&self.map)?.get(id).ok_or_else(invalid_id)?;
    Ok(bytecode + if kind.is_none() && selected.is_none() {
      rows.len()
    } else {
      rows.iter().filter(|row| {
        kind.is_none_or(|kind| row.tag & USE_KIND_MASK == kind as u8)
          && selected.is_none_or(|classes| classes.contains(row.class.get() as usize))
      }).count()
    })
  }

  pub(super) fn type_uses<'a>(
    &'a self, jar: usize, owner: &str, kind: Option<TypeUseKind>, selected: Option<&FixedBitSet>, output: &mut Vec<TypeUse<'a>>,
  ) -> Result<()> {
    let target = Target::class(owner);
    let Some(id) = self.find_target(target)? else { return Ok(()) };
    if kind.is_none_or(|kind| kind == TypeUseKind::Bytecode) {
      self.references(id, target, false, selected, output, |hit| TypeUse {
        jar, entry: hit.entry, class: self.class_name(hit.class_id).unwrap_or(""), kind: TypeUseKind::Bytecode,
        member: Some(hit.name), descriptor: Some(hit.descriptor), pc: Some(hit.pc), opcode: Some(hit.opcode),
      })?;
    }
    if kind != Some(TypeUseKind::Bytecode) {
      let names = self.tables.names.view(&self.map)?;
      let fields = self.tables.fields.rows::<FieldRow>(&self.map)?;
      let methods = self.tables.methods.view(&self.map)?;
      let uses = self.tables.type_uses.view::<TypeUseRow>(&self.map)?;
      for row in uses.get(id).ok_or_else(invalid_id)? {
        let use_kind = TypeUseKind::from_tag(row.tag & USE_KIND_MASK).ok_or_else(invalid_id)?;
        if kind.is_some_and(|kind| kind != use_kind) || selected.is_some_and(|classes| !classes.contains(row.class.get() as usize)) {
          continue;
        }
        let class_id = row.class.get();
        let member = row.member.get() as usize;
        let (name, descriptor) = match row.tag & !USE_KIND_MASK {
          USE_FIELD => {
            let field = fields.get(member).ok_or_else(invalid_id)?;
            (text(&names, field.name), text(&names, field.descriptor))
          }
          USE_METHOD => {
            let method = methods.get(member).ok_or_else(invalid_id)?;
            (text(&names, method.name), text(&names, method.descriptor))
          }
          0 => (None, None),
          _ => return Err(invalid_id().into()),
        };
        output.push(TypeUse {
          jar, entry: self.entry_name(class_id).ok_or_else(invalid_id)?, class: self.class_name(class_id).unwrap_or(""), kind: use_kind,
          member: name, descriptor, pc: None, opcode: None,
        });
      }
    }
    Ok(())
  }

  pub(super) fn named_methods<'a, 'q>(&'a self, class_id: u32, name: &'q str, hash: u32)
    -> Option<impl Iterator<Item = (&'a [u8], i32)> + use<'a, 'q>> {
    Catalog::named_methods(&self.map, &self.tables, class_id, name, hash)
  }

  pub fn disk_bytes(&self) -> u64 {
    self.map.len() as u64
  }

  pub fn pool_stats(&self) -> PoolStats {
    self.pool.stats()
  }

  pub fn query(&self, query: &Query, aliases: &[Target<'_>]) -> Result<FlatResult> {
    let mut hits = Vec::new();
    let pool_scan = if let Some(pattern) = query.reference() {
      self.query_references(pattern, aliases, None, &mut hits, |hit| hit.into_hit(None, str::to_owned))?;
      None
    } else {
      Some(self.query_literals(&Finder::new(query.needle()), None, None, &mut Scope::default().pager(), &mut hits, str::to_owned)?)
    };
    hits.sort_unstable();
    Ok(FlatResult { hits, pool_scan })
  }

  pub(super) fn references_into<'a>(
    &'a self, pattern: ReferencePattern<'_>, aliases: &[Target<'_>], jar: usize, selected: Option<&FixedBitSet>,
    hits: &mut Vec<Hit<&'a str>>,
  ) -> Result<()> {
    self.query_references(pattern, aliases, selected, hits, |hit| hit.into_hit(Some(jar), std::convert::identity))
  }

  pub(super) fn call_references<'a>(
    &'a self, pattern: ReferencePattern<'_>, aliases: &[Target<'_>], jar: usize, hits: &mut Vec<ReferenceHit<'a>>,
  ) -> Result<()> {
    let start = hits.len();
    self.query_references(pattern, aliases, None, hits, |mut hit| {
      hit.jar = jar;
      hit
    })?;
    hits.get_mut(start..).ok_or_else(invalid_id)?.sort_unstable();
    Ok(())
  }

  fn query_references<'a, T>(
    &'a self, pattern: ReferencePattern<'_>, aliases: &[Target<'_>], selected: Option<&FixedBitSet>,
    hits: &mut Vec<T>, convert: impl Fn(ReferenceHit<'a>) -> T + Copy,
  ) -> Result<()> {
    self.reference_targets(pattern, aliases, |id, target, virtual_only| self.references(id, target, virtual_only, selected, hits, convert))
  }

  fn count_rows(&self, id: u32, virtual_only: bool, selected: Option<&FixedBitSet>) -> Result<usize> {
    let rows = self.reference_rows(id)?;
    if let Some(selected) = selected {
      let methods = self.tables.methods.view(&self.map)?;
      let mut count = 0;
      for row in rows {
        let method = methods.get(row.method.get() as usize).ok_or_else(invalid_id)?;
        if selected.contains(method.class.get() as usize) && (!virtual_only || virtual_call(i32::from(row.opcode))) {
          count += 1;
        }
      }
      Ok(count)
    } else if virtual_only {
      Ok(rows.iter().filter(|row| virtual_call(i32::from(row.opcode))).count())
    } else {
      Ok(rows.len())
    }
  }

  pub(super) fn reference_count(&self, pattern: ReferencePattern<'_>, aliases: &[Target<'_>], selected: Option<&FixedBitSet>) -> Result<usize> {
    let mut total = 0;
    self.reference_targets(pattern, aliases, |id, _, virtual_only| {
      total += self.count_rows(id, virtual_only, selected)?;
      Ok(())
    })?;
    Ok(total)
  }

  fn reference_targets(
    &self, pattern: ReferencePattern<'_>, aliases: &[Target<'_>], mut visit: impl FnMut(u32, Target<'_>, bool) -> Result<()>,
  ) -> Result<()> {
    if pattern.descriptor_match == DescriptorMatch::Exact {
      if let Some(id) = self.find_target(pattern.target)? {
        visit(id, pattern.target, false)?;
      }
    } else {
      let names = self.tables.names.view(&self.map)?;
      let symbols = self.tables.symbols.view(&self.map)?;
      let mut index = symbols.partition_point(|symbol| symbol.compare_family(&names, pattern.target).is_lt());
      while let Some(row) = symbols.get(index) {
        if !row.symbol.compare_family(&names, pattern.target).is_eq() {
          break;
        }
        let candidate = member_target(&names, row.symbol).ok_or_else(invalid_id)?;
        if pattern.matches_descriptor(candidate.descriptor) {
          visit(row.target.get(), candidate, false)?;
        }
        index += 1;
      }
    }
    for &target in aliases {
      if let Some(id) = self.find_target(target)? {
        visit(id, target, true)?;
      }
    }
    Ok(())
  }

  pub(super) fn query_literals<'a, S>(
    &'a self, finder: &Finder<'_>, jar: Option<usize>, selected: Option<&FixedBitSet>, page: &mut ArchivePager<'_>,
    hits: &mut Vec<Hit<S>>, copy_text: impl Fn(&'a str) -> S,
  ) -> Result<(usize, Duration)> {
    let start = Instant::now();
    let candidates = self.pool.containing(&self.map, finder)?;
    let pool_scan = (candidates.len(), start.elapsed());
    if candidates.is_empty() {
      return Ok(pool_scan);
    }
    let literals = self.tables.literals.view::<LiteralRow>(&self.map)?;
    let matches = |row: &LiteralRow| selected.is_none_or(|classes| classes.contains(row.class.get() as usize));
    if page.skip(hits.len(), || {
      let mut count = 0;
      for candidate in &candidates {
        let rows = literals.get(u32::try_from(candidate.id)?).ok_or_else(invalid_id)?;
        count += if selected.is_none() { rows.len() } else { rows.iter().filter(|row| matches(row)).count() };
      }
      Ok(count)
    })? {
      return Ok(pool_scan);
    }
    let classes = self.tables.classes.rows::<ClassRow>(&self.map)?;
    let names = self.tables.names.view(&self.map)?;
    for candidate in candidates {
      let rows = literals.get(u32::try_from(candidate.id)?).ok_or_else(invalid_id)?;
      for row in rows.iter().filter(|row| matches(row)) {
        let class = classes.get(row.class.get() as usize).ok_or_else(invalid_id)?;
        hits.push(Hit::String {
          jar: jar.unwrap_or(class.jar.get() as usize),
          entry: copy_text(text(&names, class.entry).ok_or_else(invalid_id)?),
          constant: i32::from(row.constant.get()),
          value: copy_text(candidate.value),
        });
      }
    }
    Ok(pool_scan)
  }

  fn find_target(&self, target: Target<'_>) -> Result<Option<u32>> {
    if target.kind == STRING {
      Ok(self.pool.exact(&self.map, target.name)?.map(u32::try_from).transpose()?)
    } else {
      self.find_symbol(target)
    }
  }

  fn find_symbol(&self, target: Target<'_>) -> Result<Option<u32>> {
    let symbols = self.tables.symbols.view(&self.map)?;
    let names = self.tables.names.view(&self.map)?;
    let compare = |symbol: Symbol| symbol.compare_family(&names, target)
      .then_with(|| names.get(symbol.descriptor.get()).cmp(&Some(target.descriptor.as_bytes())));
    let index = symbols.partition_point(|symbol| compare(symbol).is_lt());
    Ok(symbols.get(index).filter(|row| compare(row.symbol).is_eq()).map(|row| row.target.get()))
  }

  fn reference_rows(&self, id: u32) -> crate::Result<&[ReferenceRow]> {
    self.tables.references.view(&self.map)?.get(id).ok_or_else(invalid_id)
  }

  fn references<'a, T>(
    &'a self, id: u32, target: Target<'_>, virtual_only: bool, selected: Option<&FixedBitSet>,
    hits: &mut Vec<T>, convert: impl Fn(ReferenceHit<'a>) -> T,
  ) -> Result<()> {
    let rows = self.reference_rows(id)?;
    if rows.is_empty() {
      return Ok(());
    }
    let classes = self.tables.classes.rows::<ClassRow>(&self.map)?;
    let methods = self.tables.methods.view(&self.map)?;
    let names = self.tables.names.view(&self.map)?;
    let target = target.result_target()?;
    if selected.is_none() {
      hits.reserve(rows.len());
    }
    for row in rows {
      let opcode = i32::from(row.opcode);
      if virtual_only && !virtual_call(opcode) {
        continue;
      }
      let method = methods.get(row.method.get() as usize).ok_or_else(invalid_id)?;
      if selected.is_some_and(|classes| !classes.contains(method.class.get() as usize)) {
        continue;
      }
      let class = classes.get(method.class.get() as usize).ok_or_else(invalid_id)?;
      hits.push(convert(ReferenceHit {
        jar: class.jar.get() as usize,
        entry: text(&names, class.entry).ok_or_else(invalid_id)?,
        method_ordinal: usize::from(method.ordinal.get()),
        name: text(&names, method.name).ok_or_else(invalid_id)?,
        descriptor: text(&names, method.descriptor).ok_or_else(invalid_id)?,
        pc: i32::from(row.pc.get()),
        opcode,
        via_hierarchy: virtual_only,
        target: Arc::clone(&target),
        class_id: method.class.get(),
      }));
    }
    Ok(())
  }
}

fn member_target<'a>(names: &GroupView<'a, u8>, symbol: Symbol) -> Option<Target<'a>> {
  Some(Target {
    kind: i64::from(symbol.kind),
    owner: text(names, symbol.owner)?,
    name: text(names, symbol.name)?,
    descriptor: text(names, symbol.descriptor)?,
  })
}

fn text<'a>(names: &GroupView<'a, u8>, id: U32) -> Option<&'a str> {
  std::str::from_utf8(names.get(id.get())?).ok()
}

fn invalid_id() -> DecompError {
  DecompError::index("invalid flat index ID")
}

// IDs are positions in insertion order. The hash table only needs to store those positions.
struct Interned<T> {
  entries: Vec<T>,
  index: HashTable<u32>,
  hashes: RandomState,
}

impl<T> Default for Interned<T> {
  fn default() -> Self {
    Self { entries: Vec::new(), index: HashTable::new(), hashes: RandomState::default() }
  }
}

impl<T> Interned<T> {
  fn intern<K: Hash + Eq + ?Sized>(&mut self, key: &K, key_of: impl Fn(&T) -> &K, make: impl FnOnce() -> T) -> Result<(u32, &T)> {
    let entries = &self.entries;
    let hashes = &self.hashes;
    let entry = self.index.entry(
      hashes.hash_one(key),
      |&id| entries.get(id as usize).is_some_and(|item| key_of(item) == key),
      |&id| entries.get(id as usize).map_or(0, |item| hashes.hash_one(key_of(item))),
    );
    let id = match entry {
      Entry::Occupied(entry) => *entry.get(),
      Entry::Vacant(entry) => {
        let id = u32::try_from(self.entries.len())?;
        self.entries.push(make());
        entry.insert(id);
        id
      }
    };
    Ok((id, self.entries.get(id as usize).ok_or_else(invalid_id)?))
  }

  fn into_entries(self) -> Vec<T> {
    self.entries
  }
}

#[derive(Default)]
struct Builder {
  names: Interned<ArcStr>,
  strings: Interned<(ArcStr, u32)>,
  symbols: Interned<SymbolRow>,
  classes: Vec<ClassRow>,
  methods: Vec<MethodRow>,
  fields: Vec<FieldRow>,
  literals: Vec<Posting<LiteralRow>>,
  references: PostingBuffer<ReferenceRow>,
  outgoing: Calls,
  type_uses: PostingBuffer<TypeUseRow>,
  routes: Vec<routes::RouteRow>,
  interceptors: Vec<routes::InterceptorRow>,
  security: Vec<routes::SecurityRow>,
  route_warnings: Vec<[U32; 2]>,
  metadata: Vec<ClassMetadata>,
  interfaces: Vec<U32>,
}

#[derive(Default)]
struct IndexScratch {
  constants: ConstantPoolScratch,
  locations: Vec<Option<CodeLocation>>,
  starts: FixedBitSet,
  targets: Vec<Option<u32>>,
}

impl Builder {
  fn index_class(
    &mut self, jar: usize, entry: &str, bytes: &[u8], hierarchy: Option<&mut Hierarchy>, scratch: &mut IndexScratch, writer: &mut Writer,
  ) -> Result<()> {
    let IndexScratch { constants, locations, starts, targets } = scratch;
    let class = read_index_class(bytes, locations, constants)?;
    if let Some(hierarchy) = hierarchy {
      hierarchy.add(jar, entry, &class)?;
    }
    let first_method = self.methods.len();
    let first_field = self.fields.len();
    let class_id = self.index_definition(jar, entry, &class)?;
    let mut has_routes = false;
    let mut bean_methods = smallvec::SmallVec::<[usize; 2]>::new();
    visit_types(&class, |kind, owner, use_site| {
      if kind == TypeUseKind::Annotation {
        has_routes = has_routes || web::route_annotation(owner);
        if owner == web::BEAN {
          if let UseSite::Method(ordinal) = use_site {
            bean_methods.push(ordinal);
          }
        }
      }
      let target = self.target_id(Target::class(owner))?;
      let (member, table) = match use_site {
        UseSite::Class => (0, 0),
        UseSite::Field(ordinal) => (first_field + ordinal, USE_FIELD),
        UseSite::Method(ordinal) => (first_method + ordinal, USE_METHOD),
      };
      let member = u32::try_from(member)?;
      let tag = kind as u8 | table;
      self.type_uses.push::<true>(compact_posting(target, class_id.get(), member, tag),
        || Posting::new(target, TypeUseRow { class: class_id, member: U32::new(member), tag }));
      Ok(())
    })?;

    if has_routes {
      self.index_routes(entry, |emit| web::class_routes(&class, entry, emit))?;
    }
    targets.clear();
    targets.resize(class.pool().len(), None);
    for (constant, value) in literals(class.pool()) {
      let id = self.string_id(value)?;
      *targets.get_mut(usize::try_from(constant)?).ok_or_else(invalid_id)? = Some(id);
      self.literals.push(Posting::new(
        id,
        LiteralRow {
          class: class_id,
          constant: U16::new(u16::try_from(constant)?),
        },
      ));
    }
    let mut registrations = smallvec::SmallVec::<[(usize, bool); 2]>::new();
    visit_references(&class, bytes, locations, starts, |reference| {
      if reference.target.kind == METHOD && web::registration_api(reference.target.owner, reference.target.name).is_some() {
        let group = matches!(reference.target.name, "path" | "prefix" | "nest");
        if let Some((_, has_group)) = registrations.last_mut().filter(|(id, _)| *id == reference.method_ordinal) {
          *has_group |= group;
        } else {
          registrations.push((reference.method_ordinal, group));
        }
      }
      let slot = targets.get_mut(usize::try_from(reference.constant)?).ok_or_else(invalid_id)?;
      let id = match *slot {
        Some(id) => id,
        None => {
          let id = self.target_id(reference.target)?;
          *slot = Some(id);
          id
        }
      };
      let method = u32::try_from(first_method + reference.method_ordinal)?;
      let pc = U16::new(u16::try_from(reference.pc)?);
      let opcode = u8::try_from(reference.opcode)?;
      if matches!(reference.target.kind, METHOD | DYNAMIC) {
        self.outgoing.push(writer, method, CallRow { target: U32::new(id), pc, opcode })?;
      }
      if reference.target.kind != DYNAMIC {
        self.references.push::<false>(compact_posting(id, method, u32::from(pc.get()), opcode),
          || Posting::new(id, ReferenceRow { method: U32::new(method), pc, opcode }));
      }
      Ok(())
    })?;
    if !bean_methods.is_empty() || !registrations.is_empty() {
      self.index_routes(entry, |emit| web::code_routes(&class, entry, bytes, locations, &registrations, &bean_methods, emit))?;
    }
    class.recycle_search_pool(constants);
    Ok(())
  }

  fn index_definition(&mut self, jar: usize, entry: &str, class: &StructClass) -> Result<U32> {
    let class_id = U32::new(u32::try_from(self.classes.len())?);
    let entry = self.name(entry)?;
    self.classes.push(ClassRow { jar: U32::new(u32::try_from(jar)?), entry });
    let fields_start = U32::new(u32::try_from(self.fields.len())?);
    for field in class.get_fields().iter() {
      let name = self.name(&field.name)?;
      let descriptor = self.name(&field.descriptor)?;
      self.fields.push(FieldRow { name, descriptor, flags: U16::new(u16::try_from(field.access_flags)?) });
    }
    let methods_start = U32::new(u32::try_from(self.methods.len())?);
    for (ordinal, method) in class.get_methods().iter().enumerate() {
      let name = self.name(&method.name)?;
      let descriptor = self.name(&method.descriptor)?;
      self.methods.push(MethodRow {
        class: class_id,
        ordinal: U16::new(u16::try_from(ordinal)?),
        flags: U16::new(u16::try_from(method.access_flags)?),
        name,
        descriptor,
      });
    }

    let name = class.qualified_name.as_str();
    let inner = class.attributes.inner_classes().and_then(|entries| entries.iter().find(|inner| inner.inner_name == name));
    let interfaces_start = U32::new(u32::try_from(self.interfaces.len())?);
    let (name, parent, enclosing) = if name == "module-info" {
      (NO_NAME, NO_NAME, NO_NAME)
    } else {
      let enclosing = class.attributes.enclosing_method().map(|method| method.class_name.as_str())
        .or_else(|| inner?.enclosing_name.as_deref());
      let parent = (class.access_flags & ACC_INTERFACE == 0).then(|| class.super_class_name()).flatten();
      for interface in class.get_interface_names() {
        let id = self.name(interface)?;
        self.interfaces.push(id);
      }
      (self.name(name)?, self.optional_name(parent)?, self.optional_name(enclosing)?)
    };
    self.metadata.push(ClassMetadata {
      name,
      parent,
      enclosing,
      flags: U16::new(u16::try_from(modifiers::class_flags(class.access_flags, inner))?),
      fields_start,
      fields_end: U32::new(u32::try_from(self.fields.len())?),
      methods_start,
      methods_end: U32::new(u32::try_from(self.methods.len())?),
      interfaces_start,
      interfaces_end: U32::new(u32::try_from(self.interfaces.len())?),
    });
    Ok(class_id)
  }

  fn optional_name(&mut self, value: Option<&str>) -> Result<U32> {
    Ok(value.map(|value| self.name(value)).transpose()?.unwrap_or(NO_NAME))
  }

  fn name(&mut self, value: &str) -> Result<U32> {
    let (id, _) = self.names.intern(value, ArcStr::as_str, || ArcStr::from(value))?;
    Ok(U32::new(id))
  }

  fn target_count(&self) -> Result<u32> {
    Ok(u32::try_from(self.strings.entries.len() + self.symbols.entries.len())?)
  }

  fn string_id(&mut self, value: &str) -> Result<u32> {
    let next = self.target_count()?;
    let (_, (_, id)) = self.strings.intern(value, |(text, _)| text.as_str(), || (ArcStr::from(value), next))?;
    Ok(*id)
  }

  fn target_id(&mut self, target: Target<'_>) -> Result<u32> {
    if target.kind == STRING {
      return self.string_id(target.name);
    }
    let symbol = Symbol {
      kind: u8::try_from(target.kind)?,
      owner: self.name(target.owner)?,
      name: self.name(target.name)?,
      descriptor: self.name(target.descriptor)?,
    };
    let next = self.target_count()?;
    let (_, row) = self.symbols.intern(&symbol, |row| &row.symbol, || SymbolRow { symbol, target: U32::new(next) })?;
    Ok(row.target.get())
  }

  fn finish(mut self, mut writer: Writer) -> Result<FlatCollection> {
    self.finish_routes()?;
    let target_count = self.target_count()?;
    let Self {
      names,
      strings,
      symbols,
      classes,
      methods,
      fields,
      literals,
      references,
      outgoing,
      type_uses,
      routes,
      interceptors,
      security,
      route_warnings,
      metadata,
      interfaces,
    } = self;

    let names = names.into_entries();
    let mut strings = strings.into_entries();
    let mut symbols = symbols.into_entries();
    // The ordered call records were written at the beginning of the file during traversal.
    let outgoing = outgoing.write(&mut writer, methods.len())?;
    let mut pool = StringPoolBuilder::new(&mut writer, strings.len())?;
    strings.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    for (value, id) in strings {
      pool.push(i64::from(id), value.as_bytes())?;
    }
    let pool = pool.finish()?;

    let catalog = CatalogTables::write(&mut writer, &names, &classes, &metadata, interfaces, &methods)?;
    drop(metadata);
    let class_count = classes.len();
    let classes = writer.packed_section(classes)?;
    let methods = MethodTable::write(&mut writer, methods, class_count, names.len())?;
    let fields = writer.packed_section(fields)?;
    let literals = writer.postings(target_count, literals)?;
    let references = references.write::<false, _>(&mut writer, target_count, |packed| {
      let (key, method, pc, opcode) = unpack_posting(packed);
      // The bytecode offset entered the build buffer as a u16.
      Posting::new(key, ReferenceRow { method: U32::new(method), pc: U16::new(pc as u16), opcode })
    }, |posting| posting.key.get())?;
    let type_uses = type_uses.write::<true, _>(&mut writer, target_count, |packed| {
      let (key, class, member, tag) = unpack_posting(packed);
      Posting::new(key, TypeUseRow { class: U32::new(class), member: U32::new(member), tag })
    }, |posting| (posting.key.get(), posting.row.class.get(), posting.row.member.get(), posting.row.tag))?;

    let name_at = |id: U32| names.get(id.get() as usize).map(ArcStr::as_str);
    symbols.sort_unstable_by(|a, b| {
      let (a, b) = (a.symbol, b.symbol);
      a.kind.cmp(&b.kind)
        .then_with(|| name_at(a.owner).cmp(&name_at(b.owner)))
        .then_with(|| name_at(a.name).cmp(&name_at(b.name)))
        .then_with(|| name_at(a.descriptor).cmp(&name_at(b.descriptor)))
    });
    let symbols = SymbolTable::write(&mut writer, symbols, names.len(), target_count)?;
    let names = writer.texts(names)?;
    let tables = Tables {
      classes,
      methods,
      fields,
      symbols,
      names,
      literals,
      references,
      outgoing,
      type_uses,
      routes: writer.packed_section(routes)?,
      interceptors: writer.packed_section(interceptors)?,
      security: writer.packed_section(security)?,
      route_warnings: writer.packed_section(route_warnings)?,
      catalog,
      pool: pool.tables,
    };
    let (map, file) = writer.finish(&tables)?;
    Ok(FlatCollection {
      map,
      tables,
      pool,
      catalog_warm: OnceLock::new(),
      _file: file,
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn outgoing_ranges_survive_buffer_flushes_and_empty_methods() -> Result<()> {
    let mut writer = Writer::new()?;
    let mut calls = Calls::default();
    for pc in 0..2050 {
      calls.push(&mut writer, 1, CallRow { target: U32::new(7), pc: U16::new(pc), opcode: 184 })?;
    }
    calls.push(&mut writer, 3, CallRow { target: U32::new(8), pc: U16::new(0), opcode: 182 })?;
    let groups = calls.write(&mut writer, 5)?;
    let (map, _) = writer.finish(&groups)?;
    let view = groups.view::<CallRow>(&map)?;
    let long = view.get(1).ok_or_else(invalid_id)?;
    assert_eq!(long.len(), 2050);
    assert_eq!(long.last().map(|row| row.pc.get()), Some(2049));
    assert_eq!(view.get(3).and_then(|rows| rows.first()).map(|row| row.target.get()), Some(8));
    for method in [0, 2, 4] {
      assert!(view.get(method).is_some_and(|rows| rows.is_empty()));
    }
    Ok(())
  }

  #[test]
  fn empty_collections_and_empty_posting_ranges_are_queryable() -> Result<()> {
    let empty = Builder::default().finish(Writer::new()?)?;
    assert!(empty.query(&Query::Strings { value: "literal".into() }, &[])?.hits.is_empty());
    let mut builder = Builder::default();
    let id = builder.string_id("a\0literal")?;
    assert_eq!(id, builder.string_id("a\0literal")?);
    let collection = builder.finish(Writer::new()?)?;
    for query in [
      Query::Strings { value: "literal".into() },
      Query::StringReferences { value: "a\0literal".into() },
      serde_json::from_str(r#"{"kind":"method_references","owner":"java/lang/String","name":"length","descriptor":"()I"}"#)?,
    ] {
      assert!(collection.query(&query, &[])?.hits.is_empty());
    }
    Ok(())
  }

  #[test]
  fn pipelined_class_build_produces_the_same_flat_bytes() -> Result<()> {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let inner = include_bytes!("../../tests/data/search/dispatch.jar");
    let sample = include_bytes!("../../tests/data/search/OverloadedMethod.class");
    let folder = tempfile::tempdir()?;
    for (archive_name, classes, library) in [
      ("plain.jar", "", None),
      ("app.jar", "BOOT-INF/classes/", Some(("BOOT-INF/lib/inner.jar", zip::CompressionMethod::Stored))),
      ("app.war", "WEB-INF/classes/", Some(("WEB-INF/lib/inner.jar", zip::CompressionMethod::Deflated))),
      ("broken.jar", "", None),
    ] {
      let path = folder.path().join(archive_name);
      let mut archive = zip::ZipWriter::new(File::create(&path)?);
      for index in 0..67 {
        archive.start_file(format!("{classes}sample{index}/OverloadedMethod.class"), SimpleFileOptions::default())?;
        archive.write_all(if archive_name == "broken.jar" && index == 2 { b"bad class" } else { sample })?;
      }
      if let Some((library, compression)) = library {
        archive.start_file(library, SimpleFileOptions::default().compression_method(compression))?;
        archive.write_all(inner)?;
      }
      archive.finish()?;
      let serial = FlatCollection::build_input(&path, 1, &|| false);
      let parallel = FlatCollection::build_input(&path, 4, &|| false);
      match (archive_name, serial, parallel) {
        ("broken.jar", Err(serial), Err(parallel)) => {
          assert!(serial.to_string().contains("sample2/OverloadedMethod.class"));
          assert_eq!(serial.to_string(), parallel.to_string());
        }
        (name, Ok(serial), Ok(parallel)) if name != "broken.jar" => {
          assert!(serial.map[..] == parallel.map[..], "{archive_name} index differs");
        }
        _ => return Err(DecompError::illegal_state(format!("unexpected indexing results for {archive_name}")).into()),
      }
    }
    Ok(())
  }
}
