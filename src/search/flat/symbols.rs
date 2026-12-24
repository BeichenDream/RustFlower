use zerocopy::byteorder::little_endian::{U16, U32};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::super::flat_file::{Span, Writer};
use super::{invalid_id, Result, Symbol, SymbolRow, NO_NAME};

#[derive(Clone, Copy, Default, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(super) struct CompactSymbol {
  kind: u8,
  owner: U16,
  name: U16,
  descriptor: U16,
  target: U16,
}

impl CompactSymbol {
  fn from_row(row: SymbolRow) -> Self {
    let Symbol { kind, owner, name, descriptor } = row.symbol;
    Self {
      kind,
      owner: U16::new(owner.get() as u16),
      name: U16::new(name.get() as u16),
      descriptor: U16::new(descriptor.get() as u16),
      target: U16::new(row.target.get() as u16),
    }
  }

  fn expand(self) -> SymbolRow {
    let widen = |id: U16| U32::new(u32::from(id.get()));
    SymbolRow {
      symbol: Symbol { kind: self.kind, owner: widen(self.owner), name: widen(self.name), descriptor: widen(self.descriptor) },
      target: widen(self.target),
    }
  }
}

#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(super) struct SymbolTable {
  rows: Span,
  positions: Span,
  compact: u8,
}

impl SymbolTable {
  pub(super) fn write(writer: &mut Writer, rows: Vec<SymbolRow>, names: usize, targets: u32) -> Result<Self> {
    // IDs are local to a JAR. Leave 0xffff free in the reverse directory for string targets.
    let compact = names <= usize::from(u16::MAX) + 1 && targets <= u32::from(u16::MAX);
    let (positions, rows) = if compact {
      let mut positions = vec![U16::new(u16::MAX); targets as usize];
      for (index, row) in rows.iter().enumerate() {
        *positions.get_mut(row.target.get() as usize).ok_or_else(invalid_id)? = U16::new(u16::try_from(index)?);
      }
      (writer.packed_section(positions)?, writer.compact_section(&rows, CompactSymbol::from_row)?)
    } else {
      let mut positions = vec![NO_NAME; targets as usize];
      for (index, row) in rows.iter().enumerate() {
        *positions.get_mut(row.target.get() as usize).ok_or_else(invalid_id)? = U32::new(u32::try_from(index)?);
      }
      (writer.packed_section(positions)?, writer.packed_section(rows)?)
    };
    Ok(Self { rows, positions, compact: u8::from(compact) })
  }

  pub(super) fn view(self, map: &[u8]) -> crate::Result<Symbols<'_>> {
    if self.compact != 0 {
      Ok(Symbols::Compact(self.rows.rows(map)?))
    } else {
      Ok(Symbols::Wide(self.rows.rows(map)?))
    }
  }

  pub(super) fn positions(self, map: &[u8]) -> crate::Result<impl Fn(u32) -> Option<usize> + '_> {
    let (compact, wide): (&[U16], &[U32]) = if self.compact != 0 {
      (self.positions.rows(map)?, &[])
    } else {
      (&[], self.positions.rows(map)?)
    };
    Ok(move |id| {
      let id = id as usize;
      compact.get(id).map(|pos| usize::from(pos.get())).or_else(|| wide.get(id).map(|pos| pos.get() as usize))
    })
  }
}

#[derive(Clone, Copy)]
pub(super) enum Symbols<'a> {
  Compact(&'a [CompactSymbol]),
  Wide(&'a [SymbolRow]),
}

impl Symbols<'_> {
  pub(super) fn get(self, index: usize) -> Option<SymbolRow> {
    match self {
      Self::Compact(rows) => rows.get(index).copied().map(CompactSymbol::expand),
      Self::Wide(rows) => rows.get(index).copied(),
    }
  }

  pub(super) fn partition_point(self, before: impl Fn(Symbol) -> bool) -> usize {
    match self {
      Self::Compact(rows) => rows.partition_point(|row| before(row.expand().symbol)),
      Self::Wide(rows) => rows.partition_point(|row| before(row.symbol)),
    }
  }
}
