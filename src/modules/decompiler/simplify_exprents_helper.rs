//! Port of `SimplifyExprentsHelper`: expression level simplifications that run together with
//! the stack variable simplification.

use std::collections::VecDeque;
use foldhash::{HashMap, HashMapExt, HashSet};
use std::sync::Arc;

use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{helpers, if_, ops, var, ExitType, FunctionType, InvFuncType, InvocationType, MULTIPLE_USES, SIDE_EFFECTS_FREE};
use crate::modules::decompiler::if_helper;
use crate::modules::decompiler::match_engine::{MatchEngine, MatchValue, Matchable};
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::sforms::sforms_constructor::SFormsConstructor;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK};
use crate::modules::decompiler::stats::{StatementType, IFTYPE_IFELSE};
use crate::structs::consts::ConstValue;
use crate::structs::gen::var_type::{CodeType, VarType, VARTYPE_CLASS, VARTYPE_INT};
use crate::structs::struct_class::StructClass;
use crate::util::depth;
use crate::util::interpreter_util::make_unique_key;

const CLASS14_PATTERN: [&str; 22] = [
  "statement type:if iftype:if exprsize:-1",
  " exprent position:head type:if",
  "  exprent type:function functype:eq",
  "   exprent type:field name:$fieldname$",
  "   exprent type:constant consttype:null",
  " statement type:basicblock",
  "  exprent position:-1 type:assignment ret:$assignfield$",
  "   exprent type:var index:$var$",
  "   exprent type:field name:$fieldname$",
  " statement type:sequence statsize:2",
  "  statement type:trycatch",
  "   statement type:basicblock exprsize:1",
  "    exprent type:assignment",
  "     exprent type:var index:$var$",
  "     exprent type:invocation invclass:java/lang/Class signature:forName(Ljava/lang/String;)Ljava/lang/Class;",
  "      exprent position:0 type:constant consttype:string constvalue:$classname$",
  "   statement type:basicblock exprsize:1",
  "    exprent type:exit exittype:throw",
  "  statement type:basicblock exprsize:1",
  "   exprent type:assignment",
  "    exprent type:field name:$fieldname$ ret:$field$",
  "    exprent type:var index:$var$",
];

// --------------------------------------------------------------------------
// access to the expression list of a basic block
// --------------------------------------------------------------------------

fn list(ctx: &Ctx, stat: StatId) -> Result<&Vec<ExprId>> {
  ctx.s(stat)?.exprents.as_ref().ok_or_else(|| DecompError::null("statement without expression list"))
}

fn list_mut(ctx: &mut Ctx, stat: StatId) -> Result<&mut Vec<ExprId>> {
  ctx.sm(stat)?.exprents.as_mut().ok_or_else(|| DecompError::null("statement without expression list"))
}

fn lget(ctx: &Ctx, stat: StatId, i: usize) -> Result<ExprId> {
  let l = list(ctx, stat)?;
  l.get(i).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i, l.len())))
}

fn lset(ctx: &mut Ctx, stat: StatId, i: usize, e: ExprId) -> Result<()> {
  let l = list_mut(ctx, stat)?;
  let len = l.len();
  *l.get_mut(i).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i, len)))? = e;
  Ok(())
}

fn lremove(ctx: &mut Ctx, stat: StatId, i: usize) -> Result<()> {
  let l = list_mut(ctx, stat)?;
  if i >= l.len() {
    return Err(DecompError::index(format!("Index {} out of bounds for length {}", i, l.len())));
  }
  l.remove(i);
  Ok(())
}

/// `simplifyStackVarsStatement(stat, setReorderedIfs, ssa, cl, firstInvocation)`
pub fn simplify_stack_vars_statement(
  ctx: &mut Ctx,
  stat: StatId,
  set_reordered_ifs: &mut HashSet<i32>,
  ssa: Option<&SFormsConstructor>,
  cl: &Arc<StructClass>,
  first_invocation: bool,
) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  if ctx.s(stat)?.exprents.is_none() {
    let process_class14 = decompiler_context::get_option(prefs::DECOMPILE_CLASS_1_4);

    let mut guard = 0usize;
    loop {
      let mut changed = false;

      for st in ctx.stats_of(stat)? {
        res |= simplify_stack_vars_statement(ctx, st, set_reordered_ifs, ssa, cl, first_invocation)?;

        // collapse composed if's, collapse iff ?: statement,
        // collapse inlined .class property in version 1.4 and before
        changed = if_helper::merge_ifs(ctx, st, set_reordered_ifs)?
          || build_iff(ctx, st, ssa)?
          || (process_class14 && collapse_inlined_class14(ctx, st)?);

        if changed {
          break;
        }

        let first_child = ctx.s(st)?.stats.first().copied();
        if let Some(fc) = first_child {
          if has_qualified_new_get_class(ctx, st, fc)? {
            break;
          }
        }
      }

      res |= changed;
      if !changed {
        break;
      }
      guard += 1;
      if guard > 1_000_000 {
        return Err(DecompError::illegal_state("statement simplification does not terminate"));
      }
    }
  } else {
    res = simplify_stack_vars_exprents(ctx, stat, cl, ssa, first_invocation)?;
  }

  Ok(res)
}

