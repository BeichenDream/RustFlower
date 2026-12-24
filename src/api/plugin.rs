//! Plugin API: passes, language specifications and the plugin registry
//! (`api.plugin`, `api.java` and `main.plugins.PluginContext`).

use foldhash::HashMap;
use std::sync::{Arc, RwLock};

use crate::code::cfg::control_flow_graph::ControlFlowGraph;
use crate::error::{DecompError, Result};
use crate::fernflower::extern_::variable_naming::VariableNamingFactory;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, NodeId, StatId, VarProcId, WrapperId};
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::struct_class::{StructClass, StructField, StructMethod};
use crate::util::text_buffer::TextBuffer;

/// `JavaPassLocation`: where a Java pass runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JavaPassLocation {
  /// Runs after the CFG has been constructed, and no refinement steps have taken place.
  CfgConstruction,
  /// Runs just before the CFG has been parsed into a statement.
  CfgPreStatement,
  /// Runs before most resugaring passes run in the main loop.
  BeforeMain,
  /// Runs during the loop statement resugaring loop. Returning true restarts the loop.
  InLoopDecomp,
  /// Runs during the main loop, after labels have been resolved. Returning true restarts the loop.
  MainLoop,
  /// Runs after the main loop has finished, before variable definitions have been resolved.
  AfterMain,
  /// Runs at the last moment to make changes to the decompiled code, after variable definitions have been resolved.
  AtEnd,
  /// Runs right before the class is written.
  LateProcessing,
}

impl JavaPassLocation {
  pub fn is_loop(self) -> bool {
    matches!(self, JavaPassLocation::InLoopDecomp | JavaPassLocation::MainLoop)
  }
}

/// `ClassPassLocation`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClassPassLocation {
  BeforeProcessing,
  AfterProcessing,
  BeforeWriting,
}

/// `PassContext`: the decompiled code a pass works on.
pub struct PassContext<'a> {
  pub root: Option<StatId>,
  pub graph: Option<&'a mut ControlFlowGraph>,
  pub mt: Arc<StructMethod>,
  pub cl: Arc<StructClass>,
  pub var_proc: VarProcId,
  pub md: MethodDescriptor,
}

impl<'a> PassContext<'a> {
  pub fn root(&self) -> Result<StatId> {
    self.root.ok_or_else(|| DecompError::null("pass context without root statement"))
  }
}

/// `Pass`: runs on the decompiled code of a method and returns whether it changed anything.
pub trait Pass: Send + Sync {
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool>;
}

/// `Pass.NO_OP`
pub struct NoOpPass;

impl Pass for NoOpPass {
  fn run(&self, _ctx: &mut Ctx, _pctx: &mut PassContext<'_>) -> Result<bool> {
    Ok(false)
  }
}

/// `NamedPass`
#[derive(Clone)]
pub struct NamedPass {
  pub name: String,
  pub pass: Arc<dyn Pass>,
}

impl NamedPass {
  pub fn of(name: &str, pass: Arc<dyn Pass>) -> Self {
    NamedPass { name: name.to_string(), pass }
  }

  pub fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    self.pass.run(ctx, pctx)
  }
}

/// A pass from a closure (the lambda passes of the Java builders).
pub struct FnPass<F>(pub F);

impl<F> Pass for FnPass<F>
where
  F: Fn(&mut Ctx, &mut PassContext<'_>) -> Result<bool> + Send + Sync,
{
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    (self.0)(ctx, pctx)
  }
}

/// `ctx -> ...` as a pass.
pub fn pass<F>(f: F) -> Arc<dyn Pass>
where
  F: Fn(&mut Ctx, &mut PassContext<'_>) -> Result<bool> + Send + Sync + 'static,
{
  Arc::new(FnPass(f))
}

/// `WrappedPass.of(consumer)`: runs the closure and reports a change.
pub fn wrapped_pass<F>(f: F) -> Arc<dyn Pass>
where
  F: Fn(&mut Ctx, &mut PassContext<'_>) -> Result<()> + Send + Sync + 'static,
{
  Arc::new(FnPass(move |ctx: &mut Ctx, pctx: &mut PassContext<'_>| {
    f(ctx, pctx)?;
    Ok(true)
  }))
}

/// `MainPassBuilder`: passes that run once, in order.
#[derive(Default)]
pub struct MainPassBuilder {
  passes: Vec<NamedPass>,
}

impl MainPassBuilder {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn add_pass(mut self, name: &str, pass: Arc<dyn Pass>) -> Self {
    self.passes.push(NamedPass::of(name, pass));
    self
  }

  pub fn build(self) -> Arc<dyn Pass> {
    Arc::new(MainCompiledPass { passes: self.passes })
  }
}

struct MainCompiledPass {
  passes: Vec<NamedPass>,
}

impl Pass for MainCompiledPass {
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    let mut res = false;
    for pass in &self.passes {
      res |= pass.run(ctx, pctx)?;
    }
    Ok(res)
  }
}

/// `LoopingPassBuilder`: passes that run in a loop, restarting when a looping pass changes the code.
pub struct LoopingPassBuilder {
  passes: Vec<(NamedPass, bool)>,
}

