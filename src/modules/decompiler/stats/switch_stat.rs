//! `SwitchStatement` specific operations.

use foldhash::{HashMap, HashMapExt};

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, ExprId, StatId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::{ExprKind, FunctionType};
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK, TYPE_CONTINUE, TYPE_REGULAR};
use crate::modules::decompiler::stats::{EdgeDirection, SwitchData, STATEDGE_DIRECT_ALL};

fn data(ctx: &Ctx, this: StatId) -> Result<&SwitchData> {
  ctx.s(this)?.as_switch().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))
}

fn data_mut(ctx: &mut Ctx, this: StatId) -> Result<&mut SwitchData> {
  ctx.sm(this)?.as_switch_mut().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))
}

/// `sortEdgesAndNodes()`
pub fn sort_edges_and_nodes(ctx: &mut Ctx, this: StatId) -> Result<()> {
  // skip for pattern switches (note: a `null` case value - the default case - also skips)
  {
    let d = data(ctx, this)?;
    for v in d.case_values.iter().flatten() {
      match v {
        None => return Ok(()),
        Some(e) => match &ctx.e(*e)?.kind {
          ExprKind::Const(c) if !c.is_null() => {}
          _ => return Ok(()),
        },
      }
    }
    if d.case_guards.iter().any(|g| g.is_some()) {
      return Ok(());
    }
  }

  let first = ctx.first(this)?;

  let mut map_edge_index: HashMap<EdgeId, usize> = HashMap::new();
  let lst_first_succs = ctx.get_successor_edges(first, STATEDGE_DIRECT_ALL)?;
  for (i, e) in lst_first_succs.iter().enumerate() {
    map_edge_index.insert(*e, if i == 0 { lst_first_succs.len() } else { i });
  }
  let edge_index = |m: &HashMap<EdgeId, usize>, e: EdgeId| -> Result<usize> {
    m.get(&e).copied().ok_or_else(|| DecompError::null("switch edge without index"))
  };

  // case values
  let values: Vec<i32> = {
    let bb = ctx.s(first)?.as_basic_block().ok_or_else(|| DecompError::class_cast("switch head is not a basic block"))?;
    let instr = ctx
      .block(bb.block)?
      .get_last_instruction()
      .ok_or_else(|| DecompError::null("switch head block has no instructions"))?;
    instr.switch_values()?.to_vec()
  };

  let stats = ctx.stats_of(this)?;
  let mut nodes: Vec<Option<StatId>> = Vec::with_capacity(stats.len());
  let mut edges: Vec<Vec<usize>> = Vec::with_capacity(stats.len());

  // collect regular edges
  for stat in stats.iter().skip(1) {
    let mut lst = Vec::new();
    for edge in ctx.get_predecessor_edges(*stat, TYPE_REGULAR)? {
      if ctx.edge(edge)?.source == first {
        lst.push(edge_index(&map_edge_index, edge)?);
      }
    }
    lst.sort_unstable();
    nodes.push(Some(*stat));
    edges.push(lst);
  }

  // collect exit edges
  let mut lst_exit_edges = ctx.get_successor_edges(first, TYPE_BREAK | TYPE_CONTINUE)?;
  while let Some(edge) = lst_exit_edges.first().copied() {
    let (dest, etype) = {
      let e = ctx.edge(edge)?;
      (e.destination, e.type_)
    };
    let mut lst = Vec::new();
    let mut i = lst_exit_edges.len();
    while i > 0 {
      i -= 1;
      let edge_temp = match lst_exit_edges.get(i) {
        Some(e) => *e,
        None => continue,
      };
      let et = ctx.edge(edge_temp)?;
      if et.destination == dest && et.type_ == etype {
        lst.push(edge_index(&map_edge_index, edge_temp)?);
        lst_exit_edges.remove(i);
      }
    }
    lst.sort_unstable();
    nodes.push(None);
    edges.push(lst);
  }

  let head_of = |l: &Vec<usize>| -> Result<usize> { l.first().copied().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0")) };

  // sort edges (bubblesort)
  let n = edges.len();
  for i in 0..n.saturating_sub(1) {
    let mut j = n - 1;
    while j > i {
      let a = head_of(edges.get(j - 1).ok_or_else(|| DecompError::index("switch edge sort"))?)?;
      let b = head_of(edges.get(j).ok_or_else(|| DecompError::index("switch edge sort"))?)?;
      if a > b {
        edges.swap(j, j - 1);
        nodes.swap(j, j - 1);
      }
      j -= 1;
    }
  }

  // sort statement cliques
  let mut index: isize = 0;
  while (index as usize) < nodes.len() {
    let idx = index as usize;
    if let Some(Some(stat)) = nodes.get(idx).copied() {
      let mut set_preds = ctx.get_neighbours_set(stat, TYPE_REGULAR, EdgeDirection::Backward)?;
      set_preds.shift_remove(&first);

      // assumption: at most one predecessor node besides the head. May not hold true for obfuscated code.
      if let Some(pred) = set_preds.first().copied() {
        for j in 0..nodes.len() {
          if j as isize != index - 1 && nodes.get(j).copied().flatten() == Some(pred) {
            let moved = edges.get(idx).cloned().ok_or_else(|| DecompError::index("switch clique sort"))?;
            nodes.insert(j + 1, Some(stat));
            edges.insert(j + 1, moved);

            if j > idx {
              nodes.remove(idx);
              edges.remove(idx);
              index -= 1;
            } else {
              if idx + 1 < nodes.len() {
                nodes.remove(idx + 1);
                edges.remove(idx + 1);
              }
            }
            break;
          }
        }
      }
    }
    index += 1;
  }

  // translate indices back into edges
  let mut lst_edges: Vec<Vec<EdgeId>> = Vec::with_capacity(edges.len());
  let mut lst_values: Vec<Vec<Option<ExprId>>> = Vec::with_capacity(edges.len());

  for lst in &edges {
    let mut lste = Vec::with_capacity(lst.len());
    let mut lstv = Vec::with_capacity(lst.len());

    let lst_succs = ctx.get_successor_edges(first, STATEDGE_DIRECT_ALL)?;
    for inp in lst {
      let index = if *inp == lst_succs.len() { 0 } else { *inp };
      lste.push(
        *lst_succs
          .get(index)
          .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index, lst_succs.len())))?,
      );
      if index == 0 {
        lstv.push(None);
      } else {
        let v = *values
          .get(index - 1)
          .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index - 1, values.len())))?;
        lstv.push(Some(cons::new_const_int(ctx, v, false, None)?));
      }
    }
    lst_edges.push(lste);
    lst_values.push(lstv);
  }

  // replace null statements with dummy basic blocks
  let mut final_nodes: Vec<StatId> = Vec::with_capacity(nodes.len());
  for (i, node) in nodes.iter().enumerate() {
    match node {
      Some(s) => final_nodes.push(*s),
      None => {
        let bstat = ctx.create_basic_block()?;
        let case_edges = lst_edges.get(i).cloned().unwrap_or_default();
        let sample_edge = *case_edges.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
        let (stype, sdest, sclosure) = {
          let e = ctx.edge(sample_edge)?;
          (e.type_, e.destination, e.closure)
        };
        ctx.add_new_successor(bstat, StatEdge::with_closure(stype, bstat, sdest, sclosure))?;

        for edge in case_edges {
          let (source, closure, dest) = {
            let e = ctx.edge(edge)?;
            (e.source, e.closure, e.destination)
          };
          ctx.change_edge_type(source, EdgeDirection::Forward, edge, TYPE_REGULAR)?;
          let closure = closure.ok_or_else(|| DecompError::null("switch exit edge without closure"))?;
          ctx.sm(closure)?.label_edges.shift_remove(&edge);

          ctx.remove_predecessor(dest, edge)?;
          ctx.change_edge_node(EdgeDirection::Forward, edge, bstat)?;
          ctx.add_predecessor(bstat, edge)?;
        }

        let bid = ctx.s(bstat)?.id;
        ctx.sm(this)?.stats.add_with_key(bstat, bid);
        ctx.sm(bstat)?.parent = Some(this);
        final_nodes.push(bstat);
      }
    }
  }

  let d = data_mut(ctx, this)?;
  d.case_statements = final_nodes;
  d.case_edges = lst_edges;
  d.case_values = lst_values;
  Ok(())
}

