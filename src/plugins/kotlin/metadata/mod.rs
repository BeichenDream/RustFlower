//! Kotlin metadata: the protobuf messages, `BitEncoding`, `MetadataNameResolver` and the
//! bit fields of `Flags` (`org.vineflower.kt.metadata.deserialization.Flags`).

pub mod proto;

use foldhash::HashMap;
use std::marker::PhantomData;
use std::sync::LazyLock;

use crate::error::{DecompError, Result};
use crate::util::java_chars::{string_from_units, JavaUnits};

use proto::{Operation, StringTableRecord, StringTableTypes};

/// `BitEncoding.decodeBytes(data)`: the bytes of the `d1` strings of `@kotlin.Metadata`.
pub fn decode_bytes(data: &[String]) -> Result<Vec<u8>> {
  let mut data: Vec<Vec<u16>> = data.iter().map(|s| s.java_units().collect()).collect();
  if let Some(first) = data.first() {
    if let Some(&possible_marker) = first.first() {
      if possible_marker == 0 {
        drop_marker(&mut data);
        return Ok(strings_to_bytes(&data));
      }
      if possible_marker == 0xFFFF {
        // _8TO7_MODE_MARKER
        drop_marker(&mut data);
      }
    }
  }

  let mut bytes = strings_to_bytes(&data);
  // Adding 0x7f modulo max byte value is equivalent to subtracting 1 the same modulo, which is inverse to what happens in encodeBytes
  for b in bytes.iter_mut() {
    *b = ((i32::from(*b as i8) + 0x7f) & 0x7f) as u8;
  }
  decode_7_to_8(&bytes)
}

fn drop_marker(data: &mut [Vec<u16>]) {
  if let Some(first) = data.first_mut() {
    if !first.is_empty() {
      first.remove(0);
    }
  }
}

/// `stringsToBytes` / `combineStringArrayIntoBytes`: the low byte of every UTF-16 unit.
fn strings_to_bytes(data: &[Vec<u16>]) -> Vec<u8> {
  data.iter().flat_map(|s| s.iter().map(|&c| c as u8)).collect()
}

/// `decode7to8`: concatenates the low 7 bits of all bytes and splits them into bytes.
fn decode_7_to_8(data: &[u8]) -> Result<Vec<u8>> {
  // floor(7 * data.length / 8)
  let result_length = 7 * data.len() / 8;
  let mut result = Vec::with_capacity(result_length);

  let mut byte_index = 0usize;
  let mut bit = 0u32;
  let at = |i: usize| -> Result<u8> { data.get(i).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i, data.len()))) };
  for _ in 0..result_length {
    let first_part = u32::from(at(byte_index)?) >> bit;
    byte_index += 1;
    let second_part = (u32::from(at(byte_index)?) & ((1u32 << (bit + 1)) - 1)) << (7 - bit);
    result.push((first_part + second_part) as u8);

    if bit == 6 {
      byte_index += 1;
      bit = 0;
    } else {
      bit += 1;
    }
  }

  Ok(result)
}

