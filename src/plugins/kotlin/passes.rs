//! Ports of the passes of the Kotlin plugin (the `pass` package).

use crate::api::plugin::{Pass, PassContext};
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::code::exception_deobfuscator;
use crate::modules::decompiler::decompose::dom_helper;
use crate::modules::decompiler::exps::{helpers, ops, var, ExprKind, FunctionType};
use crate::modules::decompiler::finally_processor::FinallyProcessor;
use crate::modules::decompiler::flow::flatten_statements_helper::FlattenStatementsHelper;
use crate::modules::decompiler::match_engine::{MatchEngine, MatchValue, Matchable};
use crate::modules::decompiler::merge_helper::{self, drill_nots, get_first_direct_data, get_last_direct_data, get_uncast, is_has_next_call, is_iterator_call, is_next_call, is_next_unboxing, is_var_used_before, remove_equal_exprent};
use crate::modules::decompiler::pp_and_mm_helper::PPandMMHelper;
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::sforms::sforms_constructor::SFormsConstructor;
use crate::modules::decompiler::stack_vars_processor;
use crate::modules::decompiler::stat_edge::TYPE_REGULAR;
use crate::modules::decompiler::stats::{DoType, EdgeDirection, StatKind, StatementType};
use crate::modules::decompiler::vars::check_types::check_expr_type_bounds;
use crate::modules::decompiler::vars::var_versions_processor;
use crate::structs::consts::ConstValue;
use crate::util::depth;

use super::expr::{self, any_function_type, AnyFunctionType, DeclarationType, KFunctionType};
use super::ktypes;
use super::kutils;
use super::stat;
use super::COLLAPSE_STRING_CONCATENATION;

fn root(pctx: &PassContext<'_>) -> Result<StatId> {
  pctx.root()
}

/// `ObfuscatedExceptionsPass`
pub struct ObfuscatedExceptionsPass;

impl Pass for ObfuscatedExceptionsPass {
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    let mt = pctx.mt.clone();
    let cl = pctx.cl.clone();
    let graph = pctx.graph.as_deref_mut().ok_or_else(|| DecompError::null("pass context without control flow graph"))?;

    if exception_deobfuscator::has_obfuscated_exceptions(&ctx.arena, graph)? {
      if !exception_deobfuscator::handle_multiple_entry_exception_ranges(&mut ctx.arena, graph)? {
        decompiler_context::log("Found multiple entry exception ranges which could not be splitted", Severity::Warn);
        graph.add_comment("$VF: Could not handle exception ranges with multiple entries");
        graph.add_error_comment = true;
      }

      exception_deobfuscator::insert_dummy_exception_handler_blocks(&mut ctx.arena, graph, mt.bytecode_version, cl.pool())?;
      return Ok(true);
    }

    Ok(false)
  }
}

/// `JavaFinallyPass`
pub struct JavaFinallyPass;

impl Pass for JavaFinallyPass {
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    let mut root = root(pctx)?;
    let mt = pctx.mt.clone();
    let cl = pctx.cl.clone();
    let md = ctx.arena.add_md(pctx.md.clone());
    let mut f_proc = FinallyProcessor::new(md, pctx.var_proc);

    let mut res = false;
    let mut iteration = 0;
    loop {
      let graph = pctx.graph.as_deref_mut().ok_or_else(|| DecompError::null("pass context without control flow graph"))?;
      if !f_proc.iterate_graph(ctx, &cl, &mt, root, graph)? {
        break;
      }
      let old_root = root;

      iteration += 1;
      root = dom_helper::parse_graph(ctx, graph, &mt, iteration)?;
      dom_helper::root_add_root_comments(ctx, root, old_root)?;
      pctx.root = Some(root);

      res = true;
    }

    Ok(res)
  }
}

/// `StackVarInitialPass`
pub struct StackVarInitialPass;

impl Pass for StackVarInitialPass {
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    let root = root(pctx)?;
    loop {
      crate::fernflower::cancellation::check_canceled()?;
      stack_vars_processor::simplify_stack_vars(ctx, root, &pctx.mt, &pctx.cl)?;

      var_versions_processor::set_var_versions(ctx, root, pctx.var_proc)?;
      if !PPandMMHelper::new(pctx.var_proc).find_pp_and_mm(ctx, root)? {
        break;
      }
    }

    Ok(true)
  }
}

// ----------------------------------------------------------------------------
// KMergePass
// ----------------------------------------------------------------------------

/// `KMergePass`
pub struct KMergePass;

impl Pass for KMergePass {
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    let root = root(pctx)?;

    let mut guard = 0usize;
    while enhance_loops_rec(ctx, root)? {
      guard += 1;
      if guard > 1_000_000 {
        return Err(DecompError::illegal_state("loop enhancement does not terminate"));
      }
    }
    sequence_helper::condense_sequences(ctx, root)?;

    Ok(false)
  }
}

