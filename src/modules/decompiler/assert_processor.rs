//! Port of `AssertProcessor`: rebuilds `assert` statements.

use crate::code::code_constants::ACC_INTERFACE;
use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId, WrapperId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::{if_, ops, ExitType, FunctionType};
use crate::modules::decompiler::if_helper::head_exprent;
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK, TYPE_REGULAR};
use crate::modules::decompiler::stats::{StatementType, IFTYPE_IFELSE};
use crate::structs::gen::var_type::{CodeType, VarType};
use crate::util::depth;
use crate::util::interpreter_util::make_unique_key;

/// `buildAssertions(root)`
pub fn build_assertions(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  if !decompiler_context::get_option(prefs::DECOMPILE_ASSERTIONS) {
    return Ok(false);
  }

  let wrapper = get_holding_class(ctx)?;
  let (key, class_name) = {
    let w = ctx.wrapper(wrapper)?;
    match w.get_method_properties("<clinit>", "()V").and_then(|p| p.assert_field.clone()) {
      Some(f) => (make_unique_key(&f.name, &f.descriptor), w.class_struct.qualified_name.clone()),
      None => return Ok(false),
    }
  };

  let mut res = false;
  // For interface static initializers, remove empty ifs
  let is_clinit = ctx.s(root)?.as_root().map(|r| r.mt.name == "<clinit>").unwrap_or(false);
  if is_clinit {
    res |= clean_interface_static_initializer(ctx, root, &class_name, &key)?;
  }

  res |= replace_assertions(ctx, root, &class_name, &key)?;

  if res {
    sequence_helper::condense_sequences(ctx, root)?;
    return Ok(true);
  }
  Ok(false)
}

/// `getHoldingClass()`
pub fn get_holding_class(ctx: &Ctx) -> Result<WrapperId> {
  let wrapper = ctx.cur.wrapper.ok_or_else(|| DecompError::null("no current class wrapper"))?;

  if ctx.wrapper(wrapper)?.class_struct.has_modifier(ACC_INTERFACE) {
    let mut node = ctx.cur.node.ok_or_else(|| DecompError::null("no current class node"))?;
    let mut guard = 0usize;
    while ctx.node(node)?.type_ != NodeType::Root {
      node = ctx.node(node)?.parent.ok_or_else(|| DecompError::null("class node without parent"))?;
      guard += 1;
      if guard > ctx.nodes.len() + 1 {
        return Err(DecompError::illegal_state("cyclic class nodes"));
      }
    }

    for nd in ctx.node(node)?.nested.clone() {
      if let Some(w) = ctx.node_wrapper(nd)? {
        let wr = ctx.wrapper(w)?;
        if wr.class_struct.is_synthetic() {
          if let Some(props) = wr.get_method_properties("<clinit>", "()V") {
            if props.assert_field.is_some() {
              return Ok(w);
            }
          }
        }
      }
    }
  }
  Ok(wrapper)
}

fn is_zero_const(ctx: &Ctx, e: ExprId) -> Result<bool> {
  match ctx.e(e)?.as_const() {
    Some(c) if !matches!(c.value, crate::structs::consts::ConstValue::None) => Ok(c.int_value()? == 0),
    _ => Ok(false),
  }
}

fn clean_interface_static_initializer(ctx: &mut Ctx, stat: StatId, class_name: &str, key: &str) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;
  for st in ctx.stats_of(stat)? {
    res |= clean_interface_static_initializer(ctx, st, class_name, key)?;
  }

  if let Some(d) = ctx.s(stat)?.as_if() {
    if d.ifstat.is_none() {
      let condition = if_::condition(ctx, head_exprent(ctx, stat)?)?;
      // check for "<field> != false"
      if let Some(func) = ctx.e(condition)?.as_function() {
        if func.func_type == FunctionType::Ne {
          let op0 = func.operand(0)?;
          let op1 = func.operand(1)?;
          let field_ok = match ctx.e(op0)?.as_field() {
            Some(field) => class_name == field.classname && key == make_unique_key(&field.name, &field.descriptor.descriptor_string),
            None => false,
          };
          if field_ok && is_zero_const(ctx, op1)? {
            ctx.replace_with_empty(stat)?;
            res = true;
          }
        }
      }
    }
  }
  Ok(res)
}

