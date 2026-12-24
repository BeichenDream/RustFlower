//! Port of `Fernflower` (the decompiler engine) and the saving part of `StructContext` /
//! `ContextUnit` (`saveContext`).

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::api::plugin::Plugin;
use crate::error::{DecompError, Result};
use crate::fernflower::class_writer;
use crate::fernflower::classes_processor::{ClassesProcessor, NodeType, AVERAGE_CLASS_SIZE};
use crate::fernflower::decompiler::option_parser;
use crate::fernflower::decompiler_context::{self, DecompilerContext};
use crate::fernflower::extern_::logger::{Logger, Severity};
use crate::fernflower::extern_::preferences as prefs;
use crate::fernflower::extern_::result_saver::{OutputSink, ResultSaver};
use crate::fernflower::parallel;
use crate::ir::ctx::Ctx;
use crate::ir::NodeId;
use crate::fernflower::extern_::identifier_renamer::IdentifierRenamer;
use crate::modules::renamer::converter_helper::ConverterHelper;
use crate::modules::renamer::identifier_converter::IdentifierConverter;
use crate::modules::renamer::pool_interceptor::PoolInterceptor;
use crate::structs::context::{ContextUnit, FullClassesScope, StructContext};
use crate::structs::source::{self, ContextSource};
use crate::structs::struct_class::StructClass;
use crate::util::text_buffer::TextBuffer;
use crate::util::token::TextTokenDumpVisitor;

/// `Fernflower`
pub struct Fernflower {
  struct_context: Arc<StructContext>,
  class_processor: ClassesProcessor,
  saver: Arc<dyn ResultSaver>,
  context: Arc<DecompilerContext>,
  /// `helper` (only with `RENAME_ENTITIES`)
  helper: Option<Arc<dyn IdentifierRenamer>>,
  /// The interceptor of the `converter` (only with `RENAME_ENTITIES`)
  interceptor: Option<Arc<PoolInterceptor>>,
}

/// A decompiled class of a context unit (`ContextUnit.ClassContext`).
struct ClassContext {
  cl: Arc<StructClass>,
  entry_name: String,
  pending_error: Option<DecompError>,
  class_content: Option<String>,
  mapping: Option<Vec<i32>>,
}

impl Fernflower {
  /// `new Fernflower(saver, customProperties, logger)`
  /// The options are any `HashMap` (with any hasher).
  pub fn new<S: std::hash::BuildHasher>(
    saver: Arc<dyn ResultSaver>,
    custom_properties: &std::collections::HashMap<String, String, S>,
    logger: Arc<dyn Logger>,
  ) -> Result<Fernflower> {
    Self::with_plugins(saver, custom_properties, logger, crate::plugins::builtin_plugins())
  }

  /// Like [`Fernflower::new`] with an explicit list of plugins.
  pub fn with_plugins<S: std::hash::BuildHasher>(
    saver: Arc<dyn ResultSaver>,
    custom_properties: &std::collections::HashMap<String, String, S>,
    logger: Arc<dyn Logger>,
    plugins: Vec<Arc<dyn Plugin>>,
  ) -> Result<Fernflower> {
    let mut properties = prefs::defaults();
    for (k, v) in custom_properties {
      if k.chars().count() == 3 {
        // Short name, reparse to long name
        option_parser::parse_short(&format!("-{}={}", k, v), &mut properties);
      } else {
        properties.insert(k.clone(), v.clone());
      }
    }

    if let Some(level) = properties.get(prefs::LOG_LEVEL) {
      if let Some(sev) = Severity::parse(level) {
        logger.set_severity(sev);
      }
    }

    let struct_context = Arc::new(StructContext::new());
    let class_processor = ClassesProcessor::new();

    let (helper, interceptor) = if properties.get(prefs::RENAME_ENTITIES).map(|v| v == "1").unwrap_or(false) {
      let helper = load_helper(properties.get(prefs::USER_RENAMER_CLASS).map(|s| s.as_str()), logger.as_ref());
      (Some(helper), Some(Arc::new(PoolInterceptor::new())))
    } else {
      (None, None)
    };

    let context = Arc::new(DecompilerContext::new(properties, logger.clone(), struct_context.clone(), interceptor.clone()));
    decompiler_context::set_current_context(Some(context.clone()));

    {
      let mut pc = context.plugin_context.write()?;
      for p in plugins {
        pc.register_plugin(p);
      }
      let plugin_count = pc.plugins().len();
      logger.write_message(&format!("Loaded {} plugins", plugin_count), Severity::Info);

      let mut props = context.properties_snapshot();
      pc.initialize(&mut props)?;
      for (k, v) in props {
        if context.get_property(&k).is_none() {
          context.set_property(&k, &v);
        }
      }

      if let Some(renamer) = pc.get_variable_renamer() {
        if let Ok(mut ext) = context.extensions.write() {
          ext.renamer_factory = Some(renamer);
        }
      }
    }

    logger.write_message(&format!("RustFlower {}", crate::VERSION), Severity::Info);

    // the text settings depend on the options
    crate::util::text_buffer::set_text_settings(decompiler_context::text_settings());

    if decompiler_context::get_option(prefs::INCLUDE_ENTIRE_CLASSPATH) {
      crate::util::jrt_finder::add_all_classpath(&struct_context)?;
    } else {
      let java_runtime = decompiler_context::get_property_str(prefs::INCLUDE_JAVA_RUNTIME);
      if !java_runtime.is_empty() {
        if java_runtime.eq_ignore_ascii_case(crate::util::jrt_finder::CURRENT) || java_runtime.eq_ignore_ascii_case("1") {
          crate::util::jrt_finder::add_current_runtime(&struct_context);
        } else if !java_runtime.eq_ignore_ascii_case("0") {
          crate::util::jrt_finder::add_runtime(&struct_context, Path::new(&java_runtime));
        }
      }
    }

    Ok(Fernflower { struct_context, class_processor, saver, context, helper, interceptor })
  }

  pub fn context(&self) -> &Arc<DecompilerContext> {
    &self.context
  }

  fn install(&self) {
    decompiler_context::set_current_context(Some(self.context.clone()));
  }

