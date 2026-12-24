//! The processing context passed to all decompiler passes.
//!
//! It owns the arena of the top-level class currently being processed and all class-level
//! bookkeeping (class nodes, wrappers, method wrappers, variable processors, counters) as
//! well as the "current" class / method that the Java implementation keeps in thread-local
//! context properties.

use foldhash::{HashMap, HashMapExt};
use std::sync::Arc;

use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::ClassNode;
use crate::fernflower::collectors::bytecode_source_mapper::BytecodeSourceMapper;
use crate::fernflower::collectors::counter_container::{self as cc, CounterContainer};
use crate::fernflower::collectors::import_collector::ImportCollector;
use crate::fernflower::extern_::variable_naming::{namer_key, IdentityRenamer, RenameInput, VariableNameProvider, VariableNamingFactory};
use crate::fernflower::rels::class_wrapper::ClassWrapper;
use crate::fernflower::rels::method_wrapper::MethodWrapper;
use crate::ir::{Arena, BlockId, CounterId, EdgeId, ExprId, MethodId, NodeId, StatId, VarProcId, WrapperId};
use crate::modules::decompiler::exps::{ExprKind, Exprent};
use crate::modules::decompiler::stat_edge::StatEdge;
use crate::modules::decompiler::stats::Statement;
use crate::modules::decompiler::vars::var_processor::VarProcessor;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::struct_class::{StructClass, StructMethod};
use crate::structs::gen::var_type::VarType;
use crate::code::cfg::basic_block::BasicBlock;

/// The per class part of the Java `DecompilerContext`.
#[derive(Default)]
pub struct ClassContextState {
  pub imports: ImportCollector,
  pub mapper: BytecodeSourceMapper,
  /// `counterContainer`
  pub counter: Option<CounterId>,
  pub cur: Current,
}

/// "Context properties" of the Java `DecompilerContext`.
#[derive(Debug, Clone, Default)]
pub struct Current {
  /// `CURRENT_CLASS`
  pub class: Option<Arc<StructClass>>,
  /// `CURRENT_CLASS_WRAPPER`
  pub wrapper: Option<WrapperId>,
  /// `CURRENT_CLASS_NODE`
  pub node: Option<NodeId>,
  /// `CURRENT_METHOD_WRAPPER`
  pub method: Option<MethodId>,
  /// `CURRENT_VAR_PROCESSOR` / `getVarProcessor()`
  pub var_processor: Option<VarProcId>,
}

pub struct Ctx {
  /// Arena of the top-level class being processed.
  pub arena: Arena,
  /// Root node owning the active arena.
  pub arena_owner: Option<NodeId>,
  /// Arenas of other top-level classes (kept for cross-class queries).
  pub stored_arenas: HashMap<NodeId, Arena>,
  /// The per class `DecompilerContext` state of other top-level classes: Java processes and
  /// writes every class in its own context (`DecompilerContext.startClass` and the `CURRENT_*`
  /// properties).
  pub stored_class_state: HashMap<NodeId, ClassContextState>,

  /// The class tree. The nodes are shared with the contexts made from this one
  /// ([`Ctx::with_class_tree`]) until they are changed (copy on write, see [`Ctx::node_mut`]).
  pub nodes: Vec<Arc<ClassNode>>,
  /// `mapRootClasses` (shared like the nodes)
  pub map_root_classes: Arc<HashMap<String, NodeId>>,
  /// Root classes added while `map_root_classes` is shared (the lambda classes of a batch): they
  /// do not copy the shared map.
  added_root_classes: HashMap<String, NodeId>,
  pub wrappers: Vec<ClassWrapper>,
  /// The wrappers by arena owner (`ClassWrapper.arena_owner`), in creation order: the compaction
  /// of an arena only looks at the wrappers of its owner.
  pub wrappers_by_owner: HashMap<NodeId, Vec<WrapperId>>,
  /// The class nodes that ever got a `super_invocation`.
  pub super_invocation_nodes: std::collections::BTreeSet<NodeId>,
  pub methods: Vec<MethodWrapper>,
  pub varprocs: Vec<VarProcessor>,
  pub counters: Vec<CounterContainer>,
  /// The active counter container (`DecompilerContext.getCounterContainer()`).
  pub counter: CounterId,

