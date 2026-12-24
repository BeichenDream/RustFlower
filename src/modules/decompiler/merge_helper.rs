//! Port of `MergeHelper`: loop enhancement (while / do-while / for / for-each loops).

use std::collections::VecDeque;
use foldhash::{HashSet, HashSetExt};

use crate::util::IndexSet;

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, ExprId, StatId};
use crate::modules::decompiler::exps::{helpers, if_, ops, var, ExprKind, FunctionType};
use crate::modules::decompiler::flow::direct_graph::DirectEdgeType;
use crate::modules::decompiler::flow::flatten_statements_helper::FlattenStatementsHelper;
use crate::modules::decompiler::if_helper::head_exprent;
use crate::modules::decompiler::label_helper;
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::sforms::sforms_constructor::get_first_protected_range;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK, TYPE_CONTINUE, TYPE_REGULAR};
use crate::modules::decompiler::stats::{DoType, EdgeDirection, StatKind, StatementType, IFTYPE_IF, STATEDGE_DIRECT_ALL};
use crate::modules::decompiler::try_with_resources_processor;
use crate::modules::decompiler::vars::check_types::check_expr_type_bounds;
use crate::util::depth;

fn do_type(ctx: &Ctx, stat: StatId) -> Result<DoType> {
  ctx.s(stat)?.as_do().map(|d| d.looptype).ok_or_else(|| DecompError::class_cast("not a DoStatement"))
}

fn set_do_type(ctx: &mut Ctx, stat: StatId, t: DoType) -> Result<()> {
  if let Some(d) = ctx.sm(stat)?.as_do_mut() {
    d.looptype = t;
  }
  Ok(())
}

fn exprs_of(ctx: &Ctx, stat: StatId) -> Result<&Vec<ExprId>> {
  ctx.s(stat)?.exprents.as_ref().ok_or_else(|| DecompError::null("statement without expressions"))
}

/// `enhanceLoops(root)`
pub fn enhance_loops(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  let mut res = false;
  let mut guard = 0usize;
  while enhance_loops_rec(ctx, root)? {
    res = true;
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("loop enhancement does not terminate"));
    }
  }
  if res {
    sequence_helper::condense_sequences(ctx, root)?;
  }
  Ok(res)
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
      if match_while(ctx, stat)? && !match_for_each(ctx, stat)? {
        match_for(ctx, stat)?;
      }
    }
    DoType::While
      if !match_for_each(ctx, stat)? => {
        match_for(ctx, stat)?;
      }
    _ => {}
  }
  Ok(do_type(ctx, stat)? != oldloop)
}

/// Copies the head condition of an if statement, adding bytecode offsets.
fn head_condition_copy(ctx: &mut Ctx, ifstat: StatId, loop_stat: StatId, negate: bool) -> Result<ExprId> {
  let head = head_exprent(ctx, ifstat)?;
  let ifexpr = ops::copy(ctx, head)?;
  if negate {
    if_::negate_if(ctx, ifexpr)?;
  }
  let cond = if_::condition(ctx, ifexpr)?;
  if let Some(old) = ctx.s(loop_stat)?.as_do().and_then(|d| d.condition) {
    let bc = ctx.e(old)?.bytecode.clone();
    ctx.em(cond)?.add_bytecode_offsets(bc.as_ref());
  }
  let bc = ctx.e(head)?.bytecode.clone();
  ctx.em(cond)?.add_bytecode_offsets(bc.as_ref());
  Ok(cond)
}

fn match_do_while(ctx: &mut Ctx, stat: StatId) -> Result<()> {
  // search for an if condition at the end of the loop
  let mut last = ctx.first(stat)?;
  let mut guard = 0usize;
  while ctx.s(last)?.type_ == StatementType::Sequence {
    last = *ctx.s(last)?.stats.get_last()?;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }

  let lastif = last;
  let d = match ctx.s(lastif)?.as_if() {
    Some(d) if d.iftype == IFTYPE_IF && d.ifstat.is_none() => d.clone(),
    _ => return Ok(()),
  };
  let ifedge = d.ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))?;
  let elseedge = ctx.get_first_successor(lastif)?;

  let (it, idest, iclosure) = {
    let e = ctx.edge(ifedge)?;
    (e.type_, e.destination, e.closure)
  };
  let (et, edest, eclosure) = {
    let e = ctx.edge(elseedge)?;
    (e.type_, e.destination, e.closure)
  };

  let ok = (it == TYPE_BREAK && et == TYPE_CONTINUE && eclosure == Some(stat) && is_direct_path(ctx, stat, idest)?)
    || (it == TYPE_CONTINUE && et == TYPE_BREAK && iclosure == Some(stat) && is_direct_path(ctx, stat, edest)?)
    // Break labeled as continue case
    || (it == TYPE_CONTINUE && et == TYPE_CONTINUE && eclosure == Some(stat) && is_last_in_loop(ctx, stat)? && is_direct_path(ctx, stat, idest)?);
  if !ok {
    return Ok(());
  }

  let mut set = ctx.get_neighbours_set(stat, TYPE_CONTINUE, EdgeDirection::Backward)?;
  set.shift_remove(&last);
  if !set.is_empty() {
    return Ok(());
  }

  set_do_type(ctx, stat, DoType::DoWhile)?;

  let negate = et == TYPE_CONTINUE && eclosure == Some(stat);
  let cond = head_condition_copy(ctx, lastif, stat, negate)?;
  if let Some(dd) = ctx.sm(stat)?.as_do_mut() {
    dd.condition = Some(cond);
  }
  ctx.remove_successor(lastif, elseedge)?;

  let lfirst = ctx.first(lastif)?;
  let lfirst_empty = exprs_of(ctx, lfirst)?.is_empty();
  // remove empty if
  if lfirst_empty {
    // Remove reference to the if statement
    ctx.remove_successor(lfirst, ifedge)?;
    remove_last_empty_statement(ctx, stat, lastif)?;
  } else if ctx.s(stat)?.stats.len() == 1 && it == TYPE_CONTINUE {
    // Only statement in loop is if
    ctx.replace_with(lastif, lfirst)?;
  } else {
    let ex = ctx.s(lfirst)?.exprents.clone();
    ctx.sm(lastif)?.exprents = ex;

    let newedge = ctx.add_new_successor(lastif, StatEdge::new(TYPE_CONTINUE, lastif, stat))?;
    ctx.add_labeled_edge(stat, newedge)?;
  }

  if ctx.get_all_successor_edges(stat)?.is_empty() {
    let edge = if et == TYPE_CONTINUE { ifedge } else { elseedge };

    ctx.edge_mut(edge)?.source = stat;
    if ctx.edge(edge)?.closure == Some(stat) {
      let p = ctx.s(stat)?.parent;
      ctx.edge_mut(edge)?.closure = p;
    }
    ctx.add_successor(stat, edge)?;
  }
  Ok(())
}