  /// `addSource(source)`
  pub fn add_source(&self, source: Arc<dyn ContextSource>) -> Result<()> {
    self.install();
    self.struct_context.add_space(source, true)
  }

  /// `addSource(file)`
  pub fn add_source_file(&self, source: &Path) -> Result<()> {
    self.install();
    self.struct_context.add_space(open_source(source)?, true)
  }

  /// `addLibrary(source)`
  pub fn add_library(&self, library: Arc<dyn ContextSource>) -> Result<()> {
    self.install();
    self.struct_context.add_space(library, false)
  }

  /// `addLibrary(file)`
  pub fn add_library_file(&self, library: &Path) -> Result<()> {
    self.install();
    self.struct_context.add_space(open_source(library)?, false)
  }

  pub fn add_whitelist(&mut self, prefix: &str) {
    self.class_processor.add_whitelist(prefix);
  }

  /// Sets the identifier renamer used with `RENAME_ENTITIES` (the native counterpart of
  /// `USER_RENAMER_CLASS`, which names a JVM class). Has no effect when renaming is disabled.
  pub fn set_identifier_renamer(&mut self, renamer: Arc<dyn IdentifierRenamer>) {
    if self.helper.is_some() {
      self.helper = Some(renamer);
    }
  }

  /// `decompileContext()`
  pub fn decompile_context(&mut self) -> Result<()> {
    self.install();
    let plugins: Vec<Arc<dyn Plugin>> = self.context.plugin_context.read().map(|p| p.plugins().to_vec()).unwrap_or_default();
    for plugin in &plugins {
      plugin.before_decompile();
    }

    if let (Some(helper), Some(interceptor)) = (&self.helper, &self.interceptor) {
      let mut converter = IdentifierConverter::new(self.struct_context.clone(), helper.clone(), interceptor.clone());
      converter.rename()?;
    }

    let mut ctx = Ctx::new();
    self.class_processor.load_classes(&mut ctx, self.helper.as_deref())?;

    self.save_context(&mut ctx)
  }

  /// `clearContext()`
  pub fn clear_context(&self) {
    self.clear_context_with(false);
  }

  /// `clearContext()` right before the program ends (see [`StructContext::clear_at_exit`]).
  pub fn clear_context_at_exit(&self) {
    self.clear_context_with(true);
  }

  fn clear_context_with(&self, at_exit: bool) {
    if let Ok(p) = self.context.plugin_context.read() {
      p.close();
    }
    if let Err(e) = self.saver.close() {
      decompiler_context::log_err("Failed to close out result saver", Severity::Error, &e);
    }
    if at_exit {
      self.struct_context.clear_at_exit();
    } else {
      self.struct_context.clear();
    }
    decompiler_context::set_current_context(None);
  }

  /// `getClassEntryName(cl, entryName)`
  fn get_class_entry_name(&self, ctx: &Ctx, cl: &StructClass, entry_name: &str) -> Result<Option<String>> {
    let extension = match crate::api::plugin::language_spec(cl) {
      None => "java".to_string(),
      Some(spec) => spec.extension.clone(),
    };

    match ctx.class_node(&cl.qualified_name) {
      Some(n) if ctx.node(n)?.type_ == NodeType::Root => {}
      _ => return Ok(None),
    }
    if self.interceptor.is_some() {
      let simple_class_name = match cl.qualified_name.rfind('/') {
        Some(i) => cl.qualified_name.get(i + 1..).unwrap_or(""),
        None => cl.qualified_name.as_str(),
      };
      let dir = match entry_name.rfind('/') {
        Some(i) => entry_name.get(..i + 1).unwrap_or(""),
        None => "",
      };
      return Ok(Some(format!("{}{}.{}", dir, simple_class_name, extension)));
    }
    Ok(Some(match entry_name.rfind(".class") {
      None => format!("{}.{}", entry_name, extension),
      Some(idx) => format!("{}.{}", entry_name.get(..idx).unwrap_or(""), extension),
    }))
  }

  /// `StructContext.saveContext()`
  fn save_context(&self, ctx: &mut Ctx) -> Result<()> {
    for unit in self.struct_context.units() {
      if unit.own {
        if let Err(e) = self.save_unit(ctx, &unit) {
          if e.is_cancelled() || self.context.get_option(prefs::PROPAGATE_CLASS_ERRORS) {
            return Err(e);
          }
          decompiler_context::log_err(&format!("Failed to save data for context unit{}", unit.name()), Severity::Error, &e);
        }
      }
    }
    Ok(())
  }

