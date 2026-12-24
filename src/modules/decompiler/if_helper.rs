//! Ports of `IfHelper` and `IfNode`: merging of nested and sequential if statements.

use foldhash::{HashSet, HashSetExt};

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, ExprId, StatId};
use crate::modules::decompiler::assert_processor;
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::{if_, ops, ExprKind, FunctionType};
use crate::modules::decompiler::merge_helper;
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK, TYPE_FINALLYEXIT, TYPE_REGULAR};
use crate::modules::decompiler::stats::{IfData, StatKind, StatementType, IFTYPE_IF, IFTYPE_IFELSE};
use crate::util::depth;

/// `IfNode.EdgeType`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeType {
  /// direct edge (regular)
  Direct,
  /// indirect edge (continue, break, implicit)
  Indirect,
  /// special case for the elseStat of the root node
  Else,
}

/// `IfNode`: models an if statement, child if statements and their successors.
struct IfNode {
  value: StatId,
  inner_node: Option<Box<IfNode>>,
  inner_type: Option<EdgeType>,
  successor_node: Option<Box<IfNode>>,
  successor_type: Option<EdgeType>,
}

impl IfNode {
  fn leaf(value: StatId) -> Self {
    IfNode { value, inner_node: None, inner_type: None, successor_node: None, successor_type: None }
  }

  fn inner(&self) -> Result<&IfNode> {
    self.inner_node.as_deref().ok_or_else(|| DecompError::null("if node without inner node"))
  }

  fn successor(&self) -> Result<&IfNode> {
    self.successor_node.as_deref().ok_or_else(|| DecompError::null("if node without successor node"))
  }

  /// `IfNode.build(stat, stsingle)`
  fn build(ctx: &Ctx, stat: StatId, stsingle: bool) -> Result<IfNode> {
    let mut res = IfNode::leaf(stat);
    let d = if_data(ctx, stat)?;

    // if branch
    match d.ifstat {
      None => {
        let ifedge = d.ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))?;
        res.inner_node = Some(Box::new(IfNode::leaf(ctx.edge(ifedge)?.destination)));
        res.inner_type = Some(EdgeType::Indirect);
      }
      Some(ifs) => {
        res.inner_node = Some(Box::new(Self::build_sub_if_node(ctx, ifs)?));
        res.inner_type = Some(EdgeType::Direct);
      }
    }

    // else branch
    if d.iftype == IFTYPE_IFELSE {
      let els = d.elsestat.ok_or_else(|| DecompError::null("if-else without else statement"))?;
      res.successor_node = Some(Box::new(Self::build_sub_if_node(ctx, els)?));
      res.successor_type = Some(EdgeType::Else);
    } else {
      let edge = ctx.get_first_successor(stat)?;
      let (etype, dest) = {
        let e = ctx.edge(edge)?;
        (e.type_, e.destination)
      };
      if stsingle || etype != TYPE_REGULAR {
        res.successor_node = Some(Box::new(IfNode::leaf(dest)));
        res.successor_type = Some(EdgeType::Indirect);
      } else {
        res.successor_node = Some(Box::new(Self::build_sub_if_node(ctx, dest)?));
        res.successor_type = Some(EdgeType::Direct);
      }
    }
    Ok(res)
  }

  fn build_sub_if_node(ctx: &Ctx, statement: StatId) -> Result<IfNode> {
    let mut ifnode = IfNode::leaf(statement);

    if let Some(d) = ctx.s(statement)?.as_if() {
      if d.iftype == IFTYPE_IF {
        let ifedge = d.ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))?;
        ifnode.inner_node = Some(Box::new(IfNode::leaf(ctx.edge(ifedge)?.destination)));
        ifnode.inner_type = Some(if d.ifstat.is_none() { EdgeType::Indirect } else { EdgeType::Direct });
        // note that the successor is always indirect, cause if it were direct, the 'if' should have been wrapped in a sequence
      }
    }

    if ctx.has_any_successor(statement)? {
      // note that IFTYPE_IF always has a successor
      let fs = ctx.get_first_successor(statement)?;
      ifnode.successor_node = Some(Box::new(IfNode::leaf(ctx.edge(fs)?.destination)));
      ifnode.successor_type = Some(EdgeType::Indirect);
    }
    Ok(ifnode)
  }
}

fn if_data(ctx: &Ctx, stat: StatId) -> Result<&IfData> {
  let s = ctx.s(stat)?;
  s.as_if().ok_or_else(|| DecompError::class_cast(format!("{} is not an IfStatement", s)))
}

fn if_data_mut(ctx: &mut Ctx, stat: StatId) -> Result<&mut IfData> {
  ctx.sm(stat)?.as_if_mut().ok_or_else(|| DecompError::class_cast("not an IfStatement"))
}

fn if_edge(ctx: &Ctx, stat: StatId) -> Result<EdgeId> {
  if_data(ctx, stat)?.ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))
}

fn else_edge(ctx: &Ctx, stat: StatId) -> Result<EdgeId> {
  if_data(ctx, stat)?.elseedge.ok_or_else(|| DecompError::null("if statement without else edge"))
}

