//! Port of `TryWithResourcesProcessor`: turns try/catch statements into try-with-resources
//! statements wherever possible.

use foldhash::{HashMap, HashMapExt};
use foldhash::HashSet;

use crate::util::IndexSet;

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context::instance_of;
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, ExprId, StatId};
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{if_, ops, var, ExitType, FunctionType};
use crate::modules::decompiler::if_helper::head_exprent;
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::stat_edge::TYPE_BREAK;
use crate::modules::decompiler::stat_edge::TYPE_REGULAR;
use crate::modules::decompiler::stats::StatementType;
use crate::structs::gen::var_type::VARTYPE_NULL;
use crate::util::depth;

const THROWABLE: &str = "java/lang/Throwable";

fn catch_var_type_is_throwable(ctx: &Ctx, stat: StatId) -> Result<bool> {
  let vars = &ctx.s(stat)?.as_catch().ok_or_else(|| DecompError::class_cast("not a CatchStatement"))?.vars;
  let v0 = *vars.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
  Ok(var::get_var_type(ctx, v0)?.val() == THROWABLE)
}

fn exprs_of(ctx: &Ctx, stat: StatId) -> Result<&Vec<ExprId>> {
  ctx.s(stat)?.exprents.as_ref().ok_or_else(|| DecompError::null("statement without expressions"))
}

/// `List.remove(Object)`: removes the first structurally equal expression.
fn remove_equal_exprent(ctx: &mut Ctx, stat: StatId, e: ExprId) -> Result<bool> {
  let list = exprs_of(ctx, stat)?.clone();
  for (i, x) in list.iter().enumerate() {
    if ops::equals(ctx, *x, e)? {
      if let Some(l) = ctx.sm(stat)?.exprents.as_mut() {
        if i < l.len() {
          l.remove(i);
        }
      }
      return Ok(true);
    }
  }
  Ok(false)
}

/// Make try with resources with the old style bytecode (J8)
pub fn make_try_with_resource(ctx: &mut Ctx, finally_stat: StatId) -> Result<bool> {
  let handler = ctx
    .s(finally_stat)?
    .as_catch_all()
    .and_then(|d| d.handler)
    .ok_or_else(|| DecompError::null("catch-all statement without handler"))?;

  // The finally block has a specific statement structure we can check for
  if ctx.s(handler)?.stats.len() != 2 {
    return Ok(false);
  }

  let to_check = ctx.first(handler)?;
  let inner_if = match ctx.s(to_check)?.as_if() {
    Some(d) => match d.ifstat {
      Some(i) if ctx.s(i)?.type_ == StatementType::If => i,
      _ => return Ok(false),
    },
    None => return Ok(false),
  };

  let else_block = match ctx.s(inner_if)?.as_if().and_then(|d| d.elsestat) {
    Some(e) => e,
    None => return Ok(false),
  };

  let mut var: Option<ExprId> = None;
  if let Some(exprs) = &ctx.s(else_block)?.exprents {
    if exprs.len() == 1 {
      let exp = *exprs.first().ok_or_else(|| DecompError::index("expression"))?;
      if is_closeable(ctx, exp)? {
        var = ctx.e(exp)?.as_invocation().and_then(|i| i.instance);
      }
    }
  }

  let var = match var {
    Some(v) => v,
    None => return Ok(false),
  };

  let mut ass: Option<ExprId> = None;
  let mut init_block: Option<StatId> = None;
  for edge in ctx.get_all_predecessor_edges(finally_stat)? {
    let (dest, source) = {
      let e = ctx.edge(edge)?;
      (e.destination, e.source)
    };
    if dest == finally_stat && ctx.s(source)?.type_ == StatementType::BasicBlock {
      ass = find_resource_def(ctx, var, source)?;
      if ass.is_some() {
        init_block = Some(source);
        break;
      }
    }
  }

  let (ass, init_block) = match (ass, init_block) {
    (Some(a), Some(b)) => (a, b),
    _ => return Ok(false),
  };

  let stat = ctx.s(finally_stat)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
  let stat2 = ctx.first(finally_stat)?;

  if ctx.s(stat2)?.type_ != StatementType::TryCatch {
    return Ok(false);
  }
  let child = stat2;

  let resource_def = ops::copy(ctx, ass)?;
  let ass_right = ctx.e(ass)?.as_assignment().map(|a| a.right).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
  if get_expr_type(ctx, ass_right)? == VARTYPE_NULL {
    if let Some(cf) = ctx.s(child)?.first {
      fix_resource_assignment(ctx, resource_def, cf)?;
    }
  }

  let rd_right = ctx.e(resource_def)?.as_assignment().map(|a| a.right).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
  if get_expr_type(ctx, rd_right)? == VARTYPE_NULL {
    return Ok(false);
  }

  remove_equal_exprent(ctx, init_block, ass)?;
  if let Some(d) = ctx.sm(child)?.as_catch_mut() {
    d.resources.insert(0, resource_def);
  }

  let defs = ctx.s(finally_stat)?.var_definitions.clone();
  if !defs.is_empty() {
    let c = ctx.sm(child)?;
    let mut new_defs = defs;
    new_defs.extend(c.var_definitions.iter().copied());
    c.var_definitions = new_defs;
  }

  ctx.replace_statement(stat, finally_stat, child)?;

  sequence_helper::destroy_and_flatten_statement(ctx, handler)?;

  remove_redundant_throw(ctx, init_block, child)?;
  Ok(true)
}

