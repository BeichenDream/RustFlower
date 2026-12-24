//! Port of `IfPatternMatchProcessor`: `instanceof` pattern matching and record patterns in ifs.

use std::collections::VecDeque;
use foldhash::{HashSet, HashSetExt};
use std::sync::Arc;

use crate::util::IndexMap;

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::ir::ctx::Ctx;
use crate::ir::{EdgeId, ExprId, StatId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{helpers, if_, ops, var, ExitType, ExprKind, FunctionType, PatternData, MULTIPLE_USES};
use crate::modules::decompiler::if_helper::{self, head_exprent};
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::stat_edge::{TYPE_BREAK, TYPE_REGULAR};
use crate::modules::decompiler::stats::{if_stat, StatementType, IFTYPE_IF};
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::consts::ConstValue;
use crate::structs::gen::var_type::{VarType, VARTYPE_BOOLEAN};
use crate::structs::struct_class::StructClass;
use crate::util::depth;

/// `matchInstanceof(root)`
pub fn match_instanceof(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  let res = match_instanceof_rec(ctx, root, root)?;

  if res {
    sequence_helper::condense_sequences(ctx, root)?;

    // IfHelper already called SequenceHelper.condenseSequences if it returned true
    if if_helper::merge_all_ifs(ctx, root)? {
      improve_pattern_types(ctx, root)?;
    } else {
      sequence_helper::condense_sequences(ctx, root)?;
    }
  }
  Ok(res)
}

fn match_instanceof_rec(ctx: &mut Ctx, statement: StatId, root: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;
  for stat in ctx.stats_of(statement)? {
    if match_instanceof_rec(ctx, stat, root)? {
      res = true;
    }
  }

  if ctx.s(statement)?.type_ == StatementType::If {
    res |= handle_if(ctx, statement, root)?;
  }
  Ok(res)
}

fn handle_if(ctx: &mut Ctx, statement: StatId, root: StatId) -> Result<bool> {
  let condition = if_::condition(ctx, head_exprent(ctx, statement)?)?;

  let last_if_true = get_last_exprent_when(ctx, condition, true, true)?;
  let last_if_false = get_last_exprent_when(ctx, condition, false, true)?;

  let mut updated = false;
  if let Some(lit) = last_if_true {
    let ifedge = ctx.s(statement)?.as_if().and_then(|d| d.ifedge).ok_or_else(|| DecompError::null("if statement without if edge"))?;
    let dest = ctx.edge(ifedge)?.destination;
    if check_branch(ctx, lit, statement, dest, root)? {
      updated = true;

      // The if branch might be empty now
      if_stat::fix_if_invariant_empty_if_branch(ctx, statement)?;
    }
  }

  if !updated {
    if let Some(lif) = last_if_false {
      match ctx.s(statement)?.as_if().and_then(|d| d.elseedge) {
        Some(elseedge) => {
          let dest = ctx.edge(elseedge)?.destination;
          if check_branch(ctx, lif, statement, dest, root)? {
            updated = true;

            // The else branch might be empty now
            if_stat::fix_if_invariant_empty_else_branch(ctx, statement)?;
          }
        }
        None => {
          let all_suc = ctx.get_all_successor_edges(statement)?;
          if let [only] = all_suc.as_slice() {
            // In theory, the if branch can 'fall through' to here, but then this branch has multiple predecessors
            // and will get left alone anyway
            let dest = ctx.edge(*only)?.destination;
            if check_branch(ctx, lif, statement, dest, root)? {
              updated = true;
              // No need to fix 'if' invariants
            }
          }
        }
      }
    }
  }
  Ok(updated)
}

fn check_branch(ctx: &mut Ctx, exprent: ExprId, statement: StatId, branch: StatId, root: StatId) -> Result<bool> {
  // We can only inline into 'instanceof', and only if the target branch doesn't have multiple predecessors
  if ctx.e(exprent)?.as_function().is_none() || ctx.get_all_predecessor_edges(branch)?.len() != 1 {
    return Ok(false);
  }

  let iof = exprent;
  let (source, target) = {
    let f = ctx.e(iof)?.as_function().ok_or_else(|| DecompError::class_cast("not a function"))?;
    // Check for instanceof and isn't a pattern match yet
    if f.func_type != FunctionType::Instanceof || f.lst_operands.len() != 2 {
      return Ok(false);
    }
    (f.operand(0)?, f.operand(1)?)
  };

  if (ops::get_exprent_use(ctx, source)? & MULTIPLE_USES) == 0 {
    return Ok(false);
  }

  let head = ctx.get_basichead(branch)?;

  let first = match &ctx.s(head)?.exprents {
    Some(e) if !e.is_empty() => *e.first().ok_or_else(|| DecompError::index("expression"))?,
    _ => return Ok(false),
  };

  // Check inside of the if statement for a cast
  let (left, right) = match ctx.e(first)?.as_assignment() {
    // If it's an assignement, get both sides
    Some(a) => (a.left, a.right),
    None => return Ok(false),
  };

  let mut result = find_pattern_matching_instanceof(ctx, left, right, source, target, branch, iof, head)?;

  let head_first = ctx.s(head)?.exprents.as_ref().and_then(|e| e.first().copied());
  if let Some(assignment) = head_first {
    if let Some(a) = ctx.e(assignment)?.as_assignment() {
      // Right side needs to be a cast function
      // If it's not, we might be a record pattern match
      if ctx.e(a.right)?.as_function().is_none() {
        result |= identify_if_record_pattern_match(ctx, statement, branch, iof, assignment)?;
      }
    }
  }

  if result {
    if let Some(d) = ctx.sm(statement)?.as_if_mut() {
      d.pattern_matched = true;
    }

    let before = ctx.get_basichead(statement)?;
    let last = ctx.s(before)?.exprents.as_ref().and_then(|e| e.last().copied());
    if let Some(last) = last {
      if let (Some(assign), true) = (ctx.e(last)?.as_assignment().cloned(), ctx.e(source)?.is_var()) {
        let stored = assign.left;
        let method = assign.right;
        let is_cast = matches!(ctx.e(method)?.as_function(), Some(f) if f.func_type == FunctionType::Cast);
        if !is_cast && ops::equals(ctx, source, stored)? && !var::is_var_referenced_in_stat(ctx, source, root, &[stored])? {
          if let Some(f) = ctx.em(iof)?.as_function_mut() {
            if let Some(slot) = f.lst_operands.get_mut(0) {
              *slot = assign.right;
            }
          }
          if let Some(l) = ctx.sm(before)?.exprents.as_mut() {
            l.pop();
          }
        }
      }
    }
  }
  Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn find_pattern_matching_instanceof(
  ctx: &mut Ctx,
  left: ExprId,
  right: ExprId,
  source: ExprId,
  target: ExprId,
  branch: StatId,
  iof: ExprId,
  head: StatId,
) -> Result<bool> {
  let casted = match &ctx.e(right)?.kind {
    ExprKind::Function(f) if f.func_type == FunctionType::Cast => f.operand(0)?,
    // If the pattern is the same type or a super type then there is no cast
    ExprKind::Var(_) => right,
    _ => return Ok(false),
  };

  // Check if the exprent being casted is the exprent on the left side of the instanceof
  if !ops::equals(ctx, source, casted)? {
    return Ok(false);
  }

  // Make sure the left hand side is a variable and it's type matches the target of the cast
  if !ctx.e(left)?.is_var() || get_expr_type(ctx, target)? != get_expr_type(ctx, left)? {
    return Ok(false);
  }

  // We need to make sure we're not assigning to previously assigned variables.
  // This gets all predecessors of the if statement and gathers all the variable assignments inside.
  // TODO: cache this
  let mut vvs: Vec<VarVersionPair> = Vec::new();
  find_vars_in_predecessors(ctx, &mut vvs, branch)?;

  let var = ctx.e(left)?.as_var().map(|v| v.var_version_pair()).ok_or_else(|| DecompError::class_cast("not a var"))?;

  // Stop processing if this variable has already been seen
  if vvs.iter().any(|vv| vv.var == var.var) {
    return Ok(false);
  }

  let store_type = var::get_inferred_expr_type(ctx, left)?;

  // Add the exprent to the instanceof exprent and remove it from the inside of the if statement
  {
    let f = ctx.em(iof)?.as_function_mut().ok_or_else(|| DecompError::class_cast("not a function"))?;
    if f.lst_operands.len() < 2 {
      return Err(DecompError::index("Index 2 out of bounds"));
    }
    f.lst_operands.insert(2, left);
  }
  if let Some(l) = ctx.sm(head)?.exprents.as_mut() {
    if !l.is_empty() {
      l.remove(0);
    }
  }
  if store_type.is_generic() {
    let op1 = ctx.e(iof)?.as_function().ok_or_else(|| DecompError::class_cast("not a function"))?.operand(1)?;
    let bc = ctx.e(op1)?.bytecode.clone();
    let c = cons::new_const(ctx, store_type, ConstValue::None, bc.as_ref())?;
    if let Some(f) = ctx.em(iof)?.as_function_mut() {
      if let Some(slot) = f.lst_operands.get_mut(1) {
        *slot = c;
      }
    }
  }
  Ok(true)
}

/// Finds all assignments and their associated variables in a statement's predecessors.
fn find_vars_in_predecessors(ctx: &Ctx, vvs: &mut Vec<VarVersionPair>, root: StatId) -> Result<()> {
  let mut stack: VecDeque<StatId> = VecDeque::new();
  let mut seen: HashSet<StatId> = HashSet::new();

  stack.push_back(root);

  while let Some(st) = stack.pop_front() {
    if !seen.insert(st) {
      continue;
    }

    let parent = ctx.s(st)?.parent;
    let parent_is_if = match parent {
      Some(p) => ctx.s(p)?.type_ == StatementType::If,
      None => false,
    };
    if parent_is_if || ctx.s(st)?.type_ == StatementType::If {
      // ArrayDeque does not accept null elements
      stack.push_back(parent.ok_or_else(|| DecompError::null("ArrayDeque.add(null)"))?);
    }

    for pred in ctx.get_all_predecessor_edges(st)? {
      let stat = ctx.edge(pred)?.source;
      stack.push_back(stat);
      if ctx.contains_statement(root, stat)? {
        continue;
      }

      if let Some(exprs) = &ctx.s(stat)?.exprents {
        for exprent in exprs {
          // Check for assignment exprents; if the left side is a variable, store its var info
          if let Some(a) = ctx.e(*exprent)?.as_assignment() {
            if let Some(v) = ctx.e(a.left)?.as_var() {
              vvs.push(v.var_version_pair());
            }
          }
        }
      }
    }
  }
  Ok(())
}

fn identify_if_record_pattern_match(ctx: &mut Ctx, stat: StatId, branch: StatId, inst_of: ExprId, head: ExprId) -> Result<bool> {
  let top = ctx.get_top_parent(stat)?;
  let mt = ctx.s(top)?.as_root().map(|r| r.mt.clone()).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;
  if !mt.bytecode_version.has_record_pattern_matching() {
    return Ok(false);
  }

  let head_right = ctx.e(head)?.as_assignment().map(|a| a.right).ok_or_else(|| DecompError::class_cast("not an assignment"))?;

  // Check for:
  //
  // if (v instanceof MyType) {
  //   var10000 = v;
  // ...
  // or:
  //
  // if (v instanceof MyType var10000) {
  // ...
  let ops_ = ctx.e(inst_of)?.as_function().map(|f| f.lst_operands.clone()).ok_or_else(|| DecompError::class_cast("not a function"))?;
  let cmp = if ops_.len() > 2 { ops_.get(2) } else { ops_.first() };
  let cmp = *cmp.ok_or_else(|| DecompError::index("operand"))?;
  if !ops::equals(ctx, cmp, head_right)? {
    return Ok(false);
  }

  let type_ = get_expr_type(ctx, *ops_.get(1).ok_or_else(|| DecompError::index("operand"))?)?;

  let exprent = match identify_record_pattern_match(ctx, stat, branch, head_right, &type_, false)? {
    Some(e) => e,
    None => return Ok(false),
  };

  if let Some(f) = ctx.em(inst_of)?.as_function_mut() {
    if f.lst_operands.len() > 2 {
      if let Some(slot) = f.lst_operands.get_mut(2) {
        *slot = exprent;
      }
    } else if f.lst_operands.len() == 2 {
      f.lst_operands.insert(2, exprent);
    } else {
      return Err(DecompError::index("Index 2 out of bounds"));
    }
  }

  if let Some(d) = ctx.sm(stat)?.as_if_mut() {
    d.pattern_matched = true;
  }
  Ok(true)
}

/// Removals collected while matching record patterns.
#[derive(Default)]
struct PatternCleanup {
  /// Statements that ought to be destroyed as a result of creating the pattern
  to_destroy: Vec<StatId>,
  /// Ending exprents we may want to remove
  remove: IndexMap<StatId, Vec<ExprId>>,
  remove_edge: Vec<EdgeId>,
}

/// `identifyRecordPatternMatch(parent, branch, storeVariable, type, simulate)`
pub fn identify_record_pattern_match(
  ctx: &mut Ctx,
  parent: StatId,
  branch: StatId,
  store_variable: ExprId,
  type_: &VarType,
  simulate: bool,
) -> Result<Option<ExprId>> {
  let cl = decompiler_context::struct_context().and_then(|c| c.get_class(type_.val()));
  let cl = match cl {
    Some(c) if c.get_record_components().map(|r| !r.is_empty()).unwrap_or(false) => c,
    _ => return Ok(None),
  };

  let mut cleanup = PatternCleanup::default();

  let pattern = match get_child_pattern(ctx, Some(cl), store_variable, type_, branch, 1, &mut cleanup)? {
    Some(p) => p,
    None => return Ok(None),
  };

  if simulate {
    return Ok(Some(pattern.exp));
  }

  if branch != pattern.stat {
    ctx.replace_statement(parent, branch, pattern.stat)?;
    for e in ctx.get_successor_edges(pattern.stat, TYPE_BREAK)? {
      ctx.edge_change_closure(e, Some(parent))?;
    }
  }

  for st in &cleanup.to_destroy {
    ctx.replace_with_empty(*st)?;
  }

  for (block, exprs) in &cleanup.remove {
    remove_all(ctx, *block, exprs)?;
  }

  for e in &cleanup.remove_edge {
    ctx.edge_remove(*e)?;
  }

  Ok(Some(pattern.exp))
}

/// `List.removeAll(c)`: removes every element that is equal to an element of `c`.
fn remove_all(ctx: &mut Ctx, block: StatId, c: &[ExprId]) -> Result<()> {
  let list = match &ctx.s(block)?.exprents {
    Some(l) => l.clone(),
    None => return Err(DecompError::null("statement without expressions")),
  };
  let mut keep = Vec::with_capacity(list.len());
  for e in list {
    let mut contained = false;
    for x in c {
      if ops::equals(ctx, e, *x)? {
        contained = true;
        break;
      }
    }
    if !contained {
      keep.push(e);
    }
  }
  ctx.sm(block)?.exprents = Some(keep);
  Ok(())
}

struct PatternResult {
  exp: ExprId,
  stat: StatId,
  index: usize,
}

struct PatternStore {
  component: usize,
  cl: Option<Arc<StructClass>>,
  type_: VarType,
  store: ExprId,
}

fn first_expr(ctx: &Ctx, stat: StatId, i: usize) -> Result<Option<ExprId>> {
  Ok(ctx.s(stat)?.exprents.as_ref().and_then(|e| e.get(i).copied()))
}

fn exprs_len(ctx: &Ctx, stat: StatId) -> Result<usize> {
  Ok(ctx.s(stat)?.exprents.as_ref().ok_or_else(|| DecompError::null("statement without expressions"))?.len())
}

fn as_assign(ctx: &Ctx, e: Option<ExprId>) -> Result<Option<(ExprId, ExprId, ExprId)>> {
  Ok(match e {
    Some(e) => ctx.e(e)?.as_assignment().map(|a| (e, a.left, a.right)),
    None => None,
  })
}

/// Iteratively go through the sequence to see if it extracts from the record.
///
/// The general strategy is to identify an "extracting try" for each record component
/// (`try { stackCVar = <stackVar>.<component>(); } catch (Throwable t) { throw new MatchException(...); }`).
/// If we identify it, continue matching. Between each try we might see pseudo stack ops
/// (`exVar = stackCVar; realVar = exVar; <stackVar> = <originalVar>;`) that we'll want to clean up as well.
/// If all the components were matched, then we are able to create the pattern with the variables.
fn get_child_pattern(
  ctx: &mut Ctx,
  cl: Option<Arc<StructClass>>,
  store_variable: ExprId,
  type_: &VarType,
  branch: StatId,
  st_idx: usize,
  cleanup: &mut PatternCleanup,
) -> Result<Option<PatternResult>> {
  let _g = depth::guard()?;
  let cl = match cl {
    Some(c) => c,
    // No idea what class, or not a record!
    None => return Ok(None),
  };
  let comp = match cl.get_record_components() {
    Some(c) => c,
    None => return Ok(None),
  };

  let original = branch;
  let mut branch = branch;
  let mut st_idx = st_idx;

  let mut pattern_stores: Vec<PatternStore> = Vec::new();

  // Map which variable refers to which part of the record
  let mut vars: IndexMap<usize, ExprId> = IndexMap::default();
  for (ci, c) in comp.iter().enumerate() {
    if ctx.s(branch)?.stats.len() <= st_idx {
      return Ok(None);
    }

    let mut next = *ctx.s(branch)?.stats.at(st_idx)?;
    let is_throwable_catch = match ctx.s(next)?.as_catch() {
      Some(d) if d.vars.len() == 1 => {
        let v0 = *d.vars.first().ok_or_else(|| DecompError::index("catch variable"))?;
        var::get_var_type(ctx, v0)?.val() == "java/lang/Throwable"
      }
      _ => false,
    };
    if !is_throwable_catch {
      return Ok(None);
    }

    // Check catch for "throw new MatchException"
    let mut found_var: Option<ExprId> = None;
    if ctx.s(next)?.stats.len() == 2 && is_statement_match_throw(ctx, *ctx.s(next)?.stats.at(1)?)? {
      // Now make sure the inside of the try is ok
      let inner = *ctx.s(next)?.stats.at(0)?;
      if ctx.s(inner)?.type_ == StatementType::BasicBlock && exprs_len(ctx, inner)? == 1 {
        // var<x> = var10000.<comp>()
        if let Some((_, l, r)) = as_assign(ctx, first_expr(ctx, inner, 0)?)? {
          // Make sure the invocation matches the record component
          let is_stack_var = ctx.e(l)?.as_var().map(|v| v.stack).unwrap_or(false);
          if let (true, Some(invok)) = (is_stack_var, ctx.e(r)?.as_invocation()) {
            if invok.classname == type_.val() && invok.name == c.name {
              // Found one!
              found_var = Some(l);
            }
          }
        }
      }
    }

    let found_var = match found_var {
      Some(f) => f,
      None => return Ok(None),
    };

    cleanup.to_destroy.push(next);

    // Check the next statement for any pseudo stack ops
    st_idx += 1;
    if ctx.s(branch)?.stats.len() > st_idx {
      next = *ctx.s(branch)?.stats.at(st_idx)?;

      let mut ok = false;
      let head = ctx.get_basichead(next)?;
      if exprs_len(ctx, head)? >= 2 {
        // look for "exVar = stackCVar;" and "realVar = exVar;" to remove it
        if let Some((assign, ex_var, assign_right)) = as_assign(ctx, first_expr(ctx, head, 0)?)? {
          if ctx.e(ex_var)?.is_var() && ops::equals(ctx, assign_right, found_var)? {
            if let Some((real_assign, real_var, real_right)) = as_assign(ctx, first_expr(ctx, head, 1)?)? {
              if ctx.e(real_var)?.is_var()
                && ops::equals(ctx, ex_var, real_right)?
                && !var::is_var_referenced_in_stat(ctx, ex_var, branch, &[real_right])?
              {
                vars.insert(ci, real_var);

                ok = true;

                // Check for "<stackVar> = <originalVar>;"
                // If that's the only other thing in the statement, then we can destroy it!
                let mut destroyed = false;
                if exprs_len(ctx, head)? == 3 {
                  if let Some((_, _, n_right)) = as_assign(ctx, first_expr(ctx, head, 2)?)? {
                    if ops::equals(ctx, n_right, store_variable)? {
                      cleanup.to_destroy.push(head);

                      destroyed = true;

                      // Remove breaks from this statement
                      for e in ctx.get_successor_edges(head, TYPE_BREAK)? {
                        ctx.edge_remove(e)?;
                      }
                    }
                  }
                }

                // If we haven't destroyed it, we should remove the "exVar = stackCVar" and "realVar = exVar;" anyway.
                // Mark it as such.
                if !destroyed {
                  let to_remove = cleanup.remove.entry(head).or_default();
                  to_remove.push(assign);
                  to_remove.push(real_assign);
                }
              }
            }
          }
        }
      } else if let Some(d) = ctx.s(next)?.as_if().cloned() {
        if d.iftype == IFTYPE_IF {
          let if_st = next;
          let mut found = false;
          let mut inverted = false;
          let cond = if_::condition(ctx, d.head.ok_or_else(|| DecompError::null("if statement without head"))?)?;
          if let Some(func) = ctx.e(cond)?.as_function().cloned() {
            // Is the next statement an if with an instanceof inside? It might be a type-improving if. Search inside it too.
            let mut function: Option<ExprId> = None;
            if func.func_type == FunctionType::Instanceof {
              found = true;
              function = Some(cond);
            } else if func.func_type == FunctionType::BoolNot {
              let inner = func.operand(0)?;
              if matches!(ctx.e(inner)?.as_function(), Some(f) if f.func_type == FunctionType::Instanceof) {
                found = true;
                inverted = true;
                function = Some(inner);
              }
            }

            if let (true, Some(function)) = (found, function) {
              // "<stackVar> = <originalVar>;" idiom
              // Ensure this is the right idiom be fore we mark it for destruction.
              let bh = ctx.get_basichead(branch)?;
              if exprs_len(ctx, bh)? == 1 {
                if let Some((_, l, r)) = as_assign(ctx, first_expr(ctx, bh, 0)?)? {
                  if ctx.e(l)?.is_var() && ctx.e(r)?.is_var() {
                    cleanup.to_destroy.push(bh);
                  }
                }
              }

              // Find any nested record patterns
              let fops = ctx.e(function)?.as_function().map(|f| f.lst_operands.clone()).unwrap_or_default();
              let store = *(if fops.len() > 2 { fops.get(2) } else { fops.first() }).ok_or_else(|| DecompError::index("operand"))?;
              match &ctx.e(store)?.kind {
                ExprKind::Var(_) => {
                  let vt = get_expr_type(ctx, store)?;
                  let scl = decompiler_context::struct_context().and_then(|c| c.get_class(vt.val()));
                  pattern_stores.push(PatternStore { component: ci, cl: scl, type_: vt, store });
                  vars.insert(ci, store);
                  ok = true;
                }
                ExprKind::Pattern(_) => {
                  vars.insert(ci, store);
                  ok = true;
                }
                _ => {}
              }
            }
          } else if ctx.e(cond)?.is_const() && helpers::has_boolean_value(ctx, cond)? {
            let value = match &ctx.e(cond)?.as_const().ok_or_else(|| DecompError::class_cast("not a const"))?.value {
              ConstValue::Int(i) => *i,
              _ => return Err(DecompError::class_cast("constant is not an Integer")),
            };
            let mut stat: Option<StatId> = None;
            if value == 1 {
              let ifstat = d.ifstat.ok_or_else(|| DecompError::null("if statement without body"))?;
              stat = Some(ctx.get_basichead(ifstat)?);
            } else if st_idx + 1 < ctx.s(branch)?.stats.len() {
              let s = *ctx.s(branch)?.stats.at(st_idx + 1)?;
              stat = Some(ctx.get_basichead(s)?);
              inverted = true;
            }

            if let Some(stat) = stat {
              if exprs_len(ctx, stat)? >= 1 {
                if let Some((assignment, store, r)) = as_assign(ctx, first_expr(ctx, stat, 0)?)? {
                  if ctx.e(store)?.is_var() && ctx.e(r)?.is_var() {
                    found = true;
                    vars.insert(ci, store);
                    ok = true;
                    cleanup.remove.entry(stat).or_default().push(assignment);
                  }
                }
              }
            }
          }

          if found {
            cleanup.to_destroy.push(if_st);

            if inverted {
              st_idx += 1;
            } else {
              // Reset execution from the top of this statement
              branch = d.ifstat.ok_or_else(|| DecompError::null("if statement without body"))?;
              st_idx = 0;
            }
          }
        }
      }

      // If we found a "realVar = exVar;" then we can skip over this statement and move on.
      // Otherwise, "exVar" is probably the real var. Mark it as such.
      if !ok {
        vars.insert(ci, found_var);
      }

      st_idx += 1;
    }
  }

  // Cleanup statement
  for st in cleanup.to_destroy.clone() {
    match ctx.s(st)?.type_ {
      StatementType::TryCatch => {
        // The matched trys will have a single assignment in the try body and a throw in the catch. These have break edges
        // that should be removed
        let s0 = *ctx.s(st)?.stats.at(0)?;
        cleanup.remove_edge.extend(ctx.get_successor_edges(s0, TYPE_BREAK)?);
        let s1 = *ctx.s(st)?.stats.at(1)?;
        cleanup.remove_edge.extend(ctx.get_successor_edges(s1, TYPE_BREAK)?);
      }
      StatementType::If => {
        cleanup.remove_edge.extend(ctx.get_successor_edges(st, TYPE_BREAK)?);
      }
      _ => {}
    }
  }

  if branch != original {
    if let Some(p) = ctx.s(branch)?.parent {
      if ctx.s(p)?.type_ == StatementType::If {
        // If we had to dig inside an if to find the body content, delete any breaks it has and any head->if body successors
        cleanup.remove_edge.extend(ctx.get_successor_edges(p, TYPE_BREAK)?);
        let pf = ctx.first(p)?;
        cleanup.remove_edge.extend(ctx.get_successor_edges(pf, TYPE_REGULAR)?);
      }
    }
  }

  // Check for any nested record patterns
  for ps in pattern_stores {
    let mut tmp = PatternCleanup::default();
    if let Some(pd) = get_child_pattern(ctx, ps.cl, ps.store, &ps.type_, branch, st_idx, &mut tmp)? {
      vars.insert(ps.component, pd.exp);
      branch = pd.stat;
      st_idx = pd.index;
      cleanup.to_destroy.extend(tmp.to_destroy);
      for (k, v) in tmp.remove {
        cleanup.remove.insert(k, v);
      }
      cleanup.remove_edge.extend(tmp.remove_edge);
    }
  }

  let exprents: Vec<ExprId> = vars.values().copied().collect();
  let pattern = cons::new_pattern(ctx, PatternData::Record(cl), type_.clone(), exprents)?;
  Ok(Some(PatternResult { exp: pattern, stat: branch, index: st_idx }))
}

/// `isStatementMatchThrow(st)`: `throw new MatchException(...)`
pub fn is_statement_match_throw(ctx: &Ctx, st: StatId) -> Result<bool> {
  if ctx.s(st)?.type_ != StatementType::BasicBlock || exprs_len(ctx, st)? != 1 {
    return Ok(false);
  }
  // throw ...
  if let Some(e) = first_expr(ctx, st, 0)? {
    if let Some(exit) = ctx.e(e)?.as_exit() {
      if exit.exit_type == ExitType::Throw {
        // throw new ...
        if let Some(v) = exit.value {
          if let Some(new_ex) = ctx.e(v)?.as_new() {
            // throw new MatchException
            return Ok(new_ex.new_type.val() == "java/lang/MatchException");
          }
        }
      }
    }
  }
  Ok(false)
}

fn boolean_const_value(ctx: &Ctx, e: ExprId) -> Result<Option<i32>> {
  match ctx.e(e)?.as_const() {
    Some(c) if c.const_type.is_constant(&VARTYPE_BOOLEAN) => Ok(Some(c.int_value()?)),
    _ => Ok(None),
  }
}

/// Gets the last guaranteed executed exprent in an expression.
///
/// `if_true`: if true, gets the last executed exprent when the condition is true, otherwise
/// when the condition is false. `only_if_true`: only returns the last executed exprent if the
/// exprent had to return true for the requested outcome to be selected.
pub fn get_last_exprent_when(ctx: &Ctx, base: ExprId, if_true: bool, only_if_true: bool) -> Result<Option<ExprId>> {
  let _g = depth::guard()?;
  if let Some(func) = ctx.e(base)?.as_function() {
    match func.func_type {
      FunctionType::BooleanAnd => {
        if if_true {
          // when `&&` returns true, the second exprent had to run and return true
          return get_last_exprent_when(ctx, func.operand(1)?, true, only_if_true);
        }
        // when `&&` returns false, either could have returned false, so we go to
        // the default case of returning ourselves
      }
      FunctionType::BooleanOr => {
        if !if_true {
          // when `||` returns false, the second exprent had to run and return false
          return get_last_exprent_when(ctx, func.operand(1)?, false, only_if_true);
        }
      }
      FunctionType::BoolNot => {
        // when `!` returns true, the exprent had to return false and vice versa
        return get_last_exprent_when(ctx, func.operand(0)?, !if_true, only_if_true);
      }
      // TEMPORARY: things like `a instanceof B` are initially decompiled as
      // `(a instanceof B) != false`, and this is only cleaned up at the end by
      // secondaryFunctionsHelper
      FunctionType::Eq => {
        if let Some(v) = boolean_const_value(ctx, func.operand(1)?)? {
          // `x == false` is the same as `!x`, `x == true` is the same as `x`
          let t = if v == 0 { !if_true } else { if_true };
          return get_last_exprent_when(ctx, func.operand(0)?, t, only_if_true);
        }
      }
      FunctionType::Ne => {
        if let Some(v) = boolean_const_value(ctx, func.operand(1)?)? {
          // `x != false` is the same as `x`, `x != true` is the same as `!x`
          let t = if v == 0 { if_true } else { !if_true };
          return get_last_exprent_when(ctx, func.operand(0)?, t, only_if_true);
        }
      }
      _ => {}
    }
  }

  // if we're only looking for exprents that had to return true, and this exprent didn't, return null
  if only_if_true && !if_true {
    return Ok(None);
  }

  // otherwise, return ourselves
  Ok(Some(base))
}

fn improve_pattern_types(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;
  for st in ctx.stats_of(stat)? {
    res |= improve_pattern_types(ctx, st)?;
  }

  if let Some(d) = ctx.s(stat)?.as_if().cloned() {
    let head = d.head.ok_or_else(|| DecompError::null("if statement without head"))?;
    let cond = if_::condition(ctx, head)?;

    if improve_pattern_type(ctx, head, cond, d.ifstat)? {
      res = true;
    }
  }
  Ok(res)
}

fn improve_pattern_type(ctx: &mut Ctx, parent: ExprId, ex: ExprId, st: Option<StatId>) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;
  for e in ops::get_all_exprents_self(ctx, ex, false)? {
    // don't recurse on self
    if e != ex {
      res |= improve_pattern_type(ctx, ex, e, st)?;
    }

    let fn_ops = match ctx.e(e)?.as_function() {
      Some(f) if f.func_type == FunctionType::BooleanAnd => f.lst_operands.clone(),
      _ => continue,
    };
    let base = *fn_ops.first().ok_or_else(|| DecompError::index("operand"))?;

    // Check for record pattern instanceof
    let pattern = match ctx.e(base)?.as_function() {
      Some(bf) if bf.func_type == FunctionType::Instanceof && bf.lst_operands.len() > 2 => bf.operand(2)?,
      _ => continue,
    };
    let pattern_exprents = match ctx.e(pattern)?.as_pattern() {
      Some(p) => match p.data {
        PatternData::Record(_) => p.exprents.clone(),
      },
      None => continue,
    };

    // Found one? now find type-enhancing instanceofs in the other arm

    // Map a list of vars 1:1 with the exprents in the pattern, with any nested patterns represented with null
    let mut vars: Vec<Option<ExprId>> = Vec::new();
    for pe in &pattern_exprents {
      vars.push(if ctx.e(*pe)?.is_var() { Some(*pe) } else { None });
    }

    for (j, var) in vars.iter().enumerate() {
      let var = match var {
        Some(v) => *v,
        None => continue,
      };

      // Now go through the following ordeal to improve pattern types.
      // Look for cases that look like 'Rec(Object synth) && synth instanceof Type t' where 'synth' is a synthetic
      // variable that is only used in the pattern.

      // Is the 'synth' variable used outside the pattern? All hope is lost.
      let st = st.ok_or_else(|| DecompError::null("if statement without body"))?;
      if var::is_var_referenced_in_stat(ctx, var, st, &[])? {
        continue;
      }

      // Go through all of the exprents one by one to see if we can find redundant instanceofs
      // We need to start at the parent, as in the case where there is only one instanceof, such as
      // 'o instanceof Rec(Object x) && x instanceof String s', we need to replace the whole expression with the
      // left hand side.
      'out: for exp in ops::get_all_exprents_self(ctx, parent, true)? {
        for inst in ops::get_all_exprents(ctx, exp)? {
          let inst_ops = match ctx.e(inst)?.as_function() {
            Some(f) if f.func_type == FunctionType::BooleanAnd => f.lst_operands.clone(),
            _ => continue,
          };
          // Search each arm of the boolean and
          for i in 0..2usize {
            let inner = *inst_ops.get(i).ok_or_else(|| DecompError::index("operand"))?;
            let inner_ops = match ctx.e(inner)?.as_function() {
              Some(f) if f.func_type == FunctionType::Instanceof && f.lst_operands.len() > 2 => f.lst_operands.clone(),
              _ => continue,
            };
            let io0 = *inner_ops.first().ok_or_else(|| DecompError::index("operand"))?;
            if !ops::equals(ctx, io0, var)? {
              continue;
            }
            let io1 = *inner_ops.get(1).ok_or_else(|| DecompError::index("operand"))?;
            let io2 = *inner_ops.get(2).ok_or_else(|| DecompError::index("operand"))?;
            let bound = get_expr_type(ctx, io1)?;

            // Replace the var
            if let Some(p) = ctx.em(pattern)?.as_pattern_mut() {
              if let Some(slot) = p.exprents.get_mut(j) {
                *slot = io2;
              }
              if let Some(slot) = p.bound_types.get_mut(j) {
                *slot = Some(bound);
              }
            }

            // replace 'A && B' where A is the redundant instanceof with simply 'B'
            let other = *inst_ops.get(i ^ 1).ok_or_else(|| DecompError::index("operand"))?;
            ops::replace_exprent(ctx, exp, inst, other)?;

            break 'out;
          }
        }
      }

      // Iterate again, to try to replace all components
    }
  }
  Ok(res)
}