fn replace_assertions(ctx: &mut Ctx, statement: StatId, classname: &str, key: &str) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  for st in ctx.stats_of(statement)? {
    res |= replace_assertions(ctx, st, classname, key)?;
  }

  let mut replaced = true;
  let mut guard = 0usize;
  while replaced {
    replaced = false;

    for st in ctx.stats_of(statement)? {
      // The parent will be set to null if no further processing is needed.
      if ctx.s(st)?.type_ == StatementType::If && ctx.s(st)?.parent.is_some() && replace_assertion(ctx, statement, st, classname, key)? {
        replaced = true;
        break;
      }
    }

    res |= replaced;
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("assertion replacement does not terminate"));
    }
  }
  Ok(res)
}

struct AssertResult {
  exprent: Option<ExprId>,
  valid: bool,
  replace_parent: bool,
  negate: bool,
  assignment: bool,
}

impl AssertResult {
  fn new(exprent: Option<ExprId>, valid: bool) -> Self {
    AssertResult { exprent, valid, replace_parent: false, negate: true, assignment: false }
  }
}

fn replace_assertion(ctx: &mut Ctx, parent: StatId, stat: StatId, classname: &str, key: &str) -> Result<bool> {
  let mut throw_in_if = true;
  let (d_ifstat, d_elsestat, d_ifedge, d_elseedge, iftype) = {
    let d = ctx.s(stat)?.as_if().ok_or_else(|| DecompError::class_cast("not an IfStatement"))?;
    (d.ifstat, d.elsestat, d.ifedge, d.elseedge, d.iftype)
  };
  let mut ifstat = d_ifstat;
  // Since we're early on in processing, the bodies of the if statement may not be inlined yet, so we need to follow break edges.
  if ifstat.is_none() {
    let ie = d_ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))?;
    if ctx.edge(ie)?.type_ == TYPE_BREAK {
      ifstat = Some(ctx.edge(ie)?.destination);
    }
  }
  let mut throw_error = is_assertion_error(ctx, ifstat)?;

  if throw_error.is_none() {
    // check else:
    throw_error = is_assertion_error(ctx, d_elsestat)?;
    if throw_error.is_none() {
      return Ok(false);
    }
    throw_in_if = false;
    ifstat = d_elsestat;
  }
  let throw_error = throw_error.ok_or_else(|| DecompError::null("assertion error"))?;
  let ifstat = ifstat.ok_or_else(|| DecompError::null("missing throw statement"))?;

  let cond = if_::condition(ctx, head_exprent(ctx, stat)?)?;
  let cond_copy = ops::copy(ctx, cond)?;
  let res = get_assertion_exprent(ctx, stat, cond_copy, classname, key, throw_in_if)?;
  if !res.valid {
    return Ok(false);
  }

  let mut lst_params: Vec<Option<ExprId>> = Vec::new();

  let mut ascond: Option<ExprId> = None;
  if let Some(e) = res.exprent {
    ascond = Some(if res.negate {
      let bc = ctx.e(throw_error)?.bytecode.clone();
      cons::new_function1(ctx, FunctionType::BoolNot, e, bc.as_ref())
    } else {
      e
    });
  }

  lst_params.push(ascond);
  let err_params = ctx.e(throw_error)?.as_invocation().map(|i| i.lst_parameters.clone()).unwrap_or_default();
  if let Some(p) = err_params.first() {
    lst_params.push(Some(*p));
  }

  let asexpr = cons::new_assert(ctx, lst_params);

  let mut newstat = ctx.create_basic_block()?;
  let block = newstat;
  ctx.sm(newstat)?.exprents = Some(vec![asexpr]);

  let first = ctx.first(stat)?;
  let first_has_exprs = matches!(&ctx.s(first)?.exprents, Some(e) if !e.is_empty());

  if iftype == IFTYPE_IFELSE || (!res.assignment && first_has_exprs) {
    if let Some(ie) = d_ifedge {
      ctx.remove_successor(first, ie)?;
    }
    if let Some(ee) = d_elseedge {
      ctx.remove_successor(first, ee)?;
    }

    let mut lst_statements = Vec::new();
    if first_has_exprs {
      lst_statements.push(first);
    }

    lst_statements.push(newstat);
    if iftype == IFTYPE_IFELSE {
      let other = if throw_in_if { d_elsestat } else { d_ifstat };
      lst_statements.push(other.ok_or_else(|| DecompError::null("missing branch"))?);
    }

    let sequence = ctx.new_sequence(&lst_statements)?;
    ctx.set_all_parent(sequence)?;

    let seq_stats = ctx.stats_of(sequence)?;
    for i in 0..seq_stats.len().saturating_sub(1) {
      let a = *seq_stats.get(i).ok_or_else(|| DecompError::index("sequence index"))?;
      let b = *seq_stats.get(i + 1).ok_or_else(|| DecompError::index("sequence index"))?;
      ctx.add_new_successor(a, StatEdge::new(TYPE_REGULAR, a, b))?;
    }

    if iftype == IFTYPE_IFELSE || !throw_in_if {
      let stmts = if throw_in_if { d_elsestat } else { d_ifstat };
      let stmts = stmts.ok_or_else(|| DecompError::null("missing branch"))?;
      let lst_succs = ctx.get_all_successor_edges(stmts)?;
      if let Some(endedge) = lst_succs.first() {
        if ctx.edge(*endedge)?.closure == Some(stat) {
          ctx.add_labeled_edge(sequence, *endedge)?;
        }
      }
    }

    newstat = sequence;
  }

  // Remove the break->exit edges created by the throw in the if body
  for edge in ctx.get_all_successor_edges(ifstat)? {
    ctx.edge_remove(edge)?;
  }

  // Move all break edges on the if statement onto the new block (rather than any constructed sequence)
  for edge in ctx.get_all_successor_edges(stat)? {
    if ctx.edge(edge)?.type_ == TYPE_BREAK {
      ctx.edge_change_source(edge, block)?;
    }
  }

  let defs = ctx.s(stat)?.var_definitions.clone();
  ctx.sm(newstat)?.var_definitions.extend(defs);

  // For assignment asserts, do some more processing to properly replace the two ifs with the single assert.
  if res.assignment {
    for edge in ctx.get_all_successor_edges(stat)? {
      ctx.edge_remove(edge)?;
    }
    ctx.sm(stat)?.parent = None;
    ctx.replace_with(parent, newstat)?;
  } else {
    ctx.replace_statement(parent, stat, newstat)?;
  }

  if res.replace_parent {
    let mut parent = parent;
    let pp = ctx.s(parent)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
    let bh = ctx.get_basichead(pp)?;
    let bh_has = matches!(&ctx.s(bh)?.exprents, Some(e) if !e.is_empty());
    if bh_has {
      let p_parent = pp;
      parent = ctx.new_sequence(&[bh, parent])?;
      ctx.sm(parent)?.parent = Some(p_parent);
    }
    let pp = ctx.s(parent)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
    ctx.replace_with(pp, parent)?;
  }

  Ok(true)
}