/// `IfStatement.getHeadexprent()`
pub fn head_exprent(ctx: &Ctx, stat: StatId) -> Result<ExprId> {
  if_data(ctx, stat)?.head.ok_or_else(|| DecompError::null("if statement without head expression"))
}

fn head_condition(ctx: &Ctx, stat: StatId) -> Result<ExprId> {
  if_::condition(ctx, head_exprent(ctx, stat)?)
}

fn set_head_condition(ctx: &mut Ctx, stat: StatId, cond: ExprId) -> Result<()> {
  let head = head_exprent(ctx, stat)?;
  if let Some(i) = ctx.em(head)?.as_if_mut() {
    i.condition = cond;
  }
  Ok(())
}

/// `stat.getFirst().getExprents().isEmpty()`
fn first_exprents_empty(ctx: &Ctx, stat: StatId) -> Result<bool> {
  let first = ctx.first(stat)?;
  match &ctx.s(first)?.exprents {
    Some(e) => Ok(e.is_empty()),
    None => Err(DecompError::null("first statement has no expression list")),
  }
}

/// `mergeAllIfs(root)`
pub fn merge_all_ifs(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  let res = merge_all_ifs_rec(ctx, root, &mut HashSet::new())?;
  if res {
    sequence_helper::condense_sequences(ctx, root)?;
  }
  Ok(res)
}

fn merge_all_ifs_rec(ctx: &mut Ctx, stat: StatId, set_reordered_ifs: &mut HashSet<i32>) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  if ctx.s(stat)?.exprents.is_none() {
    loop {
      let mut changed = false;

      for st in ctx.stats_of(stat)? {
        res |= merge_all_ifs_rec(ctx, st, set_reordered_ifs)?;

        // collapse composed if's
        if merge_ifs(ctx, st, set_reordered_ifs)? {
          changed = true;
          break;
        }
      }

      res |= changed;
      if !changed {
        break;
      }
    }
  }
  Ok(res)
}

/// `mergeIfs(statement, setReorderedIfs)`
pub fn merge_ifs(ctx: &mut Ctx, statement: StatId, set_reordered_ifs: &mut HashSet<i32>) -> Result<bool> {
  let t = ctx.s(statement)?.type_;
  if t != StatementType::If && t != StatementType::Sequence {
    return Ok(false);
  }

  let mut res = false;
  let mut guard = 0usize;

  'outer: loop {
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("if merging does not terminate"));
    }
    let lst: Vec<StatId> = if ctx.s(statement)?.type_ == StatementType::If { vec![statement] } else { ctx.stats_of(statement)?.into_vec() };

    let stsingle = lst.len() == 1;

    for stat in lst {
      if ctx.s(stat)?.type_ != StatementType::If {
        continue;
      }
      let rtnode = IfNode::build(ctx, stat, stsingle)?;

      if collapse_if_if(ctx, &rtnode)? {
        res = true;
        continue 'outer;
      }

      let sid = ctx.s(stat)?.id;
      if !set_reordered_ifs.contains(&sid) {
        if collapse_if_else(ctx, &rtnode)? {
          res = true;
          continue 'outer;
        }

        if collapse_else(ctx, &rtnode)? {
          res = true;
          continue 'outer;
        }

        if crate::fernflower::decompiler_context::get_option(crate::fernflower::extern_::preferences::TERNARY_CONDITIONS)
          && collapse_ternary(ctx, &rtnode)?
        {
          res = true;
          continue 'outer;
        }

        // TODO: This should maybe be moved (probably to reorderIf)
        if if_else_chain_denesting(ctx, &rtnode)? {
          res = true;
          continue 'outer;
        }
      }

      if reorder_if(ctx, stat)? {
        res = true;
        set_reordered_ifs.insert(sid);
        continue 'outer;
      }
    }

    return Ok(res);
  }
}

fn new_function2(ctx: &mut Ctx, t: FunctionType, a: ExprId, b: ExprId) -> ExprId {
  cons::new_function(ctx, t, vec![a, b], None)
}

fn negate(ctx: &mut Ctx, e: ExprId) -> ExprId {
  cons::new_function1(ctx, FunctionType::BoolNot, e, None)
}

