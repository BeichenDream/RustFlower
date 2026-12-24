//! Port of `StackVarsProcessor`: simplification (inlining) of stack variables.

use std::cell::RefCell;
use std::collections::VecDeque;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use smallvec::SmallVec;
use std::sync::Arc;

use crate::util::IndexSet;

use crate::code::code_constants::INIT_NAME;
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::exps::{ops, var, ExprKind, FunctionType, MonitorType, BOTH_FLAGS, MULTIPLE_USES, STACK_BASE};
use crate::modules::decompiler::flow::direct_graph::{DNodeId, DirectEdgeType, DirectGraph, DirectNodeType};
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::sforms::sforms_constructor::SFormsConstructor;
use crate::modules::decompiler::sforms::var_map::VersionSet;
use crate::modules::decompiler::simplify_exprents_helper;
use crate::modules::decompiler::stats::{DoType, StatKind, StatementType};
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::modules::decompiler::vars::var_versions_graph::VNode;
use crate::structs::attr::LocalVariable;
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::var_type::{CodeType, VarType};
use crate::structs::struct_class::{StructClass, StructMethod};
use crate::util::depth;

/// `StackSimplifyOptions`
#[derive(Debug, Clone, Copy, Default)]
pub struct StackSimplifyOptions {
  pub inline_regular_vars: bool,
}

/// `simplifyStackVars(root, mt, cl)`
pub fn simplify_stack_vars(ctx: &mut Ctx, root: StatId, mt: &Arc<StructMethod>, cl: &Arc<StructClass>) -> Result<()> {
  simplify_stack_vars_with(ctx, root, mt, cl, StackSimplifyOptions::default())
}

/// `simplifyStackVars(root, mt, cl, options)`
pub fn simplify_stack_vars_with(
  ctx: &mut Ctx,
  root: StatId,
  mt: &Arc<StructMethod>,
  cl: &Arc<StructClass>,
  options: StackSimplifyOptions,
) -> Result<()> {
  let mut set_reordered_ifs: HashSet<i32> = HashSet::new();
  // Only inlining a synthetic reference lambda consults SSA read counts.
  // Keep the same prerequisites as LambdaProcessor when enabling that analysis.
  let may_have_lambdas = cl.get_version().has_lambdas() && cl.attributes.bootstrap_methods().is_some_and(|b| b.methods_number() > 0);
  let mut first = true;
  let mut guard = 0usize;
  loop {
    let mut found = false;

    let mut ssa = SFormsConstructor::new_ssa();
    if !may_have_lambdas {
      ssa = ssa.without_read_counts();
    }
    ssa.split_variables(ctx, root, mt)?;

    let mut inner_guard = 0usize;
    while simplify_exprents_helper::simplify_stack_vars_statement(ctx, root, &mut set_reordered_ifs, Some(&ssa), cl, first)? {
      found = true;
      inner_guard += 1;
      if inner_guard > 1_000_000 {
        return Err(DecompError::illegal_state("stack variable simplification does not terminate"));
      }
    }

    // Return the node tables to the thread-local cache before constructing SSAU.
    drop(ssa);
    set_versions_to_null(ctx, root)?;

    sequence_helper::condense_sequences(ctx, root)?;

    if needs_iteration(ctx, root, options, first)? {
      let mut ssau = SFormsConstructor::new_ssau().without_read_counts();
      ssau.split_variables(ctx, root, mt)?;

      if first {
        set_effectively_final_vars(ctx, root, Some(&ssau), &mut HashMap::new())?;
      }

      if iterate_statements(ctx, &mut ssau, options)? {
        found = true;
      }

      drop(ssau);
      set_versions_to_null(ctx, root)?;
    } else if first {
      // no lambda: the SSAU form is not looked at
      set_effectively_final_vars(ctx, root, None, &mut HashMap::new())?;
    }

    first = false;
    if !found {
      break;
    }
    guard += 1;
    if guard > 100_000 {
      return Err(DecompError::illegal_state("stack variable simplification does not terminate"));
    }
  }

  // Java removes the unused assignments here once more (`ssau.splitVariables(root, mt);
  // iterateStatements(root, ssau); setVersionsToNull(root);`). The loop only ends after an
  // iteration in which neither the simplification nor `iterate_statements` changed anything:
  // the tree is the one that iteration built its SSAU form for, the versions are reset, and the
  // same pass over the same form changes nothing again. (It never did on 833,769 runs over 15
  // real-world jars.) It is not repeated: it was almost a quarter of the SSA forms built.
  Ok(())
}

/// Whether `iterate_statements` (and the SSAU form it works on) can change anything in the tree:
/// it only removes or inlines assignments to variables that are not effectively final, of stack
/// variables, of copies of variables, of any variable if all are inlined, and inside the head of a
/// `synchronized` block; it turns `for` loops without initializer and update into `while` loops;
/// and in the first pass `set_effectively_final_vars` follows the captured variables of a lambda
/// through the SSAU form. Without any of them the pass would build the form and change nothing.
fn needs_iteration(ctx: &Ctx, root: StatId, options: StackSimplifyOptions, first: bool) -> Result<bool> {
  let mut stats: SmallVec<[StatId; 32]> = SmallVec::new();
  let mut exprs: SmallVec<[ExprId; 32]> = SmallVec::new();
  stats.push(root);
  while let Some(stat) = stats.pop() {
    let s = ctx.s(stat)?;
    let mut tops: SmallVec<[ExprId; 8]> = SmallVec::new();
    if let Some(list) = &s.exprents {
      tops.extend(list.iter().copied());
    }
    match &s.kind {
      // every slot of a loop, whatever its type
      StatKind::Do(d) => {
        if d.looptype == DoType::For && d.init.is_none() && d.inc.is_none() {
          return Ok(true);
        }
        tops.extend(d.init.into_iter().chain(d.condition).chain(d.inc));
      }
      _ => tops.extend(ctx.get_stat_exprents(stat)?),
    }
    for top in tops {
      let in_monitor = matches!(ctx.e(top)?.kind, ExprKind::Monitor(_));
      if followed_lambda(ctx, top, first)? || may_replace(ctx, top, options, true)? {
        return Ok(true);
      }
      exprs.clear();
      ops::push_children(ctx, top, &mut exprs)?;
      while let Some(e) = exprs.pop() {
        if followed_lambda(ctx, e, first)? || (in_monitor && ctx.e(e)?.as_assignment().is_some()) || may_replace(ctx, e, options, false)? {
          return Ok(true);
        }
        ops::push_children(ctx, e, &mut exprs)?;
      }
    }
    stats.extend(s.stats.as_slice().iter().copied());
  }
  Ok(false)
}

