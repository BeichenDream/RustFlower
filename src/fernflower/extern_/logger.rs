//! Ports of `IFernflowerLogger` and `PrintStreamLogger`.

use std::cell::Cell;
use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;

use crate::error::DecompError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
  Trace = 0,
  Info = 1,
  Warn = 2,
  Error = 3,
}

impl Severity {
  pub fn prefix(self) -> &'static str {
    match self {
      Severity::Trace => "TRACE: ",
      Severity::Info => "INFO:  ",
      Severity::Warn => "WARN:  ",
      Severity::Error => "ERROR: ",
    }
  }

  /// `Severity.valueOf(name.toUpperCase())`
  pub fn parse(name: &str) -> Option<Severity> {
    match name.to_ascii_uppercase().as_str() {
      "TRACE" => Some(Severity::Trace),
      "INFO" => Some(Severity::Info),
      "WARN" => Some(Severity::Warn),
      "ERROR" => Some(Severity::Error),
      _ => None,
    }
  }

  fn from_u8(v: u8) -> Severity {
    match v {
      0 => Severity::Trace,
      1 => Severity::Info,
      2 => Severity::Warn,
      _ => Severity::Error,
    }
  }
}

/// `IFernflowerLogger`
pub trait Logger: Send + Sync {
  fn severity(&self) -> Severity;
  fn set_severity(&self, severity: Severity);

  fn accepts(&self, severity: Severity) -> bool {
    severity >= self.severity()
  }

  fn write_message(&self, message: &str, severity: Severity);

  fn write_message_err(&self, message: &str, severity: Severity, error: &DecompError) {
    if self.accepts(severity) {
      self.write_message(&format!("{}\n{}", message, error), severity);
    }
  }

  fn start_processing_class(&self, _class_name: &str) {}
  fn end_processing_class(&self) {}
  fn start_reading_class(&self, _class_name: &str) {}
  fn end_reading_class(&self) {}
  fn start_class(&self, _class_name: &str) {}
  fn end_class(&self) {}
  fn start_method(&self, _method_name: &str) {}
  /// Forwards the combined method label to `start_method` by default.
  fn start_method_with_descriptor(&self, method_name: &str, descriptor: &str) {
    self.start_method(&format!("{} {}", method_name, descriptor));
  }
  fn end_method(&self) {}
  fn start_write_class(&self, _class_name: &str) {}
  fn end_write_class(&self) {}
}

/// `IFernflowerLogger.NO_OP`
#[derive(Debug, Default)]
pub struct NoOpLogger {
  severity: AtomicU8,
}

impl Logger for NoOpLogger {
  fn severity(&self) -> Severity {
    Severity::from_u8(self.severity.load(Ordering::Relaxed))
  }

  fn set_severity(&self, severity: Severity) {
    self.severity.store(severity as u8, Ordering::Relaxed);
  }

  fn write_message(&self, _message: &str, _severity: Severity) {}

  fn start_method_with_descriptor(&self, _method_name: &str, _descriptor: &str) {}
}

thread_local! {
  static INDENT: Cell<i32> = const { Cell::new(0) };
}

/// `PrintStreamLogger`: writes messages to a stream (stdout by default).
pub struct PrintStreamLogger {
  stream: Mutex<Box<dyn Write + Send>>,
  severity: AtomicU8,
}

impl PrintStreamLogger {
  pub fn new(stream: Box<dyn Write + Send>) -> Self {
    PrintStreamLogger { stream: Mutex::new(stream), severity: AtomicU8::new(Severity::Info as u8) }
  }

  pub fn stdout() -> Self {
    Self::new(Box::new(std::io::stdout()))
  }

  fn indent_change(delta: i32) {
    INDENT.with(|i| i.set(i.get() + delta));
  }