/// `MetadataNameResolver.PREDEFINED`
static PREDEFINED: LazyLock<HashMap<i32, &'static str>> = LazyLock::new(|| {
  let strings = [
    "kotlin/Any",
    "kotlin/Nothing",
    "kotlin/Unit",
    "kotlin/Throwable",
    "kotlin/Number",
    "kotlin/Byte",
    "kotlin/Double",
    "kotlin/Float",
    "kotlin/Int",
    "kotlin/Long",
    "kotlin/Short",
    "kotlin/Boolean",
    "kotlin/Char",
    "kotlin/CharSequence",
    "kotlin/String",
    "kotlin/Comparable",
    "kotlin/Enum",
    "kotlin/Array",
    "kotlin/ByteArray",
    "kotlin/DoubleArray",
    "kotlin/FloatArray",
    "kotlin/IntArray",
    "kotlin/LongArray",
    "kotlin/ShortArray",
    "kotlin/BooleanArray",
    "kotlin/CharArray",
    "kotlin/Cloneable",
    "kotlin/Annotation",
    "kotlin/collections/Iterable",
    "kotlin/collections/MutableIterable",
    "kotlin/collections/Collection",
    "kotlin/collections/MutableCollection",
    "kotlin/collections/List",
    "kotlin/collections/MutableList",
    "kotlin/collections/Set",
    "kotlin/collections/MutableSet",
    "kotlin/collections/Map",
    "kotlin/collections/MutableMap",
    "kotlin/collections/Map.Entry",
    "kotlin/collections/MutableMap.MutableEntry",
    "kotlin/collections/Iterator",
    "kotlin/collections/MutableIterator",
    "kotlin/collections/ListIterator",
    "kotlin/collections/MutableListIterator",
  ];
  strings.iter().enumerate().map(|(i, s)| (i as i32, *s)).collect()
});

/// `MetadataNameResolver`: resolves the string indices of the metadata (`d2` and the records of
/// the `StringTableTypes`).
#[derive(Debug, Clone)]
pub struct MetadataNameResolver {
  records: Vec<StringTableRecord>,
  /// end index (exclusive) of the indices of every record: the Java resolver repeats each record
  /// `range` times in a list
  ends: Vec<i64>,
  strings: Vec<String>,
}

impl MetadataNameResolver {
  pub fn new(types: StringTableTypes, strings: Vec<String>) -> Self {
    let mut ends = Vec::with_capacity(types.record.len());
    let mut end: i64 = 0;
    for record in &types.record {
      end += i64::from(record.range().max(0));
      ends.push(end);
    }
    MetadataNameResolver { records: types.record, ends, strings }
  }

  fn record(&self, idx: i32) -> Result<&StringTableRecord> {
    let size = self.ends.last().copied().unwrap_or(0);
    let out_of_bounds = || DecompError::index(format!("Index {} out of bounds for length {}", idx, size));
    if idx < 0 || i64::from(idx) >= size {
      return Err(out_of_bounds());
    }
    // the first record whose indices end after idx
    let pos = self.ends.partition_point(|&e| e <= i64::from(idx));
    self.records.get(pos).ok_or_else(out_of_bounds)
  }

  /// `resolve(idx)`
  pub fn resolve(&self, idx: i32) -> Result<String> {
    let record = self.record(idx)?;

    let mut string: String = if let Some(s) = &record.string {
      proto::utf8(s)
    } else if let Some(p) = record.predefined_index.and_then(|i| PREDEFINED.get(&i)) {
      p.to_string()
    } else {
      usize::try_from(idx)
        .ok()
        .and_then(|i| self.strings.get(i))
        .cloned()
        .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", idx, self.strings.len())))?
    };

    if record.substring_index.len() >= 2 {
      // (the Java resolver reads the replace char list here)
      let l = &record.replace_char;
      let begin = *l.first().ok_or_else(|| DecompError::index(format!("Index 0 out of bounds for length {}", l.len())))?;
      let end = *l.get(1).ok_or_else(|| DecompError::index(format!("Index 1 out of bounds for length {}", l.len())))?;

      let units: Vec<u16> = string.java_units().collect();
      if 0 <= begin && begin <= end && (end as usize) <= units.len() {
        string = string_from_units(units.get(begin as usize..end as usize).unwrap_or(&[]));
      }
    }

    if record.replace_char.len() >= 2 {
      let l = &record.replace_char;
      let from = *l.first().unwrap_or(&0);
      let to = *l.get(1).unwrap_or(&0);

      if 0 <= from && from <= to && to <= 65535 {
        let units: Vec<u16> = string.java_units().map(|u| if u == from as u16 { to as u16 } else { u }).collect();
        string = string_from_units(&units);
      }
    }

    let operation = proto::enum_or(record.operation, Operation::None);
    string = match operation {
      Operation::InternalToClassId => string.replace('$', "."),
      Operation::DescToClassId => {
        let units: Vec<u16> = string.java_units().collect();
        if units.len() >= 2 {
          string = string_from_units(units.get(1..units.len() - 1).unwrap_or(&[]));
        }
        string.replace('$', ".")
      }
      Operation::None => string,
    };

    Ok(string)
  }
}

