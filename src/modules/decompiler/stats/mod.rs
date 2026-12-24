//! Statements (port of `org.jetbrains.java.decompiler.modules.decompiler.stats`).
//!
//! Statements form a graph: every statement has children (`stats`), a parent, and
//! predecessor / successor edges. All of them are stored in the arena and referenced by id.

pub mod build;
pub mod graph;
pub mod if_stat;
pub mod statements;
pub mod switch_stat;
pub mod to_java;

use thin_vec::ThinVec;
use foldhash::HashSet;
use std::sync::Arc;

use crate::util::IndexSet;

use crate::ir::{BlockId, EdgeId, ExprId, StatId};
use crate::modules::decompiler::stat_edge::*;
use crate::structs::struct_class::StructMethod;
use crate::util::vbstyle::VBStyleCollection;
use crate::util::{OffsetSet, StartEndPair};

/// All edge types.
pub const STATEDGE_ALL: i32 = 0x8000_0000_u32 as i32;
/// All edge types minus exceptions.
pub const STATEDGE_DIRECT_ALL: i32 = 0x4000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatementType {
  Root,
  BasicBlock,
  Sequence,
  DummyExit,
  General,
  If,
  Do,
  Switch,
  Synchronized,
  TryCatch,
  CatchAll,
  Other,
}

impl StatementType {
  pub fn pretty_id(self) -> &'static str {
    match self {
      StatementType::Root => "Root",
      StatementType::BasicBlock => "Block",
      StatementType::Sequence => "Seq",
      StatementType::DummyExit => "Exit",
      StatementType::General => "General",
      StatementType::If => "If",
      StatementType::Do => "Do",
      StatementType::Switch => "Switch",
      StatementType::Synchronized => "Monitor",
      StatementType::TryCatch => "Catch",
      StatementType::CatchAll => "CatchAll",
      StatementType::Other => "YouHaveMetATerribleFate",
    }
  }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeDirection {
  /// predecessors
  Backward,
  /// successors
  Forward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastBasicType {
  If,
  Switch,
  General,
}

/// The per-type edge lists of a statement (`Map<Integer, List<StatEdge>>`). Most of the lists are
/// empty: a `ThinVec` is a single pointer (length and capacity live with the elements).
#[derive(Debug, Clone, Default)]
pub struct EdgeMap {
  lists: [ThinVec<EdgeId>; 7],
}

impl EdgeMap {
  /// All edge ids of all types (for renumbering).
  pub fn ids_mut(&mut self) -> impl Iterator<Item = &mut EdgeId> {
    self.lists.iter_mut().flat_map(|l| l.iter_mut())
  }

  fn slot(edge_type: i32) -> Option<usize> {
    match edge_type {
      TYPE_REGULAR => Some(0),
      TYPE_EXCEPTION => Some(1),
      TYPE_BREAK => Some(2),
      TYPE_CONTINUE => Some(3),
      TYPE_FINALLYEXIT => Some(4),
      STATEDGE_DIRECT_ALL => Some(5),
      STATEDGE_ALL => Some(6),
      _ => None,
    }
  }

  pub fn get(&self, edge_type: i32) -> &[EdgeId] {
    match Self::slot(edge_type).and_then(|s| self.lists.get(s)) {
      Some(l) => l,
      None => &[],
    }
  }

  fn get_mut(&mut self, edge_type: i32) -> Option<&mut ThinVec<EdgeId>> {
    match Self::slot(edge_type) {
      Some(s) => self.lists.get_mut(s),
      None => None,
    }
  }

  pub fn push(&mut self, edge_type: i32, edge: EdgeId) {
    if let Some(l) = self.get_mut(edge_type) {
      l.push(edge);
    }
  }

  /// Removes the first occurrence of `edge` from the list of `edge_type`.
  pub fn remove_first(&mut self, edge_type: i32, edge: EdgeId) {
    if let Some(l) = self.get_mut(edge_type) {
      if let Some(p) = l.iter().position(|e| *e == edge) {
        l.remove(p);
      }
    }
  }

  pub fn clear_type(&mut self, edge_type: i32) {
    if let Some(l) = self.get_mut(edge_type) {
      l.clear();
    }
  }

  pub fn set(&mut self, edge_type: i32, edges: &[EdgeId]) {
    if let Some(l) = self.get_mut(edge_type) {
      l.clear();
      l.extend_from_slice(edges);
    }
  }

  /// Sets the list of `edge_type` to a copy of the list of `source_type`.
  pub fn copy_type(&mut self, source_type: i32, edge_type: i32) {
    let source = match Self::slot(source_type).and_then(|s| self.lists.get(s)) {
      Some(l) => l.clone(),
      None => ThinVec::new(),
    };
    if let Some(l) = self.get_mut(edge_type) {
      *l = source;
    }
  }
}

/// `RootStatement` data.
#[derive(Debug, Clone)]
pub struct RootData {
  pub dummy_exit: StatId,
  pub mt: Arc<StructMethod>,
  pub comment_lines: Option<IndexSet<String>>,
  pub add_error_comment: bool,
  pub has_try_catch: bool,
  pub has_loops: bool,
  pub has_switch: bool,
}

/// `BasicBlockStatement` data.
#[derive(Debug, Clone)]
pub struct BasicBlockData {
  pub block: BlockId,
  pub removable_monitorexit: bool,
}

/// `IfStatement` data.
#[derive(Debug, Clone, Default)]
pub struct IfData {
  pub iftype: i32,
  pub ifstat: Option<StatId>,
  pub elsestat: Option<StatId>,
  pub ifedge: Option<EdgeId>,
  pub elseedge: Option<EdgeId>,
  pub negated: bool,
  pub pattern_matched: bool,
  pub has_ppmm: bool,
  /// The head condition (an `IfExprent`), `None` in early processing stages.
  pub head: Option<ExprId>,
}

pub const IFTYPE_IF: i32 = 0;
pub const IFTYPE_IFELSE: i32 = 1;

/// `DoStatement.Type`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DoType {
  Infinite,
  DoWhile,
  While,
  For,
  ForEach,
}