  pub cur: Current,
  pub imports: ImportCollector,
  pub mapper: BytecodeSourceMapper,
  /// `Exprent.inferredLambdaTypes`
  pub inferred_lambda_types: HashMap<String, VarType>,
  /// Recursion depth guard for deeply nested IR (a cell: read-only walks count too).
  depth: std::cell::Cell<u32>,
  /// `StructMethod.renamer`: per method variable name providers (by `namer_key`).
  pub variable_namers: HashMap<String, Box<dyn VariableNameProvider>>,
}

/// Maximum recursion depth of IR walks before giving up with an error (instead of
/// overflowing the native stack).
pub const MAX_DEPTH: u32 = 2000;

impl Ctx {
  /// A fresh context with a copy of the class tree `nodes` (in the state before any class was
  /// decompiled), for decompiling classes independently of other contexts.
  pub fn with_class_tree(nodes: &[Arc<ClassNode>], map_root_classes: &Arc<HashMap<String, NodeId>>) -> Self {
    let mut ctx = Ctx::new();
    ctx.nodes = nodes.to_vec();
    ctx.map_root_classes = Arc::clone(map_root_classes);
    ctx
  }

  /// Makes this context like a fresh [`Ctx::with_class_tree`] of the same tree again: the nodes it
  /// changed or added are replaced by the shared ones, all other state is dropped. (Unchanged nodes
  /// are kept as they are: no reference counting for every node of the tree.)
  pub fn reset_to_class_tree(&mut self, nodes: &[Arc<ClassNode>], map_root_classes: &Arc<HashMap<String, NodeId>>) {
    let mut own_nodes = std::mem::take(&mut self.nodes);
    own_nodes.truncate(nodes.len());
    for (mine, shared) in own_nodes.iter_mut().zip(nodes) {
      if !Arc::ptr_eq(mine, shared) {
        *mine = Arc::clone(shared);
      }
    }
    if own_nodes.len() < nodes.len() {
      own_nodes.extend(nodes.iter().skip(own_nodes.len()).cloned());
    }
    *self = Ctx::new();
    self.nodes = own_nodes;
    self.map_root_classes = Arc::clone(map_root_classes);
  }

  /// The basic blocks of all arenas keep only what the writer reads of them (see
  /// [`crate::code::cfg::basic_block::BasicBlock::keep_ends`]): once the classes are processed.
  pub fn keep_block_ends(&mut self) {
    for b in self.arena.blocks.iter_mut() {
      b.keep_ends();
    }
    for a in self.stored_arenas.values_mut() {
      for b in a.blocks.iter_mut() {
        b.keep_ends();
      }
    }
  }

  /// Drops the cached flattened graphs of all methods: the writer rebuilds the graphs it needs
  /// from the statement trees (Java keeps the cache, which may be stale).
  pub fn drop_method_graphs(&mut self) {
    for m in &mut self.methods {
      m.graph = None;
    }
  }

  /// Compacts every arena of the context, giving back their unused capacity: the graphs (roots of
  /// the compactions) are dropped, what only they still referenced is freed (see
  /// [`Ctx::drop_method_graphs`]). The active arena is restored.
  pub fn compact_all_arenas(&mut self) -> Result<()> {
    use crate::ir::compact::Capacity;
    let mut owners: Vec<NodeId> = self.stored_arenas.keys().copied().collect();
    if let Some(owner) = self.arena_owner {
      owners.push(owner);
    }
    let initial = self.arena_owner;
    for owner in owners {
      self.activate_arena(owner);
      self.compact_arena(Capacity::Release)?;
    }
    if let Some(owner) = initial {
      self.activate_arena(owner);
    }
    Ok(())
  }

  /// Adds a class node to the tree.
  pub fn add_node(&mut self, node: ClassNode) -> NodeId {
    let id = NodeId(self.nodes.len() as u32);
    self.nodes.push(Arc::new(node));
    id
  }

