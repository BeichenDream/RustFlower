//! `java.util.jar.Manifest` reading and writing.
//!
//! Output archives contain the manifest as `JarOutputStream` writes it: parsed by `new Manifest(in)`
//! and serialized again by `Manifest.write` (version header first, CRLF line ends, lines wrapped at
//! 72 bytes, sections in `HashMap` order). This reproduces the JDK 17 implementation, including its
//! quirks: a last line without a line terminator is ignored, lines are limited to 512 bytes, and
//! attribute names are compared case-insensitively.

use crate::error::{DecompError, Result};
use crate::util::java_hash::JavaHashMap;
use crate::util::java_chars::JavaUnits;

const MANIFEST_VERSION: &str = "Manifest-Version";
const SIGNATURE_VERSION: &str = "Signature-Version";
/// Size of the line buffer of `Manifest.read`.
const LINE_BUFFER: usize = 512;

/// `Attributes`: a `LinkedHashMap` keyed by case-insensitive `Attributes.Name`s.
#[derive(Debug, Clone, Default)]
struct Attributes {
  /// (name as first inserted, value) in insertion order
  entries: Vec<(String, String)>,
}

impl Attributes {
  fn position(&self, name: &str) -> Option<usize> {
    self.entries.iter().position(|(n, _)| n.eq_ignore_ascii_case(name))
  }

  /// `getValue(name)`
  fn get_value(&self, name: &str) -> Option<&str> {
    self.position(name).and_then(|i| self.entries.get(i)).map(|(_, v)| v.as_str())
  }

  /// `putValue(name, value)`: returns whether a value was replaced.
  fn put_value(&mut self, name: String, value: String) -> Result<bool> {
    if !is_valid_name(&name) {
      return Err(DecompError::io(format!("invalid header field name: {}", name)));
    }
    match self.position(&name).and_then(|i| self.entries.get_mut(i)) {
      Some(slot) => {
        slot.1 = value;
        Ok(true)
      }
      None => {
        self.entries.push((name, value));
        Ok(false)
      }
    }
  }

  /// `Attributes.read(is, lbuf, filename, lineNumber)`
  fn read(&mut self, input: &mut LineReader<'_>, line_number: &mut i32) -> Result<()> {
    let mut name: Option<String> = None;
    let mut full_line: Vec<u8> = Vec::new();

    while let Some(line) = input.read_line() {
      let mut len = line.len();
      let c = line.get(len - 1).copied().unwrap_or(0);
      len -= 1;
      *line_number += 1;

      if c != b'\n' && c != b'\r' {
        return Err(DecompError::io(format!("line too long (line {})", line_number)));
      }
      if len > 0 && line.get(len - 1) == Some(&b'\r') {
        len -= 1;
      }
      if len == 0 {
        break;
      }
      let value;
      if line.first() == Some(&b' ') {
        // continuation of previous line
        if name.is_none() {
          return Err(DecompError::io(format!("misplaced continuation line (line {})", line_number)));
        }
        full_line.extend_from_slice(line.get(1..len).unwrap_or(&[]));
        if input.peek() == Some(b' ') {
          continue;
        }
        value = String::from_utf8_lossy(&full_line).into_owned();
        full_line.clear();
      } else {
        let mut i = 0usize;
        loop {
          let ch = line.get(i).copied().unwrap_or(0);
          i += 1;
          if ch == b':' {
            break;
          }
          if i >= len {
            return Err(DecompError::io(format!("invalid header field (line {})", line_number)));
          }
        }
        let sep = line.get(i).copied().unwrap_or(0);
        i += 1;
        if sep != b' ' {
          return Err(DecompError::io(format!("invalid header field (line {})", line_number)));
        }
        name = Some(String::from_utf8_lossy(line.get(..i - 2).unwrap_or(&[])).into_owned());
        if input.peek() == Some(b' ') {
          full_line.clear();
          full_line.extend_from_slice(line.get(i..len).unwrap_or(&[]));
          continue;
        }
        value = String::from_utf8_lossy(line.get(i..len).unwrap_or(&[])).into_owned();
      }
      let n = name.clone().unwrap_or_default();
      // (a duplicate name only causes a warning of the JDK's platform logger)
      self.put_value(n, value)?;
    }
    Ok(())
  }