  /// `ContextUnit.save(loader)`
  fn save_unit(&self, ctx: &mut Ctx, unit: &Arc<ContextUnit>) -> Result<()> {
    let entries = unit.entries()?;
    let mut sink = unit
      .source
      .create_output_sink(self.saver.clone())
      .ok_or_else(|| DecompError::illegal_state(format!("Context source {} cannot be saved, but had a save requested.", unit.name())))?;

    sink.begin()?;

    let other_names: Vec<String> = {
      let mut seen = HashSet::new();
      entries.other_entries.iter().map(|e| e.path()).filter(|p| seen.insert(p.clone())).collect()
    };

    // directory entries
    for dir_entry in &entries.dir_entries {
      let mut write = true;
      if !self.class_processor.is_whitelisted(dir_entry) {
        // not allowed? check if an other entry starts with this path
        write = other_names.iter().any(|s| s.starts_with(dir_entry.as_str()));
      }

      if write {
        sink.accept_directory(dir_entry)?;
      }
    }

    // non-class entries: a sink that saves every entry on its own copies them while the classes are
    // decompiled (see below), any other one now
    let concurrent = sink.concurrent_classes();
    if !concurrent {
      for other_entry in &other_names {
        sink.accept_other(other_entry)?;
      }
    }

    let mut to_dump: Vec<ClassContext> = Vec::with_capacity(entries.class_entries.len());
    let mut seen: HashSet<String> = HashSet::new();
    // with `LOW_MEMORY`, the classes are not kept while the batches are decompiled: every batch
    // reads its classes again (from their entries), and the classes of other batches are unknown
    // to it
    let low_memory = decompiler_context::get_option(prefs::LOW_MEMORY);
    let mut class_entries = ClassEntries::default();

    // collect classes
    for class_entry in &entries.class_entries {
      let cl = self.struct_context.get_class(class_entry).ok_or_else(|| DecompError::null(format!("Could not find class {}", class_entry)))?;
      if low_memory {
        class_entries.add(&cl.qualified_name, class_entry);
      }
      if let Some(entry_name) = self.get_class_entry_name(ctx, &cl, class_entry)? {
        if seen.insert(cl.qualified_name.clone()) {
          to_dump.push(ClassContext { cl, entry_name, pending_error: None, class_content: None, mapping: None });
        } else {
          decompiler_context::log(&format!("Skipping writing already existing class: {}", cl.qualified_name), Severity::Error);
        }
      }
    }

    if concurrent {
      // An entry named like the file of a decompiled class is copied first, as before (the class
      // then replaces it). The others are copied by other threads meanwhile: the order of the files
      // does not matter, and a jar with thousands of resources would otherwise copy all of them
      // before the first class is decompiled.
      let class_files: HashSet<&str> = to_dump.iter().map(|c| c.entry_name.as_str()).collect();
      let (first, meanwhile): (Vec<&String>, Vec<&String>) = other_names.iter().partition(|p| class_files.contains(p.as_str()));
      drop(class_files);
      for other_entry in first {
        sink.accept_other(other_entry)?;
      }
      let shared: &dyn OutputSink = &*sink;
      let context = &self.context;
      let meanwhile = &meanwhile;
      // the copies mostly wait for the file system: a few threads copy them (one, when the classes
      // are decompiled on one thread: that takes long enough)
      let copiers = if parallel::worker_count() > 1 { COPIERS } else { 1 }.min(meanwhile.len());
      let next = AtomicUsize::new(0);
      let failed = AtomicBool::new(false);
      let copy_error: Mutex<Option<(usize, DecompError)>> = Mutex::new(None);
      let copy = || loop {
        let i = next.fetch_add(1, Ordering::Relaxed);
        let entry = match meanwhile.get(i) {
          Some(e) => e,
          None => break,
        };
        // after an entry could not be copied, the others are not copied
        if failed.load(Ordering::Relaxed) {
          break;
        }
        if let Err(e) = shared.accept_other_shared(entry) {
          failed.store(true, Ordering::Relaxed);
          if let Ok(mut first) = copy_error.lock() {
            if first.as_ref().is_none_or(|(j, _)| i < *j) {
              *first = Some((i, e));
            }
          }
        }
      };
      std::thread::scope(|scope| -> Result<()> {
        let mut handles = Vec::with_capacity(copiers);
        for _ in 0..copiers {
          let spawned = std::thread::Builder::new().name("rustflower-copier".to_string()).spawn_scoped(scope, || {
            decompiler_context::set_current_context(Some(context.clone()));
            copy();
            decompiler_context::set_current_context(None);
          });
          match spawned {
            Ok(handle) => handles.push(handle),
            Err(e) => {
              decompiler_context::log(&format!("Entries are copied on fewer threads: {}", e), Severity::Info);
              break;
            }
          }
        }
        // without a thread of their own the entries are copied here
        if handles.is_empty() {
          copy();
        }
        let decompiled = self.decompile_unit(ctx, &mut to_dump, &class_entries, low_memory, Some(shared), None);
        let mut copied = Ok(());
        for handle in handles {
          if handle.join().is_err() {
            copied = Err(DecompError::illegal_state("a thread copying the entries failed"));
          }
        }
        decompiled.and(copied)
      })?;
      if let Some((_, e)) = copy_error.into_inner().ok().flatten() {
        return Err(e);
      }
    } else {
      self.decompile_unit(ctx, &mut to_dump, &class_entries, low_memory, None, Some(&mut *sink))?;
    }

    sink.close()
  }

  /// Decompiles the classes of a unit and saves those not saved with their batch: to a sink that
  /// saves every class on its own (`shared_sink`, from any thread), or to one that gets the classes
  /// in order (`own_sink`, this thread only).
  fn decompile_unit(
    &self,
    ctx: &mut Ctx,
    to_dump: &mut [ClassContext],
    class_entries: &ClassEntries,
    low_memory: bool,
    shared_sink: Option<&dyn OutputSink>,
    mut own_sink: Option<&mut dyn OutputSink>,
  ) -> Result<()> {
    match self.batch_plan(ctx, to_dump)? {
      Some(mut plan) => {
        if shared_sink.is_some() {
          plan.overlap_class_saves();
        }
        if low_memory {
          self.drop_classes(ctx, to_dump, class_entries)?;
        }
        self.decompile_batches(ctx, to_dump, &plan, shared_sink, own_sink.as_mut().map(|s| &mut **s as &mut dyn OutputSink), class_entries, low_memory)?
      }
      None => {
        // the classes were pre-loaded without what only their own decompilation reads
        if low_memory {
          self.read_classes_in_full(ctx, to_dump)?;
        }
        decompile_classes(&self.class_processor, ctx, to_dump)?
      }
    }

    // write to file (the classes that were not saved with their batch)
    let threads = parallel::worker_count();
    match (shared_sink, own_sink) {
      (Some(sink), _) if threads > 1 => save_classes_concurrently(threads, sink, to_dump)?,
      (Some(sink), _) => {
        for cls in to_dump.iter() {
          if let Some(content) = &cls.class_content {
            sink.accept_class_shared(&cls.cl.qualified_name, &cls.entry_name, content, cls.mapping.as_deref())?;
          }
        }
      }
      (None, Some(sink)) => {
        for cls in to_dump.iter() {
          if let Some(content) = &cls.class_content {
            sink.accept_class(&cls.cl.qualified_name, &cls.entry_name, content, cls.mapping.as_deref())?;
          }
        }
      }
      (None, None) => {}
    }
    Ok(())
  }

