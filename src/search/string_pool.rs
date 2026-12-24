use std::hash::BuildHasher;

use fixedbitset::FixedBitSet;
use foldhash::fast::FixedState;
use memchr::memmem::Finder;
use serde::Serialize;
use zerocopy::byteorder::little_endian::{I64, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};
use crate::DecompError;

use super::flat_file::{Span, Writer};
use super::model::Result;

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct Entry {
  id: I64,
  start: U64,
  end: U64,
}

pub struct StringMatch<'a> {
  pub id: i64,
  pub value: &'a str,
}

pub struct StringPool {
  pub(super) tables: PoolTables,
  entry_count: usize,
  membership: FixedBitSet,
}

#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(super) struct PoolTables {
  text: Span,
  directory: Span,
}

#[derive(Serialize)]
pub struct PoolStats {
  unique_strings: usize,
  payload_bytes: u64,
  file_bytes: u64,
}

pub struct StringPoolBuilder<'a> {
  writer: &'a mut Writer,
  start: u64,
  entries: Vec<Entry>,
  text_len: usize,
  membership: FixedBitSet,
}

fn membership_bit(bytes: &[u8], capacity: usize) -> usize {
  FixedState::default().hash_one(bytes) as usize & (capacity - 1)
}

fn new_membership(entry_count: usize) -> Result<FixedBitSet> {
  // A small bitset rejects most absent values before touching the mapped directory.
  let bits = entry_count.max(1).checked_mul(8).and_then(usize::checked_next_power_of_two)
    .ok_or_else(|| DecompError::io("string pool membership size overflow"))?;
  Ok(FixedBitSet::with_capacity(bits))
}

impl<'a> StringPoolBuilder<'a> {
  pub fn new(writer: &'a mut Writer, entry_count: usize) -> Result<Self> {
    let mut entries = Vec::new();
    entries.try_reserve_exact(entry_count)?;
    Ok(Self {
      start: writer.position(),
      writer,
      entries,
      text_len: 0,
      membership: new_membership(entry_count)?,
    })
  }

  /// Values must be supplied in byte order for binary search.
  pub fn push(&mut self, id: i64, value: &[u8]) -> Result<()> {
    let end = self
      .text_len
      .checked_add(value.len())
      .ok_or_else(|| DecompError::io("string pool size overflow"))?;
    self.writer.write(value)?;
    // 0xFF cannot occur in UTF-8, so even overlapping matches stay within an entry.
    self.writer.write(&[0xff])?;
    self.entries.push(Entry { id: I64::new(id), start: U64::new(u64::try_from(self.text_len)?), end: U64::new(u64::try_from(end)?) });
    self.membership.insert(membership_bit(value, self.membership.len()));
    self.text_len = end.checked_add(1).ok_or_else(|| DecompError::io("string pool size overflow"))?;
    Ok(())
  }

  pub fn finish(self) -> Result<StringPool> {
    let Self { writer, start, entries, membership, .. } = self;
    let entry_count = entries.len();
    let text = writer.span_from(start);
    let directory = writer.packed_section(entries)?;
    Ok(StringPool {
      tables: PoolTables { text, directory },
      entry_count,
      membership,
    })
  }
}

impl StringPool {
  pub fn stats(&self) -> PoolStats {
    PoolStats {
      unique_strings: self.entry_count,
      payload_bytes: self.tables.text.len(),
      file_bytes: self.tables.text.len() + self.tables.directory.len(),
    }
  }

  fn bytes<'a>(payload: &'a [u8], entry: &Entry) -> Option<&'a [u8]> {
    payload.get(usize::try_from(entry.start.get()).ok()?..usize::try_from(entry.end.get()).ok()?)
  }

  pub fn exact(&self, map: &[u8], value: &str) -> Result<Option<i64>> {
    let value = value.as_bytes();
    if !self.membership.contains(membership_bit(value, self.membership.len())) {
      return Ok(None);
    }
    let payload = self.tables.text.rows(map)?;
    let entries = self.tables.directory.rows::<Entry>(map)?;
    let index = entries.binary_search_by(|entry| Self::bytes(payload, entry).cmp(&Some(value)));
    Ok(index.ok().and_then(|index| entries.get(index)).map(|entry| entry.id.get()))
  }

  pub fn containing<'a>(&self, map: &'a [u8], finder: &Finder<'_>) -> Result<Vec<StringMatch<'a>>> {
    if finder.needle().is_empty() {
      return Err(DecompError::illegal_argument("search term is empty").into());
    }
    let payload = self.tables.text.rows(map)?;
    let mut entries = self.tables.directory.rows::<Entry>(map)?;
    let mut hits = Vec::new();
    let mut end = 0;
    for offset in finder.find_iter(payload) {
      if offset < end {
        continue;
      }
      // Matches advance through the payload. Earlier entries cannot match again.
      let remaining = entries.partition_point(|entry| entry.start.get() <= offset as u64);
      let index = remaining
        .checked_sub(1)
        .ok_or_else(|| DecompError::io("string match is outside the pool directory"))?;
      let entry = entries.get(index).ok_or_else(|| DecompError::io("invalid string pool directory entry"))?;
      entries = entries.get(remaining..).ok_or_else(|| DecompError::io("invalid string pool directory range"))?;
      end = usize::try_from(entry.end.get())?;
      if offset + finder.needle().len() <= end {
        let bytes = Self::bytes(payload, entry).ok_or_else(|| DecompError::io("invalid string pool entry range"))?;
        hits.push(StringMatch {
          id: entry.id.get(),
          value: std::str::from_utf8(bytes)?,
        });
      }
    }
    Ok(hits)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn matches_are_confined_to_one_string_and_reported_once() -> Result<()> {
    let entries = ["", "a", "aaa", "aaaaaaa", "aab", "aab\0suffix", "中文😃"];
    let mut writer = Writer::new()?;
    let mut builder = StringPoolBuilder::new(&mut writer, entries.len())?;
    for (id, value) in entries.into_iter().enumerate() {
      builder.push(i64::try_from(id)?, value.as_bytes())?;
    }
    let pool = builder.finish()?;
    let (map, _file) = writer.finish(&pool.tables)?;
    let values = |query: &str| -> Result<Vec<_>> {
      Ok(pool.containing(&map, &Finder::new(query))?.into_iter().map(|hit| hit.value).collect())
    };
    assert_eq!(values("aaa")?, ["aaa", "aaaaaaa"]);
    assert_eq!(values("aab")?, ["aab", "aab\0suffix"]);
    assert_eq!(values("\0suffix")?, ["aab\0suffix"]);
    assert_eq!(values("文😃")?, ["中文😃"]);
    assert!(values("aaab")?.is_empty());
    assert_eq!(pool.exact(&map, "")?, Some(0));
    assert_eq!(pool.exact(&map, "aab\0suffix")?, Some(5));
    assert_eq!(pool.exact(&map, "aa")?, None);
    Ok(())
  }
}
