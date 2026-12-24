//! Intermediate representation storage.
//!
//! The Java implementation builds an object graph of statements, edges, expressions and
//! basic blocks that reference each other freely (parents, predecessors, shared
//! sub-expressions). Here all of those nodes live in an [`Arena`] owned by the class
//! being processed and refer to each other through typed indices. Identity comparisons
//! (`a == b` in Java) become id comparisons.

pub mod compact;
pub mod ctx;
pub mod transfer;

use std::fmt;

use crate::code::cfg::basic_block::BasicBlock;
use crate::error::{DecompError, Result};
use crate::modules::decompiler::exps::Exprent;
use crate::modules::decompiler::stat_edge::StatEdge;
use crate::modules::decompiler::stats::Statement;
use crate::structs::gen::descriptor::MethodDescriptor;

macro_rules! define_id {
  ($(#[$m:meta])* $name:ident, $prefix:expr) => {
    $(#[$m])*
    #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
    pub struct $name(pub u32);

    impl $name {
      #[inline]
      pub fn idx(self) -> usize {
        self.0 as usize
      }
    }

    impl fmt::Debug for $name {
      fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", $prefix, self.0)
      }
    }

    impl fmt::Display for $name {
      fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", $prefix, self.0)
      }
    }
  };
}

define_id!(
  /// Index of an [`Exprent`] in the arena.
  ExprId, "e"
);
define_id!(
  /// Index of a [`Statement`] in the arena.
  StatId, "s"
);
define_id!(
  /// Index of a [`StatEdge`] in the arena.
  EdgeId, "edge"
);
define_id!(
  /// Index of a CFG [`BasicBlock`] in the arena.
  BlockId, "b"
);
define_id!(
  /// Index of a shared [`MethodDescriptor`] in the arena.
  MdId, "md"
);
define_id!(
  /// Index of a class node (global).
  NodeId, "node"
);
define_id!(
  /// Index of a class wrapper (global).
  WrapperId, "wrapper"
);
define_id!(
  /// Index of a method wrapper (global).
  MethodId, "method"
);
define_id!(
  /// Index of a variable processor (global).
  VarProcId, "varproc"
);
define_id!(
  /// Index of a counter container (global).
  CounterId, "counter"
);

/// Storage of all IR nodes of one top-level class (and its nested classes).
#[derive(Default)]
pub struct Arena {
  pub exprs: Vec<Exprent>,
  pub stats: Vec<Statement>,
  pub edges: Vec<StatEdge>,
  pub blocks: Vec<BasicBlock>,
  pub mds: Vec<MethodDescriptor>,
  /// The number of expressions the last compaction kept (see [`crate::ir::ctx::Ctx::compact_arena_if_grown`]).
  pub live_exprs: usize,
}

fn out_of_arena(kind: &str, id: u32, len: usize) -> DecompError {
  DecompError::index(format!("{} id {} out of arena bounds ({})", kind, id, len))
}

impl Arena {
  pub fn new() -> Self {
    Self::default()
  }

  #[inline]
  pub fn expr(&self, id: ExprId) -> Result<&Exprent> {
    let len = self.exprs.len();
    self.exprs.get(id.idx()).ok_or_else(|| out_of_arena("expression", id.0, len))
  }

  #[inline]
  pub fn expr_mut(&mut self, id: ExprId) -> Result<&mut Exprent> {
    let len = self.exprs.len();
    self.exprs.get_mut(id.idx()).ok_or_else(|| out_of_arena("expression", id.0, len))
  }

  #[inline]
  pub fn stat(&self, id: StatId) -> Result<&Statement> {
    let len = self.stats.len();
    self.stats.get(id.idx()).ok_or_else(|| out_of_arena("statement", id.0, len))
  }

  #[inline]
  pub fn stat_mut(&mut self, id: StatId) -> Result<&mut Statement> {
    let len = self.stats.len();
    self.stats.get_mut(id.idx()).ok_or_else(|| out_of_arena("statement", id.0, len))
  }

  #[inline]
  pub fn edge(&self, id: EdgeId) -> Result<&StatEdge> {
    let len = self.edges.len();
    self.edges.get(id.idx()).ok_or_else(|| out_of_arena("edge", id.0, len))
  }

  #[inline]
  pub fn edge_mut(&mut self, id: EdgeId) -> Result<&mut StatEdge> {
    let len = self.edges.len();
    self.edges.get_mut(id.idx()).ok_or_else(|| out_of_arena("edge", id.0, len))
  }

  #[inline]
  pub fn block(&self, id: BlockId) -> Result<&BasicBlock> {
    let len = self.blocks.len();
    self.blocks.get(id.idx()).ok_or_else(|| out_of_arena("block", id.0, len))
  }

  #[inline]
  pub fn block_mut(&mut self, id: BlockId) -> Result<&mut BasicBlock> {
    let len = self.blocks.len();
    self.blocks.get_mut(id.idx()).ok_or_else(|| out_of_arena("block", id.0, len))
  }

  #[inline]
  pub fn md(&self, id: MdId) -> Result<&MethodDescriptor> {
    let len = self.mds.len();
    self.mds.get(id.idx()).ok_or_else(|| out_of_arena("method descriptor", id.0, len))
  }

  #[inline]
  pub fn md_mut(&mut self, id: MdId) -> Result<&mut MethodDescriptor> {
    let len = self.mds.len();
    self.mds.get_mut(id.idx()).ok_or_else(|| out_of_arena("method descriptor", id.0, len))
  }

  pub fn add_expr(&mut self, e: Exprent) -> ExprId {
    let id = ExprId(self.exprs.len() as u32);
    self.exprs.push(e);
    id
  }

  pub fn add_stat(&mut self, s: Statement) -> StatId {
    let id = StatId(self.stats.len() as u32);
    self.stats.push(s);
    id
  }

  pub fn add_edge(&mut self, e: StatEdge) -> EdgeId {
    let id = EdgeId(self.edges.len() as u32);
    self.edges.push(e);
    id
  }

  pub fn add_block(&mut self, b: BasicBlock) -> BlockId {
    let id = BlockId(self.blocks.len() as u32);
    self.blocks.push(b);
    id
  }

  pub fn add_md(&mut self, md: MethodDescriptor) -> MdId {
    let id = MdId(self.mds.len() as u32);
    self.mds.push(md);
    id
  }
}
