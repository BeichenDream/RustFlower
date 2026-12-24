//! Port of `BytecodeSourceMapper`.

use std::collections::{BTreeMap, BTreeSet};
use foldhash::HashMap;

use crate::util::IndexMap;

use crate::fernflower::collectors::bytecode_mapping_tracer::BytecodeMappingTracer;
use crate::util::text_buffer::TextBuffer;

#[derive(Debug, Clone, Default)]
pub struct BytecodeSourceMapper {
  offset_total: i32,
  /// class -> method -> bytecode offset -> source line (classes and methods in insertion order)
  mapping: IndexMap<String, IndexMap<String, HashMap<i32, i32>>>,
  /// original line -> decompiled line
  lines_mapping: HashMap<i32, i32>,
  unmapped_lines: BTreeSet<i32>,
}

impl BytecodeSourceMapper {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn add_mapping(&mut self, class_name: &str, method_name: &str, bytecode_offset: i32, source_line: i32) {
    let class_mapping = self.mapping.entry(class_name.to_string()).or_default();
    let method_mapping = class_mapping.entry(method_name.to_string()).or_default();
    // don't overwrite
    method_mapping.entry(bytecode_offset).or_insert(source_line);
  }

  pub fn add_tracer(&mut self, class_name: &str, method_name: &str, tracer: &mut BytecodeMappingTracer) {
    let entries: Vec<(i32, i32)> = tracer.mapping().iter().map(|(k, v)| (*k, *v)).collect();
    for (k, v) in entries {
      self.add_mapping(class_name, method_name, k, v);
    }
    let lines = tracer.get_original_lines_mapping();
    self.lines_mapping.extend(lines);
    self.unmapped_lines.extend(tracer.unmapped_lines().iter().copied());
  }

  pub fn dump_mapping(&self, buffer: &mut TextBuffer, offsets_to_hex: bool) {
    if self.mapping.is_empty() && self.lines_mapping.is_empty() {
      return;
    }

    let line_separator = buffer.line_separator();

    for (class_name, class_mapping) in &self.mapping {
      buffer.append(&format!("class '{}' {{{}", class_name, line_separator));

      let mut is_first_method = true;
      for (method_name, method_mapping) in class_mapping {
        if !is_first_method {
          buffer.append_line_separator();
        }

        buffer.append_indent(1).append(&format!("method '{}' {{{}", method_name, line_separator));

        let mut offsets: Vec<i32> = method_mapping.keys().copied().collect();
        offsets.sort_unstable();

        for offset in offsets {
          let line = method_mapping.get(&offset).copied().unwrap_or(0);
          let str_offset = if offsets_to_hex { crate::util::java_fmt::int_to_hex(offset) } else { line.to_string() };
          buffer
            .append_indent(2)
            .append(&str_offset)
            .append_indent(2)
            .append(&format!("{}{}", line + self.offset_total, line_separator));
        }
        buffer.append_indent(1).append("}").append_line_separator();

        is_first_method = false;
      }

      buffer.append("}").append_line_separator().append_line_separator();
    }

    // lines mapping
    buffer.append("Lines mapping:").append_line_separator();
    let sorted: BTreeMap<i32, i32> = self.lines_mapping.iter().map(|(k, v)| (*k, *v)).collect();
    for (k, v) in &sorted {
      buffer.append_int(*k).append(" <-> ").append_int(v + self.offset_total + 1).append_line_separator();
    }

    if !self.unmapped_lines.is_empty() {
      buffer.append("Not mapped:").append_line_separator();
      for line in &self.unmapped_lines {
        if !self.lines_mapping.contains_key(line) {
          buffer.append_int(*line).append_line_separator();
        }
      }
    }
  }

  pub fn add_total_offset(&mut self, offset_total: i32) {
    self.offset_total += offset_total;
  }

  /// Original to decompiled line mapping, as flat `original, decompiled` pairs (1 based).
  pub fn get_original_lines_mapping(&mut self) -> Vec<i32> {
    let mut entries: Vec<(i32, i32)> = self.lines_mapping.iter().map(|(k, v)| (*k, *v)).collect();
    entries.sort_unstable();
    let mut res = Vec::with_capacity(entries.len() * 2);
    for (k, v) in entries {
      self.unmapped_lines.remove(&k);
      res.push(k);
      res.push(v + self.offset_total + 1);
    }
    res
  }
}