fn simplify_stack_vars_exprents(ctx: &mut Ctx, stat: StatId, cl: &Arc<StructClass>, ssa: Option<&SFormsConstructor>, first_invocation: bool) -> Result<bool> {
  let mut res = false;

  let mut index = 0usize;
  let mut guard = 0usize;
  while index < list(ctx, stat)?.len() {
    guard += 1;
    if guard > 10_000_000 {
      return Err(DecompError::illegal_state("expression simplification does not terminate"));
    }
    let current = lget(ctx, stat, index)?;

    // The constructor pass already visits all children. Only invokedynamic can
    // introduce a lambda, so avoid a second tree walk for other expressions.
    let mut has_dynamic = false;
    if let Some(ret) = is_simple_constructor_invocation(ctx, current, &mut has_dynamic)? {
      lset(ctx, stat, index, ret)?;
      res = true;
      continue;
    }

    if has_dynamic {
      if let Some(ret) = is_lambda(ctx, current, cl)? {
        lset(ctx, stat, index, ret)?;
        res = true;
        continue;
      }
    }

    // remove monitor exit
    if is_monitor_exit(ctx, current)? {
      lremove(ctx, stat, index)?;
      res = true;
      continue;
    }

    // trivial assignment of a stack variable
    if is_trivial_stack_assignment(ctx, current)? {
      lremove(ctx, stat, index)?;
      res = true;
      continue;
    }

    let len = list(ctx, stat)?.len();
    if index == len - 1 {
      break;
    }

    let next = lget(ctx, stat, index + 1)?;

    if index > 0 {
      let prev = lget(ctx, stat, index - 1)?;
      if is_swap_constructor_invocation(ctx, prev, current, next)? {
        lremove(ctx, stat, index - 1)?;
        lremove(ctx, stat, index)?;
        res = true;
        continue;
      }
    }

    if is_assignment_return(ctx, current, next, stat)? {
      lremove(ctx, stat, index)?;
      res = true;
      continue;
    }

    // constructor invocation
    if is_constructor_invocation_remote(ctx, stat, index)? {
      lremove(ctx, stat, index)?;
      res = true;
      continue;
    }

    // remove getClass() invocation, which is part of a qualified new
    if decompiler_context::get_option(prefs::REMOVE_GET_CLASS_NEW) && is_qualified_new_get_class(ctx, current, next)? {
      lremove(ctx, stat, index)?;
      res = true;
      continue;
    }

    // direct initialization of an array
    let arr_count = is_array_initializer(ctx, stat, index)?;
    if arr_count > 0 {
      for _ in 0..arr_count {
        lremove(ctx, stat, index + 1)?;
      }
      res = true;
      continue;
    }

    // add array initializer expression
    if add_array_initializer(ctx, current, next)? {
      lremove(ctx, stat, index + 1)?;
      res = true;
      continue;
    }

    // integer ++expr and --expr  (except for vars!)
    if let Some(func) = is_ppi_or_mmi(ctx, current)? {
      lset(ctx, stat, index, func)?;
      res = true;
      continue;
    }

    // expr++ and expr--
    if is_ipp_or_imm(ctx, current, next)? || is_ipp_or_imm2(ctx, current, next)? {
      lremove(ctx, stat, index + 1)?;
      res = true;
      continue;
    }

    // assignment on stack
    if is_stack_assignment(ctx, current, next)? {
      lremove(ctx, stat, index + 1)?;
      res = true;
      continue;
    }

    if is_inlined_method_reference_assign(ctx, ssa, current, next)? {
      lremove(ctx, stat, index)?;
      res = true;
      continue;
    }

    if !first_invocation && is_stack_assignment2(ctx, current, next)? {
      lremove(ctx, stat, index + 1)?;
      res = true;
      continue;
    }

    if first_invocation && inline_ppi_and_mmi(ctx, current, next)? {
      lremove(ctx, stat, index)?;
      res = true;
      continue;
    }

    index += 1;
  }

  Ok(res)
}

fn add_array_initializer(ctx: &mut Ctx, first: ExprId, second: ExprId) -> Result<bool> {
  let (as_left, as_right) = match ctx.e(first)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(false),
  };
  let new_elems = match ctx.e(as_right)?.as_new() {
    Some(n) if !n.lst_array_elements.is_empty() => n.lst_array_elements.clone(),
    _ => return Ok(false),
  };
  if !ctx.e(as_left)?.is_var() {
    return Ok(false);
  }
  let (aas_left, aas_right) = match ctx.e(second)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(false),
  };
  let (arr_array, arr_index) = match ctx.e(aas_left)?.as_array() {
    Some(a) => (a.array, a.index),
    None => return Ok(false),
  };
  if !ctx.e(arr_array)?.is_var() || !ops::equals(ctx, as_left, arr_array)? || !ctx.e(arr_index)?.is_const() {
    return Ok(false);
  }

  let const_value = ctx.e(arr_index)?.as_const().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?.int_value()?;
  if const_value < 0 || const_value as usize >= new_elems.len() {
    return Ok(false);
  }
  let cv = const_value as usize;
  let init = *new_elems.get(cv).ok_or_else(|| DecompError::index("array element"))?;
  if !ctx.e(init)?.is_const() {
    return Ok(false);
  }
  let arr_type = ctx.e(as_right)?.as_new().map(|n| n.new_type.decrease_array_dim()).ok_or_else(|| DecompError::class_cast("not a NewExprent"))?;
  let default_val = helpers::default_array_value(ctx, &arr_type)?;
  if !ops::equals(ctx, init, default_val)? {
    return Ok(false);
  }

  let temp_expr = aas_right;
  if (ops::get_exprent_use(ctx, temp_expr)? & SIDE_EFFECTS_FREE) == 0 {
    for exprent in new_elems.iter().skip(cv + 1) {
      if (ops::get_exprent_use(ctx, *exprent)? & SIDE_EFFECTS_FREE) == 0 {
        // can't reorder non-side-effect free expressions
        return Ok(false);
      }
    }
  }

  if ops::contains_exprent(ctx, temp_expr, as_left)? {
    return Ok(false);
  }

  let dims = ctx.e(as_right)?.as_new().map(|n| n.new_type.array_dim).unwrap_or(0);
  if let Some(n) = ctx.em(as_right)?.as_new_mut() {
    if let Some(slot) = n.lst_array_elements.get_mut(cv) {
      *slot = temp_expr;
    }
  }

  let set_direct = matches!(ctx.e(temp_expr)?.as_new(), Some(tn) if dims > 1 && !tn.lst_array_elements.is_empty());
  if set_direct {
    if let Some(tn) = ctx.em(temp_expr)?.as_new_mut() {
      tn.direct_array_init = true;
    }
  }
  Ok(true)
}