  /// `mapRootClasses.put(name, node)`
  pub fn put_root_class(&mut self, name: String, node: NodeId) {
    match Arc::get_mut(&mut self.map_root_classes) {
      Some(map) => {
        self.added_root_classes.remove(&name);
        map.insert(name, node);
      }
      None => {
        self.added_root_classes.insert(name, node);
      }
    }
  }

  pub fn new() -> Self {
    Ctx {
      arena: Arena::new(),
      arena_owner: None,
      stored_arenas: HashMap::new(),
      stored_class_state: HashMap::new(),
      nodes: Vec::new(),
      map_root_classes: Arc::new(HashMap::new()),
      added_root_classes: HashMap::new(),
      wrappers: Vec::new(),
      wrappers_by_owner: HashMap::new(),
      super_invocation_nodes: std::collections::BTreeSet::new(),
      methods: Vec::new(),
      varprocs: Vec::new(),
      counters: vec![CounterContainer::new()],
      counter: CounterId(0),
      cur: Current::default(),
      imports: ImportCollector::empty(),
      mapper: BytecodeSourceMapper::new(),
      inferred_lambda_types: HashMap::new(),
      depth: std::cell::Cell::new(0),
      variable_namers: HashMap::new(),
    }
  }

  // --------------------------------------------------------------------------
  // depth guard
  // --------------------------------------------------------------------------

  pub fn enter(&self) -> Result<()> {
    let depth = self.depth.get() + 1;
    if depth > MAX_DEPTH {
      return Err(DecompError::stack_overflow());
    }
    self.depth.set(depth);
    Ok(())
  }

  pub fn leave(&self) {
    self.depth.set(self.depth.get().saturating_sub(1));
  }

  // --------------------------------------------------------------------------
  // arena access
  // --------------------------------------------------------------------------

  #[inline]
  pub fn e(&self, id: ExprId) -> Result<&Exprent> {
    self.arena.expr(id)
  }

  #[inline]
  pub fn em(&mut self, id: ExprId) -> Result<&mut Exprent> {
    self.arena.expr_mut(id)
  }

  #[inline]
  pub fn ek(&self, id: ExprId) -> Result<&ExprKind> {
    Ok(&self.arena.expr(id)?.kind)
  }

  #[inline]
  pub fn s(&self, id: StatId) -> Result<&Statement> {
    self.arena.stat(id)
  }

  #[inline]
  pub fn sm(&mut self, id: StatId) -> Result<&mut Statement> {
    self.arena.stat_mut(id)
  }

  #[inline]
  pub fn edge(&self, id: EdgeId) -> Result<&StatEdge> {
    self.arena.edge(id)
  }

  #[inline]
  pub fn edge_mut(&mut self, id: EdgeId) -> Result<&mut StatEdge> {
    self.arena.edge_mut(id)
  }

  #[inline]
  pub fn block(&self, id: BlockId) -> Result<&BasicBlock> {
    self.arena.block(id)
  }

  #[inline]
  pub fn block_mut(&mut self, id: BlockId) -> Result<&mut BasicBlock> {
    self.arena.block_mut(id)
  }

  pub fn add_expr(&mut self, e: Exprent) -> ExprId {
    self.arena.add_expr(e)
  }

  // --------------------------------------------------------------------------
  // class level data
  // --------------------------------------------------------------------------

  pub fn node(&self, id: NodeId) -> Result<&ClassNode> {
    self.nodes.get(id.idx()).map(|n| &**n).ok_or_else(|| DecompError::index(format!("class node {} not found", id.0)))
  }

  /// The node for changing it: a node shared with other contexts is copied first.
  pub fn node_mut(&mut self, id: NodeId) -> Result<&mut ClassNode> {
    self.nodes.get_mut(id.idx()).map(Arc::make_mut).ok_or_else(|| DecompError::index(format!("class node {} not found", id.0)))
  }