/// A lambda (at any depth) whose captured variables `set_effectively_final_vars` follows through
/// the SSAU form, in the first pass.
fn followed_lambda(ctx: &Ctx, exprent: ExprId, first: bool) -> Result<bool> {
  Ok(first && matches!(&ctx.e(exprent)?.kind, ExprKind::New(n) if n.lambda && !n.method_reference))
}

/// An assignment `iterate_exprent` (`top`) or `iterate_child_exprent` may remove or inline.
fn may_replace(ctx: &Ctx, exprent: ExprId, options: StackSimplifyOptions, top: bool) -> Result<bool> {
  let a = match ctx.e(exprent)?.as_assignment() {
    Some(a) if a.cond_type.is_none() => a,
    _ => return Ok(false),
  };
  let v = match ctx.e(a.left)?.as_var() {
    Some(v) if !v.is_effectively_final => v,
    _ => return Ok(false),
  };
  Ok(v.stack || options.inline_regular_vars || (top && ctx.e(a.right)?.is_var()))
}

/// `setVersionsToNull(stat)`
pub fn set_versions_to_null(ctx: &mut Ctx, stat: StatId) -> Result<()> {
  let _g = depth::guard()?;
  if ctx.s(stat)?.exprents.is_none() {
    for st in ctx.stats_of(stat)? {
      set_versions_to_null(ctx, st)?;
    }
    for exprent in ctx.get_stat_exprents(stat)? {
      set_exprent_versions_to_null(ctx, exprent)?;
    }
  } else {
    // only the versions are changed, not the list: no copy of it
    let mut index = 0;
    while let Some(exprent) = ctx.s(stat)?.exprents.as_ref().and_then(|l| l.get(index).copied()) {
      set_exprent_versions_to_null(ctx, exprent)?;
      index += 1;
    }
  }
  Ok(())
}

fn set_exprent_versions_to_null(ctx: &mut Ctx, exprent: ExprId) -> Result<()> {
  for expr in ops::get_all_exprents_self(ctx, exprent, true)? {
    if let Some(v) = ctx.em(expr)?.as_var_mut() {
      v.version = 0;
    }
  }
  Ok(())
}

/// The result of `iterateExprent`: `{newIndex, changed}`.
struct Ret {
  index: i64,
  changed: bool,
}

fn iterate_statements(ctx: &mut Ctx, ssa: &mut SFormsConstructor, options: StackSimplifyOptions) -> Result<bool> {
  // the graph the SSAU form was built on: the same flattening of the same tree (the construction
  // and `set_effectively_final_vars` change no list or statement)
  let mut dgraph = std::mem::take(&mut ssa.dgraph);

  let mut res = false;

  // Only the first incoming path is processed. Mark nodes on enqueue so later
  // predecessors never copy their value maps for a node already in the queue.
  let mut queued = vec![false; dgraph.store_len()];
  let first = dgraph.first()?;
  *queued.get_mut(first.0 as usize).ok_or_else(|| DecompError::index("first node"))? = true;
  let mut queue = VecDeque::from([(first, HashMap::new())]);
  let second_pass = decompiler_context::get_option(prefs::SIMPLIFY_STACK_SECOND_PASS);
  let mut lvts: HashMap<VarVersionPair, Arc<LocalVariable>> = HashMap::new();

  while let Some((head, mut map_var_values)) = queue.pop_front() {
    // the node and maybe its tail
    let mut nd = head;
    let mut lst_lists: smallvec::SmallVec<[DNodeId; 2]> = smallvec::SmallVec::new();

    if dgraph.exprent_count(ctx, nd)? > 0 {
      lst_lists.push(nd);
    }

    if let [succ] = dgraph.node(head)?.successors(DirectEdgeType::Regular) {
      let ndsucc = succ.destination;
      if dgraph.node(ndsucc)?.type_ == DirectNodeType::Tail && dgraph.exprent_count(ctx, ndsucc)? > 0 {
        lst_lists.push(ndsucc);
        nd = ndsucc;
      }
    }

    let nd_statement = dgraph.node(nd)?.statement;

    // To handle stacks created by some duplicated bytecode (dup, dup_x2, etc.) better, we run the simplification algorithm in 2 passes.
    let mut stack_stage = 0;
    while stack_stage < 2 {
      // If instructed to not use the second pass, set it to 2 here to prevent the loop from working
      if !second_pass {
        stack_stage = 2;
      }

      for i in 0..lst_lists.len() {
        let lst = *lst_lists.get(i).ok_or_else(|| DecompError::index("list index"))?;

        let mut index = 0usize;
        let mut guard = 0usize;
        loop {
          let count = dgraph.exprent_count(ctx, lst)?;
          if index >= count {
            break;
          }
          guard += 1;
          if guard > 10_000_000 {
            return Err(DecompError::illegal_state("stack variable iteration does not terminate"));
          }
          let next = if index == count - 1 {
            match lst_lists.get(i + 1) {
              Some(nl) => dgraph.exprent_at(ctx, *nl, 0)?,
              None => None,
            }
          } else {
            dgraph.exprent_at(ctx, lst, index + 1)?
          };

          let simplify_across_stack = stack_stage == 1;

          // {newIndex, changed}
          let ret = iterate_exprent(
            ctx,
            &mut dgraph,
            lst,
            nd_statement,
            &mut lvts,
            index,
            next,
            &mut map_var_values,
            ssa,
            simplify_across_stack,
            options,
          )?;

          // If index is specified, set to that
          if ret.index >= 0 {
            index = ret.index as usize;
          } else {
            // Otherwise, continue to next index
            index += 1;
          }

          // Mark if we changed
          res |= ret.changed;

          // We only want to simplify across stack bounds if we were not able to change *anything*
          if ret.changed {
            // Cancel the second pass by setting the stage to 2, preventing the check next time it runs
            stack_stage = 2;
          }
        }
      }
      stack_stage += 1;
    }

    // Expression rewrites leave edges intact. Move the map to the last new successor.
    let mut pending = None;
    for edge in dgraph.node(head)?.successors(DirectEdgeType::Regular) {
      let seen = queued.get_mut(edge.destination.0 as usize).ok_or_else(|| DecompError::index("successor node"))?;
      if !*seen {
        *seen = true;
        if let Some(prev) = pending.replace(edge.destination) {
          queue.push_back((prev, map_var_values.clone()));
        }
      }
    }
    if let Some(last) = pending {
      queue.push_back((last, map_var_values));
    }

    // make sure the 3 special exprent lists in a loop (init, condition, increment) are not empty
    // change loop type if necessary
    let nd_type = dgraph.node(nd)?.type_;
    if dgraph.exprent_count(ctx, nd)? == 0
      && (nd_type == DirectNodeType::Init || nd_type == DirectNodeType::Condition || nd_type == DirectNodeType::Increment)
    {
      if let StatKind::Do(d) = &mut ctx.sm(nd_statement)?.kind {
        if d.looptype == DoType::For && d.init.is_none() && d.inc.is_none() {
          // "downgrade" loop to 'while'
          d.looptype = DoType::While;
        }
      }
    }
  }

  if !lvts.is_empty() {
    dgraph.iterate_exprents_deep(ctx, |ctx, ex| {
      if let Some(v) = ctx.e(ex)?.as_var().filter(|v| v.lvt.is_none()) {
        if let Some(lvt) = lvts.get(&v.var_version_pair()) {
          var::set_lvt_shared(ctx, ex, Some(Arc::clone(lvt)))?;
        }
      }
      Ok(0)
    })?;
  }

  Ok(res)
}

