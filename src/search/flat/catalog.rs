use std::hash::BuildHasher;
use std::path::Path;

use arcstr::ArcStr;
use fixedbitset::FixedBitSet;
use foldhash::fast::FixedState;
use memchr::memmem::Finder;
use regex::bytes::{Regex, RegexBuilder};
use zerocopy::byteorder::little_endian::{U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use crate::code::code_constants::{ACC_ABSTRACT, ACC_INTERFACE};
use crate::structs::source::CLASS_SUFFIX;

use super::super::flat_file::{GroupView, Groups, Span, Writer};
use super::super::hierarchy::{ClassInfo, MethodInfo};
use super::super::inspection::{ClassDetails, MemberInfo, MethodMember};
use super::super::model::Hit;
use super::methods::{MethodRow, MethodRows};
use super::{invalid_id, text, ClassRow, FieldRow, Result, Tables};

pub(super) const NO_NAME: U32 = U32::new(u32::MAX);

#[derive(Clone, Copy, FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned)]
#[repr(C)]
pub(super) struct ClassMetadata {
  pub name: U32,
  pub parent: U32,
  pub enclosing: U32,
  pub flags: U16,
  pub fields_start: U32,
  pub fields_end: U32,
  pub methods_start: U32,
  pub methods_end: U32,
  pub interfaces_start: U32,
  pub interfaces_end: U32,
}

#[derive(Clone, Copy, FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned)]
#[repr(C)]
pub(super) struct CatalogTables {
  pub(super) metadata: Span,
  interfaces: Span,
  by_name: Span,
  by_entry: Span,
  by_enclosing: Span,
  active: Span,
  exact_names: Span,
  searchable_names: Groups,
  ascii_classes: u8,
  method_names: Groups,
  method_ids: Groups,
  method_keys: Span,
}

impl CatalogTables {
  pub(super) fn write(
    writer: &mut Writer, names: &[ArcStr], classes: &[ClassRow], metadata: &[ClassMetadata], interfaces: Vec<U32>,
    methods: &[MethodRow],
  ) -> Result<Self> {
    let mut order = Vec::with_capacity(classes.len());
    let name_at = |id: U32| names.get(id.get() as usize).map(ArcStr::as_str).ok_or_else(invalid_id);
    for (id, (class, metadata)) in classes.iter().zip(metadata).enumerate() {
      if metadata.name != NO_NAME {
        let entry = name_at(class.entry)?;
        order.push((name_at(metadata.name)?, entry, class.jar.get(), U32::new(u32::try_from(id)?)));
      }
    }
    // Keep the classpath order, and prefer the base entry over multi-release entries in its JAR.
    order.sort_unstable_by_key(|&(name, entry, jar, id)| (name, jar, entry.starts_with("META-INF/versions/"), id.get()));
    let by_name = writer.section(order.iter().map(|&(_, _, _, id)| id))?;
    let ascii_classes = order.iter().all(|&(name, _, _, _)| name.is_ascii());
    let searchable_names = if ascii_classes {
      folded_names(writer, order.iter().map(|&(name, _, _, _)| Ok(name)))?
    } else {
      // Keep original text for Unicode regex case folding (different from str::to_lowercase).
      writer.texts_with_separator(order.iter().map(|&(name, _, _, _)| name), &[0xff])?
    };
    let mut active = Vec::with_capacity(order.len());
    let mut exact = Vec::with_capacity(order.len());
    for group in order.chunk_by(|a, b| a.0 == b.0) {
      if let Some(&(name, _, _, id)) = group.first() {
        active.push(id);
        exact.push(ExactName { hash: U64::new(name_hash(name)), id });
      }
    }
    exact.sort_unstable_by_key(|row| row.hash.get());
    let exact_names = writer.section(exact)?;
    // Visit active definitions in file order when merging a classpath.
    active.sort_unstable_by_key(|id| id.get());
    let active = writer.section(active)?;
    order.sort_unstable_by_key(|&(_, entry, _, id)| (entry, std::cmp::Reverse(id.get())));
    let by_entry = writer.section(order.iter().map(|&(_, _, _, id)| id))?;
    let mut nested = Vec::new();
    for (_, _, _, id) in order {
      let outer = metadata.get(id.get() as usize).ok_or_else(invalid_id)?.enclosing;
      if outer != NO_NAME {
        nested.push((outer, id));
      }
    }
    nested.sort_unstable_by_key(|&(outer, _)| outer.get());
    let by_enclosing = writer.section(nested.into_iter().map(|(outer, id)| NestedClass { outer, id }))?;
    let metadata_span = writer.section(metadata.iter().copied())?;
    let interfaces = writer.packed_section(interfaces)?;
    // The directory uses the same per-class ranges as the declaration rows.
    let method_keys_start = writer.position();
    let mut keys = Vec::new();
    for class in metadata {
      keys.clear();
      for row in methods.get(method_range(class)).ok_or_else(invalid_id)? {
        keys.push(MethodKeyRow { hash: U16::new(method_name_hash(name_at(row.name)?) as u16), ordinal: row.ordinal });
      }
      keys.sort_unstable_by_key(|row| row.hash.get());
      writer.write(keys.as_bytes())?;
    }
    let method_keys = writer.span_from(method_keys_start);
    // One searchable spelling per interned name. Overloads and declarations in different
    // classes share the spelling but each retains its own row in the postings.
    let mut ids = (0..u32::try_from(methods.len())?).map(U32::new).collect::<Vec<_>>();
    let name_id = |id: &U32| methods.get(id.get() as usize).map(|row| row.name);
    ids.sort_unstable_by_key(&name_id);
    let mut starts = Vec::new();
    let mut offset = 0;
    let groups = ids.chunk_by(|a, b| name_id(a) == name_id(b));
    let method_names = folded_names(writer, groups.map(|group| {
      starts.push(U32::new(offset));
      offset += u32::try_from(group.len())?;
      Ok(name_at(group.first().and_then(&name_id).ok_or_else(invalid_id)?)?)
    }))?;
    starts.push(U32::new(offset));
    let records = writer.packed_section(ids)?;
    let method_ids = writer.grouped_rows(starts, records)?;
    Ok(Self {
      metadata: metadata_span,
      interfaces,
      by_name,
      by_entry,
      by_enclosing,
      active,
      exact_names,
      searchable_names,
      ascii_classes: u8::from(ascii_classes),
      method_names,
      method_ids,
      method_keys,
    })
  }

  pub(super) fn touch_pages(&self, map: &[u8]) -> crate::Result<()> {
    self.active.touch_pages(map)?;
    self.metadata.touch_pages(map)?;
    self.interfaces.touch_pages(map)
  }
}

fn folded_names<'a>(writer: &mut Writer, names: impl Iterator<Item = Result<&'a str>>) -> Result<Groups> {
  let start = writer.position();
  let mut starts = Vec::with_capacity(names.size_hint().0);
  let mut scratch = String::new();
  for name in names {
    let name = name?;
    starts.push(U32::new(u32::try_from(writer.position() - start)?));
    if name.is_ascii() {
      scratch.clear();
      scratch.push_str(name);
      scratch.make_ascii_lowercase();
    } else {
      scratch = name.to_lowercase();
    }
    writer.write(scratch.as_bytes())?;
    // Not a UTF-8 byte, so a substring can never cross two names.
    writer.write(&[0xff])?;
  }
  starts.push(U32::new(u32::try_from(writer.position() - start)?));
  writer.grouped_rows(starts, writer.span_from(start))
}