/// if-if branch (&& operation)
fn collapse_if_if(ctx: &mut Ctx, rtnode: &IfNode) -> Result<bool> {
  if rtnode.inner_type != Some(EdgeType::Direct) {
    return Ok(false);
  }
  let ifbranch = rtnode.inner()?;
  let ifbranch_inner = match ifbranch.inner_node.as_deref() {
    Some(n) => n,
    None => return Ok(false), // make sure that ifBranch is an ifStatement
  };
  if rtnode.successor()?.value != ifbranch.successor()?.value {
    return Ok(false);
  }

  let ifparent = rtnode.value;
  let ifchild = ifbranch.value;
  let ifinner = ifbranch_inner.value;

  // Don't move $assertionsDisabled into the right hand side of if statements, which could create incorrect code.
  if !(first_exprents_empty(ctx, ifchild)? && !if_data(ctx, ifchild)?.has_ppmm) {
    return Ok(false);
  }
  let child_head = head_exprent(ctx, ifchild)?;
  if has_assert_field(ctx, child_head)? {
    return Ok(false);
  }

  let pe = if_edge(ctx, ifparent)?;
  ctx.edge_remove(pe)?;
  let cfs = ctx.get_first_successor(ifchild)?;
  ctx.edge_remove(cfs)?;
  let cid = ctx.s(ifchild)?.id;
  ctx.sm(ifparent)?.stats.remove_with_key(&cid);

  if ifbranch.inner_type == Some(EdgeType::Indirect) {
    // inner code is remote (goto B case)
    if_data_mut(ctx, ifparent)?.ifstat = None;

    let ifedge = if_edge(ctx, ifchild)?;
    let pfirst = ctx.first(ifparent)?;
    ctx.edge_change_source(ifedge, pfirst)?;

    if ctx.edge(ifedge)?.closure == Some(ifchild) {
      ctx.edge_mut(ifedge)?.closure = None;
    }

    if_data_mut(ctx, ifparent)?.ifedge = Some(ifedge);
  } else {
    // inner code is actually code (B case)
    let cie = if_edge(ctx, ifchild)?;
    ctx.edge_remove(cie)?;

    let pfirst = ctx.first(ifparent)?;
    let ifedge = ctx.add_new_successor(pfirst, StatEdge::new(TYPE_REGULAR, pfirst, ifinner))?;
    {
      let d = if_data_mut(ctx, ifparent)?;
      d.ifedge = Some(ifedge);
      d.ifstat = Some(ifinner);
    }

    let iid = ctx.s(ifinner)?.id;
    ctx.sm(ifparent)?.stats.add_with_key(ifinner, iid);
    ctx.sm(ifinner)?.parent = Some(ifparent);

    if ctx.has_any_successor(ifinner)? {
      let edge = ctx.get_first_successor(ifinner)?;
      if ctx.edge(edge)?.closure == Some(ifchild) {
        ctx.edge_mut(edge)?.closure = Some(ifparent);
      }
    }
  }

  // merge if conditions
  let statexpr = head_exprent(ctx, ifparent)?;
  let c1 = if_::condition(ctx, statexpr)?;
  let c2 = if_::condition(ctx, child_head)?;
  let f = new_function2(ctx, FunctionType::BooleanAnd, c1, c2);
  set_head_condition(ctx, ifparent, f)?;
  let b = ctx.e(child_head)?.bytecode.clone();
  ctx.em(statexpr)?.add_bytecode_offsets(b.as_ref());

  Ok(true)
}

/// if-else branch
fn collapse_if_else(ctx: &mut Ctx, rtnode: &IfNode) -> Result<bool> {
  if rtnode.inner_type != Some(EdgeType::Direct) {
    return Ok(false);
  }
  let ifbranch = rtnode.inner()?;
  let ifbranch_inner = match ifbranch.inner_node.as_deref() {
    Some(n) => n,
    None => return Ok(false), // make sure that ifBranch is an ifStatement
  };
  if rtnode.successor()?.value != ifbranch_inner.value {
    return Ok(false);
  }

  let ifparent = rtnode.value;
  let ifchild = ifbranch.value;

  if !first_exprents_empty(ctx, ifchild)? {
    return Ok(false);
  }

  let pe = if_edge(ctx, ifparent)?;
  ctx.edge_remove(pe)?;
  let ce = if_edge(ctx, ifchild)?;
  ctx.edge_remove(ce)?;
  let cid = ctx.s(ifchild)?.id;
  ctx.sm(ifparent)?.stats.remove_with_key(&cid);

  if_data_mut(ctx, ifparent)?.ifstat = None;

  let ifedge = ctx.get_first_successor(ifchild)?;
  let pfirst = ctx.first(ifparent)?;
  ctx.edge_change_source(ifedge, pfirst)?;
  if_data_mut(ctx, ifparent)?.ifedge = Some(ifedge);

  // merge if conditions
  let statexpr = head_exprent(ctx, ifparent)?;
  let child_head = head_exprent(ctx, ifchild)?;
  let c1 = if_::condition(ctx, statexpr)?;
  let c2 = if_::condition(ctx, child_head)?;
  let n2 = negate(ctx, c2);
  let f = new_function2(ctx, FunctionType::BooleanAnd, c1, n2);
  set_head_condition(ctx, ifparent, f)?;
  let b = ctx.e(child_head)?.bytecode.clone();
  ctx.em(statexpr)?.add_bytecode_offsets(b.as_ref());

  Ok(true)
}

