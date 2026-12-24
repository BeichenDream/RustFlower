//! Text tokens describing which ranges of the output refer to which program element.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;

use crate::util::java_chars::JavaUnits;

/// Number of recently used strings [`shared_str`] keeps.
const RECENT_STRINGS: usize = 32;

thread_local! {
  static RECENT: RefCell<VecDeque<Arc<str>>> = const { RefCell::new(VecDeque::new()) };
}

/// A shared copy of `s`. Java tokens and bytecode mappings reference the same `String` objects
/// (class names, method descriptors); without sharing, every token of a method with a long
/// descriptor would copy it. Consecutive tokens mostly name the same few strings, so a small cache
/// of the recently used ones finds almost all of them.
pub fn shared_str(s: &str) -> Arc<str> {
  RECENT.with(|cell| {
    let mut recent = match cell.try_borrow_mut() {
      Ok(r) => r,
      Err(_) => return Arc::from(s),
    };
    if let Some(pos) = recent.iter().position(|r| r.len() == s.len() && **r == *s) {
      let hit = recent.remove(pos).unwrap_or_else(|| Arc::from(s));
      recent.push_front(hit.clone());
      return hit;
    }
    let fresh: Arc<str> = Arc::from(s);
    if recent.len() >= RECENT_STRINGS {
      recent.pop_back();
    }
    recent.push_front(fresh.clone());
    fresh
  })
}

/// Range inside the produced text (UTF-16 code unit based, like the Java implementation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextRange {
  pub start: i32,
  pub length: i32,
}

impl TextRange {
  pub fn end(&self) -> i32 {
    self.start + self.length
  }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
  Class { qualified_name: Arc<str> },
  Field { class_name: Arc<str>, name: Arc<str>, descriptor: Arc<str> },
  Method { class_name: Arc<str>, name: Arc<str>, descriptor: Arc<str> },
  Variable {
    parameter: bool,
    class_name: Arc<str>,
    method_name: Arc<str>,
    method_descriptor: Arc<str>,
    index: i32,
    name: Arc<str>,
  },
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextToken {
  pub start: i32,
  pub length: i32,
  pub declaration: bool,
  pub kind: TokenKind,
}

impl TextToken {
  pub fn shift(&mut self, amount: i32) {
    self.start += amount;
  }

  pub fn range(&self) -> TextRange {
    TextRange { start: self.start, length: self.length }
  }

  pub fn visit(&self, visitor: &mut dyn TextTokenVisitor) {
    let range = self.range();
    match &self.kind {
      TokenKind::Class { qualified_name } => visitor.visit_class(range, self.declaration, qualified_name),
      TokenKind::Field { class_name, name, descriptor } => {
        visitor.visit_field(range, self.declaration, class_name, name, descriptor)
      }
      TokenKind::Method { class_name, name, descriptor } => {
        visitor.visit_method(range, self.declaration, class_name, name, descriptor)
      }
      TokenKind::Variable { parameter, class_name, method_name, method_descriptor, index, name } => {
        if *parameter {
          visitor.visit_parameter(range, self.declaration, class_name, method_name, method_descriptor, *index, name)
        } else {
          visitor.visit_local(range, self.declaration, class_name, method_name, method_descriptor, *index, name)
        }
      }
    }
  }
}

/// Receives the tokens of a finished class text.
pub trait TextTokenVisitor {
  fn start(&mut self, _content: &str) {}
  fn visit_class(&mut self, _range: TextRange, _declaration: bool, _name: &str) {}
  fn visit_field(&mut self, _range: TextRange, _declaration: bool, _class_name: &str, _name: &str, _descriptor: &str) {}
  fn visit_method(&mut self, _range: TextRange, _declaration: bool, _class_name: &str, _name: &str, _descriptor: &str) {}
  fn visit_parameter(
    &mut self,
    _range: TextRange,
    _declaration: bool,
    _class_name: &str,
    _method_name: &str,
    _method_descriptor: &str,
    _index: i32,
    _name: &str,
  ) {
  }
  fn visit_local(
    &mut self,
    _range: TextRange,
    _declaration: bool,
    _class_name: &str,
    _method_name: &str,
    _method_descriptor: &str,
    _index: i32,
    _name: &str,
  ) {
  }
  fn end(&mut self) {}
}

/// Visitor that ignores everything.
pub struct EmptyTokenVisitor;

impl TextTokenVisitor for EmptyTokenVisitor {}

/// Port of `TextTokenDumpVisitor`: renders all tokens as a comment appended to the class text.
pub struct TextTokenDumpVisitor {
  /// Snapshot of the class text, used to compute line/column positions.
  content: Vec<u16>,
  line_separator: String,
  pub text: String,
}

impl TextTokenDumpVisitor {
  pub fn new(line_separator: &str) -> Self {
    TextTokenDumpVisitor { content: Vec::new(), line_separator: line_separator.to_string(), text: String::new() }
  }

