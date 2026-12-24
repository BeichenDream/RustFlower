//! A gap buffer for UTF-16 text.
//!
//! [`crate::util::text_buffer::TextBuffer::reformat`] inserts line breaks and indents at a cursor
//! that moves from the start of the text to its end. In a plain vector every insertion moves all
//! the units after it (quadratic in the number of insertions: a third of the writing time of files
//! with long lines). Here the text has a gap of unused units at the editing position: an insertion
//! fills the gap, and the units after the cursor are moved once, as the cursor passes them.

/// Units compared at once by the searches: a chunk has no early exit, so the comparisons of a chunk
/// become vector instructions (a long line is otherwise compared unit by unit, and reformatting
/// searches the rest of it for every group of the line).
const CHUNK: usize = 32;

fn chunk_has(chunk: &[u16], x: u16) -> bool {
  chunk.iter().fold(false, |found, &u| found | (u == x))
}

/// The position of the first unit `x` of `hay`.
fn first_unit(hay: &[u16], x: u16) -> Option<usize> {
  let mut chunks = hay.chunks_exact(CHUNK);
  let mut base = 0usize;
  for chunk in &mut chunks {
    if chunk_has(chunk, x) {
      return chunk.iter().position(|&u| u == x).map(|p| base + p);
    }
    base += CHUNK;
  }
  chunks.remainder().iter().position(|&u| u == x).map(|p| base + p)
}

/// The position of the last unit `x` of `hay`.
fn last_unit(hay: &[u16], x: u16) -> Option<usize> {
  let mut chunks = hay.rchunks_exact(CHUNK);
  let mut end = hay.len();
  for chunk in &mut chunks {
    end -= CHUNK;
    if chunk_has(chunk, x) {
      return chunk.iter().rposition(|&u| u == x).map(|p| end + p);
    }
  }
  chunks.remainder().iter().rposition(|&u| u == x)
}

/// The first position at or after `from` where the (non-empty) `needle` occurs in `hay`.
pub fn find_units(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
  let (&first, rest) = needle.split_first()?;
  let mut i = from;
  loop {
    let p = i + first_unit(hay.get(i..)?, first)?;
    if p.checked_add(1).and_then(|s| hay.get(s..s + rest.len())) == Some(rest) {
      return Some(p);
    }
    i = p + 1;
  }
}

/// The last position at or before `from` where the (non-empty) `needle` occurs in `hay`.
pub fn rfind_units(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
  let (&first, rest) = needle.split_first()?;
  let mut end = from.saturating_add(1).min(hay.len());
  loop {
    let p = last_unit(hay.get(..end)?, first)?;
    if hay.get(p + 1..p + 1 + rest.len()) == Some(rest) {
      return Some(p);
    }
    end = p;
  }
}

/// UTF-16 text with a gap of unused units at the editing position: `buf` holds the units before
/// the gap, `gap_len` unused units, then the units after the gap.
pub struct GapText {
  buf: Vec<u16>,
  /// The position of the gap: the number of units before it.
  gap: usize,
  /// The number of unused units (`gap + gap_len <= buf.len()`).
  gap_len: usize,
}

impl GapText {
  /// Takes over `units` without copying them; the gap is at the end.
  pub fn new(units: Vec<u16>) -> Self {
    let gap = units.len();
    GapText { buf: units, gap, gap_len: 0 }
  }

  /// The number of units of the text.
  pub fn len(&self) -> usize {
    self.buf.len().saturating_sub(self.gap_len)
  }

  pub fn is_empty(&self) -> bool {
    self.len() == 0
  }

  /// The unit at `pos`.
  pub fn get(&self, pos: usize) -> Option<u16> {
    if pos < self.gap {
      self.buf.get(pos).copied()
    } else {
      pos.checked_add(self.gap_len).and_then(|p| self.buf.get(p)).copied()
    }
  }