fn collapse_else(ctx: &mut Ctx, rtnode: &IfNode) -> Result<bool> {
  if rtnode.successor_type != Some(EdgeType::Direct) {
    return Ok(false);
  }
  let elsebranch = rtnode.successor()?;
  let rt_inner_value = rtnode.inner()?.value;

  if let Some(else_inner) = elsebranch.inner_node.as_deref() {
    // make sure that elseBranch is an ifStatement
    let path = if elsebranch.successor()?.value == rt_inner_value {
      2
    } else if else_inner.value == rt_inner_value {
      1
    } else {
      0
    };

    if path > 0 {
      let firstif = rtnode.value;
      let secondif = elsebranch.value;
      let parent = ctx.s(firstif)?.parent.ok_or_else(|| DecompError::null("if statement without parent"))?;

      if first_exprents_empty(ctx, secondif)? {
        let fe = if_edge(ctx, firstif)?;
        ctx.edge_remove(fe)?;

        // remove first if
        ctx.remove_all_successors(firstif, secondif)?;

        for edge in ctx.get_all_predecessor_edges(firstif)? {
          let source = ctx.edge(edge)?.source;
          if !ctx.contains_statement_strict(firstif, source)? {
            ctx.edge_change_destination(edge, secondif)?;
          }
        }

        let fid = ctx.s(firstif)?.id;
        ctx.sm(parent)?.stats.remove_with_key(&fid);
        if ctx.s(parent)?.first == Some(firstif) {
          ctx.sm(parent)?.first = Some(secondif);
        }

        // merge if conditions
        let statexpr = head_exprent(ctx, secondif)?;
        let mut op0 = head_condition(ctx, firstif)?;
        if path == 2 {
          op0 = negate(ctx, op0);
        }
        let op1 = if_::condition(ctx, statexpr)?;
        let f = new_function2(ctx, if path == 1 { FunctionType::BooleanOr } else { FunctionType::BooleanAnd }, op0, op1);
        set_head_condition(ctx, secondif, f)?;

        if first_exprents_empty(ctx, secondif)? && !first_exprents_empty(ctx, firstif)? {
          // second is guranteed to be empty already
          let sfirst = ctx.first(secondif)?;
          let ffirst = ctx.first(firstif)?;
          ctx.replace_statement(secondif, sfirst, ffirst)?;
        }

        return Ok(true);
      }
    }
  } else if let Some(else_succ) = elsebranch.successor_node.as_deref() {
    // else branch is not an if statement, but is direct
    if else_succ.value == rt_inner_value {
      let firstif = rtnode.value;
      let second = elsebranch.value;

      ctx.remove_all_successors(firstif, second)?;

      for edge in ctx.get_all_successor_edges(second)? {
        ctx.edge_change_source(edge, firstif)?;
      }

      let ifedge = if_edge(ctx, firstif)?;
      ctx.edge_remove(ifedge)?;

      let (itype, idest, iclosure) = {
        let e = ctx.edge(ifedge)?;
        (e.type_, e.destination, e.closure)
      };
      ctx.add_new_successor(second, StatEdge::with_closure(itype, second, idest, iclosure))?;

      let ffirst = ctx.first(firstif)?;
      let newifedge = ctx.add_new_successor(ffirst, StatEdge::new(TYPE_REGULAR, ffirst, second))?;
      {
        let d = if_data_mut(ctx, firstif)?;
        d.ifedge = Some(newifedge);
        d.ifstat = Some(second);
      }

      let sid = ctx.s(second)?.id;
      ctx.sm(firstif)?.stats.add_with_key(second, sid);
      ctx.sm(second)?.parent = Some(firstif);

      let fparent = ctx.s(firstif)?.parent.ok_or_else(|| DecompError::null("if statement without parent"))?;
      ctx.sm(fparent)?.stats.remove_with_key(&sid);

      // negate the if condition
      let c = head_condition(ctx, firstif)?;
      let n = negate(ctx, c);
      set_head_condition(ctx, firstif, n)?;

      return Ok(true);
    }
  }
  Ok(false)
}