impl LoopingPassBuilder {
  pub fn new(_name: &str) -> Self {
    LoopingPassBuilder { passes: Vec::new() }
  }

  pub fn add_fallthrough_pass(mut self, name: &str, pass: Arc<dyn Pass>) -> Self {
    self.passes.push((NamedPass::of(name, pass), false));
    self
  }

  pub fn add_looping_pass(mut self, name: &str, pass: Arc<dyn Pass>) -> Self {
    self.passes.push((NamedPass::of(name, pass), true));
    self
  }

  pub fn build(self) -> Arc<dyn Pass> {
    Arc::new(LoopingCompiledPass { passes: self.passes })
  }
}

struct LoopingCompiledPass {
  passes: Vec<(NamedPass, bool)>,
}

impl Pass for LoopingCompiledPass {
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    loop {
      crate::fernflower::cancellation::check_canceled()?;
      let mut again = false;
      for (pass, looping) in &self.passes {
        if pass.run(ctx, pctx)? && *looping {
          again = true;
          break;
        }
      }
      if !again {
        break;
      }
    }

    // TODO: should this return if any passed?
    Ok(true)
  }
}

/// `ClassPass`
pub trait ClassPass: Send + Sync {
  fn run(&self, ctx: &mut Ctx, node: NodeId) -> Result<()>;
}

/// `JavaPassRegistrar`
#[derive(Default)]
pub struct JavaPassRegistrar {
  passes: HashMap<JavaPassLocation, Vec<NamedPass>>,
  class_passes: HashMap<ClassPassLocation, Vec<Arc<dyn ClassPass>>>,
}

impl JavaPassRegistrar {
  /// Registers a pass to be run at the given code location.
  pub fn register(&mut self, location: JavaPassLocation, pass: NamedPass) {
    self.passes.entry(location).or_default().push(pass);
  }

  pub fn register_class_pass(&mut self, location: ClassPassLocation, pass: Arc<dyn ClassPass>) {
    self.class_passes.entry(location).or_default().push(pass);
  }
}

/// `LanguageChooser`
pub trait LanguageChooser: Send + Sync {
  fn is_language(&self, cl: &StructClass) -> bool;

  /// Whether processing the classes of the language changes shared data of the method `name` /
  /// `descriptor` of `cl` (the plugin data of its structures) that the processing of the classes
  /// calling it reads. Parallel decompilation keeps the callers together with `cl` (see
  /// `fernflower::parallel`).
  fn shares_processing_state(&self, _cl: &StructClass, _name: &str, _descriptor: &str) -> bool {
    false
  }
}

/// `GraphParser`: turns the control flow graph of a method into a statement tree.
pub trait GraphParser: Send + Sync {
  fn create_statement(&self, ctx: &mut Ctx, graph: &mut ControlFlowGraph, mt: &Arc<StructMethod>) -> Result<StatId>;
}

/// `StatementWriter`: writes classes of a language.
pub trait StatementWriter: Send + Sync {
  fn write_class_header(&self, ctx: &mut Ctx, cl: &StructClass, buffer: &mut TextBuffer) -> Result<()>;
  fn write_class(&self, ctx: &mut Ctx, node: NodeId, buffer: &mut TextBuffer, indent: i32) -> Result<()>;
  fn write_field(&self, ctx: &mut Ctx, wrapper: WrapperId, cl: &StructClass, fd: &StructField, buffer: &mut TextBuffer, indent: i32) -> Result<()>;
  fn write_method(&self, ctx: &mut Ctx, node: NodeId, mt: &Arc<StructMethod>, method_index: usize, buffer: &mut TextBuffer, indent: i32) -> Result<bool>;
  fn ends_with_semicolon(&self, ctx: &Ctx, expr: ExprId) -> Result<bool>;
}

/// `LanguageSpec`: a custom decompilation process for a JVM language.
#[derive(Clone)]
pub struct LanguageSpec {
  pub name: String,
  pub chooser: Arc<dyn LanguageChooser>,
  pub graph_parser: Option<Arc<dyn GraphParser>>,
  pub writer: Arc<dyn StatementWriter>,
  pub pass: Arc<dyn Pass>,
  pub cfg_pass: Arc<dyn Pass>,
  pub root_processor: Option<Arc<dyn ClassPass>>,
  pub extension: String,
}

/// `PluginOptions`: plugin specific options (the documented option fields) and their defaults.
#[derive(Debug, Clone, Default)]
pub struct PluginOptions {
  pub defaults: Vec<(String, String)>,
  pub options: Vec<crate::fernflower::extern_::preferences::OptionInfo>,
}

/// `Plugin`
pub trait Plugin: Send + Sync {
  /// Unique id of the plugin (PascalCase by convention).
  fn id(&self) -> &str;

  /// Short description of the plugin.
  fn description(&self) -> &str;

  /// Called after plugins are constructed.
  fn initialize(&self) {}

  /// Called just before decompilation starts.
  fn before_decompile(&self) {}

  /// Called after decompilation is done and the context is cleared.
  fn close(&self) {}