fn is_last_in_loop(ctx: &Ctx, stat: StatId) -> Result<bool> {
  let mut stat = stat;
  let mut guard = 0usize;
  loop {
    let parent = match ctx.s(stat)?.parent {
      Some(p) => p,
      None => return Ok(false),
    };
    if ctx.s(parent)?.type_ != StatementType::Sequence {
      return Ok(ctx.s(parent)?.type_ == StatementType::Do);
    }
    let stats = ctx.stats_of(parent)?;
    if stats.iter().position(|s| *s == stat) != Some(stats.len().saturating_sub(1)) {
      return Ok(false);
    }
    stat = parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
}

/// `matchWhile(stat)`
pub fn match_while(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  // search for an if condition at the entrance of the loop
  let mut first = ctx.first(stat)?;
  let mut guard = 0usize;
  while ctx.s(first)?.type_ == StatementType::Sequence {
    first = ctx.first(first)?;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }

  // found an if statement
  let firstif = first;
  let d = match ctx.s(firstif)?.as_if() {
    Some(d) => d.clone(),
    None => return Ok(false),
  };

  let ffirst = ctx.first(firstif)?;
  if !exprs_of(ctx, ffirst)?.is_empty() || d.iftype != IFTYPE_IF {
    return Ok(false);
  }

  if d.ifstat.is_none() {
    let ifedge = d.ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))?;
    let idest = ctx.edge(ifedge)?.destination;

    if is_direct_path(ctx, stat, idest)? || add_continue_or_break(ctx, stat, ifedge)? {
      // exit condition identified
      set_do_type(ctx, stat, DoType::While)?;

      // negate condition (while header)
      let cond = head_condition_copy(ctx, firstif, stat, true)?;
      if let Some(dd) = ctx.sm(stat)?.as_do_mut() {
        dd.condition = Some(cond);
      }

      // remove edges
      ctx.remove_successor(ffirst, ifedge)?;
      let fs = *ctx.get_all_successor_edges(firstif)?.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
      ctx.remove_successor(firstif, fs)?;

      if ctx.get_all_successor_edges(stat)?.is_empty() {
        ctx.edge_mut(ifedge)?.source = stat;
        if ctx.edge(ifedge)?.closure == Some(stat) {
          let p = ctx.s(stat)?.parent;
          ctx.edge_mut(ifedge)?.closure = p;
        }
        ctx.add_successor(stat, ifedge)?;
      }

      // remove empty if statement as it is now part of the loop
      if Some(firstif) == ctx.s(stat)?.first {
        let bstat = ctx.create_basic_block()?;
        ctx.replace_statement(stat, firstif, bstat)?;
        // We destroyed the loop body, but now we need to add a continue edge to make sure the empty body stays correct
        ctx.add_new_successor(bstat, StatEdge::with_closure(TYPE_CONTINUE, bstat, stat, Some(stat)))?;
      } else {
        // precondition: sequence must contain more than one statement!
        let sequence = ctx.s(firstif)?.parent.ok_or_else(|| DecompError::null("if statement without parent"))?;
        let fid = ctx.s(firstif)?.id;
        ctx.sm(sequence)?.stats.remove_with_key(&fid);

        match ctx.s(sequence)?.stats.first().copied() {
          Some(f) => ctx.sm(sequence)?.first = Some(f),
          None => {
            sequence_helper::destroy_and_flatten_statement(ctx, sequence)?;
          }
        }
      }
      return Ok(true);
    }
  }

  let else_edge = ctx.get_first_successor(firstif)?;
  let else_dest = ctx.edge(else_edge)?.destination;
  if is_direct_path(ctx, stat, else_dest)? {
    // exit condition identified
    set_do_type(ctx, stat, DoType::While)?;

    // no need to negate the while condition
    let cond = head_condition_copy(ctx, firstif, stat, false)?;
    if let Some(dd) = ctx.sm(stat)?.as_do_mut() {
      dd.condition = Some(cond);
    }

    // remove edges
    let ifedge = d.ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))?;
    ctx.remove_successor(ffirst, ifedge)?;
    ctx.remove_successor(firstif, else_edge)?;

    if ctx.get_all_successor_edges(stat)?.is_empty() {
      ctx.edge_mut(else_edge)?.source = stat;
      if ctx.edge(else_edge)?.closure == Some(stat) {
        let p = ctx.s(stat)?.parent;
        ctx.edge_mut(else_edge)?.closure = p;
      }
      ctx.add_successor(stat, else_edge)?;
    }

    match d.ifstat {
      None => {
        let bstat = ctx.create_basic_block()?;
        ctx.edge_mut(ifedge)?.source = bstat;
        ctx.add_successor(bstat, ifedge)?;
        // TODO: has the potential of breaking if firstif isn't found due to our changes
        ctx.replace_statement(stat, firstif, bstat)?;
      }
      Some(ifs) => {
        // replace the if statement with its content
        let fparent = ctx.s(first)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
        ctx.replace_statement(fparent, first, ifs)?;

        // lift closures
        for prededge in ctx.get_predecessor_edges(else_dest, TYPE_BREAK)? {
          if let Some(c) = ctx.edge(prededge)?.closure {
            if ctx.contains_statement_strict(stat, c)? {
              ctx.add_labeled_edge(stat, prededge)?;
            }
          }
        }

        label_helper::low_closures(ctx, stat)?;
      }
    }
    return Ok(true);
  }

  Ok(false)
}