/// Make try with resources with the new style bytecode (J11+)
/// It doesn't use finally blocks, and is just a try catch
pub fn make_try_with_resource_j11(ctx: &mut Ctx, try_statement: StatId) -> Result<bool> {
  // Doesn't have a catch block, probably already processed
  if ctx.s(try_statement)?.stats.len() < 2 {
    return Ok(false);
  }

  if !catch_var_type_is_throwable(ctx, try_statement)? {
    return Ok(false);
  }

  // Get catch block
  let mut inner = *ctx.s(try_statement)?.stats.at(1)?;

  let mut closeable: Option<ExprId> = None;
  let mut nullable = false;

  if ctx.s(inner)?.type_ == StatementType::Sequence {
    // Replace dummy inner with real inner
    inner = *ctx.s(inner)?.stats.at(0)?;

    // If the catch statement contains a simple try catch, then it's a nonnull resource
    if ctx.s(inner)?.type_ == StatementType::TryCatch {
      if ctx.s(inner)?.stats.is_empty() {
        return Ok(false);
      }

      if !catch_var_type_is_throwable(ctx, inner)? {
        return Ok(false);
      }

      let in_try = *ctx.s(inner)?.stats.at(0)?;

      // Catch block contains a basic block inside which has the closeable invocation
      if ctx.s(in_try)?.type_ == StatementType::BasicBlock {
        if let Some(first) = exprs_of(ctx, in_try)?.first().copied() {
          if is_closeable(ctx, first)? {
            closeable = ctx.e(first)?.as_invocation().and_then(|i| i.instance);
          }
        }
      }
    }

    // Nullable resource, contains null checks
    if ctx.s(inner)?.type_ == StatementType::If {
      let if_case = if_::condition(ctx, head_exprent(ctx, inner)?)?;

      if ctx.e(if_case)?.as_function().is_some() {
        // Will look like "if (!(!(var != null)))"
        let func = unwrap_negations(ctx, if_case)?;
        let f = ctx.e(func)?.as_function().ok_or_else(|| DecompError::class_cast("not a function"))?;

        let check = f.operand(0)?;

        // If it's not a var, end processing early
        if !ctx.e(check)?.is_var() {
          return Ok(false);
        }

        // Make sure it's checking against null
        let op1 = f.operand(1)?;
        if get_expr_type(ctx, op1)? == VARTYPE_NULL {
          // Ensured that the if stat is a null check
          inner = match ctx.s(inner)?.as_if().and_then(|d| d.ifstat) {
            Some(i) => i,
            None => return Ok(false),
          };

          // Process try catch inside of if statement
          if ctx.s(inner)?.type_ == StatementType::TryCatch && !ctx.s(inner)?.stats.is_empty() {
            if !catch_var_type_is_throwable(ctx, inner)? {
              return Ok(false);
            }

            let in_try = *ctx.s(inner)?.stats.at(0)?;

            if ctx.s(in_try)?.type_ == StatementType::BasicBlock {
              if let Some(first) = exprs_of(ctx, in_try)?.first().copied() {
                // Check for closable invocation
                if is_closeable(ctx, first)? {
                  closeable = ctx.e(first)?.as_invocation().and_then(|i| i.instance);
                  nullable = true;

                  // Double check that the variables in the null check and the closeable match
                  let cp = match closeable {
                    Some(c) => ctx.e(c)?.as_var().map(|v| v.var_version_pair()),
                    None => None,
                  };
                  let kp = ctx.e(check)?.as_var().map(|v| v.var_version_pair());
                  if cp != kp {
                    closeable = None;
                  }
                }
              }
            }
          }
        }
      }
    }
  }

  // Didn't find an autocloseable, return early
  let closeable = match closeable {
    Some(c) => c,
    None => return Ok(false),
  };

  let destinations = find_exitpoints(ctx, try_statement)?;
  if destinations.is_empty() {
    return Ok(false);
  }

  let mut check = Some(try_statement);
  let mut preds: Vec<EdgeId> = Vec::new();
  while let Some(c) = check {
    if !preds.is_empty() {
      break;
    }
    preds = ctx.get_predecessor_edges(c, TYPE_REGULAR)?.into_vec();
    check = ctx.s(c)?.parent;
  }

  let edge = match preds.first() {
    Some(e) => *e,
    None => return Ok(false),
  };

  let source = ctx.edge(edge)?.source;
  if ctx.s(source)?.type_ != StatementType::BasicBlock {
    return Ok(false);
  }

  let assignment = match find_resource_def(ctx, closeable, source)? {
    Some(a) => a,
    None => return Ok(false),
  };

  for destination in &destinations {
    if !is_valid(ctx, *destination, closeable, nullable)? {
      return Ok(false);
    }
  }

  for destination in &destinations {
    remove_close(ctx, *destination, nullable)?;
  }

  remove_equal_exprent(ctx, source, assignment)?;

  // Add resource assignment to try
  if let Some(d) = ctx.sm(try_statement)?.as_catch_mut() {
    d.resources.insert(0, assignment);
  }

  // Get catch block
  let remove = *ctx.s(try_statement)?.stats.at(1)?;

  // Flatten references to statement
  sequence_helper::destroy_and_flatten_statement(ctx, remove)?;

  // Destroy catch block
  ctx.sm(try_statement)?.stats.remove(1)?;

  // Check for synthetic variable in the case that the resource is just a variable or field
  let (a_left, a_right) = ctx.e(assignment)?.as_assignment().map(|a| (a.left, a.right)).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
  if ctx.e(a_left)?.is_var()
    && (ctx.e(a_right)?.is_var() || ctx.e(a_right)?.as_field().is_some())
    && !var::is_var_referenced_in_stat(ctx, a_left, try_statement, &[])?
  {
    if let Some(d) = ctx.sm(try_statement)?.as_catch_mut() {
      if let Some(slot) = d.resources.first_mut() {
        *slot = a_right;
      }
    }
  }

  // Find the destinations again, as we might have changed them in previous processing.
  let destinations = find_exitpoints(ctx, try_statement)?;

  for destination in destinations {
    let mut exit_stat = destination;

    // Hop through any empty blocks
    let mut guard = 0usize;
    loop {
      let s = ctx.s(exit_stat)?;
      if s.type_ != StatementType::BasicBlock || !exprs_of(ctx, exit_stat)?.is_empty() {
        break;
      }
      let succs = ctx.get_all_successor_edges(exit_stat)?;
      if succs.len() != 1 {
        break;
      }
      exit_stat = ctx.edge(*succs.first().ok_or_else(|| DecompError::index("edge"))?)?.destination;
      guard += 1;
      if guard > ctx.arena.stats.len() + 1 {
        return Err(DecompError::illegal_state("cyclic empty block chain"));
      }
    }

    // Check for "return var<idx>;"
    if ctx.s(exit_stat)?.type_ != StatementType::BasicBlock {
      continue;
    }
    let block_exprs = exprs_of(ctx, exit_stat)?.clone();
    if block_exprs.len() != 1 {
      continue;
    }
    let exit = *block_exprs.first().ok_or_else(|| DecompError::index("expression"))?;
    let exit_value = match ctx.e(exit)?.as_exit() {
      Some(x) if x.exit_type == ExitType::Return => x.value,
      _ => continue,
    };

    // Does this return block have a single break statement to it?
    let breaks = ctx.get_predecessor_edges(destination, TYPE_BREAK)?;
    if breaks.len() != 1 {
      continue;
    }
    let set_exit = ctx.edge(*breaks.first().ok_or_else(|| DecompError::index("edge"))?)?.source;
    if ctx.s(set_exit)?.type_ != StatementType::BasicBlock {
      continue;
    }

    // Check for "var<idx> = <expr>;" at the end of the try with resources
    let set_exprs = exprs_of(ctx, set_exit)?.clone();
    let assign = match set_exprs.last() {
      Some(a) => *a,
      None => continue,
    };
    let (variable, assign_right) = match ctx.e(assign)?.as_assignment() {
      Some(a) if ctx.e(a.left)?.is_var() => (a.left, a.right),
      _ => continue,
    };

    // Is the variable in the exit and the variable in the try with resources the same?
    let exit_value = match exit_value {
      Some(v) => v,
      None => continue,
    };
    if !ops::equals_versions(ctx, variable, exit_value)? {
      continue;
    }
    let top = ctx.get_top_parent(try_statement)?;
    if var::is_var_referenced_in_stat(ctx, variable, top, &[exit_value])? {
      continue;
    }

    // Then remove the return and inline it into the try
    ops::replace_exprent(ctx, exit, exit_value, assign_right)?;
    if let Some(l) = ctx.sm(set_exit)?.exprents.as_mut() {
      if let Some(slot) = l.last_mut() {
        *slot = exit;
      }
    }
    ctx.replace_with_empty(exit_stat)?;
  }

  Ok(true)
}