  /// Adds passes to the Java decompilation.
  fn register_java_passes(&self, _registrar: &mut JavaPassRegistrar) {}

  /// A custom decompilation process for a language based on the JVM.
  fn get_language_spec(&self) -> Option<LanguageSpec> {
    None
  }

  fn get_plugin_options(&self) -> Option<PluginOptions> {
    None
  }

  fn get_renaming_factory(&self) -> Option<Arc<dyn VariableNamingFactory>> {
    None
  }
}

/// `PluginContext`
#[derive(Default)]
pub struct PluginContext {
  plugins: Vec<Arc<dyn Plugin>>,
  initialized: bool,
  passes: HashMap<JavaPassLocation, Vec<NamedPass>>,
  class_passes: HashMap<ClassPassLocation, Vec<Arc<dyn ClassPass>>>,
  /// language specs by plugin index
  language_specs: Vec<(usize, Arc<LanguageSpec>)>,
}

impl PluginContext {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn register_plugin(&mut self, plugin: Arc<dyn Plugin>) {
    self.plugins.push(plugin);
  }

  /// `initialize()`: registers passes and language specs, adds default plugin options to `props`.
  pub fn initialize(&mut self, props: &mut HashMap<String, String>) -> Result<()> {
    if self.initialized {
      return Ok(());
    }
    self.initialized = true;

    let mut registrar = JavaPassRegistrar::default();
    let mut ids: foldhash::HashSet<String> = <foldhash::HashSet<_> as foldhash::HashSetExt>::new();
    for (i, plugin) in self.plugins.iter().enumerate() {
      let id = plugin.id().to_string();
      if !ids.insert(id.clone()) {
        return Err(DecompError::illegal_state(format!("Duplicate plugin with id {}", id)));
      }
      plugin.initialize();
      plugin.register_java_passes(&mut registrar);
      if let Some(spec) = plugin.get_language_spec() {
        self.language_specs.push((i, Arc::new(spec)));
      }
      if let Some(opt) = plugin.get_plugin_options() {
        // Add default values
        for (k, v) in opt.defaults {
          props.entry(k).or_insert(v);
        }
      }
    }
    self.passes = registrar.passes;
    self.class_passes = registrar.class_passes;
    Ok(())
  }

  pub fn close(&self) {
    for plugin in &self.plugins {
      plugin.close();
    }
  }

  pub fn passes(&self, location: JavaPassLocation) -> Vec<NamedPass> {
    self.passes.get(&location).cloned().unwrap_or_default()
  }

  pub fn class_passes(&self, location: ClassPassLocation) -> Vec<Arc<dyn ClassPass>> {
    self.class_passes.get(&location).cloned().unwrap_or_default()
  }

  /// `getLanguageSpec(cl)`
  pub fn get_language_spec(&self, cl: &StructClass) -> Option<Arc<LanguageSpec>> {
    for (i, _) in self.plugins.iter().enumerate() {
      for (pi, spec) in &self.language_specs {
        if *pi == i && spec.chooser.is_language(cl) {
          return Some(spec.clone());
        }
      }
    }
    None
  }

  /// `getVariableRenamer()`
  pub fn get_variable_renamer(&self) -> Option<Arc<dyn VariableNamingFactory>> {
    self.plugins.iter().find_map(|p| p.get_renaming_factory())
  }

  pub fn plugins(&self) -> &[Arc<dyn Plugin>] {
    &self.plugins
  }
}

/// Shared plugin registry of a decompilation run.
pub type SharedPluginContext = Arc<RwLock<PluginContext>>;

fn current_plugins() -> Option<SharedPluginContext> {
  crate::fernflower::decompiler_context::current().map(|c| c.plugin_context.clone())
}

/// `PluginContext.getCurrentContext().runPasses(location, ctx)`: returns whether any (looping) pass changed the code.
pub fn run_passes(ctx: &mut Ctx, location: JavaPassLocation, pctx: &mut PassContext<'_>) -> Result<bool> {
  let passes = match current_plugins() {
    Some(p) => p.read().map(|p| p.passes(location)).unwrap_or_default(),
    None => return Ok(false),
  };
  for pass in passes {
    crate::fernflower::cancellation::check_canceled()?;
    if pass.run(ctx, pctx)? && location.is_loop() {
      return Ok(true);
    }
  }
  Ok(false)
}

/// `PluginContext.getCurrentContext().runClassPasses(location, node)`
pub fn run_class_passes(ctx: &mut Ctx, location: ClassPassLocation, node: NodeId) -> Result<()> {
  let passes = match current_plugins() {
    Some(p) => p.read().map(|p| p.class_passes(location)).unwrap_or_default(),
    None => return Ok(()),
  };
  for pass in passes {
    pass.run(ctx, node)?;
  }
  Ok(())
}

/// `PluginContext.getCurrentContext().getLanguageSpec(cl)`
pub fn language_spec(cl: &StructClass) -> Option<Arc<LanguageSpec>> {
  current_plugins().and_then(|p| p.read().ok().and_then(|p| p.get_language_spec(cl)))
}