  fn pos(&self, index: i32) -> String {
    let index = index.max(0) as usize;
    let before: Vec<u16> = self.content.iter().take(index).copied().collect();
    let before_str = crate::util::java_chars::string_from_units(&before);
    let sep = self.line_separator.as_str();
    // Java String.split: no match -> whole string; otherwise trailing empty strings are dropped
    let line = if !before_str.contains(sep) {
      1
    } else {
      let parts: Vec<&str> = before_str.split(sep).collect();
      let mut n = parts.len();
      while n > 0 && parts.get(n - 1).map(|s| s.is_empty()).unwrap_or(false) {
        n -= 1;
      }
      n
    };
    let line_start = match before_str.rfind(sep) {
      Some(p) => {
        let prefix = before_str.get(..p).unwrap_or("");
        (crate::util::java_chars::utf16_len(prefix) + crate::util::java_chars::utf16_len(sep)) as i64
      }
      None => 0,
    };
    format!("{}:{}", line, index as i64 + 1 - line_start)
  }

  fn range(&mut self, range: TextRange) {
    let a = self.pos(range.start);
    let b = self.pos(range.end());
    self.text.push_str(&format!("({}, {})", a, b));
  }

  fn declaration(&mut self, declaration: bool) {
    self.text.push_str(if declaration { "[declaration]" } else { "[reference]" });
  }

  fn variable(&mut self, declaration: bool, class_name: &str, method_name: &str, method_descriptor: &str, index: i32, name: &str) {
    self.declaration(declaration);
    self.text.push(' ');
    self.text.push_str(class_name);
    self.text.push('#');
    self.text.push_str(method_name);
    self.text.push_str(method_descriptor);
    self.text.push_str(&format!("({}:{})", index, name));
    self.text.push_str(&self.line_separator.clone());
  }
}

impl TextTokenVisitor for TextTokenDumpVisitor {
  fn start(&mut self, content: &str) {
    self.content = content.java_units().collect();
    let sep = self.line_separator.clone();
    self.text.push_str(&sep);
    self.text.push_str("/*");
    self.text.push_str(&sep);
    self.text.push_str("Tokens:");
    self.text.push_str(&sep);
  }

  fn visit_class(&mut self, range: TextRange, declaration: bool, name: &str) {
    self.range(range);
    self.text.push_str(" class ");
    self.declaration(declaration);
    self.text.push(' ');
    self.text.push_str(name);
    let sep = self.line_separator.clone();
    self.text.push_str(&sep);
  }

  fn visit_field(&mut self, range: TextRange, declaration: bool, class_name: &str, name: &str, descriptor: &str) {
    self.range(range);
    self.text.push_str(" field ");
    self.declaration(declaration);
    self.text.push(' ');
    self.text.push_str(class_name);
    self.text.push('#');
    self.text.push_str(name);
    self.text.push(':');
    self.text.push_str(descriptor);
    let sep = self.line_separator.clone();
    self.text.push_str(&sep);
  }

  fn visit_method(&mut self, range: TextRange, declaration: bool, class_name: &str, name: &str, descriptor: &str) {
    self.range(range);
    self.text.push_str(" method ");
    self.declaration(declaration);
    self.text.push(' ');
    self.text.push_str(class_name);
    self.text.push('#');
    self.text.push_str(name);
    self.text.push_str(descriptor);
    let sep = self.line_separator.clone();
    self.text.push_str(&sep);
  }

  fn visit_parameter(
    &mut self,
    range: TextRange,
    declaration: bool,
    class_name: &str,
    method_name: &str,
    method_descriptor: &str,
    index: i32,
    name: &str,
  ) {
    self.range(range);
    self.text.push_str(" parameter ");
    self.variable(declaration, class_name, method_name, method_descriptor, index, name);
  }

  fn visit_local(
    &mut self,
    range: TextRange,
    declaration: bool,
    class_name: &str,
    method_name: &str,
    method_descriptor: &str,
    index: i32,
    name: &str,
  ) {
    self.range(range);
    self.text.push_str(" local ");
    self.variable(declaration, class_name, method_name, method_descriptor, index, name);
  }

  fn end(&mut self) {
    self.text.push_str("*/");
    let sep = self.line_separator.clone();
    self.text.push_str(&sep);
  }
}