fn is_array_initializer(ctx: &mut Ctx, stat: StatId, index: usize) -> Result<usize> {
  let current = lget(ctx, stat, index)?;
  let (arr_var, new_expr) = match ctx.e(current)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(0),
  };
  if !ctx.e(arr_var)?.is_var() {
    return Ok(0);
  }
  let (dims, elems_empty) = match ctx.e(new_expr)?.as_new() {
    Some(n) => (n.lst_dims.clone(), n.lst_array_elements.is_empty()),
    None => return Ok(0),
  };
  if get_expr_type(ctx, new_expr)?.array_dim <= 0 || dims.len() != 1 || !elems_empty {
    return Ok(0);
  }
  let const_expr = *dims.first().ok_or_else(|| DecompError::index("array dimension"))?;
  let size = match ctx.e(const_expr)?.as_const() {
    Some(c) => match c.value {
      ConstValue::Int(i) => i,
      _ => return Err(DecompError::class_cast("array size is not an Integer")),
    },
    None => return Ok(0),
  };
  if size == 0 {
    return Ok(0);
  }

  let mut map_init: HashMap<i32, ExprId> = HashMap::new();

  let mut i = 1usize;
  let mut last_impure = -1i32;
  let len = list(ctx, stat)?.len();
  while index + i < len && (i as i64) <= size as i64 {
    let expr = lget(ctx, stat, index + i)?;
    let mut matched = false;
    if let Some((aas_left, aas_right)) = ctx.e(expr)?.as_assignment().map(|a| (a.left, a.right)) {
      if let Some((arr, idx)) = ctx.e(aas_left)?.as_array().map(|a| (a.array, a.index)) {
        if ctx.e(arr)?.is_var() && ops::equals(ctx, arr_var, arr)? {
          if let Some(ic) = ctx.e(idx)?.as_const() {
            // TODO: check for a number type. Failure extremely improbable, but nevertheless...
            let const_value = ic.int_value()?;
            if const_value < size && !map_init.contains_key(&const_value) {
              if (ops::get_exprent_use(ctx, aas_right)? & SIDE_EFFECTS_FREE) == 0 {
                if const_value < last_impure {
                  // can't reorder non-side-effect free expressions
                  break;
                }
                last_impure = const_value;
              }
              if !ops::contains_exprent(ctx, aas_right, arr_var)? {
                map_init.insert(const_value, aas_right);
                i += 1;
                matched = true;
              }
            }
          }
        }
      }
    }
    if !matched {
      break;
    }
  }

  let fraction = map_init.len() as f64 / size as f64;
  let is_stack = ctx.e(arr_var)?.as_var().map(|v| v.stack).unwrap_or(false);

  if (is_stack && fraction > 0.0) || (size <= 7 && fraction >= 0.3) || (size > 7 && fraction >= 0.7) {
    let mut lst_ret = Vec::with_capacity(size.max(0) as usize);

    let new_type = ctx.e(new_expr)?.as_new().map(|n| n.new_type.clone()).ok_or_else(|| DecompError::class_cast("not a NewExprent"))?;
    let array_type = new_type.decrease_array_dim();
    let default_val = helpers::default_array_value(ctx, &array_type)?;
    for _ in 0..size.max(0) {
      lst_ret.push(ops::copy(ctx, default_val)?);
    }

    let dims = new_type.array_dim;
    for (key, temp_expr) in &map_init {
      if let Some(slot) = lst_ret.get_mut(*key as usize) {
        *slot = *temp_expr;
      }
      let set_direct = matches!(ctx.e(*temp_expr)?.as_new(), Some(tn) if dims > 1 && !tn.lst_array_elements.is_empty());
      if set_direct {
        if let Some(tn) = ctx.em(*temp_expr)?.as_new_mut() {
          tn.direct_array_init = true;
        }
      }
    }

    if let Some(n) = ctx.em(new_expr)?.as_new_mut() {
      n.lst_array_elements = lst_ret;
    }
    return Ok(map_init.len());
  }
  Ok(0)
}

/// `var1 = xxx; return var1;` into `return xxx;` (var1 is not a stack variable)
fn is_assignment_return(ctx: &mut Ctx, first: ExprId, second: ExprId, stat: StatId) -> Result<bool> {
  let assignment = match ctx.e(first)?.as_assignment() {
    Some(a) if a.cond_type.is_none() => a.clone(),
    _ => return Ok(false),
  };
  match ctx.e(assignment.left)?.as_var() {
    Some(v) if !v.stack => {}
    _ => return Ok(false),
  }
  let exit_value = match ctx.e(second)?.as_exit() {
    Some(e) if e.exit_type == ExitType::Return => match e.value {
      Some(v) if ctx.e(v)?.is_var() => v,
      _ => return Ok(false),
    },
    _ => return Ok(false),
  };
  if !ops::equals(ctx, assignment.left, exit_value)? {
    return Ok(false);
  }

  // Avoid doing this transform for potential pattern matches, as they should be processed by the pattern matcher first.
  let top = ctx.get_top_parent(stat)?;
  let has_pm = ctx.s(top)?.as_root().map(|r| r.mt.bytecode_version.has_if_pattern_matching()).unwrap_or(false);
  if has_pm {
    if let Some(parent) = ctx.s(stat)?.parent {
      if let Some(d) = ctx.s(parent)?.as_if() {
        if !d.pattern_matched {
          let exprs = list(ctx, stat)?.clone();
          let mut index_of = None;
          for (i, e) in exprs.iter().enumerate() {
            if ops::equals(ctx, *e, first)? {
              index_of = Some(i);
              break;
            }
          }
          let is_cast = ctx.e(assignment.right)?.is_function_type(FunctionType::Cast);
          if index_of == Some(0) && is_cast {
            let head = if_helper::head_exprent(ctx, parent)?;
            let mut has_instanceof = false;
            for e in ops::get_all_exprents_rec(ctx, head, true)? {
              if ctx.e(e)?.is_function_type(FunctionType::Instanceof) {
                has_instanceof = true;
                break;
              }
            }
            if has_instanceof {
              return Ok(false);
            }
          }
        }
      }
    }
  }

  ops::replace_exprent(ctx, second, exit_value, assignment.right)?;
  Ok(true)
}

/// remove assignments of the form `var10001 = var10001;`
fn is_trivial_stack_assignment(ctx: &Ctx, first: ExprId) -> Result<bool> {
  let a = match ctx.e(first)?.as_assignment() {
    Some(a) => a,
    None => return Ok(false),
  };
  match (ctx.e(a.left)?.as_var(), ctx.e(a.right)?.as_var()) {
    (Some(l), Some(r)) => Ok(l.stack && l.index == r.index),
    _ => Ok(false),
  }
}

