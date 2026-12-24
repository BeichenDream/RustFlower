//! `java.lang.Character` style classification of UTF-16 code units, backed by the
//! `unicode-general-category` crate.
//!
//! Java works with UTF-16 code units (`char`), so supplementary characters appear as
//! two surrogate units. The decompiler output depends on that (e.g. escaping of
//! string literals), therefore these helpers operate on `u16` units.

use unicode_general_category::{get_general_category, GeneralCategory as Gc};

/// General category of a UTF-16 code unit (surrogate halves report `Surrogate`).
pub fn category(unit: u16) -> Gc {
  match char::from_u32(unit as u32) {
    Some(c) => get_general_category(c),
    None => Gc::Surrogate,
  }
}

/// Port of `TextUtil.isPrintableUnicode(char)`.
pub fn is_printable_unicode(unit: u16) -> bool {
  !matches!(
    category(unit),
    Gc::Unassigned | Gc::LineSeparator | Gc::ParagraphSeparator | Gc::Control | Gc::Format | Gc::PrivateUse | Gc::Surrogate
  )
}

/// `Character.isIdentifierIgnorable`
pub fn is_identifier_ignorable(unit: u16) -> bool {
  let c = unit as u32;
  c <= 0x08 || (0x0E..=0x1B).contains(&c) || (0x7F..=0x9F).contains(&c) || category(unit) == Gc::Format
}

/// `Character.isJavaIdentifierStart(char)`
pub fn is_java_identifier_start(unit: u16) -> bool {
  matches!(
    category(unit),
    Gc::UppercaseLetter
      | Gc::LowercaseLetter
      | Gc::TitlecaseLetter
      | Gc::ModifierLetter
      | Gc::OtherLetter
      | Gc::LetterNumber
      | Gc::CurrencySymbol
      | Gc::ConnectorPunctuation
  )
}

/// `Character.isJavaIdentifierPart(char)`
pub fn is_java_identifier_part(unit: u16) -> bool {
  is_java_identifier_start(unit)
    || matches!(category(unit), Gc::DecimalNumber | Gc::NonspacingMark | Gc::SpacingMark)
    || is_identifier_ignorable(unit)
}

/// `Character.isDigit(char)`
pub fn is_digit(c: char) -> bool {
  get_general_category(c) == Gc::DecimalNumber
}

/// `String.trim()` (removes code points <= ' ').
pub fn java_trim(s: &str) -> &str {
  s.trim_matches(|c: char| (c as u32) <= 0x20)
}

// ----------------------------------------------------------------------------
// Java strings with lone surrogates
// ----------------------------------------------------------------------------

/// Java strings (from class files) may contain lone surrogates, which a Rust `String` cannot hold.
/// They are kept as the characters `U+10F800..=U+10FFFF` (the end of the supplementary private use
/// area B); [`JavaUnits::java_units`] maps them back to the original code units.
const LONE_SURROGATE_BASE: u32 = 0x10_F800;

/// The stand-in character of a lone surrogate unit (`0xD800..=0xDFFF`).
pub fn lone_surrogate_char(unit: u16) -> char {
  char::from_u32(LONE_SURROGATE_BASE + (u32::from(unit) & 0x7FF)).unwrap_or(char::REPLACEMENT_CHARACTER)
}

/// The lone surrogate unit a stand-in character represents.
pub fn lone_surrogate_unit(c: char) -> Option<u16> {
  let v = c as u32;
  if v >= LONE_SURROGATE_BASE {
    u16::try_from(0xD800 + (v - LONE_SURROGATE_BASE)).ok()
  } else {
    None
  }
}

/// UTF-16 code units of a Java string.
pub struct JavaUnitsIter<'a> {
  chars: std::str::Chars<'a>,
  pending: Option<u16>,
}

impl Iterator for JavaUnitsIter<'_> {
  type Item = u16;

  fn next(&mut self) -> Option<u16> {
    if let Some(low) = self.pending.take() {
      return Some(low);
    }
    let c = self.chars.next()?;
    if let Some(unit) = lone_surrogate_unit(c) {
      return Some(unit);
    }
    let mut buf = [0u16; 2];
    let units = c.encode_utf16(&mut buf);
    if let [high, low] = units {
      self.pending = Some(*low);
      Some(*high)
    } else {
      units.first().copied()
    }
  }
}

/// `str::encode_utf16` for Java strings (restores lone surrogates).
pub trait JavaUnits {
  fn java_units(&self) -> JavaUnitsIter<'_>;
}

impl JavaUnits for str {
  fn java_units(&self) -> JavaUnitsIter<'_> {
    JavaUnitsIter { chars: self.chars(), pending: None }
  }
}

/// `new String(char[])`: decodes UTF-16 code units, keeping lone surrogates (see [`lone_surrogate_char`]).
pub fn string_from_units(units: &[u16]) -> String {
  char::decode_utf16(units.iter().copied())
    .map(|r| match r {
      Ok(c) => c,
      Err(e) => lone_surrogate_char(e.unpaired_surrogate()),
    })
    .collect()
}

/// The text as Java's UTF-8 encoder writes it (`String.getBytes(UTF_8)`): lone surrogates become `?`.
pub fn to_java_utf8(s: &str) -> std::borrow::Cow<'_, str> {
  if !s.is_ascii() && s.chars().any(|c| lone_surrogate_unit(c).is_some()) {
    std::borrow::Cow::Owned(s.chars().map(|c| if lone_surrogate_unit(c).is_some() { '?' } else { c }).collect())
  } else {
    std::borrow::Cow::Borrowed(s)
  }
}

/// Number of UTF-16 code units of a string (`String.length()`).
pub fn utf16_len(s: &str) -> usize {
  s.java_units().count()
}

/// `String.hashCode()`
pub fn java_string_hash(s: &str) -> i32 {
  s.java_units().fold(0i32, |h, u| h.wrapping_mul(31).wrapping_add(u as i32))
}

/// `String.compareTo`: lexicographic comparison of the UTF-16 code units.
pub fn java_compare(a: &str, b: &str) -> std::cmp::Ordering {
  a.java_units().cmp(b.java_units())
}