  /// `Attributes.write(out)`
  fn write(&self, out: &mut Vec<u8>) {
    for (name, value) in &self.entries {
      println72(out, &format!("{}: {}", name, value));
    }
    println(out); // empty line after individual section
  }

  /// `Attributes.writeMain(out)`
  fn write_main(&self, out: &mut Vec<u8>) {
    // write out the *-Version header first, if it exists
    let mut vername = MANIFEST_VERSION;
    let mut version = self.get_value(vername);
    if version.is_none() {
      vername = SIGNATURE_VERSION;
      version = self.get_value(vername);
    }

    if let Some(v) = version {
      out.extend_from_slice(format!("{}: {}", vername, v).as_bytes());
      println(out);

      // write out all attributes except for the version we wrote out earlier
      for (name, value) in &self.entries {
        if !name.eq_ignore_ascii_case(vername) {
          println72(out, &format!("{}: {}", name, value));
        }
      }
    }

    println(out); // empty line after main attributes section
  }
}

/// `Attributes.Name` validation: 1..=70 ASCII alphanumerics, `_` or `-`.
fn is_valid_name(name: &str) -> bool {
  let len = name.java_units().count();
  len > 0 && len <= 70 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `Manifest.println72(out, line)`
fn println72(out: &mut Vec<u8>, line: &str) {
  let bytes = line.as_bytes();
  if let Some((first, rest)) = bytes.split_first() {
    // the first line can hold one byte more than continuation lines, which start with a space
    out.push(*first);
    let mut rest = rest;
    while rest.len() > 71 {
      let (chunk, tail) = rest.split_at(71);
      out.extend_from_slice(chunk);
      println(out);
      out.push(b' ');
      rest = tail;
    }
    out.extend_from_slice(rest);
  }
  println(out);
}

/// `Manifest.println(out)`
fn println(out: &mut Vec<u8>) {
  out.extend_from_slice(b"\r\n");
}

/// `Manifest.FastInputStream` over a complete buffer.
struct LineReader<'a> {
  data: &'a [u8],
  pos: usize,
}

impl<'a> LineReader<'a> {
  /// `readLine(lbuf)`: a line including its terminator (CRLF, LF or CR), at most 512 bytes; `None` at
  /// the end of the input, including for a last line without a terminator.
  fn read_line(&mut self) -> Option<&'a [u8]> {
    if self.pos >= self.data.len() {
      return None;
    }
    let max = (self.pos + LINE_BUFFER).min(self.data.len());
    let mut end = self.pos;
    let mut c = 0u8;
    while end < max {
      c = self.data.get(end).copied().unwrap_or(0);
      end += 1;
      if c == b'\n' || c == b'\r' {
        break;
      }
    }
    if c == b'\r' && end < max && self.data.get(end) == Some(&b'\n') {
      end += 1;
    }
    let start = self.pos;
    self.pos = end;
    let terminated = c == b'\n' || c == b'\r';
    if !terminated && end == self.data.len() && end - start < LINE_BUFFER {
      // the JDK reads on, finds the end of the stream and returns -1 for the whole line
      return None;
    }
    self.data.get(start..end)
  }

  /// `peek()`
  fn peek(&self) -> Option<u8> {
    self.data.get(self.pos).copied()
  }
}

/// A parsed manifest (`java.util.jar.Manifest`).
#[derive(Debug, Clone, Default)]
pub struct Manifest {
  main: Attributes,
  /// per-entry sections, iterating like the Java `HashMap`
  entries: JavaHashMap<String, Attributes>,
}

impl Manifest {
  /// `getMainAttributes().getValue(name)`
  pub fn main_value(&self, name: &str) -> Option<&str> {
    self.main.get_value(name)
  }