/// `var10001 = xxx; yyy = var10001;` into `var10001 = yyy = xxx;`
fn is_stack_assignment2(ctx: &mut Ctx, first: ExprId, second: ExprId) -> Result<bool> {
  let (asf_left, asf_right) = match ctx.e(first)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(false),
  };
  let (ass_left, ass_right, ass_bc) = match ctx.e(second)?.as_assignment() {
    Some(a) => (a.left, a.right, ctx.e(second)?.bytecode.clone()),
    None => return Ok(false),
  };
  if is_stack_var(ctx, asf_left)? && !is_stack_var(ctx, ass_left)? && ops::equals(ctx, asf_left, ass_right)? {
    let n = cons::new_assignment(ctx, ass_left, asf_right, None, ass_bc.as_ref());
    if let Some(a) = ctx.em(first)?.as_assignment_mut() {
      a.right = n;
    }
    return Ok(true);
  }
  Ok(false)
}

fn is_stack_var(ctx: &Ctx, e: ExprId) -> Result<bool> {
  Ok(ctx.e(e)?.as_var().map(|v| v.stack).unwrap_or(false))
}

/// `var10001 = xxx; c = xxx` (c not a stack var and not containing var10001) into
/// `var10001 = c = xxx`
fn is_stack_assignment(ctx: &mut Ctx, first: ExprId, second: ExprId) -> Result<bool> {
  if ctx.e(first)?.as_assignment().is_none() {
    return Ok(false);
  }
  let (ass_left, ass_right) = match ctx.e(second)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(false),
  };

  let mut asf = first;
  let mut guard = 0usize;
  loop {
    let (asf_left, asf_right) = match ctx.e(asf)?.as_assignment() {
      Some(a) => (a.left, a.right),
      None => return Ok(false),
    };
    if ops::equals(ctx, asf_right, ass_right)?
      && is_stack_var(ctx, asf_left)?
      && !is_stack_var(ctx, ass_left)?
      && !ops::contains_exprent(ctx, ass_left, asf_left)?
    {
      if let Some(a) = ctx.em(asf)?.as_assignment_mut() {
        a.right = second;
      }
      return Ok(true);
    }
    if ctx.e(asf_right)?.as_assignment().is_some() {
      asf = asf_right;
    } else {
      break;
    }
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("cyclic assignment chain"));
    }
  }
  Ok(false)
}

fn is_inlined_method_reference_assign(ctx: &mut Ctx, ssa: Option<&SFormsConstructor>, first: ExprId, second: ExprId) -> Result<bool> {
  let ssa = match ssa {
    Some(s) => s,
    None => return Ok(false),
  };
  let (left, right) = match ctx.e(first)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(false),
  };
  let (pair, has_lvt) = match ctx.e(left)?.as_var() {
    Some(v) => (v.var_version_pair(), v.lvt.is_some()),
    None => return Ok(false),
  };
  if var::get_var_type(ctx, left)?.type_ != CodeType::Object || has_lvt {
    return Ok(false);
  }
  if ssa.get_read_count(pair) == 1 {
    for expr in ops::get_all_exprents_rec(ctx, second, true)? {
      let (is_lambda, is_ref, ctor) = match ctx.e(expr)?.as_new() {
        Some(n) => (n.lambda, n.method_reference, n.constructor),
        None => continue,
      };
      if !is_lambda || is_ref {
        continue;
      }
      let ctor = match ctor {
        Some(c) => c,
        None => continue,
      };
      let params = ctx.e(ctor)?.as_invocation().map(|i| i.lst_parameters.clone()).unwrap_or_default();
      if ops::contains_exprent(ctx, ctor, left)? && params.len() == 1 {
        let wrapper = ctx.cur.wrapper.ok_or_else(|| DecompError::null("no current class wrapper"))?;
        let key = helpers::lambda_content_method_key(ctx, expr)?;
        let synthetic = ctx
          .wrapper(wrapper)?
          .method_properties
          .get(&key)
          .map(|p| p.is_synthetic_reference_lambda)
          .ok_or_else(|| DecompError::null(format!("no method properties for {}", key)))?;
        if synthetic {
          let p0 = *params.first().ok_or_else(|| DecompError::index("parameter"))?;
          ops::replace_exprent(ctx, ctor, p0, right)?;
          return Ok(true);
        }
      }
    }
  }
  Ok(false)
}

/// `xxx = xxx + 1` (or `xxx - 1`, `1 + xxx`) where xxx is not a variable into `++xxx`
fn is_ppi_or_mmi(ctx: &mut Ctx, first: ExprId) -> Result<Option<ExprId>> {
  let (left, right) = match ctx.e(first)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(None),
  };
  let func = match ctx.e(right)?.as_function() {
    Some(f) if f.func_type == FunctionType::Add || f.func_type == FunctionType::Sub => f.clone(),
    _ => return Ok(None),
  };
  let func_bc = ctx.e(right)?.bytecode.clone();

  let mut econd = func.operand(0)?;
  let mut econst = func.operand(1)?;

  if !ctx.e(econst)?.is_const() && ctx.e(econd)?.is_const() && func.func_type == FunctionType::Add {
    econd = econst;
    econst = func.operand(0)?;
  }

  if ctx.e(econst)?.is_const() && helpers::has_value_one(ctx, econst)? && !ctx.e(left)?.is_var() && ops::equals(ctx, left, econd)? {
    let t = if func.func_type == FunctionType::Add { FunctionType::Ppi } else { FunctionType::Mmi };
    let ret = cons::new_function1(ctx, t, econd, func_bc.as_ref());
    let it = get_expr_type(ctx, econd)?;
    if let Some(f) = ctx.em(ret)?.as_function_mut() {
      f.implicit_type = Some(it);
    }
    return Ok(Some(ret));
  }
  Ok(None)
}