fn do_type(ctx: &Ctx, stat: StatId) -> Result<DoType> {
  ctx.s(stat)?.as_do().map(|d| d.looptype).ok_or_else(|| DecompError::class_cast("not a DoStatement"))
}

fn enhance_loops_rec(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  for st in ctx.stats_of(stat)? {
    if ctx.s(st)?.exprents.is_none() {
      res |= enhance_loops_rec(ctx, st)?;
    }
  }

  if ctx.s(stat)?.type_ == StatementType::Do {
    res |= enhance_loop(ctx, stat)?;
  }

  Ok(res)
}

fn enhance_loop(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let oldloop = do_type(ctx, stat)?;

  match oldloop {
    DoType::Infinite => {
      // identify a while loop
      if merge_helper::match_while(ctx, stat)? {
        if !match_for_each(ctx, stat)? {
          merge_helper::match_for(ctx, stat)?;
        }
      } else {
        // identify a do{}while loop
        //matchDoWhile(stat);
      }
    }
    DoType::While => {
      let for_each = match_for_each(ctx, stat)?;
      if !for_each {
        merge_helper::match_for(ctx, stat)?;
      }
    }
    _ => {}
  }

  Ok(do_type(ctx, stat)? != oldloop)
}

fn exprs_of(ctx: &Ctx, stat: StatId) -> Result<Vec<ExprId>> {
  ctx.s(stat)?.exprents.clone().ok_or_else(|| DecompError::null("statement without expressions"))
}

fn assignment(ctx: &Ctx, e: ExprId) -> Result<(ExprId, ExprId)> {
  ctx.e(e)?.as_assignment().map(|a| (a.left, a.right)).ok_or_else(|| DecompError::class_cast("not an AssignmentExprent"))
}

fn invocation_instance(ctx: &Ctx, e: ExprId) -> Result<Option<ExprId>> {
  Ok(ctx.e(e)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?.instance)
}

fn is_var(ctx: &Ctx, e: ExprId) -> Result<bool> {
  Ok(matches!(ctx.e(e)?.kind, ExprKind::Var(_)))
}