fn is_valid(ctx: &mut Ctx, stat: StatId, closeable: ExprId, nullable: bool) -> Result<bool> {
  if nullable {
    // Check for if statement that contains a null check and a close()
    if ctx.s(stat)?.type_ == StatementType::If {
      let condition = if_::condition(ctx, head_exprent(ctx, stat)?)?;

      if ctx.e(condition)?.as_function().is_some() {
        // This can sometimes be double inverted negative conditions too, handle that case
        let func = unwrap_negations(ctx, condition)?;
        let f = ctx.e(func)?.as_function().ok_or_else(|| DecompError::class_cast("not a function"))?;

        // Ensure the exprent is the one we want to remove
        if f.func_type == FunctionType::Ne {
          let op0 = f.operand(0)?;
          if ctx.e(op0)?.is_var() {
            let op1 = f.operand(1)?;
            if get_expr_type(ctx, op1)? == VARTYPE_NULL {
              let p0 = ctx.e(op0)?.as_var().map(|v| v.var_version_pair());
              let pc = ctx.e(closeable)?.as_var().map(|v| v.var_version_pair());
              if p0.is_some() && p0 == pc {
                return Ok(true);
              }
            }
          }
        }
      }
    }
  } else if ctx.s(stat)?.type_ == StatementType::BasicBlock {
    if let Some(exprent) = ctx.s(stat)?.exprents.as_ref().and_then(|l| l.first().copied()) {
      if let Some(inv) = ctx.e(exprent)?.as_invocation() {
        // Ensure the var exprent we want to remove is the right one
        if let Some(inst) = inv.instance {
          if ctx.e(inst)?.is_var() && ops::equals(ctx, inst, closeable)? && is_closeable(ctx, exprent)? {
            return Ok(true);
          }
        }
      }
    }
  }
  Ok(false)
}