/// `if (cond1) { if (cond2) goto A; goto B } else { if (cond3) goto A; goto B }` into
/// `if (cond1 ? cond2 : cond3) goto A; goto B`
fn collapse_ternary(ctx: &mut Ctx, rtnode: &IfNode) -> Result<bool> {
  if !(rtnode.inner_type == Some(EdgeType::Direct) && rtnode.successor_type == Some(EdgeType::Else)) {
    return Ok(false);
  }
  let if_branch = rtnode.inner()?;
  let else_branch = rtnode.successor()?;

  let all_indirect = if_branch.inner_type == Some(EdgeType::Indirect)
    && if_branch.successor_type == Some(EdgeType::Indirect)
    && else_branch.inner_type == Some(EdgeType::Indirect)
    && else_branch.successor_type == Some(EdgeType::Indirect);
  if !(all_indirect && first_exprents_empty(ctx, if_branch.value)? && first_exprents_empty(ctx, else_branch.value)?) {
    return Ok(false);
  }

  let (ii, is) = (if_branch.inner()?.value, if_branch.successor()?.value);
  let (ei, es) = (else_branch.inner()?.value, else_branch.successor()?.value);
  let inverted = if ii == ei && is == es {
    false
  } else if ii == es && is == ei {
    true
  } else {
    return Ok(false);
  };

  let main_if = rtnode.value;
  let first_if = if_branch.value;
  let second_if = else_branch.value;

  // remove first if
  let fid = ctx.s(first_if)?.id;
  ctx.sm(main_if)?.stats.remove_with_key(&fid);
  let mie = if_edge(ctx, main_if)?;
  ctx.edge_remove(mie)?;
  if_data_mut(ctx, main_if)?.ifstat = None;

  // remove second if
  let sid = ctx.s(second_if)?.id;
  ctx.sm(main_if)?.stats.remove_with_key(&sid);
  let mee = else_edge(ctx, main_if)?;
  ctx.edge_remove(mee)?;
  if_data_mut(ctx, main_if)?.elsestat = None;

  // remove unused first if's edges
  let fie = if_edge(ctx, first_if)?;
  ctx.edge_remove(fie)?;
  let ffs = ctx.get_first_successor(first_if)?;
  ctx.edge_remove(ffs)?;

  // move second if jump to main if
  let sie = if_edge(ctx, second_if)?;
  if_data_mut(ctx, main_if)?.ifedge = Some(sie);
  let mfirst = ctx.first(main_if)?;
  ctx.edge_change_source(sie, mfirst)?;

  // remove (weird?) if else successor, produced by dom parsing
  // TODO: remove when dom parsing is fixed
  if ctx.has_any_successor(main_if)? {
    let mfs = ctx.get_first_successor(main_if)?;
    ctx.edge_remove(mfs)?;
  }

  // Check for closure, remove it
  let sfs = ctx.get_first_successor(second_if)?;
  if ctx.edge(sfs)?.closure == Some(second_if) {
    ctx.edge_remove_closure(sfs)?;
  }

  // move second's successor to be the if's successor
  ctx.edge_change_source(sfs, main_if)?;
  let mfs = ctx.get_first_successor(main_if)?;
  if ctx.edge(mfs)?.closure == Some(main_if) {
    // TODO: always removing causes some <unknownclosure> bugs, while not removing causes issues with invalid closure validations
    if ctx.edge(mfs)?.source != main_if {
      ctx.edge_remove_closure(mfs)?;
    }
    ctx.edge_change_type(mfs, TYPE_REGULAR)?;
  }

  // mark the if as an if and not an if else
  {
    let d = if_data_mut(ctx, main_if)?;
    d.iftype = IFTYPE_IF;
    d.elseedge = None;
  }

  // merge if conditions
  let c0 = head_condition(ctx, main_if)?;
  let mut c1 = head_condition(ctx, first_if)?;
  if inverted {
    c1 = negate(ctx, c1);
  }
  let c2 = head_condition(ctx, second_if)?;
  let f = cons::new_function(ctx, FunctionType::Ternary, vec![c0, c1, c2], None);
  set_head_condition(ctx, main_if, f)?;
  Ok(true)
}

/// `if (condA) { if (condB) X else Y; goto end } Z end` into
/// `if (!condA) Z else { if (condB) X else Y }`
fn if_else_chain_denesting(ctx: &mut Ctx, rtnode: &IfNode) -> Result<bool> {
  if !(rtnode.inner_type == Some(EdgeType::Direct) && rtnode.successor_type != Some(EdgeType::Else)) {
    return Ok(false);
  }
  let outer_if = rtnode.value;
  let parent = match ctx.s(outer_if)?.parent {
    Some(p) if ctx.s(p)?.type_ == StatementType::Sequence => p,
    _ => return Ok(false),
  };
  let nested_stat = rtnode.inner()?.value;

  // check that statements Y and Z (see above) jump to end
  let ifdirect = has_direct_end_edge(ctx, nested_stat, parent)?;
  let plast = *ctx.s(parent)?.stats.get_last()?;
  let elsedirect = has_direct_end_edge(ctx, plast, parent)?;
  if !(ifdirect && elsedirect) {
    return Ok(false);
  }

  // check there is a nested if statement that doesn't have any exprents before it, and that statement X jumps to end
  let nested_if = first_if_of(ctx, nested_stat)?;
  let nested_ok = match nested_if {
    Some(ni) => {
      first_exprents_empty(ctx, ni)?
        && match if_data(ctx, ni)?.ifstat {
          Some(ifs) => has_direct_end_edge(ctx, ifs, parent)?,
          None => false,
        }
    }
    None => false,
  };
  if !nested_ok {
    return Ok(false);
  }

  // check that statement Z is not an if statement (without exprents before it)
  let successors = ctx.get_all_successor_edges(outer_if)?;
  let next_stat = match successors.first() {
    Some(e) if ctx.edge(*e)?.type_ == TYPE_REGULAR => Some(ctx.edge(*e)?.destination),
    _ => None,
  };
  let next_stat = match next_stat {
    Some(n) => n,
    None => return Ok(false),
  };
  let next_if_ok = match first_if_of(ctx, next_stat)? {
    None => true,
    Some(nif) => !first_exprents_empty(ctx, nif)?,
  };
  if next_if_ok {
    // negate the condition and swap the branches
    let c = head_condition(ctx, outer_if)?;
    let n = negate(ctx, c);
    set_head_condition(ctx, outer_if, n)?;
    swap_branches(ctx, outer_if, false, parent)?;
    return Ok(true);
  }
  Ok(false)
}

/// The statement itself if it is an if statement, or the first statement of a sequence if
/// that is an if statement.
fn first_if_of(ctx: &Ctx, stat: StatId) -> Result<Option<StatId>> {
  let s = ctx.s(stat)?;
  if s.type_ == StatementType::If {
    return Ok(Some(stat));
  }
  if s.type_ == StatementType::Sequence {
    if let Some(f) = s.first {
      if ctx.s(f)?.type_ == StatementType::If {
        return Ok(Some(f));
      }
    }
  }
  Ok(None)
}