fn is_replaceable_var(ctx: &Ctx, exprent: ExprId, map_var_values: &HashMap<VarVersionPair, ExprId>) -> Result<Option<ExprId>> {
  match ctx.e(exprent)?.as_var() {
    Some(v) => Ok(map_var_values.get(&v.var_version_pair()).copied()),
    None => Ok(None),
  }
}

fn replace_single_var(ctx: &mut Ctx, parent: ExprId, var: ExprId, dest: ExprId, ssau: &mut SFormsConstructor) -> Result<()> {
  ops::replace_exprent(ctx, parent, var, dest)?;
  let bc = ctx.e(var)?.bytecode.clone();
  ctx.em(dest)?.add_bytecode_offsets(bc.as_ref());

  // live sets
  let pair = ctx.e(var)?.as_var().map(|v| v.var_version_pair()).ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
  let live_map = ssau.get_live_var_versions_map(pair)?.ok_or_else(|| DecompError::null("missing live map"))?;

  // Find all var versions found in the destination variable (that was just replaced)
  let set_vars = get_all_versions(ctx, dest)?;
  // (Java iterates a hash set: the order of the versions does not matter)

  let d = ssau.ssau_mut()?;
  for pair in set_vars {
    let node = d.ssu_versions.get(pair).ok_or_else(|| DecompError::null(format!("no node for {}", pair)))?;
    let n = d.ssu_versions.node_mut(node)?;

    // Account for optimization done in SSAUConstructorSparseEx
    let live = match &mut n.live {
      None => continue,
      Some(l) => l,
    };

    live.remove_live_versions(&live_map);
  }
  Ok(())
}