/// `isPattern()`: whether this switch is a pattern matching switch.
pub fn is_pattern(ctx: &Ctx, this: StatId) -> Result<bool> {
  let d = data(ctx, this)?;
  // Simple test, if there's a guard then it is for sure pattern matching
  if !d.case_guards.is_empty() {
    return Ok(true);
  }
  for e in d.case_values.iter().flatten().flatten() {
    // If we have instanceofs in our case values, we're a pattern matching switch
    if ctx.e(*e)?.is_function_type(FunctionType::Instanceof) {
      return Ok(true);
    }
  }
  Ok(false)
}

/// `scopeCaseStatement(stat)`
pub fn scope_case_statement(ctx: &mut Ctx, this: StatId, stat: StatId) -> Result<()> {
  let d = data_mut(ctx, this)?;
  if !d.case_statements.contains(&stat) {
    return Err(DecompError::illegal_state("Tried to scope a case statement that isn't in the switch!"));
  }
  d.scoped_case_statements.insert(stat);
  Ok(())
}

/// `getDefaultCase()`
pub fn get_default_case(ctx: &Ctx, this: StatId) -> Result<Option<StatId>> {
  match data(ctx, this)?.default_edge {
    Some(e) => Ok(Some(ctx.edge(e)?.destination)),
    None => Ok(None),
  }
}

