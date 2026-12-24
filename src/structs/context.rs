//! Ports of `StructContext` and `ContextUnit` (class registry part).
//!
//! Classes are loaded lazily from the registered context units and cached. The registry is
//! shared through `Arc` and synchronised with a mutex; the lock is never held while
//! calling back into other decompiler code.

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::structs::gen::generics;
use crate::structs::gen::var_type::{self as vt, VarType};
use crate::structs::interner::StringInterner;
use crate::structs::source::{ContextSource, Entries, Entry, ABSTRACT_PARAMETER_NAMES};
use crate::structs::struct_class::{ClassOutline, Outline, ReadMode, StructClass, StructMethod};

/// `ContextUnit`: a context source plus its role.
pub struct ContextUnit {
  pub source: Arc<dyn ContextSource>,
  pub own: bool,
  pub root: bool,
  /// The place of the unit among the units of the context (of classes in several units the one
  /// of the first unit counts).
  order: usize,
  entries: Mutex<Option<UnitEntries>>,
}

/// Cached entry listing of a unit.
#[derive(Clone, Default)]
pub struct UnitEntries {
  pub class_entries: Vec<String>,
  pub dir_entries: Vec<String>,
  pub other_entries: Vec<Entry>,
  pub child_contexts: Vec<Arc<dyn ContextSource>>,
}

impl ContextUnit {
  pub fn new(source: Arc<dyn ContextSource>, own: bool, root: bool) -> Self {
    Self::at(source, own, root, 0)
  }

  /// A unit at the place `order` among the units of its context.
  fn at(source: Arc<dyn ContextSource>, own: bool, root: bool, order: usize) -> Self {
    ContextUnit { source, own, root, order, entries: Mutex::new(None) }
  }

  pub fn is_lazy(&self) -> bool {
    !self.own && self.source.is_lazy()
  }

  pub fn name(&self) -> String {
    self.source.name()
  }

  /// `initEntries` + getters.
  pub fn entries(&self) -> Result<UnitEntries> {
    if self.is_lazy() {
      return Ok(UnitEntries::default());
    }
    {
      let guard = self.entries.lock()?;
      if let Some(e) = guard.as_ref() {
        return Ok(e.clone());
      }
    }
    let entries = self.source.entries()?;
    let include_extras = !decompiler_context::get_option(crate::fernflower::extern_::preferences::SKIP_EXTRA_FILES);
    let ue = self.read_entries(entries, include_extras);
    // The entries of own units are listed again when they are saved.
    if self.own {
      let mut guard = self.entries.lock()?;
      *guard = Some(ue.clone());
    }
    Ok(ue)
  }

  fn read_entries(&self, entries: Entries, include_extras: bool) -> UnitEntries {
    let mut other_entries = Vec::new();
    for entry in entries.others {
      if entry.base_path == ABSTRACT_PARAMETER_NAMES {
        match self.source.get_bytes(&entry.path()) {
          Ok(Some(data)) => {
            if let Some(ctx) = decompiler_context::struct_context() {
              ctx.load_abstract_metadata(&String::from_utf8_lossy(&data));
            }
          }
          Ok(None) => {}
          Err(e) => {
            decompiler_context::log_err("Failed to load abstract parameter names file", Severity::Error, &e);
          }
        }
      } else if include_extras {
        other_entries.push(entry);
      }
    }
    UnitEntries {
      class_entries: entries
        .classes
        .into_iter()
        .filter(|e| e.multirelease == Entry::BASE_VERSION)
        .map(|e| e.base_path)
        .collect(),
      dir_entries: entries.directories,
      other_entries,
      child_contexts: entries.child_contexts,
    }
  }

  pub fn clear(&self) -> Result<()> {
    let mut guard = self.entries.lock()?;
    *guard = None;
    Ok(())
  }

  /// Reads a class of the unit (`mode`: see [`StructClass::create_lite`]).
  pub fn try_load_class(&self, class_name: &str, interner: Option<&Arc<StringInterner>>, mode: ReadMode) -> Result<Option<StructClass>> {
    match self.source.get_class_bytes(class_name)? {
      None => Ok(None),
      Some(data) => Ok(Some(StructClass::create_lite(&data, self.own, decompiler_context::pool_interceptor(), interner, mode)?)),
    }
  }