fn method_range(class: &ClassMetadata) -> std::ops::Range<usize> {
  class.methods_start.get() as usize..class.methods_end.get() as usize
}

pub(crate) fn method_name_hash(name: &str) -> u32 {
  name_hash(name) as u32
}

#[derive(Clone, Copy, FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned)]
#[repr(C)]
struct MethodKeyRow {
  // A JVM method ordinal fits in 16 bits. Hash collisions are checked against the actual name.
  hash: U16,
  ordinal: U16,
}

fn name_hash(name: &str) -> u64 {
  FixedState::default().hash_one(name)
}

fn matching_hashes<'a>(names: &'a [ExactName], name: &str) -> impl Iterator<Item = U32> + 'a {
  let hash = name_hash(name);
  let start = names.partition_point(|row| row.hash.get() < hash);
  names.iter().skip(start).take_while(move |row| row.hash.get() == hash).map(|row| row.id)
}

#[derive(Clone, Copy, FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned)]
#[repr(C)]
struct ExactName {
  hash: U64,
  id: U32,
}

#[derive(Clone, Copy, FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned)]
#[repr(C)]
struct NestedClass {
  outer: U32,
  id: U32,
}

#[derive(Clone, Copy)]
pub(crate) struct Class<'a> {
  pub id: u32,
  pub name: &'a str,
  pub entry: &'a str,
  pub enclosing: Option<&'a str>,
  pub flags: i32,
  metadata: &'a ClassMetadata,
}