/// `KMergePass.matchForEach(stat)`
fn match_for_each(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let mut init_exprents: [Option<ExprId>; 3] = [None, None, None];
  let mut pre_data: Option<StatId> = None;
  let mut last_exprent: Option<ExprId> = None;

  // search for an initializing exprent
  let mut current = stat;
  let mut guard = 0usize;
  while let Some(parent) = ctx.s(current)?.parent {
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
    if ctx.s(parent)?.type_ != StatementType::Sequence {
      break;
    }
    if Some(current) == ctx.s(parent)?.first {
      current = parent;
      continue;
    }
    let pd = *ctx
      .get_neighbours(current, TYPE_REGULAR, EdgeDirection::Backward)?
      .first()
      .ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
    pre_data = get_last_direct_data(ctx, pd)?;
    if let Some(p) = pre_data {
      let exprs = exprs_of(ctx, p)?;
      if !exprs.is_empty() {
        let size = exprs.len();
        for (x, slot) in init_exprents.iter_mut().enumerate() {
          if size > x {
            let exprent = *exprs.get(size - 1 - x).ok_or_else(|| DecompError::index("expression"))?;
            if ctx.e(exprent)?.as_assignment().is_some() {
              *slot = Some(exprent);
            }
          }
        }
      }
    }
    break;
  }

  let first = ctx.first(stat)?;
  let first_data = get_first_direct_data(ctx, first)?;
  let mut first_do_exprent: Option<ExprId> = None;
  if let Some(fd) = first_data {
    let e0 = *exprs_of(ctx, fd)?.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
    if ctx.e(e0)?.as_assignment().is_some() {
      first_do_exprent = Some(e0);
    }
  }
  let last_data = get_last_direct_data(ctx, first)?;
  if let Some(ld) = last_data {
    last_exprent = exprs_of(ctx, ld)?.last().copied();
  }

  let (init0, first_do) = match (init_exprents[0], first_do_exprent) {
    (Some(i), Some(f)) if do_type(ctx, stat)? == DoType::While => (i, f),
    _ => return Ok(false),
  };
  let pre_data = pre_data.ok_or_else(|| DecompError::null("missing init data"))?;
  let first_data = first_data.ok_or_else(|| DecompError::null("missing first data"))?;

  let (init0_left, init0_right) = assignment(ctx, init0)?;

  if is_iterator_call(ctx, init0_right)? {
    let invc = get_uncast(ctx, init0_right)?;
    if ctx.e(invc)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?.classname.contains("java/util/stream") {
      return Ok(false);
    }

    let cond = ctx.s(stat)?.as_do().and_then(|d| d.condition).ok_or_else(|| DecompError::null("loop without condition"))?;
    if !is_has_next_call(ctx, drill_nots(ctx, cond)?)? {
      return Ok(false);
    }

    let (ass_left, ass_right) = assignment(ctx, first_do)?;
    if (!is_next_call(ctx, ass_right)? && !is_next_unboxing(ctx, ass_right)?) || !is_var(ctx, ass_left)? {
      return Ok(false);
    }

    let mut next = get_uncast(ctx, ass_right)?;
    if is_next_unboxing(ctx, next)? {
      let inst = invocation_instance(ctx, next)?.ok_or_else(|| DecompError::null("unboxing without instance"))?;
      next = get_uncast(ctx, inst)?;
    }
    let hnext = get_uncast(ctx, drill_nots(ctx, cond)?)?;
    let next_inst = invocation_instance(ctx, next)?;
    let hnext_inst = invocation_instance(ctx, hnext)?;
    let (next_inst, hnext_inst) = match (next_inst, hnext_inst) {
      (Some(a), Some(b)) if is_var(ctx, a)? && is_var(ctx, b)? => (a, b),
      _ => return Ok(false),
    };
    if !is_var(ctx, init0_left)? {
      return Err(DecompError::class_cast("not a VarExprent"));
    }
    if var::is_var_referenced_in_stat(ctx, init0_left, stat, &[next_inst, hnext_inst])? {
      return Ok(false);
    }

    // Casted foreach
    let mut right = init0_right;
    if let Some(f) = ctx.e(right)?.as_function() {
      if f.func_type == FunctionType::Cast {
        right = f.operand(0)?;
      }

      if ctx.e(right)?.as_invocation().is_some() {
        return Ok(false);
      }
    }

    // Make sure this variable isn't used before
    if is_var_used_before(ctx, ass_left, stat)? {
      return Ok(false);
    }

    let holder = right;

    let holder_inst = match invocation_instance(ctx, holder)? {
      Some(i) => i,
      None => return Ok(false),
    };

    helpers::merge_bytecode_range_into(ctx, init0, holder_inst)?;
    helpers::merge_bytecode_range_into(ctx, holder, holder_inst)?;
    helpers::merge_bytecode_range_into(ctx, first_do, ass_left)?;
    helpers::merge_bytecode_range_into(ctx, ass_right, ass_left)?;
    if let Some(inc) = ctx.s(stat)?.as_do().and_then(|d| d.inc) {
      helpers::merge_bytecode_range_into(ctx, inc, holder_inst)?;
    }
    if let Some(init) = ctx.s(stat)?.as_do().and_then(|d| d.init) {
      helpers::merge_bytecode_range_into(ctx, init, ass_left)?;
    }

    if let Some(dd) = ctx.sm(stat)?.as_do_mut() {
      dd.looptype = DoType::ForEach;
      dd.init = Some(ass_left);
      dd.inc = Some(holder_inst);
    }
    remove_equal_exprent(ctx, pre_data, init0)?;
    remove_equal_exprent(ctx, first_data, first_do)?;

    if let Some(init1) = init_exprents[1] {
      let (i1_left, i1_right) = assignment(ctx, init1)?;
      if let (Some(copy), Some(inc)) = (ctx.e(i1_left)?.as_var().cloned(), ctx.e(holder_inst)?.as_var().cloned()) {
        let top = ctx.get_top_parent(stat)?;
        if copy.index == inc.index && copy.version == inc.version && !var::is_var_referenced_in_stat(ctx, holder_inst, top, &[i1_left])? && !is_next_call(ctx, i1_right)? {
          remove_equal_exprent(ctx, pre_data, init1)?;
          helpers::merge_bytecode_range_into(ctx, init1, i1_right)?;
          let cur_inc = ctx.s(stat)?.as_do().and_then(|d| d.inc).ok_or_else(|| DecompError::null("missing inc"))?;
          helpers::merge_bytecode_range_into(ctx, cur_inc, i1_right)?;
          if let Some(dd) = ctx.sm(stat)?.as_do_mut() {
            dd.inc = Some(i1_right);
          }
        }
      }
    }

    // Type of assignment- store in var for type calculation
    if let Some(type_res) = check_expr_type_bounds(ctx, first_do)? {
      if let Some((_, bound_type)) = type_res.lower_bounds.first() {
        if let Some(v) = ctx.em(ass_left)?.as_var_mut() {
          v.bound_type = Some(Box::new(bound_type.clone()));
        }
      }
    }

    return Ok(true);
  } else if let Some(init1) = init_exprents[1] {
    let (fd_left, fd_right) = assignment(ctx, first_do)?;
    let arr = match ctx.e(fd_right)?.as_array() {
      Some(a) if is_var(ctx, fd_left)? => a.clone(),
      _ => return Ok(false),
    };

    let func_inc = match last_exprent.map(|l| ctx.e(l).map(|e| e.as_function().cloned())).transpose()?.flatten() {
      Some(f) => f,
      None => return Ok(false),
    };
    let last_exprent = last_exprent.ok_or_else(|| DecompError::null("missing last expression"))?;

    // Kotlin: Inverted indices 0 and 1 as kotlinc inverts the cases

    let (_, i1_right) = assignment(ctx, init1)?;
    let cond_is_func = match ctx.s(stat)?.as_do().and_then(|d| d.condition) {
      Some(c) => ctx.e(c)?.as_function().is_some(),
      None => false,
    };
    let func_right = match ctx.e(init0_right)?.as_function() {
      Some(f) if ctx.e(i1_right)?.as_const().is_some() && cond_is_func => f.clone(),
      _ => return Ok(false),
    };

    //FunctionExprent funcCond  = (FunctionExprent)drillNots(stat.getConditionExprent()); //TODO: Verify this is counter < copy.length
    let inc_type = func_inc.func_type;

    if func_right.func_type != FunctionType::ArrayLength || (inc_type != FunctionType::Ppi && inc_type != FunctionType::Ipp) || !is_var(ctx, arr.index)? || !is_var(ctx, arr.array)? {
      return Ok(false);
    }
    let index = arr.index;
    let array = arr.array;

    let count_expr = func_inc.operand(0)?;

    // Foreach over multi dimensional array initializers can cause this to not be a var exprent
    if let Some(counter) = ctx.e(count_expr)?.as_var().cloned() {
      let iv = ctx.e(index)?.as_var().cloned().ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
      if counter.index != iv.index || counter.version != iv.version {
        return Ok(false);
      }

      let sfirst = ctx.first(stat)?;
      if var::is_var_referenced_in_stat(ctx, count_expr, sfirst, &[index])? {
        return Ok(false);
      }
    }

    // Make sure this variable isn't used before
    if is_var_used_before(ctx, fd_left, stat)? {
      return Ok(false);
    }

    // Add bytecode offsets
    let fr0 = func_right.operand(0)?;
    for src in [init0, init1, last_exprent] {
      let bc = ctx.e(src)?.bytecode.clone();
      ctx.em(fr0)?.add_bytecode_offsets(bc.as_ref());
    }
    for src in [first_do, init0] {
      let bc = ctx.e(src)?.bytecode.clone();
      ctx.em(fd_left)?.add_bytecode_offsets(bc.as_ref());
    }

    if let Some(dd) = ctx.sm(stat)?.as_do_mut() {
      dd.looptype = DoType::ForEach;
      dd.init = Some(fd_left);
      dd.inc = Some(fr0);
    }
    remove_equal_exprent(ctx, pre_data, init1)?;
    remove_equal_exprent(ctx, pre_data, init0)?;
    remove_equal_exprent(ctx, first_data, first_do)?;
    let last_data = last_data.ok_or_else(|| DecompError::null("missing last data"))?;
    remove_equal_exprent(ctx, last_data, last_exprent)?;

    if let Some(init2) = init_exprents[2] {
      let (i2_left, i2_right) = assignment(ctx, init2)?;
      if let Some(copy) = ctx.e(i2_left)?.as_var().cloned() {
        let av = ctx.e(array)?.as_var().cloned().ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
        if copy.index == av.index && copy.version == av.version {
          remove_equal_exprent(ctx, pre_data, init2)?;
          let bc = ctx.e(init2)?.bytecode.clone();
          ctx.em(i2_right)?.add_bytecode_offsets(bc.as_ref());
          let cur_inc = ctx.s(stat)?.as_do().and_then(|d| d.inc).ok_or_else(|| DecompError::null("missing inc"))?;
          let bc = ctx.e(cur_inc)?.bytecode.clone();
          ctx.em(i2_right)?.add_bytecode_offsets(bc.as_ref());
          if let Some(dd) = ctx.sm(stat)?.as_do_mut() {
            dd.inc = Some(i2_right);
          }
        }
      }
    }

    // Type of assignment- store in var for type calculation
    if let Some(type_res) = check_expr_type_bounds(ctx, first_do)? {
      if let Some((_, bound_type)) = type_res.lower_bounds.first() {
        if let Some(v) = ctx.em(fd_left)?.as_var_mut() {
          v.bound_type = Some(Box::new(bound_type.clone()));
        }
      }
    }

    return Ok(true);
  }

  Ok(false)
}

