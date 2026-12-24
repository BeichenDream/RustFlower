//! Big-endian class file reading (`DataInputStream` / `DataInputFullStream`), built on
//! `std::io::Cursor` + `byteorder`, with modified UTF-8 decoded by `cesu8`.

use std::io::{Cursor, Read};

use arcstr::ArcStr;

use byteorder::{BigEndian, ReadBytesExt};

use crate::error::{DecompError, Result};

pub struct DataInput<'a> {
  cursor: Cursor<&'a [u8]>,
}

fn eof(_: std::io::Error) -> DecompError {
  DecompError::io("premature end of stream")
}

impl<'a> DataInput<'a> {
  pub fn new(data: &'a [u8]) -> Self {
    DataInput { cursor: Cursor::new(data) }
  }

  pub fn position(&self) -> u64 {
    self.cursor.position()
  }

  pub fn read_u8(&mut self) -> Result<u8> {
    self.cursor.read_u8().map_err(eof)
  }

  pub fn read_i8(&mut self) -> Result<i8> {
    self.cursor.read_i8().map_err(eof)
  }

  pub fn read_u16(&mut self) -> Result<u16> {
    self.cursor.read_u16::<BigEndian>().map_err(eof)
  }

  pub fn read_i16(&mut self) -> Result<i16> {
    self.cursor.read_i16::<BigEndian>().map_err(eof)
  }

  pub fn read_i32(&mut self) -> Result<i32> {
    self.cursor.read_i32::<BigEndian>().map_err(eof)
  }

  pub fn read_i64(&mut self) -> Result<i64> {
    self.cursor.read_i64::<BigEndian>().map_err(eof)
  }

  pub fn read_f32(&mut self) -> Result<f32> {
    self.cursor.read_f32::<BigEndian>().map_err(eof)
  }

  pub fn read_f64(&mut self) -> Result<f64> {
    self.cursor.read_f64::<BigEndian>().map_err(eof)
  }

  /// Reads exactly `n` bytes.
  pub fn read_bytes(&mut self, n: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    self.cursor.read_exact(&mut buf).map_err(eof)?;
    Ok(buf)
  }

  /// Reads exactly `n` bytes, borrowed from the input (no copy).
  pub fn read_slice(&mut self, n: usize) -> Result<&'a [u8]> {
    let data: &'a [u8] = self.cursor.get_ref();
    let start = usize::try_from(self.cursor.position()).map_err(|_| DecompError::io("premature end of stream"))?;
    let slice = start.checked_add(n).and_then(|end| data.get(start..end)).ok_or_else(|| DecompError::io("premature end of stream"))?;
    self.cursor.set_position((start + n) as u64);
    Ok(slice)
  }

  /// Skips `n` bytes.
  pub fn discard(&mut self, n: usize) -> Result<()> {
    let new_pos = self.cursor.position().saturating_add(n as u64);
    if new_pos > self.cursor.get_ref().len() as u64 {
      return Err(DecompError::io("premature end of stream"));
    }
    self.cursor.set_position(new_pos);
    Ok(())
  }

  /// `DataInputStream.readUTF`: 2-byte length followed by modified UTF-8.
  pub fn read_utf(&mut self) -> Result<String> {
    let len = self.read_u16()? as usize;
    let bytes = self.read_slice(len)?;
    decode_modified_utf8(bytes)
  }

  /// [`DataInput::read_utf`] as a shared string, the copy of the interner if given.
  pub fn read_utf_shared(&mut self, interner: Option<&crate::structs::interner::StringInterner>) -> Result<ArcStr> {
    let len = self.read_u16()? as usize;
    let bytes = self.read_slice(len)?;
    let share = |s: &str| match interner {
      Some(i) => i.intern(s),
      None => ArcStr::from(s),
    };
    if !bytes.iter().any(|b| *b >= 0xF0) {
      if let Ok(s) = cesu8::from_java_cesu8(bytes) {
        return Ok(share(&s));
      }
    }
    read_utf_units(bytes).map(|units| share(&crate::util::java_chars::string_from_units(&units)))
  }
}

