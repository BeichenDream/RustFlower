use std::fs::File;
use std::io::{BufWriter, Write};

use memmap2::Mmap;
use crate::DecompError;
use zerocopy::byteorder::little_endian::{U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::model::Result;

#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub struct Span {
  start: U64,
  len: U64,
}

impl Span {
  pub fn rows<T: FromBytes + Immutable>(self, map: &[u8]) -> crate::Result<&[T]> {
    let start = usize::try_from(self.start.get()).map_err(|_| DecompError::io("invalid index section offset"))?;
    let len = usize::try_from(self.len.get()).map_err(|_| DecompError::io("invalid index section length"))?;
    let bytes = map
      .get(start..)
      .and_then(|tail| tail.get(..len))
      .ok_or_else(|| DecompError::io("invalid index section"))?;
    <[T]>::ref_from_bytes(bytes).map_err(|_| DecompError::io("invalid index record layout"))
  }

  pub fn touch_pages(self, map: &[u8]) -> crate::Result<()> {
    let bytes = self.rows::<u8>(map)?;
    for byte in bytes.iter().step_by(4096).chain(bytes.last()) {
      std::hint::black_box(*byte);
    }
    Ok(())
  }

  pub fn len(self) -> u64 {
    self.len.get()
  }
}

/// Each target's postings occupy a contiguous range in the records section.
#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub struct Groups {
  starts: Span,
  records: Span,
}

impl Groups {
  pub fn touch_pages(self, map: &[u8]) -> crate::Result<()> {
    self.starts.touch_pages(map)?;
    self.records.touch_pages(map)
  }

  pub fn view<T: FromBytes + Immutable>(self, map: &[u8]) -> crate::Result<GroupView<'_, T>> {
    Ok(GroupView {
      starts: self.starts.rows(map)?,
      records: self.records.rows(map)?,
    })
  }
}

#[derive(Clone, Copy)]
pub struct GroupView<'a, T> {
  starts: &'a [U32],
  records: &'a [T],
}

impl<'a, T> GroupView<'a, T> {
  pub fn len(&self) -> usize {
    self.starts.len().saturating_sub(1)
  }

  pub fn get(&self, id: u32) -> Option<&'a [T]> {
    let [start, end] = self.starts.get(id as usize..)?.first_chunk::<2>()?;
    self.records.get(start.get() as usize..end.get() as usize)
  }
}

impl<'a> GroupView<'a, u8> {
  pub fn bytes(&self) -> &'a [u8] {
    self.records
  }

  pub fn byte_range(&self, ids: std::ops::Range<usize>) -> Option<std::ops::Range<usize>> {
    let start = self.starts.get(ids.start)?.get() as usize;
    let end = self.starts.get(ids.end)?.get() as usize;
    Some(start..end)
  }

  pub fn index_at(&self, offset: usize) -> Option<usize> {
    self.starts.partition_point(|start| start.get() as usize <= offset).checked_sub(1)
  }
}

pub struct Writer {
  file: BufWriter<File>,
  position: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub(super) struct Posting<T> {
  pub(super) key: U32,
  pub(super) row: T,
}

impl<T> Posting<T> {
  pub(super) fn new(key: u32, row: T) -> Self {
    Self { key: U32::new(key), row }
  }
}

/// The compact and full-width build records each form one sorted run. Large archives can
/// mix both without expanding the compact records or allocating another run during output.
pub(super) struct PostingBuffer<T> {
  compact: Vec<u64>,
  wide: Vec<Posting<T>>,
}

const COMPACT_KEY_SHIFT: u32 = 44;
const COMPACT_SITE_MASK: u32 = (1 << 18) - 1;

impl<T> Default for PostingBuffer<T> {
  fn default() -> Self {
    Self { compact: Vec::new(), wide: Vec::new() }
  }
}

impl<T: Copy + Eq + IntoBytes + Immutable> PostingBuffer<T> {
  pub(super) fn push<const DEDUP: bool>(&mut self, compact: Option<u64>, wide: impl FnOnce() -> Posting<T>) {
    if let Some(record) = compact {
      if !DEDUP || self.compact.last() != Some(&record) {
        self.compact.push(record);
      }
    } else {
      let record = wide();
      if !DEDUP || self.wide.last() != Some(&record) {
        self.wide.push(record);
      }
    }
  }

