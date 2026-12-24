//! Port of the global part of `DecompilerContext`.
//!
//! The Java implementation keeps a thread-local `DecompilerContext` with the options, the
//! logger, the class registry and per-class/per-method state. Here the immutable, global
//! part (options, logger, class registry, renaming interceptor) lives in a thread-local
//! [`DecompilerContext`]; per-class and per-method state is passed explicitly through the
//! processing context of the decompiler passes.

use std::cell::RefCell;
use foldhash::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use crate::error::DecompError;
use crate::fernflower::extern_::logger::{Logger, NoOpLogger, Severity};
use crate::fernflower::extern_::preferences as prefs;
use crate::modules::renamer::pool_interceptor::PoolInterceptor;
use crate::structs::context::StructContext;

/// Global decompiler state shared by everything decompiled within one `Fernflower` run.
pub struct DecompilerContext {
  /// The options. They are read all the time (by every thread of a parallel run) and only written
  /// while the decompiler is set up: readers use a per-thread copy that is renewed when
  /// `properties_version` changes (see [`DecompilerContext::with_properties`]).
  properties: RwLock<HashMap<String, String>>,
  properties_version: AtomicU64,
  /// Unique id of this context (the per-thread copies of the options belong to one context).
  id: u64,
  pub logger: Arc<dyn Logger>,
  pub struct_context: Arc<StructContext>,
  pub pool_interceptor: Option<Arc<PoolInterceptor>>,
  /// Extension points registered by the API user / plugins.
  pub extensions: RwLock<Extensions>,
  /// `structContext.getPluginContext()`
  pub plugin_context: crate::api::plugin::SharedPluginContext,
}

/// Non-string context properties (Java stores arbitrary objects in the property map).
#[derive(Default, Clone)]
pub struct Extensions {
  pub javadoc_provider: Option<Arc<dyn crate::api::javadoc::JavadocProvider>>,
  /// `renamerFactory` (`None`: identity renamer)
  pub renamer_factory: Option<Arc<dyn crate::fernflower::extern_::variable_naming::VariableNamingFactory>>,
}

impl DecompilerContext {
  pub fn new(
    properties: HashMap<String, String>,
    logger: Arc<dyn Logger>,
    struct_context: Arc<StructContext>,
    pool_interceptor: Option<Arc<PoolInterceptor>>,
  ) -> Self {
    DecompilerContext {
      properties: RwLock::new(properties),
      properties_version: AtomicU64::new(0),
      id: NEXT_CONTEXT_ID.fetch_add(1, Ordering::Relaxed),
      logger,
      struct_context,
      pool_interceptor,
      extensions: RwLock::new(Extensions::default()),
      plugin_context: Arc::new(RwLock::new(crate::api::plugin::PluginContext::new())),
    }
  }

  /// Runs `f` on the options, using the copy of this thread (renewed when the options changed).
  fn with_properties<R>(&self, f: impl FnOnce(&HashMap<String, String>) -> R) -> R {
    let version = self.properties_version.load(Ordering::Acquire);
    PROPERTIES.with(|cell| match cell.try_borrow_mut() {
      Ok(mut cache) => {
        let fresh = matches!(&*cache, Some(c) if c.context == self.id && c.version == version);
        if !fresh {
          match self.properties.read() {
            Ok(p) => *cache = Some(PropertiesCopy { context: self.id, version, map: (*p).clone() }),
            Err(_) => return f(&HashMap::default()),
          }
        }
        match cache.as_ref() {
          Some(copy) => f(&copy.map),
          None => f(&HashMap::default()),
        }
      }
      // re-entrant use: read the shared options
      Err(_) => match self.properties.read() {
        Ok(p) => f(&p),
        Err(_) => f(&HashMap::default()),
      },
    })
  }

  pub fn get_property(&self, key: &str) -> Option<String> {
    self.with_properties(|p| p.get(key).cloned())
  }

  pub fn set_property(&self, key: &str, value: &str) {
    if let Ok(mut p) = self.properties.write() {
      p.insert(key.to_string(), value.to_string());
      self.properties_version.fetch_add(1, Ordering::AcqRel);
    }
  }

  pub fn get_option(&self, key: &str) -> bool {
    self.with_properties(|p| p.get(key).is_some_and(|v| v == "1"))
  }

  pub fn get_int_option(&self, key: &str) -> i32 {
    self.with_properties(|p| p.get(key).and_then(|v| v.trim().parse::<i32>().ok())).unwrap_or(0)
  }

  pub fn properties_snapshot(&self) -> HashMap<String, String> {
    self.properties.read().map(|p| (*p).clone()).unwrap_or_default()
  }
}

/// Source of [`DecompilerContext::id`].
static NEXT_CONTEXT_ID: AtomicU64 = AtomicU64::new(1);

/// This thread's copy of the options of a context.
struct PropertiesCopy {
  context: u64,
  version: u64,
  map: HashMap<String, String>,
}

thread_local! {
  static CURRENT: RefCell<Option<Arc<DecompilerContext>>> = const { RefCell::new(None) };
  static PROPERTIES: RefCell<Option<PropertiesCopy>> = const { RefCell::new(None) };
}

/// Runs `f` with the current context without taking a reference to it (no reference count
/// traffic: the context is shared by all threads of a parallel run).
pub fn with_current<R>(f: impl FnOnce(&DecompilerContext) -> R) -> Option<R> {
  CURRENT.with(|c| c.try_borrow().ok().and_then(|b| b.as_deref().map(f)))
}

/// `DecompilerContext.setCurrentContext`
pub fn set_current_context(ctx: Option<Arc<DecompilerContext>>) {
  CURRENT.with(|c| {
    if let Ok(mut b) = c.try_borrow_mut() {
      *b = ctx;
    }
  });
  crate::util::text_buffer::set_text_settings(text_settings());
}

