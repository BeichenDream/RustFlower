//! Port of `SwitchExpressionHelper`: creation of switch expressions.

use crate::util::{IndexMap, IndexSet};

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, ExprId, StatId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{var, ExitType, STACK_BASE};
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK, TYPE_CONTINUE, TYPE_REGULAR};
use crate::modules::decompiler::stats::StatementType;
use crate::modules::decompiler::try_with_resources_processor::{find_edges_leaving, find_edges_leaving_ext};
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::util::depth;

/// `processSwitchExpressions(root)`
pub fn process_switch_expressions(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  let ret = process_switch_expressions_rec(ctx, root)?;
  if ret {
    sequence_helper::condense_sequences(ctx, root)?;
  }
  Ok(ret)
}

fn process_switch_expressions_rec(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut ret = false;
  for st in ctx.stats_of(stat)? {
    ret |= process_switch_expressions_rec(ctx, st)?;
  }

  if ctx.s(stat)?.type_ == StatementType::Switch {
    ret |= process_statement(ctx, stat)?;
  }
  Ok(ret)
}

fn process_statement(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  if ctx.s(stat)?.phantom {
    return Ok(false);
  }

  // At this stage, there are no variable definitions
  // So we need to figure out which variable, if any, this switch statement is an expression of and make it generate.
  let sw = ctx.s(stat)?.as_switch().cloned().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))?;
  let head = sw.head.ok_or_else(|| DecompError::null("switch statement without head"))?;
  let condition = ctx.e(head)?.as_switch_head().map(|h| h.value).ok_or_else(|| DecompError::class_cast("not a SwitchHeadExprent"))?;
  if let Some(invoc) = ctx.e(condition)?.as_invocation() {
    if invoc.name == "hashCode" && invoc.classname == "java/lang/String" {
      // We don't want to make switch expressions yet as switch processing hasn't happened
      return Ok(false);
    }
  }

  // analyze all case statements with breaks to find the var we want. if it's found in all statements with breaks, and no other var is also found, we can make switch expressions
  let (next, break_jumps) = match find_next_data(ctx, stat)? {
    Some(d) => d,
    None => return Ok(false),
  };

  let mut check: IndexSet<StatId> = IndexSet::default();
  check.extend(break_jumps.iter().copied());
  check.extend(sw.case_statements.iter().copied());

  for st in &check {
    if !ctx.has_basic_succ_edge(*st)? {
      continue;
    }

    let breaks = ctx.get_successor_edges(*st, TYPE_BREAK)?;
    let first_break = match breaks.first() {
      Some(b) => *b,
      // TODO: handle switch expression with fallthrough!
      None => return Ok(false),
    };

    // If the closure isn't our statement and we're not returning, break
    let (closure, dest) = {
      let e = ctx.edge(first_break)?;
      (e.closure, e.destination)
    };
    let contains_closure = match closure {
      Some(c) => ctx.contains_statement(stat, c)?,
      None => false,
    };
    if !contains_closure && ctx.s(dest)?.type_ != StatementType::DummyExit {
      return Ok(false);
    }
  }

  let case_statements = sw.case_statements.clone();
  for (i, st) in case_statements.iter().enumerate() {
    // Find all edges leaving the switch statements
    let mut temp: IndexSet<EdgeId> = IndexSet::default();
    find_edges_leaving_ext(ctx, *st, stat, &mut temp, true)?;

    let mut saw_break = false;
    for edge in &temp {
      let e = ctx.edge(*edge)?;
      // Filter breaks
      if e.type_ == TYPE_BREAK {
        // Breaks must go to the next statement, unless it goes to the exit (i.e. throws)
        if e.destination != next && ctx.s(e.destination)?.type_ != StatementType::DummyExit {
          return Ok(false);
        }

        // Edges must be explicit, unless it's the last case statement, which can contain an implicit break
        if !e.explicit && i != case_statements.len() - 1 {
          return Ok(false);
        }

        // Record that we saw a break
        saw_break = true;
      }
    }

    // We need at least one break, otherwise there is fallthrough- can't create switch expressions here
    if !saw_break {
      return Ok(false);
    }
  }

  // Must have found a return if it's null
  let assignments = match map_assignments(ctx, &break_jumps)? {
    Some(a) => a,
    None => return Ok(false),
  };

  // Need default always!
  let found_default = match sw.default_edge {
    Some(d) => sw.case_edges.iter().flatten().any(|e| *e == d),
    None => false,
  };
  if !found_default {
    return Ok(false);
  }

  // No var found
  let relevant_var = match find_relevant_var(ctx, &assignments)? {
    Some(v) => v,
    None => return Ok(false),
  };

  for case_stat in &sw.case_statements {
    let mut edges: IndexSet<EdgeId> = IndexSet::default();
    find_edges_leaving(ctx, *case_stat, *case_stat, &mut edges)?;

    for edge in &edges {
      // There's a continue- can't be a switch expression
      if ctx.edge(*edge)?.type_ == TYPE_CONTINUE {
        return Ok(false);
      }
    }
  }

  let sucs = ctx.get_successor_edges(stat, TYPE_REGULAR)?;

  // TODO: should we be using getbasichead?
  let first_suc = match sucs.first() {
    Some(s) => *s,
    None => return Ok(false),
  };

  let mut suc = ctx.edge(first_suc)?.destination;
  if ctx.s(suc)?.type_ != StatementType::BasicBlock {
    // make basic block if it isn't found
    let old_suc = suc;

    suc = ctx.create_basic_block()?;
    let seq = ctx.new_sequence(&[stat, suc])?;

    let sp = ctx.s(stat)?.parent;
    ctx.sm(seq)?.parent = sp;

    ctx.replace_with(stat, seq)?;

    ctx.set_all_parent(seq)?;

    for edge in ctx.get_all_predecessor_edges(old_suc)? {
      let (source, t) = {
        let e = ctx.edge(edge)?;
        (e.source, e.type_)
      };
      if ctx.contains_statement(stat, source)? {
        ctx.remove_successor(source, edge)?;
        ctx.add_new_successor(source, StatEdge::with_closure(t, source, suc, Some(stat)))?;
      }
    }

    // Re-add control flow from switch to basic block successor
    // TODO: this is required for validation, but causes certain switches to have an unreferenced label

    // Control flow from new basic block to the next one
    ctx.add_new_successor(suc, StatEdge::with_closure(TYPE_REGULAR, suc, old_suc, Some(seq)))?;
  }

  ctx.sm(stat)?.phantom = true;

  let rv_pair = ctx.e(relevant_var)?.as_var().map(|v| v.var_version_pair()).ok_or_else(|| DecompError::class_cast("not a var"))?;
  for st in ctx.s(stat)?.as_switch().map(|d| d.case_statements.clone()).unwrap_or_default() {
    let mut replacements: Vec<(ExprId, ExprId)> = Vec::new();

    find_replacements(ctx, st, rv_pair, &mut replacements)?;

    // Replace exprents that we found
    if !replacements.is_empty() {
      // Replace the assignments with yields, this allows 2 things:
      // 1) Not having to replace the assignments later on
      // 2) Preventing the variable assignment tracker from putting variable definitions too early because the assignments are no longer in the phantom statement
      replace(ctx, st, &replacements)?;
    }
  }

  let (index, processor) = {
    let v = ctx.e(relevant_var)?.as_var().ok_or_else(|| DecompError::class_cast("not a var"))?;
    (v.index, v.processor)
  };
  let var_type = var::get_var_type(ctx, relevant_var)?;
  let v_expr = cons::new_var(ctx, index, Some(var_type), processor, None);
  // We want to inline
  if let Some(v) = ctx.em(v_expr)?.as_var_mut() {
    v.stack = true;
  }
  let expr_type = get_expr_type(ctx, relevant_var)?;
  let switch_expr = cons::new_switch(ctx, stat, expr_type, false, false);
  let to_add = cons::new_assignment(ctx, v_expr, switch_expr, None, None);

  ctx.sm(suc)?.exprents.as_mut().ok_or_else(|| DecompError::null("basic block without expressions"))?.insert(0, to_add);

  // move exprents from switch head to successor
  let first = ctx.first(stat)?;
  if let Some(first_exprents) = ctx.s(first)?.exprents.clone() {
    let mut i = 0usize;
    let mut keep = Vec::with_capacity(first_exprents.len());
    let mut moved = Vec::new();
    for ex in first_exprents {
      let is_stack_assign = match ctx.e(ex)?.as_assignment() {
        Some(a) => ctx.e(a.left)?.as_var().map(|v| v.stack).unwrap_or(false),
        None => false,
      };
      if is_stack_assign {
        moved.push((i, ex));
        i += 1;
      } else {
        keep.push(ex);
      }
    }
    if !moved.is_empty() {
      ctx.sm(first)?.exprents = Some(keep);
      let list = ctx.sm(suc)?.exprents.as_mut().ok_or_else(|| DecompError::null("basic block without expressions"))?;
      for (pos, ex) in moved {
        list.insert(pos, ex);
      }
    }
  }
  Ok(true)
}

