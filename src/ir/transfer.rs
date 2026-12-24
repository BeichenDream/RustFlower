//! Access to the IR of other top-level classes.
//!
//! Every top-level class owns an [`Arena`]; nested classes live in the arena of their
//! top-level class. A few passes (e.g. the enum switch map lookup) read the decompiled code
//! of another class, which may live in a different arena. These helpers temporarily activate
//! that arena and copy expression trees between arenas.

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{Arena, ExprId, NodeId};
use crate::modules::decompiler::exps::{Exprent, ExprKind};
use crate::util::depth;

impl Ctx {
  /// The top-level class node containing `node`.
  pub fn top_level_node(&self, node: NodeId) -> Result<NodeId> {
    let mut cur = node;
    let mut guard = 0usize;
    while let Some(p) = self.node(cur)?.parent {
      cur = p;
      guard += 1;
      if guard > self.nodes.len() + 1 {
        return Err(DecompError::illegal_state("cyclic class node parents"));
      }
    }
    Ok(cur)
  }

  /// The owner of the arena holding the IR of `node`: the class that was processed when its
  /// wrapper was created, otherwise (no wrapper yet) its top-level class. The two differ for
  /// classes that left the class tree (e.g. unreferenced anonymous classes lose their parent).
  pub fn arena_owner_of(&self, node: NodeId) -> Result<NodeId> {
    if let Some(w) = self.node_wrapper(node)? {
      if let Some(owner) = self.wrapper(w)?.arena_owner {
        return Ok(owner);
      }
    }
    self.top_level_node(node)
  }

  /// Whether the IR of `node` lives in another arena than the active one.
  pub fn is_foreign_node(&self, node: NodeId) -> Result<bool> {
    match self.arena_owner {
      None => Ok(false),
      Some(owner) => Ok(self.arena_owner_of(node)? != owner),
    }
  }

  /// Runs `collect` with the arena of `node` active, then `import` with the original arena
  /// active and read access to the arena `collect` ran on (`None` if it is the active arena).
  /// The original arena is restored even when `collect` fails.
  ///
  /// Java shares one object graph between all classes; here the IR of every top-level class
  /// lives in its own arena. Calls nest: while `collect` runs, the original arena is parked
  /// with the stored ones, so code reaching back into the original class (e.g. an anonymous
  /// class of another file whose methods create classes of this file) finds it.
  pub fn with_node_arena<T, U>(
    &mut self,
    node: NodeId,
    collect: impl FnOnce(&mut Ctx) -> Result<T>,
    import: impl FnOnce(&mut Ctx, Option<&Arena>, T) -> Result<U>,
  ) -> Result<U> {
    let home_owner = match self.arena_owner {
      Some(h) if self.is_foreign_node(node)? => h,
      _ => {
        let t = collect(self)?;
        // same arena: the collected ids are already valid
        return import(self, None, t);
      }
    };
    let owner = self.arena_owner_of(node)?;

    // park the home arena and activate the foreign one
    let home = std::mem::take(&mut self.arena);
    self.stored_arenas.insert(home_owner, home);
    self.arena = self.stored_arenas.remove(&owner).unwrap_or_default();
    self.arena_owner = Some(owner);

    let collected = collect(self);

    // restore the home arena
    let foreign = std::mem::take(&mut self.arena);
    self.arena = self.stored_arenas.remove(&home_owner).unwrap_or_default();
    self.arena_owner = Some(home_owner);

    let res = match collected {
      Ok(t) => import(self, Some(&foreign), t),
      Err(e) => Err(e),
    };
    self.stored_arenas.insert(owner, foreign);
    res
  }

  /// Deep copy of an expression tree of `src` into the active arena (structure only, no
  /// `Exprent.copy()` semantics).
  pub fn import_expr(&mut self, src: &Arena, id: ExprId) -> Result<ExprId> {
    self.arena.import_expr_from(src, id)
  }
}

impl Arena {
  /// Deep copy of an expression tree of `src` into this arena (structure only).
  pub fn import_expr_from(&mut self, src: &Arena, id: ExprId) -> Result<ExprId> {
    let _g = depth::guard()?;
    let e = src.expr(id)?.clone();
    let mut kind = e.kind;
    match &mut kind {
      ExprKind::Annotation(a) => {
        for v in a.par_values.iter_mut() {
          *v = self.import_expr_from(src, *v)?;
        }
      }
      ExprKind::Array(a) => {
        a.array = self.import_expr_from(src, a.array)?;
        a.index = self.import_expr_from(src, a.index)?;
      }
      ExprKind::Assert(a) => {
        for p in a.parameters.iter_mut().flatten() {
          *p = self.import_expr_from(src, *p)?;
        }
      }
      ExprKind::Assignment(a) => {
        a.left = self.import_expr_from(src, a.left)?;
        a.right = self.import_expr_from(src, a.right)?;
      }
      ExprKind::Const(_) | ExprKind::Var(_) => {}
      ExprKind::Exit(x) => {
        if let Some(v) = x.value {
          x.value = Some(self.import_expr_from(src, v)?);
        }
        if let Some(md) = x.method_descriptor {
          let d = src.mds.get(md.idx()).cloned().ok_or_else(|| DecompError::index("method descriptor id out of arena bounds"))?;
          x.method_descriptor = Some(self.add_md(d));
        }
      }
      ExprKind::Field(f) => {
        if let Some(i) = f.instance {
          f.instance = Some(self.import_expr_from(src, i)?);
        }
      }
      ExprKind::Function(f) => {
        for o in f.lst_operands.iter_mut() {
          *o = self.import_expr_from(src, *o)?;
        }
      }
      ExprKind::If(i) => {
        i.condition = self.import_expr_from(src, i.condition)?;
      }
      ExprKind::Invocation(inv) => {
        // method references share the instance with the first parameter
        let shared = inv.instance.is_some() && inv.instance == inv.lst_parameters.first().copied();
        let mut params = Vec::with_capacity(inv.lst_parameters.len());
        for p in &inv.lst_parameters {
          params.push(self.import_expr_from(src, *p)?);
        }
        inv.instance = match inv.instance {
          Some(_) if shared => params.first().copied(),
          Some(i) => Some(self.import_expr_from(src, i)?),
          None => None,
        };
        inv.lst_parameters = params;
      }
      ExprKind::Monitor(m) => {
        m.value = self.import_expr_from(src, m.value)?;
      }
      ExprKind::New(n) => {
        if let Some(c) = n.constructor {
          n.constructor = Some(self.import_expr_from(src, c)?);
        }
        for d in n.lst_dims.iter_mut() {
          *d = self.import_expr_from(src, *d)?;
        }
        for el in n.lst_array_elements.iter_mut() {
          *el = self.import_expr_from(src, *el)?;
        }
      }
      ExprKind::Pattern(p) => {
        for x in p.exprents.iter_mut() {
          *x = self.import_expr_from(src, *x)?;
        }
      }
      ExprKind::Switch(_) => return Err(DecompError::illegal_state("switch expressions cannot be copied between classes")),
      ExprKind::SwitchHead(s) => {
        if s.case_values_from.is_some() {
          return Err(DecompError::illegal_state("linked switch heads cannot be copied between classes"));
        }
        s.value = self.import_expr_from(src, s.value)?;
        for list in s.case_values.iter_mut() {
          for v in list.iter_mut().flatten() {
            *v = self.import_expr_from(src, *v)?;
          }
        }
      }
      ExprKind::Yield(y) => {
        y.content = self.import_expr_from(src, y.content)?;
      }
    }
    Ok(self.add_expr(Exprent { bytecode: e.bytecode, kind, ext: e.ext }))
  }
}