  /// Drops the classes of the unit while they are decompiled in batches (`LOW_MEMORY`): the
  /// registry does not have them any more (see [`StructContext::hide_class`]), the class tree and
  /// the classes to dump get stubs (see [`StructClass::stub`]). Every batch reads its classes
  /// again (see [`enter_batch_classes`]); the classes of other batches are unknown to it, as
  /// classes of missing libraries are, but for the outlines of the super types: what decides the
  /// names and modifiers in the code of their subclasses (see
  /// [`crate::structs::struct_class::ClassOutline`]).
  fn drop_classes(&self, ctx: &mut Ctx, to_dump: &mut [ClassContext], class_entries: &ClassEntries) -> Result<()> {
    let dump_index: HashMap<String, usize> = to_dump.iter().enumerate().map(|(i, c)| (c.cl.qualified_name.clone(), i)).collect();
    let mut super_types: HashSet<String> = HashSet::new();
    for node in &ctx.nodes {
      let cs = &node.class_struct;
      for name in cs.super_class_name().into_iter().chain(cs.get_interface_names().iter().map(String::as_str)) {
        if !super_types.contains(name) {
          super_types.insert(name.to_string());
        }
      }
    }
    let mut stubs: HashMap<String, Arc<StructClass>> = HashMap::with_capacity(ctx.nodes.len());
    for i in 0..ctx.nodes.len() {
      let id = NodeId(i as u32);
      let node = ctx.node(id)?;
      let cs = &node.class_struct;
      if cs.is_stub() || class_entries.entry(&cs.qualified_name).is_none() {
        continue;
      }
      let s = match stubs.get(&cs.qualified_name) {
        Some(s) => Arc::clone(s),
        None => {
          // all holders of the structure get the stub at once: the structure is freed before the
          // next class is dropped (the lambda nodes of a class share its structure)
          let s = Arc::new(cs.stub());
          let name = cs.qualified_name.clone();
          let outline = super_types.contains(&name).then(|| cs.outline());
          let lambdas: Vec<NodeId> =
            node.nested.iter().copied().filter(|n| ctx.node(*n).map(|c| Arc::ptr_eq(&c.class_struct, cs)).unwrap_or(false)).collect();
          for l in lambdas {
            ctx.node_mut(l)?.class_struct = Arc::clone(&s);
          }
          if let Some(c) = dump_index.get(&name).and_then(|i| to_dump.get_mut(*i)) {
            c.cl = Arc::clone(&s);
          }
          self.struct_context.hide_class(&name, outline);
          stubs.insert(name, Arc::clone(&s));
          s
        }
      };
      ctx.node_mut(id)?.class_struct = s;
    }
    self.struct_context.drop_unused_strings();
    Ok(())
  }

  /// With `LOW_MEMORY`, the classes decompiled without batches are read again in full first (they
  /// were pre-loaded without what only their own decompilation reads, see
  /// [`StructClass::create_lite`]): the registry, the class tree and the classes to dump get the
  /// full classes (of all own units: the classes of later units are seen as they are).
  fn read_classes_in_full(&self, ctx: &mut Ctx, to_dump: &mut [ClassContext]) -> Result<()> {
    let full = self.struct_context.read_lite_classes_in_full()?;
    if full.is_empty() {
      return Ok(());
    }
    for i in 0..ctx.nodes.len() {
      let id = NodeId(i as u32);
      let cs = &ctx.node(id)?.class_struct;
      if !cs.is_lite() {
        continue;
      }
      if let Some(f) = full.get(&cs.qualified_name) {
        let f = Arc::clone(f);
        ctx.node_mut(id)?.class_struct = f;
      }
    }
    for c in to_dump.iter_mut() {
      if c.cl.is_lite() {
        if let Some(f) = full.get(&c.cl.qualified_name) {
          c.cl = Arc::clone(f);
        }
      }
    }
    Ok(())
  }

  /// The batches for decompiling `to_dump` in contexts of their own (see [`parallel`]) and the
  /// number of threads for them, or `None` to decompile all of it in the given context.
  fn batch_plan(&self, ctx: &Ctx, to_dump: &[ClassContext]) -> Result<Option<BatchPlan>> {
    let threads = parallel::worker_count().max(1);
    if to_dump.len() < 2 {
      return Ok(None);
    }
    // the state of the classes of other units stays in the shared context, where the classes of
    // later units can see it: only a single unit is decompiled in separate contexts
    if self.struct_context.units().iter().filter(|u| u.own).count() != 1 {
      return Ok(None);
    }
    // plugin languages (Kotlin) keep data on the shared class structures: it is created for all
    // classes first (parsing the Kotlin metadata, which depends on the class only; see `parallel`)
    let specs: Vec<Option<Arc<crate::api::plugin::LanguageSpec>>> = ctx.nodes.iter().map(|n| crate::api::plugin::language_spec(&n.class_struct)).collect();
    let shares_state = |node: NodeId, name: &str, descriptor: &str| -> bool {
      match (specs.get(node.idx()).and_then(|s| s.as_ref()), ctx.nodes.get(node.idx())) {
        (Some(spec), Some(n)) => spec.chooser.shares_processing_state(&n.class_struct, name, descriptor),
        _ => false,
      }
    };
    let roots: Vec<Option<NodeId>> = to_dump.iter().map(|c| ctx.class_node(&c.cl.qualified_name)).collect();
    let groups = parallel::independent_groups(ctx, &roots, &shares_state)?;
    if groups.len() < 2 {
      return Ok(None);
    }
    let weights = class_weights(ctx, &roots)?;
    // the largest group is the critical path: more threads than twice the number of such groups
    // the work fills cannot finish sooner, they only cost memory (every thread has a context)
    let group_weight = |g: &Vec<usize>| -> u64 { g.iter().map(|i| weights.get(*i).copied().unwrap_or(1)).sum() };
    let total: u64 = groups.iter().map(group_weight).sum();
    let largest: u64 = groups.iter().map(group_weight).max().unwrap_or(1).max(1);
    let useful = usize::try_from(total.div_ceil(largest).saturating_mul(2)).unwrap_or(usize::MAX).max(2);
    let threads = if threads > 1 { threads.min(useful) } else { 1 };
    // every group is a batch of its own: a batch holds the decompiled code of its classes until it
    // has written them (the heaviest batches come first, the threads take the next one when free)
    let count = groups.len();
    let batches = parallel::batches(groups, &weights, count);
    if batches.len() < 2 {
      return Ok(None);
    }
    Ok(Some(BatchPlan { threads, batches, weights }))
  }