// ----------------------------------------------------------------------------
// EliminateDeadVarsPass
// ----------------------------------------------------------------------------

/// `EliminateDeadVarsPass`
pub struct EliminateDeadVarsPass;

impl Pass for EliminateDeadVarsPass {
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    let root = root(pctx)?;
    let mt = pctx.mt.clone();

    let mut ssau = SFormsConstructor::new_ssau().without_read_counts();
    ssau.split_variables(ctx, root, &mt)?;

    // TODO: preference for this, as it can be a destructive action
    let mut changed_any = false;
    loop {
      crate::fernflower::cancellation::check_canceled()?;
      let mut changed = false;

      for index in 0..ssau.dgraph.nodes.len() {
        let nd = match ssau.dgraph.nodes.get(index) {
          Some(n) => *n,
          None => break,
        };
        let mut i = 0usize;
        while i < ssau.dgraph.exprent_count(ctx, nd)? {
          let ex = ssau.dgraph.exprent_at(ctx, nd, i)?.ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;

          if let Some((left, right)) = ctx.e(ex)?.as_assignment().map(|a| (a.left, a.right)) {
            if let Some(v) = ctx.e(left)?.as_var() {
              let vvp = v.var_version_pair();
              if is_pure_to_replace(ctx, right)? {
                let node = ssau.ssau()?.ssu_versions.get(vvp).ok_or_else(|| DecompError::null(format!("no version node for {}", vvp)))?;
                if !ssau.ssau()?.ssu_versions.node(node)?.has_any_successors() {
                  ssau.dgraph.remove_exprent(ctx, nd, i)?;
                  changed = true;
                  changed_any = true;
                  continue;
                }
              }
            }
          }
          i += 1;
        }
      }

      if !changed {
        break;
      }
    }