/// `xxx = yyy; ++yyy;` into `xxx = yyy++;`
fn is_ipp_or_imm(ctx: &mut Ctx, first: ExprId, second: ExprId) -> Result<bool> {
  let as_right = match ctx.e(first)?.as_assignment() {
    Some(a) => a.right,
    None => return Ok(false),
  };
  let (ft, op0) = match ctx.e(second)?.as_function() {
    Some(f) if f.func_type == FunctionType::Mmi || f.func_type == FunctionType::Ppi => (f.func_type, f.operand(0)?),
    _ => return Ok(false),
  };
  if !ops::equals(ctx, op0, as_right)? {
    return Ok(false);
  }
  if let Some(f) = ctx.em(second)?.as_function_mut() {
    f.func_type = if ft == FunctionType::Mmi { FunctionType::Imm } else { FunctionType::Ipp };
  }
  if let Some(a) = ctx.em(first)?.as_assignment_mut() {
    a.right = second;
  }
  Ok(true)
}

/// `xxx = yyy; yyy = xxx + 1;` (xxx used elsewhere) into `xxx = yyy++;`
fn is_ipp_or_imm2(ctx: &mut Ctx, first: ExprId, second: ExprId) -> Result<bool> {
  let (af_left, af_right) = match ctx.e(first)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(false),
  };
  let (as_left, as_right) = match ctx.e(second)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(false),
  };
  let func = match ctx.e(as_right)?.as_function() {
    Some(f) => f.clone(),
    None => return Ok(false),
  };
  if func.func_type != FunctionType::Add && func.func_type != FunctionType::Sub {
    return Ok(false);
  }
  let func_bc = ctx.e(as_right)?.bytecode.clone();

  let mut econd = func.operand(0)?;
  let mut econst = func.operand(1)?;

  if !ctx.e(econst)?.is_const() && ctx.e(econd)?.is_const() && func.func_type == FunctionType::Add {
    econd = econst;
    econst = func.operand(0)?;
  }

  if ctx.e(econst)?.is_const()
    && helpers::has_value_one(ctx, econst)?
    && ops::equals(ctx, af_left, econd)?
    && ops::equals(ctx, af_right, as_left)?
    && (ops::get_exprent_use(ctx, af_left)? & MULTIPLE_USES) != 0
  {
    let t = if func.func_type == FunctionType::Add { FunctionType::Ipp } else { FunctionType::Imm };
    let ret = cons::new_function1(ctx, t, af_right, func_bc.as_ref());
    if let Some(f) = ctx.em(ret)?.as_function_mut() {
      f.implicit_type = Some(VARTYPE_INT);
    }
    if let Some(a) = ctx.em(first)?.as_assignment_mut() {
      a.right = ret;
    }
    return Ok(true);
  }
  Ok(false)
}

fn is_ppmm(ft: FunctionType) -> bool {
  matches!(ft, FunctionType::Ppi | FunctionType::Mmi | FunctionType::Ipp | FunctionType::Imm)
}

/// Inlines `++i; array[i] = 2;` into `array[++i] = 2;`
fn inline_ppi_and_mmi(ctx: &mut Ctx, expr: ExprId, next: ExprId) -> Result<bool> {
  let var = match ctx.e(expr)?.as_function() {
    Some(f) if f.func_type == FunctionType::Ppi || f.func_type == FunctionType::Mmi => {
      let op = f.operand(0)?;
      if ctx.e(op)?.is_var() {
        op
      } else {
        return Ok(false);
      }
    }
    _ => return Ok(false),
  };

  // Can't inline ppmm into next ppmm
  if let Some(nf) = ctx.e(next)?.as_function() {
    if is_ppmm(nf.func_type) {
      return Ok(false);
    }
  }

  // Try to find the next use of the variable
  if let Some((parent, usage)) = find_first_valid_usage(ctx, var, next)? {
    ops::replace_exprent(ctx, parent, usage, expr)?;
    return Ok(true);
  }
  Ok(false)
}

/// Returns `(parent exprent, variable exprent to replace)`.
fn find_first_valid_usage(ctx: &Ctx, matched: ExprId, next: ExprId) -> Result<Option<(ExprId, ExprId)>> {
  let (mindex, mversion) = match ctx.e(matched)?.as_var() {
    Some(v) => (v.index, v.version),
    None => return Ok(None),
  };
  let mut stack: Vec<ExprId> = vec![next];
  let mut parent: Vec<Option<ExprId>> = vec![None];

  while let (Some(expr), Some(parent_expr)) = (stack.pop(), parent.pop()) {
    let exprents = ops::get_all_exprents(ctx, expr)?;

    if let Some(pe) = parent_expr {
      if let Some(ve) = ctx.e(expr)?.as_var() {
        if ve.index == mindex && ve.version == mversion {
          return Ok(Some((pe, expr)));
        }
      }
    }

    if let Some(func) = ctx.e(expr)?.as_function() {
      let ft = func.func_type;
      // Don't inline ppmm into more ppmm; don't consider || or && or ternaries
      if is_ppmm(ft) || ft == FunctionType::BooleanOr || ft == FunctionType::BooleanAnd || ft == FunctionType::Ternary {
        return Ok(None);
      }
      // Subtraction and division make it hard to deduce which variable is used, especially without SSAU, so cancel if we find
      if ft == FunctionType::Sub || ft == FunctionType::Div {
        return Ok(None);
      }
    }

    let assign_left = ctx.e(expr)?.as_assignment().map(|a| a.left);
    // Reverse iteration to ensure DFS
    for ex in exprents.iter().rev() {
      // Avoid making something like `++a = 5`. It shouldn't happen but better be safe than sorry.
      if assign_left == Some(*ex) {
        if let Some(inner) = ctx.e(*ex)?.as_var() {
          if inner.index == mindex {
            continue;
          }
        }
      }
      stack.push(*ex);
      parent.push(Some(expr));
    }
  }
  Ok(None)
}

fn is_monitor_exit(ctx: &Ctx, first: ExprId) -> Result<bool> {
  match ctx.e(first)?.as_monitor() {
    Some(m) if m.mon_type == crate::modules::decompiler::exps::MonitorType::Exit => {
      Ok(matches!(ctx.e(m.value)?.as_var(), Some(v) if !v.stack) && m.remove)
    }
    _ => Ok(false),
  }
}