  /// Decompiles every batch of classes in a fresh context of its own, on the worker threads of
  /// the plan (or on this thread, one batch after the other). A sink that saves every class on
  /// its own gets the classes of a batch as soon as they are decompiled; any other sink gets
  /// every class (on this thread, in the order of the entries) as soon as it and all classes
  /// before it are decompiled.
  fn decompile_batches(
    &self,
    ctx: &Ctx,
    to_dump: &mut [ClassContext],
    plan: &BatchPlan,
    shared_sink: Option<&dyn OutputSink>,
    mut own_sink: Option<&mut dyn OutputSink>,
    class_entries: &ClassEntries,
    low_memory: bool,
  ) -> Result<()> {
    let classes: Vec<(Arc<StructClass>, String)> = to_dump.iter().map(|c| (c.cl.clone(), c.entry_name.clone())).collect();
    let struct_context = &*self.struct_context;
    let (nodes, map_root_classes) = (&ctx.nodes, &ctx.map_root_classes);
    let class_processor = &self.class_processor;
    let save_now = shared_sink.is_some();
    // a sink that saves every class on its own is used by the workers (on one thread: by a thread
    // that saves the classes meanwhile, see below), any other one by this thread only (it gets the
    // classes in order, see below)
    let save_in_worker = save_now && plan.threads > 1;

    // With `LOW_MEMORY`, a batch finds only the class nodes of its own class trees by name: the
    // classes of other batches are unknown to it like the classes of missing libraries (their
    // nodes have stubs). The names of the nodes by their top-level node, and the top-level node
    // of every class:
    let mut tree_names: HashMap<NodeId, Vec<(String, NodeId)>> = HashMap::new();
    let mut class_trees: Vec<Option<NodeId>> = Vec::new();
    if low_memory {
      for (name, id) in map_root_classes.iter() {
        tree_names.entry(ctx.top_level_node(*id)?).or_default().push((name.clone(), *id));
      }
      for (cl, _) in &classes {
        class_trees.push(match map_root_classes.get(&cl.qualified_name) {
          Some(id) => Some(ctx.top_level_node(*id)?),
          None => None,
        });
      }
    }
    // every thread decompiles its batches in a context of its own, which is reset after a batch
    // (as fresh as a new context of the class tree)
    let init = || Ctx::with_class_tree(nodes, map_root_classes);
    let work = |batch_ctx: &mut Ctx, batch: &[usize]| -> Result<Vec<BatchResult>> {
      // the classes of the batch, read again (the class tree has stubs)
      let full = if low_memory {
        let mut names: HashMap<String, NodeId> = HashMap::new();
        for top in batch.iter().filter_map(|i| class_trees.get(*i).copied().flatten()) {
          if let Some(tree) = tree_names.get(&top) {
            names.extend(tree.iter().cloned());
          }
        }
        batch_ctx.map_root_classes = Arc::new(names);
        let roots = batch.iter().filter_map(|i| classes.get(*i)).map(|(cl, _)| cl.qualified_name.as_str());
        match enter_batch_classes(struct_context, batch_ctx, roots, class_entries) {
          Ok(f) => f,
          Err(e) => {
            batch_ctx.reset_to_class_tree(nodes, map_root_classes);
            return Err(e);
          }
        }
      } else {
        HashMap::new()
      };
      let mut items = Vec::with_capacity(batch.len());
      for i in batch {
        let (cl, entry_name) = classes.get(*i).ok_or_else(|| DecompError::index(format!("class index {} out of bounds", i)))?;
        // with `LOW_MEMORY` the class read again
        let cl = full.get(&cl.qualified_name).unwrap_or(cl);
        items.push(ClassContext { cl: cl.clone(), entry_name: entry_name.clone(), pending_error: None, class_content: None, mapping: None });
      }
      let scope = FullClassesScope::enter(full);
      let decompiled = decompile_classes(class_processor, batch_ctx, &mut items);
      batch_ctx.reset_to_class_tree(nodes, map_root_classes);
      drop(scope);
      release_thread_spares();
      decompiled?;
      let mut results = Vec::with_capacity(items.len());
      for (index, item) in batch.iter().copied().zip(items) {
        let mut result = BatchResult { index, content: item.class_content, mapping: item.mapping, save_error: None };
        if save_in_worker {
          if let Some(content) = result.content.take() {
            result.save_error = match shared_sink {
              Some(s) => s.accept_class_shared(&item.cl.qualified_name, &item.entry_name, &content, result.mapping.as_deref()).err(),
              None => None,
            };
          }
        }
        results.push(result);
      }
      Ok(results)
    };

    // The results of the batches as they are done. A sink that does not save its classes on its
    // own gets them in the order of the entries: every class is saved (and its text dropped) as
    // soon as the classes before it are done, instead of keeping the text of all classes until
    // all are decompiled. The classes and the order they are saved in are the same.
    let mut first_error: Option<(usize, DecompError)> = None;
    let mut done = vec![false; to_dump.len()];
    let mut next_to_save = 0usize;
    let mut consume = |batch_results: Vec<BatchResult>| -> Result<()> {
      for result in batch_results {
        // the first class (in their order) that could not be saved is the error of the unit
        if let Some(e) = result.save_error {
          if first_error.as_ref().is_none_or(|(i, _)| result.index < *i) {
            first_error = Some((result.index, e));
          }
        }
        if let Some(c) = to_dump.get_mut(result.index) {
          c.class_content = result.content;
          c.mapping = result.mapping;
        }
        if let Some(d) = done.get_mut(result.index) {
          *d = true;
        }
      }
      if let Some(sink) = own_sink.as_deref_mut() {
        while done.get(next_to_save).copied().unwrap_or(false) {
          if let Some(c) = to_dump.get_mut(next_to_save) {
            if let Some(content) = c.class_content.take() {
              sink.accept_class(&c.cl.qualified_name, &c.entry_name, &content, c.mapping.as_deref())?;
            }
          }
          next_to_save += 1;
        }
      }
      Ok(())
    };

    // On one thread, the classes of a sink that saves them in order are decompiled in about that
    // order (see `in_save_order`); several threads take the heaviest batches first, whose
    // working memory is far larger than the texts that wait to be saved. (Each batch is
    // decompiled in a fresh context: the order does not change the classes.)
    let save_order;
    let batches: &[Vec<usize>] = if save_now || plan.threads > 1 {
      &plan.batches
    } else {
      save_order = plan.in_save_order();
      &save_order
    };
    if plan.threads > 1 {
      parallel::run(plan.threads, batches, &self.context, init, work, &mut consume)?;
    } else if let (true, Some(sink)) = (save_now, shared_sink) {
      // one batch after the other, while the classes done are saved on a thread of their own
      let failed = AtomicBool::new(false);
      let save_error: Mutex<Option<(usize, DecompError)>> = Mutex::new(None);
      let record_error = |index: usize, e: DecompError| {
        failed.store(true, Ordering::Relaxed);
        if let Ok(mut first) = save_error.lock() {
          if first.as_ref().is_none_or(|(i, _)| index < *i) {
            *first = Some((index, e));
          }
        }
      };
      let save = |index: usize, content: &str, mapping: Option<&[i32]>| {
        let res = match classes.get(index) {
          Some((cl, entry_name)) => sink.accept_class_shared(&cl.qualified_name, entry_name, content, mapping),
          None => Err(DecompError::index(format!("class index {} out of bounds", index))),
        };
        if let Err(e) = res {
          record_error(index, e);
        }
      };
      let context = &self.context;
      std::thread::scope(|scope| -> Result<()> {
        let (queue, saves) = std::sync::mpsc::sync_channel::<(usize, String, Option<Vec<i32>>)>(SAVE_QUEUE);
        let saver = std::thread::Builder::new().name("rustflower-saver".to_string()).spawn_scoped(scope, || {
          decompiler_context::set_current_context(Some(context.clone()));
          for (index, content, mapping) in saves {
            // after a class could not be saved, the others are not saved
            if !failed.load(Ordering::Relaxed) {
              save(index, &content, mapping.as_deref());
            }
          }
          decompiler_context::set_current_context(None);
        });
        // without the thread the classes are saved here
        let queue = match saver {
          Ok(_) => Some(queue),
          Err(e) => {
            decompiler_context::log(&format!("Classes are saved on the decompiling thread: {}", e), Severity::Info);
            None
          }
        };
        let mut batch_ctx = init();
        for batch in batches {
          // a class that cannot be saved ends the decompilation
          if failed.load(Ordering::Relaxed) {
            break;
          }
          let mut batch_results = work(&mut batch_ctx, batch)?;
          for result in batch_results.iter_mut() {
            if let Some(content) = result.content.take() {
              let mapping = result.mapping.take();
              match &queue {
                Some(q) => {
                  if q.send((result.index, content, mapping)).is_err() {
                    record_error(result.index, DecompError::illegal_state("the thread saving the classes ended"));
                  }
                }
                None => save(result.index, &content, mapping.as_deref()),
              }
            }
          }
          consume(batch_results)?;
        }
        // (the saver ends when the queue is closed: the scope waits for it)
        drop(queue);
        Ok(())
      })?;
      if let Some((index, e)) = save_error.into_inner().ok().flatten() {
        if first_error.as_ref().is_none_or(|(i, _)| index < *i) {
          first_error = Some((index, e));
        }
      }
    } else {
      // one batch after the other
      let mut batch_ctx = init();
      for batch in batches {
        let batch_results = work(&mut batch_ctx, batch)?;
        // a class that cannot be saved ends the decompilation
        let failed = batch_results.iter().position(|r| r.save_error.is_some());
        consume(batch_results)?;
        if failed.is_some() {
          break;
        }
      }
    }

    match first_error {
      Some((_, e)) => Err(e),
      None => Ok(()),
    }
  }
}