    stack_vars_processor::set_versions_to_null(ctx, root)?;

    Ok(changed_any)
  }
}

/// `EliminateDeadVarsPass.isPureToReplace(expr)`
fn is_pure_to_replace(ctx: &Ctx, expr: ExprId) -> Result<bool> {
  match &ctx.e(expr)?.kind {
    ExprKind::Const(c) => Ok(matches!(c.value, ConstValue::None | ConstValue::Int(0))),
    ExprKind::Field(f) => Ok(f.is_static && f.classname == ktypes::UNIT),
    _ => Ok(false),
  }
}

// ----------------------------------------------------------------------------
// ReplaceStatsPass / ReplaceExprentsPass
// ----------------------------------------------------------------------------

/// `ReplaceStatsPass`
pub struct ReplaceStatsPass;

impl Pass for ReplaceStatsPass {
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    replace_stats(ctx, root(pctx)?)
  }
}

fn replace_stats(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  let mut i = 0usize;
  while i < ctx.s(stat)?.stats.len() {
    let st = *ctx.s(stat)?.stats.at(i)?;
    res |= replace_stats(ctx, st)?;
    if let Some(k) = stat::new_k_statement(ctx, st)? {
      ctx.replace_with(st, k)?;
      res = true;
    }
    i += 1;
  }

  Ok(res)
}

/// `ReplaceExprentsPass`
pub struct ReplaceExprentsPass;

impl Pass for ReplaceExprentsPass {
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    replace_in_stat(ctx, root(pctx)?)
  }
}

/// A list of expressions of a statement the pass works on (`List<Exprent>` in Java).
#[derive(Debug, Clone, Copy)]
enum ExprList {
  Exprents,
  VarDefinitions,
  Resources,
  DoInit,
  DoCondition,
  DoInc,
  IfHead,
  SwitchCaseValues(usize),
  SwitchCaseGuards,
  SwitchHead,
  SyncHead,
}

fn list_get(ctx: &Ctx, stat: StatId, list: ExprList) -> Result<Option<Vec<Option<ExprId>>>> {
  let s = ctx.s(stat)?;
  Ok(match (list, &s.kind) {
    (ExprList::Exprents, _) => s.exprents.as_ref().map(|e| e.iter().map(|x| Some(*x)).collect()),
    (ExprList::VarDefinitions, _) => Some(s.var_definitions.iter().map(|x| Some(*x)).collect()),
    (ExprList::Resources, StatKind::TryCatch(d)) => Some(d.resources.iter().map(|x| Some(*x)).collect()),
    (ExprList::DoInit, StatKind::Do(d)) => Some(vec![d.init]),
    (ExprList::DoCondition, StatKind::Do(d)) => Some(vec![d.condition]),
    (ExprList::DoInc, StatKind::Do(d)) => Some(vec![d.inc]),
    (ExprList::IfHead, StatKind::If(d)) => Some(vec![d.head]),
    (ExprList::SwitchCaseValues(i), StatKind::Switch(d)) => d.case_values.get(i).cloned(),
    (ExprList::SwitchCaseGuards, StatKind::Switch(d)) => Some(d.case_guards.clone()),
    (ExprList::SwitchHead, StatKind::Switch(d)) => Some(vec![d.head]),
    (ExprList::SyncHead, StatKind::Synchronized(d)) => Some(vec![d.head]),
    _ => None,
  })
}