  pub fn wrapper(&self, id: WrapperId) -> Result<&ClassWrapper> {
    self.wrappers.get(id.idx()).ok_or_else(|| DecompError::index(format!("class wrapper {} not found", id.0)))
  }

  pub fn wrapper_mut(&mut self, id: WrapperId) -> Result<&mut ClassWrapper> {
    self.wrappers.get_mut(id.idx()).ok_or_else(|| DecompError::index(format!("class wrapper {} not found", id.0)))
  }

  pub fn method(&self, id: MethodId) -> Result<&MethodWrapper> {
    self.methods.get(id.idx()).ok_or_else(|| DecompError::index(format!("method wrapper {} not found", id.0)))
  }

  pub fn method_mut(&mut self, id: MethodId) -> Result<&mut MethodWrapper> {
    self.methods.get_mut(id.idx()).ok_or_else(|| DecompError::index(format!("method wrapper {} not found", id.0)))
  }

  pub fn varproc(&self, id: VarProcId) -> Result<&VarProcessor> {
    self.varprocs.get(id.idx()).ok_or_else(|| DecompError::index(format!("var processor {} not found", id.0)))
  }

  pub fn varproc_mut(&mut self, id: VarProcId) -> Result<&mut VarProcessor> {
    self.varprocs.get_mut(id.idx()).ok_or_else(|| DecompError::index(format!("var processor {} not found", id.0)))
  }

  pub fn add_varproc(&mut self, vp: VarProcessor) -> VarProcId {
    let id = VarProcId(self.varprocs.len() as u32);
    self.varprocs.push(vp);
    id
  }

  /// `getMapRootClasses().get(name)`
  pub fn class_node(&self, name: &str) -> Option<NodeId> {
    self.added_root_classes.get(name).or_else(|| self.map_root_classes.get(name)).copied()
  }

  /// `ClassNode.getWrapper()`: lambda nodes delegate to their parent.
  pub fn node_wrapper(&self, node: NodeId) -> Result<Option<WrapperId>> {
    let mut n = node;
    let mut guard = 0;
    loop {
      let cn = self.node(n)?;
      if cn.type_ != crate::fernflower::classes_processor::NodeType::Lambda {
        return Ok(cn.wrapper);
      }
      match cn.parent {
        Some(p) => n = p,
        None => return Ok(None),
      }
      guard += 1;
      if guard > 10_000 {
        return Err(DecompError::illegal_state("cyclic class node parents"));
      }
    }
  }

  /// The current class node, if any.
  pub fn current_node(&self) -> Option<&ClassNode> {
    self.cur.node.and_then(|n| self.nodes.get(n.idx())).map(|n| &**n)
  }

  /// The current method wrapper, if any.
  pub fn current_method(&self) -> Option<&MethodWrapper> {
    self.cur.method.and_then(|m| self.methods.get(m.idx()))
  }

  // --------------------------------------------------------------------------
  // counters
  // --------------------------------------------------------------------------

  pub fn new_counter(&mut self) -> CounterId {
    let id = CounterId(self.counters.len() as u32);
    self.counters.push(CounterContainer::new());
    id
  }

  pub fn counter_mut(&mut self) -> Result<&mut CounterContainer> {
    let id = self.counter;
    self.counters.get_mut(id.idx()).ok_or_else(|| DecompError::index("counter container not found"))
  }

  pub fn counter_ref(&self) -> Result<&CounterContainer> {
    self.counters.get(self.counter.idx()).ok_or_else(|| DecompError::index("counter container not found"))
  }

  /// `getCounterAndIncrement(STATEMENT_COUNTER)`
  pub fn next_stat_id(&mut self) -> Result<i32> {
    Ok(self.counter_mut()?.get_counter_and_increment(cc::STATEMENT_COUNTER))
  }

  /// `getCounterAndIncrement(VAR_COUNTER)`
  pub fn next_var_index(&mut self) -> Result<i32> {
    Ok(self.counter_mut()?.get_counter_and_increment(cc::VAR_COUNTER))
  }

  // --------------------------------------------------------------------------
  // arena switching
  // --------------------------------------------------------------------------