/// Reads the classes of a batch again (the classes `roots` and the classes in their trees, see
/// [`Fernflower::drop_classes`]) and gives them to the nodes of the batch context (the caller
/// makes them the classes this thread finds by name, see [`FullClassesScope`]). A class that
/// cannot be read again keeps its stub (it has no methods: they are not decompiled).
fn enter_batch_classes<'a>(
  struct_context: &StructContext,
  batch_ctx: &mut Ctx,
  roots: impl Iterator<Item = &'a str>,
  class_entries: &ClassEntries,
) -> Result<HashMap<String, Arc<StructClass>>> {
  let mut full: HashMap<String, Arc<StructClass>> = HashMap::new();
  // the classes read again by the names of their entries, where these are not their names
  let mut entry_names: Vec<(String, Arc<StructClass>)> = Vec::new();
  let mut changed: Vec<NodeId> = Vec::new();
  let mut stack: Vec<NodeId> = roots.filter_map(|name| batch_ctx.class_node(name)).collect();
  let mut visited: HashSet<NodeId> = HashSet::new();
  while let Some(id) = stack.pop() {
    if !visited.insert(id) {
      continue;
    }
    let node = batch_ctx.node(id)?;
    stack.extend(node.nested.iter().copied());
    let cs = &node.class_struct;
    if !cs.is_stub() {
      continue;
    }
    changed.push(id);
    if full.contains_key(&cs.qualified_name) {
      continue;
    }
    let Some(entry) = class_entries.entry(&cs.qualified_name) else { continue };
    match struct_context.load_full(entry, &cs.qualified_name) {
      Ok(f) => {
        if entry != cs.qualified_name.as_str() {
          entry_names.push((entry.to_string(), Arc::clone(&f)));
        }
        full.insert(cs.qualified_name.clone(), f);
      }
      Err(e) => {
        if e.is_cancelled() {
          return Err(e);
        }
        decompiler_context::log_err(&format!("Failed to read class {} again", cs.qualified_name), Severity::Error, &e);
      }
    }
  }
  for id in &changed {
    let name = batch_ctx.node(*id)?.class_struct.qualified_name.clone();
    if let Some(f) = full.get(&name) {
      batch_ctx.node_mut(*id)?.class_struct = Arc::clone(f);
    }
  }
  // a class not at the place of its name (a renamed one) is also found by the name of its entry,
  // as the registry finds it without `LOW_MEMORY` (see `StructContext::hide_class`)
  for (entry, f) in entry_names {
    full.entry(entry).or_insert(f);
  }
  Ok(full)
}