fn find_replacements(ctx: &mut Ctx, stat: StatId, var: VarVersionPair, replacements: &mut Vec<(ExprId, ExprId)>) -> Result<()> {
  let _g = depth::guard()?;
  if let Some(exprs) = ctx.s(stat)?.exprents.clone() {
    for e in exprs {
      // Check for "var10000 = <value>" within the exprents
      let (left, right) = match ctx.e(e)?.as_assignment() {
        Some(a) => (a.left, a.right),
        None => continue,
      };
      if ctx.e(left)?.as_var().map(|v| v.index == var.var).unwrap_or(false) {
        // Make yield with the right side of the assignment
        let t = get_expr_type(ctx, e)?;
        let y = cons::new_yield(ctx, right, t);
        match replacements.iter_mut().find(|(k, _)| *k == e) {
          Some(slot) => slot.1 = y,
          None => replacements.push((e, y)),
        }
      }
    }
  }

  for st in ctx.stats_of(stat)? {
    find_replacements(ctx, st, var, replacements)?;
  }
  Ok(())
}

fn replace(ctx: &mut Ctx, stat: StatId, replacements: &[(ExprId, ExprId)]) -> Result<()> {
  let _g = depth::guard()?;
  for (k, v) in replacements {
    ctx.replace_stat_exprent(stat, *k, *v)?;
  }

  for st in ctx.stats_of(stat)? {
    replace(ctx, st, replacements)?;
  }
  Ok(())
}