impl Class<'_> {
  pub(crate) fn name_id(self) -> U32 {
    self.metadata.name
  }
}

pub(crate) struct Catalog<'a> {
  names: GroupView<'a, u8>,
  classes: &'a [ClassRow],
  methods: MethodRows<'a>,
  fields: &'a [FieldRow],
  metadata: &'a [ClassMetadata],
  interfaces: &'a [U32],
  by_name: &'a [U32],
  by_entry: &'a [U32],
  by_enclosing: &'a [NestedClass],
  active: &'a [U32],
  exact_names: &'a [ExactName],
  searchable_names: GroupView<'a, u8>,
  ascii_classes: bool,
  method_names: GroupView<'a, u8>,
  method_ids: GroupView<'a, U32>,
}

impl<'a> Catalog<'a> {
  pub(super) fn new(map: &'a [u8], tables: &Tables) -> crate::Result<Self> {
    Ok(Self {
      names: tables.names.view(map)?,
      classes: tables.classes.rows(map)?,
      methods: tables.methods.view(map)?,
      fields: tables.fields.rows(map)?,
      metadata: tables.catalog.metadata.rows(map)?,
      interfaces: tables.catalog.interfaces.rows(map)?,
      by_name: tables.catalog.by_name.rows(map)?,
      by_entry: tables.catalog.by_entry.rows(map)?,
      by_enclosing: tables.catalog.by_enclosing.rows(map)?,
      active: tables.catalog.active.rows(map)?,
      exact_names: tables.catalog.exact_names.rows(map)?,
      searchable_names: tables.catalog.searchable_names.view(map)?,
      ascii_classes: tables.catalog.ascii_classes != 0,
      method_names: tables.catalog.method_names.view(map)?,
      method_ids: tables.catalog.method_ids.view(map)?,
    })
  }