  /// Makes the arena of the given root node active, storing the current one.
  pub fn activate_arena(&mut self, root: NodeId) {
    if self.arena_owner == Some(root) {
      return;
    }
    let previous = std::mem::take(&mut self.arena);
    let state = ClassContextState {
      imports: std::mem::take(&mut self.imports),
      mapper: std::mem::take(&mut self.mapper),
      counter: Some(self.counter),
      cur: std::mem::take(&mut self.cur),
    };
    if let Some(owner) = self.arena_owner {
      self.stored_arenas.insert(owner, previous);
      self.stored_class_state.insert(owner, state);
    }
    self.arena = self.stored_arenas.remove(&root).unwrap_or_default();
    let state = self.stored_class_state.remove(&root).unwrap_or_default();
    self.imports = state.imports;
    self.mapper = state.mapper;
    if let Some(counter) = state.counter {
      self.counter = counter;
    }
    self.cur = state.cur;
    self.arena_owner = Some(root);
  }
}

impl Default for Ctx {
  fn default() -> Self {
    Self::new()
  }
}

impl Ctx {
  /// `StructMethod.getVariableNamer()`: the (lazily created) name provider of a method.
  pub fn variable_namer(&mut self, mt: &Arc<StructMethod>) -> &mut Box<dyn VariableNameProvider> {
    let key = namer_key(mt);
    self.variable_namers.entry(key).or_insert_with(|| new_variable_namer(mt))
  }

  /// `mt.getVariableNamer().rename(variables)`
  pub fn rename_variables(&mut self, mt: &Arc<StructMethod>, variables: &RenameInput) -> Result<Option<HashMap<VarVersionPair, String>>> {
    self.variable_namer(mt).rename(variables)
  }

  /// `mt.getVariableNamer().renameParameter(flags, type, name, index)`
  pub fn rename_parameter(&mut self, mt: &Arc<StructMethod>, flags: i32, var_type: &VarType, name: Option<&str>, index: i32) -> Result<Option<String>> {
    // the provider leaves the context while it runs, it needs the context for type names
    let key = namer_key(mt);
    let mut namer = self.variable_namers.remove(&key).unwrap_or_else(|| new_variable_namer(mt));
    let result = namer.rename_parameter(self, flags, var_type, name, index);
    self.variable_namers.insert(key, namer);
    result
  }

  /// `child.getVariableNamer().addParentContext(parent.getVariableNamer())`
  pub fn add_namer_parent_context(&mut self, child: &Arc<StructMethod>, parent: &Arc<StructMethod>) -> Result<()> {
    // make sure both providers exist
    self.variable_namer(child);
    self.variable_namer(parent);
    let ck = namer_key(child);
    let pk = namer_key(parent);
    if ck == pk {
      // adding the own context changes nothing
      return Ok(());
    }
    let mut c = match self.variable_namers.remove(&ck) {
      Some(c) => c,
      None => return Ok(()),
    };
    let result = match self.variable_namers.get(&pk) {
      Some(p) => c.add_parent_context(p.as_ref()),
      None => Ok(()),
    };
    self.variable_namers.insert(ck, c);
    result
  }

  /// `DecompilerContext.resetMethod(wrapper)`: makes the variable processor and counters of the method current.
  pub fn reset_method(&mut self, m: MethodId) -> Result<()> {
    let (vp, counter) = {
      let mw = self.method(m)?;
      (mw.varproc, mw.counter)
    };
    self.cur.var_processor = Some(vp);
    self.counter = counter;
    Ok(())
  }

  /// `StructMethod.clearVariableNamer()`
  pub fn clear_variable_namer(&mut self, mt: &StructMethod) {
    self.variable_namers.remove(&namer_key(mt));
  }
}

/// `DecompilerContext.getNamingFactory().createFactory(mt)`
fn new_variable_namer(mt: &Arc<StructMethod>) -> Box<dyn VariableNameProvider> {
  match crate::fernflower::decompiler_context::naming_factory() {
    Some(f) => f.create_factory(mt),
    None => IdentityRenamer.create_factory(mt),
  }
}