// FIXME: rewrite the entire method!!! keep in mind finally exits!!
fn reorder_if(ctx: &mut Ctx, ifstat: StatId) -> Result<bool> {
  if if_data(ctx, ifstat)?.iftype == IFTYPE_IFELSE {
    return Ok(false);
  }

  let mut noifstat = false;
  let mut ifdirectpath = false;
  let mut elsedirectpath = false;

  let parent = ctx.s(ifstat)?.parent.ok_or_else(|| DecompError::null("if statement without parent"))?;
  let parent_is_seq = ctx.s(parent)?.type_ == StatementType::Sequence;
  let from = if parent_is_seq { parent } else { ifstat };

  let next = get_next_statement(ctx, from)?;

  let ifdirect = match if_data(ctx, ifstat)?.ifstat {
    None => {
      noifstat = true;
      let ie = if_edge(ctx, ifstat)?;
      let (t, d) = {
        let e = ctx.edge(ie)?;
        (e.type_, e.destination)
      };
      t == TYPE_FINALLYEXIT || merge_helper::is_direct_path(ctx, from, d)?
    }
    Some(ifs) => {
      let lst_succs = ctx.get_all_successor_edges(ifs)?;
      let first_is_fe = match lst_succs.first() {
        Some(e) => ctx.edge(*e)?.type_ == TYPE_FINALLYEXIT,
        None => false,
      };
      first_is_fe || has_direct_end_edge(ctx, ifs, from)?
    }
  };

  let last = if parent_is_seq { *ctx.s(parent)?.stats.get_last()? } else { ifstat };
  let noelsestat = last == ifstat;

  let last_succs = ctx.get_all_successor_edges(last)?;
  let last_first_fe = match last_succs.first() {
    Some(e) => ctx.edge(*e)?.type_ == TYPE_FINALLYEXIT,
    None => false,
  };
  let elsedirect = last_first_fe || has_direct_end_edge(ctx, last, from)?;

  let successors = ctx.get_all_successor_edges(ifstat)?;
  let first_succ = match successors.first() {
    Some(e) => *e,
    // Can't have no successors- something went wrong horribly somewhere!
    None => return Err(DecompError::illegal_state(format!("If statement {} has no successors!", ctx.s(ifstat)?))),
  };

  if !noelsestat {
    let d = ctx.edge(first_succ)?.destination;
    if exists_path(ctx, ifstat, d)? {
      return Ok(false);
    }
  }

  if !ifdirect && !noifstat {
    ifdirectpath = exists_path(ctx, ifstat, next)?;
  }

  if !elsedirect && !noelsestat {
    let stats = ctx.stats_of(parent)?;
    for sttemp in stats.iter().rev() {
      if *sttemp == ifstat {
        break;
      } else if exists_path(ctx, *sttemp, next)? {
        elsedirectpath = true;
        break;
      }
    }
  }

  if (ifdirect || ifdirectpath) && (elsedirect || elsedirectpath) && !noifstat && !noelsestat {
    // if - then - else
    let sequence = parent;

    // build and cut the new else statement
    let mut lst: Vec<StatId> = Vec::new();
    for sttemp in ctx.stats_of(sequence)?.iter().rev() {
      if *sttemp == ifstat {
        break;
      }
      lst.insert(0, *sttemp);
    }

    let stelse = if lst.len() == 1 {
      *lst.first().ok_or_else(|| DecompError::index("empty else"))?
    } else {
      let s = ctx.new_sequence(&lst)?;
      ctx.set_all_parent(s)?;
      s
    };

    let fs = ctx.get_first_successor(ifstat)?;
    ctx.remove_successor(ifstat, fs)?;
    for st in &lst {
      let id = ctx.s(*st)?.id;
      ctx.sm(sequence)?.stats.remove_with_key(&id);
    }

    let ifirst = ctx.first(ifstat)?;
    let elseedge = ctx.add_new_successor(ifirst, StatEdge::new(TYPE_REGULAR, ifirst, stelse))?;
    {
      let d = if_data_mut(ctx, ifstat)?;
      d.elsestat = Some(stelse);
      d.elseedge = Some(elseedge);
    }

    let eid = ctx.s(stelse)?.id;
    ctx.sm(ifstat)?.stats.add_with_key(stelse, eid);
    ctx.sm(stelse)?.parent = Some(ifstat);

    if_data_mut(ctx, ifstat)?.iftype = IFTYPE_IFELSE;
  } else if ifdirect && (!elsedirect || (noifstat && !noelsestat)) && !ctx.get_all_successor_edges(ifstat)?.is_empty() {
    // if - then
    // negate the if condition
    let c = head_condition(ctx, ifstat)?;
    let n = negate(ctx, c);
    set_head_condition(ctx, ifstat, n)?;

    if noelsestat {
      let ifedge = if_edge(ctx, ifstat)?;
      let elseedge = ctx.get_first_successor(ifstat)?;
      let ifirst = ctx.first(ifstat)?;

      if noifstat {
        ctx.remove_successor(ifirst, ifedge)?;
        ctx.remove_successor(ifstat, elseedge)?;

        ctx.edge_mut(ifedge)?.source = ifstat;
        ctx.edge_mut(elseedge)?.source = ifirst;

        ctx.add_successor(ifstat, ifedge)?;
        ctx.add_successor(ifirst, elseedge)?;

        if_data_mut(ctx, ifstat)?.ifedge = Some(elseedge);
      } else {
        let ifbranch = if_data(ctx, ifstat)?.ifstat.ok_or_else(|| DecompError::null("missing if branch"))?;
        let newseq = ctx.new_sequence(&[ifstat, ifbranch])?;

        ctx.remove_successor(ifirst, ifedge)?;
        let bid = ctx.s(ifbranch)?.id;
        ctx.sm(ifstat)?.stats.remove_with_key(&bid);
        if_data_mut(ctx, ifstat)?.ifstat = None;

        ctx.remove_successor(ifstat, elseedge)?;
        ctx.edge_mut(elseedge)?.source = ifirst;
        ctx.add_successor(ifirst, elseedge)?;

        if_data_mut(ctx, ifstat)?.ifedge = Some(elseedge);

        let iparent = ctx.s(ifstat)?.parent.ok_or_else(|| DecompError::null("if statement without parent"))?;
        ctx.replace_statement(iparent, ifstat, newseq)?;
        ctx.set_all_parent(newseq)?;

        ctx.add_new_successor(ifstat, StatEdge::new(TYPE_REGULAR, ifstat, ifbranch))?;
      }
    } else {
      swap_branches(ctx, ifstat, noifstat, parent)?;
    }
  } else {
    return Ok(false);
  }

  Ok(true)
}