fn has_qualified_new_get_class(ctx: &mut Ctx, parent: StatId, child: StatId) -> Result<bool> {
  if ctx.s(child)?.type_ != StatementType::BasicBlock {
    return Ok(false);
  }
  let exprs = match &ctx.s(child)?.exprents {
    Some(e) if !e.is_empty() => e.clone(),
    _ => return Ok(false),
  };
  let first_expr = *exprs.last().ok_or_else(|| DecompError::index("expression"))?;

  if ctx.s(parent)?.type_ == StatementType::If {
    let cond = if_::condition(ctx, if_helper::head_exprent(ctx, parent)?)?;
    if is_qualified_new_get_class(ctx, first_expr, cond)? {
      // List.remove(Object): removes the first equal expression
      let mut pos = None;
      for (i, e) in exprs.iter().enumerate() {
        if ops::equals(ctx, *e, first_expr)? {
          pos = Some(i);
          break;
        }
      }
      if let Some(p) = pos {
        lremove(ctx, child, p)?;
      }
      return Ok(true);
    }
    // TODO DoStatements ?
  }
  Ok(false)
}

fn is_qualified_new_get_class(ctx: &mut Ctx, first: ExprId, second: ExprId) -> Result<bool> {
  let invocation = match ctx.e(first)?.as_invocation() {
    Some(i) => i.clone(),
    None => return Ok(false),
  };

  let matches = (!invocation.is_static && invocation.name == "getClass" && invocation.string_descriptor == "()Ljava/lang/Class;") // J8
    || (invocation.is_static
      && invocation.classname == "java/util/Objects"
      && invocation.name == "requireNonNull"
      && invocation.string_descriptor == "(Ljava/lang/Object;)Ljava/lang/Object;"); // J9+
  if !matches {
    return Ok(false);
  }

  if invocation.is_synthetic_null_check {
    return Ok(true);
  }

  let mut lst_exprents: VecDeque<ExprId> = VecDeque::new();
  lst_exprents.push_back(second);

  let target = if invocation.is_static {
    // Objects.requireNonNull(target) (J9+)
    invocation.param(0)?
  } else {
    // target.getClass() (J8)
    invocation.instance.ok_or_else(|| DecompError::null("getClass without instance"))?
  };

  while let Some(expr) = lst_exprents.pop_front() {
    lst_exprents.extend(ops::get_all_exprents(ctx, expr)?);
    let (ctor, new_type) = match ctx.e(expr)?.as_new() {
      Some(n) => (n.constructor, n.new_type.clone()),
      None => continue,
    };
    let ctor = match ctor {
      Some(c) => c,
      None => continue,
    };
    let params = ctx.e(ctor)?.as_invocation().map(|i| i.lst_parameters.clone()).unwrap_or_default();
    let first_param = match params.first() {
      Some(p) => *p,
      None => continue,
    };
    if ops::equals(ctx, first_param, target)? || is_unambiguously_same_param(ctx, invocation.is_static, target, &params)? {
      if let Some(node) = ctx.class_node(new_type.val()) {
        if ctx.node(node)?.type_ != NodeType::Root {
          return Ok(true);
        }
      }
    }
  }
  Ok(false)
}

fn is_unambiguously_same_param(ctx: &Ctx, is_static: bool, target: ExprId, parameters: &[ExprId]) -> Result<bool> {
  let target_type = get_expr_type(ctx, target)?;
  let p0 = *parameters.first().ok_or_else(|| DecompError::index("parameter"))?;
  let first_param_of_same_type = get_expr_type(ctx, p0)? == target_type;
  if !is_static {
    // X.getClass()/J8, this is less likely to overlap with legitimate use
    return Ok(first_param_of_same_type);
  }
  // Calling Objects.requireNonNull and discarding the result is a common pattern in normal code, so we have to be a bit more
  // cautious about stripping calls when a constructor takes parameters of the instance type
  if !first_param_of_same_type {
    return Ok(false);
  }
  for p in parameters.iter().skip(1) {
    if get_expr_type(ctx, *p)? == target_type {
      return Ok(false);
    }
  }
  Ok(true)
}

/// propagate `(var = new X)` forward to the `<init>` invocation
fn is_constructor_invocation_remote(ctx: &mut Ctx, stat: StatId, index: usize) -> Result<bool> {
  let current = lget(ctx, stat, index)?;
  let (var_expr, new_expr) = match ctx.e(current)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(false),
  };
  let left_pair = match ctx.e(var_expr)?.as_var() {
    Some(v) => v.var_version_pair(),
    None => return Ok(false),
  };
  let (new_type, has_ctor) = match ctx.e(new_expr)?.as_new() {
    Some(n) => (n.new_type.clone(), n.constructor.is_some()),
    None => return Ok(false),
  };

  if new_type.type_ == CodeType::Object && new_type.array_dim == 0 && !has_ctor {
    let len = list(ctx, stat)?.len();
    for i in index + 1..len {
      let remote = lget(ctx, stat, i)?;

      // <init> invocation
      if let Some(inv) = ctx.e(remote)?.as_invocation() {
        if inv.functype == InvFuncType::Init {
          if let Some(instance) = inv.instance {
            if ctx.e(instance)?.is_var() && ops::equals(ctx, var_expr, instance)? {
              if let Some(n) = ctx.em(new_expr)?.as_new_mut() {
                n.constructor = Some(remote);
              }
              if let Some(i2) = ctx.em(remote)?.as_invocation_mut() {
                i2.instance = None;
              }
              let copy = ops::copy(ctx, current)?;
              lset(ctx, stat, i, copy)?;
              return Ok(true);
            }
          }
        }
      }

      // check for variable in use
      let set_vars = ops::get_all_variables(ctx, remote)?;
      if set_vars.contains(&left_pair) {
        // variable used somewhere in between -> exit, need a better reduced code
        return Ok(false);
      }
    }
  }
  Ok(false)
}