  /// Whether `needle` occurs at `pos`.
  pub fn matches_at(&self, pos: usize, needle: &[u16]) -> bool {
    let end = match pos.checked_add(needle.len()) {
      Some(e) if e <= self.len() => e,
      _ => return false,
    };
    if end <= self.gap {
      self.buf.get(pos..end) == Some(needle)
    } else if pos >= self.gap {
      self.buf.get(pos + self.gap_len..end + self.gap_len) == Some(needle)
    } else {
      needle.iter().enumerate().all(|(k, u)| self.get(pos + k) == Some(*u))
    }
  }

  /// The first position at or after `from` where the (non-empty) `needle` occurs.
  pub fn find(&self, needle: &[u16], from: usize) -> Option<usize> {
    let first = *needle.first()?;
    let front = self.buf.get(..self.gap)?;
    let back = self.buf.get(self.gap + self.gap_len..)?;
    let mut i = from;
    while i < self.gap {
      let p = match first_unit(front.get(i..)?, first) {
        Some(q) => i + q,
        None => break,
      };
      // (a match may continue after the gap)
      if self.matches_at(p, needle) {
        return Some(p);
      }
      i = p + 1;
    }
    let mut j = i.max(self.gap) - self.gap;
    loop {
      let q = j + first_unit(back.get(j..)?, first)?;
      if self.matches_at(self.gap + q, needle) {
        return Some(self.gap + q);
      }
      j = q + 1;
    }
  }

  /// The last position at or before `from` where the (non-empty) `needle` occurs.
  pub fn rfind(&self, needle: &[u16], from: usize) -> Option<usize> {
    let first = *needle.first()?;
    let end = from.saturating_add(1).min(self.len());
    let front = self.buf.get(..self.gap)?;
    let back = self.buf.get(self.gap + self.gap_len..)?;
    if end > self.gap {
      let mut e = end - self.gap;
      while let Some(q) = last_unit(back.get(..e)?, first) {
        if self.matches_at(self.gap + q, needle) {
          return Some(self.gap + q);
        }
        e = q;
      }
    }
    let mut e = end.min(self.gap);
    while let Some(p) = last_unit(front.get(..e)?, first) {
      if self.matches_at(p, needle) {
        return Some(p);
      }
      e = p;
    }
    None
  }

  /// Moves the gap to `pos` (at most the end of the text): the units between the old and the new
  /// position of the gap move to its other side.
  fn move_gap(&mut self, pos: usize) {
    let pos = pos.min(self.len());
    if pos < self.gap {
      // the units from `pos` to the gap move behind it (`gap + gap_len <= buf.len()`)
      self.buf.copy_within(pos..self.gap, pos + self.gap_len);
    } else if pos > self.gap {
      // the units after the gap up to `pos` move before it (`pos + gap_len <= buf.len()`)
      let after = self.gap + self.gap_len;
      self.buf.copy_within(after..pos + self.gap_len, self.gap);
    }
    self.gap = pos;
  }

  /// Makes the gap at least `n` units long. It grows with the text, so that an insertion costs
  /// amortized only its units.
  fn reserve(&mut self, n: usize) {
    if self.gap_len >= n {
      return;
    }
    let extra = n.max(self.len() / 4 + 64) - self.gap_len;
    let old_len = self.buf.len();
    let after = self.gap + self.gap_len;
    self.buf.resize(old_len + extra, 0);
    // the units after the gap move to the end (`after <= old_len`)
    self.buf.copy_within(after..old_len, after + extra);
    self.gap_len += extra;
  }

  /// Inserts `units` `count` times at `pos` (at most the end of the text).
  pub fn insert_repeated(&mut self, pos: usize, units: &[u16], count: usize) {
    let n = units.len().saturating_mul(count);
    if n == 0 {
      return;
    }
    self.move_gap(pos);
    self.reserve(n);
    if let Some(dest) = self.buf.get_mut(self.gap..self.gap + n) {
      for (d, u) in dest.iter_mut().zip(units.iter().cycle()) {
        *d = *u;
      }
      self.gap += n;
      self.gap_len -= n;
    }
  }

  /// Removes the units from `start` to `end` (at most the end of the text): they join the gap.
  pub fn remove(&mut self, start: usize, end: usize) {
    let len = self.len();
    let start = start.min(len);
    let end = end.min(len).max(start);
    self.move_gap(start);
    self.gap_len += end - start;
  }

