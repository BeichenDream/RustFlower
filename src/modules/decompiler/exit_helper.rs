//! Port of `ExitHelper`: integration of exits into break edges, removal of redundant returns.

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, StatId};
use crate::modules::decompiler::exps::{helpers, if_, ops, ExitType, FunctionType};
use crate::modules::decompiler::if_helper::head_exprent;
use crate::modules::decompiler::merge_helper;
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK, TYPE_CONTINUE, TYPE_REGULAR};
use crate::modules::decompiler::stats::{DoType, EdgeDirection, StatementType, IFTYPE_IF, STATEDGE_DIRECT_ALL};
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::util::depth;

/// `condenseExits(root)`
pub fn condense_exits(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  let changed = integrate_exits(ctx, root)?;

  if changed > 0 {
    clean_up_unreachable_blocks(ctx, root)?;
    sequence_helper::condense_sequences(ctx, root)?;
  }
  Ok(changed > 0)
}

fn clean_up_unreachable_blocks(ctx: &mut Ctx, stat: StatId) -> Result<()> {
  let _g = depth::guard()?;
  let mut guard = 0usize;
  loop {
    let mut found = false;

    let mut i = 0usize;
    while i < ctx.s(stat)?.stats.len() {
      let st = *ctx.s(stat)?.stats.at(i)?;

      clean_up_unreachable_blocks(ctx, st)?;

      if ctx.s(st)?.type_ == StatementType::Sequence && ctx.s(st)?.stats.len() > 1 {
        let n = ctx.s(st)?.stats.len();
        let last = *ctx.s(st)?.stats.get_last()?;
        let secondlast = *ctx.s(st)?.stats.at(n - 2)?;

        if !ctx.has_basic_succ_edge(secondlast)? {
          let mut set = ctx.get_neighbours_set(last, STATEDGE_DIRECT_ALL, EdgeDirection::Backward)?;
          set.shift_remove(&secondlast);

          if set.is_empty() {
            ctx.sm(last)?.exprents.as_mut().ok_or_else(|| DecompError::null("statement without expressions"))?.clear();
            let lid = ctx.s(last)?.id;
            ctx.sm(st)?.stats.remove_with_key(&lid);
            for succ_edge in ctx.get_all_successor_edges(last)? {
              ctx.edge_remove(succ_edge)?;
            }
            for pred_edge in ctx.get_all_predecessor_edges(last)? {
              ctx.edge_remove(pred_edge)?;
            }
            found = true;
            break;
          }
        }
      }
      i += 1;
    }

    if !found {
      break;
    }
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("unreachable block cleanup does not terminate"));
    }
  }
  Ok(())
}