/// `DoStatement` data.
#[derive(Debug, Clone)]
pub struct DoData {
  pub looptype: DoType,
  pub init: Option<ExprId>,
  pub condition: Option<ExprId>,
  pub inc: Option<ExprId>,
}

/// `SwitchStatement` data.
#[derive(Debug, Clone, Default)]
pub struct SwitchData {
  pub case_statements: Vec<StatId>,
  pub case_edges: Vec<Vec<EdgeId>>,
  pub case_values: Vec<Vec<Option<ExprId>>>,
  pub case_guards: Vec<Option<ExprId>>,
  pub scoped_case_statements: HashSet<StatId>,
  pub default_edge: Option<EdgeId>,
  pub head: Option<ExprId>,
}

/// `SynchronizedStatement` data.
#[derive(Debug, Clone, Default)]
pub struct SyncData {
  pub body: Option<StatId>,
  pub head: Option<ExprId>,
}

/// `CatchStatement` data.
#[derive(Debug, Clone, Default)]
pub struct CatchData {
  pub exctstrings: Vec<Vec<String>>,
  /// `VarExprent`s of the caught exceptions.
  pub vars: Vec<ExprId>,
  pub resources: Vec<ExprId>,
}

/// `CatchAllStatement` data.
#[derive(Debug, Clone, Default)]
pub struct CatchAllData {
  pub handler: Option<StatId>,
  pub is_finally: bool,
  /// `VarExprent` holding the "finally executed" flag, if predicated.
  pub monitor: Option<ExprId>,
  pub vars: Vec<ExprId>,
}

#[derive(Debug, Clone)]
pub enum StatKind {
  Root(Box<RootData>),
  BasicBlock(BasicBlockData),
  Sequence,
  DummyExit { bytecode: Option<OffsetSet> },
  General { placeholder: bool },
  If(Box<IfData>),
  Do(Box<DoData>),
  Switch(Box<SwitchData>),
  Synchronized(Box<SyncData>),
  TryCatch(Box<CatchData>),
  CatchAll(Box<CatchAllData>),
}

/// A statement node.
#[derive(Debug, Clone)]
pub struct Statement {
  pub type_: StatementType,
  pub id: i32,
  pub succ_edges: EdgeMap,
  pub pred_edges: EdgeMap,
  /// Children, keyed by their numeric id.
  pub stats: VBStyleCollection<StatId, i32>,
  pub parent: Option<StatId>,
  pub first: Option<StatId>,
  /// Body expressions, only `Some` for basic blocks.
  pub exprents: Option<Vec<ExprId>>,
  pub label_edges: crate::util::lazy_index_set::LazyIndexSet<EdgeId>,
  pub var_definitions: Vec<ExprId>,
  /// copied statement, s. deobfuscating of irreducible CFGs
  pub copied: bool,
  /// relevant for the first stage of processing only
  pub post: Option<StatId>,
  pub last_basic_type: LastBasicType,
  pub is_monitor_enter: bool,
  pub is_last_athrow: bool,
  pub contains_monitor_exit: bool,
  /// `None` after `clearTempInformation`.
  pub continue_set: crate::util::lazy_index_set::LazyIndexSet<StatId>,
  /// Phantom statements are kept for control flow but not written.
  pub phantom: bool,
  pub endpoints: Option<StartEndPair>,
  pub kind: StatKind,
  /// The language specific subclass of the statement (see [`StatExt`]).
  pub ext: Option<StatExtRef>,
}