fn remove_close(ctx: &mut Ctx, statement: StatId, nullable: bool) -> Result<()> {
  if nullable {
    // Breaking out of parent, remove label
    // TODO: The underlying problem is that empty labeled basic blocks remove their label but the edge is marked as labeled and explicit.
    let edges = ctx.get_all_successor_edges(statement)?;
    let parent = ctx.s(statement)?.parent;
    let first_closure_is_parent = match edges.first() {
      Some(e) => ctx.edge(*e)?.closure == parent,
      None => false,
    };
    if first_closure_is_parent {
      sequence_helper::destroy_and_flatten_statement(ctx, statement)?;
    } else {
      let first = ctx.first(statement)?;
      for edge in ctx.get_all_successor_edges(first)? {
        let dest = ctx.edge(edge)?.destination;
        ctx.remove_predecessor(dest, edge)?;
      }

      let ifstat = ctx
        .s(statement)?
        .as_if()
        .ok_or_else(|| DecompError::class_cast("not an IfStatement"))?
        .ifstat
        .ok_or_else(|| DecompError::null("if statement without body"))?;
      for edge in ctx.get_all_successor_edges(ifstat)? {
        let (dest, closure) = {
          let e = ctx.edge(edge)?;
          (e.destination, e.closure)
        };
        ctx.remove_predecessor(dest, edge)?;

        if let Some(c) = closure {
          ctx.sm(c)?.label_edges.shift_remove(&edge);
        }
      }

      // Keep the label as it's not the parent
      ctx.replace_with_empty(statement)?;
    }
  } else if let Some(l) = ctx.sm(statement)?.exprents.as_mut() {
    if l.is_empty() {
      return Err(DecompError::index("Index 0 out of bounds for length 0"));
    }
    l.remove(0);
  } else {
    return Err(DecompError::null("statement without expressions"));
  }
  Ok(())
}