  pub(crate) fn name(&self, id: U32) -> Option<&'a str> {
    text(&self.names, id)
  }

  pub(crate) fn name_count(&self) -> usize {
    self.names.len()
  }

  fn class_name(&self, id: U32) -> Option<&'a str> {
    self.name(self.metadata.get(id.get() as usize)?.name)
  }

  fn class_name_bytes(&self, id: U32) -> Option<&'a [u8]> {
    self.names.get(self.metadata.get(id.get() as usize)?.name.get())
  }

  fn entry_name(&self, id: U32) -> Option<&'a str> {
    self.name(self.classes.get(id.get() as usize)?.entry)
  }

  fn entry_name_bytes(&self, id: U32) -> Option<&'a [u8]> {
    self.names.get(self.classes.get(id.get() as usize)?.entry.get())
  }

  fn class(&self, id: U32) -> Option<Class<'a>> {
    let metadata = self.metadata.get(id.get() as usize)?;
    Some(Class {
      id: id.get(),
      name: self.name(metadata.name)?,
      entry: self.entry_name(id)?,
      enclosing: self.name(metadata.enclosing),
      flags: i32::from(metadata.flags.get()),
      metadata,
    })
  }

  fn prefix_range(&self, prefix: &str) -> std::ops::Range<usize> {
    if prefix.is_empty() {
      return 0..self.by_name.len();
    }
    let prefix = prefix.as_bytes();
    let start = self.by_name.partition_point(|&id| self.class_name_bytes(id) < Some(prefix));
    let tail = self.by_name.get(start..).unwrap_or_default();
    let matches = |&id: &U32| self.class_name_bytes(id).is_some_and(|name| name.starts_with(prefix));
    if !tail.first().is_some_and(matches) {
      return start..start;
    }
    start..start + tail.partition_point(matches)
  }

  fn prefix_rows(&self, prefix: &str) -> &'a [U32] {
    self.by_name.get(self.prefix_range(prefix)).unwrap_or_default()
  }

  pub(crate) fn entry(&self, entry: &str) -> Option<Class<'a>> {
    let entry = entry.as_bytes();
    let start = self.by_entry.partition_point(|&id| self.entry_name_bytes(id) < Some(entry));
    let id = *self.by_entry.get(start)?;
    (self.entry_name_bytes(id) == Some(entry)).then(|| self.class(id)).flatten()
  }

  pub(crate) fn select_classes(&self, prefix: &str, entry_filter: Option<fn(&str) -> bool>, selected: &mut FixedBitSet) {
    selected.clear();
    selected.grow(self.classes.len());
    if prefix.is_empty() {
      // Include entries without a class name (e.g. module-info) for entry-only filters.
      for (id, row) in self.classes.iter().enumerate() {
        if entry_filter.is_none_or(|filter| self.name(row.entry).is_some_and(filter)) {
          selected.insert(id);
        }
      }
    } else {
      for &id in self.prefix_rows(prefix) {
        if entry_filter.is_none_or(|filter| self.entry_name(id).is_some_and(filter)) {
          selected.insert(id.get() as usize);
        }
      }
    }
  }

  fn first_named(&self, name: &str) -> Option<U32> {
    matching_hashes(self.exact_names, name).find(|&id| self.class_name_bytes(id) == Some(name.as_bytes()))
  }

  pub(super) fn lookup_library_entry(map: &'a [u8], tables: &Tables, name: &str) -> crate::Result<Option<&'a str>> {
    let exact_names = tables.catalog.exact_names.rows(map)?;
    let mut candidates = matching_hashes(exact_names, name).peekable();
    if candidates.peek().is_none() {
      return Ok(None);
    }
    let metadata = tables.catalog.metadata.rows::<ClassMetadata>(map)?;
    let classes = tables.classes.rows::<ClassRow>(map)?;
    let names = tables.names.view(map)?;
    for id in candidates.map(|id| id.get() as usize) {
      let class = metadata.get(id).ok_or_else(invalid_id)?;
      if names.get(class.name.get()) == Some(name.as_bytes()) {
        let entry = classes.get(id).ok_or_else(invalid_id)?.entry;
        return Ok(Some(text(&names, entry).ok_or_else(invalid_id)?));
      }
    }
    Ok(None)
  }

  pub(crate) fn library_entry(&self, name: &str) -> Option<&'a str> {
    self.entry_name(self.first_named(name)?)
  }

  pub(crate) fn named(&self, name: &str) -> Option<Class<'a>> {
    self.class(self.first_named(name)?)
  }

  pub(crate) fn definitions<'q>(&self, name_or_entry: &'q str) -> impl Iterator<Item = Class<'a>> + use<'_, 'a, 'q> {
    let entry = name_or_entry.ends_with(CLASS_SUFFIX);
    let exact = entry.then(|| self.entry(name_or_entry)).flatten();
    let named = if entry { &[] } else { self.prefix_rows(name_or_entry) };
    exact.into_iter().chain(named.iter().copied().filter_map(move |id| {
      let class = self.class(id)?;
      (class.name == name_or_entry).then_some(class)
    }))
  }

  pub(crate) fn method_rows(&self, class: Class<'_>) -> impl Iterator<Item = (usize, MethodMember<'a>)> + 'a {
    let range = method_range(class.metadata);
    let start = range.start;
    let names = self.names;
    self.methods.range(range).enumerate().filter_map(move |(offset, row)| {
      Some((start + offset, MethodMember {
        name: text(&names, row.name)?, descriptor: text(&names, row.descriptor)?, access_flags: i32::from(row.flags.get()),
      }))
    })
  }

  pub(crate) fn details(&self, jar: usize, path: &'a Path, class: Class<'a>, active: bool) -> ClassDetails<'a> {
    let (parent, interfaces) = self.parents(class);
    let range = class.metadata.fields_start.get() as usize..class.metadata.fields_end.get() as usize;
    let fields = self.fields.get(range).unwrap_or_default().iter().filter_map(|row| Some(MemberInfo {
      name: self.name(row.name)?, descriptor: self.name(row.descriptor)?, access_flags: i32::from(row.flags.get()),
    })).collect();
    ClassDetails {
      jar, path, entry: class.entry, name: class.name, active, access_flags: class.flags,
      parent: parent.and_then(|id| self.name(id)), interfaces: interfaces.iter().filter_map(|&id| self.name(id)).collect(),
      fields, methods: self.method_rows(class).map(|(_, method)| method).collect(),
    }
  }

  pub(crate) fn class_entry(&self, name_or_entry: &str) -> Option<&'a str> {
    if name_or_entry.ends_with(CLASS_SUFFIX) {
      self.entry(name_or_entry).map(|class| class.entry)
    } else {
      self.library_entry(name_or_entry)
    }
  }

  pub(crate) fn subtype(&self, jar: usize, id: u32) -> crate::Result<Hit<&'a str>> {
    let class = self.class(U32::new(id)).ok_or_else(invalid_id)?;
    Ok(Hit::Subtype {
      jar, entry: class.entry, name: class.name,
      interface: class.flags & ACC_INTERFACE != 0, abstract_: class.flags & ACC_ABSTRACT != 0,
    })
  }

  pub(crate) fn nested_names(&self, class: Class<'_>) -> impl Iterator<Item = &'a str> + '_ {
    let name = class.metadata.name;
    let first = self.by_enclosing.partition_point(|row| row.outer.get() < name.get());
    self.by_enclosing.iter().skip(first).take_while(move |row| row.outer == name).filter_map(|row| self.class_name(row.id))
  }

  pub(crate) fn active_classes(&self) -> impl Iterator<Item = Class<'a>> + '_ {
    self.active.iter().copied().filter_map(|id| self.class(id))
  }

  pub(crate) fn active_count(&self) -> usize {
    self.active.len()
  }

  pub(crate) fn parents(&self, class: Class<'_>) -> (Option<U32>, &'a [U32]) {
    let row = class.metadata;
    let interfaces = self.interfaces.get(row.interfaces_start.get() as usize..row.interfaces_end.get() as usize).unwrap_or_default();
    ((row.parent != NO_NAME).then_some(row.parent), interfaces)
  }

  pub(super) fn named_methods<'q>(map: &'a [u8], tables: &Tables, id: u32, name: &'q str, hash: u32)
    -> Option<impl Iterator<Item = (&'a [u8], i32)> + use<'a, 'q>> {
    let metadata = tables.catalog.metadata.rows::<ClassMetadata>(map).ok()?.get(id as usize)?;
    let range = method_range(metadata);
    let base = range.start;
    let hash = hash as u16;
    let keys = tables.catalog.method_keys.rows::<MethodKeyRow>(map).ok()?.get(range)?;
    let first = keys.partition_point(|row| row.hash.get() < hash);
    let keys = keys.get(first..)?;
    if keys.first()?.hash.get() != hash {
      return None;
    }
    let rows = tables.methods.view(map).ok()?;
    let names = tables.names.view::<u8>(map).ok()?;
    // A hash match is only a candidate. Compare the actual method name with the query.
    Some(keys.iter().take_while(move |row| row.hash.get() == hash).filter_map(move |key| {
      let row = rows.get(base + usize::from(key.ordinal.get()))?;
      if names.get(row.name.get())? != name.as_bytes() {
        return None;
      }
      Some((names.get(row.descriptor.get())?, i32::from(row.flags.get())))
    }))
  }

  #[cfg(feature = "search-cli")]
  pub(crate) fn candidates(self, prefix: &'a str, entries: bool) -> impl Iterator<Item = &'a str> + 'a {
    let ids = if entries {
      let start = self.by_entry.partition_point(|&id| self.entry_name(id) < Some(prefix));
      let tail = self.by_entry.get(start..).unwrap_or_default();
      let count = tail.partition_point(|&id| self.entry_name(id).is_some_and(|entry| entry.starts_with(prefix)));
      tail.get(..count).unwrap_or_default()
    } else {
      self.prefix_rows(prefix)
    };
    ids.iter().copied().filter_map(move |id| if entries { self.entry_name(id) } else { self.class_name(id) })
  }

  pub(crate) fn list_classes(
    &self, jar: usize, prefix: &str, filter: Option<&mut ClassFilter<'_>>, output: &mut Vec<ClassInfo<'a>>,
  ) -> Result<()> {
    let mut push = |id| {
      if let Some(class) = self.class(id) {
        output.push(ClassInfo { jar, entry: class.entry, name: class.name, access_flags: class.flags });
      }
    };
    if let Some(filter) = filter {
      // The text pool and by_name have identical ordering, including duplicate definitions.
      let names = self.searchable_names;
      let range = names.byte_range(self.prefix_range(prefix)).ok_or_else(invalid_id)?;
      let start = range.start;
      let bytes = names.bytes().get(range).ok_or_else(invalid_id)?;
      let matched = |index| {
        if let Some(&id) = self.by_name.get(index) {
          push(id);
        }
      };
      if self.ascii_classes && filter.name.is_ascii() {
        matching_names(names, filter.finder.find_iter(bytes).map(|offset| start + offset), matched);
      } else {
        matching_names(names, filter.regex()?.find_iter(bytes).map(|hit| start + hit.start()), matched);
      }
    } else {
      for &id in self.prefix_rows(prefix) {
        push(id);
      }
    }
    Ok(())
  }

  pub(crate) fn list_methods(
    &self, jar: usize, owner: Option<&str>, entry: Option<&str>, filter: Option<&Finder<'_>>, output: &mut Vec<MethodInfo<'a>>,
  ) {
    if let (None, None, Some(filter)) = (owner, entry, filter) {
      matching_names(self.method_names, filter.find_iter(self.method_names.bytes()), |index| {
        let Some(ids) = self.method_ids.get(index as u32) else { return };
        for id in ids {
          let Some(row) = self.methods.get(id.get() as usize) else { continue };
          let Some(class) = self.class(row.class) else { continue };
          let (Some(name), Some(descriptor)) = (self.name(row.name), self.name(row.descriptor)) else { continue };
          output.push(MethodInfo { jar, entry: class.entry, owner: class.name, name, descriptor, access_flags: i32::from(row.flags.get()) });
        }
      });
      return;
    }

    // For a particular class, check just its declarations instead of scanning the whole pool.
    let mut append = |class: Class<'a>| {
      if owner.is_some_and(|owner| owner != class.name) {
        return;
      }
      for (_, method) in self.method_rows(class) {
        let MethodMember { name, descriptor, access_flags } = method;
        if filter.is_none_or(|filter| {
          let needle = filter.needle();
          if name.is_ascii() {
            name.as_bytes().windows(needle.len()).any(|part| part.eq_ignore_ascii_case(needle))
          } else {
            filter.find(name.to_lowercase().as_bytes()).is_some()
          }
        }) {
          output.push(MethodInfo { jar, entry: class.entry, owner: class.name, name, descriptor, access_flags });
        }
      }
    };
    if let Some(entry) = entry {
      if let Some(class) = self.entry(entry) {
        append(class);
      }
    } else if owner.is_none_or(|owner| self.first_named(owner).is_some()) {
      for class in self.prefix_rows(owner.unwrap_or_default()).iter().filter_map(|&id| self.class(id)) {
        append(class);
      }
    }
  }
}

fn matching_names(names: GroupView<'_, u8>, offsets: impl Iterator<Item = usize>, mut matched: impl FnMut(usize)) {
  let mut last = None;
  for offset in offsets {
    let Some(index) = names.index_at(offset) else { continue };
    if last != Some(index) {
      last = Some(index);
      matched(index);
    }
  }
}

pub(crate) struct ClassFilter<'a> {
  name: &'a str,
  finder: Finder<'a>,
  regex: Option<Regex>,
}

impl<'a> ClassFilter<'a> {
  pub(crate) fn new(name: &'a str) -> Self {
    Self { name, finder: Finder::new(name.as_bytes()), regex: None }
  }

  fn regex(&mut self) -> Result<&Regex> {
    match self.regex {
      Some(ref regex) => Ok(regex),
      None => Ok(self.regex.insert(RegexBuilder::new(&regex::escape(self.name)).case_insensitive(true).build()?)),
    }
  }
}