/// `DecompilerContext.getCurrentContext`
pub fn current() -> Option<Arc<DecompilerContext>> {
  CURRENT.with(|c| c.try_borrow().ok().and_then(|b| b.clone()))
}

/// The current context or an error if none is installed.
pub fn current_or_err() -> crate::error::Result<Arc<DecompilerContext>> {
  current().ok_or_else(|| DecompError::illegal_state("no decompiler context installed on this thread"))
}

pub fn struct_context() -> Option<Arc<StructContext>> {
  with_current(|c| Arc::clone(&c.struct_context))
}

pub fn pool_interceptor() -> Option<Arc<PoolInterceptor>> {
  with_current(|c| c.pool_interceptor.clone()).flatten()
}

pub fn get_property(key: &str) -> Option<String> {
  with_current(|c| c.get_property(key)).flatten()
}

/// `DecompilerContext.getProperty(key).toString()` with empty fallback.
pub fn get_property_str(key: &str) -> String {
  get_property(key).unwrap_or_default()
}

pub fn set_property(key: &str, value: &str) {
  if let Some(c) = current() {
    c.set_property(key, value);
  }
}

pub fn get_option(key: &str) -> bool {
  with_current(|c| c.get_option(key)).unwrap_or(false)
}

pub fn get_int_option(key: &str) -> i32 {
  with_current(|c| c.get_int_option(key)).unwrap_or(0)
}

/// `DecompilerContext.getNewLineSeparator()`
pub fn get_new_line_separator() -> &'static str {
  // without a context the Java default (new-line-separator=1) applies
  with_current(|c| if c.get_option(prefs::NEW_LINE_SEPARATOR) { prefs::LINE_SEPARATOR_UNX } else { prefs::LINE_SEPARATOR_WIN })
    .unwrap_or(prefs::LINE_SEPARATOR_UNX)
}

/// Text settings for new `TextBuffer`s derived from the current options.
pub fn text_settings() -> crate::util::text_buffer::TextSettings {
  let mut s = crate::util::text_buffer::TextSettings::default();
  if let Some(c) = current() {
    s.line_separator = get_new_line_separator().to_string();
    if let Some(indent) = c.get_property(prefs::INDENT_STRING) {
      s.indent = indent;
    }
    s.preferred_line_length = c.get_int_option(prefs::PREFERRED_LINE_LENGTH);
    s.bytecode_mapping = c.get_option(prefs::BYTECODE_SOURCE_MAPPING);
    s.text_tokens = c.get_option(prefs::DUMP_TEXT_TOKENS);
  }
  s
}

pub fn logger() -> Arc<dyn Logger> {
  with_current(|c| Arc::clone(&c.logger)).unwrap_or_else(|| Arc::new(NoOpLogger::default()))
}

/// A message logged while the messages of the thread were captured (see [`capture_logs`]).
pub struct CapturedLog {
  message: String,
  severity: Severity,
  error: Option<DecompError>,
}

thread_local! {
  static CAPTURED: RefCell<Option<Vec<CapturedLog>>> = const { RefCell::new(None) };
}

/// Captures the message if the messages of the thread are captured.
fn capture(make: impl FnOnce() -> CapturedLog) -> bool {
  CAPTURED.with(|c| match c.try_borrow_mut() {
    Ok(mut captured) => match captured.as_mut() {
      Some(list) => {
        list.push(make());
        true
      }
      None => false,
    },
    Err(_) => false,
  })
}

/// Runs `f` and returns the messages it logged instead of writing them (they are written later
/// with [`replay_logs`], e.g. in the order of a sequential run of work done in parallel).
pub fn capture_logs<T>(f: impl FnOnce() -> T) -> (T, Vec<CapturedLog>) {
  let outer = CAPTURED.with(|c| c.try_borrow_mut().map(|mut b| b.replace(Vec::new())).unwrap_or(None));
  let result = f();
  let logs = CAPTURED.with(|c| c.try_borrow_mut().map(|mut b| std::mem::replace(&mut *b, outer)).unwrap_or(None));
  (result, logs.unwrap_or_default())
}

/// Writes captured messages.
pub fn replay_logs(logs: Vec<CapturedLog>) {
  for l in logs {
    match &l.error {
      Some(e) => log_err(&l.message, l.severity, e),
      None => log(&l.message, l.severity),
    }
  }
}

/// `DecompilerContext.getLogger().writeMessage(message, severity)`
pub fn log(message: &str, severity: Severity) {
  if capture(|| CapturedLog { message: message.to_string(), severity, error: None }) {
    return;
  }
  with_current(|c| c.logger.write_message(message, severity));
}

/// `writeMessage(message, severity, throwable)`
pub fn log_err(message: &str, severity: Severity, error: &DecompError) {
  if capture(|| CapturedLog { message: message.to_string(), severity, error: Some(error.clone()) }) {
    return;
  }
  if let Some(c) = current() {
    c.logger.write_message_err(message, severity, error);
  }
}

/// `DecompilerContext.getStructContext().instanceOf(valclass, refclass)`
pub fn instance_of(valclass: &str, refclass: &str) -> bool {
  struct_context().map(|c| c.instance_of(valclass, refclass)).unwrap_or(false)
}

/// `DecompilerContext.getNamingFactory()`
pub fn naming_factory() -> Option<Arc<dyn crate::fernflower::extern_::variable_naming::VariableNamingFactory>> {
  current().and_then(|c| c.extensions.read().ok().and_then(|e| e.renamer_factory.clone()))
}