/// Turns break edges into returns where possible.
///
/// ```text
/// label1: {
///   if (...) {
///     break label1;
///   }
///   ...
/// }
/// return;
/// ```
/// will turn into
/// ```text
/// if (...) {
///   return;
/// }
/// ...
/// ```
fn integrate_exits(ctx: &mut Ctx, stat: StatId) -> Result<i32> {
  let _g = depth::guard()?;
  let mut ret = 0;

  if ctx.s(stat)?.exprents.is_none() {
    let mut guard = 0usize;
    loop {
      let mut changed = 0;

      for st in ctx.stats_of(stat)? {
        changed = integrate_exits(ctx, st)?;
        if changed > 0 {
          ret = 1;
          break;
        }
      }

      if changed == 0 {
        break;
      }
      guard += 1;
      if guard > 1_000_000 {
        return Err(DecompError::illegal_state("exit integration does not terminate"));
      }
    }

    let if_data = ctx.s(stat)?.as_if().cloned();
    if let Some(d) = if_data {
      if d.ifstat.is_none() {
        integrate_if_exit(ctx, stat, &mut ret)?;
      }
    }
  }

  let succs = ctx.get_all_successor_edges(stat)?;
  if succs.len() == 1 && ctx.edge(*succs.first().ok_or_else(|| DecompError::index("edge"))?)?.type_ == TYPE_BREAK && ctx.s(stat)?.label_edges.is_empty() {
    let parent = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
    let pt = ctx.s(parent)?.type_;
    if Some(stat) == ctx.s(parent)?.first && (pt == StatementType::If || pt == StatementType::Switch) {
      return Ok(ret);
    }

    let destedge = *succs.first().ok_or_else(|| DecompError::index("edge"))?;
    let dest = match is_exit_edge(ctx, destedge)? {
      Some(d) => d,
      None => return Ok(ret),
    };

    ctx.remove_successor(stat, destedge)?;

    let bstat = ctx.create_basic_block()?;
    let dexprs = ctx.s(dest)?.exprents.clone().ok_or_else(|| DecompError::null("statement without expressions"))?;
    let copied = ops::copy_list(ctx, &dexprs)?;
    ctx.sm(bstat)?.exprents = Some(copied);

    let oldexitedge = *ctx.get_all_successor_edges(dest)?.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
    let (old_dest, old_closure) = {
      let e = ctx.edge(oldexitedge)?;
      (e.destination, e.closure)
    };
    let newexitedge = ctx.add_new_successor(bstat, StatEdge::new(TYPE_BREAK, bstat, old_dest))?;
    let oc = old_closure.ok_or_else(|| DecompError::null("exit edge without closure"))?;
    ctx.add_labeled_edge(oc, newexitedge)?;

    let block = ctx.new_sequence(&[stat, bstat])?;
    ctx.set_all_parent(block)?;

    ctx.replace_statement(parent, stat, block)?;
    // LabelHelper.lowContinueLabels not applicable because of forward continue edges
    // do it by hand
    for prededge in ctx.get_predecessor_edges(block, TYPE_CONTINUE)? {
      ctx.remove_predecessor(block, prededge)?;
      ctx.change_edge_node(EdgeDirection::Forward, prededge, stat)?;
      ctx.add_predecessor(stat, prededge)?;
      ctx.add_labeled_edge(stat, prededge)?;
    }

    ctx.add_new_successor(stat, StatEdge::new(TYPE_REGULAR, stat, bstat))?;

    for edge in ctx.get_all_predecessor_edges(dest)? {
      let (explicit, source, closure) = {
        let e = ctx.edge(edge)?;
        (e.explicit, e.source, e.closure)
      };
      if explicit || !ctx.contains_statement_strict(stat, source)? {
        continue;
      }
      let source_parent = ctx.s(source)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
      if !merge_helper::is_direct_path(ctx, source_parent, bstat)? {
        continue;
      }

      ctx.remove_predecessor(dest, edge)?;
      ctx.change_edge_node(EdgeDirection::Forward, edge, bstat)?;
      ctx.add_predecessor(bstat, edge)?;

      let contains_closure = match closure {
        Some(c) => ctx.contains_statement_strict(stat, c)?,
        None => false,
      };
      if !contains_closure {
        ctx.add_labeled_edge(stat, edge)?;
      }
    }

    ret = 2;
  }
  Ok(ret)
}

