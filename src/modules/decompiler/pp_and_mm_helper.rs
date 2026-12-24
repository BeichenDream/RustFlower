//! Port of `PPandMMHelper`: recognition of `++x` / `--x`.

use std::collections::VecDeque;
use foldhash::{HashSet, HashSetExt};

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId, VarProcId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{helpers, if_, ops, FunctionType};
use crate::modules::decompiler::flow::direct_graph::{DNodeId, DirectEdgeType, DirectGraph};
use crate::modules::decompiler::flow::flatten_statements_helper::FlattenStatementsHelper;
use crate::modules::decompiler::if_helper;
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::util::depth;

pub struct PPandMMHelper {
  exprent_replaced: bool,
  var_proc: VarProcId,
  dgraph: DirectGraph,
}

/// `Integer == Integer` in Java compares references; boxed values are only shared for the
/// cached range -128..=127.
fn boxed_integers_identical(a: Option<i32>, b: Option<i32>) -> bool {
  match (a, b) {
    (None, None) => true,
    (Some(x), Some(y)) => x == y && (-128..=127).contains(&x),
    _ => false,
  }
}

impl PPandMMHelper {
  pub fn new(var_proc: VarProcId) -> Self {
    PPandMMHelper { exprent_replaced: false, var_proc, dgraph: DirectGraph::default() }
  }

  /// `findPPandMM(root)`
  pub fn find_pp_and_mm(&mut self, ctx: &mut Ctx, root: StatId) -> Result<bool> {
    self.dgraph = FlattenStatementsHelper::build(ctx, root)?;

    let mut stack: VecDeque<DNodeId> = VecDeque::new();
    stack.push_back(self.dgraph.first()?);
    let mut set_visited: HashSet<DNodeId> = HashSet::new();

    let mut res = false;
    while let Some(node) = stack.pop_front() {
      if !set_visited.insert(node) {
        continue;
      }

      res |= self.process_exprent_list(ctx, node)?;

      for suc in self.dgraph.node(node)?.successors(DirectEdgeType::Regular).to_vec() {
        stack.push_back(suc.destination);
      }
    }
    Ok(res)
  }

  fn process_exprent_list(&mut self, ctx: &mut Ctx, node: DNodeId) -> Result<bool> {
    let mut result = false;

    let mut i = 0usize;
    let mut guard = 0usize;
    while i < self.dgraph.exprent_count(ctx, node)? {
      guard += 1;
      if guard > 10_000_000 {
        return Err(DecompError::illegal_state("ppmm detection does not terminate"));
      }
      let exprent = match self.dgraph.exprent_at(ctx, node, i)? {
        Some(e) => e,
        None => {
          i += 1;
          continue;
        }
      };
      self.exprent_replaced = false;

      match self.process_exprent_recursive(ctx, exprent)? {
        Some(retexpr) => {
          self.dgraph.set_exprent(ctx, node, i, retexpr)?;
          result = true;
          // process the same exprent again
        }
        None => i += 1,
      }

      result |= self.exprent_replaced;
    }
    Ok(result)
  }