  pub(super) fn write<const DEDUP: bool, K: Ord>(
    mut self,
    writer: &mut Writer,
    keys: u32,
    unpack: impl Fn(u64) -> Posting<T> + Copy,
    order: impl Fn(&Posting<T>) -> K + Copy,
  ) -> Result<Groups> {
    if DEDUP {
      self.compact.sort_unstable();
    } else {
      self.compact.sort_unstable_by_key(|&record| record >> COMPACT_KEY_SHIFT);
    }
    self.wide.sort_unstable_by_key(order);
    if DEDUP {
      self.compact.dedup();
      self.wide.dedup();
    }
    if self.wide.is_empty() {
      return writer.ordered_records(keys, self.compact.len(),
        self.compact.iter().map(|&record| (record >> COMPACT_KEY_SHIFT) as u32),
        self.compact.iter().map(|&record| unpack(record).row));
    }
    if self.compact.is_empty() {
      return writer.ordered_postings(keys, self.wide);
    }

    let merged = || {
      let mut compact = self.compact.iter().copied().map(unpack).peekable();
      let mut wide = self.wide.iter().copied().peekable();
      std::iter::from_fn(move || match (compact.peek(), wide.peek()) {
        (Some(a), Some(b)) if order(a) > order(b) => wide.next(),
        (Some(_), _) => compact.next(),
        (None, _) => wide.next(),
      })
    };
    writer.ordered_records(keys, self.compact.len() + self.wide.len(),
      merged().map(|posting| posting.key.get()), merged().map(|posting| posting.row))
  }
}

// The target gets 20 bits, both site fields get 18 bits, and the tag gets 8 bits.
// Putting the target first lets a native integer sort order the whole record.
pub(super) fn compact_posting(key: u32, first: u32, second: u32, tag: u8) -> Option<u64> {
  if key >= 1 << 20 || (first | second) > COMPACT_SITE_MASK {
    return None;
  }
  Some((u64::from(key) << COMPACT_KEY_SHIFT) | (u64::from(first) << 26) | (u64::from(second) << 8) | u64::from(tag))
}

pub(super) fn unpack_posting(value: u64) -> (u32, u32, u32, u8) {
  ((value >> COMPACT_KEY_SHIFT) as u32, (value >> 26) as u32 & COMPACT_SITE_MASK, (value >> 8) as u32 & COMPACT_SITE_MASK, value as u8)
}

impl Writer {
  pub fn new() -> Result<Self> {
    Ok(Self {
      file: BufWriter::new(tempfile::tempfile()?),
      position: 0,
    })
  }

  pub fn section<T: IntoBytes + Immutable>(&mut self, rows: impl IntoIterator<Item = T>) -> Result<Span> {
    let start = self.position;
    for row in rows {
      self.write(row.as_bytes())?;
    }
    Ok(self.span_from(start))
  }

  pub(super) fn packed_section<T: IntoBytes + Immutable>(&mut self, rows: Vec<T>) -> Result<Span> {
    let start = self.position;
    self.write(rows.as_bytes())?;
    Ok(self.span_from(start))
  }

  /// Stream compact rows to the temporary index without allocating a second table.
  pub(super) fn compact_section<T: Copy, U: Copy + Default + IntoBytes + Immutable>(
    &mut self, rows: &[T], convert: impl Fn(T) -> U,
  ) -> Result<Span> {
    let start = self.position;
    let mut buffer = [U::default(); 1024];
    for chunk in rows.chunks(buffer.len()) {
      let encoded = buffer.get_mut(..chunk.len()).ok_or_else(|| DecompError::index("invalid compact row count"))?;
      for (target, row) in encoded.iter_mut().zip(chunk.iter().copied()) {
        *target = convert(row);
      }
      self.write(encoded.as_bytes())?;
    }
    Ok(self.span_from(start))
  }

