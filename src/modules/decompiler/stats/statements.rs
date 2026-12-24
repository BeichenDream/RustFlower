//! Port of `Statements`: small statement queries used by the class level processors.

use crate::error::Result;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, MethodId, StatId, WrapperId};
use crate::modules::decompiler::exps::InvFuncType;
use crate::modules::decompiler::stats::StatementType;
use crate::util::depth;

/// `Statements.findFirstData(stat)`: the first basic block holding expressions.
pub fn find_first_data(ctx: &Ctx, stat: StatId) -> Result<Option<StatId>> {
  let _g = depth::guard()?;
  let s = ctx.s(stat)?;
  if s.exprents.is_some() {
    return Ok(Some(stat));
  } else if ctx.is_labeled(stat)? {
    // FIXME: Why??
    return Ok(None);
  }

  match s.type_ {
    StatementType::Sequence | StatementType::If | StatementType::Root | StatementType::Switch | StatementType::Synchronized => match s.first {
      Some(f) => find_first_data(ctx, f),
      None => Err(crate::error::DecompError::null("statement without first child")),
    },
    _ => Ok(None),
  }
}

/// `Statements.isInvocationInitConstructor(inv, method, wrapper, withThis)`
pub fn is_invocation_init_constructor(ctx: &Ctx, inv: ExprId, method: MethodId, wrapper: WrapperId, with_this: bool) -> Result<bool> {
  let i = match ctx.e(inv)?.as_invocation() {
    Some(i) => i,
    None => return Ok(false),
  };
  if i.functype == InvFuncType::Init {
    if let Some(instance) = i.instance {
      if let Some(inst_var) = ctx.e(instance)?.as_var() {
        let var_pair = inst_var.var_version_pair();
        let vp = ctx.method(method)?.varproc;
        if ctx.varproc(vp)?.this_vars.contains_key(&var_pair) {
          // any this instance. TODO: Restrict to current class?
          return Ok(with_this || ctx.wrapper(wrapper)?.class_struct.qualified_name != i.classname);
        }
      }
    }
  }
  Ok(false)
}