/// The entries of the classes of a unit by the names of the classes (`LOW_MEMORY`): the name of a
/// class is the name of its entry, except for the classes in other places (only those are kept).
#[derive(Default)]
struct ClassEntries {
  moved: HashMap<String, String>,
  /// names of classes with several entries (they are kept)
  ambiguous: HashSet<String>,
  names: HashSet<String>,
}

impl ClassEntries {
  fn add(&mut self, name: &str, entry: &str) {
    if !self.names.insert(name.to_string()) {
      self.ambiguous.insert(name.to_string());
    }
    if name != entry {
      self.moved.entry(name.to_string()).or_insert_with(|| entry.to_string());
    }
  }

  /// The entry of the class, `None` for a class of no entry or of several.
  fn entry<'a>(&'a self, name: &'a str) -> Option<&'a str> {
    if !self.names.contains(name) || self.ambiguous.contains(name) {
      return None;
    }
    Some(self.moved.get(name).map(String::as_str).unwrap_or(name))
  }
}

/// Frees the buffers the decompiler keeps for reuse on the current thread (they are reused while
/// one batch of classes is decompiled, not kept by idle threads).
fn release_thread_spares() {
  crate::modules::decompiler::flow::direct_graph::release_spares();
  crate::modules::decompiler::flow::flatten_statements_helper::release_spares();
  crate::modules::decompiler::sforms::sforms_constructor::release_spares();
  crate::modules::decompiler::vars::var_versions_graph::release_spares();
  crate::modules::decompiler::stack_vars_processor::release_scratch();
  crate::structs::gen::var_type::release_parsed_signatures();
}

/// The batches a unit is decompiled in and the number of threads for them.
struct BatchPlan {
  threads: usize,
  /// the heaviest first
  batches: Vec<Vec<usize>>,
  /// the weight of every class (see [`class_weights`])
  weights: Vec<u64>,
}

impl BatchPlan {
  /// When each worker saves its own files, overlap the first writes with
  /// processing the heaviest classes. Only move independent, single-class
  /// batches with no method code. Never split a group or delay the first batch.
  fn overlap_class_saves(&mut self) {
    if self.threads < 2 || self.batches.len() <= self.threads {
      return;
    }
    let early = self.threads.div_ceil(2);
    let Some(rest) = self.batches.get_mut(early..) else { return };
    let empty = rest.iter().rev().take(self.threads).take_while(|batch| {
      matches!(batch.as_slice(), [i] if self.weights.get(*i) == Some(&1))
    }).count();
    if empty > 0 && empty < rest.len() {
      rest.rotate_right(empty);
    }
  }

  /// The batches in the order they are decompiled on one thread for a sink that gets the classes
  /// in the order of the entries: the heavy ones first (heaviest first: they need the most memory
  /// while they are processed, best while little else is loaded), then the others in the order
  /// of their classes, so that every class can be saved soon after it is decompiled. A light
  /// batch is lighter than an eighth of the heaviest one.
  fn in_save_order(&self) -> Vec<Vec<usize>> {
    let weight = |b: &Vec<usize>| -> u64 { b.iter().map(|i| self.weights.get(*i).copied().unwrap_or(1)).sum() };
    let heaviest = self.batches.iter().map(weight).max().unwrap_or(0);
    let heavy = (heaviest / 8).max(1);
    let mut order = self.batches.clone();
    let light = order.iter().position(|b| weight(b) < heavy).unwrap_or(order.len());
    if let Some(rest) = order.get_mut(light..) {
      rest.sort_by_key(|b| b.first().copied());
    }
    order
  }
}

/// A decompiled class of a batch (by its index in the unit): its text unless the sink has it
/// already.
/// Classes done that may wait for the thread that saves them (on one thread, see
/// `Fernflower::decompile_batches`): the decompilation waits when they are not saved as fast.
const SAVE_QUEUE: usize = 16;

/// The threads copying the non-class entries of a unit to a directory while its classes are
/// decompiled on several threads.
const COPIERS: usize = 8;

struct BatchResult {
  index: usize,
  content: Option<String>,
  mapping: Option<Vec<i32>>,
  save_error: Option<DecompError>,
}

/// Size of the code of each top-level class and its nested classes (the cost estimate for
/// balancing the batches).
fn class_weights(ctx: &Ctx, roots: &[Option<NodeId>]) -> Result<Vec<u64>> {
  let mut by_root: HashMap<NodeId, u64> = HashMap::new();
  for i in 0..ctx.nodes.len() {
    let node = NodeId(i as u32);
    let top = ctx.top_level_node(node)?;
    let size: u64 = ctx.node(node)?.class_struct.get_methods().iter().map(|m| m.code_size() as u64).sum();
    *by_root.entry(top).or_insert(0) += size;
  }
  Ok(roots.iter().map(|r| r.and_then(|r| by_root.get(&r).copied()).unwrap_or(0) + 1).collect())
}

/// Decompiles the classes in their order: all of them are processed, then all are written
/// (`ContextUnit.save`).
fn decompile_classes(class_processor: &ClassesProcessor, ctx: &mut Ctx, classes: &mut [ClassContext]) -> Result<()> {
  process_classes(class_processor, ctx, classes)?;
  // the writer rebuilds the graphs it needs from the statement trees: dropping the caches frees
  // the graphs and everything only they still referenced
  ctx.drop_method_graphs();
  ctx.compact_all_arenas()?;
  // the writer reads of the basic blocks only their first and last instructions
  ctx.keep_block_ends();
  write_classes(class_processor, ctx, classes)
}