  /// `new Manifest(in)`
  pub fn read(data: &[u8]) -> Result<Manifest> {
    let mut input = LineReader { data, pos: 0 };
    let mut manifest = Manifest::default();
    let mut line_number = 0i32;
    // Read the main attributes for the manifest
    manifest.main.read(&mut input, &mut line_number)?;

    // Now parse the manifest entries
    let mut name: Option<String> = None;
    let mut skip_empty_lines = true;
    let mut lastline: Vec<u8> = Vec::new();

    while let Some(line) = input.read_line() {
      let mut len = line.len();
      let c = line.get(len - 1).copied().unwrap_or(0);
      len -= 1;
      line_number += 1;

      if c != b'\n' && c != b'\r' {
        return Err(DecompError::io(format!("manifest line too long (line {})", line_number)));
      }
      if len > 0 && line.get(len - 1) == Some(&b'\r') {
        len -= 1;
      }
      if len == 0 && skip_empty_lines {
        continue;
      }
      skip_empty_lines = false;

      let section_name = match &name {
        None => {
          let parsed = parse_name(line, len).ok_or_else(|| DecompError::io(format!("invalid manifest format (line {})", line_number)))?;
          if input.peek() == Some(b' ') {
            // name is wrapped
            lastline = line.get(6..len).unwrap_or(&[]).to_vec();
            name = Some(parsed);
            continue;
          }
          parsed
        }
        Some(_) => {
          // continuation line
          lastline.extend_from_slice(line.get(1..len).unwrap_or(&[]));
          if input.peek() == Some(b' ') {
            // name is wrapped
            continue;
          }
          let n = String::from_utf8_lossy(&lastline).into_owned();
          lastline.clear();
          n
        }
      };
      let mut attr = manifest.entries.get(&section_name).cloned().unwrap_or_default();
      attr.read(&mut input, &mut line_number)?;
      manifest.entries.insert(section_name, attr);

      name = None;
      skip_empty_lines = true;
    }
    Ok(manifest)
  }

  /// `write(out)`
  pub fn write(&self) -> Vec<u8> {
    let mut out = Vec::new();
    // Write out the main attributes for the manifest
    self.main.write_main(&mut out);
    // Now write out the per-entry attributes
    for (name, attributes) in self.entries.iter() {
      println72(&mut out, &format!("Name: {}", name));
      attributes.write(&mut out);
    }
    out
  }
}

/// `Manifest.parseName(lbuf, len)`: `Name: ` (case-insensitive) followed by the section name.
fn parse_name(line: &[u8], len: usize) -> Option<String> {
  let head = line.get(..6)?;
  let lower: Vec<u8> = head.iter().map(|b| b.to_ascii_lowercase()).collect();
  if lower.get(..4) == Some(b"name".as_slice()) && head.get(4) == Some(&b':') && head.get(5) == Some(&b' ') {
    Some(String::from_utf8_lossy(line.get(6..len).unwrap_or(&[])).into_owned())
  } else {
    None
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn rewrite(s: &str) -> String {
    match Manifest::read(s.as_bytes()) {
      Ok(m) => String::from_utf8_lossy(&m.write()).into_owned(),
      Err(e) => format!("ERR {}", e.summary()),
    }
  }

  #[test]
  fn version_first_and_crlf() {
    assert_eq!(rewrite("Created-By: x\nManifest-Version: 1.0\n\n"), "Manifest-Version: 1.0\r\nCreated-By: x\r\n\r\n");
  }

  #[test]
  fn without_version_nothing_but_the_blank_line() {
    assert_eq!(rewrite("Created-By: x\n"), "\r\n");
  }

  #[test]
  fn last_line_without_terminator_is_ignored() {
    assert_eq!(rewrite("Manifest-Version: 1.0\nCreated-By: x"), "Manifest-Version: 1.0\r\n\r\n");
  }

  #[test]
  fn continuation_lines_and_wrapping() {
    let long = "a".repeat(100);
    let input = format!("Manifest-Version: 1.0\nClass-Path: {}\n {}\n\n", &long[..50], &long[50..]);
    let expected = format!("Manifest-Version: 1.0\r\nClass-Path: {}\r\n {}\r\n\r\n", &long[..60], &long[60..]);
    assert_eq!(rewrite(&input), expected);
  }

  #[test]
  fn case_insensitive_names() {
    assert_eq!(rewrite("manifest-version: 1.0\nA: 1\na: 2\n\n"), "Manifest-Version: 1.0\r\nA: 2\r\n\r\n");
  }

  #[test]
  fn sections() {
    assert_eq!(rewrite("Manifest-Version: 1.0\n\nName: x/Y.class\nSealed: true\n\n"), "Manifest-Version: 1.0\r\n\r\nName: x/Y.class\r\nSealed: true\r\n\r\n");
  }

  #[test]
  fn invalid() {
    assert!(rewrite("Manifest-Version 1.0\n").starts_with("ERR"));
    assert!(rewrite(" x\n").starts_with("ERR"));
  }
}
