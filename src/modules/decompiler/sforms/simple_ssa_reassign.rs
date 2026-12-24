//! Port of `SimpleSSAReassign`: turns all SSA assigned variables with versions > 1 into
//! new variable indices (a much simpler variant of `VarVersionsProcessor`).

use foldhash::{HashMap, HashMapExt};

use crate::error::Result;
use crate::fernflower::collectors::counter_container as cc;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::exps::{ops, STACK_BASE};
use crate::modules::decompiler::sforms::sforms_constructor::SFormsConstructor;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::util::depth;

/// `reassignSSAForm(ssa, root)`: returns the rewritten variable index per backing
/// instruction (keyed by the instruction identity).
pub fn reassign_ssa_form(ctx: &mut Ctx, ssa: &SFormsConstructor, root: StatId) -> Result<HashMap<u32, i32>> {
  let version_lookup = ssa.get_simple_reverse_phi_lookup()?;
  // The tree is unchanged until the rewrite. Reuse the variables in their original visiting order.
  let vars = find_all_vars(ctx, root)?;
  let mut counter = ctx.counter_ref()?.get_counter(cc::VAR_COUNTER);

  // Find rewrite map
  let mut new_vers: HashMap<VarVersionPair, i32> = HashMap::new();
  for &var in &vars {
    let vvp = match ctx.e(var)?.as_var() {
      Some(v) => v.var_version_pair(),
      None => continue,
    };
    let version = version_lookup.get(&vvp).copied().unwrap_or(vvp.version);

    // When encountering an unseen variable, increment and get counter for next index
    if version > 1 && vvp.var < STACK_BASE {
      let base = VarVersionPair::new(vvp.var, version);
      let new_index = *new_vers.entry(base).or_insert_with(|| {
        counter = counter.wrapping_add(1);
        counter
      });

      if base != vvp {
        new_vers.insert(vvp, new_index);
      }
    }
  }

  // Perform rewrite
  let mut rewrite_map: HashMap<u32, i32> = HashMap::new();
  if new_vers.is_empty() {
    return Ok(rewrite_map);
  }
  for var in vars {
    let vvp = match ctx.e(var)?.as_var() {
      Some(v) => v.var_version_pair(),
      None => continue,
    };

    // Rewrite single variable
    if let Some(new_idx) = new_vers.get(&vvp).copied() {
      if let Some(v) = ctx.em(var)?.as_var_mut() {
        v.index = new_idx;
        v.version = 1;

        // If the backing instruction is known (and it should be!), add it to the rewritten map
        // The instruction itself isn't modified to prevent accidental pollution.
        if let Some(uid) = v.backing {
          rewrite_map.insert(uid, new_idx);
        }
      }
    }
  }

  Ok(rewrite_map)
}

/// All variable expressions of a statement tree, in visiting order.
fn find_all_vars(ctx: &Ctx, stat: StatId) -> Result<Vec<ExprId>> {
  let mut out = Vec::new();
  find_all_vars_stat(ctx, stat, &mut out)?;
  Ok(out)
}

fn find_all_vars_stat(ctx: &Ctx, stat: StatId, out: &mut Vec<ExprId>) -> Result<()> {
  let _g = depth::guard()?;
  match &ctx.s(stat)?.exprents {
    None => {
      for st in ctx.stats_of(stat)? {
        find_all_vars_stat(ctx, st, out)?;
      }
      for exprent in ctx.get_stat_exprents(stat)? {
        find_all_vars_expr(ctx, exprent, out)?;
      }
    }
    Some(exprents) => {
      for exprent in exprents {
        find_all_vars_expr(ctx, *exprent, out)?;
      }
    }
  }
  Ok(())
}

fn find_all_vars_expr(ctx: &Ctx, exprent: ExprId, out: &mut Vec<ExprId>) -> Result<()> {
  for expr in ops::get_all_exprents_self(ctx, exprent, true)? {
    if ctx.e(expr)?.is_var() {
      out.push(expr);
    }
  }
  Ok(())
}