/// `isDirectPath(stat, endstat)`: whether there is a direct control flow path.
pub fn is_direct_path(ctx: &Ctx, stat: StatId, endstat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let forward_edges = ctx.get_neighbours_set(stat, STATEDGE_DIRECT_ALL, EdgeDirection::Forward)?;

  if !forward_edges.is_empty() {
    return Ok(forward_edges.contains(&endstat));
  }

  let parent = match ctx.s(stat)?.parent {
    None => return Ok(ctx.s(endstat)?.type_ == StatementType::DummyExit),
    Some(p) => p,
  };

  match &ctx.s(parent)?.kind {
    StatKind::Root(_) => Ok(ctx.s(endstat)?.type_ == StatementType::DummyExit),
    StatKind::Do(_) => Ok(endstat == parent),
    StatKind::Switch(d) => {
      let cases = &d.case_statements;
      for i in 0..cases.len().saturating_sub(1) {
        if cases.get(i) == Some(&stat) {
          let mut next_case = *cases.get(i + 1).ok_or_else(|| DecompError::index("case index"))?;
          if matches!(&ctx.s(next_case)?.exprents, Some(e) if e.is_empty()) {
            let edge = *ctx
              .get_all_successor_edges(next_case)?
              .first()
              .ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
            next_case = ctx.edge(edge)?.destination;
          }
          return Ok(endstat == next_case);
        }
      }
      is_direct_path(ctx, parent, endstat)
    }
    _ => is_direct_path(ctx, parent, endstat),
  }
}

/// `matchFor(stat)`
pub fn match_for(ctx: &mut Ctx, stat: StatId) -> Result<()> {
  let mut pre_data: Option<StatId> = None;

  // get last exprent
  let first = ctx.first(stat)?;
  let last_data = match get_last_direct_data(ctx, first)? {
    Some(ld) if !exprs_of(ctx, ld)?.is_empty() => ld,
    _ => return Ok(()),
  };

  // We cannot gather exprents out of a protected range, if we're not included in it
  if let Some(last_prot) = get_first_protected_range(ctx, last_data)? {
    if ctx.contains_statement(stat, last_prot)? {
      return Ok(());
    }
  }

  let lst_expr = exprs_of(ctx, last_data)?.clone();
  let last_do_exprent = *lst_expr.last().ok_or_else(|| DecompError::index("expression"))?;

  let mut issingle = false;
  if lst_expr.len() == 1 && ctx.get_all_predecessor_edges(last_data)?.len() > 1 {
    // break edges
    issingle = true;
  }

  let haslast = issingle || matches!(ctx.e(last_do_exprent)?.kind, ExprKind::Assignment(_) | ExprKind::Function(_));
  if !haslast {
    return Ok(());
  }

  let mut hasinit = false;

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
    // we're not a basic block, so we can't dive inside for exprents
    if ctx.s(pd)?.type_ != StatementType::BasicBlock {
      pre_data = Some(pd);
      break;
    }

    pre_data = get_last_direct_data(ctx, pd)?;
    if let Some(p) = pre_data {
      if let Some(init) = exprs_of(ctx, p)?.last() {
        if ctx.e(*init)?.as_assignment().is_some() {
          hasinit = true;
        }
      }
    }
    break;
  }

  if hasinit || issingle {
    // FIXME: issingle sufficient?
    let mut set = ctx.get_neighbours_set(stat, TYPE_CONTINUE, EdgeDirection::Backward)?;
    set.shift_remove(&last_data);
    if !set.is_empty() {
      return Ok(());
    }

    // We don't want to make for loops that have an empty body.
    let mut first_stat = ctx.first(stat)?;
    let mut guard = 0usize;
    while ctx.s(first_stat)?.type_ == StatementType::Sequence && ctx.s(first_stat)?.stats.len() == 1 {
      match ctx.s(first_stat)?.first {
        Some(f) => first_stat = f,
        None => break,
      }
      guard += 1;
      if guard > ctx.arena.stats.len() + 1 {
        return Err(DecompError::illegal_state("cyclic statement tree"));
      }
    }

    // Then filter to make sure the loop body is a basic block
    if ctx.s(first_stat)?.type_ == StatementType::BasicBlock && exprs_of(ctx, first_stat)?.len() == 1 {
      // Last filter to make sure the basic block only has the final third assignment.
      return Ok(());
    }

    let last_exp = *exprs_of(ctx, last_data)?.last().ok_or_else(|| DecompError::index("expression"))?;

    // Cannot integrate if the last exprent is a throw or return
    if ctx.e(last_exp)?.as_exit().is_some() {
      return Ok(());
    }

    // Check if any final variable assignments in the loop are used in the line that is being moved to the final part of the for loop
    let mut final_variables = IndexSet::default();
    get_final_variables(ctx, stat, &mut final_variables)?;
    for v in &final_variables {
      if var::is_var_referenced_in_exprent(ctx, *v, last_exp, &[])? {
        return Ok(());
      }
    }

    for e in ops::get_all_exprents_self(ctx, last_exp, true)? {
      if ctx.e(e)?.is_var() && !is_var_used_before(ctx, e, stat)? {
        return Ok(());
      }
    }

    // Check if the init var is contained in the cond var or the inc var, otherwise don't make the loop
    if hasinit {
      let pd = pre_data.ok_or_else(|| DecompError::null("missing init data"))?;
      let init = *exprs_of(ctx, pd)?.last().ok_or_else(|| DecompError::index("expression"))?;
      if let Some(assign) = ctx.e(init)?.as_assignment() {
        if let Some(v) = ctx.e(assign.left)?.as_var() {
          let pair = v.var_version_pair();
          let cond = ctx.s(stat)?.as_do().and_then(|d| d.condition).ok_or_else(|| DecompError::null("loop without condition"))?;
          if !ops::contains_var(ctx, cond, pair)? && !ops::contains_var(ctx, last_exp, pair)? {
            return Ok(());
          }
        }
      }
    }

    set_do_type(ctx, stat, DoType::For)?;
    if hasinit {
      let pd = pre_data.ok_or_else(|| DecompError::null("missing init data"))?;
      let exp = ctx.sm(pd)?.exprents.as_mut().and_then(|l| l.pop()).ok_or_else(|| DecompError::index("expression"))?;
      if let Some(old) = ctx.s(stat)?.as_do().and_then(|d| d.init) {
        let bc = ctx.e(old)?.bytecode.clone();
        ctx.em(exp)?.add_bytecode_offsets(bc.as_ref());
      }
      if let Some(dd) = ctx.sm(stat)?.as_do_mut() {
        dd.init = Some(exp);
      }
    }
    remove_equal_exprent(ctx, last_data, last_exp)?;
    if let Some(old) = ctx.s(stat)?.as_do().and_then(|d| d.inc) {
      let bc = ctx.e(old)?.bytecode.clone();
      ctx.em(last_exp)?.add_bytecode_offsets(bc.as_ref());
    }
    if let Some(dd) = ctx.sm(stat)?.as_do_mut() {
      dd.inc = Some(last_exp);
    }
  }

  clean_empty_statements(ctx, stat, Some(last_data))
}