/// `findExitpoints(stat)`: destinations of the edges leaving the statement.
fn find_exitpoints(ctx: &Ctx, stat: StatId) -> Result<IndexSet<StatId>> {
  let mut edges = IndexSet::default();
  let first = ctx.first(stat)?;
  find_edges_leaving(ctx, first, stat, &mut edges)?;

  let mut res = IndexSet::default();
  for e in edges {
    res.insert(ctx.edge(e)?.destination);
  }
  Ok(res)
}

/// `findEdgesLeaving(curr, check, edges)`
pub fn find_edges_leaving(ctx: &Ctx, curr: StatId, check: StatId, edges: &mut IndexSet<EdgeId>) -> Result<()> {
  find_edges_leaving_ext(ctx, curr, check, edges, false)
}

/// `findEdgesLeaving(curr, check, edges, allowExit)`
pub fn find_edges_leaving_ext(ctx: &Ctx, curr: StatId, check: StatId, edges: &mut IndexSet<EdgeId>, allow_exit: bool) -> Result<()> {
  let mut found: HashMap<StatId, HashSet<StatId>> = HashMap::new();
  find_edges_leaving_rec(ctx, curr, check, edges, allow_exit, &mut found)
}

fn find_edges_leaving_rec(
  ctx: &Ctx,
  curr: StatId,
  check: StatId,
  edges: &mut IndexSet<EdgeId>,
  allow_exit: bool,
  found: &mut HashMap<StatId, HashSet<StatId>>,
) -> Result<()> {
  let _g = depth::guard()?;
  for edge in ctx.get_all_successor_edges(curr)? {
    let (dest, explicit) = {
      let e = ctx.edge(edge)?;
      (e.destination, e.explicit)
    };
    if !ctx.contains_statement(check, dest)? && (allow_exit || ctx.s(dest)?.type_ != StatementType::DummyExit) {
      // Check if the edge is either explicit or isn't implicit to an already found edge
      let mut all_match = true;
      if !explicit {
        for (k, v) in found.iter() {
          if ctx.contains_statement(*k, curr)? && v.contains(&dest) {
            all_match = false;
            break;
          }
        }
      }
      if explicit || all_match {
        edges.insert(edge);
        found.entry(curr).or_default().insert(dest);
      }
    }
  }

  for stat in ctx.stats_of(curr)? {
    find_edges_leaving_rec(ctx, stat, check, edges, allow_exit, found)?;
  }
  Ok(())
}

/// `unwrapNegations(func)`
fn unwrap_negations(ctx: &Ctx, func: ExprId) -> Result<ExprId> {
  let mut func = func;
  let mut guard = 0usize;
  while let Some(f) = ctx.e(func)?.as_function() {
    if f.func_type != FunctionType::BoolNot {
      break;
    }
    let expr = f.operand(0)?;
    if ctx.e(expr)?.as_function().is_some() {
      func = expr;
    } else {
      break;
    }
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("cyclic expression"));
    }
  }
  Ok(func)
}

fn find_resource_def(ctx: &Ctx, var: ExprId, prev_statement: StatId) -> Result<Option<ExprId>> {
  let pair = ctx.e(var)?.as_var().map(|v| v.var_version_pair()).ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
  for exp in exprs_of(ctx, prev_statement)? {
    if let Some(ass) = ctx.e(*exp)?.as_assignment() {
      // cannot use equals as var's varType may be unknown and not match
      if let Some(left) = ctx.e(ass.left)?.as_var() {
        if left.var_version_pair() == pair {
          return Ok(Some(*exp));
        }
      }
    }
  }
  Ok(None)
}