/// `Type type = new Type; var = type; type.<init>(...);` into `var = new Type(...);`
fn is_swap_constructor_invocation(ctx: &mut Ctx, last: ExprId, expr: ExprId, next: ExprId) -> Result<bool> {
  let (var_last, new_expr) = match ctx.e(last)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(false),
  };
  let last_index = match ctx.e(var_last)?.as_var() {
    Some(v) => v.index,
    None => return Ok(false),
  };
  if ctx.e(new_expr)?.as_new().is_none() {
    return Ok(false);
  }
  let expr_right = match ctx.e(expr)?.as_assignment() {
    Some(a) => a.right,
    None => return Ok(false),
  };
  let expr_index = match ctx.e(expr_right)?.as_var() {
    Some(v) => v.index,
    None => return Ok(false),
  };
  if last_index != expr_index {
    return Ok(false);
  }
  let in_next = match ctx.e(next)?.as_invocation() {
    // Make sure the next invocation is a constructor invocation!
    Some(i) if i.functype == InvFuncType::Init => i.instance,
    _ => return Ok(false),
  };
  let next_index = match in_next {
    Some(inst) => match ctx.e(inst)?.as_var() {
      Some(v) => v.index,
      None => return Ok(false),
    },
    None => return Ok(false),
  };
  if expr_index != next_index {
    return Ok(false);
  }

  // Create constructor
  if let Some(i) = ctx.em(next)?.as_invocation_mut() {
    i.instance = None;
  }
  if let Some(n) = ctx.em(new_expr)?.as_new_mut() {
    n.constructor = Some(next);
  }
  if let Some(a) = ctx.em(expr)?.as_assignment_mut() {
    a.right = new_expr;
  }
  Ok(true)
}

fn is_lambda(ctx: &mut Ctx, exprent: ExprId, cl: &StructClass) -> Result<Option<ExprId>> {
  let _g = depth::guard()?;
  for expr in ops::get_all_exprents(ctx, exprent)? {
    if let Some(ret) = is_lambda(ctx, expr, cl)? {
      ops::replace_exprent(ctx, exprent, expr, ret)?;
    }
  }

  if let Some(inv) = ctx.e(exprent)?.as_invocation() {
    if inv.invocation_type == InvocationType::Dynamic {
      let lambda_class_name = format!("{}{}", cl.qualified_name, inv.invoke_dynamic_class_suffix.clone().unwrap_or_default());
      if ctx.class_node(&lambda_class_name).is_some() {
        // real lambda class found, replace invocation with an anonymous class
        let bc = ctx.e(exprent)?.bytecode.clone();
        let t = VarType::from_signature_cl(&lambda_class_name, true)?;
        let new_expr = cons::new_new(ctx, t, Vec::new(), bc.as_ref())?;
        if let Some(n) = ctx.em(new_expr)?.as_new_mut() {
          n.constructor = Some(exprent);
        }
        // note: we don't set the instance to null with in.setInstance(null) like it is done for a common constructor invocation
        // lambda can also be a reference to a virtual method (e.g. String x; ...(x::toString);)
        // in this case instance will hold the corresponding object
        return Ok(Some(new_expr));
      }
    }
  }
  Ok(None)
}

fn is_simple_constructor_invocation(ctx: &mut Ctx, exprent: ExprId, has_dynamic: &mut bool) -> Result<Option<ExprId>> {
  let _g = depth::guard()?;
  for expr in ops::get_all_exprents(ctx, exprent)? {
    if let Some(ret) = is_simple_constructor_invocation(ctx, expr, has_dynamic)? {
      ops::replace_exprent(ctx, exprent, expr, ret)?;
    }
  }

  if let Some(inv) = ctx.e(exprent)?.as_invocation() {
    *has_dynamic |= inv.invocation_type == InvocationType::Dynamic;
    if inv.functype == InvFuncType::Init {
      if let Some(instance) = inv.instance {
        if ctx.e(instance)?.as_new().is_some() {
          if let Some(n) = ctx.em(instance)?.as_new_mut() {
            n.constructor = Some(exprent);
          }
          if let Some(i) = ctx.em(exprent)?.as_invocation_mut() {
            i.instance = None;
          }
          return Ok(Some(instance));
        }
      }
    }
  }
  Ok(None)
}