/// `Flags.BooleanFlagField`
#[derive(Debug, Clone, Copy)]
pub struct BooleanFlag {
  pub offset: u32,
}

impl BooleanFlag {
  pub fn get(self, flags: i32) -> bool {
    (flags & (1 << self.offset)) != 0
  }
}

/// `Flags.EnumLiteFlagField`: `None` for values that are no constant (`null` in Java).
#[derive(Debug, Clone, Copy)]
pub struct EnumFlag<E> {
  pub offset: u32,
  pub bit_width: u32,
  _e: PhantomData<E>,
}

impl<E: TryFrom<i32>> EnumFlag<E> {
  const fn new(offset: u32, bit_width: u32) -> Self {
    EnumFlag { offset, bit_width, _e: PhantomData }
  }

  pub fn get(self, flags: i32) -> Option<E> {
    let mask = (1i32 << self.bit_width) - 1;
    let value = (flags & (mask << self.offset)) >> self.offset;
    E::try_from(value).ok()
  }
}

/// The bit fields of `Flags` (offsets follow the declaration order of the Java interface).
pub mod flags {
  use super::proto::{ClassKind, MemberKind, Modality, ReturnValueStatus, Visibility};
  use super::{BooleanFlag, EnumFlag};

  const fn b(offset: u32) -> BooleanFlag {
    BooleanFlag { offset }
  }

  // types
  pub const SUSPEND_TYPE: BooleanFlag = b(0);
  pub const DEFINITELY_NOT_NULL_TYPE: BooleanFlag = b(1);

  // common
  pub const HAS_ANNOTATIONS: BooleanFlag = b(0);
  pub const VISIBILITY: EnumFlag<Visibility> = EnumFlag::new(1, 3);
  pub const MODALITY: EnumFlag<Modality> = EnumFlag::new(4, 2);

  // classes
  pub const CLASS_KIND: EnumFlag<ClassKind> = EnumFlag::new(6, 3);
  pub const IS_INNER: BooleanFlag = b(9);
  pub const IS_DATA: BooleanFlag = b(10);
  pub const IS_EXTERNAL_CLASS: BooleanFlag = b(11);
  pub const IS_EXPECT_CLASS: BooleanFlag = b(12);
  pub const IS_VALUE_CLASS: BooleanFlag = b(13);
  pub const IS_FUN_INTERFACE: BooleanFlag = b(14);
  pub const HAS_ENUM_ENTRIES: BooleanFlag = b(15);

  // constructors
  pub const IS_SECONDARY: BooleanFlag = b(4);
  pub const IS_CONSTRUCTOR_WITH_NON_STABLE_PARAMETER_NAMES: BooleanFlag = b(5);
  pub const RETURN_VALUE_STATUS_CTOR: EnumFlag<ReturnValueStatus> = EnumFlag::new(6, 2);

  // callables
  pub const MEMBER_KIND: EnumFlag<MemberKind> = EnumFlag::new(6, 2);

  // functions
  pub const IS_OPERATOR: BooleanFlag = b(8);
  pub const IS_INFIX: BooleanFlag = b(9);
  pub const IS_INLINE: BooleanFlag = b(10);
  pub const IS_TAILREC: BooleanFlag = b(11);
  pub const IS_EXTERNAL_FUNCTION: BooleanFlag = b(12);
  pub const IS_SUSPEND: BooleanFlag = b(13);
  pub const IS_EXPECT_FUNCTION: BooleanFlag = b(14);
  pub const IS_FUNCTION_WITH_NON_STABLE_PARAMETER_NAMES: BooleanFlag = b(15);
  pub const RETURN_VALUE_STATUS_FUNCTION: EnumFlag<ReturnValueStatus> = EnumFlag::new(16, 2);

