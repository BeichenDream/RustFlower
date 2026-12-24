//! Port of `BytecodeMappingTracer`.

use std::collections::BTreeSet;
use foldhash::{HashMap, HashMapExt};

use crate::structs::attr::find_line_number;
use crate::util::java_hash::JavaHashMap;

#[derive(Debug, Clone, Default)]
pub struct BytecodeMappingTracer {
  current_source_line: i32,
  /// Raw line number table (`start_pc, line` pairs) of the traced method.
  line_number_table: Option<Vec<i32>>,
  /// bytecode offset -> source line (a `HashMap<Integer, Integer>` in Java: its iteration order decides
  /// which offset wins in `getOriginalLinesMapping`)
  mapping: JavaHashMap<i32, i32>,
  unmapped_lines: BTreeSet<i32>,
}

impl BytecodeMappingTracer {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn with_line(initial_source_line: i32) -> Self {
    BytecodeMappingTracer { current_source_line: initial_source_line, ..Default::default() }
  }

  pub fn increment_current_source_line(&mut self) {
    self.current_source_line += 1;
  }

  pub fn increment_current_source_line_by(&mut self, number_lines: i32) {
    self.current_source_line += number_lines;
  }

  pub fn add_mapping(&mut self, bytecode_offset: i32) {
    if !self.mapping.contains_key(&bytecode_offset) {
      self.mapping.insert(bytecode_offset, self.current_source_line);
    }
  }

  pub fn add_mapping_set(&mut self, offsets: Option<&crate::util::OffsetSet>) {
    if let Some(set) = offsets {
      for &i in set {
        self.add_mapping(i);
      }
    }
  }

  pub fn add_tracer(&mut self, tracer: &BytecodeMappingTracer) {
    for (k, v) in tracer.mapping.iter() {
      if !self.mapping.contains_key(k) {
        self.mapping.insert(*k, *v);
      }
    }
  }

  pub fn mapping(&self) -> &JavaHashMap<i32, i32> {
    &self.mapping
  }

  pub fn current_source_line(&self) -> i32 {
    self.current_source_line
  }

  pub fn set_current_source_line(&mut self, line: i32) {
    self.current_source_line = line;
  }

  pub fn set_line_number_table(&mut self, table: Option<Vec<i32>>) {
    self.line_number_table = table;
  }

  pub fn unmapped_lines(&self) -> &BTreeSet<i32> {
    &self.unmapped_lines
  }

  /// Original line -> decompiled line.
  pub fn get_original_lines_mapping(&mut self) -> HashMap<i32, i32> {
    let table = match &self.line_number_table {
      Some(t) => t.clone(),
      None => return HashMap::new(),
    };
    let mut res: HashMap<i32, i32> = HashMap::new();

    // first match offsets from line number table
    for pair in table.chunks(2) {
      if let [original_offset, original_line] = pair {
        match self.mapping.get(original_offset) {
          Some(new_line) => {
            res.insert(*original_line, *new_line);
          }
          None => {
            self.unmapped_lines.insert(*original_line);
          }
        }
      }
    }

    // now match offsets from decompiler mapping
    for (offset, line) in self.mapping.iter() {
      let original_line = find_line_number(&table, *offset);
      if original_line > -1 && !res.contains_key(&original_line) {
        res.insert(original_line, *line);
        self.unmapped_lines.remove(&original_line);
      }
    }
    res
  }
}