  /// How the classes of the unit are pre-loaded: the own classes with `LOW_MEMORY` as shapes (see
  /// [`ReadMode::Shape`]; read again in full before they are decompiled), or without what only
  /// their own decompilation reads if anonymous classes are verified (that reads the code of the
  /// enclosing classes).
  fn read_mode(&self) -> ReadMode {
    use crate::fernflower::extern_::preferences as prefs;
    if !self.own || !decompiler_context::get_option(prefs::LOW_MEMORY) {
      ReadMode::Full
    } else if decompiler_context::get_option(prefs::VERIFY_ANONYMOUS_CLASSES) {
      ReadMode::Lite
    } else {
      ReadMode::Shape
    }
  }
}

type GenericHierarchy = HashMap<String, HashMap<VarType, VarType>>;

#[derive(Default)]
struct Inner {
  units: Vec<Arc<ContextUnit>>,
  lazy_units: Vec<Arc<ContextUnit>>,
  /// The units that find their classes by name themselves (the built-in Java runtime): their
  /// classes are not listed in `units_by_class_name`.
  indexed_units: Vec<Arc<ContextUnit>>,
  /// `None` marks a class that could not be found (the Java "sentinel").
  classes: HashMap<String, Option<Arc<StructClass>>>,
  /// The outlines kept of classes dropped from the registry (see [`StructContext::hide_class`]).
  outlines: HashMap<String, Arc<ClassOutline>>,
  /// original -> corrected
  badly_placed_classes: HashMap<String, String>,
  /// The entries of the classes that are not at the place of their names: class name -> entry.
  moved_entries: HashMap<String, String>,
  units_by_class_name: HashMap<String, Arc<ContextUnit>>,
  abstract_names: HashMap<String, Vec<String>>,
  generics_cache: HashMap<String, Arc<GenericHierarchy>>,
}

/// `StructContext`
#[derive(Default)]
pub struct StructContext {
  /// The registry; read by all threads all the time (class lookups), changed when a class is
  /// loaded.
  inner: RwLock<Inner>,
  /// The strings of the constant pools (and the type names of the signatures) of all classes.
  strings: Arc<StringInterner>,
  /// Classes of a unit parsed in advance (in parallel) for its pre-loading, with the messages
  /// their parsing logged.
  prefetched: Mutex<Option<Prefetched>>,
}

struct Prefetched {
  unit: Arc<ContextUnit>,
  classes: HashMap<String, (Result<Option<StructClass>>, Vec<decompiler_context::CapturedLog>)>,
}

thread_local! {
  /// The classes of the batch this thread decompiles, read again (see [`StructContext::load_full`]
  /// and [`FullClassesScope`]): found before the registry, which does not have them.
  static FULL_CLASSES: RefCell<HashMap<String, Arc<StructClass>>> = RefCell::new(HashMap::new());
}

/// The full structure of a class of the batch of this thread.
fn full_class(name: &str) -> Option<Arc<StructClass>> {
  FULL_CLASSES
    .try_with(|f| match f.try_borrow() {
      Ok(m) if !m.is_empty() => m.get(name).cloned(),
      _ => None,
    })
    .ok()
    .flatten()
}

/// While it lives, the given classes are the ones this thread finds by name (before the
/// registry); they are dropped with it.
pub struct FullClassesScope(());

impl FullClassesScope {
  pub fn enter(classes: HashMap<String, Arc<StructClass>>) -> Self {
    let _ = FULL_CLASSES.try_with(|f| {
      if let Ok(mut m) = f.try_borrow_mut() {
        *m = classes;
      }
    });
    FullClassesScope(())
  }
}

impl Drop for FullClassesScope {
  fn drop(&mut self) {
    // taken out first, dropped after the borrow
    let classes = FULL_CLASSES.try_with(|f| f.try_borrow_mut().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default()).unwrap_or_default();
    drop(classes);
  }
}

/// Fewer classes per thread are parsed while they are pre-loaded.
const PREFETCH_MIN_CLASSES_PER_THREAD: usize = 32;
/// At most this many threads parse classes: the structures of the classes stay for the whole run,
/// and the more threads allocate them at the same time, the more the heap spreads them (4 threads
/// do most of the parsing of 24 at a fraction of the extra memory).
const PREFETCH_MAX_THREADS: usize = 4;
/// The stack of the threads that parse classes (parsing does not recurse deeply).
const PREFETCH_STACK: usize = 64 * 1024 * 1024;

impl StructContext {
  pub fn new() -> Self {
    Self::default()
  }