fn is_closeable(ctx: &Ctx, exp: ExprId) -> Result<bool> {
  if let Some(inv) = ctx.e(exp)?.as_invocation() {
    if inv.name == "close" && inv.string_descriptor == "()V" {
      if let Some(inst) = inv.instance {
        if ctx.e(inst)?.is_var() {
          return Ok(instance_of(&inv.classname, "java/lang/AutoCloseable"));
        }
      }
    }
  }
  Ok(false)
}

fn fix_resource_assignment(ctx: &mut Ctx, ass: ExprId, statement: StatId) -> Result<()> {
  let exprs = match &ctx.s(statement)?.exprents {
    Some(e) => e.clone(),
    None => return Ok(()),
  };
  let ass_left = ctx.e(ass)?.as_assignment().map(|a| a.left).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
  for (i, exp) in exprs.iter().enumerate() {
    let (l, r) = match ctx.e(*exp)?.as_assignment() {
      Some(a) => (a.left, a.right),
      None => continue,
    };
    if ops::equals(ctx, ass_left, l)? && get_expr_type(ctx, r)? != VARTYPE_NULL {
      if let Some(a) = ctx.em(ass)?.as_assignment_mut() {
        a.right = r;
      }
      if let Some(lst) = ctx.sm(statement)?.exprents.as_mut() {
        if i < lst.len() {
          lst.remove(i);
        }
      }
      break;
    }
  }
  Ok(())
}

fn remove_redundant_throw(ctx: &mut Ctx, init_block: StatId, catch_stat: StatId) -> Result<bool> {
  let n = ctx.s(catch_stat)?.stats.len();
  if n <= 1 {
    return Ok(false);
  }
  let mut removed = false;
  let mut temp: Option<StatId> = None;
  let mut i = 1usize;
  while i < ctx.s(catch_stat)?.stats.len() {
    let t = *ctx.s(catch_stat)?.stats.at(i)?;
    temp = Some(t);

    if ctx.s(t)?.type_ == StatementType::BasicBlock {
      if let Some(texprs) = ctx.s(t)?.exprents.clone() {
        let var_i = {
          let d = ctx.s(catch_stat)?.as_catch().ok_or_else(|| DecompError::class_cast("not a CatchStatement"))?;
          *d.vars.get(i - 1).ok_or_else(|| DecompError::index("catch variable index"))?
        };
        if texprs.len() >= 2 && var::get_var_type(ctx, var_i)?.val() == THROWABLE {
          let last = *texprs.last().ok_or_else(|| DecompError::index("expression"))?;
          if let Some(exit) = ctx.e(last)?.as_exit() {
            if exit.exit_type == ExitType::Throw {
              let value = exit.value.ok_or_else(|| DecompError::null("throw without value"))?;
              if ops::equals(ctx, value, var_i)? {
                if let Some(d) = ctx.sm(catch_stat)?.as_catch_mut() {
                  if i - 1 < d.exctstrings.len() {
                    d.exctstrings.remove(i - 1);
                  } else {
                    return Err(DecompError::index("exception strings index"));
                  }
                  if i - 1 < d.vars.len() {
                    d.vars.remove(i - 1);
                  }
                }
                ctx.sm(catch_stat)?.stats.remove(i)?;

                for edge in ctx.get_all_successor_edges(t)? {
                  let source = ctx.edge(edge)?.source;
                  ctx.remove_successor(source, edge)?;
                }

                removed = true;
                break;
              }
            }
          }
        }
      }
    }
    i += 1;
  }

  let temp = match temp {
    Some(t) if removed => t,
    _ => return Ok(false),
  };
  let texprs = exprs_of(ctx, temp)?.clone();
  let second_last = *texprs.get(texprs.len().wrapping_sub(2)).ok_or_else(|| DecompError::index("expression"))?;
  let assignment_left = match ctx.e(second_last)?.as_assignment() {
    Some(a) => a.left,
    None => return Ok(false),
  };
  if get_expr_type(ctx, assignment_left)?.val() == THROWABLE {
    let iexprs = exprs_of(ctx, init_block)?.clone();
    for exprent in iexprs {
      let l = match ctx.e(exprent)?.as_assignment() {
        Some(a) => a.left,
        None => continue,
      };
      if ops::equals(ctx, l, assignment_left)? {
        remove_equal_exprent(ctx, init_block, exprent)?;
        return Ok(true);
      }
    }
  }
  Ok(false)
}