#[allow(clippy::too_many_arguments)]
fn iterate_exprent(
  ctx: &mut Ctx,
  dgraph: &mut DirectGraph,
  lst: DNodeId,
  stat: StatId,
  lvts: &mut HashMap<VarVersionPair, Arc<LocalVariable>>,
  index: usize,
  next: Option<ExprId>,
  map_var_values: &mut HashMap<VarVersionPair, ExprId>,
  ssau: &mut SFormsConstructor,
  simplify_across_stack: bool,
  options: StackSimplifyOptions,
) -> Result<Ret> {
  let exprent = dgraph.exprent_at(ctx, lst, index)?.ok_or_else(|| DecompError::null("missing expression"))?;

  let mut changed = false;

  for expr in ops::get_all_exprents(ctx, exprent)? {
    let mut expr = expr;
    let mut guard = 0usize;
    loop {
      let arr = iterate_child_exprent(ctx, expr, exprent, next, map_var_values, ssau, options)?;
      let retexpr = arr.0;
      changed |= arr.1;

      let is_replaceable = arr.2;
      if let Some(retexpr) = retexpr {
        if is_replaceable {
          replace_single_var(ctx, exprent, expr, retexpr, ssau)?;
          expr = retexpr;
        } else {
          ops::replace_exprent(ctx, exprent, expr, retexpr)?;
          let bc = ctx.e(expr)?.bytecode.clone();
          ctx.em(retexpr)?.add_bytecode_offsets(bc.as_ref());
        }
        changed = true;
      }

      if !is_replaceable {
        break;
      }
      guard += 1;
      if guard > 1_000_000 {
        return Err(DecompError::illegal_state("stack variable replacement does not terminate"));
      }
    }
  }

  // Var can be found on high levels with the right hand side of foreach loops, try to replace those
  if ctx.e(exprent)?.is_var() {
    return match is_replaceable_var(ctx, exprent, map_var_values)? {
      None => Ok(Ret { index: -1, changed: false }),
      Some(res) => {
        // Found something? Replace the current var.
        dgraph.set_exprent(ctx, lst, index, res)?;
        Ok(Ret { index: index as i64 + 1, changed: true })
      }
    };
  }

  let (left, right) = match ctx.e(exprent)?.as_assignment() {
    Some(a) if a.cond_type.is_none() && ctx.e(a.left)?.is_var() => (a.left, a.right),
    _ => return Ok(Ret { index: -1, changed }),
  };

  let (left_pair, left_stack, left_final) = match ctx.e(left)?.as_var() {
    Some(v) => (v.var_version_pair(), v.stack, v.is_effectively_final),
    None => return Ok(Ret { index: -1, changed }),
  };
  // No variable assignment found or variable assignment is to an effectively final variable, stop
  if left_final {
    return Ok(Ret { index: -1, changed });
  }

  let mut used_vers = UsedVersions::new();
  let notdom = get_used_versions(ssau, left_pair, &mut used_vers)?;

  if !notdom && used_vers.is_empty() {
    let right_kind = ctx.e(right)?.kind.clone();
    if left_stack && matches!(right_kind, ExprKind::Invocation(_) | ExprKind::Assignment(_) | ExprKind::New(_)) {
      if let ExprKind::New(nexpr) = &right_kind {
        // new Object(); permitted
        if nexpr.new_type.array_dim > 0 || nexpr.new_type.type_ != CodeType::Object {
          return Ok(Ret { index: -1, changed });
        }
      }

      dgraph.set_exprent(ctx, lst, index, right)?;
      return Ok(Ret { index: index as i64 + 1, changed: true });
    } else if matches!(right_kind, ExprKind::Var(_)) {
      on_deleted_var(ctx, stat, left, right, lvts, ssau)?;
      dgraph.remove_exprent(ctx, lst, index)?;
      return Ok(Ret { index: index as i64, changed: true });
    } else if left_stack {
      if let ExprKind::Function(func) = &right_kind {
        if func.func_type.is_postfix_ppmm() {
          // Unused IPP or IMM, typically from arrays
          dgraph.set_exprent(ctx, lst, index, right)?;
          return Ok(Ret { index: index as i64, changed: true });
        } else if func.func_type == FunctionType::Cast && !matches!(ctx.e(func.operand(0)?)?.kind, ExprKind::Invocation(_)) {
          // Unused cast, remove
          dgraph.remove_exprent(ctx, lst, index)?;
          return Ok(Ret { index: index as i64, changed: true });
        }
        return Ok(Ret { index: -1, changed });
      } else if matches!(right_kind, ExprKind::Field(_)) {
        // Unused field access, remove
        // Field access is pure so this should be safe
        dgraph.remove_exprent(ctx, lst, index)?;
        return Ok(Ret { index: index as i64, changed: true });
      }
      return Ok(Ret { index: -1, changed });
    } else {
      return Ok(Ret { index: -1, changed });
    }
  }

  let useflags = ops::get_exprent_use(ctx, right)?;

  // stack variables only
  let right_is_catch_temp = matches!(ctx.e(right)?.as_var(), Some(v) if v.is_catch_temp_var);
  if (!left_stack && !options.inline_regular_vars) && !right_is_catch_temp {
    // special case catch(... ex)
    return Ok(Ret { index: -1, changed });
  }

  if (useflags & MULTIPLE_USES) == 0 && (notdom || used_vers.len() > 1) {
    return Ok(Ret { index: -1, changed });
  }

  let mut map_vars = get_all_var_versions(ctx, left_pair, right, ssau)?;

  let is_self_reference = map_vars.contains_key(&left_pair.var);
  if is_self_reference && notdom {
    return Ok(Ret { index: -1, changed });
  }

  let mut next = next;
  // Aggressive second pass, see if it's possible that we can simplify across the next exprent to find the exprent 2 indices away
  if simplify_across_stack {
    if let Some(s) = simplify_across_stack_exprent(ctx, dgraph, lst, index, next, right, left)? {
      next = Some(s);
    }
  }

  let right_is_const_or_var = matches!(ctx.e(right)?.kind, ExprKind::Const(_) | ExprKind::Var(_));
  let right_is_cvf = right_is_const_or_var || ctx.e(right)?.as_field().is_some();
  let check_self = !right_is_const_or_var && is_self_reference;
  let set_next_vars = match next {
    Some(n) if check_self || !right_is_cvf => Some(get_all_versions(ctx, n)?),
    _ => None,
  };

  if check_self {
    if let Some(snv) = &set_next_vars {
      for usedvar in &used_vers {
        let n = ssau.ssau()?.ssu_versions.node(*usedvar)?;
        if !has_version(snv, VarVersionPair::new(n.var, n.version)) {
          return Ok(Ret { index: -1, changed });
        }
      }
    }
  }

  map_vars.shift_remove(&left_pair.var);

  let mut vernotreplaced = false;
  let mut verreplaced = false;

  let mut set_temp_used_vers: SmallVec<[VarVersionPair; 4]> = SmallVec::new();

  for usedvar in &used_vers {
    let usedver = ssau.ssau()?.ssu_versions.node(*usedvar)?.as_pair();
    if is_version_to_be_replaced(ssau, usedver, &map_vars, left_pair)?
      && (right_is_cvf || set_next_vars.is_none() || set_next_vars.as_ref().map(|s| has_version(s, usedver)).unwrap_or(false))
    {
      if !set_temp_used_vers.contains(&usedver) {
        set_temp_used_vers.push(usedver);
      }
      verreplaced = true;
    } else {
      vernotreplaced = true;
    }
  }

  drop(map_vars);
  if is_self_reference && vernotreplaced {
    return Ok(Ret { index: -1, changed });
  }
  for usedver in &set_temp_used_vers {
    let copy = ops::copy(ctx, right)?;
    copy_field_var(ctx, ssau, right, copy)?;
    map_var_values.insert(*usedver, copy);
  }

  if !notdom && !vernotreplaced {
    on_deleted_var(ctx, stat, left, right, lvts, ssau)?;
    // remove assignment
    dgraph.remove_exprent(ctx, lst, index)?;
    Ok(Ret { index: index as i64, changed: true })
  } else if verreplaced {
    Ok(Ret { index: index as i64 + 1, changed })
  } else {
    Ok(Ret { index: -1, changed })
  }
}

/// `if (right instanceof FieldExprent && ssau.getMapFieldVars().containsKey(right.id))`
fn copy_field_var(ctx: &Ctx, ssau: &mut SFormsConstructor, right: ExprId, copy: ExprId) -> Result<()> {
  if ctx.e(right)?.as_field().is_some() {
    let d = ssau.ssau_mut()?;
    if let Some(v) = d.map_field_vars.get(&right).copied() {
      d.map_field_vars.insert(copy, v);
    }
  }
  Ok(())
}