/// The `IfStatement` part of `integrateExits` (if statements without an if branch).
fn integrate_if_exit(ctx: &mut Ctx, ifst: StatId, ret: &mut i32) -> Result<()> {
  let ifedge = ctx.s(ifst)?.as_if().and_then(|d| d.ifedge).ok_or_else(|| DecompError::null("if statement without if edge"))?;
  let mut dest = is_exit_edge(ctx, ifedge)?;

  let mut if_break_edge: Option<EdgeId> = None;
  if dest.is_none() {
    // If it's not the if edge, also check the first break out of the if.
    // The real edge may also be a break from the if's first successor (and the basichead breaks to default stat)
    if ctx.has_successor(ifst, TYPE_BREAK)? {
      let e = *ctx.get_successor_edges(ifst, TYPE_BREAK)?.first().ok_or_else(|| DecompError::index("edge"))?;
      if_break_edge = Some(e);
      dest = find_if_break_edge(ctx, ifst, Some(e))?;
    } else if let Some(reg) = ctx.get_successor_edges(ifst, TYPE_REGULAR)?.first().copied() {
      let adjacent_stat = ctx.edge(reg)?.destination;

      if ctx.has_successor(adjacent_stat, TYPE_BREAK)? {
        let e = *ctx.get_successor_edges(adjacent_stat, TYPE_BREAK)?.first().ok_or_else(|| DecompError::index("edge"))?;
        if_break_edge = Some(e);
        dest = find_if_break_edge(ctx, ifst, Some(e))?;
      }
    }
  }

  let dest = match dest {
    Some(d) => d,
    None => return Ok(()),
  };

  let new_block = ctx.create_basic_block()?;
  let dexprs = ctx.s(dest)?.exprents.clone().ok_or_else(|| DecompError::null("statement without expressions"))?;
  let copied = ops::copy_list(ctx, &dexprs)?;
  ctx.sm(new_block)?.exprents = Some(copied);

  // Store the old exit edge before changing any of the below.
  // This is so we can replace the dest with an empty block if needed, and still keep the edge reference.
  let oldexitedge = ctx.get_first_successor(dest)?;

  if let Some(ibe) = if_break_edge {
    let parent = ctx.s(ifst)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
    let ifst_in_sequence = ctx.s(parent)?.type_ == StatementType::Sequence;
    let ibe_source = ctx.edge(ibe)?.source;
    if ifst_in_sequence {
      if let Some(src_exprs) = ctx.s(ibe_source)?.exprents.clone() {
        // The if statement being in a sequence means we want more than just the dest's expr list.
        let copied = ops::copy_list(ctx, &src_exprs)?;
        let list = ctx.sm(new_block)?.exprents.as_mut().ok_or_else(|| DecompError::null("basic block without expressions"))?;
        for (k, e) in copied.into_iter().enumerate() {
          list.insert(k, e);
        }
      }
    }

    let mut switch_stat: Option<StatId> = None;
    if ctx.s(parent)?.type_ == StatementType::Switch {
      switch_stat = Some(parent);
    } else if ifst_in_sequence {
      if let Some(pp) = ctx.s(parent)?.parent {
        if ctx.s(pp)?.type_ == StatementType::Switch {
          switch_stat = Some(pp);
        }
      }
    }

    // If the if is negated e.g. `!var2.equals("1")`, invert it.
    if let Some(sw) = switch_stat {
      let head = head_exprent(ctx, ifst)?;
      let cond = if_::condition(ctx, head)?;
      let negated_operand = match ctx.e(cond)?.as_function() {
        Some(f) if f.func_type == FunctionType::BoolNot => Some(f.operand(0)?),
        _ => None,
      };
      if let Some(op0) = negated_operand {
        // Invert the condition
        if let Some(i) = ctx.em(head)?.as_if_mut() {
          i.condition = op0;
        }

        // Redirect if -> dest edge to if -> default case and remove dest block
        if let Some(default_edge) = ctx.s(sw)?.as_switch().and_then(|d| d.default_edge) {
          let de_dest = ctx.edge(default_edge)?.destination;
          let fs = ctx.get_first_successor(de_dest)?;
          let default_case = ctx.edge(fs)?.destination;
          let (if_dest, if_closure) = {
            let e = ctx.edge(ifedge)?;
            (e.destination, e.closure)
          };
          if if_dest == default_case {
            if ifst_in_sequence {
              let reg = *ctx.get_successor_edges(ifst, TYPE_REGULAR)?.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
              ctx.edge_change_source(reg, parent)?;

              let (s, d) = {
                let e = ctx.edge(ibe)?;
                (e.source, e.destination)
              };
              ctx.replace_with_empty(s)?;
              ctx.replace_with_empty(d)?;
            } else {
              ctx.remove_successor(ifst, ibe)?;
            }

            ctx.add_new_successor(ifst, StatEdge::with_closure(TYPE_BREAK, ifst, default_case, if_closure))?;
          }
        }
      }
    }
  }

  // Link the new block to the if statement
  let first = ctx.first(ifst)?;
  ctx.remove_successor(first, ifedge)?;
  let newedge = ctx.add_new_successor(first, StatEdge::new(TYPE_REGULAR, first, new_block))?;
  if let Some(d) = ctx.sm(ifst)?.as_if_mut() {
    d.ifedge = Some(newedge);
    d.ifstat = Some(new_block);
  }
  let nid = ctx.s(new_block)?.id;
  ctx.sm(ifst)?.stats.add_with_key(new_block, nid);
  ctx.sm(new_block)?.parent = Some(ifst);

  // Re-create the old block's exit edge but for the new block.
  // The edge is exiting to the default case dest / out of the label block that encapsulates the switch.
  let (old_dest, old_closure) = {
    let e = ctx.edge(oldexitedge)?;
    (e.destination, e.closure)
  };
  let newexitedge = ctx.add_new_successor(new_block, StatEdge::new(TYPE_BREAK, new_block, old_dest))?;
  let oc = old_closure.ok_or_else(|| DecompError::null("exit edge without closure"))?;
  ctx.add_labeled_edge(oc, newexitedge)?;

  *ret = 1;
  Ok(())
}

