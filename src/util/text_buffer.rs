//! Port of `TextBuffer`: a string builder that keeps track of bytecode offset mappings,
//! text tokens and "possible newline" groups used for line-length based reformatting.
//!
//! The text is stored as UTF-16 code units so that all offsets and line lengths are
//! computed exactly like in the Java implementation.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use foldhash::{HashMap, HashMapExt};
use crate::util::gap_text::{self, GapText};
use thin_vec::ThinVec;
use crate::util::java_chars::JavaUnits;

use crate::util::IndexMap;

use crate::error::{DecompError, Result};
use crate::fernflower::collectors::bytecode_mapping_tracer::BytecodeMappingTracer;
use crate::util::token::{shared_str, TextToken, TextTokenVisitor, TokenKind};

/// Settings a text buffer is created with (taken from the decompiler options).
#[derive(Debug, Clone)]
pub struct TextSettings {
  pub line_separator: String,
  pub indent: String,
  pub preferred_line_length: i32,
  /// Whether the buffers record which text the bytecode offsets were written to (the mapping is
  /// only read for `bytecode-source-mapping`).
  pub bytecode_mapping: bool,
  /// Whether the buffers record the text tokens (they are only read for `dump-text-tokens`).
  pub text_tokens: bool,
}

impl Default for TextSettings {
  fn default() -> Self {
    TextSettings {
      line_separator: "\n".to_string(),
      indent: "   ".to_string(),
      preferred_line_length: 160,
      bytecode_mapping: true,
      text_tokens: true,
    }
  }
}

/// The text settings in the form the buffers use them (shared by all buffers of a thread: a
/// buffer is created for nearly every expression that is written).
#[derive(Debug, Clone)]
struct BufferSettings {
  line_separator: Arc<[u16]>,
  indent: Arc<[u16]>,
  preferred_line_length: i32,
  bytecode_mapping: bool,
  text_tokens: bool,
}

impl BufferSettings {
  fn of(settings: &TextSettings) -> Self {
    BufferSettings {
      line_separator: settings.line_separator.java_units().collect::<Vec<u16>>().into(),
      indent: settings.indent.java_units().collect::<Vec<u16>>().into(),
      preferred_line_length: settings.preferred_line_length,
      bytecode_mapping: settings.bytecode_mapping,
      text_tokens: settings.text_tokens,
    }
  }
}

thread_local! {
  static TEXT_SETTINGS: std::cell::RefCell<(TextSettings, BufferSettings)> = std::cell::RefCell::new({
    let settings = TextSettings::default();
    let shared = BufferSettings::of(&settings);
    (settings, shared)
  });
}

/// Installs the text settings for buffers created on the current thread.
pub fn set_text_settings(settings: TextSettings) {
  TEXT_SETTINGS.with(|s| {
    if let Ok(mut b) = s.try_borrow_mut() {
      let shared = BufferSettings::of(&settings);
      *b = (settings, shared);
    }
  });
}

/// Current text settings of this thread.
pub fn text_settings() -> TextSettings {
  TEXT_SETTINGS.with(|s| s.try_borrow().map(|b| b.0.clone()).unwrap_or_default())
}