  /// `getClass(name)`
  pub fn get_class(&self, name: &str) -> Option<Arc<StructClass>> {
    // a class of the batch of this thread
    if let Some(c) = full_class(name) {
      return Some(c);
    }
    // cached? (under the shared lock, unless a class has to be moved to its correct name)
    {
      let inner = self.inner.read().ok()?;
      if inner.badly_placed_classes.is_empty() {
        if let Some(c) = inner.classes.get(name) {
          return c.clone();
        }
      }
    }
    let (unit_for_class, lazy_units) = {
      let mut inner = match self.inner.write() {
        Ok(i) => i,
        Err(_) => return None,
      };
      if let Some(c) = inner.classes.get(name) {
        let c = c.clone();
        // `fixBadlyPlaced` under the same lock
        if let Some(cls) = &c {
          if !inner.badly_placed_classes.is_empty() {
            if let Some(corrected) = inner.badly_placed_classes.remove(name) {
              // Correct the class location
              inner.classes.insert(corrected, Some(cls.clone()));
              inner.classes.remove(name);
            }
          }
        }
        return c;
      }
      (Self::unit_of(&inner, name), inner.lazy_units.clone())
    };

    // load class from a context unit
    let mut loaded: Option<Arc<StructClass>> = None;
    if let Some(unit) = unit_for_class {
      loaded = self.try_load_class(&unit, name);
    }
    if loaded.is_none() {
      for unit in &lazy_units {
        loaded = self.try_load_class(unit, name);
        if loaded.is_some() {
          break;
        }
      }
    }

    if let Ok(mut inner) = self.inner.write() {
      // another load may have raced us; keep the first
      let entry = inner.classes.entry(name.to_string()).or_insert_with(|| loaded.clone());
      loaded = entry.clone();
    }
    if let Some(cls) = &loaded {
      self.fix_badly_placed(name, cls);
    }
    loaded
  }

  fn fix_badly_placed(&self, name: &str, cls: &Arc<StructClass>) {
    if let Ok(mut inner) = self.inner.write() {
      if let Some(corrected) = inner.badly_placed_classes.remove(name) {
        // Correct the class location
        inner.classes.insert(corrected, Some(cls.clone()));
        inner.classes.remove(name);
      }
    }
  }

  fn try_load_class(&self, unit: &Arc<ContextUnit>, key: &str) -> Option<Arc<StructClass>> {
    if decompiler_context::with_current(|ctx| ctx.logger.accepts(Severity::Info)) == Some(true) {
      decompiler_context::log(&format!("Loading Class: {} from {}", key, unit.name()), Severity::Info);
    }
    let loaded = match self.take_prefetched(unit, key) {
      Some((loaded, logs)) => {
        decompiler_context::replay_logs(logs);
        loaded
      }
      None => unit.try_load_class(key, Some(&self.strings), unit.read_mode()),
    };
    match loaded {
      Ok(None) => None,
      Ok(Some(clazz)) => {
        if key != clazz.qualified_name {
          // also place the class in the right key if it's wrong
          if let Ok(mut inner) = self.inner.write() {
            inner.units_by_class_name.insert(clazz.qualified_name.clone(), unit.clone());
            inner.badly_placed_classes.insert(key.to_string(), clazz.qualified_name.clone());
            inner.moved_entries.insert(clazz.qualified_name.clone(), key.to_string());
          }
        }
        Some(Arc::new(clazz))
      }
      Err(e) => {
        decompiler_context::log_err(&format!("Failed to read class {} from {}", key, unit.name()), Severity::Error, &e);
        None
      }
    }
  }

  /// Drops a loaded class from the registry: it is not found any more (and not loaded again; with
  /// `LOW_MEMORY` the classes of a batch are read again for it, see [`StructContext::load_full`]).
  /// Its `outline`, if given, is kept (see [`StructContext::outline`]).
  pub fn hide_class(&self, name: &str, outline: Option<ClassOutline>) {
    if let Ok(mut inner) = self.inner.write() {
      if let Some(slot @ Some(_)) = inner.classes.get_mut(name) {
        *slot = None;
        if let Some(outline) = outline {
          inner.outlines.insert(name.to_string(), Arc::new(outline));
        }
        // A class not at the place of its name (a renamed one) is also not found by the name of
        // its entry: looking it up by that name (the Kotlin metadata has the names before the
        // renaming) would read it again into the registry, where all later batches find it.
        if let Some(entry) = inner.moved_entries.get(name).filter(|e| e.as_str() != name).cloned() {
          inner.classes.entry(entry).or_insert(None);
        }
      }
    }
  }