/// Decodes Java "modified UTF-8" like `DataInputStream.readUTF`.
///
/// Well-formed input is decoded by the `cesu8` crate. Java also accepts what that crate rejects:
/// overlong forms and unpaired surrogates (e.g. in character range tables or produced by
/// obfuscators), which are decoded by the port of `readUTF` below; lone surrogates are kept as
/// described in [`crate::util::java_chars::lone_surrogate_char`].
pub fn decode_modified_utf8(bytes: &[u8]) -> Result<String> {
  // the crate also accepts 4-byte UTF-8 sequences, which `readUTF` rejects
  if !bytes.iter().any(|b| *b >= 0xF0) {
    if let Ok(s) = cesu8::from_java_cesu8(bytes) {
      return Ok(s.into_owned());
    }
  }
  read_utf_units(bytes).map(|units| crate::util::java_chars::string_from_units(&units))
}

/// The decoding loop of `DataInputStream.readUTF`.
fn read_utf_units(bytes: &[u8]) -> Result<Vec<u16>> {
  let utflen = bytes.len();
  let byte = |i: usize| -> u32 { bytes.get(i).map(|b| u32::from(*b)).unwrap_or(0) };
  let mut units: Vec<u16> = Vec::with_capacity(utflen);
  let mut count = 0usize;
  while count < utflen {
    let c = byte(count);
    match c >> 4 {
      0..=7 => {
        // 0xxxxxxx
        count += 1;
        units.push(c as u16);
      }
      12 | 13 => {
        // 110x xxxx   10xx xxxx
        count += 2;
        if count > utflen {
          return Err(DecompError::io("malformed input: partial character at end"));
        }
        let char2 = byte(count - 1);
        if (char2 & 0xC0) != 0x80 {
          return Err(DecompError::io(format!("malformed input around byte {}", count)));
        }
        units.push((((c & 0x1F) << 6) | (char2 & 0x3F)) as u16);
      }
      14 => {
        // 1110 xxxx  10xx xxxx  10xx xxxx
        count += 3;
        if count > utflen {
          return Err(DecompError::io("malformed input: partial character at end"));
        }
        let char2 = byte(count - 2);
        let char3 = byte(count - 1);
        if (char2 & 0xC0) != 0x80 || (char3 & 0xC0) != 0x80 {
          return Err(DecompError::io(format!("malformed input around byte {}", count - 1)));
        }
        units.push((((c & 0x0F) << 12) | ((char2 & 0x3F) << 6) | (char3 & 0x3F)) as u16);
      }
      _ => {
        // 10xx xxxx,  1111 xxxx
        return Err(DecompError::io(format!("malformed input around byte {}", count)));
      }
    }
  }
  Ok(units)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::util::java_chars::JavaUnits;

  #[test]
  fn nul_and_lone_surrogates() {
    // "\u0000a\ud800b" in modified UTF-8
    let bytes = [0xC0, 0x80, b'a', 0xED, 0xA0, 0x80, b'b'];
    let s = decode_modified_utf8(&bytes).unwrap_or_default();
    let units: Vec<u16> = s.java_units().collect();
    assert_eq!(units, vec![0, u16::from(b'a'), 0xD800, u16::from(b'b')]);
  }

  #[test]
  fn surrogate_pairs() {
    // U+1F600 as a CESU-8 surrogate pair
    let bytes = [0xED, 0xA0, 0xBD, 0xED, 0xB8, 0x80];
    assert_eq!(decode_modified_utf8(&bytes).unwrap_or_default(), "\u{1F600}");
  }

  #[test]
  fn malformed() {
    assert!(decode_modified_utf8(&[0xF0, 0x9F, 0x98, 0x80]).is_err());
    assert!(decode_modified_utf8(&[0xC3]).is_err());
  }
}
