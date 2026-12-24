//! Port of `GenericsProcessor`.

use crate::error::Result;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::exps::inferred::get_inferred_expr_type;
use crate::modules::decompiler::exps::invocation_java::get_desc;
use crate::modules::decompiler::exps::ops;
use crate::util::depth;

/// `GenericsProcessor.qualifyChains(stat)`:
/// `Comparator.comparing(...).thenComparing(...) -> Comparator.<...>comparing(...).thenComparing(...)`
pub fn qualify_chains(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  if let Some(exprents) = ctx.s(stat)?.exprents.clone() {
    for exprent in exprents {
      res |= qualify_chain(ctx, exprent)?;
    }
  }

  for st in ctx.stats_of(stat)? {
    res |= qualify_chains(ctx, st)?;
  }

  Ok(res)
}

fn qualify_chain(ctx: &mut Ctx, exp: ExprId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  for expr in ops::get_all_exprents(ctx, exp)? {
    res |= qualify_chain(ctx, expr)?;
  }

  if ctx.e(exp)?.as_invocation().is_some() {
    res |= qualify_invocation_chain(ctx, exp)?;
  }

  Ok(res)
}

/// `NewExprent.doesClassHaveMethodsNamedSame()`
fn does_class_have_methods_named_same(ctx: &Ctx, id: ExprId) -> Result<bool> {
  let n = match ctx.e(id)?.as_new() {
    Some(n) => n,
    None => return Ok(false),
  };
  if n.lambda && n.method_reference {
    if let Some(node) = ctx.class_node(n.new_type.val()) {
      let li = ctx.node(node)?.lambda()?;
      let name = li.content_method_name.clone();
      let content_class = match ctx.class_node(&li.content_class_name) {
        Some(c) => c,
        None => return Ok(false),
      };

      let mut found_one = false;
      for method in ctx.node(content_class)?.class_struct.get_methods().iter() {
        if method.name == name {
          if found_one {
            return Ok(true);
          }
          found_one = true;
        }
      }
    }
  }
  Ok(false)
}

fn qualify_invocation_chain(ctx: &mut Ctx, invoc: ExprId) -> Result<bool> {
  let mut chain: Vec<ExprId> = vec![invoc];
  let mut temp = invoc;
  let mut guard = 0usize;
  while let Some(instance) = ctx.e(temp)?.as_invocation().and_then(|i| i.instance) {
    if ctx.e(instance)?.as_invocation().is_none() {
      break;
    }
    temp = instance;
    chain.push(temp);
    guard += 1;
    if guard > 100_000 {
      return Err(crate::error::DecompError::illegal_state("invocation chain does not terminate"));
    }
  }

  if chain.len() <= 1 {
    return Ok(false);
  }

  let last = *chain.last().unwrap_or(&invoc);
  let mut found_lambda = false;
  let params = ctx.e(last)?.as_invocation().map(|i| i.lst_parameters.clone()).unwrap_or_default();
  for parameter in params {
    if let Some(n) = ctx.e(parameter)?.as_new() {
      if n.lambda {
        if n.method_reference && !does_class_have_methods_named_same(ctx, parameter)? {
          continue;
        }
        found_lambda = true;
        break;
      }
    }
  }
  if !found_lambda {
    return Ok(false);
  }

  get_inferred_expr_type(ctx, last, None)?;
  let last_desc = match get_desc(ctx, last)? {
    Some(d) => d,
    None => return Ok(false),
  };
  let base_types = match &last_desc.signature() {
    Some(s) => s.type_parameters.clone(),
    None => return Ok(false),
  };
  let ret_type = ctx.e(last)?.as_invocation().map(|i| i.descriptor.ret.clone()).unwrap_or(crate::structs::gen::var_type::VARTYPE_VOID);

  for expr in &chain {
    let r = ctx.e(*expr)?.as_invocation().map(|i| i.descriptor.ret.clone()).unwrap_or(crate::structs::gen::var_type::VARTYPE_VOID);
    if !r.higher_equal_in_lattice_than(&ret_type) {
      return Ok(false);
    }
  }

  for expr in &chain {
    // Set descriptor
    // TODO: is this doing too much? should we just set manually?
    get_inferred_expr_type(ctx, *expr, None)?;

    let mt = match get_desc(ctx, *expr)? {
      Some(m) => m,
      None => return Ok(false),
    };

    let descriptor = match mt.signature() {
      Some(d) => d,
      None => return Ok(false),
    };

    for cur_param in &descriptor.type_parameters {
      if base_types.contains(cur_param) {
        if let Some(i) = ctx.em(last)?.as_invocation_mut() {
          i.force_generic_qualification = true;
        }
        return Ok(true);
      }
    }
  }

  Ok(false)
}