  /// The outline of the class `name` (see [`ClassOutline`]): of its structure, or the outline
  /// kept of it when it was dropped from the registry (see [`StructContext::hide_class`]).
  pub fn outline(&self, name: &str) -> Option<Outline> {
    if let Some(c) = self.get_class(name) {
      return Some(Outline::Class(c));
    }
    self.inner.read().ok()?.outlines.get(name).cloned().map(Outline::Kept)
  }

  /// The strings of the classes are shared through the interner until their classes are dropped
  /// (see [`StructContext::hide_class`]): the strings only the interner still has are dropped.
  pub fn drop_unused_strings(&self) {
    self.strings.drop_unused();
  }

  /// The class `name` read again from the entry `entry` of its unit (see
  /// [`StructContext::hide_class`]). Its strings are not shared (they are dropped with the class).
  /// The messages of the reading were written when the class was loaded first: they are dropped.
  pub fn load_full(&self, entry: &str, name: &str) -> Result<Arc<StructClass>> {
    let unit = self
      .inner
      .read()?
      .units_by_class_name
      .get(entry)
      .cloned()
      .ok_or_else(|| DecompError::null(format!("no unit for class {}", entry)))?;
    let (loaded, _logs) = decompiler_context::capture_logs(|| unit.try_load_class(entry, None, ReadMode::Full));
    let full = loaded?.ok_or_else(|| DecompError::null(format!("Could not find class {}", entry)))?;
    if full.qualified_name != name {
      return Err(DecompError::illegal_state(format!("class {} changed to {} when read again", name, full.qualified_name)));
    }
    Ok(Arc::new(full))
  }

  /// Reads the classes that were read without what only their own decompilation reads (see
  /// [`StructClass::create_lite`]) again in full, and gives the registry the full classes (they
  /// are returned by name). A class that cannot be read again keeps its structure.
  pub fn read_lite_classes_in_full(&self) -> Result<HashMap<String, Arc<StructClass>>> {
    let lite: Vec<(String, String)> = {
      let inner = self.inner.read()?;
      inner
        .classes
        .iter()
        .filter_map(|(name, c)| c.as_ref().filter(|c| c.is_lite()).map(|_| name.clone()))
        .map(|name| {
          let entry = inner.moved_entries.get(&name).cloned().unwrap_or_else(|| name.clone());
          (name, entry)
        })
        .collect()
    };
    let mut full = HashMap::with_capacity(lite.len());
    for (name, entry) in lite {
      match self.load_full(&entry, &name) {
        Ok(cl) => {
          if let Ok(mut inner) = self.inner.write() {
            inner.classes.insert(name.clone(), Some(Arc::clone(&cl)));
          }
          full.insert(name, cl);
        }
        Err(e) => {
          if e.is_cancelled() {
            return Err(e);
          }
          decompiler_context::log_err(&format!("Failed to read class {} again", name), Severity::Error, &e);
        }
      }
    }
    Ok(full)
  }

  /// Is `name` a class of an own unit (loaded or not)?
  pub fn is_own_class(&self, name: &str) -> bool {
    self.inner.read().map(|i| i.units_by_class_name.get(name).is_some_and(|u| u.own)).unwrap_or(false)
  }

  /// The unit of the class (not counting the lazy units): an own unit with the class, else the
  /// first unit with it (a unit that finds its classes by name, or the one the class is listed
  /// for, whichever comes first), like the listing of the classes of all units in their order.
  fn unit_of(inner: &Inner, name: &str) -> Option<Arc<ContextUnit>> {
    let listed = inner.units_by_class_name.get(name);
    if let Some(u) = listed {
      if u.own || inner.indexed_units.is_empty() {
        return Some(Arc::clone(u));
      }
    }
    for unit in &inner.indexed_units {
      if listed.is_some_and(|l| l.order < unit.order) {
        break;
      }
      if unit.source.has_class(name).unwrap_or(false) {
        return Some(Arc::clone(unit));
      }
    }
    listed.cloned()
  }

  pub fn has_class(&self, name: &str) -> bool {
    let lazy_units = match self.inner.read() {
      Ok(inner) => {
        if Self::unit_of(&inner, name).is_some() {
          return true;
        }
        inner.lazy_units.clone()
      }
      Err(_) => return false,
    };
    for unit in &lazy_units {
      match unit.source.has_class(name) {
        Ok(true) => return true,
        Ok(false) => {}
        Err(e) => decompiler_context::log_err(
          &format!("Failed to check if class {} exists in {}", name, unit.name()),
          Severity::Error,
          &e,
        ),
      }
    }
    false
  }