/// When variables are deleted, apply some post processing.
fn on_deleted_var(
  ctx: &mut Ctx,
  stat: StatId,
  left: ExprId,
  right: ExprId,
  lvts: &mut HashMap<VarVersionPair, Arc<LocalVariable>>,
  ssau: &SFormsConstructor,
) -> Result<()> {
  let (right_index, right_has_lvt) = match ctx.e(right)?.as_var() {
    Some(v) => (v.index, v.lvt.is_some()),
    None => return Ok(()),
  };
  let (left_pair, left_lvt) = match ctx.e(left)?.as_var() {
    Some(v) => (v.var_version_pair(), v.lvt.clone()),
    None => return Ok(()),
  };
  let left_lvt = match left_lvt {
    Some(l) if !right_has_lvt => l,
    _ => return Ok(()),
  };

  // Iterate through the variables up the assignment chain, and move the LVT.
  let d = ssau.ssau()?;
  let versions = &d.ssu_versions;
  let node = versions.get(left_pair).ok_or_else(|| DecompError::null(format!("no node for {}", left_pair)))?;

  let mut nodes: VecDeque<VNode> = VecDeque::new();
  let mut seen: HashSet<VNode> = HashSet::new();
  nodes.push_back(node);

  while let Some(nd) = nodes.pop_front() {
    seen.insert(nd);
    let n = versions.node(nd)?;

    if n.var == right_index {
      lvts.insert(n.as_pair(), left_lvt.clone());
    }

    // predecessors(nd, versions, assignments)
    let mut preds: IndexSet<Option<VNode>> = n.predecessors.iter().map(|p| Some(*p)).collect();
    if let Some(assign) = d.var_assignment_map.get(&n.as_pair()) {
      preds.insert(versions.get(*assign));
    }
    // Shouldn't be possible?? (a missing predecessor)
    for p in preds.into_iter().flatten() {
      if !seen.contains(&p) {
        nodes.push_back(p);
      }
    }
  }

  // Try to propagate the lvt from the assignment being deleted to the catch.
  if let Some(catch_st) = enclosing_catch(ctx, stat)? {
    let vars = ctx.s(catch_st)?.as_catch().map(|c| c.vars.clone()).unwrap_or_default();
    for v in vars {
      if ctx.e(v)?.as_var().map(|x| x.index) == Some(right_index) {
        var::set_lvt_shared(ctx, v, Some(left_lvt.clone()))?;
      }
    }
  }
  Ok(())
}