  fn start_trace_scope(&self, message: impl FnOnce() -> String) {
    // The scope also indents Info and Warn messages inside a hidden Trace header.
    if self.accepts(Severity::Info) {
      if self.accepts(Severity::Trace) {
        self.write_message(&message(), Severity::Trace);
      }
      Self::indent_change(1);
    }
  }
}

impl Logger for PrintStreamLogger {
  fn severity(&self) -> Severity {
    Severity::from_u8(self.severity.load(Ordering::Relaxed))
  }

  fn set_severity(&self, severity: Severity) {
    self.severity.store(severity as u8, Ordering::Relaxed);
  }

  fn write_message(&self, message: &str, severity: Severity) {
    if self.accepts(severity) {
      let indent = INDENT.with(|i| i.get());
      let line = format!("{}{}{}", severity.prefix(), crate::util::text_util::get_indent_string(indent), message);
      if let Ok(mut s) = self.stream.lock() {
        let _ = writeln!(s, "{}", line);
      }
    }
  }

  fn write_message_err(&self, message: &str, severity: Severity, error: &DecompError) {
    if self.accepts(severity) {
      self.write_message(message, severity);
      if let Ok(mut s) = self.stream.lock() {
        let _ = writeln!(s, "{}", error);
      }
    }
  }

  fn start_processing_class(&self, class_name: &str) {
    if self.accepts(Severity::Info) {
      self.write_message(&format!("Preprocessing class {}", class_name), Severity::Info);
      Self::indent_change(1);
    }
  }

  fn end_processing_class(&self) {
    if self.accepts(Severity::Info) {
      Self::indent_change(-1);
      self.write_message("... done", Severity::Info);
    }
  }

  fn start_reading_class(&self, class_name: &str) {
    if self.accepts(Severity::Info) {
      self.write_message(&format!("Decompiling class {}", class_name), Severity::Info);
      Self::indent_change(1);
    }
  }

  fn end_reading_class(&self) {
    if self.accepts(Severity::Info) {
      Self::indent_change(-1);
      self.write_message("... done", Severity::Info);
    }
  }

  fn start_class(&self, class_name: &str) {
    self.start_trace_scope(|| format!("Processing class {}", class_name));
  }

  fn end_class(&self) {
    if self.accepts(Severity::Info) {
      Self::indent_change(-1);
      self.write_message("... proceeded", Severity::Trace);
    }
  }

  fn start_method(&self, method_name: &str) {
    self.start_trace_scope(|| format!("Processing method {}", method_name));
  }

  fn start_method_with_descriptor(&self, method_name: &str, descriptor: &str) {
    self.start_trace_scope(|| format!("Processing method {} {}", method_name, descriptor));
  }

  fn end_method(&self) {
    if self.accepts(Severity::Info) {
      Self::indent_change(-1);
      self.write_message("... proceeded", Severity::Trace);
    }
  }

  fn start_write_class(&self, class_name: &str) {
    self.start_trace_scope(|| format!("Writing class {}", class_name));
  }

  fn end_write_class(&self) {
    if self.accepts(Severity::Info) {
      Self::indent_change(-1);
      self.write_message("... written", Severity::Trace);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::{Logger, PrintStreamLogger, Severity, INDENT};

  #[test]
  fn trace_scope_formats_and_indents_at_the_expected_levels() {
    let logger = PrintStreamLogger::new(Box::new(std::io::sink()));
    let initial_indent = INDENT.with(|i| i.get());
    for (severity, format_message, indent) in [(Severity::Trace, true, 1), (Severity::Info, false, 1), (Severity::Warn, false, 0)] {
      logger.set_severity(severity);
      let mut formatted = false;
      logger.start_trace_scope(|| {
        formatted = true;
        String::from("Trace header")
      });
      let nested_indent = INDENT.with(|i| i.get());
      logger.end_method();

      assert_eq!(formatted, format_message);
      assert_eq!(nested_indent, initial_indent + indent);
      assert_eq!(INDENT.with(|i| i.get()), initial_indent);
    }
  }
}