  /// `getOwnClasses()`
  pub fn get_own_classes(&self) -> Result<Vec<Arc<StructClass>>> {
    let units = self.units();
    let mut res = Vec::new();
    for unit in units.iter().filter(|u| u.own) {
      for name in unit.entries()?.class_entries {
        match self.get_class(&name) {
          Some(c) => res.push(c),
          None => return Err(crate::error::DecompError::null(format!("Could not find class {}", name))),
        }
      }
    }
    Ok(res)
  }

  pub fn units(&self) -> Vec<Arc<ContextUnit>> {
    self.inner.read().map(|i| i.units.clone()).unwrap_or_default()
  }

  /// `reloadContext()`
  pub fn reload_context(&self) -> Result<()> {
    let units = {
      let mut inner = self.inner.write()?;
      inner.classes.clear();
      inner.units_by_class_name.clear();
      inner.moved_entries.clear();
      inner.abstract_names.clear();
      inner.generics_cache.clear();
      let units = std::mem::take(&mut inner.units);
      inner.lazy_units.clear();
      inner.indexed_units.clear();
      units
    };
    for unit in units {
      if unit.root {
        unit.clear()?;
        {
          let mut inner = self.inner.write()?;
          Self::register_unit(&mut inner, &unit);
        }
        self.init_unit(&unit)?;
      }
    }
    Ok(())
  }

  /// `addSpace(source, isOwn)`
  pub fn add_space(&self, source: Arc<dyn ContextSource>, is_own: bool) -> Result<()> {
    self.add_space_root(source, is_own, true)
  }

  fn add_space_root(&self, source: Arc<dyn ContextSource>, is_own: bool, is_root: bool) -> Result<()> {
    let unit = {
      let mut inner = self.inner.write()?;
      let unit = Arc::new(ContextUnit::at(source, is_own, is_root, inner.units.len()));
      Self::register_unit(&mut inner, &unit);
      unit
    };
    self.init_unit(&unit)
  }

  /// Adds a unit to the units (and to the lazy units or the units that find their classes by name).
  fn register_unit(inner: &mut Inner, unit: &Arc<ContextUnit>) {
    inner.units.push(Arc::clone(unit));
    if unit.source.finds_classes_by_name() {
      inner.indexed_units.push(Arc::clone(unit));
    } else if unit.is_lazy() {
      inner.lazy_units.push(Arc::clone(unit));
    }
  }

  /// A class of the unit parsed in advance by [`StructContext::prefetch`].
  fn take_prefetched(&self, unit: &Arc<ContextUnit>, key: &str) -> Option<(Result<Option<StructClass>>, Vec<decompiler_context::CapturedLog>)> {
    let mut prefetched = self.prefetched.lock().ok()?;
    match prefetched.as_mut() {
      Some(p) if Arc::ptr_eq(&p.unit, unit) => p.classes.remove(key),
      _ => None,
    }
  }

  /// Parses the classes of a unit in parallel (with the threads of the decompilation) for its
  /// pre-loading: the sequential pre-loading takes the parsed classes and writes the messages of
  /// their parsing, so the classes and messages are those of a sequential run.
  fn prefetch(&self, unit: &Arc<ContextUnit>, names: &[String]) {
    let threads = crate::fernflower::parallel::worker_count().min(PREFETCH_MAX_THREADS).min(names.len() / PREFETCH_MIN_CLASSES_PER_THREAD);
    if threads < 2 {
      return;
    }
    let context = decompiler_context::current();
    let mode = unit.read_mode();
    let next = AtomicUsize::new(0);
    let mut classes = HashMap::with_capacity(names.len());
    std::thread::scope(|scope| {
      let mut workers = Vec::with_capacity(threads);
      for _ in 0..threads {
        let spawned = std::thread::Builder::new().name("rustflower-worker".to_string()).stack_size(PREFETCH_STACK).spawn_scoped(scope, || {
          decompiler_context::set_current_context(context.clone());
          let mut parsed = Vec::new();
          while let Some(name) = names.get(next.fetch_add(1, Ordering::Relaxed)) {
            let (loaded, logs) = decompiler_context::capture_logs(|| unit.try_load_class(name, Some(&self.strings), mode));
            parsed.push((name.clone(), (loaded, logs)));
          }
          decompiler_context::set_current_context(None);
          parsed
        });
        // a thread that cannot be started leaves its classes to the pre-loading
        if let Ok(worker) = spawned {
          workers.push(worker);
        }
      }
      for worker in workers {
        if let Ok(parsed) = worker.join() {
          classes.extend(parsed);
        }
      }
    });
    if let Ok(mut prefetched) = self.prefetched.lock() {
      *prefetched = Some(Prefetched { unit: Arc::clone(unit), classes });
    }
  }