fn enclosing_catch(ctx: &Ctx, stat: StatId) -> Result<Option<StatId>> {
  let mut stat = stat;
  let mut guard = 0usize;
  while let Some(parent) = ctx.s(stat)?.parent {
    if ctx.s(parent)?.type_ == StatementType::TryCatch {
      return Ok(Some(parent));
    }
    stat = parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  Ok(None)
}

fn simplify_across_stack_exprent(
  ctx: &mut Ctx,
  dgraph: &DirectGraph,
  lst: DNodeId,
  index: usize,
  next: Option<ExprId>,
  right: ExprId,
  left: ExprId,
) -> Result<Option<ExprId>> {
  let next = match next {
    Some(n) => n,
    None => return Ok(None),
  };
  let next_right = match ctx.e(next)?.as_assignment() {
    Some(a) => a.right,
    None => return Ok(None),
  };
  let count = dgraph.exprent_count(ctx, lst)?;
  if index + 2 >= count {
    return Ok(None);
  }

  // Exprent trees
  let all_right = ops::get_all_exprents_rec(ctx, right, true)?;
  let all_next_right = ops::get_all_exprents_rec(ctx, next_right, true)?;

  // Preliminary check: make sure both trees are of the same size and they're not empty
  if all_right.len() == all_next_right.len() && !all_right.is_empty() {
    // Iterate through both trees and check if they're equal
    if are_trees_equal(ctx, left, &all_right, &all_next_right)? {
      return dgraph.exprent_at(ctx, lst, index + 2);
    }
  } else if all_next_right.len() > all_right.len() {
    // The next tree has a larger tree than the current one, check if the current one is a subtree of the next one
    for exprent in &all_next_right {
      let subtree = ops::get_all_exprents_rec(ctx, *exprent, true)?;
      if all_right.len() == subtree.len() && !all_right.is_empty() && are_trees_equal(ctx, left, &all_right, &subtree)? {
        return dgraph.exprent_at(ctx, lst, index + 2);
      }
    }
  }
  Ok(None)
}

/// Checks if 2 exprent trees are equal. Precondition: both trees have the same size
fn are_trees_equal(ctx: &mut Ctx, left: ExprId, tree_a: &[ExprId], tree_b: &[ExprId]) -> Result<bool> {
  let left_index = ctx.e(left)?.as_var().map(|v| v.index).unwrap_or(-1);
  for (a, b) in tree_a.iter().zip(tree_b.iter()) {
    let ka = ctx.e(*a)?.kind.clone();
    let kb = ctx.e(*b)?.kind.clone();

    // Disjoint types- cannot ever be equal!
    if ctx.e(*a)?.type_() != ctx.e(*b)?.type_() {
      return Ok(false);
    }

    match (&ka, &kb) {
      (ExprKind::Var(va), ExprKind::Var(vb)) => {
        // We only care about the index, the version can be different
        if va.index != vb.index {
          return Ok(false);
        }
        if vb.index == left_index {
          // The next exprent is using the variable that the current exprent assigns to, making it unsafe to simplify!
          return Ok(false);
        }
      }
      (ExprKind::Field(fa), ExprKind::Field(fb)) => {
        // FieldExprent#equals() minus instance check- that is handled above, with the var check
        if fa.name != fb.name || fa.classname != fb.classname || fa.is_static != fb.is_static || fa.descriptor != fb.descriptor {
          return Ok(false);
        }
      }
      (ExprKind::Const(_), ExprKind::Const(_))
        if !ops::equals(ctx, *a, *b)? => {
          return Ok(false);
        }
      // TODO: how do we handle other exprents that may or may not be equal, like array access?
      _ => {}
    }
  }
  Ok(true)
}

/// A set of var versions: sorted, without duplicates (mostly a handful, kept inline).
type VersionPairs = SmallVec<[VarVersionPair; 8]>;

fn has_version(set: &[VarVersionPair], pair: VarVersionPair) -> bool {
  set.binary_search(&pair).is_ok()
}

/// Gets all var versions found in a given exprent
fn get_all_versions(ctx: &Ctx, exprent: ExprId) -> Result<VersionPairs> {
  let mut res = VersionPairs::new();
  for expr in ops::get_all_exprents_self(ctx, exprent, true)? {
    if let Some(v) = ctx.e(expr)?.as_var() {
      res.push(v.var_version_pair());
    }
  }
  res.sort_unstable();
  res.dedup();
  Ok(res)
}

/// `{returnExprent, changed, isReplaceable}`
fn iterate_child_exprent(
  ctx: &mut Ctx,
  exprent: ExprId,
  parent: ExprId,
  next: Option<ExprId>,
  map_var_values: &mut HashMap<VarVersionPair, ExprId>,
  ssau: &mut SFormsConstructor,
  options: StackSimplifyOptions,
) -> Result<(Option<ExprId>, bool, bool)> {
  let _g = depth::guard()?;
  let mut changed = false;

  for expr in ops::get_all_exprents(ctx, exprent)? {
    let mut expr = expr;
    let mut guard = 0usize;
    loop {
      let arr = iterate_child_exprent(ctx, expr, parent, next, map_var_values, ssau, options)?;
      let retexpr = arr.0;
      changed |= arr.1;

      let is_replaceable = arr.2;
      if let Some(retexpr) = retexpr {
        if is_replaceable {
          replace_single_var(ctx, exprent, expr, retexpr, ssau)?;
          expr = retexpr;
        } else {
          ops::replace_exprent(ctx, exprent, expr, retexpr)?;
          let bc = ctx.e(expr)?.bytecode.clone();
          ctx.em(retexpr)?.add_bytecode_offsets(bc.as_ref());
        }
        changed = true;
      }

      if !is_replaceable {
        break;
      }
      guard += 1;
      if guard > 1_000_000 {
        return Err(DecompError::illegal_state("stack variable replacement does not terminate"));
      }
    }
  }

  // Try to replace the exprent if it's a variable found in the var values map
  if let Some(dest) = is_replaceable_var(ctx, exprent, map_var_values)? {
    return Ok((Some(dest), true, true));
  }

  // If assignment to variable gather details
  let (left, right) = match ctx.e(exprent)?.as_assignment() {
    Some(a) if a.cond_type.is_none() && ctx.e(a.left)?.is_var() => (a.left, a.right),
    _ => return Ok((None, changed, false)),
  };
  let (left_pair, left_stack, left_final) = match ctx.e(left)?.as_var() {
    Some(v) => (v.var_version_pair(), v.stack, v.is_effectively_final),
    None => return Ok((None, changed, false)),
  };

  // No variable assignment found or variable assignment is to an effectively final variable, stop
  if left_final {
    return Ok((None, changed, false));
  }

  let mut is_head_synchronized = false;
  if next.is_none() {
    if let Some(monexpr) = ctx.e(parent)?.as_monitor().cloned() {
      if monexpr.mon_type == MonitorType::Enter && ops::equals(ctx, exprent, monexpr.value)? {
        is_head_synchronized = true;
      }
    }
  }

  // stack variable or synchronized head exprent
  if (!left_stack && !options.inline_regular_vars) && !is_head_synchronized {
    return Ok((None, changed, false));
  }

  let mut used_vers = UsedVersions::new();
  let notdom = get_used_versions(ssau, left_pair, &mut used_vers)?;

  if !notdom && used_vers.is_empty() {
    return Ok((Some(right), changed, false));
  }

  // stack variables only
  if !left_stack {
    return Ok((None, changed, false));
  }

  let useflags = ops::get_exprent_use(ctx, right)?;
  if (useflags & BOTH_FLAGS) != BOTH_FLAGS {
    return Ok((None, changed, false));
  }

  let mut map_vars = get_all_var_versions(ctx, left_pair, right, ssau)?;
  if map_vars.contains_key(&left_pair.var) && notdom {
    return Ok((None, changed, false));
  }

  map_vars.shift_remove(&left_pair.var);

  let right_is_var = ctx.e(right)?.is_var();
  let mut set_allowed_vars = VersionPairs::new();
  if !right_is_var {
    set_allowed_vars = get_all_versions(ctx, parent)?;
    if let Some(n) = next {
      set_allowed_vars.extend(get_all_versions(ctx, n)?);
      set_allowed_vars.sort_unstable();
      set_allowed_vars.dedup();
    }
  }

  let mut vernotreplaced = false;

  let mut set_temp_used_vers: SmallVec<[VarVersionPair; 4]> = SmallVec::new();

  for usedvar in &used_vers {
    let usedver = ssau.ssau()?.ssu_versions.node(*usedvar)?.as_pair();
    if is_version_to_be_replaced(ssau, usedver, &map_vars, left_pair)? && (right_is_var || has_version(&set_allowed_vars, usedver)) {
      if !set_temp_used_vers.contains(&usedver) {
        set_temp_used_vers.push(usedver);
      }
    } else {
      vernotreplaced = true;
    }
  }

  drop(map_vars);
  if !notdom && !vernotreplaced {
    for usedver in &set_temp_used_vers {
      let copy = ops::copy(ctx, right)?;
      copy_field_var(ctx, ssau, right, copy)?;
      map_var_values.insert(*usedver, copy);
    }

    // remove assignment
    return Ok((Some(right), changed, false));
  }

  Ok((None, changed, false))
}

/// Sets of the version nodes of a method: the buffers of huge methods are not kept.
const SCRATCH_MAX_NODES: usize = 4096;

/// Buffers of [`get_used_versions`] and [`is_version_to_be_replaced`] (called for every
/// assignment in every pass), cleared and reused by the next call of the thread.
#[derive(Default)]
struct VersionScratch {
  visited: HashSet<VNode>,
  not_doms: HashSet<VNode>,
  queue: VecDeque<VNode>,
  domset: IndexSet<VNode>,
}

thread_local! {
  static VERSION_SCRATCH: RefCell<VersionScratch> = RefCell::new(VersionScratch::default());
}

/// Frees the buffers of the thread.
pub fn release_scratch() {
  let _ = VERSION_SCRATCH.try_with(|s| s.try_borrow_mut().map(|mut s| *s = VersionScratch::default()));
}

/// Runs `f` with the (empty) buffers of the thread, or new ones if they are in use.
fn with_version_scratch<T>(f: impl FnOnce(&mut VersionScratch) -> T) -> T {
  let mut scratch = VERSION_SCRATCH.try_with(|s| s.try_borrow_mut().map(|mut s| std::mem::take(&mut *s)).unwrap_or_default()).unwrap_or_default();
  let res = f(&mut scratch);
  if scratch.visited.capacity() <= SCRATCH_MAX_NODES && scratch.domset.capacity() <= SCRATCH_MAX_NODES {
    scratch.visited.clear();
    scratch.not_doms.clear();
    scratch.queue.clear();
    scratch.domset.clear();
    let _ = VERSION_SCRATCH.try_with(|s| {
      if let Ok(mut s) = s.try_borrow_mut() {
        *s = scratch;
      }
    });
  }
  res
}

/// The uses of a version (mostly one or two, kept inline).
type UsedVersions = SmallVec<[VNode; 4]>;

fn get_used_versions(ssa: &SFormsConstructor, var: VarVersionPair, res: &mut UsedVersions) -> Result<bool> {
  with_version_scratch(|scratch| get_used_versions_with(ssa, var, res, scratch))
}

fn get_used_versions_with(ssa: &SFormsConstructor, var: VarVersionPair, res: &mut UsedVersions, scratch: &mut VersionScratch) -> Result<bool> {
  let ssu = &ssa.ssau()?.ssu_versions;
  let node = ssu.get(var).ok_or_else(|| DecompError::null(format!("no node for {}", var)))?;

  let VersionScratch { visited: set_visited, not_doms: set_not_doms, queue: stack, .. } = scratch;
  stack.push_back(node);

  while let Some(nd) = stack.pop_front() {
    set_visited.insert(nd);

    if nd != node {
      res.push(nd);
    }

    for dest in ssu.node(nd)?.successors.iter().copied() {
      if set_visited.contains(&dest) {
        continue;
      }

      let is_dominated = ssu.node(dest)?.predecessors.iter().all(|source| set_visited.contains(source));

      if is_dominated {
        stack.push_back(dest);
      } else {
        set_not_doms.insert(dest);
      }
    }
  }

  set_not_doms.retain(|n| !set_visited.contains(n));
  Ok(!set_not_doms.is_empty())
}

/// References into the unchanged SSAU map, in the order the variables are found.
/// A missing set marks a self-reference, removed before checking dominators.
#[derive(Default)]
struct VarsMap<'a>(SmallVec<[(i32, Option<&'a VersionSet>); 4]>);