/// `List.remove(Object)`: removes the first structurally equal expression.
pub fn remove_equal_exprent(ctx: &mut Ctx, stat: StatId, e: ExprId) -> Result<bool> {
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

fn get_final_variables(ctx: &Ctx, stat: StatId, variables: &mut IndexSet<ExprId>) -> Result<()> {
  let _g = depth::guard()?;
  match &ctx.s(stat)?.exprents {
    None => {
      for s in ctx.stats_of(stat)? {
        get_final_variables(ctx, s, variables)?;
      }
      for exp in ctx.get_stat_exprents(stat)? {
        get_final_variables_expr(ctx, exp, variables)?;
      }
    }
    Some(exprs) => {
      for exp in exprs.clone() {
        get_final_variables_expr(ctx, exp, variables)?;
      }
    }
  }
  Ok(())
}

fn get_final_variables_expr(ctx: &Ctx, exp: ExprId, variables: &mut IndexSet<ExprId>) -> Result<()> {
  for e in ops::get_all_exprents_self(ctx, exp, true)? {
    if let Some(a) = ctx.e(e)?.as_assignment() {
      if let Some(v) = ctx.e(a.left)?.as_var() {
        if v.is_effectively_final {
          variables.insert(a.left);
        }
      }
    }
  }
  Ok(())
}

/// `cleanEmptyStatements(dostat, stat)`
pub fn clean_empty_statements(ctx: &mut Ctx, dostat: StatId, stat: Option<StatId>) -> Result<()> {
  let stat = match stat {
    Some(s) if exprs_of(ctx, s)?.is_empty() => s,
    _ => return Ok(()),
  };
  if let Some(first) = ctx.get_all_successor_edges(stat)?.first() {
    ctx.remove_successor(stat, *first)?;
  }

  // Cannot delete try or catch blocks with finally, or synchronized
  if let Some(p) = ctx.s(stat)?.parent {
    if matches!(ctx.s(p)?.type_, StatementType::TryCatch | StatementType::CatchAll | StatementType::Synchronized) {
      return Ok(());
    }
  }

  remove_last_empty_statement(ctx, dostat, stat)
}

/// `removeLastEmptyStatement(dostat, stat)`
pub fn remove_last_empty_statement(ctx: &mut Ctx, dostat: StatId, stat: StatId) -> Result<()> {
  if Some(stat) == ctx.s(dostat)?.first {
    let bstat = ctx.create_basic_block()?;
    ctx.replace_statement(dostat, stat, bstat)?;
    return Ok(());
  }

  for edge in ctx.get_all_predecessor_edges(stat)? {
    let source = ctx.edge(edge)?.source;
    // Change edge type to continue
    ctx.change_edge_type(source, EdgeDirection::Forward, edge, TYPE_CONTINUE)?;
    // Remove edge from old destination
    ctx.remove_predecessor(stat, edge)?;
    // Change destination to enclosing loop
    ctx.change_edge_node(EdgeDirection::Forward, edge, dostat)?;
    // Make sure enclosing loop knows about the new edge
    ctx.add_predecessor(dostat, edge)?;
    // Set that edge as labeled
    ctx.add_labeled_edge(dostat, edge)?;
  }

  // parent is a sequence statement
  let parent = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
  let sid = ctx.s(stat)?.id;
  ctx.sm(parent)?.stats.remove_with_key(&sid);

  // Vineflower note: Parent isn't always a sequence statement! It can be an if statement, need to check for that case!
  if let Some(d) = ctx.sm(parent)?.as_if_mut() {
    // Replace owning stats
    if d.ifstat == Some(stat) {
      d.ifstat = None;
    } else if d.elsestat == Some(stat) {
      d.elsestat = None;
    }
  }
  // TODO: switch statements?
  Ok(())
}

/// `getLastDirectData(stat)`
pub fn get_last_direct_data(ctx: &Ctx, stat: StatId) -> Result<Option<StatId>> {
  let _g = depth::guard()?;
  if ctx.s(stat)?.exprents.is_some() {
    return Ok(Some(stat));
  }
  let stats = ctx.stats_of(stat)?;
  for st in stats.iter().rev() {
    let tmp = get_last_direct_data(ctx, *st)?;
    match tmp {
      None => return Ok(None),
      Some(t) => {
        if !exprs_of(ctx, t)?.is_empty() {
          return Ok(Some(t));
        }
      }
    }
  }
  Ok(None)
}

/// `matchForEach(stat)`
pub fn match_for_each(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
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
      let exprs = exprs_of(ctx, p)?.clone();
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

  let init0_right = ctx.e(init0)?.as_assignment().map(|a| a.right).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
  let init0_left = ctx.e(init0)?.as_assignment().map(|a| a.left).ok_or_else(|| DecompError::class_cast("not an assignment"))?;

  if is_iterator_call(ctx, init0_right)? {
    // Streams mimic Iterable but arnt.. so explicitly disallow their enhancements
    let invc = get_uncast(ctx, init0_right)?;
    if ctx.e(invc)?.as_invocation().map(|i| i.classname.contains("java/util/stream")).unwrap_or(false) {
      return Ok(false);
    }

    let cond = ctx.s(stat)?.as_do().and_then(|d| d.condition).ok_or_else(|| DecompError::null("loop without condition"))?;
    if !is_has_next_call(ctx, drill_nots(ctx, cond)?)? {
      return Ok(false);
    }

    let (ass_left, ass_right) = ctx.e(first_do)?.as_assignment().map(|a| (a.left, a.right)).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
    if (!is_next_call(ctx, ass_right)? && !is_next_unboxing(ctx, ass_right)?) || !ctx.e(ass_left)?.is_var() {
      return Ok(false);
    }

    let mut next = get_uncast(ctx, ass_right)?;
    if is_next_unboxing(ctx, next)? {
      let inst = ctx.e(next)?.as_invocation().and_then(|i| i.instance).ok_or_else(|| DecompError::null("unboxing without instance"))?;
      next = get_uncast(ctx, inst)?;
    }

    let hnext = get_uncast(ctx, drill_nots(ctx, cond)?)?;
    let next_inst = ctx.e(next)?.as_invocation().and_then(|i| i.instance);
    let hnext_inst = ctx.e(hnext)?.as_invocation().and_then(|i| i.instance);
    let (next_inst, hnext_inst) = match (next_inst, hnext_inst) {
      (Some(a), Some(b)) if ctx.e(a)?.is_var() && ctx.e(b)?.is_var() => (a, b),
      _ => return Ok(false),
    };
    if !ctx.e(init0_left)?.is_var() || var::is_var_referenced_in_stat(ctx, init0_left, stat, &[next_inst, hnext_inst])? {
      return Ok(false);
    }

    // TODO: handle this case! don't just fail silently!
    let p_left = ctx.e(init0_left)?.as_var().map(|v| v.var_version_pair());
    let p_next = ctx.e(next_inst)?.as_var().map(|v| v.var_version_pair());
    if p_left != p_next {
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

    if is_var_used_after(ctx, init0_left, stat)? {
      return Ok(false);
    }

    let holder = right;
    // base of the .iterator() call is null, so the iterator comes from a static method: cannot be a foreach
    let holder_inst = match ctx.e(holder)?.as_invocation() {
      Some(i) => match i.instance {
        Some(inst) => inst,
        None => return Ok(false),
      },
      None => return Err(DecompError::class_cast("not an InvocationExprent")),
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
      let (i1_left, i1_right) = ctx.e(init1)?.as_assignment().map(|a| (a.left, a.right)).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
      if let (Some(copy), Some(inc)) = (ctx.e(i1_left)?.as_var().cloned(), ctx.e(holder_inst)?.as_var().cloned()) {
        let top = ctx.get_top_parent(stat)?;
        if copy.index == inc.index
          && copy.version == inc.version
          && !var::is_var_referenced_in_stat(ctx, holder_inst, top, &[i1_left])?
          && !is_next_call(ctx, i1_right)?
        {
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
    let (fd_left, fd_right) = ctx.e(first_do)?.as_assignment().map(|a| (a.left, a.right)).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
    if ctx.e(fd_right)?.as_array().is_none() || !ctx.e(fd_left)?.is_var() {
      return Ok(false);
    }

    let last_exprent = match last_exprent {
      Some(l) if ctx.e(l)?.as_function().is_some() => l,
      _ => return Ok(false),
    };

    let i1_right = ctx.e(init1)?.as_assignment().map(|a| a.right).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
    let cond = ctx.s(stat)?.as_do().and_then(|d| d.condition);
    let cond_is_func = match cond {
      Some(c) => ctx.e(c)?.as_function().is_some(),
      None => false,
    };
    if !ctx.e(init0_right)?.is_const() || ctx.e(i1_right)?.as_function().is_none() || !cond_is_func {
      return Ok(false);
    }

    let func_right = ctx.e(i1_right)?.as_function().cloned().ok_or_else(|| DecompError::class_cast("not a function"))?;
    let func_inc = ctx.e(last_exprent)?.as_function().cloned().ok_or_else(|| DecompError::class_cast("not a function"))?;
    let arr = ctx.e(fd_right)?.as_array().cloned().ok_or_else(|| DecompError::class_cast("not an array"))?;
    let inc_type = func_inc.func_type;

    if func_right.func_type != FunctionType::ArrayLength
      || (inc_type != FunctionType::Ppi && inc_type != FunctionType::Ipp)
      || !ctx.e(arr.index)?.is_var()
      || !ctx.e(arr.array)?.is_var()
    {
      return Ok(false);
    }

    let index = arr.index;
    let array = arr.array;
    let count_expr = func_inc.operand(0)?;

    // Foreach over multi dimensional array initializers can cause this to not be a var exprent
    if let Some(counter) = ctx.e(count_expr)?.as_var().cloned() {
      let iv = ctx.e(index)?.as_var().cloned().ok_or_else(|| DecompError::class_cast("not a var"))?;
      if counter.index != iv.index || counter.version != iv.version {
        return Ok(false);
      }
      let sfirst = ctx.first(stat)?;
      if var::is_var_referenced_in_stat(ctx, count_expr, sfirst, &[index])? {
        return Ok(false);
      }
    }

    // Check that the array being accessed is the same as the one used for getting the length
    let fr0 = func_right.operand(0)?;
    if !ops::equals_versions(ctx, array, fr0)? {
      return Ok(false);
    }

    // Make sure this variable isn't used before
    if is_var_used_before(ctx, fd_left, stat)? {
      return Ok(false);
    }

    // Add bytecode offsets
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
    remove_equal_exprent(ctx, pre_data, init0)?;
    remove_equal_exprent(ctx, pre_data, init1)?;
    remove_equal_exprent(ctx, first_data, first_do)?;
    let last_data = last_data.ok_or_else(|| DecompError::null("missing last data"))?;
    remove_equal_exprent(ctx, last_data, last_exprent)?;

    // Check for the variable that the for each loop creates to store the array
    // If it exists then and nothing else uses the variable then remove the assignment
    if let Some(init2) = init_exprents[2] {
      let (i2_left, i2_right) = ctx.e(init2)?.as_assignment().map(|a| (a.left, a.right)).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
      let for_array = ctx.s(stat)?.as_do().and_then(|d| d.inc);
      if let (Some(copy), Some(for_array)) = (ctx.e(i2_left)?.as_var().cloned(), for_array) {
        if ctx.e(for_array)?.is_var() {
          let av = ctx.e(array)?.as_var().cloned().ok_or_else(|| DecompError::class_cast("not a var"))?;
          let sparent = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("loop without parent"))?;
          if copy.index == av.index && copy.version == av.version && !var::is_var_referenced_in_stat(ctx, i2_left, sparent, &[for_array])? {
            remove_equal_exprent(ctx, pre_data, init2)?;
            let bc = ctx.e(init2)?.bytecode.clone();
            ctx.em(i2_right)?.add_bytecode_offsets(bc.as_ref());
            let bc = ctx.e(for_array)?.bytecode.clone();
            ctx.em(i2_right)?.add_bytecode_offsets(bc.as_ref());
            if let Some(dd) = ctx.sm(stat)?.as_do_mut() {
              dd.inc = Some(i2_right);
            }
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

/// Use DirectGraph traversal to see if a variable has been used before.
pub fn is_var_used_before(ctx: &Ctx, var: ExprId, st: StatId) -> Result<bool> {
  let top = ctx.get_top_parent(st)?;
  let mut flatten = FlattenStatementsHelper::new();
  let graph = flatten.build_direct_graph(ctx, top)?;

  // Find starting point for iteration
  let stnd = flatten.get_direct_node(st).ok_or_else(|| DecompError::null("statement without direct node"))?;

  // Only submit predecessors!
  let mut stack: Vec<_> = Vec::new();
  for pred in graph.node(stnd)?.predecessors(DirectEdgeType::Regular) {
    stack.push(pred.source);
  }
  // ArrayDeque.add + pop: the first added element is popped first
  let mut deque: VecDeque<_> = stack.into_iter().collect();
  let mut visited = HashSet::new();

  while let Some(node) = deque.pop_front() {
    // Disregard statements within the loop itself
    if ctx.contains_statement(st, graph.node(node)?.statement)? {
      continue;
    }

    // Try to find a var reference with the same index
    for exprent in graph.exprents(ctx, node)? {
      if contains_var(ctx, var, exprent)? {
        return Ok(true);
      }
    }

    // Go through predecessors, if we haven't seen them
    for pred in graph.node(node)?.predecessors(DirectEdgeType::Regular) {
      if visited.insert(pred.source) {
        deque.push_front(pred.source);
      }
    }
  }
  Ok(false)
}

/// When encountering "iterator = iterable.iterator();", check if the iterator variable is used after loop.
fn is_var_used_after(ctx: &Ctx, var: ExprId, this_st: StatId) -> Result<bool> {
  let parent = match ctx.s(this_st)?.parent {
    Some(p) if ctx.s(p)?.type_ == StatementType::Sequence => p,
    _ => return Ok(false),
  };
  let stats = ctx.stats_of(parent)?;
  let idx = match stats.iter().position(|s| *s == this_st) {
    Some(i) => i as i64,
    None => -1,
  };
  for st in stats.iter().skip((idx + 1).max(0) as usize) {
    if is_var_used_in(ctx, var, *st)? {
      return Ok(true);
    }
  }
  Ok(false)
}

fn is_var_used_in(ctx: &Ctx, var: ExprId, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  for st in ctx.stats_of(stat)? {
    if is_var_used_in(ctx, var, st)? {
      return Ok(true);
    }
  }
  for ex in ctx.get_stat_exprents(stat)? {
    if contains_var(ctx, var, ex)? {
      return Ok(true);
    }
  }
  if let Some(exprs) = &ctx.s(stat)?.exprents {
    for ex in exprs {
      if contains_var(ctx, var, *ex)? {
        return Ok(true);
      }
    }
  }
  Ok(false)
}

fn contains_var(ctx: &Ctx, var: ExprId, ex: ExprId) -> Result<bool> {
  let index = ctx.e(var)?.as_var().map(|v| v.index).ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
  for e in ops::get_all_exprents_self(ctx, ex, true)? {
    if ctx.e(e)?.as_var().map(|v| v.index == index).unwrap_or(false) {
      return Ok(true);
    }
  }
  Ok(false)
}

/// `drillNots(exp)`
pub fn drill_nots(ctx: &Ctx, exp: ExprId) -> Result<ExprId> {
  let mut exp = exp;
  let mut guard = 0usize;
  loop {
    match ctx.e(exp)?.as_function() {
      Some(f) if f.func_type == FunctionType::BoolNot => exp = f.operand(0)?,
      Some(f) if f.func_type == FunctionType::Eq || f.func_type == FunctionType::Ne => return f.operand(0),
      _ => return Ok(exp),
    }
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("cyclic expression"));
    }
  }
}

/// `getFirstDirectData(stat)`
pub fn get_first_direct_data(ctx: &Ctx, stat: StatId) -> Result<Option<StatId>> {
  let _g = depth::guard()?;
  if matches!(&ctx.s(stat)?.exprents, Some(e) if !e.is_empty()) {
    return Ok(Some(stat));
  }
  for tmp in ctx.stats_of(stat)? {
    if let Some(r) = get_first_direct_data(ctx, tmp)? {
      return Ok(Some(r));
    }
  }
  Ok(None)
}

/// `getUncast(exp)`
pub fn get_uncast(ctx: &Ctx, exp: ExprId) -> Result<ExprId> {
  let mut exp = exp;
  let mut guard = 0usize;
  while let Some(f) = ctx.e(exp)?.as_function() {
    if f.func_type != FunctionType::Cast {
      break;
    }
    exp = f.operand(0)?;
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("cyclic expression"));
    }
  }
  Ok(exp)
}

fn as_invocation(ctx: &Ctx, exp: ExprId) -> Result<Option<ExprId>> {
  let e = get_uncast(ctx, exp)?;
  Ok(if ctx.e(e)?.as_invocation().is_some() { Some(e) } else { None })
}

use crate::fernflower::decompiler_context::instance_of;

/// `isIteratorCall(exp)`
pub fn is_iterator_call(ctx: &Ctx, exp: ExprId) -> Result<bool> {
  let iexp = match as_invocation(ctx, exp)? {
    Some(i) => i,
    None => return Ok(false),
  };
  let inv = ctx.e(iexp)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an invocation"))?;
  if !instance_of(inv.descriptor.ret.val(), "java/util/Iterator") {
    return Ok(false);
  }
  Ok(inv.name == "iterator" || inv.name == "listIterator")
}

/// `isHasNextCall(exp)`
pub fn is_has_next_call(ctx: &Ctx, exp: ExprId) -> Result<bool> {
  let iexp = match as_invocation(ctx, exp)? {
    Some(i) => i,
    None => return Ok(false),
  };
  let inv = ctx.e(iexp)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an invocation"))?;
  if !instance_of(&inv.classname, "java/util/Iterator") {
    return Ok(false);
  }
  Ok(inv.name == "hasNext" && inv.string_descriptor == "()Z")
}

/// `isNextCall(exp)`
pub fn is_next_call(ctx: &Ctx, exp: ExprId) -> Result<bool> {
  let iexp = match as_invocation(ctx, exp)? {
    Some(i) => i,
    None => return Ok(false),
  };
  let inv = ctx.e(iexp)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an invocation"))?;
  if !instance_of(&inv.classname, "java/util/Iterator") {
    return Ok(false);
  }
  Ok(inv.name == "next" && inv.string_descriptor == "()Ljava/lang/Object;")
}

/// `isNextUnboxing(exprent)`
pub fn is_next_unboxing(ctx: &Ctx, exprent: ExprId) -> Result<bool> {
  let exp = get_uncast(ctx, exprent)?;
  let inst = match ctx.e(exp)?.as_invocation() {
    Some(i) => i.instance,
    None => return Ok(false),
  };
  if !helpers::is_unboxing_call(ctx, exp)? {
    return Ok(false);
  }
  match inst {
    Some(i) => is_next_call(ctx, i),
    None => Ok(false),
  }
}

/// `makeDoWhileLoops(root)`
pub fn make_do_while_loops(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  if make_do_while_rec(ctx, root)? {
    sequence_helper::condense_sequences(ctx, root)?;
    return Ok(true);
  }
  Ok(false)
}

fn make_do_while_rec(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut ret = false;
  for st in ctx.stats_of(stat)? {
    ret |= make_do_while_rec(ctx, st)?;
  }

  if ctx.s(stat)?.type_ == StatementType::Do && do_type(ctx, stat)? == DoType::Infinite {
    match_do_while(ctx, stat)?;
    if do_type(ctx, stat)? != DoType::Infinite {
      ret = true;
    }
  }
  Ok(ret)
}

fn add_continue_or_break(ctx: &mut Ctx, stat: StatId, ifedge: EdgeId) -> Result<bool> {
  let mut outer = ctx.s(stat)?.parent;
  let mut guard = 0usize;
  while let Some(o) = outer {
    let t = ctx.s(o)?.type_;
    if t == StatementType::Switch || t == StatementType::Do {
      break;
    }
    outer = ctx.s(o)?.parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }

  let outer = match outer {
    Some(o) => o,
    None => return Ok(false),
  };
  let outer_ok = ctx.s(outer)?.type_ == StatementType::Switch || do_type(ctx, outer)? != DoType::Infinite;
  if !outer_ok {
    return Ok(false);
  }

  let parent = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
  let parent_ok = ctx.s(parent)?.type_ != StatementType::Sequence || *ctx.s(parent)?.stats.get_last()? == stat;
  if parent_ok {
    // need to insert a break or continue after the loop
    let dest = ctx.edge(ifedge)?.destination;
    if dest == outer {
      ctx.add_new_successor(stat, StatEdge::with_closure(TYPE_CONTINUE, stat, dest, Some(outer)))?;
      return Ok(true);
    } else if is_direct_path(ctx, outer, dest)? {
      ctx.add_new_successor(stat, StatEdge::with_closure(TYPE_BREAK, stat, dest, Some(outer)))?;
      return Ok(true);
    }
  }
  Ok(false)
}

/// `condenseInfiniteLoopsWithReturn(root)`
pub fn condense_infinite_loops_with_return(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  let ret = condense_infinite_loops_with_return_rec(ctx, root)?;
  if ret {
    sequence_helper::condense_sequences(ctx, root)?;
  }
  Ok(ret)
}

fn condense_infinite_loops_with_return_rec(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  if ctx.s(stat)?.type_ == StatementType::Do && do_type(ctx, stat)? == DoType::Infinite {
    res = condense_loop(ctx, stat)?;
  }

  for st in ctx.stats_of(stat)? {
    res |= condense_infinite_loops_with_return_rec(ctx, st)?;
  }
  Ok(res)
}

fn condense_loop(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let first = ctx.first(stat)?;
  if ctx.s(first)?.type_ != StatementType::Sequence || !ctx.get_successor_edges(stat, TYPE_REGULAR)?.is_empty() {
    return Ok(false);
  }
  let extract_start = extractable_from_loop(ctx, first, stat)?;

  let fstats = ctx.stats_of(first)?;
  if fstats.is_empty() || extract_start <= 0 {
    return Ok(false);
  }
  let extract_start = extract_start as usize;
  let first_body = *fstats.first().ok_or_else(|| DecompError::index("statement"))?;
  let last_body = *fstats.last().ok_or_else(|| DecompError::index("statement"))?;
  let pre_extract = *fstats.get(extract_start - 1).ok_or_else(|| DecompError::index("statement"))?;
  let mut extract: Vec<StatId> = fstats.get(extract_start..).map(|s| s.to_vec()).unwrap_or_default();

  let fb_if = match ctx.s(first_body)?.as_if() {
    Some(d) if d.iftype == IFTYPE_IF => d.clone(),
    _ => return Ok(false),
  };
  let bh = ctx.get_basichead(first_body)?;
  if !exprs_of(ctx, bh)?.is_empty() {
    return Ok(false);
  }

  let breaks = ctx.get_successor_edges(last_body, TYPE_BREAK)?;
  let b0 = match breaks.first() {
    Some(b) => *b,
    None => return Ok(false),
  };
  if ctx.s(ctx.edge(b0)?.destination)?.type_ != StatementType::DummyExit {
    return Ok(false);
  }

  let mut edges = IndexSet::default();
  try_with_resources_processor::find_edges_leaving(ctx, first_body, first_body, &mut edges)?;

  // Make sure first statement has continue!
  let mut continue_found = false;
  for edge in &edges {
    let e = ctx.edge(*edge)?;
    if e.destination == stat && e.type_ == TYPE_CONTINUE {
      continue_found = true;
      break;
    }
  }
  // No continue, won't be valid when extraction happens
  if !continue_found {
    return Ok(false);
  }

  // Process predecessor edges
  for st in &extract {
    for edge in ctx.get_all_predecessor_edges(*st)? {
      let (t, source) = {
        let e = ctx.edge(edge)?;
        (e.type_, e.source)
      };
      if t == TYPE_REGULAR && source == pre_extract {
        ctx.remove_successor(pre_extract, edge)?;
      }
      if t == TYPE_BREAK && ctx.contains_statement_strict(stat, source)? {
        ctx.add_labeled_edge(stat, edge)?;
      }
    }
  }

  // Move block outside loop
  extract.insert(0, stat);
  let seq = ctx.new_sequence(&extract)?;

  // Remove last statement from stat
  let sfirst = ctx.first(stat)?;
  for st in &extract {
    let id = ctx.s(*st)?.id;
    ctx.sm(sfirst)?.stats.remove_with_key(&id);
  }

  // Replace loop with sequence
  ctx.replace_with(stat, seq)?;

  for edge in ctx.s(seq)?.label_edges.iter().copied().collect::<Vec<_>>() {
    ctx.add_labeled_edge(stat, edge)?;
  }

  // Fix continues being held by the sequence instead of the loop
  for edge in ctx.get_predecessor_edges(seq, TYPE_CONTINUE)? {
    let source = ctx.edge(edge)?.source;
    if ctx.contains_statement_strict(stat, source)? {
      ctx.remove_predecessor(seq, edge)?;
      ctx.change_edge_node(EdgeDirection::Forward, edge, stat)?;
      ctx.add_predecessor(stat, edge)?;
    }
  }

  ctx.set_all_parent(seq)?;

  // Edge from loop to next
  let next = *extract.get(1).ok_or_else(|| DecompError::index("Index 1 out of bounds"))?;
  ctx.add_new_successor(stat, StatEdge::new(TYPE_REGULAR, stat, next))?;

  // Replace first statement from sequence to if statement body
  let ifstat = fb_if.ifstat.ok_or_else(|| DecompError::null("if statement without body"))?;
  ctx.replace_with(first, ifstat)?;
  // Remove if edge
  let ie = fb_if.ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))?;
  let idest = ctx.edge(ie)?.destination;
  ctx.remove_successor(idest, ie)?;

  ctx.sm(stat)?.first = Some(ifstat);
  ctx.set_all_parent(stat)?;

  // while(true) -> while (...)
  let cond = if_::condition(ctx, fb_if.head.ok_or_else(|| DecompError::null("if statement without head"))?)?;
  if let Some(dd) = ctx.sm(stat)?.as_do_mut() {
    dd.looptype = DoType::While;
    // No negation needed
    dd.condition = Some(cond);
  }

  let sf = ctx.first(stat)?;
  ctx.set_all_parent(sf)?;
  Ok(true)
}

fn extractable_from_loop(ctx: &Ctx, seq: StatId, loop_stat: StatId) -> Result<i64> {
  let mut no_continue: Vec<StatId> = Vec::new();
  let stats = ctx.stats_of(seq)?;
  for (i, stat) in stats.iter().enumerate() {
    let mut edges = IndexSet::default();
    try_with_resources_processor::find_edges_leaving(ctx, *stat, *stat, &mut edges)?;

    let mut continue_found = false;
    for edge in &edges {
      let e = ctx.edge(*edge)?;
      if e.destination == loop_stat && e.type_ == TYPE_CONTINUE {
        continue_found = true;
        break;
      }
    }
    if continue_found {
      continue;
    }

    if i > 0 {
      let last = *stats.get(i - 1).ok_or_else(|| DecompError::index("statement"))?;
      let succs = ctx.get_all_successor_edges(last)?;
      if succs.len() == 1 {
        let e = ctx.edge(*succs.first().ok_or_else(|| DecompError::index("edge"))?)?;
        if e.type_ == TYPE_REGULAR && e.destination == *stat {
          no_continue.push(*stat);
        }
      }
    }
  }

  match no_continue.first() {
    None => Ok(-1),
    Some(s) => Ok(stats.iter().position(|x| x == s).map(|p| p as i64).unwrap_or(-1)),
  }
}