fn buffer_settings() -> BufferSettings {
  TEXT_SETTINGS.with(|s| s.try_borrow().map(|b| b.1.clone()).unwrap_or_else(|_| BufferSettings::of(&TextSettings::default())))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct BytecodeMappingKey {
  bytecode_offset: i32,
  // None signifies the current class
  class: Option<std::sync::Arc<str>>,
  method: Option<std::sync::Arc<str>>,
}

#[derive(Debug, Clone)]
struct Replacement {
  start: i32,
  length: i32,
  dedent: bool,
}

/// (The lists are `ThinVec`s: one pointer each, nothing allocated while empty. There is a group
/// for every place a line may be broken, and most groups have few children, few replacements
/// and no tokens.)
#[derive(Debug, Clone)]
struct NewlineGroup {
  start: i32,
  length: i32,
  base_indent: i32,
  extra_indent: i32,
  children: ThinVec<NewlineGroup>,
  replacements: ThinVec<Replacement>,
  tokens: ThinVec<TextToken>,
}

/// The shift of every original position of a text being reformatted (see
/// `TextBuffer::reformat_group`): the positions with the same shift as runs, one entry per change
/// of the shift (where line breaks and indents are inserted) instead of one per character.
#[derive(Default)]
struct ShiftMap {
  /// the first position and the shift of every run, ascending
  runs: Vec<(usize, i32)>,
  /// the number of positions
  len: usize,
}

impl ShiftMap {
  fn len(&self) -> usize {
    self.len
  }

  /// Adds the next position.
  fn push(&mut self, shift: i32) {
    if self.runs.last().map(|r| r.1) != Some(shift) {
      self.runs.push((self.len, shift));
    }
    self.len += 1;
  }

  /// The shift of a position.
  fn get(&self, pos: usize) -> Option<i32> {
    if pos >= self.len {
      return None;
    }
    let after = self.runs.partition_point(|r| r.0 <= pos);
    self.runs.get(after.checked_sub(1)?).map(|r| r.1)
  }

  /// The shift of the last position.
  fn last(&self) -> Option<i32> {
    if self.len == 0 {
      return None;
    }
    self.runs.last().map(|r| r.1)
  }

  /// Changes the shift of the last position.
  fn set_last(&mut self, shift: i32) {
    if self.len == 0 || self.last() == Some(shift) {
      return;
    }
    let last_pos = self.len - 1;
    let alone = self.runs.last().is_some_and(|r| r.0 == last_pos);
    if alone {
      self.runs.pop();
      if self.runs.last().map(|r| r.1) == Some(shift) {
        // the run before has the shift
        return;
      }
    }
    self.runs.push((last_pos, shift));
  }
}

impl NewlineGroup {
  fn new(start: i32, base_indent: i32, extra_indent: i32) -> Self {
    NewlineGroup {
      start,
      length: 0,
      base_indent,
      extra_indent,
      children: ThinVec::new(),
      replacements: ThinVec::new(),
      tokens: ThinVec::new(),
    }
  }

  fn shift(&mut self, amount: i32) {
    self.start += amount;
    for r in &mut self.replacements {
      r.start += amount;
    }
    for t in &mut self.tokens {
      t.shift(amount);
    }
    for c in &mut self.children {
      c.shift(amount);
    }
  }

  fn truncate(&mut self, string_length: i32) {
    if self.start + self.length > string_length {
      self.length = string_length - self.start;
    }
    self.children.retain(|c| c.start <= string_length);
    for c in &mut self.children {
      c.truncate(string_length);
    }
    self.replacements.retain(|r| r.start <= string_length);
    self.tokens.retain(|t| t.start <= string_length);
  }

  fn flatten_tokens(&self) -> Vec<TextToken> {
    let mut result = self.tokens.to_vec();
    for c in &self.children {
      result.extend(c.flatten_tokens());
    }
    result.sort_by_key(|t| t.start);
    result
  }
}

#[derive(Debug, Clone)]
pub struct TextBuffer {
  line_separator: Arc<[u16]>,
  indent: Arc<[u16]>,
  preferred_line_length: i32,
  root_group: NewlineGroup,
  /// Path of child indices from the root group to the current group.
  current_path: Vec<usize>,
  has_reformatted: bool,
  text: Vec<u16>,
  /// bytecode offset -> offset in text (Java `LinkedHashMap`); only recorded if the settings say
  /// so (`record_mapping`).
  bytecode_offset_mapping: IndexMap<BytecodeMappingKey, i32>,
  record_mapping: bool,
  /// Whether the text tokens are recorded (see [`TextSettings::text_tokens`]).
  record_tokens: bool,
  /// Without the mapping: whether it would hold offsets of no class (an error of `getTracers`).
  unassigned_mapping: bool,
  line_mapping: Option<HashMap<i32, BTreeSet<i32>>>,
}

impl Default for TextBuffer {
  fn default() -> Self {
    Self::new()
  }
}

/// Appends `items` to `list`; an empty list takes the vector itself (no new buffer, no copy).
fn append_moved<T>(list: &mut ThinVec<T>, items: ThinVec<T>) {
  if list.is_empty() {
    *list = items;
  } else {
    list.extend(items);
  }
}

/// UTF-16 text read by position: the text of a buffer, or the gap buffer [`TextBuffer::reformat`]
/// edits.
trait Units {
  fn unit_count(&self) -> usize;
  /// The first position at or after `from` where the (non-empty) `needle` occurs.
  fn find(&self, needle: &[u16], from: usize) -> Option<usize>;
  /// The last position at or before `from` where the (non-empty) `needle` occurs.
  fn rfind(&self, needle: &[u16], from: usize) -> Option<usize>;
}

impl Units for [u16] {
  fn unit_count(&self) -> usize {
    self.len()
  }

  fn find(&self, needle: &[u16], from: usize) -> Option<usize> {
    gap_text::find_units(self, needle, from)
  }

  fn rfind(&self, needle: &[u16], from: usize) -> Option<usize> {
    gap_text::rfind_units(self, needle, from)
  }
}

impl Units for GapText {
  fn unit_count(&self) -> usize {
    self.len()
  }

  fn find(&self, needle: &[u16], from: usize) -> Option<usize> {
    GapText::find(self, needle, from)
  }

  fn rfind(&self, needle: &[u16], from: usize) -> Option<usize> {
    GapText::rfind(self, needle, from)
  }
}

fn index_of<T: Units + ?Sized>(hay: &T, needle: &[u16], from: i64) -> i64 {
  let from = from.max(0) as usize;
  let len = hay.unit_count();
  if needle.is_empty() {
    return if from <= len { from as i64 } else { len as i64 };
  }
  hay.find(needle, from).map_or(-1, |p| p as i64)
}

fn last_index_of<T: Units + ?Sized>(hay: &T, needle: &[u16], from: i64) -> i64 {
  if from < 0 {
    return -1;
  }
  let len = hay.unit_count();
  if len < needle.len() {
    return -1;
  }
  if needle.is_empty() {
    return (from as usize).min(len) as i64;
  }
  hay.rfind(needle, from as usize).map_or(-1, |p| p as i64)
}

impl TextBuffer {
  pub fn new() -> Self {
    Self::with_buffer_settings(buffer_settings())
  }

  pub fn with_settings(settings: &TextSettings) -> Self {
    Self::with_buffer_settings(BufferSettings::of(settings))
  }

  fn with_buffer_settings(settings: BufferSettings) -> Self {
    TextBuffer {
      line_separator: settings.line_separator,
      indent: settings.indent,
      preferred_line_length: settings.preferred_line_length,
      root_group: NewlineGroup::new(0, 0, 0),
      current_path: Vec::new(),
      has_reformatted: false,
      text: Vec::new(),
      bytecode_offset_mapping: IndexMap::default(),
      record_mapping: settings.bytecode_mapping,
      record_tokens: settings.text_tokens,
      unassigned_mapping: false,
      line_mapping: None,
    }
  }

  pub fn with_capacity(size: usize) -> Self {
    let mut b = Self::new();
    b.text.reserve(size);
    b
  }

  pub fn from_text(text: &str) -> Self {
    let mut b = Self::new();
    b.append(text);
    b
  }

  pub fn line_separator(&self) -> String {
    crate::util::java_chars::string_from_units(&self.line_separator)
  }

  /// Runs `f` on the current newline group (the group at `current_path`).
  fn with_current_group<R>(&mut self, f: impl FnOnce(&mut NewlineGroup) -> R) -> R {
    fn apply_at<R>(g: &mut NewlineGroup, path: &[usize], f: impl FnOnce(&mut NewlineGroup) -> R) -> R {
      if let Some((first, rest)) = path.split_first() {
        if let Some(c) = g.children.get_mut(*first) {
          return apply_at(c, rest, f);
        }
      }
      f(g)
    }
    apply_at(&mut self.root_group, &self.current_path, f)
  }

  pub fn append(&mut self, s: &str) -> &mut Self {
    // room for all of it at once (a UTF-8 byte gives at most one UTF-16 unit): without it a new
    // buffer grows from 4 units step by step
    self.text.reserve(s.len());
    self.text.extend(s.java_units());
    self
  }

  pub fn append_string(&mut self, s: String) -> &mut Self {
    self.append(&s)
  }

  pub fn append_char(&mut self, c: char) -> &mut Self {
    match crate::util::java_chars::lone_surrogate_unit(c) {
      Some(unit) => self.text.push(unit),
      None => {
        let mut buf = [0u16; 2];
        self.text.extend_from_slice(c.encode_utf16(&mut buf));
      }
    }
    self
  }

  pub fn append_units(&mut self, units: &[u16]) -> &mut Self {
    self.text.extend_from_slice(units);
    self
  }

  pub fn append_int(&mut self, i: i32) -> &mut Self {
    self.append(&i.to_string())
  }

  pub fn append_line_separator(&mut self) -> &mut Self {
    self.text.extend_from_slice(&self.line_separator);
    self
  }

  pub fn append_indent(&mut self, length: i32) -> &mut Self {
    for _ in 0..length.max(0) {
      self.text.extend_from_slice(&self.indent);
    }
    self
  }

  /// Adds class tokens for all components of a (possibly nested) class name and appends the text.
  pub fn append_all_classes(&mut self, text: &str, qualified_name: &str) -> &mut Self {
    let len = self.length();
    self.add_all_class_tokens(len, text, qualified_name);
    self.append(text)
  }

  pub fn add_all_class_tokens(&mut self, index: i32, text: &str, qualified_name: &str) -> &mut Self {
    if !self.record_tokens {
      return self;
    }
    let mut index = index;
    let mut text: Vec<u16> = text.java_units().collect();
    if let Some(p) = text.iter().position(|&c| c == b'<' as u16) {
      text.truncate(p);
    }
    let qn: Vec<u16> = qualified_name.java_units().collect();
    let dot = b'.' as u16;
    let dollar = b'$' as u16;

    let mut pos: usize = 0;
    loop {
      let text_has_dot = text.contains(&dot);
      let rest_has_dollar = qn.get(pos..).map(|r| r.contains(&dollar)).unwrap_or(false);
      if !(text_has_dot && rest_has_dollar) {
        break;
      }
      let length = text.iter().position(|&c| c == dot).unwrap_or(0);
      let dollar_pos = match qn.get(pos..).and_then(|r| r.iter().position(|&c| c == dollar)) {
        Some(p) => p + pos,
        None => break,
      };
      let name = crate::util::java_chars::string_from_units(qn.get(..dollar_pos).unwrap_or(&[]));
      self.add_class_token(index, length as i32, &name);
      pos = dollar_pos + 1;
      text = text.get(length + 1..).map(|r| r.to_vec()).unwrap_or_default();
      index += length as i32 + 1;
    }

    let blank = text.iter().all(|&c| {
      char::from_u32(c as u32).map(|ch| ch.is_whitespace()).unwrap_or(false)
    });
    if !blank {
      self.add_class_token(index, text.len() as i32, qualified_name);
    }
    self
  }

  pub fn add_class_token(&mut self, index: i32, length: i32, name: &str) -> &mut Self {
    if !self.record_tokens {
      return self;
    }
    self.add_token(TextToken {
      start: index,
      length,
      declaration: false,
      kind: TokenKind::Class { qualified_name: shared_str(name) },
    });
    self
  }

  pub fn append_class(&mut self, value: &str, declaration: bool, qualified_name: &str) -> &mut Self {
    if !self.record_tokens {
      return self.append(value);
    }
    let start = self.length();
    let length = crate::util::java_chars::utf16_len(value) as i32;
    self.add_token(TextToken {
      start,
      length,
      declaration,
      kind: TokenKind::Class { qualified_name: shared_str(qualified_name) },
    });
    self.append(value)
  }

  pub fn append_field(&mut self, value: &str, declaration: bool, class_name: &str, name: &str, descriptor: &str) -> &mut Self {
    if !self.record_tokens {
      return self.append(value);
    }
    let start = self.length();
    let length = crate::util::java_chars::utf16_len(value) as i32;
    self.add_token(TextToken {
      start,
      length,
      declaration,
      kind: TokenKind::Field { class_name: shared_str(class_name), name: shared_str(name), descriptor: shared_str(descriptor) },
    });
    self.append(value)
  }

  pub fn append_method(&mut self, value: &str, declaration: bool, class_name: &str, name: &str, descriptor: &str) -> &mut Self {
    if !self.record_tokens {
      return self.append(value);
    }
    let start = self.length();
    let length = crate::util::java_chars::utf16_len(value) as i32;
    self.add_token(TextToken {
      start,
      length,
      declaration,
      kind: TokenKind::Method { class_name: shared_str(class_name), name: shared_str(name), descriptor: shared_str(descriptor) },
    });
    self.append(value)
  }

  pub fn append_variable(
    &mut self,
    value: &str,
    declaration: bool,
    parameter: bool,
    class_name: &str,
    method_name: &str,
    method_descriptor: &str,
    index: i32,
    name: &str,
  ) -> &mut Self {
    if !self.record_tokens {
      return self.append(value);
    }
    let start = self.length();
    let length = crate::util::java_chars::utf16_len(value) as i32;
    self.add_token(TextToken {
      start,
      length,
      declaration,
      kind: TokenKind::Variable {
        parameter,
        class_name: shared_str(class_name),
        method_name: shared_str(method_name),
        method_descriptor: shared_str(method_descriptor),
        index,
        name: shared_str(name),
      },
    });
    self.append(value)
  }

  fn add_token(&mut self, token: TextToken) {
    self.with_current_group(|g| g.tokens.push(token));
  }

  /// Pushes a newline group. See the Java documentation of `TextBuffer.pushNewlineGroup`.
  pub fn push_newline_group(&mut self, base_indent: i32, extra_indent: i32) -> &mut Self {
    let start = self.text.len() as i32;
    let group = NewlineGroup::new(start, base_indent, extra_indent);
    let idx = self.with_current_group(|cur| {
      cur.children.push(group);
      cur.children.len() - 1
    });
    self.current_path.push(idx);
    self
  }

  pub fn append_possible_newline(&mut self) -> &mut Self {
    self.append_possible_newline_alt("", false)
  }

  pub fn append_possible_newline_str(&mut self, alternative: &str) -> &mut Self {
    self.append_possible_newline_alt(alternative, false)
  }

  pub fn append_possible_newline_alt(&mut self, alternative: &str, dedent: bool) -> &mut Self {
    let start = self.text.len() as i32;
    let length = crate::util::java_chars::utf16_len(alternative) as i32;
    self.with_current_group(|g| g.replacements.push(Replacement { start, length, dedent }));
    self.append(alternative)
  }

  pub fn pop_newline_group(&mut self) -> Result<&mut Self> {
    if self.current_path.is_empty() {
      return Err(DecompError::illegal_state("Cannot pop root group"));
    }
    let len = self.text.len() as i32;
    self.with_current_group(|cur| cur.length = len - cur.start);
    self.current_path.pop();
    Ok(self)
  }

  pub fn prepend(&mut self, s: &str) -> &mut Self {
    let units: Vec<u16> = s.java_units().collect();
    let n = units.len() as i32;
    self.text.splice(0..0, units);
    self.shift_mapping(n);
    self
  }

  pub fn enclose(&mut self, left: &str, right: &str) -> &mut Self {
    self.prepend(left);
    self.append(right);
    self
  }

  pub fn enclose_with_parens(&mut self) -> &mut Self {
    self.enclose("(", ")")
  }

  pub fn contains_only_whitespaces(&self) -> bool {
    self.text.iter().all(|&c| c == b' ' as u16)
  }

  pub fn add_bytecode_mapping(&mut self, bytecode_offset: i32) {
    if !self.record_mapping {
      self.unassigned_mapping = true;
      return;
    }
    let len = self.text.len() as i32;
    self.bytecode_offset_mapping.entry(BytecodeMappingKey { bytecode_offset, class: None, method: None }).or_insert(len);
  }

  pub fn add_start_bytecode_mapping(&mut self, bytecode_offset: i32) {
    if !self.record_mapping {
      self.unassigned_mapping = true;
      return;
    }
    self.bytecode_offset_mapping.entry(BytecodeMappingKey { bytecode_offset, class: None, method: None }).or_insert(0);
  }

  pub fn add_bytecode_mapping_set(&mut self, offsets: Option<&crate::util::OffsetSet>) {
    if let Some(set) = offsets {
      for &i in set {
        self.add_bytecode_mapping(i);
      }
    }
  }

  pub fn add_start_bytecode_mapping_set(&mut self, offsets: Option<&crate::util::OffsetSet>) {
    if let Some(set) = offsets {
      for &i in set {
        self.add_start_bytecode_mapping(i);
      }
    }
  }

  pub fn clear_unassigned_bytecode_mapping_data(&mut self) {
    self.bytecode_offset_mapping.retain(|k, _| k.class.is_some());
    self.unassigned_mapping = false;
  }

  /// Builds the bytecode tracers for all (class, method) pairs, in insertion order.
  pub fn get_tracers(&self) -> Result<Vec<((String, String), BytecodeMappingTracer)>> {
    if self.unassigned_mapping {
      return Err(DecompError::illegal_state("getTracers called when not all bytecode offsets have a valid class and method"));
    }
    if self.bytecode_offset_mapping.is_empty() {
      return Ok(Vec::new());
    }
    let mut newline_offsets: Vec<i64> = Vec::new();
    let mut i = index_of(self.text.as_slice(), &self.line_separator, 0);
    while i != -1 {
      newline_offsets.push(i);
      i = index_of(self.text.as_slice(), &self.line_separator, i + 1);
    }

    let mut order: Vec<(String, String)> = Vec::new();
    let mut tracers: HashMap<(String, String), BytecodeMappingTracer> = HashMap::new();
    for (key, text_offset) in &self.bytecode_offset_mapping {
      let (class, method) = match (&key.class, &key.method) {
        (Some(c), Some(m)) => (c.to_string(), m.to_string()),
        (Some(c), None) => (c.to_string(), String::new()),
        _ => {
          return Err(DecompError::illegal_state(
            "getTracers called when not all bytecode offsets have a valid class and method",
          ))
        }
      };
      let pair = (class, method);
      if !tracers.contains_key(&pair) {
        order.push(pair.clone());
        tracers.insert(pair.clone(), BytecodeMappingTracer::new());
      }
      let line_no = match newline_offsets.binary_search(&(*text_offset as i64)) {
        Ok(p) => p,
        Err(p) => p,
      };
      if let Some(tracer) = tracers.get_mut(&pair) {
        tracer.set_current_source_line(line_no as i32);
        tracer.add_mapping(key.bytecode_offset);
      }
    }
    let mut result = Vec::new();
    for pair in order {
      if let Some(t) = tracers.remove(&pair) {
        result.push((pair, t));
      }
    }
    Ok(result)
  }

  fn starts_with_sep_at(&self, text: &GapText, pos: i64) -> bool {
    pos >= 0 && text.matches_at(pos as usize, &self.line_separator)
  }

  /// Inserts `units` `count` times at `pos` (clamped to the text).
  fn insert_units(text: &mut GapText, pos: i64, units: &[u16], count: i64) {
    if count > 0 {
      text.insert_repeated(pos.max(0) as usize, units, count as usize);
    }
  }

  /// Replaces the units from `start` to `end` (clamped to the text) by `units`.
  fn replace_units(text: &mut GapText, start: i64, end: i64, units: &[u16]) {
    let s = (start.max(0) as usize).min(text.len());
    text.remove(s, end.max(0) as usize);
    text.insert_repeated(s, units, 1);
  }

  /// Recursive reformatting of groups (see the Java implementation for a description).
  /// `offset_mapping` holds the shift of every original position up to the current one.
  /// `text` is the text being edited (the cursor moves from its start to its end: a gap buffer).
  fn reformat_group(&self, text: &mut GapText, group: &mut NewlineGroup, offset_mapping: &mut ShiftMap, extra_indent_in: i64) {
    let sep_len = self.line_separator.len() as i64;
    let indent_len = self.indent.len() as i64;
    let mut extra_indent = extra_indent_in;

    let mut offset = offset_mapping.get(group.start.max(0) as usize).map(i64::from).unwrap_or(0);
    let actual_start = group.start as i64 + offset;
    let group_len = group.length as i64;
    // Find the last newline before the start of this group, so we know how long the line already is
    let last_newline = last_index_of(&*text, &self.line_separator, actual_start);
    let mut next_newline = index_of(&*text, &self.line_separator, actual_start);
    // Find the end of the first line of this group, if the group were to not be reformatted
    let first_part_end = if next_newline == -1 {
      actual_start + group_len
    } else {
      next_newline.min(actual_start + group_len)
    };
    // Go through all lines in the group, and find the longest one (without reformatting)
    let mut group_end_without_newlines = if last_newline == -1 { first_part_end } else { first_part_end - last_newline };
    while next_newline != -1 && next_newline <= actual_start + group_len {
      let line_start = next_newline;
      next_newline = index_of(&*text, &self.line_separator, next_newline + 1);
      let mut line_end = next_newline;
      if line_end == -1 || line_end > actual_start + group_len {
        line_end = actual_start + group_len;
      }
      let line_length = extra_indent + line_end - line_start - sep_len;
      if line_length > group_end_without_newlines {
        group_end_without_newlines = line_length;
      }
    }
    // If the longest line is longer than the preferred line length, then reformat the group
    let add_new_lines = group_end_without_newlines > self.preferred_line_length as i64;

    let original_extra_indent = extra_indent;
    if add_new_lines && !group.replacements.is_empty() {
      extra_indent += group.extra_indent as i64;
    }

    let mut children_index = 0usize;
    let mut replacement_index = 0usize;
    let mut pos = group.start as i64;
    let indent = self.indent.clone();
    let sep = self.line_separator.clone();
    while pos <= group.start as i64 + group_len {
      if pos != group.start as i64 {
        offset_mapping.push(offset as i32);
      }

      // add extra indent after newlines
      if pos + offset + sep_len < text.len() as i64 && self.starts_with_sep_at(text, pos + offset) {
        // not for blank lines
        let next_is_sep = pos + offset + sep_len * 2 < text.len() as i64 && self.starts_with_sep_at(text, pos + offset + sep_len);
        if !next_is_sep {
          Self::insert_units(text, pos + offset + sep_len, &indent, extra_indent);
          offset += indent_len * extra_indent;
        }
      }

      // do multiple passes in an inner loop, as there could be arbitrarily many with the same offset
      // or replacements with offsets equal to the end position of a child group
      let mut another_pass = true;
      while another_pass {
        another_pass = false;

        // replace replaceables with newlines
        if add_new_lines && replacement_index < group.replacements.len() {
          let (r_start, r_len, r_dedent) = match group.replacements.get(replacement_index) {
            Some(r) => (r.start as i64, r.length as i64, r.dedent),
            None => (-1, 0, false),
          };
          if pos == r_start {
            Self::replace_units(text, pos + offset, pos + offset + r_len, &sep);
            if r_dedent {
              extra_indent = original_extra_indent;
            }
            let count = group.base_indent as i64 + extra_indent;
            Self::insert_units(text, pos + offset + sep_len, &indent, count);
            offset += indent_len * count + sep_len - r_len;
            replacement_index += 1;
            another_pass = true;
          }
        }
        // offset may have changed, update the offset mapping here because the child groups rely on the value being
        // correct in the list
        offset_mapping.set_last(offset as i32);

        // recursively iterate through child groups
        if children_index < group.children.len() {
          let child_start = group.children.get(children_index).map(|c| c.start as i64).unwrap_or(-1);
          if child_start == pos {
            let mut child = match group.children.get_mut(children_index) {
              Some(slot) => std::mem::replace(slot, NewlineGroup::new(0, 0, 0)),
              None => break,
            };
            self.reformat_group(text, &mut child, offset_mapping, extra_indent);
            offset = offset_mapping.last().map(i64::from).unwrap_or(offset);
            pos += child.length as i64;
            if let Some(slot) = group.children.get_mut(children_index) {
              *slot = child;
            }
            children_index += 1;
            another_pass = true;
          }
        }
      }
      pos += 1;
    }

    // update the offset value here because it might have changed when adding indents after existing newlines
    // the parent relies on the value being correct in the list
    offset_mapping.set_last(offset as i32);

    for token in &mut group.tokens {
      if (token.start as i64) < offset_mapping.len() as i64 && token.start >= 0 {
        if let Some(sh) = offset_mapping.get(token.start as usize) {
          token.shift(sh);
        }
      }
    }
  }

  pub fn reformat(&mut self) -> Result<()> {
    if !self.current_path.is_empty() {
      return Err(DecompError::illegal_state("Cannot reformat while in a group"));
    }
    if self.has_reformatted {
      return Err(DecompError::illegal_state("Cannot reformat twice"));
    }
    self.has_reformatted = true;

    self.root_group.length = self.text.len() as i32;

    let mut offset_mapping = ShiftMap::default();
    offset_mapping.push(0);
    let mut root = std::mem::replace(&mut self.root_group, NewlineGroup::new(0, 0, 0));
    // the text is edited in a gap buffer (the insertions follow a cursor from the start to the end)
    let mut text = GapText::new(std::mem::take(&mut self.text));
    self.reformat_group(&mut text, &mut root, &mut offset_mapping, 0);
    self.text = text.into_vec();
    self.root_group = root;

    for value in self.bytecode_offset_mapping.values_mut() {
      let shift = offset_mapping.get((*value).max(0) as usize).unwrap_or(0);
      *value += shift;
    }
    Ok(())
  }

  pub fn content_equals(&self, s: &str) -> bool {
    self.text.iter().copied().eq(s.java_units())
  }

  /// `convertToStringAndAllowDataDiscard`
  pub fn convert_to_string(&self) -> String {
    if self.line_mapping.is_some() {
      return self.add_original_line_numbers();
    }
    crate::util::java_chars::string_from_units(&self.text)
  }

  fn add_original_line_numbers(&self) -> String {
    let mut sb: Vec<u16> = Vec::with_capacity(self.text.len() + 64);
    let sep = &self.line_separator;
    let mut line_start: i64 = 0;
    let mut count = 0;
    let empty = HashMap::new();
    let mapping = self.line_mapping.as_ref().unwrap_or(&empty);
    loop {
      let line_end = index_of(self.text.as_slice(), sep, line_start);
      if line_end <= 0 {
        break;
      }
      count += 1;
      if let Some(part) = self.text.get(line_start as usize..line_end as usize) {
        sb.extend_from_slice(part);
      }
      if let Some(integers) = mapping.get(&count) {
        sb.extend("//".java_units());
        for integer in integers {
          sb.push(b' ' as u16);
          sb.extend(integer.to_string().java_units());
        }
      }
      sb.extend_from_slice(sep);
      line_start = line_end + sep.len() as i64;
    }
    if (line_start as usize) < self.text.len() {
      if let Some(part) = self.text.get(line_start as usize..) {
        sb.extend_from_slice(part);
      }
    }
    crate::util::java_chars::string_from_units(&sb)
  }

  pub fn length(&self) -> i32 {
    self.text.len() as i32
  }

  pub fn is_empty(&self) -> bool {
    self.text.is_empty()
  }

  pub fn set_start(&mut self, position: i32) {
    let p = (position.max(0) as usize).min(self.text.len());
    self.text.drain(0..p);
    self.shift_mapping(-(p as i32));
  }

  pub fn set_length(&mut self, position: i32) {
    let p = position.max(0) as usize;
    self.text.resize(p, 0);
    self.root_group.truncate(position);
    // drop path components that no longer exist
    let mut valid = 0;
    {
      let mut g = &self.root_group;
      for &idx in &self.current_path {
        match g.children.get(idx) {
          Some(c) => {
            g = c;
            valid += 1;
          }
          None => break,
        }
      }
    }
    self.current_path.truncate(valid);
  }

  /// Appends another buffer, attributing its unassigned bytecode mappings to the given class/method.
  /// The buffer is consumed: its tokens and groups are moved, not copied.
  pub fn append_buffer_with(&mut self, buffer: TextBuffer, class_name: Option<&str>, method_key: Option<&str>) -> Result<&mut Self> {
    if !buffer.current_path.is_empty() {
      return Err(DecompError::illegal_argument("Can't append buffer with non-root group"));
    }
    let base = self.text.len() as i32;
    let TextBuffer { root_group: mut other_root, bytecode_offset_mapping, text, unassigned_mapping, .. } = buffer;
    // the offsets of no class get the class and method given (if any)
    if unassigned_mapping && class_name.is_none() {
      self.unassigned_mapping = true;
    }
    if !bytecode_offset_mapping.is_empty() {
      // one shared copy of the names for all mappings (Java shares the `String`s)
      let class_name = class_name.map(shared_str);
      let method_key = method_key.map(shared_str);
      for (key, value) in bytecode_offset_mapping {
        let key = if key.class.is_none() {
          BytecodeMappingKey { bytecode_offset: key.bytecode_offset, class: class_name.clone(), method: method_key.clone() }
        } else {
          key
        };
        self.bytecode_offset_mapping.entry(key).or_insert(value + base);
      }
    }
    other_root.shift(base);
    self.with_current_group(|cur| {
      append_moved(&mut cur.replacements, other_root.replacements);
      append_moved(&mut cur.tokens, other_root.tokens);
      append_moved(&mut cur.children, other_root.children);
    });
    if self.text.is_empty() {
      self.text = text;
    } else {
      self.text.extend_from_slice(&text);
    }
    Ok(self)
  }

  /// Appends another buffer (consumed, see [`TextBuffer::append_buffer_with`]).
  pub fn append_buffer(&mut self, buffer: TextBuffer) -> Result<&mut Self> {
    self.append_buffer_with(buffer, None, None)
  }

  /// Appends a copy of another buffer that stays in use.
  pub fn append_buffer_ref(&mut self, buffer: &TextBuffer) -> Result<&mut Self> {
    if !buffer.current_path.is_empty() {
      return Err(DecompError::illegal_argument("Can't append buffer with non-root group"));
    }
    let base = self.text.len() as i32;
    self.unassigned_mapping |= buffer.unassigned_mapping;
    for (key, value) in &buffer.bytecode_offset_mapping {
      self.bytecode_offset_mapping.entry(key.clone()).or_insert(value + base);
    }
    let mut other_root = buffer.root_group.clone();
    other_root.shift(base);
    self.with_current_group(|cur| {
      append_moved(&mut cur.replacements, other_root.replacements);
      append_moved(&mut cur.tokens, other_root.tokens);
      append_moved(&mut cur.children, other_root.children);
    });
    self.text.extend_from_slice(&buffer.text);
    Ok(self)
  }

  fn shift_mapping(&mut self, shift_offset: i32) {
    for value in self.bytecode_offset_mapping.values_mut() {
      *value += shift_offset;
    }
    self.root_group.shift(shift_offset);
  }

  pub fn count_lines(&self) -> i32 {
    self.count_lines_from(0)
  }

  pub fn count_lines_from(&self, from: i32) -> i32 {
    self.count_units(&self.line_separator, from)
  }

  pub fn count(&self, substring: &str, from: i32) -> i32 {
    let units: Vec<u16> = substring.java_units().collect();
    self.count_units(&units, from)
  }

  fn count_units(&self, units: &[u16], from: i32) -> i32 {
    let mut count = 0;
    let length = units.len() as i64;
    let mut p = from as i64;
    loop {
      p = index_of(self.text.as_slice(), units, p);
      if p <= 0 {
        break;
      }
      count += 1;
      p += length;
    }
    count
  }

  pub fn dump_original_line_numbers(&mut self, line_mapping: &[i32]) {
    if !line_mapping.is_empty() {
      let mut map: HashMap<i32, BTreeSet<i32>> = HashMap::new();
      let mut i = 0;
      while i + 1 < line_mapping.len() {
        let key = line_mapping.get(i + 1).copied().unwrap_or(0);
        let val = line_mapping.get(i).copied().unwrap_or(0);
        map.entry(key).or_default().insert(val);
        i += 2;
      }
      self.line_mapping = Some(map);
    }
  }

  pub fn get_tokens(&self) -> Vec<TextToken> {
    self.root_group.flatten_tokens()
  }

  pub fn visit_tokens(&self, visitor: &mut dyn TextTokenVisitor) {
    let content = crate::util::java_chars::string_from_units(&self.text);
    visitor.start(&content);
    for token in self.get_tokens() {
      token.visit(visitor);
    }
    visitor.end();
  }

  /// Character (UTF-16 unit) at the given index, if any.
  pub fn char_at(&self, index: usize) -> Option<u16> {
    self.text.get(index).copied()
  }

  /// Raw UTF-16 content.
  pub fn units(&self) -> &[u16] {
    &self.text
  }

  /// Whether the buffer text ends with the given string.
  pub fn ends_with(&self, s: &str) -> bool {
    let units: Vec<u16> = s.java_units().collect();
    self.text.ends_with(&units)
  }

  /// Whether the buffer text starts with the given string.
  pub fn starts_with(&self, s: &str) -> bool {
    let units: Vec<u16> = s.java_units().collect();
    self.text.starts_with(&units)
  }

  /// Index of a substring (UTF-16 based), -1 if absent.
  pub fn index_of(&self, s: &str, from: i32) -> i32 {
    let units: Vec<u16> = s.java_units().collect();
    index_of(self.text.as_slice(), &units, from as i64) as i32
  }

  /// Sorted bytecode mapping entries (for debugging/tests).
  pub fn mapping_snapshot(&self) -> BTreeMap<i32, i32> {
    self.bytecode_offset_mapping.iter().map(|(k, v)| (k.bytecode_offset, *v)).collect()
  }
}