  /// The text: the gap is moved to the end and dropped (the units are not copied again).
  pub fn into_vec(mut self) -> Vec<u16> {
    let len = self.len();
    self.move_gap(len);
    self.buf.truncate(len);
    self.buf
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn naive_find(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    (from..hay.len()).find(|&p| hay.get(p..p + needle.len()) == Some(needle))
  }

  fn naive_rfind(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    (0..=from.min(hay.len())).rev().find(|&p| hay.get(p..p + needle.len()) == Some(needle))
  }

  #[test]
  fn searches_like_comparing_every_position() {
    // a pseudo-random text of few distinct units, with gaps at every position
    let mut seed = 12345u32;
    let mut units = Vec::new();
    for _ in 0..300 {
      seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
      units.push(match (seed >> 16) % 4 {
        0 => 10u16,
        1 => 13,
        2 => 32,
        _ => 97,
      });
    }
    for needle in [&[10u16][..], &[13, 10], &[32, 32, 10], &[97, 97, 97, 97]] {
      for gap in (0..=units.len()).step_by(7) {
        let mut text = GapText::new(units.clone());
        text.insert_repeated(gap, &[], 0);
        text.remove(gap, gap);
        text.move_gap(gap);
        text.reserve(5);
        for from in 0..=units.len() + 1 {
          assert_eq!(text.find(needle, from), naive_find(&units, needle, from), "find {:?} from {} gap {}", needle, from, gap);
          assert_eq!(text.rfind(needle, from), naive_rfind(&units, needle, from), "rfind {:?} from {} gap {}", needle, from, gap);
          assert_eq!(find_units(&units, needle, from), naive_find(&units, needle, from));
          assert_eq!(rfind_units(&units, needle, from), naive_rfind(&units, needle, from));
        }
      }
    }
  }

  fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
  }

  /// Every operation on a gap text and on a plain vector gives the same text.
  #[test]
  fn same_as_vector() {
    let mut model = units("public class A {\n  void m() { call(a, b, c); }\n}\n");
    let mut text = GapText::new(model.clone());
    let indent = units("    ");
    let nl = units("\n");
    // positions forward, backward, at the ends and beyond, repeated inserts, removals
    let ops: [(usize, usize, usize); 12] = [(5, 0, 1), (17, 0, 2), (3, 4, 0), (40, 0, 3), (0, 1, 1), (60, 70, 0), (999, 0, 1), (10, 12, 2), (25, 25, 0), (7, 0, 0), (52, 53, 1), (30, 31, 5)];
    for (pos, end, count) in ops {
      let len = model.len();
      if end > 0 {
        let s = pos.min(len);
        let e = end.min(len).max(s);
        model.drain(s..e);
        text.remove(pos, end);
        let p = s.min(model.len());
        for _ in 0..count {
          model.splice(p..p, nl.iter().copied());
        }
        text.insert_repeated(pos.min(len), &nl, count);
      } else {
        let p = pos.min(len);
        for _ in 0..count {
          model.splice(p..p, indent.iter().copied());
        }
        text.insert_repeated(pos, &indent, count);
      }
      assert_eq!(text.len(), model.len());
      for (i, u) in model.iter().enumerate() {
        assert_eq!(text.get(i), Some(*u));
      }
      assert_eq!(text.get(model.len()), None);
      for i in 0..model.len() + 2 {
        assert_eq!(text.matches_at(i, &nl), model.get(i..i + 1) == Some(&nl[..]));
        assert_eq!(text.matches_at(i, &indent), model.get(i..i + 4) == Some(&indent[..]));
      }
    }
    assert_eq!(text.into_vec(), model);
  }

  #[test]
  fn grows_and_keeps_the_units() {
    let mut text = GapText::new(Vec::new());
    assert!(text.is_empty());
    let a = units("ab");
    for i in 0..1000 {
      text.insert_repeated(i * 2, &a, 1);
    }
    let expected: Vec<u16> = a.iter().copied().cycle().take(2000).collect();
    assert_eq!(text.into_vec(), expected);
  }
}