/// `setDefaultCase(stat)`: replaces the default case if it exists, otherwise adds a new
/// default case.
pub fn set_default_case(ctx: &mut Ctx, this: StatId, stat: StatId) -> Result<()> {
  if let Some(default_case) = get_default_case(ctx, this)? {
    return ctx.replace_with(default_case, stat);
  }
  add_case_internal(ctx, this, 0, vec![None], stat)
}

/// `addCase(values, stat)`
pub fn add_case(ctx: &mut Ctx, this: StatId, values: Vec<Option<ExprId>>, stat: StatId) -> Result<()> {
  let (case_count, has_default) = {
    let d = data(ctx, this)?;
    (d.case_statements.len(), d.default_edge.is_some())
  };
  let index = if has_default { case_count.wrapping_sub(1) } else { case_count };
  add_case_internal(ctx, this, index, values, stat)
}

/// `addCase(index, values, stat)`
pub fn add_case_at(ctx: &mut Ctx, this: StatId, index: usize, values: Vec<Option<ExprId>>, stat: StatId) -> Result<()> {
  add_case_internal(ctx, this, index, values, stat)
}

fn add_case_internal(ctx: &mut Ctx, this: StatId, index: usize, values: Vec<Option<ExprId>>, stat: StatId) -> Result<()> {
  // Basichead is always the first stat
  ctx.sm(this)?.stats.insert(1 + index, stat)?;
  {
    let d = data_mut(ctx, this)?;
    if index > d.case_statements.len() || index > d.case_values.len() {
      return Err(DecompError::index(format!("Index: {}, Size: {}", index, d.case_statements.len())));
    }
    d.case_statements.insert(index, stat);
  }

  let basichead = ctx.get_basichead(this)?;
  let is_default = values.len() == 1 && values.first().copied().flatten().is_none();
  let value_count = values.len();
  data_mut(ctx, this)?.case_values.insert(index, values);

  // If it's a default case, or a regular case
  if is_default {
    let edge = ctx.new_edge(StatEdge::new(TYPE_REGULAR, basichead, stat));
    let d = data_mut(ctx, this)?;
    if index > d.case_edges.len() {
      return Err(DecompError::index(format!("Index: {}, Size: {}", index, d.case_edges.len())));
    }
    d.case_edges.insert(index, vec![edge]);
    d.default_edge = Some(edge);
  } else {
    let mut new_case_edge_lst = Vec::with_capacity(value_count);
    for _ in 0..value_count {
      let edge = ctx.new_edge(StatEdge::new(TYPE_REGULAR, basichead, stat));
      new_case_edge_lst.push(edge);
      ctx.add_successor(basichead, edge)?;
    }
    let d = data_mut(ctx, this)?;
    if index > d.case_edges.len() {
      return Err(DecompError::index(format!("Index: {}, Size: {}", index, d.case_edges.len())));
    }
    d.case_edges.insert(index, new_case_edge_lst);
  }

  ctx.sm(stat)?.parent = Some(this);
  Ok(())
}

/// `removeCase(stat)`
pub fn remove_case_stat(ctx: &mut Ctx, this: StatId, stat: StatId) -> Result<()> {
  let index = data(ctx, this)?
    .case_statements
    .iter()
    .position(|s| *s == stat)
    .ok_or_else(|| DecompError::illegal_state("Tried to remove a case statement that isn't in the switch!"))?;
  remove_case(ctx, this, index)
}

/// `removeCase(index)`
pub fn remove_case(ctx: &mut Ctx, this: StatId, index: usize) -> Result<()> {
  let stat = *data(ctx, this)?
    .case_statements
    .get(index)
    .ok_or_else(|| DecompError::index(format!("Index {} out of bounds", index)))?;
  for e in ctx.get_all_predecessor_edges(stat)? {
    ctx.edge_remove(e)?;
  }
  for e in ctx.get_all_successor_edges(stat)? {
    ctx.edge_remove(e)?;
  }

  let sid = ctx.s(stat)?.id;
  ctx.sm(this)?.stats.remove_with_key(&sid);
  let case_edges = {
    let d = data_mut(ctx, this)?;
    if index >= d.case_values.len() || index >= d.case_edges.len() {
      return Err(DecompError::index(format!("Index {} out of bounds", index)));
    }
    d.case_statements.remove(index);
    d.case_values.remove(index);
    d.case_edges.get(index).cloned().unwrap_or_default()
  };
  for e in case_edges {
    ctx.edge_remove(e)?;
  }
  let d = data_mut(ctx, this)?;
  if index < d.case_edges.len() {
    d.case_edges.remove(index);
  }
  Ok(())
}
