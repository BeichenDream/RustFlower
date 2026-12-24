use std::ops::Range;

use zerocopy::byteorder::little_endian::{U16, U32};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::super::flat_file::{Span, Writer};
use super::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(super) struct MethodRow {
  pub(super) class: U32,
  pub(super) ordinal: U16,
  pub(super) flags: U16,
  pub(super) name: U32,
  pub(super) descriptor: U32,
}

#[derive(Clone, Copy, Default, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(super) struct CompactMethodRow {
  class: U16,
  ordinal: U16,
  flags: U16,
  name: U16,
  descriptor: U16,
}

impl CompactMethodRow {
  fn from_row(row: MethodRow) -> Self {
    Self {
      class: U16::new(row.class.get() as u16),
      ordinal: row.ordinal,
      flags: row.flags,
      name: U16::new(row.name.get() as u16),
      descriptor: U16::new(row.descriptor.get() as u16),
    }
  }

  fn expand(self) -> MethodRow {
    MethodRow {
      class: U32::new(u32::from(self.class.get())),
      ordinal: self.ordinal,
      flags: self.flags,
      name: U32::new(u32::from(self.name.get())),
      descriptor: U32::new(u32::from(self.descriptor.get())),
    }
  }
}

#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(super) struct MethodTable {
  rows: Span,
  compact: u8,
}

impl MethodTable {
  pub(super) fn write(writer: &mut Writer, rows: Vec<MethodRow>, classes: usize, names: usize) -> Result<Self> {
    // The IDs are zero-based positions within the class and name tables.
    let compact = classes.max(names) <= usize::from(u16::MAX) + 1;
    let rows = if compact {
      writer.compact_section(&rows, CompactMethodRow::from_row)?
    } else {
      writer.packed_section(rows)?
    };
    Ok(Self { rows, compact: u8::from(compact) })
  }

  pub(super) fn touch_pages(self, map: &[u8]) -> crate::Result<()> {
    self.rows.touch_pages(map)
  }

  pub(super) fn view(self, map: &[u8]) -> crate::Result<MethodRows<'_>> {
    if self.compact != 0 {
      Ok(MethodRows::Compact(self.rows.rows(map)?))
    } else {
      Ok(MethodRows::Wide(self.rows.rows(map)?))
    }
  }
}

#[derive(Clone, Copy)]
pub(super) enum MethodRows<'a> {
  Compact(&'a [CompactMethodRow]),
  Wide(&'a [MethodRow]),
}

impl<'a> MethodRows<'a> {
  pub(super) fn get(self, index: usize) -> Option<MethodRow> {
    match self {
      Self::Compact(rows) => rows.get(index).copied().map(CompactMethodRow::expand),
      Self::Wide(rows) => rows.get(index).copied(),
    }
  }

  pub(super) fn range(self, range: Range<usize>) -> impl Iterator<Item = MethodRow> + 'a {
    let (compact, wide) = match self {
      Self::Compact(rows) => (rows.get(range).unwrap_or_default(), &[][..]),
      Self::Wide(rows) => (&[][..], rows.get(range).unwrap_or_default()),
    };
    compact.iter().copied().map(CompactMethodRow::expand).chain(wide.iter().copied())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn method_table_preserves_ids_on_both_sides_of_the_compact_limit() -> Result<()> {
    let limit = u32::from(u16::MAX);
    for (id, bytes) in [(limit, 10), (limit + 1, 16)] {
      let row = MethodRow {
        class: U32::new(id),
        ordinal: U16::new(12),
        flags: U16::new(0x401),
        name: U32::new(id - 1),
        descriptor: U32::new(id),
      };
      let mut writer = Writer::new()?;
      let table = MethodTable::write(&mut writer, vec![row; 1025], id as usize + 1, id as usize + 1)?;
      assert_eq!(table.rows.len(), 1025 * bytes);
      let (map, _) = writer.finish(&table)?;
      let view = table.view(&map)?;
      assert_eq!(view.get(0), Some(row));
      assert_eq!(view.get(1024), Some(row));
      assert_eq!(view.get(1025), None);
      assert!(view.range(1023..1025).eq([row, row]));
      assert_eq!(view.range(1025..1026).count(), 0);
    }
    Ok(())
  }
}