  pub fn texts(&mut self, texts: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Groups> {
    self.texts_with_separator(texts, &[])
  }

  pub fn texts_with_separator(&mut self, texts: impl IntoIterator<Item = impl AsRef<str>>, separator: &[u8]) -> Result<Groups> {
    let start = self.position;
    let mut starts = Vec::new();
    for text in texts {
      starts.push(U32::new(u32::try_from(self.position - start)?));
      self.write(text.as_ref().as_bytes())?;
      self.write(separator)?;
    }
    starts.push(U32::new(u32::try_from(self.position - start)?));
    Ok(Groups {
      records: self.span_from(start),
      starts: self.packed_section(starts)?,
    })
  }

  pub fn postings<T: Copy + IntoBytes + Immutable>(&mut self, keys: u32, mut rows: Vec<Posting<T>>) -> Result<Groups> {
    rows.sort_unstable_by_key(|posting| posting.key.get());
    self.ordered_postings(keys, rows)
  }

  fn ordered_postings<T: Copy + IntoBytes + Immutable>(&mut self, keys: u32, rows: Vec<Posting<T>>) -> Result<Groups> {
    self.ordered_records(keys, rows.len(), rows.iter().map(|posting| posting.key.get()), rows.iter().map(|posting| posting.row))
  }

  fn ordered_records<T: IntoBytes + Immutable>(
    &mut self, keys: u32, len: usize, sorted_keys: impl Iterator<Item = u32>, records: impl Iterator<Item = T>,
  ) -> Result<Groups> {
    let len = u32::try_from(len)?;
    let slots = usize::try_from(u64::from(keys) + 1)?;
    let mut starts = Vec::with_capacity(slots);
    for (index, key) in sorted_keys.enumerate() {
      let end = key as usize + 1;
      if starts.len() < end {
        starts.resize(end, U32::new(u32::try_from(index)?));
      }
    }
    starts.resize(slots, U32::new(len));
    let starts = self.packed_section(starts)?;
    let records = self.section(records)?;
    Ok(Groups { starts, records })
  }

  pub(super) fn grouped_rows(&mut self, starts: Vec<U32>, records: Span) -> Result<Groups> {
    Ok(Groups { starts: self.packed_section(starts)?, records })
  }

  pub(super) fn write(&mut self, bytes: &[u8]) -> Result<()> {
    self.file.write_all(bytes)?;
    self.position += u64::try_from(bytes.len())?;
    Ok(())
  }

  pub(super) fn position(&self) -> u64 {
    self.position
  }

  pub(super) fn span_from(&self, start: u64) -> Span {
    Span {
      start: U64::new(start),
      len: U64::new(self.position - start),
    }
  }

  pub fn finish(mut self, footer: &(impl IntoBytes + Immutable)) -> Result<(Mmap, File)> {
    self.write(footer.as_bytes())?;
    let file = self.file.into_inner().map_err(|error| error.into_error())?;
    // SAFETY: The temporary file is private and nothing writes to it after this point.
    let map = unsafe { Mmap::map(&file)? };
    Ok((map, file))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn compact_and_wide_postings_keep_sorted_groups_and_full_ids() -> Result<()> {
    let posting = |key, first, second, tag| Posting::new(key, [U32::new(first), U32::new(second), U32::new(u32::from(tag))]);
    let mut buffer = PostingBuffer::default();
    for (key, first, second, tag) in [
      (3, 300_000, 9, 7),
      (3, 4, 262_143, 1),
      (9, 3, 4, 1),
      (3, 4, 262_144, 1),
      (3, 2, 1, 3),
      (3, 4, 262_143, 1),
      (3, 300_000, 9, 7),
    ] {
      buffer.push::<true>(compact_posting(key, first, second, tag), || posting(key, first, second, tag));
    }
    let mut writer = Writer::new()?;
    let groups = buffer.write::<true, _>(&mut writer, 10, |bits| {
      let (key, first, second, tag) = unpack_posting(bits);
      posting(key, first, second, tag)
    }, |row| (row.key.get(), row.row.map(|id| id.get())))?;
    let (map, _) = writer.finish(&groups)?;
    let view = groups.view::<[U32; 3]>(&map)?;
    let first = view.get(3).ok_or_else(|| DecompError::index("missing postings for test key"))?;
    assert_eq!(first.iter().map(|row| row.map(|part| part.get())).collect::<Vec<_>>(),
      [[2, 1, 3], [4, 262_143, 1], [4, 262_144, 1], [300_000, 9, 7]]);
    assert!(view.get(4).is_some_and(|rows| rows.is_empty()));
    assert_eq!(view.get(9), Some([[U32::new(3), U32::new(4), U32::new(1)]].as_slice()));
    assert_eq!(compact_posting((1 << 20) - 1, 262_143, 262_143, 255).map(unpack_posting),
      Some(((1 << 20) - 1, 262_143, 262_143, 255)));
    assert!(compact_posting(1 << 20, 0, 0, 0).is_none());
    Ok(())
  }
}