fn inside_phantom_switch(ctx: &Ctx, closure: Option<StatId>) -> Result<bool> {
  let mut parent = closure;
  let mut guard = 0usize;
  while let Some(p) = parent {
    if ctx.s(p)?.type_ == StatementType::Switch && ctx.s(p)?.phantom {
      return Ok(true);
    }
    parent = ctx.s(p)?.parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  Ok(false)
}

fn is_single_exit_block(ctx: &Ctx, dest: StatId) -> Result<bool> {
  Ok(match &ctx.s(dest)?.exprents {
    Some(data) if data.len() == 1 => {
      let e = *data.first().ok_or_else(|| DecompError::index("expression"))?;
      ctx.e(e)?.as_exit().is_some()
    }
    _ => false,
  })
}

fn is_exit_edge(ctx: &Ctx, edge: EdgeId) -> Result<Option<StatId>> {
  let e = ctx.edge(edge)?.clone();
  let dest = e.destination;

  if e.type_ == TYPE_BREAK
    && ctx.s(dest)?.type_ == StatementType::BasicBlock
    && e.explicit
    && (e.labeled || is_only_edge(ctx, edge)?)
    && e.can_inline
  {
    // Don't inline in phantom statements. This can break the statement graph, and cause recursive writing.
    if inside_phantom_switch(ctx, e.closure)? {
      return Ok(None);
    }

    if is_single_exit_block(ctx, dest)? {
      return Ok(Some(dest));
    }
  }
  Ok(None)
}

/// Checks to see if a valid break edge from the if block to the desired destination block exists.
/// In this configuration, the if's basichead will actually have a break edge out of the label.
/// Returns the desired destination block containing a single exit exprent, or `None`.
fn find_if_break_edge(ctx: &Ctx, ifst: StatId, edge: Option<EdgeId>) -> Result<Option<StatId>> {
  let edge = match edge {
    Some(e) => e,
    None => return Ok(None),
  };
  let e = ctx.edge(edge)?.clone();
  let dest = e.destination;

  // A cheap check to avoid processing unwanted things (see TestSwitchLoop#test with this check disabled)
  let bh = ctx.get_basichead(ifst)?;
  match &ctx.s(bh)?.exprents {
    Some(l) if l.is_empty() => {}
    _ => return Ok(None),
  }

  // It should be a break edge that can be inlined and is explicit
  if e.type_ != TYPE_BREAK || ctx.s(dest)?.type_ != StatementType::BasicBlock || !e.explicit || !e.can_inline {
    return Ok(None);
  }

  // The edge should be either:
  //   - A labeled edge
  //   - An only edge
  //   - A break edge which breaks out of the switch to an exit
  if !e.labeled && !is_only_edge(ctx, edge)? {
    let parent = ctx.s(ifst)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
    let breaks_out = Some(parent) == e.closure && ctx.has_any_successor(parent)? && {
      let fs = ctx.get_first_successor(parent)?;
      dest == ctx.edge(fs)?.destination
    };
    if !breaks_out {
      return Ok(None);
    }
  }

  // Don't inline in phantom statements. This can break the statement graph, and cause recursive writing.
  if inside_phantom_switch(ctx, e.closure)? {
    return Ok(None);
  }

  if !is_single_exit_block(ctx, dest)? {
    return Ok(None);
  }
  Ok(Some(dest))
}

fn is_only_edge(ctx: &Ctx, edge: EdgeId) -> Result<bool> {
  let stat = ctx.edge(edge)?.destination;

  for ed in ctx.get_all_predecessor_edges(stat)? {
    if ed == edge {
      continue;
    }
    let e = ctx.edge(ed)?;
    if e.type_ != TYPE_REGULAR {
      return Ok(false);
    }
    let source = e.source;
    let s = ctx.s(source)?;
    let blocks = match s.type_ {
      StatementType::BasicBlock => true,
      StatementType::If => s.as_if().map(|d| d.iftype == IFTYPE_IF).unwrap_or(false),
      StatementType::Do => s.as_do().map(|d| d.looptype != DoType::Infinite).unwrap_or(false),
      _ => false,
    };
    if blocks {
      return Ok(false);
    }
  }
  Ok(true)
}

fn dummy_exit(ctx: &Ctx, root: StatId) -> Result<StatId> {
  ctx.s(root)?.as_root().map(|r| r.dummy_exit).ok_or_else(|| DecompError::class_cast("not a RootStatement"))
}

/// Removes return statements from the ends of methods when they aren't returning a value
pub fn remove_redundant_returns(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  let mut res = false;
  let dummy_exit = dummy_exit(ctx, root)?;

  for edge in ctx.get_all_predecessor_edges(dummy_exit)? {
    let (explicit, source) = {
      let e = ctx.edge(edge)?;
      (e.explicit, e.source)
    };
    if explicit {
      continue;
    }
    let last = match &ctx.s(source)?.exprents {
      Some(l) if !l.is_empty() => *l.last().ok_or_else(|| DecompError::index("expression"))?,
      _ => continue,
    };
    if let Some(ex) = ctx.e(last)?.as_exit() {
      if ex.exit_type == ExitType::Return && ex.value.is_none() {
        // remove redundant return
        let bc = ctx.e(last)?.bytecode.clone();
        ctx.dummy_exit_add_bytecode_offsets(dummy_exit, bc.as_ref())?;
        if let Some(l) = ctx.sm(source)?.exprents.as_mut() {
          l.pop();
        }
        res = true;
      }
    }
  }
  Ok(res)
}

/// Fixes chars being returned when ints are required
pub fn adjust_return_type(ctx: &mut Ctx, root: StatId, desc: &MethodDescriptor) -> Result<bool> {
  let mut res = false;
  let dummy_exit = dummy_exit(ctx, root)?;
  // Get all statements with returns
  for ret_edge in ctx.get_all_predecessor_edges(dummy_exit)? {
    let ret = ctx.edge(ret_edge)?.source;

    // Get all exprent in statement
    let expr = match &ctx.s(ret)?.exprents {
      Some(l) if !l.is_empty() => *l.last().ok_or_else(|| DecompError::index("expression"))?,
      _ => continue,
    };
    // Get return exprent
    if ctx.e(expr)?.as_exit().is_none() {
      continue;
    }

    // If any of the return expression has constants, adjust them to the return type of the method
    for exprent in ops::get_all_exprents_rec(ctx, expr, true)? {
      if ctx.e(exprent)?.is_const() {
        helpers::adjust_const_type(ctx, exprent, &desc.ret)?;
        res = true;
      }
    }
  }
  Ok(res)
}