  fn process_exprent_recursive(&mut self, ctx: &mut Ctx, exprent: ExprId) -> Result<Option<ExprId>> {
    let _g = depth::guard()?;
    let mut replaced = true;
    let mut guard = 0usize;
    while replaced {
      replaced = false;
      for expr in ops::get_all_exprents(ctx, exprent)? {
        if let Some(retexpr) = self.process_exprent_recursive(ctx, expr)? {
          ops::replace_exprent(ctx, exprent, expr, retexpr)?;
          let bc = ctx.e(expr)?.bytecode.clone();
          ctx.em(retexpr)?.add_bytecode_offsets(bc.as_ref());
          replaced = true;
          self.exprent_replaced = true;
          break;
        }
      }
      guard += 1;
      if guard > 1_000_000 {
        return Err(DecompError::illegal_state("ppmm replacement does not terminate"));
      }
    }

    let (left, right) = match ctx.e(exprent)?.as_assignment() {
      Some(a) => (a.left, a.right),
      None => return Ok(None),
    };
    let mut func_id = right;
    let mut func = match ctx.e(right)?.as_function() {
      Some(f) => f.clone(),
      None => return Ok(None),
    };

    let midlayer = func.func_type.cast_type();
    if midlayer.is_some() {
      let inner = func.operand(0)?;
      match ctx.e(inner)?.as_function() {
        Some(f) => {
          func = f.clone();
          func_id = inner;
        }
        None => return Ok(None),
      }
    }

    if func.func_type != FunctionType::Add && func.func_type != FunctionType::Sub {
      return Ok(None);
    }

    let mut econd = func.operand(0)?;
    let mut econst = func.operand(1)?;

    if !ctx.e(econst)?.is_const() && ctx.e(econd)?.is_const() && func.func_type == FunctionType::Add {
      econd = econst;
      econst = func.operand(0)?;
    }

    if ctx.e(econst)?.is_const() && helpers::has_value_one(ctx, econst)? {
      let condtype = get_expr_type(ctx, left)?;
      if self.exprs_equal(ctx, left, econd)? && midlayer.as_ref().map(|m| *m == condtype).unwrap_or(true) {
        let t = if func.func_type == FunctionType::Add { FunctionType::Ppi } else { FunctionType::Mmi };
        let bc = ctx.e(func_id)?.bytecode.clone();
        let ret = cons::new_function1(ctx, t, econd, bc.as_ref());
        if let Some(f) = ctx.em(ret)?.as_function_mut() {
          f.implicit_type = Some(condtype);
        }

        self.exprent_replaced = true;

        if !ops::equals(ctx, left, econd)? {
          let old = ctx.e(left)?.as_var().map(|v| v.var_version_pair()).ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
          let new = ctx.e(econd)?.as_var().map(|v| v.var_version_pair()).ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
          self.update_versions(ctx, old, new)?;
        }

        return Ok(Some(ret));
      }
    }
    Ok(None)
  }

  fn exprs_equal(&self, ctx: &mut Ctx, e1: ExprId, e2: ExprId) -> Result<bool> {
    if e1 == e2 {
      return Ok(true);
    }
    if ctx.e(e1)?.is_var() {
      return self.vars_equal(ctx, e1, e2);
    }
    ops::equals(ctx, e1, e2)
  }

  fn vars_equal(&self, ctx: &Ctx, e1: ExprId, e2: ExprId) -> Result<bool> {
    let (v1, v2) = match (ctx.e(e1)?.as_var(), ctx.e(e2)?.as_var()) {
      (Some(a), Some(b)) => (a.index, b.index),
      _ => return Ok(false),
    };
    let vp = ctx.varproc(self.var_proc)?;
    Ok(boxed_integers_identical(vp.get_var_original_index(v1), vp.get_var_original_index(v2)))
    // TODO: Verify the types are in the same 'family' {byte->short->int}
  }

  fn update_versions(&mut self, ctx: &mut Ctx, old_vvp: VarVersionPair, new_vvp: VarVersionPair) -> Result<()> {
    self.dgraph.iterate_exprents(ctx, |ctx, exprent| {
      for expr in ops::get_all_exprents_self(ctx, exprent, true)? {
        if let Some(v) = ctx.em(expr)?.as_var_mut() {
          if v.index == old_vvp.var && v.version == old_vvp.version {
            v.index = new_vvp.var;
            v.version = new_vvp.version;
          }
        }
      }
      Ok(0)
    })?;
    Ok(())
  }
}

/// `inlinePPIandMMIIf(root)`: `++a; if (a > 0)` into `if (++a > 0)`
pub fn inline_ppi_and_mmi_if(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  let res = inline_ppi_and_mmi_if_rec(ctx, root)?;
  if res {
    sequence_helper::condense_sequences(ctx, root)?;
  }
  Ok(res)
}