fn is_assertion_error(ctx: &Ctx, stat: Option<StatId>) -> Result<Option<ExprId>> {
  let stat = match stat {
    Some(s) => s,
    None => return Ok(None),
  };
  let exprs = match &ctx.s(stat)?.exprents {
    Some(e) if e.len() == 1 => e.clone(),
    _ => return Ok(None),
  };
  let expr = *exprs.first().ok_or_else(|| DecompError::index("expression"))?;

  if let Some(ex) = ctx.e(expr)?.as_exit() {
    if ex.exit_type == ExitType::Throw {
      if let Some(v) = ex.value {
        if let Some(n) = ctx.e(v)?.as_new() {
          let assertion_error = VarType::new(CodeType::Object, 0, Some("java/lang/AssertionError"));
          if n.new_type == assertion_error && n.constructor.is_some() {
            return Ok(n.constructor);
          }
        }
      }
    }
  }
  Ok(None)
}

fn get_assertion_exprent(ctx: &mut Ctx, stat: StatId, exprent: ExprId, classname: &str, key: &str, throw_in_if: bool) -> Result<AssertResult> {
  let _g = depth::guard()?;
  let mut exprent = exprent;
  if let Some(fexpr) = ctx.e(exprent)?.as_function().cloned() {
    if !throw_in_if {
      // Check for single wrapped bool not
      if fexpr.func_type == FunctionType::BoolNot {
        exprent = fexpr.operand(0)?;
      }
    } else if fexpr.func_type == FunctionType::BoolNot {
      // Check for double wrapped bool not
      if let Some(func) = ctx.e(fexpr.operand(0)?)?.as_function() {
        if func.func_type == FunctionType::BoolNot {
          let inner = func.operand(0)?;
          if ctx.e(inner)?.as_function().is_some() {
            exprent = inner;
          }
        }
      }
    }

    let fexpr = ctx.e(exprent)?.as_function().cloned().ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))?;
    if fexpr.func_type == FunctionType::BooleanAnd {
      for i in 0..2 {
        let param = fexpr.operand(i)?;
        if is_assertion_field(ctx, param, classname, key)? {
          return Ok(AssertResult::new(Some(fexpr.operand(1 - i)?), true));
        }
      }

      for i in 0..2 {
        let param = fexpr.operand(i)?;
        let res = get_assertion_exprent(ctx, stat, param, classname, key, throw_in_if)?;
        if res.valid {
          if Some(param) != res.exprent {
            if let (Some(f), Some(re)) = (ctx.em(exprent)?.as_function_mut(), res.exprent) {
              if let Some(slot) = f.lst_operands.get_mut(i) {
                *slot = re;
              }
            }
          }
          return Ok(AssertResult::new(Some(exprent), true));
        }
      }
    } else if is_assertion_field(ctx, exprent, classname, key)? {
      // assert false;
      return Ok(AssertResult::new(None, true));
    } else if fexpr.func_type == FunctionType::Eq {
      // Switch expression assert
      let parent = parent_skipping_sequences(ctx, stat)?;
      if let Some(parent) = parent {
        if ctx.s(parent)?.type_ == StatementType::If {
          let bh = ctx.get_basichead(stat)?;
          let bh_exprs = ctx.s(bh)?.exprents.clone().ok_or_else(|| DecompError::null("basic block without expressions"))?;
          if bh_exprs.is_empty() {
            // No head exprents, inline
            let pcond = if_::condition(ctx, head_exprent(ctx, parent)?)?;
            if is_assertion_field(ctx, pcond, classname, key)? {
              // Bool not will be propagated out
              let mut res = AssertResult::new(Some(exprent), true);
              res.replace_parent = true;
              return Ok(res);
            }
          } else if bh_exprs.len() == 1 {
            // Check for "assert assertsEnabled = true;" pattern
            let first = *bh_exprs.first().ok_or_else(|| DecompError::index("expression"))?;
            if let Some(assign) = ctx.e(first)?.as_assignment().cloned() {
              let op0 = fexpr.operand(0)?;
              let op1 = fexpr.operand(1)?;
              if ops::equals(ctx, op0, assign.right)? && is_zero_const(ctx, op1)? {
                let mut res = AssertResult::new(Some(first), true);
                res.negate = false;
                res.assignment = true;
                return Ok(res);
              }
            }
          }
        }
      }
    }
  }

  // Nothing found?
  Ok(AssertResult::new(Some(exprent), false))
}