/// The processing part of [`decompile_classes`] (all classes are processed before any is written).
fn process_classes(class_processor: &ClassesProcessor, ctx: &mut Ctx, classes: &mut [ClassContext]) -> Result<()> {
  // pre-process
  for class_ctx in classes.iter_mut() {
    if let Err(thr) = class_processor.process_class(ctx, &class_ctx.cl) {
      if thr.is_cancelled() {
        return Err(thr);
      }
      decompiler_context::log_err(&format!("Class {} couldn't be fully decompiled.", class_ctx.cl.qualified_name), Severity::Warn, &thr);
      class_ctx.pending_error = Some(thr);
    }
  }
  Ok(())
}

/// The writing part of [`decompile_classes`].
fn write_classes(class_processor: &ClassesProcessor, ctx: &mut Ctx, classes: &mut [ClassContext]) -> Result<()> {
  // emit
  for class_ctx in classes.iter_mut() {
    if let Some(err) = class_ctx.pending_error.take() {
      if decompiler_context::get_option(prefs::PROPAGATE_CLASS_ERRORS) {
        return Err(err);
      }
      let mut buf = TextBuffer::new();
      class_writer::write_exception(&mut buf, &err);
      class_ctx.class_content = Some(buf.convert_to_string());
      continue;
    }

    class_ctx.class_content = class_content(class_processor, ctx, &class_ctx.cl)?;
    if decompiler_context::get_option(prefs::BYTECODE_SOURCE_MAPPING) {
      class_ctx.mapping = Some(ctx.mapper.get_original_lines_mapping());
    }
  }
  Ok(())
}

/// `getClassContent(cl)`
fn class_content(class_processor: &ClassesProcessor, ctx: &mut Ctx, cl: &Arc<StructClass>) -> Result<Option<String>> {
  let mut buffer = TextBuffer::with_capacity(AVERAGE_CLASS_SIZE);
  let res = (|| -> Result<String> {
    buffer.append(&decompiler_context::get_property_str(prefs::BANNER));
    class_processor.write_class(ctx, cl, &mut buffer)?;

    if decompiler_context::get_option(prefs::DUMP_TEXT_TOKENS) {
      let sep = buffer.line_separator();
      let mut visitor = TextTokenDumpVisitor::new(&sep);
      buffer.visit_tokens(&mut visitor);
      let text = visitor.text;
      buffer.append(&text);
    }

    Ok(buffer.convert_to_string())
  })();

  match res {
    Ok(s) => Ok(Some(s)),
    Err(t) => {
      decompiler_context::log_err(&format!("Class {} couldn't be fully decompiled.", cl.qualified_name), Severity::Warn, &t);
      if decompiler_context::get_option(prefs::PROPAGATE_CLASS_ERRORS) {
        Err(t)
      } else if decompiler_context::get_option(prefs::DUMP_EXCEPTION_ON_ERROR) {
        // on the first line why (a `*/` in a message would end the comment)
        let mut lines: Vec<String> = vec!["/*".to_string()];
        lines.extend(class_writer::error_comment_lines("$VF: Unable to decompile class", Some(&t)).into_iter().map(|l| l.replace("*/", "* /")));
        lines.push("*/".to_string());
        Ok(Some(lines.join(decompiler_context::get_new_line_separator())))
      } else {
        Ok(None)
      }
    }
  }
}

/// `StructContext.addSpace(file, isOwn)`: a context source for a file or directory.
/// `Fernflower.loadHelper(className, logger)`: renamer classes are JVM classes that a native build cannot
/// load (use [`Fernflower::set_identifier_renamer`] instead); like a failed load in Java this falls back
/// to the default renamer.
fn load_helper(class_name: Option<&str>, logger: &dyn Logger) -> Arc<dyn IdentifierRenamer> {
  if let Some(class_name) = class_name {
    logger.write_message_err(
      &format!("Cannot load renamer '{}'", class_name),
      Severity::Warn,
      &DecompError::unsupported("loading renamer classes is not supported, use Fernflower::set_identifier_renamer"),
    );
  }
  Arc::new(ConverterHelper::new())
}

pub fn open_source(file: &Path) -> Result<Arc<dyn ContextSource>> {
  if file.is_dir() {
    Ok(Arc::new(source::DirectoryContextSource::new(file)))
  } else if source::is_jar_file(file) {
    Ok(Arc::new(source::JarContextSource::new(file)?))
  } else {
    Ok(Arc::new(source::SingleFileContextSource::new(file)?))
  }
}

/// Saves the decompiled classes on `threads` threads, for sinks that save every class on its own
/// ([`OutputSink::concurrent_classes`]). A failure is reported like the sequential saving reports
/// it: the error of the first class (in order) that could not be saved.
fn save_classes_concurrently(threads: usize, sink: &dyn crate::fernflower::extern_::result_saver::OutputSink, classes: &[ClassContext]) -> Result<()> {
  let context = decompiler_context::current();
  let next = std::sync::atomic::AtomicUsize::new(0);
  let errors: std::sync::Mutex<Vec<(usize, DecompError)>> = std::sync::Mutex::new(Vec::new());
  let record = |index: usize, e: DecompError| {
    if let Ok(mut errs) = errors.lock() {
      errs.push((index, e));
    }
  };
  std::thread::scope(|scope| {
    for _ in 0..threads.min(classes.len()).max(1) {
      let spawned = std::thread::Builder::new().name("rustflower-io".to_string()).spawn_scoped(scope, || {
        decompiler_context::set_current_context(context.clone());
        loop {
          let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
          let cls = match classes.get(i) {
            Some(c) => c,
            None => break,
          };
          if let Some(content) = &cls.class_content {
            if let Err(e) = sink.accept_class_shared(&cls.cl.qualified_name, &cls.entry_name, content, cls.mapping.as_deref()) {
              record(i, e);
            }
          }
        }
        decompiler_context::set_current_context(None);
      });
      if let Err(e) = spawned {
        record(usize::MAX, DecompError::from(e));
      }
    }
  });
  let mut errors = errors.into_inner().map_err(|_| DecompError::illegal_state("a saving thread failed"))?;
  errors.sort_by_key(|(i, _)| *i);
  match errors.into_iter().next() {
    Some((_, e)) => Err(e),
    None => Ok(()),
  }
}