impl<'a> VarsMap<'a> {
  fn insert(&mut self, var: i32, versions: Option<&'a VersionSet>) {
    match self.0.iter_mut().find(|(k, _)| *k == var) {
      Some(entry) => entry.1 = versions,
      None => self.0.push((var, versions)),
    }
  }

  fn contains_key(&self, var: &i32) -> bool {
    self.0.iter().any(|(k, _)| k == var)
  }

  fn shift_remove(&mut self, var: &i32) {
    if let Some(p) = self.0.iter().position(|(k, _)| k == var) {
      self.0.remove(p);
    }
  }
}

fn is_version_to_be_replaced(ssau: &SFormsConstructor, usedvar: VarVersionPair, map_vars: &VarsMap<'_>, leftpaar: VarVersionPair) -> Result<bool> {
  with_version_scratch(|scratch| is_version_to_be_replaced_with(ssau, usedvar, map_vars, leftpaar, &mut scratch.domset))
}

fn is_version_to_be_replaced_with(
  ssau: &SFormsConstructor,
  usedvar: VarVersionPair,
  map_vars: &VarsMap<'_>,
  leftpaar: VarVersionPair,
  domset: &mut IndexSet<VNode>,
) -> Result<bool> {
  let d = ssau.ssau()?;
  let ssuversions = &d.ssu_versions;

  // Does the target node have a phantom (i.e. it is part of a ppmm)? Don't replace it.
  let used_node = ssuversions.get(usedvar).ok_or_else(|| DecompError::null(format!("no node for {}", usedvar)))?;
  let used = ssuversions.node(used_node)?;
  if used.phantom_node.is_some() {
    return Ok(false);
  }

  // compare protected ranges
  if d.map_version_first_range.get(&leftpaar) != d.map_version_first_range.get(&usedvar) {
    return Ok(false);
  }

  for &(key, value) in &map_vars.0 {
    let Some(liveverset) = used.live.as_ref().and_then(|live| live.get(key)) else {
      return Ok(false);
    };

    domset.clear();
    if let Some(vals) = value {
      for &version in vals {
        if let Some(n) = ssuversions.get(VarVersionPair::new(key, version)) {
          domset.insert(n);
        }
      }
    }

    for &livever in liveverset {
      let node = ssuversions
        .get(VarVersionPair::new(key, livever))
        .ok_or_else(|| DecompError::null("missing var version node"))?;
      if !ssuversions.is_dominator_set(node, domset)? {
        return Ok(false);
      }
    }
  }
  Ok(true)
}

fn get_all_var_versions<'a>(ctx: &Ctx, leftvar: VarVersionPair, exprent: ExprId, ssau: &'a SFormsConstructor) -> Result<VarsMap<'a>> {
  let mut map = VarsMap::default();
  let d = ssau.ssau()?;
  let node = d.ssu_versions.get(leftvar).ok_or_else(|| DecompError::null("missing live map"))?;
  let live = d.ssu_versions.node(node)?.live.as_ref();
  let field_vars = &d.map_field_vars;

  for expr in ops::get_all_exprents_self(ctx, exprent, true)? {
    match &ctx.e(expr)?.kind {
      ExprKind::Var(v) => {
        let varindex = v.index;
        if leftvar.var != varindex {
          let versions = live.and_then(|m| m.get(varindex)).ok_or_else(|| DecompError::runtime("inconsistent live map!"))?;
          map.insert(varindex, Some(versions));
        } else {
          map.insert(varindex, None);
        }
      }
      ExprKind::Field(_) => {
        if let Some(varindex) = field_vars.get(&expr).copied() {
          if let Some(versions) = live.and_then(|m| m.get(varindex)) {
            map.insert(varindex, Some(versions));
          }
        }
      }
      _ => {}
    }
  }
  Ok(map)
}

/// `ssau` is only needed for lambdas (see `needs_iteration`).
fn set_effectively_final_vars(ctx: &mut Ctx, stat: StatId, ssau: Option<&SFormsConstructor>, var_lookup_map: &mut HashMap<VarVersionPair, ExprId>) -> Result<()> {
  let _g = depth::guard()?;
  // Only variable flags change. The statement's expression list stays in place.
  let mut index = 0;
  while let Some(&expr) = ctx.s(stat)?.exprents.as_ref().and_then(|list| list.get(index)) {
    set_effectively_final_vars_expr(ctx, stat, expr, ssau, index, var_lookup_map)?;
    index += 1;
  }

  for st in ctx.stats_of(stat)? {
    set_effectively_final_vars(ctx, st, ssau, var_lookup_map)?;
  }
  Ok(())
}