fn inline_ppi_and_mmi_if_rec(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;
  for st in ctx.stats_of(stat)? {
    res |= inline_ppi_and_mmi_if_rec(ctx, st)?;
  }

  let exprs = match &ctx.s(stat)?.exprents {
    Some(e) if !e.is_empty() => e.clone(),
    _ => return Ok(res),
  };
  let destination = match find_if_successor(ctx, stat)? {
    Some(d) => d,
    None => return Ok(res),
  };

  // Last exprent
  let expr = *exprs.last().ok_or_else(|| DecompError::index("expression"))?;
  let inner = match ctx.e(expr)?.as_function() {
    Some(f) if f.func_type == FunctionType::Ppi || f.func_type == FunctionType::Mmi => f.operand(0)?,
    _ => return Ok(res),
  };
  let inner_index = match ctx.e(inner)?.as_var() {
    Some(v) => v.index,
    None => return Ok(res),
  };

  let if_expr = if_::condition(ctx, if_helper::head_exprent(ctx, destination)?)?;
  if ctx.e(if_expr)?.as_function().is_none() {
    return Ok(res);
  }
  let mut if_func = if_expr;
  let mut guard = 0usize;
  while let Some(f) = ctx.e(if_func)?.as_function() {
    if f.func_type != FunctionType::BoolNot {
      break;
    }
    let inner_func = f.operand(0)?;
    if ctx.e(inner_func)?.as_function().is_some() {
      if_func = inner_func;
    } else {
      break;
    }
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("cyclic expression"));
    }
  }

  // Search for usages of variable
  let mut found = false;
  let mut old: Option<ExprId> = None;
  for ex in ops::get_all_exprents_rec(ctx, if_func, true)? {
    if let Some(v) = ctx.e(ex)?.as_var() {
      if v.index == inner_index {
        // Found variable to replace; fail if we've already seen this variable!
        if found {
          return Ok(false);
        }
        old = Some(ex);
        found = true;
      }
    } else if let Some(f) = ctx.e(ex)?.as_function() {
      if f.func_type == FunctionType::BooleanAnd || f.func_type == FunctionType::BooleanOr {
        // Cannot yet handle these as we aren't able to decompose a condition into parts that are always run
        // FIXME: handle this case
        return Ok(false);
      }
    }
  }

  if found {
    let old = old.ok_or_else(|| DecompError::null("missing variable"))?;
    let mut stack: Vec<ExprId> = vec![if_func];
    'outer: while let Some(exprent) = stack.pop() {
      for ex in ops::get_all_exprents(ctx, exprent)? {
        if ex == old {
          // Replace variable with ppi/mmi
          ops::replace_exprent(ctx, exprent, old, expr)?;
          let bc = ctx.e(old)?.bytecode.clone();
          ctx.em(expr)?.add_bytecode_offsets(bc.as_ref());
          // No more itr
          break 'outer;
        }
        stack.push(ex);
      }
    }

    // Remove old expr (List.remove(Object) removes the first equal expression)
    let mut pos = None;
    for (i, e) in exprs.iter().enumerate() {
      if ops::equals(ctx, *e, expr)? {
        pos = Some(i);
        break;
      }
    }
    if let Some(p) = pos {
      if let Some(list) = ctx.sm(stat)?.exprents.as_mut() {
        if p < list.len() {
          list.remove(p);
        }
      }
    }
    res = true;

    if let Some(d) = ctx.sm(destination)?.as_if_mut() {
      d.has_ppmm = true;
    }
  }
  Ok(res)
}

fn find_if_successor(ctx: &Ctx, stat: StatId) -> Result<Option<StatId>> {
  if let Some(parent) = ctx.s(stat)?.parent {
    let p = ctx.s(parent)?;
    if p.type_ == crate::modules::decompiler::stats::StatementType::If && p.first == Some(stat) {
      return Ok(Some(parent));
    }
  }
  Ok(None)
}