/// The overrides of a language specific statement subclass (Kotlin's `KIfStatement` etc.).
pub trait StatExt: Send + Sync + std::fmt::Debug {
  /// `toJava(indent)`
  fn to_java(&self, ctx: &mut crate::ir::ctx::Ctx, stat: StatId, indent: i32) -> crate::error::Result<crate::util::text_buffer::TextBuffer>;

  fn as_any(&self) -> &dyn std::any::Any;
}

/// A shared statement extension object.
pub type StatExtRef = std::sync::Arc<dyn StatExt>;

impl Statement {
  pub fn new(type_: StatementType, id: i32, kind: StatKind) -> Self {
    Statement {
      type_,
      id,
      succ_edges: EdgeMap::default(),
      pred_edges: EdgeMap::default(),
      stats: VBStyleCollection::new(),
      parent: None,
      first: None,
      exprents: None,
      label_edges: Default::default(),
      var_definitions: Vec::new(),
      copied: false,
      post: None,
      last_basic_type: LastBasicType::General,
      is_monitor_enter: false,
      is_last_athrow: false,
      contains_monitor_exit: false,
      continue_set: Default::default(),
      phantom: false,
      endpoints: None,
      kind,
      ext: None,
    }
  }

  pub fn edges(&self, direction: EdgeDirection) -> &EdgeMap {
    match direction {
      EdgeDirection::Backward => &self.pred_edges,
      EdgeDirection::Forward => &self.succ_edges,
    }
  }

  pub fn edges_mut(&mut self, direction: EdgeDirection) -> &mut EdgeMap {
    match direction {
      EdgeDirection::Backward => &mut self.pred_edges,
      EdgeDirection::Forward => &mut self.succ_edges,
    }
  }

  pub fn as_if(&self) -> Option<&IfData> {
    match &self.kind {
      StatKind::If(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_if_mut(&mut self) -> Option<&mut IfData> {
    match &mut self.kind {
      StatKind::If(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_do(&self) -> Option<&DoData> {
    match &self.kind {
      StatKind::Do(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_do_mut(&mut self) -> Option<&mut DoData> {
    match &mut self.kind {
      StatKind::Do(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_switch(&self) -> Option<&SwitchData> {
    match &self.kind {
      StatKind::Switch(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_switch_mut(&mut self) -> Option<&mut SwitchData> {
    match &mut self.kind {
      StatKind::Switch(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_sync(&self) -> Option<&SyncData> {
    match &self.kind {
      StatKind::Synchronized(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_sync_mut(&mut self) -> Option<&mut SyncData> {
    match &mut self.kind {
      StatKind::Synchronized(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_catch(&self) -> Option<&CatchData> {
    match &self.kind {
      StatKind::TryCatch(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_catch_mut(&mut self) -> Option<&mut CatchData> {
    match &mut self.kind {
      StatKind::TryCatch(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_catch_all(&self) -> Option<&CatchAllData> {
    match &self.kind {
      StatKind::CatchAll(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_catch_all_mut(&mut self) -> Option<&mut CatchAllData> {
    match &mut self.kind {
      StatKind::CatchAll(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_root(&self) -> Option<&RootData> {
    match &self.kind {
      StatKind::Root(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_root_mut(&mut self) -> Option<&mut RootData> {
    match &mut self.kind {
      StatKind::Root(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_basic_block(&self) -> Option<&BasicBlockData> {
    match &self.kind {
      StatKind::BasicBlock(d) => Some(d),
      _ => None,
    }
  }

  pub fn as_basic_block_mut(&mut self) -> Option<&mut BasicBlockData> {
    match &mut self.kind {
      StatKind::BasicBlock(d) => Some(d),
      _ => None,
    }
  }

  pub fn is_type(&self, t: StatementType) -> bool {
    self.type_ == t
  }
}

impl std::fmt::Display for Statement {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(f, "{{{}}}:{}", self.type_.pretty_id(), self.id)
  }
}