  // properties
  pub const IS_VAR: BooleanFlag = b(8);
  pub const HAS_GETTER: BooleanFlag = b(9);
  pub const HAS_SETTER: BooleanFlag = b(10);
  pub const IS_CONST: BooleanFlag = b(11);
  pub const IS_LATEINIT: BooleanFlag = b(12);
  pub const HAS_CONSTANT: BooleanFlag = b(13);
  pub const IS_EXTERNAL_PROPERTY: BooleanFlag = b(14);
  pub const IS_DELEGATED: BooleanFlag = b(15);
  pub const IS_EXPECT_PROPERTY: BooleanFlag = b(16);
  pub const RETURN_VALUE_STATUS_PROPERTY: EnumFlag<ReturnValueStatus> = EnumFlag::new(17, 2);

  // parameters
  pub const DECLARES_DEFAULT_VALUE: BooleanFlag = b(1);
  pub const IS_CROSSINLINE: BooleanFlag = b(2);
  pub const IS_NOINLINE: BooleanFlag = b(3);

  // accessors
  pub const IS_NOT_DEFAULT: BooleanFlag = b(6);
  pub const IS_EXTERNAL_ACCESSOR: BooleanFlag = b(7);
  pub const IS_INLINE_ACCESSOR: BooleanFlag = b(8);

  // contracts
  pub const IS_NEGATED: BooleanFlag = b(0);
  pub const IS_NULL_CHECK_PREDICATE: BooleanFlag = b(1);

  // annotations
  pub const IS_UNSIGNED: BooleanFlag = b(0);
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn flags_decode_like_kotlin() {
    // public final class: visibility PUBLIC (3), modality FINAL (0), kind CLASS (0)
    let flags = 3 << 1;
    assert_eq!(flags::VISIBILITY.get(flags), Some(proto::Visibility::Public));
    assert_eq!(flags::MODALITY.get(flags), Some(proto::Modality::Final));
    assert_eq!(flags::CLASS_KIND.get(flags), Some(proto::ClassKind::Class));
    // visibility 7 is no constant
    assert_eq!(flags::VISIBILITY.get(7 << 1), None);
  }

  #[test]
  fn plain_bytes_mode() {
    let data = vec!["\u{0}\u{1}\u{2}\u{ff}".to_string()];
    assert_eq!(decode_bytes(&data).ok(), Some(vec![1, 2, 0xff]));
  }

  #[test]
  fn seven_bit_mode() {
    // encode8to7 of [0xff] is [0x7f, 0x01], plus one per byte modulo 0x80 (a leading 0 would
    // mean plain mode, the 0xFFFF marker is dropped)
    let marked = vec![string_from_units(&[0xFFFF, 0x00, 0x02])];
    assert_eq!(decode_bytes(&marked).ok(), Some(vec![0xff]));
  }

  #[test]
  fn records_are_repeated_by_range() {
    let types = StringTableTypes {
      record: vec![
        StringTableRecord { range: Some(2), ..Default::default() },
        StringTableRecord { range: None, predefined_index: Some(0), ..Default::default() },
      ],
      local_name: vec![],
    };
    let resolver = MetadataNameResolver::new(types, vec!["a".into(), "b".into(), "c".into()]);
    assert_eq!(resolver.resolve(0).ok().as_deref(), Some("a"));
    assert_eq!(resolver.resolve(1).ok().as_deref(), Some("b"));
    assert_eq!(resolver.resolve(2).ok().as_deref(), Some("kotlin/Any"));
    assert!(resolver.resolve(3).is_err());
  }
}