fn list_set(ctx: &mut Ctx, stat: StatId, list: ExprList, i: usize, e: ExprId) -> Result<()> {
  let oob = || DecompError::index(format!("Index {} out of bounds", i));
  let s = ctx.sm(stat)?;
  match (list, &mut s.kind) {
    (ExprList::Exprents, _) => *s.exprents.as_mut().and_then(|l| l.get_mut(i)).ok_or_else(oob)? = e,
    (ExprList::VarDefinitions, _) => *s.var_definitions.get_mut(i).ok_or_else(oob)? = e,
    (ExprList::Resources, StatKind::TryCatch(d)) => *d.resources.get_mut(i).ok_or_else(oob)? = e,
    (ExprList::DoInit, StatKind::Do(d)) => d.init = Some(e),
    (ExprList::DoCondition, StatKind::Do(d)) => d.condition = Some(e),
    (ExprList::DoInc, StatKind::Do(d)) => d.inc = Some(e),
    (ExprList::IfHead, StatKind::If(d)) => d.head = Some(e),
    (ExprList::SwitchCaseValues(c), StatKind::Switch(d)) => *d.case_values.get_mut(c).and_then(|l| l.get_mut(i)).ok_or_else(oob)? = Some(e),
    (ExprList::SwitchCaseGuards, StatKind::Switch(d)) => *d.case_guards.get_mut(i).ok_or_else(oob)? = Some(e),
    (ExprList::SwitchHead, StatKind::Switch(d)) => d.head = Some(e),
    (ExprList::SyncHead, StatKind::Synchronized(d)) => d.head = Some(e),
    _ => return Err(DecompError::illegal_state("expression list of another statement type")),
  }
  Ok(())
}

/// `ReplaceExprentsPass.replace(Statement)`
fn replace_in_stat(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  for st in ctx.stats_of(stat)? {
    res |= replace_in_stat(ctx, st)?;
  }

  let mut expr_lists: Vec<ExprList> = vec![ExprList::Exprents, ExprList::VarDefinitions];

  let t = ctx.s(stat)?.type_;
  match t {
    StatementType::CatchAll | StatementType::TryCatch => {
      // Special handling for catch declarations
      let vars: Vec<ExprId> = match &ctx.s(stat)?.kind {
        StatKind::CatchAll(d) => d.vars.clone(),
        StatKind::TryCatch(d) => d.vars.clone(),
        _ => Vec::new(),
      };
      for (i, v) in vars.into_iter().enumerate() {
        let map = expr::new_k_var(ctx, v, DeclarationType::ExceptionType)?;
        match &mut ctx.sm(stat)?.kind {
          StatKind::CatchAll(d) => {
            if let Some(slot) = d.vars.get_mut(i) {
              *slot = map;
            }
          }
          StatKind::TryCatch(d) => {
            if let Some(slot) = d.vars.get_mut(i) {
              *slot = map;
            }
          }
          _ => {}
        }
      }

      let monitor = ctx.s(stat)?.as_catch_all().and_then(|d| d.monitor);
      if t == StatementType::CatchAll {
        if let Some(m) = monitor {
          let km = expr::k_var_copy(ctx, m)?;
          if let Some(d) = ctx.sm(stat)?.as_catch_all_mut() {
            d.monitor = Some(km);
          }
        }
      } else {
        expr_lists.push(ExprList::Resources);
      }
    }
    StatementType::Do => {
      expr_lists.push(ExprList::DoInit);
      expr_lists.push(ExprList::DoCondition);
      expr_lists.push(ExprList::DoInc);
    }
    StatementType::If => expr_lists.push(ExprList::IfHead),
    StatementType::Switch => {
      let n = ctx.s(stat)?.as_switch().map(|d| d.case_values.len()).unwrap_or(0);
      for i in 0..n {
        expr_lists.push(ExprList::SwitchCaseValues(i));
      }
      expr_lists.push(ExprList::SwitchCaseGuards);
      expr_lists.push(ExprList::SwitchHead);
    }
    StatementType::Synchronized => expr_lists.push(ExprList::SyncHead),
    _ => {}
  }

  for list in expr_lists {
    let exprs = match list_get(ctx, stat, list)? {
      Some(e) => e,
      None => continue,
    };

    for (i, e) in exprs.iter().enumerate() {
      if let Some(e) = e {
        if let Some(map) = kutils::replace_exprent(ctx, *e)? {
          list_set(ctx, stat, list, i, map)?;
          res = true;
        }
      }
    }

    let exprs = list_get(ctx, stat, list)?.unwrap_or_default();
    for ex in exprs.into_iter().flatten() {
      res |= replace_in_expr(ctx, ex)?;
    }
  }

  Ok(res)
}

/// `ReplaceExprentsPass.replace(Exprent)`
fn replace_in_expr(ctx: &mut Ctx, expr: ExprId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  for ex in ops::get_all_exprents(ctx, expr)? {
    res |= replace_in_expr(ctx, ex)?;
    if let Some(map) = kutils::replace_exprent(ctx, ex)? {
      ops::replace_exprent(ctx, expr, ex, map)?;
      res = true;
    }
  }

  Ok(res)
}

// ----------------------------------------------------------------------------
// ResugarKotlinMethodsPass
// ----------------------------------------------------------------------------