fn swap_branches(ctx: &mut Ctx, ifstat: StatId, noifstat: bool, parent: StatId) -> Result<()> {
  // build and cut the new else statement
  let mut lst: Vec<StatId> = Vec::new();
  for sttemp in ctx.stats_of(parent)?.iter().rev() {
    if *sttemp == ifstat {
      break;
    }
    lst.insert(0, *sttemp);
  }

  let stelse = if lst.len() == 1 {
    *lst.first().ok_or_else(|| DecompError::index("empty else"))?
  } else {
    let s = ctx.new_sequence(&lst)?;
    ctx.set_all_parent(s)?;
    s
  };

  let fs = ctx.get_first_successor(ifstat)?;
  ctx.remove_successor(ifstat, fs)?;
  for st in &lst {
    let id = ctx.s(*st)?.id;
    ctx.sm(parent)?.stats.remove_with_key(&id);
  }

  let ifirst = ctx.first(ifstat)?;
  if noifstat {
    let ifedge = if_edge(ctx, ifstat)?;
    ctx.remove_successor(ifirst, ifedge)?;
    ctx.edge_mut(ifedge)?.source = ifstat;
    ctx.add_successor(ifstat, ifedge)?;
  } else {
    let ifbranch = if_data(ctx, ifstat)?.ifstat.ok_or_else(|| DecompError::null("missing if branch"))?;
    let ie = if_edge(ctx, ifstat)?;
    ctx.remove_successor(ifirst, ie)?;
    let bid = ctx.s(ifbranch)?.id;
    ctx.sm(ifstat)?.stats.remove_with_key(&bid);

    ctx.add_new_successor(ifstat, StatEdge::new(TYPE_REGULAR, ifstat, ifbranch))?;

    ctx.sm(parent)?.stats.add_with_key(ifbranch, bid);
    ctx.sm(ifbranch)?.parent = Some(parent);
  }

  let newifedge = ctx.add_new_successor(ifirst, StatEdge::new(TYPE_REGULAR, ifirst, stelse))?;
  {
    let d = if_data_mut(ctx, ifstat)?;
    d.ifstat = Some(stelse);
    d.ifedge = Some(newifedge);
  }

  let eid = ctx.s(stelse)?.id;
  ctx.sm(ifstat)?.stats.add_with_key(stelse, eid);
  ctx.sm(stelse)?.parent = Some(ifstat);
  Ok(())
}

fn has_direct_end_edge(ctx: &Ctx, stat: StatId, from: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  for edge in ctx.get_all_successor_edges(stat)? {
    if merge_helper::is_direct_path(ctx, from, ctx.edge(edge)?.destination)? {
      return Ok(true);
    }
  }

  let s = ctx.s(stat)?;
  if s.exprents.is_none() {
    match &s.kind {
      StatKind::Sequence => {
        let last = *s.stats.get_last()?;
        return has_direct_end_edge(ctx, last, from);
      }
      StatKind::CatchAll(_) | StatKind::TryCatch(_) | StatKind::Switch(_) => {
        for st in s.stats.to_vec() {
          if has_direct_end_edge(ctx, st, from)? {
            return Ok(true);
          }
        }
      }
      StatKind::If(d) => {
        if d.iftype == IFTYPE_IFELSE {
          let ifs = d.ifstat.ok_or_else(|| DecompError::null("missing if branch"))?;
          let els = d.elsestat.ok_or_else(|| DecompError::null("missing else branch"))?;
          return Ok(has_direct_end_edge(ctx, ifs, from)? || has_direct_end_edge(ctx, els, from)?);
        }
      }
      StatKind::Synchronized(_) => {
        let body = *s.stats.at(1)?;
        return has_direct_end_edge(ctx, body, from);
      }
      _ => {}
    }
  }
  Ok(false)
}