  fn init_unit(&self, unit: &Arc<ContextUnit>) -> Result<()> {
    decompiler_context::log(&format!("Scanning classes from {}", unit.name()), Severity::Info);
    let is_own = unit.own;
    let entries = if is_own || unit.is_lazy() {
      unit.entries()?
    } else {
      unit.read_entries(unit.source.library_entries()?, false)
    };
    if is_own {
      self.prefetch(unit, &entries.class_entries);
    }
    for clazz in entries.class_entries {
      let trace = decompiler_context::with_current(|ctx| ctx.logger.accepts(Severity::Trace)) == Some(true);
      if !is_own {
        let mut inner = self.inner.write()?;
        if let std::collections::hash_map::Entry::Vacant(slot) = inner.units_by_class_name.entry(clazz) {
          let message = trace.then(|| format!("    {}", slot.key()));
          slot.insert(Arc::clone(unit));
          drop(inner);
          if let Some(message) = message {
            decompiler_context::log(&message, Severity::Trace);
          }
        }
        continue;
      }
      {
        let mut inner = self.inner.write()?;
        if inner.units_by_class_name.get(&clazz).is_some_and(|u| u.own) {
          continue;
        }
        inner.units_by_class_name.insert(clazz.clone(), Arc::clone(unit));
      }
      if trace {
        decompiler_context::log(&format!("    {}", clazz), Severity::Trace);
      }
      // Pre-load classes of the source being decompiled.
      self.get_class(&clazz);
    }
    if let Ok(mut prefetched) = self.prefetched.lock() {
      *prefetched = None;
    }
    // the strings of the parts of the pools the shapes do not keep
    if is_own && unit.read_mode() == ReadMode::Shape {
      self.strings.drop_unused();
    }
    for child in entries.child_contexts {
      self.add_space_root(child, is_own, false)?;
    }
    Ok(())
  }

  /// `instanceOf(valclass, refclass)`: is `valclass` assignable to `refclass`?
  /// (Java keeps a set of the classes being visited; they are the classes on the path of the
  /// recursion, here kept on the call stack.)
  pub fn instance_of(&self, valclass: &str, refclass: &str) -> bool {
    // `VarType.value` is `null` for the null type (`val()` gives ""): no class is an instance of it
    if refclass.is_empty() || valclass.is_empty() {
      return false;
    }
    self.instance_of_rec(valclass, refclass, None)
  }

  fn instance_of_rec(&self, valclass: &str, refclass: &str, visiting: Option<&Visiting<'_>>) -> bool {
    if valclass == refclass {
      return true;
    }
    let cl = self.get_class(valclass);
    // Don't know what we are? We must at least be an object.
    let no_super = cl.as_ref().map(|c| c.super_class.is_none()).unwrap_or(true);
    if no_super && refclass == "java/lang/Object" {
      return true;
    }
    let cl = match cl {
      Some(c) => c,
      None => return false,
    };
    // guard against cyclic hierarchies in malformed class files
    if Visiting::contains(visiting, valclass) {
      return false;
    }
    let here = Visiting { name: valclass, up: visiting };
    let mut result = false;
    if let Some(sup) = cl.super_class_name() {
      if self.instance_of_rec(sup, refclass, Some(&here)) {
        result = true;
      }
    }
    if !result {
      // the names of the interfaces (resolved when the class was read)
      for name in cl.get_interface_names() {
        if self.instance_of_rec(name, refclass, Some(&here)) {
          result = true;
          break;
        }
      }
    }
    result
  }

  /// `findCommonAncestor(classA, classB)`; returns the ancestor's name.
  pub fn find_common_ancestor(&self, class_a: &str, class_b: &str) -> Option<String> {
    let mut visiting = HashSet::new();
    self.find_common_ancestor_rec(class_a, class_b, &mut visiting)
  }

  fn find_common_ancestor_rec(&self, class_a: &str, class_b: &str, visiting: &mut HashSet<String>) -> Option<String> {
    let a = self.get_class(class_a)?;
    self.get_class(class_b)?;

    if self.instance_of(class_b, class_a) {
      return Some(a.qualified_name.clone());
    }
    if !visiting.insert(class_a.to_string()) {
      return None;
    }

    let mut res = None;
    if let Some(sup) = a.super_class_name() {
      if let Some(cl) = self.find_common_ancestor_rec(sup, class_b, visiting) {
        if cl != "java/lang/Object" {
          res = Some(cl);
        }
      }
    }
    if res.is_none() {
      // the names of the interfaces (resolved when the class was read)
      for name in a.get_interface_names() {
        if let Some(cl) = self.find_common_ancestor_rec(name, class_b, visiting) {
          if cl != "java/lang/Object" {
            res = Some(cl);
            break;
          }
        }
      }
    }
    visiting.remove(class_a);
    res
  }