fn parent_skipping_sequences(ctx: &Ctx, stat: StatId) -> Result<Option<StatId>> {
  let mut stat = ctx.s(stat)?.parent;
  let mut guard = 0usize;
  while let Some(s) = stat {
    if ctx.s(s)?.type_ != StatementType::Sequence {
      break;
    }
    stat = ctx.s(s)?.parent;
    guard += 1;
    if guard > ctx.arena.stats.len() + 1 {
      return Err(DecompError::illegal_state("cyclic statement tree"));
    }
  }
  Ok(stat)
}

fn is_assertion_field(ctx: &Ctx, exprent: ExprId, classname: &str, key: &str) -> Result<bool> {
  let mut fparam = match ctx.e(exprent)?.as_function() {
    Some(_) => exprent,
    None => return Ok(false),
  };

  // Check for double-wrapped bool not
  if let Some(f) = ctx.e(fparam)?.as_function() {
    if f.func_type == FunctionType::BoolNot {
      if let Some(func) = ctx.e(f.operand(0)?)?.as_function() {
        if func.func_type == FunctionType::BoolNot {
          let inner = func.operand(0)?;
          if ctx.e(inner)?.as_function().is_some() {
            fparam = inner;
          }
        }
      }
    }
  }

  let f = ctx.e(fparam)?.as_function().ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))?;
  // The pattern is "<assert field> == false"
  if f.func_type == FunctionType::Eq {
    let op0 = f.operand(0)?;
    let op1 = f.operand(1)?;
    if let Some(fdparam) = ctx.e(op0)?.as_field() {
      if is_zero_const(ctx, op1)? {
        return Ok(classname == fdparam.classname && key == make_unique_key(&fdparam.name, &fdparam.descriptor.descriptor_string));
      }
    }
  }
  Ok(false)
}