fn get_next_statement(ctx: &Ctx, stat: StatId) -> Result<StatId> {
  let mut stat = stat;
  let mut guard = 0usize;
  loop {
    let parent = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
    match &ctx.s(parent)?.kind {
      StatKind::Root(r) => return Ok(r.dummy_exit),
      StatKind::Do(_) => return Ok(parent),
      StatKind::Sequence => {
        let stats = ctx.stats_of(parent)?;
        if stats.last() != Some(&stat) {
          for i in (0..stats.len()).rev() {
            if stats.get(i) == Some(&stat) {
              return stats.get(i + 1).copied().ok_or_else(|| DecompError::index("sequence index"));
            }
          }
        }
      }
      _ => {}
    }
    stat = parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
}

fn exists_path(ctx: &Ctx, from: StatId, to: StatId) -> Result<bool> {
  for edge in ctx.get_all_predecessor_edges(to)? {
    if ctx.contains_statement_strict(from, ctx.edge(edge)?.source)? {
      return Ok(true);
    }
  }
  Ok(false)
}

/// `prettifyIfs(stat)`: makes if/else statements that unconditionally return more pleasing
/// to read.
pub fn prettify_ifs(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut changed = false;
  for st in ctx.stats_of(stat)? {
    // Don't bother inside switches
    if ctx.s(st)?.type_ == StatementType::Switch {
      continue;
    }

    prettify_ifs(ctx, st)?;

    if ctx.s(st)?.type_ == StatementType::If {
      changed |= prettify_if(ctx, st)?;
    }
  }
  Ok(changed)
}

fn prettify_if(ctx: &mut Ctx, if_st: StatId) -> Result<bool> {
  let (iftype, pattern_matched, if_stat, else_stat) = {
    let d = if_data(ctx, if_st)?;
    (d.iftype, d.pattern_matched, d.ifstat, d.elsestat)
  };
  if iftype != IFTYPE_IFELSE || pattern_matched {
    return Ok(false);
  }
  let if_stat = match if_stat {
    Some(s) if is_exit(ctx, s)? => s,
    _ => return Ok(false),
  };
  let else_stat = else_stat.ok_or_else(|| DecompError::null("missing else branch"))?;

  // If the inside of the if is only one return/throw, be more aggressive in reordering
  let if_len = ctx.s(if_stat)?.exprents.as_ref().map(|e| e.len()).unwrap_or(0);
  let else_len = ctx.s(else_stat)?.exprents.as_ref().map(|e| e.len());
  let force = if_len == 1 && else_len.map(|l| l > 1).unwrap_or(false);
  if !force {
    if is_exit(ctx, else_stat)? {
      return Ok(false);
    }
    if let Some(ed) = ctx.s(else_stat)?.as_if() {
      if let Some(eifs) = ed.ifstat {
        if is_exit(ctx, eifs)? {
          return Ok(false);
        }
      }
    }
  }

  if_data_mut(ctx, if_st)?.iftype = IFTYPE_IF;
  let seq = ctx.new_sequence(&[if_st, else_stat])?;

  let else_edge = else_edge(ctx, if_st)?;
  let eid = ctx.s(else_stat)?.id;
  ctx.sm(if_st)?.stats.remove_with_key(&eid);

  {
    let d = if_data_mut(ctx, if_st)?;
    d.elsestat = None;
    d.elseedge = None;
  }
  ctx.replace_with(if_st, seq)?;
  ctx.edge_change_source(else_edge, if_st)?;
  ctx.set_all_parent(seq)?;
  Ok(true)
}

fn is_exit(ctx: &Ctx, stat: StatId) -> Result<bool> {
  if !ctx.has_any_direct_successor(stat)? {
    return Ok(false);
  }
  let suc = ctx.get_first_direct_successor(stat)?;
  let (t, d) = {
    let e = ctx.edge(suc)?;
    (e.type_, e.destination)
  };
  if !(t == TYPE_BREAK && ctx.s(d)?.type_ == StatementType::DummyExit) {
    return Ok(false);
  }

  let s = ctx.s(stat)?;
  if s.type_ != StatementType::BasicBlock {
    return Ok(false);
  }
  match &s.exprents {
    Some(e) => match e.last() {
      Some(last) => Ok(matches!(ctx.e(*last)?.kind, ExprKind::Exit(_))),
      None => Ok(false),
    },
    None => Err(DecompError::null("basic block without expressions")),
  }
}

fn has_assert_field(ctx: &mut Ctx, expr: ExprId) -> Result<bool> {
  let wrapper = assert_processor::get_holding_class(ctx)?;
  let (field, class_name) = {
    let w = ctx.wrapper(wrapper)?;
    let prop = w.get_method_properties("<clinit>", "()V");
    match prop.and_then(|p| p.assert_field.clone()) {
      Some(f) => (f, w.class_struct.qualified_name.clone()),
      None => return Ok(false),
    }
  };

  for ex in ops::get_all_exprents_self(ctx, expr, true)? {
    if let Some(f) = ctx.e(ex)?.as_field() {
      if f.name == field.name && f.classname == class_name {
        return Ok(true);
      }
    }
  }
  Ok(false)
}