/// The match engines of `ResugarKotlinMethodsPass`.
struct ResugarEngines {
  nonnull_intrinsics: Vec<MatchEngine>,
  equal_intrinsic: MatchEngine,
  ternary_null_check: MatchEngine,
  get_kclass: MatchEngine,
}

impl ResugarEngines {
  fn new() -> Result<Self> {
    Ok(ResugarEngines {
      nonnull_intrinsics: vec![
        MatchEngine::new(&["exprent type:invocation invclass:kotlin/jvm/internal/Intrinsics signature:checkNotNullParameter(Ljava/lang/Object;Ljava/lang/String;)V"])?,
        MatchEngine::new(&["exprent type:invocation invclass:kotlin/jvm/internal/Intrinsics signature:checkNotNullExpressionValue(Ljava/lang/Object;Ljava/lang/String;)V"])?,
        MatchEngine::new(&["exprent type:invocation invclass:kotlin/jvm/internal/Intrinsics signature:checkNotNull(Ljava/lang/Object;Ljava/lang/String;)V"])?,
        MatchEngine::new(&["exprent type:invocation invclass:kotlin/jvm/internal/Intrinsics signature:checkNotNull(Ljava/lang/Object;)V"])?,
      ],
      // Intrinsics.areEqual($lhs$, $rhs$)
      equal_intrinsic: MatchEngine::new(&["exprent type:invocation invclass:kotlin/jvm/internal/Intrinsics name:areEqual parameter:0:$lhs$ parameter:1:$rhs$"])?,
      // ($x$ != null) ? $x$ : $y$
      ternary_null_check: MatchEngine::new(&[
        "exprent type:function functype:ternary",
        " exprent position:1 ret:$x1$",
        " exprent position:2 ret:$y$",
        " exprent position:0 type:function functype:neq",
        "  exprent ret:$x$",
        "  exprent type:constant consttype:null",
      ])?,
      // Reflection.getOrCreateKotlinClass($class$)
      get_kclass: MatchEngine::new(&["exprent type:invocation invclass:kotlin/jvm/internal/Reflection name:getOrCreateKotlinClass parameter:0:$class$"])?,
    })
  }
}

/// `ResugarKotlinMethodsPass.ResugarRes`
struct ResugarRes {
  expr: Option<ExprId>,
  remove: bool,
}

fn variable(engine: &MatchEngine, name: &str) -> Result<ExprId> {
  match engine.get_variable_value(name) {
    Some(MatchValue::Expr(e)) => Ok(*e),
    _ => Err(DecompError::class_cast(format!("{} is no Exprent", name))),
  }
}

/// `ResugarKotlinMethodsPass`
pub struct ResugarKotlinMethodsPass;

impl Pass for ResugarKotlinMethodsPass {
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    let mut engines = ResugarEngines::new()?;
    let mut res = false;

    let mut digraph = FlattenStatementsHelper::build(ctx, root(pctx)?)?;

    for index in 0..digraph.nodes.len() {
      let nd = match digraph.nodes.get(index) {
        Some(n) => *n,
        None => break,
      };
      for ex in digraph.exprents(ctx, nd)? {
        res |= resugar_exprs(ctx, &mut engines, ex)?;
      }

      let mut i = 0usize;
      while i < digraph.exprent_count(ctx, nd)? {
        let expr = digraph.exprent_at(ctx, nd, i)?.ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;

        let expr_res = resugar_expr(ctx, &mut engines, expr)?;
        if expr_res.remove {
          digraph.remove_exprent(ctx, nd, i)?;
          res = true;
          continue;
        } else if let Some(e) = expr_res.expr {
          digraph.set_exprent(ctx, nd, i, e)?;
          res = true;
        }
        i += 1;
      }
    }

    Ok(res)
  }
}

fn resugar_exprs(ctx: &mut Ctx, engines: &mut ResugarEngines, expr: ExprId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  for ex in ops::get_all_exprents(ctx, expr)? {
    res |= resugar_exprs(ctx, engines, ex)?;

    if let Some(map) = resugar_expr(ctx, engines, ex)?.expr {
      ops::replace_exprent(ctx, expr, ex, map)?;
      res = true;
    }
  }

  Ok(res)
}