  /// `StructClass.getMethodRecursive(name, descriptor)`; returns (owner, method).
  pub fn get_method_recursive(&self, cl: &Arc<StructClass>, name: &str, descriptor: &str) -> Option<(Arc<StructClass>, Arc<StructMethod>)> {
    let mut visiting = HashSet::new();
    self.get_method_recursive_rec(cl, name, descriptor, &mut visiting)
  }

  fn get_method_recursive_rec(
    &self,
    cl: &Arc<StructClass>,
    name: &str,
    descriptor: &str,
    visiting: &mut HashSet<String>,
  ) -> Option<(Arc<StructClass>, Arc<StructMethod>)> {
    if let Some(m) = cl.get_method(name, descriptor) {
      return Some((cl.clone(), m.clone()));
    }
    if !visiting.insert(cl.qualified_name.clone()) {
      return None;
    }
    if let Some(sup) = cl.super_class_name() {
      if let Some(cls) = self.get_class(sup) {
        if let Some(r) = self.get_method_recursive_rec(&cls, name, descriptor, visiting) {
          return Some(r);
        }
      }
    }
    for intf in cl.get_interface_names() {
      if let Some(cls) = self.get_class(intf) {
        if let Some(r) = self.get_method_recursive_rec(&cls, name, descriptor, visiting) {
          return Some(r);
        }
      }
    }
    None
  }

  /// `StructClass.getGenericMap(type)`
  fn generic_map(cl: &StructClass, t: Option<&VarType>) -> HashMap<VarType, VarType> {
    let sig = match cl.signature() {
      Some(s) => s,
      None => return HashMap::new(),
    };
    let t = match t {
      Some(t) if t.is_generic() => t,
      _ => return HashMap::new(),
    };
    if t.arguments().len() != sig.fparameters.len() {
      // Invalid instance type?
      return HashMap::new();
    }
    let mut ret = HashMap::new();
    for (x, fp) in sig.fparameters.iter().enumerate() {
      if let Some(Some(var)) = t.arguments().get(x) {
        if let Ok(k) = vt::parse(&format!("T{};", fp)) {
          ret.insert(k, var.clone());
        }
      }
    }
    ret
  }

  /// `StructClass.getAllGenerics()` (cached per class).
  pub fn get_all_generics(&self, cl: &Arc<StructClass>) -> Arc<GenericHierarchy> {
    let mut visiting = HashSet::new();
    self.get_all_generics_rec(cl, &mut visiting)
  }

  fn get_all_generics_rec(&self, cl: &Arc<StructClass>, visiting: &mut HashSet<String>) -> Arc<GenericHierarchy> {
    if let Ok(inner) = self.inner.read() {
      if let Some(c) = inner.generics_cache.get(&cl.qualified_name) {
        return c.clone();
      }
    }
    if !visiting.insert(cl.qualified_name.clone()) {
      return Arc::new(HashMap::new());
    }

    let mut ret: GenericHierarchy = HashMap::new();
    if let Some(sig) = &cl.signature() {
      if !sig.fparameters.is_empty() {
        let mut mine = HashMap::new();
        for par in &sig.fparameters {
          if let Ok(t) = vt::parse(&format!("T{};", par)) {
            mine.insert(t.clone(), t);
          }
        }
        ret.insert(cl.qualified_name.clone(), mine);
      }
    }

    let mut visited: HashSet<String> = HashSet::new();
    if let Some(sig) = &cl.signature() {
      for intf in &sig.superinterfaces {
        visited.insert(intf.val().to_string());
        if let Some(cls) = self.get_class(intf.val()) {
          let sigmap = Self::generic_map(&cls, Some(intf));
          let all = self.get_all_generics_rec(&cls, visiting);
          for (k, v) in all.iter() {
            if v.is_empty() {
              ret.insert(k.clone(), v.clone());
            } else {
              let mut sub = HashMap::new();
              for (k2, v2) in v {
                sub.insert(k2.clone(), sigmap.get(v2).cloned().unwrap_or_else(|| v2.clone()));
              }
              ret.insert(k.clone(), sub);
            }
          }
        }
      }
    }

    for intf in cl.get_interface_names() {
      if visited.contains(intf) {
        continue;
      }
      if let Some(cls) = self.get_class(intf) {
        let all = self.get_all_generics_rec(&cls, visiting);
        for (k, v) in all.iter() {
          ret.insert(k.clone(), v.clone());
        }
      }
    }

    if let Some(sup) = cl.super_class_name() {
      if let Some(cls) = self.get_class(sup) {
        let sigmap = match &cl.signature() {
          None => HashMap::new(),
          Some(s) => Self::generic_map(&cls, s.superclass.as_ref()),
        };
        let all = self.get_all_generics_rec(&cls, visiting);
        if sigmap.is_empty() {
          for (k, v) in all.iter() {
            ret.insert(k.clone(), v.clone());
          }
        } else {
          for (k, v) in all.iter() {
            if v.is_empty() {
              ret.insert(k.clone(), v.clone());
            } else {
              let mut sub = HashMap::new();
              for (k2, v2) in v {
                sub.insert(k2.clone(), sigmap.get(v2).cloned().unwrap_or_else(|| v2.clone()));
              }
              ret.insert(k.clone(), sub);
            }
          }
        }
      }
    }

    visiting.remove(&cl.qualified_name);
    let ret = Arc::new(ret);
    if let Ok(mut inner) = self.inner.write() {
      inner.generics_cache.insert(cl.qualified_name.clone(), ret.clone());
    }
    ret
  }

