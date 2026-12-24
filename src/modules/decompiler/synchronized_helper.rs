//! Port of `SynchronizedHelper`: cleanup of synchronized monitor variables.

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId, VarProcId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::{helpers, ops, var};
use crate::modules::decompiler::stats::StatementType;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::gen::var_type::{VARTYPE_OBJECT, VARTYPE_STRING};
use crate::util::depth;

fn monitor_value(ctx: &Ctx, mon: ExprId) -> Result<ExprId> {
  ctx.e(mon)?.as_monitor().map(|m| m.value).ok_or_else(|| DecompError::class_cast("not a MonitorExprent"))
}

/// `MonitorExprent.replaceExprent(oldExpr, newExpr)`
fn monitor_replace(ctx: &mut Ctx, mon: ExprId, old: ExprId, new: ExprId) -> Result<()> {
  if let Some(m) = ctx.em(mon)?.as_monitor_mut() {
    if m.value == old {
      m.value = new;
    }
  }
  Ok(())
}

/// `cleanSynchronizedVar(stat)`
pub fn clean_synchronized_var(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;
  for st in ctx.stats_of(stat)? {
    res |= clean_synchronized_var(ctx, st)?;
  }

  if ctx.s(stat)?.type_ != StatementType::Synchronized {
    return Ok(res);
  }
  let mon = match ctx.s(stat)?.as_sync().and_then(|d| d.head) {
    Some(h) if ctx.e(h)?.as_monitor().is_some() => h,
    _ => return Ok(res),
  };

  let first = ctx.first(stat)?;
  let exprents = ctx.s(first)?.exprents.clone().ok_or_else(|| DecompError::null("statement without expressions"))?;
  let parent = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
  for e in exprents {
    let (left, right) = match ctx.e(e)?.as_assignment() {
      Some(a) => (a.left, a.right),
      None => continue,
    };
    if !ctx.e(left)?.is_var() {
      continue;
    }
    let mon_value = monitor_value(ctx, mon)?;

    // Check for synthetic variable assignment
    if ops::equals(ctx, left, mon_value)? && !var::is_var_referenced_in_stat(ctx, left, parent, &[mon_value])? {
      remove_equal(ctx, first, e)?;
      let bc = ctx.e(mon_value)?.bytecode.clone();
      ctx.em(mon)?.add_bytecode_offsets(bc.as_ref());
      monitor_replace(ctx, mon, mon_value, right)?;
      res = true;
      break;
    } else if ops::equals(ctx, right, mon_value)? && !var::is_var_referenced_in_stat(ctx, left, parent, &[])? {
      remove_equal(ctx, first, e)?;
      res = true;
      break;
    }
  }
  Ok(res)
}

/// `List.remove(Object)`
fn remove_equal(ctx: &mut Ctx, stat: StatId, e: ExprId) -> Result<()> {
  let list = ctx.s(stat)?.exprents.clone().ok_or_else(|| DecompError::null("statement without expressions"))?;
  for (i, x) in list.iter().enumerate() {
    if ops::equals(ctx, *x, e)? {
      if let Some(l) = ctx.sm(stat)?.exprents.as_mut() {
        if i < l.len() {
          l.remove(i);
        }
      }
      break;
    }
  }
  Ok(())
}

/// `insertSink(root, varProcessor, stat)`
pub fn insert_sink(ctx: &mut Ctx, root: StatId, var_processor: VarProcId, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let res = false;
  for st in ctx.stats_of(stat)? {
    insert_sink(ctx, root, var_processor, st)?;
  }

  if ctx.s(stat)?.type_ != StatementType::Synchronized {
    return Ok(res);
  }
  let mon = ctx.s(stat)?.as_sync().and_then(|d| d.head).ok_or_else(|| DecompError::null("synchronized statement without head"))?;
  let value = monitor_value(ctx, mon)?;

  if let Some(c) = ctx.e(value)?.as_const() {
    if !c.const_type.is_constant(&VARTYPE_STRING) && !c.const_type.is_generic_instance() {
      // Somehow created a const monitor, add assignment of object to ensure that it functions
      let index = ctx.next_var_index()?;

      let var_ex = cons::new_var(ctx, index, Some(VARTYPE_OBJECT), Some(var_processor), None);
      // Doesn't track var type without this, ends up as <unknown>!
      ctx.varproc_mut(var_processor)?.set_var_type(VarVersionPair::new(index, 0), VARTYPE_OBJECT);

      let assign = cons::new_assignment(ctx, var_ex, value, None, None);
      monitor_replace(ctx, mon, value, assign)?;
      let bc = ctx.e(value)?.bytecode.clone();
      ctx.em(assign)?.add_bytecode_offsets(bc.as_ref());
      ctx.root_add_comment(root, "$VF: Added assignment to ensure synchronized validity", false)?;
    }
  } else if ctx.e(value)?.as_invocation().is_some() && helpers::is_boxing_call(ctx, value)? {
    // Force boxing for monitor
    if let Some(inv) = ctx.em(value)?.as_invocation_mut() {
      inv.can_ignore_boxing = false;
    }
  }
  Ok(res)
}