fn build_iff(ctx: &mut Ctx, stat: StatId, ssa: Option<&SFormsConstructor>) -> Result<bool> {
  let d = match ctx.s(stat)?.as_if() {
    Some(d) if ctx.s(stat)?.exprents.is_none() => d.clone(),
    _ => return Ok(false),
  };
  let if_head_expr_bytecode = match d.head {
    Some(h) => ctx.e(h)?.bytecode.clone(),
    None => None,
  };
  let bc = if_head_expr_bytecode.as_ref();

  if d.iftype != IFTYPE_IFELSE {
    return Ok(false);
  }
  let if_statement = d.ifstat.ok_or_else(|| DecompError::null("missing if branch"))?;
  let else_statement = d.elsestat.ok_or_else(|| DecompError::null("missing else branch"))?;

  let if_exprs = match &ctx.s(if_statement)?.exprents {
    Some(e) if e.len() == 1 => e.clone(),
    _ => return Ok(false),
  };
  let else_exprs = match &ctx.s(else_statement)?.exprents {
    Some(e) if e.len() == 1 => e.clone(),
    _ => return Ok(false),
  };
  let if_succs = ctx.get_all_successor_edges(if_statement)?;
  let else_succs = ctx.get_all_successor_edges(else_statement)?;
  if if_succs.len() != 1 || else_succs.len() != 1 {
    return Ok(false);
  }
  let if_succ = *if_succs.first().ok_or_else(|| DecompError::index("successor"))?;
  let else_succ = *else_succs.first().ok_or_else(|| DecompError::index("successor"))?;
  if ctx.edge(if_succ)?.destination != ctx.edge(else_succ)?.destination {
    return Ok(false);
  }

  let if_expr = *if_exprs.first().ok_or_else(|| DecompError::index("expression"))?;
  let else_expr = *else_exprs.first().ok_or_else(|| DecompError::index("expression"))?;

  let if_assign = ctx.e(if_expr)?.as_assignment().cloned();
  let else_assign = ctx.e(else_expr)?.as_assignment().cloned();

  if let (Some(if_assign), Some(else_assign)) = (if_assign, else_assign) {
    let (if_var_index, if_var_version, if_stack) = match ctx.e(if_assign.left)?.as_var() {
      Some(v) => (v.index, v.version, v.stack),
      None => return Ok(false),
    };
    let else_version = match ctx.e(else_assign.left)?.as_var() {
      Some(v) if v.index == if_var_index => v.version,
      _ => return Ok(false),
    };
    if !if_stack {
      return Ok(false);
    }

    // Can happen in EliminateLoopsHelper
    let ssa = ssa.ok_or_else(|| DecompError::illegal_state("Trying to make ternary but have no SSA-Form! How is this possible?"))?;

    let mut found = false;
    for (key, versions) in &ssa.ssa()?.phi {
      if key.var == if_var_index && versions.contains(&if_var_version) && versions.contains(&else_version) {
        found = true;
        break;
      }
    }

    if found {
      let first = ctx.first(stat)?;
      let mut data = ctx.s(first)?.exprents.clone().ok_or_else(|| DecompError::null("missing expressions"))?;

      let cond = if_::condition(ctx, d.head.ok_or_else(|| DecompError::null("if statement without head"))?)?;
      let ternary = cons::new_function(ctx, FunctionType::Ternary, vec![cond, if_assign.right, else_assign.right], bc);
      let assign = cons::new_assignment(ctx, if_assign.left, ternary, None, bc);
      data.push(assign);
      ctx.sm(stat)?.exprents = Some(data);

      if ctx.get_all_successor_edges(stat)?.is_empty() {
        let (etype, edest, eclosure) = {
          let e = ctx.edge(if_succ)?;
          (e.type_, e.destination, e.closure)
        };
        let edge = ctx.add_new_successor(stat, StatEdge::new(etype, stat, edest))?;
        if let Some(c) = eclosure {
          ctx.add_labeled_edge(c, edge)?;
        }
      }

      sequence_helper::destroy_and_flatten_statement(ctx, stat)?;
      return Ok(true);
    }
    return Ok(false);
  }

  let if_exit = ctx.e(if_expr)?.as_exit().cloned();
  let else_exit = ctx.e(else_expr)?.as_exit().cloned();
  if let (Some(if_exit), Some(else_exit)) = (if_exit, else_exit) {
    if if_exit.exit_type == else_exit.exit_type && if_exit.value.is_some() && else_exit.value.is_some() && if_exit.exit_type == ExitType::Return {
      let iv = if_exit.value.ok_or_else(|| DecompError::null("exit value"))?;
      let ev = else_exit.value.ok_or_else(|| DecompError::null("exit value"))?;

      // avoid flattening to 'iff' if any of the branches is an 'iff' already
      if ctx.e(iv)?.is_function_type(FunctionType::Ternary) || ctx.e(ev)?.is_function_type(FunctionType::Ternary) {
        return Ok(false);
      }

      let first = ctx.first(stat)?;
      let mut data = ctx.s(first)?.exprents.clone().ok_or_else(|| DecompError::null("missing expressions"))?;

      let cond = if_::condition(ctx, d.head.ok_or_else(|| DecompError::null("if statement without head"))?)?;
      let ternary = cons::new_function(ctx, FunctionType::Ternary, vec![cond, iv, ev], bc);
      let exit = cons::new_exit(ctx, if_exit.exit_type, Some(ternary), if_exit.ret_type.clone(), bc, if_exit.method_descriptor)?;
      data.push(exit);
      ctx.sm(stat)?.exprents = Some(data);

      let ret_edge = if_succ;
      let (rdest, rclosure) = {
        let e = ctx.edge(ret_edge)?;
        (e.destination, e.closure)
      };
      let closure = if rclosure == Some(stat) { ctx.s(stat)?.parent } else { rclosure };
      ctx.add_new_successor(stat, StatEdge::with_closure(TYPE_BREAK, stat, rdest, closure))?;

      sequence_helper::destroy_and_flatten_statement(ctx, stat)?;
      return Ok(true);
    }
  }

  Ok(false)
}

thread_local! {
  /// `class14Builder`: the pattern is parsed once (Java keeps it in a static field).
  static CLASS14_BUILDER: std::cell::RefCell<Option<MatchEngine>> = const { std::cell::RefCell::new(None) };
}

fn collapse_inlined_class14(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let matched = CLASS14_BUILDER.with(|cell| -> Result<Option<(String, ExprId, ExprId)>> {
    let mut slot = cell.try_borrow_mut().map_err(|_| DecompError::illegal_state("class14 match engine in use"))?;
    if slot.is_none() {
      *slot = Some(MatchEngine::new(&CLASS14_PATTERN)?);
    }
    let engine = slot.as_mut().ok_or_else(|| DecompError::illegal_state("class14 match engine missing"))?;
    if !engine.match_object(ctx, Matchable::Stat(stat))? {
      return Ok(None);
    }
    let class_name = match engine.get_variable_value("$classname$") {
      Some(MatchValue::Const(ConstValue::Str(s))) => s.to_string(),
      _ => return Err(DecompError::class_cast("$classname$ is not a String")),
    };
    let assignment = match engine.get_variable_value("$assignfield$") {
      Some(MatchValue::Expr(e)) => *e,
      _ => return Err(DecompError::class_cast("$assignfield$ is not an expression")),
    };
    let field_expr = match engine.get_variable_value("$field$") {
      Some(MatchValue::Expr(e)) => *e,
      _ => return Err(DecompError::class_cast("$field$ is not an expression")),
    };
    Ok(Some((class_name, assignment, field_expr)))
  })?;
  let ret = matched.is_some();
  if let Some((class_name, assignment, field_expr)) = matched {

    let right = ctx.e(assignment)?.as_assignment().map(|a| a.right).ok_or_else(|| DecompError::class_cast("not an AssignmentExprent"))?;
    let c = cons::new_const(ctx, VARTYPE_CLASS, ConstValue::str(class_name), None)?;
    ops::replace_exprent(ctx, assignment, right, c)?;

    let first = ctx.first(stat)?;
    let data = ctx.s(first)?.exprents.clone().ok_or_else(|| DecompError::null("missing expressions"))?;
    ctx.sm(stat)?.exprents = Some(data);

    sequence_helper::destroy_and_flatten_statement(ctx, stat)?;

    if let Some(wrapper) = ctx.cur.wrapper {
      let key = match ctx.e(field_expr)?.as_field() {
        Some(f) => make_unique_key(&f.name, &f.descriptor.descriptor_string),
        None => return Err(DecompError::class_cast("$field$ is not a FieldExprent")),
      };
      ctx.wrapper_mut(wrapper)?.hidden_members.insert(key);
    }
  }
  Ok(ret)
}