fn resugar_expr(ctx: &mut Ctx, engines: &mut ResugarEngines, ex: ExprId) -> Result<ResugarRes> {
  for engine in engines.nonnull_intrinsics.iter_mut() {
    if engine.match_object(ctx, Matchable::Expr(ex))? {
      return Ok(ResugarRes { expr: None, remove: true });
    }
  }

  if engines.equal_intrinsic.match_object(ctx, Matchable::Expr(ex))? {
    let lhs = variable(&engines.equal_intrinsic, "$lhs$")?;
    let rhs = variable(&engines.equal_intrinsic, "$rhs$")?;
    let e = expr::new_k_function(ctx, FunctionType::Eq, &[lhs, rhs], None)?;
    return Ok(ResugarRes { expr: Some(e), remove: false });
  }

  if engines.ternary_null_check.match_object(ctx, Matchable::Expr(ex))? {
    let mut inner_val = variable(&engines.ternary_null_check, "$x1$")?;
    if ctx.e(inner_val)?.as_invocation().is_some() && helpers::is_unboxing_call(ctx, inner_val)? {
      inner_val = invocation_instance(ctx, inner_val)?.ok_or_else(|| DecompError::null("unboxing call without instance"))?;
    }

    let x = variable(&engines.ternary_null_check, "$x$")?;
    if is_var(ctx, inner_val)? && ops::equals(ctx, x, inner_val)? {
      let y = variable(&engines.ternary_null_check, "$y$")?;
      let e = expr::new_k_function_k(ctx, KFunctionType::IfNull, &[x, y], None)?;
      return Ok(ResugarRes { expr: Some(e), remove: false });
    }
  }

  if engines.get_kclass.match_object(ctx, Matchable::Expr(ex))? {
    let class = variable(&engines.get_kclass, "$class$")?;
    let e = expr::new_k_function_k(ctx, KFunctionType::GetKClass, &[class], None)?;
    return Ok(ResugarRes { expr: Some(e), remove: false });
  }

  Ok(ResugarRes { expr: None, remove: false })
}

// ----------------------------------------------------------------------------
// CollapseStringConcatPass
// ----------------------------------------------------------------------------

/// `CollapseStringConcatPass`
pub struct CollapseStringConcatPass;

impl Pass for CollapseStringConcatPass {
  fn run(&self, ctx: &mut Ctx, pctx: &mut PassContext<'_>) -> Result<bool> {
    collapse_in_stat(ctx, root(pctx)?)
  }
}

fn collapse_in_stat(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  if !decompiler_context::get_option(COLLAPSE_STRING_CONCATENATION) {
    return Ok(false);
  }

  let mut res = false;

  for st in ctx.stats_of(stat)? {
    res |= collapse_in_stat(ctx, st)?;
  }

  let exprs: Vec<ExprId> = match &ctx.s(stat)?.kind {
    StatKind::BasicBlock(_) => ctx.s(stat)?.exprents.clone().unwrap_or_default(),
    StatKind::If(d) => d.head.into_iter().collect(),
    _ => Vec::new(),
  };

  for ex in exprs {
    res |= collapse_in_expr(ctx, ex)?;
  }

  Ok(res)
}

/// `CollapseStringConcatPass.isStringConcat(kex)`
fn is_string_concat(ctx: &Ctx, kex: ExprId) -> Result<bool> {
  let t = any_function_type(ctx, kex)?;
  Ok(t == AnyFunctionType::Java(FunctionType::StrConcat) || t == AnyFunctionType::Kotlin(KFunctionType::StrTemplate))
}

fn is_kfunction(ctx: &Ctx, e: ExprId) -> Result<bool> {
  Ok(matches!(expr::kexpr(ctx, e)?, Some(expr::KExpr::Function { .. })))
}

/// `List.indexOf(o)` with `equals`
fn index_of_equal(ctx: &mut Ctx, list: &[ExprId], e: ExprId) -> Result<Option<usize>> {
  for (i, x) in list.iter().enumerate() {
    if ops::equals(ctx, *x, e)? {
      return Ok(Some(i));
    }
  }
  Ok(None)
}

fn collapse_in_expr(ctx: &mut Ctx, ex: ExprId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  for e in ops::get_all_exprents(ctx, ex)? {
    res |= collapse_in_expr(ctx, e)?;
  }

  if is_kfunction(ctx, ex)? && is_string_concat(ctx, ex)? {
    let operands = ctx.e(ex)?.as_function().map(|f| f.lst_operands.clone()).unwrap_or_default();
    for child in operands {
      if is_kfunction(ctx, child)? && is_string_concat(ctx, child)? {
        let child_operands = ctx.e(child)?.as_function().map(|f| f.lst_operands.clone()).unwrap_or_default();
        let mut lst = ctx.e(ex)?.as_function().map(|f| f.lst_operands.clone()).unwrap_or_default();
        // lstOperands.addAll(lstOperands.indexOf(child), childKex.getLstOperands())
        let index = index_of_equal(ctx, &lst, child)?.ok_or_else(|| DecompError::index("Index: -1"))?;
        for (k, c) in child_operands.into_iter().enumerate() {
          lst.insert(index + k, c);
        }
        // lstOperands.remove(child)
        if let Some(r) = index_of_equal(ctx, &lst, child)? {
          lst.remove(r);
        }
        if let Some(f) = ctx.em(ex)?.as_function_mut() {
          f.lst_operands = lst;
        }
      }
    }
    expr::set_func_type_k(ctx, ex, KFunctionType::StrTemplate)?;
    res = true;
  }

  Ok(res)
}