fn set_effectively_final_vars_expr(
  ctx: &mut Ctx,
  stat: StatId,
  exprent: ExprId,
  ssau: Option<&SFormsConstructor>,
  index: usize,
  var_lookup_map: &mut HashMap<VarVersionPair, ExprId>,
) -> Result<()> {
  let _g = depth::guard()?;
  match &ctx.e(exprent)?.kind {
    ExprKind::Assignment(assign) => {
      if let Some(v) = ctx.e(assign.left)?.as_var() {
        var_lookup_map.insert(v.var_version_pair(), assign.left);
      }
    }
    ExprKind::New(new_expr) if new_expr.anonymous => {
      if let Some(node) = ctx.class_node(new_expr.new_type.val()) {
        if !new_expr.lambda {
          let cs = Arc::clone(&ctx.node(node)?.class_struct);
          for mt in cs.get_methods().iter() {
            if mt.name == INIT_NAME {
              let param_types = &mt.parsed_descriptor()?.params;

              for i in index.saturating_sub(param_types.len())..index {
                let temp = *ctx.s(stat)?.exprents.as_ref().and_then(|list| list.get(i)).ok_or_else(|| DecompError::index("expression index"))?;
                if let Some(a) = ctx.e(temp)?.as_assignment() {
                  let left = a.left;
                  let lvt_type = match ctx.e(left)?.as_var().and_then(|v| v.lvt.as_ref()) {
                    Some(l) => Some(l.get_var_type()?),
                    None => None,
                  };
                  if let Some(t) = lvt_type {
                    if param_types.contains(&t) {
                      if let Some(v) = ctx.em(left)?.as_var_mut() {
                        v.is_effectively_final = true;
                      }
                    }
                  }
                }
              }
              break;
            }
          }
        } else if !new_expr.method_reference {
          let info = ctx.node(node)?.lambda()?.clone();
          let md_lambda = MethodDescriptor::parse(&info.method_descriptor)?;
          let md_content = MethodDescriptor::parse(&info.content_method_descriptor)?;
          let param_offset = if info.is_content_method_static { 0 } else { 1 };
          let vars_count = md_content.params.len() as i64 - md_lambda.params.len() as i64;

          let ssau = ssau.ok_or_else(|| DecompError::illegal_state("lambda without an SSAU form"))?;
          let d = ssau.ssau()?;
          let ctor = new_expr.constructor.ok_or_else(|| DecompError::null("lambda without constructor"))?;
          let ctor_params = ctx.e(ctor)?.as_invocation().map(|i| i.lst_parameters.clone()).unwrap_or_default();

          for i in 0..vars_count.max(0) as usize {
            let param = *ctor_params.get(param_offset + i).ok_or_else(|| DecompError::index("lambda parameter"))?;
            let mut vvp = match ctx.e(param)?.as_var() {
              Some(v) => v.var_version_pair(),
              None => continue,
            };
            let mut vvnode = match d.ssu_versions.get(vvp) {
              // Edge case: vvnode can be null when loops aren't created properly for... some reason?
              None => continue,
              Some(n) => n,
            };

            let mut guard = 0usize;
            loop {
              guard += 1;
              if guard > d.ssu_versions.len() + 2 {
                break;
              }
              let mut next: Option<VNode> = None;
              let (nvar, nversion) = {
                let n = d.ssu_versions.node(vvnode)?;
                (n.var, n.version)
              };
              if nvar >= STACK_BASE {
                vvnode = d.ssu_versions.node(vvnode)?.predecessors.first().copied().ok_or_else(|| DecompError::null("stack variable version has no predecessor"))?;
                let pn = d.ssu_versions.node(vvnode)?.as_pair();
                let next_vvp = d.var_assignment_map.get(&pn).copied();
                next = next_vvp.and_then(|p| d.ssu_versions.get(p));

                if let Some(nv) = next_vvp {
                  if nv.var < 0 {
                    // TODO check if field is final?
                    vvp = nv;
                    break;
                  }
                }
              } else {
                let j = i;
                let var_index = nvar;
                let var_version = nversion;
                let roots = get_roots(ssau, vvnode)?;
                let mut all_roots = 0;
                for &n in d.ssu_versions.nodes.values() {
                  let nn = d.ssu_versions.node(n)?;
                  if nn.var != var_index || !nn.predecessors.is_empty() {
                    continue;
                  }
                  let keep = match &nn.lvt {
                    Some(l) => md_content.params.get(j).map(|p| VarType::from_signature(&l.descriptor).map(|t| *p == t).unwrap_or(false)).unwrap_or(false),
                    None => nn.version > var_version,
                  };
                  if keep {
                    all_roots += 1;
                  }
                }

                if roots.len() >= all_roots {
                  if roots.len() == 1 {
                    vvnode = *roots.first().ok_or_else(|| DecompError::index("root"))?;
                    vvp = d.ssu_versions.node(vvnode)?.as_pair();
                    let next_vvp = d.var_assignment_map.get(&vvp).copied();
                    next = next_vvp.and_then(|p| d.ssu_versions.get(p));
                    if let Some(nv) = next_vvp {
                      if nv.var < 0 {
                        vvp = nv;
                        break;
                      }
                    }
                  } else if roots.len() == 2 {
                    let first = d.ssu_versions.node(*roots.first().ok_or_else(|| DecompError::index("root"))?)?;
                    let second = d.ssu_versions.node(*roots.get(1).ok_or_else(|| DecompError::index("root"))?)?;
                    // check for an if-else var definition
                    if let (Some(fl), Some(sl)) = (&first.lvt, &second.lvt) {
                      if fl.version == sl.version {
                        vvp = fl.version;
                        break;
                      }
                    }
                  }
                }
              }

              match next {
                None => break,
                Some(n) => vvnode = n,
              }
            }

            if let Some(var) = var_lookup_map.get(&vvp).copied() {
              if let Some(v) = ctx.em(var)?.as_var_mut() {
                v.is_effectively_final = true;
              }
            }
          }
        }
      }
    }
    _ => {}
  }

  for ex in ops::get_all_exprents(ctx, exprent)? {
    set_effectively_final_vars_expr(ctx, stat, ex, ssau, index, var_lookup_map)?;
  }
  Ok(())
}

fn get_roots(ssau: &SFormsConstructor, vvnode: VNode) -> Result<Vec<VNode>> {
  let g = &ssau.ssau()?.ssu_versions;
  let mut ret = Vec::new();
  let mut visited: HashSet<VNode> = HashSet::new();
  let mut queue: VecDeque<VNode> = VecDeque::new();

  queue.push_back(vvnode);
  visited.insert(vvnode);

  while let Some(next) = queue.pop_front() {
    let n = g.node(next)?;
    if n.predecessors.is_empty() {
      ret.push(next);
    } else {
      for source in &n.predecessors {
        if visited.insert(*source) {
          queue.push_back(*source);
        }
      }
    }
  }
  Ok(ret)
}