  /// `loadAbstractMetadata(string)`
  pub fn load_abstract_metadata(&self, string: &str) {
    for line in string.split('\n') {
      let pts: Vec<&str> = line.split(' ').collect();
      if pts.len() < 4 {
        // class method desc [args...]
        continue;
      }
      let desc = match generics::parse_method_signature(pts.get(2).copied().unwrap_or("")) {
        Some(d) => d,
        None => continue,
      };
      let mut params = Vec::new();
      for x in 0..pts.len() - 3 {
        let stack = desc.parameter_types.get(x).map(|t| t.stack_size).unwrap_or(1);
        for _ in 0..stack {
          params.push(pts.get(x + 3).copied().unwrap_or("").to_string());
        }
      }
      let key = format!("{} {} {}", pts.first().copied().unwrap_or(""), pts.get(1).copied().unwrap_or(""), pts.get(2).copied().unwrap_or(""));
      if let Ok(mut inner) = self.inner.write() {
        inner.abstract_names.insert(key, params);
      }
    }
  }

  /// `renameAbstractParameter`
  pub fn rename_abstract_parameter(&self, class_name: &str, method_name: &str, descriptor: &str, index: usize, default: &str) -> String {
    self.rename_abstract_parameter_opt(class_name, method_name, descriptor, index, Some(default)).unwrap_or_default()
  }

  /// `renameAbstractParameter` with a possibly `null` default name.
  pub fn rename_abstract_parameter_opt(&self, class_name: &str, method_name: &str, descriptor: &str, index: usize, default: Option<&str>) -> Option<String> {
    let key = format!("{} {} {}", class_name, method_name, descriptor);
    if let Ok(inner) = self.inner.read() {
      if let Some(params) = inner.abstract_names.get(&key) {
        if let Some(p) = params.get(index) {
          return Some(p.clone());
        }
      }
    }
    default.map(|d| d.to_string())
  }

  /// `clear()`
  pub fn clear(&self) {
    if let Ok(mut inner) = self.inner.write() {
      inner.units.clear();
      inner.lazy_units.clear();
      inner.indexed_units.clear();
      inner.units_by_class_name.clear();
      inner.classes.clear();
      inner.generics_cache.clear();
    }
  }

  /// `clear()` right before the program ends: the classes are not freed one by one, the end of
  /// the process releases their memory at once.
  pub fn clear_at_exit(&self) {
    if let Ok(mut inner) = self.inner.write() {
      std::mem::forget(std::mem::take(&mut *inner));
    }
  }
}

/// A class being visited by [`StructContext::instance_of`]: the path from the class asked for to
/// the current one (each level of the recursion has its node on its stack frame).
struct Visiting<'a> {
  name: &'a str,
  up: Option<&'a Visiting<'a>>,
}

impl Visiting<'_> {
  fn contains(mut node: Option<&Visiting<'_>>, name: &str) -> bool {
    while let Some(n) = node {
      if n.name == name {
        return true;
      }
      node = n.up;
    }
    false
  }
}