/// Find data for switch expression creation, `<next statement, {break sources}>`
fn find_next_data(ctx: &Ctx, stat: StatId) -> Result<Option<(StatId, Vec<StatId>)>> {
  let mut edges = ctx.get_successor_edges(stat, TYPE_REGULAR)?;
  let mut check = ctx.s(stat)?.parent;
  let mut guard = 0usize;
  while edges.is_empty() {
    let c = check.ok_or_else(|| DecompError::null("statement without parent"))?;
    edges = ctx.get_successor_edges(c, TYPE_REGULAR)?;
    check = ctx.s(c)?.parent;

    if check.is_none() {
      return Ok(None);
    }
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }

  let edge = *edges.first().ok_or_else(|| DecompError::index("edge"))?;
  let next = ctx.edge(edge)?.destination;

  let mut breaks = ctx.get_predecessor_edges(next, TYPE_BREAK)?;

  // Add returns
  let top = ctx.get_top_parent(stat)?;
  let dummy_exit = ctx.s(top)?.as_root().map(|r| r.dummy_exit).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;
  breaks.extend(ctx.get_predecessor_edges(dummy_exit, TYPE_BREAK)?);

  // Remove breaks that didn't come from our switch statement nodes; return all sources
  let mut sources = Vec::with_capacity(breaks.len());
  for e in breaks {
    let source = ctx.edge(e)?.source;
    if ctx.contains_statement(stat, source)? {
      sources.push(source);
    }
  }
  Ok(Some((next, sources)))
}

/// Find relevant assignments within blocks. The list is `None` if there is a throw.
fn map_assignments(ctx: &Ctx, break_jumps: &[StatId]) -> Result<Option<IndexMap<StatId, Option<Vec<VarVersionPair>>>>> {
  let mut map: IndexMap<StatId, Option<Vec<VarVersionPair>>> = IndexMap::default();

  for break_jump in break_jumps {
    let exprents = match &ctx.s(*break_jump)?.exprents {
      Some(e) if !e.is_empty() => e.clone(),
      _ => continue,
    };

    let last = *exprents.last().ok_or_else(|| DecompError::index("expression"))?;
    if let Some(exit) = ctx.e(last)?.as_exit() {
      // Last exprent throws instead of storing a value
      if exit.exit_type == ExitType::Throw {
        map.insert(*break_jump, None);
        continue;
      }
      return Ok(None);
    }

    let mut list = Vec::new();
    // Iterate in reverse, as we want the last assignment to be the one that we set the switch expression to
    for exprent in exprents.iter().rev() {
      if let Some(assign) = ctx.e(*exprent)?.as_assignment() {
        if let Some(v) = ctx.e(assign.left)?.as_var() {
          list.push(v.var_version_pair());

          // Found a stack variable at the end? This is probably our candidate, return it.
          if v.index >= STACK_BASE {
            break;
          }
          continue;
        }
      }
      break;
    }

    map.insert(*break_jump, Some(list));
  }
  Ok(Some(map))
}

/// `None` if none found
fn find_relevant_var(ctx: &Ctx, assignments: &IndexMap<StatId, Option<Vec<VarVersionPair>>>) -> Result<Option<ExprId>> {
  let mut consistently_more_than_1 = true;

  // Find any blocks with no assignments at all
  for value in assignments.values().flatten() {
    if value.is_empty() {
      return Ok(None);
    }
    if value.len() == 1 {
      consistently_more_than_1 = false;
    }
  }

  if consistently_more_than_1 {
    return Ok(None);
  }

  // Only made up of exceptions- quite funny but we should probably make a switch expression here?
  let (first_key, first_not_null) = match assignments.iter().find_map(|(k, v)| v.as_ref().map(|v| (*k, v))) {
    Some(x) => x,
    None => return Ok(None),
  };

  let check = *first_not_null.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;

  for value in assignments.values().flatten() {
    if value.first() != Some(&check) {
      return Ok(None);
    }
  }

  let exprents = ctx.s(first_key)?.exprents.as_ref().ok_or_else(|| DecompError::null("statement without expressions"))?;
  let exprent = *exprents.last().ok_or_else(|| DecompError::index("expression"))?;
  let left = ctx.e(exprent)?.as_assignment().map(|a| a.left).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
  if !ctx.e(left)?.is_var() {
    return Err(DecompError::class_cast("not a VarExprent"));
  }
  Ok(Some(left))
}

/// `hasSwitchExpressions(root)`
pub fn has_switch_expressions(ctx: &Ctx, root: StatId) -> Result<bool> {
  let mt = ctx.s(root)?.as_root().map(|r| r.mt.clone()).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;
  Ok(mt.bytecode_version.has_switch_expressions() && decompiler_context::get_option(prefs::SWITCH_EXPRESSIONS))
}
