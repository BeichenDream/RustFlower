//! Port of `SwitchPatternMatchProcessor`: `switch` pattern matching (`SwitchBootstraps.typeSwitch`).

use foldhash::{HashMap, HashMapExt};

use crate::code::code_constants::{CONSTANT_CLASS, CONSTANT_INTEGER, CONSTANT_STRING};
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{if_, ops, var, FunctionType, InvocationType};
use crate::modules::decompiler::if_helper::head_exprent;
use crate::modules::decompiler::if_pattern_match_processor;
use crate::modules::decompiler::sequence_helper;
use crate::modules::decompiler::stat_edge::{StatEdge, TYPE_BREAK, TYPE_CONTINUE, TYPE_REGULAR};
use crate::modules::decompiler::stats::{StatementType, IFTYPE_IF};
use crate::modules::decompiler::switch_helper::find_exprents;
use crate::structs::consts::{ConstValue, PooledConstant};
use crate::structs::gen::descriptor::FieldDescriptor;
use crate::structs::gen::var_type::{CodeType, TypeFamily, VarType, VARTYPE_CLASS, VARTYPE_NULL, VARTYPE_STRING};
use crate::util::depth;

/// `processPatternMatching(root)`
pub fn process_pattern_matching(ctx: &mut Ctx, root: StatId) -> Result<bool> {
  let ret = process_pattern_matching_rec(ctx, root, root)?;
  if ret {
    sequence_helper::condense_sequences(ctx, root)?;
  }
  Ok(ret)
}

fn process_pattern_matching_rec(ctx: &mut Ctx, stat: StatId, root: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut ret = false;
  for st in ctx.stats_of(stat)? {
    ret |= process_pattern_matching_rec(ctx, st, root)?;
  }

  if ctx.s(stat)?.type_ == StatementType::Switch {
    ret |= process_statement(ctx, stat, root)?;
  }
  Ok(ret)
}

fn switch_data(ctx: &Ctx, stat: StatId) -> Result<&crate::modules::decompiler::stats::SwitchData> {
  ctx.s(stat)?.as_switch().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))
}

fn switch_data_mut(ctx: &mut Ctx, stat: StatId) -> Result<&mut crate::modules::decompiler::stats::SwitchData> {
  ctx.sm(stat)?.as_switch_mut().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))
}

/// `List.remove(Object)` on a statement's expression list.
fn remove_equal_exprent(ctx: &mut Ctx, stat: StatId, e: ExprId) -> Result<bool> {
  let list = ctx.s(stat)?.exprents.clone().ok_or_else(|| DecompError::null("statement without expressions"))?;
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

/// `List.equals` for case value lists.
fn case_lists_equal(ctx: &mut Ctx, a: &[Option<ExprId>], b: &[Option<ExprId>]) -> Result<bool> {
  if a.len() != b.len() {
    return Ok(false);
  }
  for (x, y) in a.iter().zip(b.iter()) {
    let eq = match (x, y) {
      (None, None) => true,
      (Some(x), Some(y)) => ops::equals(ctx, *x, *y)?,
      _ => false,
    };
    if !eq {
      return Ok(false);
    }
  }
  Ok(true)
}

fn bootstrap_arguments(ctx: &Ctx, value: ExprId) -> Result<Vec<Option<PooledConstant>>> {
  let inv = ctx.e(value)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?;
  inv.bootstrap_arguments.clone().ok_or_else(|| DecompError::null("invocation without bootstrap arguments"))
}

fn process_statement(ctx: &mut Ctx, stat: StatId, root: StatId) -> Result<bool> {
  if ctx.s(stat)?.phantom {
    return Ok(false);
  }

  let head = switch_data(ctx, stat)?.head.ok_or_else(|| DecompError::null("switch statement without head"))?;

  if !is_switch_pattern_match(ctx, head)? {
    return Ok(false);
  }

  // Found switch pattern match, start applying basic transformations
  // replace `SwitchBootstraps.typeSwitch<...>(o, idx)` with `o`
  // if `idx` is used in one place, there's no guards and we can quickly remove it
  // otherwise, we need to look at every usage and eliminate guards
  let value = ctx.e(head)?.as_switch_head().map(|h| h.value).ok_or_else(|| DecompError::class_cast("not a SwitchHeadExprent"))?;
  let (orig_params, is_enum_switch) = {
    let inv = ctx.e(value)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?;
    (inv.lst_parameters.clone(), inv.name == "enumSwitch")
  };
  let mut real_selector = *orig_params.first().ok_or_else(|| DecompError::index("Index 0 out of bounds"))?;
  let mut guarded = true;
  let mut references: Vec<(StatId, ExprId)> = Vec::new();
  let p1 = *orig_params.get(1).ok_or_else(|| DecompError::index("Index 1 out of bounds"))?;
  if ctx.e(p1)?.is_var() {
    find_exprents(ctx, root, |ctx, e| var::is_var_referenced_in_exprent(ctx, p1, e, &[]), false, |st, e| references.push((st, e)))?;
    // If we have one reference...
    if let [(rs, re)] = references.as_slice() {
      // ...and its just assignment...
      let (rs, re) = (*rs, *re);
      if ctx.e(re)?.as_assignment().is_some() {
        // ...remove the variable
        remove_equal_exprent(ctx, rs, re)?;
        guarded = false;
      }
    }
  }

  // case index -> guard
  let mut guards: HashMap<usize, ExprId> = HashMap::new();
  if guarded {
    // remove the initial assignment to 0
    let mut can_eliminate = true;
    let initial_use = *references.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
    let init_right = ctx.e(initial_use.1)?.as_assignment().map(|a| a.right);
    match init_right {
      Some(r) if ctx.e(r)?.is_const() => {
        let c = ctx.e(r)?.as_const().ok_or_else(|| DecompError::class_cast("not a const"))?;
        if c.const_type.type_family == TypeFamily::Integer && c.int_value()? == 0 {
          references.remove(0);
        } else {
          return Ok(false);
        }
      }
      _ => return Ok(false),
    }
    // check every assignment of `idx`
    for reference in &references {
      can_eliminate &= eliminate_guard_ref(ctx, stat, &mut guards, *reference, true)?;
    }
    if !can_eliminate {
      return Ok(false);
    }
    remove_equal_exprent(ctx, initial_use.0, initial_use.1)?;
    for reference in &references {
      eliminate_guard_ref(ctx, stat, &mut guards, *reference, false)?;
    }
  }

  let mut default_case: Option<usize> = None;

  let n = switch_data(ctx, stat)?.case_statements.len();
  for i in 0..n {
    let all_cases = switch_data(ctx, stat)?.case_values.get(i).cloned().ok_or_else(|| DecompError::index("case value index"))?;
    if all_cases.contains(&None) {
      default_case = Some(i);
    }
    let mut case_stat = *switch_data(ctx, stat)?.case_statements.get(i).ok_or_else(|| DecompError::index("case statement index"))?;

    let case_expr = match all_cases.first() {
      Some(Some(e)) => *e,
      // null expression = default case, can't be shared with patterns
      Some(None) => continue,
      None => return Err(DecompError::index("Index 0 out of bounds for length 0")),
    };

    if let Some(g) = guards.get(&i).copied() {
      // add the guard to the same index as this case, padding the list with nulls as necessary
      let d = switch_data_mut(ctx, stat)?;
      while d.case_guards.len() <= i {
        d.case_guards.push(None);
      }
      if let Some(slot) = d.case_guards.get_mut(i) {
        *slot = Some(g);
      }
    }
    if ctx.e(case_expr)?.is_const() {
      let case_value = ctx.e(case_expr)?.as_const().ok_or_else(|| DecompError::class_cast("not a const"))?.int_value()?;

      // -1 always means null
      if case_value == -1 {
        let null_const = cons::new_const(ctx, VARTYPE_NULL, ConstValue::None, None)?;
        let d = switch_data_mut(ctx, stat)?;
        let list = d.case_values.get_mut(i).ok_or_else(|| DecompError::index("case value index"))?;
        // allCases.remove(caseExpr): the expression itself is the first element
        list.remove(0);
        // null can be shared with a pattern or default; put it at the end, but before default, to make sure it doesn't get
        // absorbed by the default or overwritten by a pattern
        match list.iter().position(|x| x.is_none()) {
          Some(p) => list.insert(p, Some(null_const)),
          None => list.push(Some(null_const)),
        }
      }
    }

    // find the pattern variable assignment
    if ctx.s(case_stat)?.type_ == StatementType::Sequence {
      let old_stat = case_stat;
      case_stat = *ctx.s(case_stat)?.stats.at(0)?;
      // we can end up with a SequenceStatement with 1 statement from guard `if` elimination, eliminate the sequence entirely
      if ctx.s(old_stat)?.stats.len() == 1 {
        ctx.replace_with(old_stat, case_stat)?;
      }
    }

    let guard_pattern = {
      let d = switch_data(ctx, stat)?;
      match d.case_guards.get(i) {
        Some(Some(g)) if ctx.e(*g)?.as_pattern().is_some() => Some(*g),
        _ => None,
      }
    };
    let pattern = match guard_pattern {
      Some(g) => {
        if let Some(slot) = switch_data_mut(ctx, stat)?.case_guards.get_mut(i) {
          *slot = None;
        }
        Some(g)
      }
      None => {
        let cs = *switch_data(ctx, stat)?.case_statements.get(i).ok_or_else(|| DecompError::index("case statement index"))?;
        identify_switch_record_pattern_match(ctx, stat, cs, false)?
      }
    };

    match pattern {
      Some(pattern) => {
        let pt = get_expr_type(ctx, pattern)?;
        let type_const = cons::new_const(ctx, pt, ConstValue::None, None)?;
        let function = cons::new_function(ctx, FunctionType::Instanceof, vec![real_selector, type_const, pattern], None);
        set_case_value(ctx, stat, i, 0, Some(function))?;
      }
      None => {
        // make instanceof from assignment
        let case_stat_block = ctx.get_basichead(case_stat)?;
        let first = ctx.s(case_stat_block)?.exprents.as_ref().ok_or_else(|| DecompError::null("basic block without expressions"))?.first().copied();
        let expr = match first {
          Some(e) => e,
          None => continue,
        };
        let assign = match ctx.e(expr)?.as_assignment() {
          Some(a) => a.clone(),
          None => continue,
        };
        if !ctx.e(assign.left)?.is_var() || !is_pattern_matching_cast_assignment(ctx, head, expr)? {
          continue;
        }
        let var_ = assign.left;

        let mut operands: Vec<ExprId> = Vec::new();
        if ctx.e(assign.right)?.is_var() {
          let check = assign.right;
          if ctx.e(case_expr)?.is_const() {
            let bsa = bootstrap_arguments(ctx, value)?;
            let cv = ctx.e(case_expr)?.as_const().ok_or_else(|| DecompError::class_cast("not a const"))?.int_value()?;
            let idx = if cv == -1 { bsa.len() as i64 - 1 } else { cv as i64 };
            let arg = usize::try_from(idx)
              .ok()
              .and_then(|ix| bsa.get(ix))
              .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", idx, bsa.len())))?;
            if let Some(PooledConstant::Primitive(primitive)) = arg {
              if primitive.type_ == CONSTANT_CLASS {
                operands.push(check); // checking var
                let cls = cons::new_const(ctx, VARTYPE_CLASS, primitive.value.clone(), None)?;
                operands.push(cls);
                operands.push(var_); // pattern match var
                let cur = switch_data(ctx, stat)?.case_values.get(i).cloned().unwrap_or_default();
                if let Some(index) = cur.iter().position(|x| x.is_none()) {
                  let d = switch_data_mut(ctx, stat)?;
                  d.default_edge = None;
                  if let Some(list) = d.case_values.get_mut(i) {
                    list.remove(index);
                  }
                  let edges = d.case_edges.get_mut(i).ok_or_else(|| DecompError::index("case edge index"))?;
                  if index >= edges.len() {
                    return Err(DecompError::index(format!("Index {} out of bounds for length {}", index, edges.len())));
                  }
                  edges.remove(index);
                }
              }
            }
          }
        } else if let Some(cast) = ctx.e(assign.right)?.as_function() {
          operands.push(cast.operand(0)?); // checking var
          operands.push(cast.operand(1)?); // type
          operands.push(var_); // pattern match var
        }

        if !operands.is_empty() {
          let func = cons::new_function(ctx, FunctionType::Instanceof, operands, None);

          if let Some(l) = ctx.sm(case_stat_block)?.exprents.as_mut() {
            if !l.is_empty() {
              l.remove(0);
            }
          }

          // TODO: ssau representation
          // any shared nulls will be at the end, and patterns & defaults can't be shared,
          // so its safe to overwrite whatever's here
          set_case_value(ctx, stat, i, 0, Some(func))?;
        }
      }
    }
  }

  if let Some(dc) = default_case {
    // Default case statements are required to be last
    let d = switch_data_mut(ctx, stat)?;
    move_to_end(&mut d.case_values, dc)?;
    move_to_end(&mut d.case_statements, dc)?;
    move_to_end(&mut d.case_edges, dc)?;
    if dc < d.case_guards.len() {
      if matches!(d.case_guards.get(dc), Some(Some(_))) {
        while d.case_guards.len() < d.case_statements.len() {
          d.case_guards.push(None);
        }
        move_to_end(&mut d.case_guards, dc)?;
      } else {
        d.case_guards.remove(dc);
      }
    }
  }

  // go through bootstrap arguments to ensure types are correct & add enum/integer/string constants
  let bsa_list = bootstrap_arguments(ctx, value)?;
  for (i, bsa) in bsa_list.iter().enumerate() {
    // replace the constant with the value of i, which may not be at index i
    let mut replace_index = i;
    let case_values = switch_data(ctx, stat)?.case_values.clone();
    for case_value_set in &case_values {
      let first = *case_value_set.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
      if let Some(f) = first {
        if let Some(c) = ctx.e(f)?.as_const() {
          if matches!(c.value, ConstValue::Int(v) if v as i64 == i as i64) {
            // List.indexOf uses List.equals
            let mut pos = None;
            for (k, l) in case_values.iter().enumerate() {
              if case_lists_equal(ctx, l, case_value_set)? {
                pos = Some(k);
                break;
              }
            }
            replace_index = pos.ok_or_else(|| DecompError::index("Index -1 out of bounds"))?;
          }
        }
      }
    }

    // either an integer, String, or Class
    let p = match bsa {
      Some(PooledConstant::Primitive(p)) => p,
      _ => continue,
    };
    let mut new_value: Option<ExprId> = None;
    match p.type_ {
      CONSTANT_INTEGER => {
        let v = match &p.value {
          ConstValue::Int(v) => *v,
          other => return Err(DecompError::class_cast(format!("{:?} cannot be cast to java.lang.Integer", other))),
        };
        new_value = Some(cons::new_const_int(ctx, v, false, None)?);
      }
      CONSTANT_STRING => {
        if is_enum_switch {
          let type_name = get_expr_type(ctx, real_selector)?.val().to_string();
          let descriptor = FieldDescriptor::parse(&format!("L{};", type_name))?;
          let name = match &p.value {
            ConstValue::Str(s) => s.clone(),
            ConstValue::None => return Err(DecompError::null("null bootstrap argument")),
            other => return Err(DecompError::class_cast(format!("{:?} is not a String", other))),
          };
          new_value = Some(cons::new_field_full(ctx, &name, &type_name, true, None, descriptor, None, false, false));
        } else {
          new_value = Some(cons::new_const(ctx, VARTYPE_STRING, p.value.clone(), None)?);
        }

        // Switch on string that's a pattern match (e.g. has a null case) is structured as a pattern match where each string in the bootstrap index maps to case value with the index as the matched value.
        // See TestPatternMatchSwitchString for context.
        replace_index = get_index(ctx, i, &switch_data(ctx, stat)?.case_values.clone())?;
      }
      CONSTANT_CLASS => {
        // may happen if the switch head is a supertype of the pattern
        let list = switch_data(ctx, stat)?.case_values.get(replace_index).cloned().ok_or_else(|| DecompError::index("case value index"))?;
        let mut all_const = true;
        for x in &list {
          match x {
            Some(e) if ctx.e(*e)?.is_const() => {}
            _ => {
              all_const = false;
              break;
            }
          }
        }
        if all_const {
          let class_name = p.value.as_str().ok_or_else(|| DecompError::class_cast("class constant is not a String"))?;
          let cast_type = VarType::new(CodeType::Object, 0, Some(class_name));
          let tc = cons::new_const(ctx, cast_type.clone(), ConstValue::None, None)?;
          let index = ctx.next_var_index()?;
          let vp = ctx.cur.var_processor;
          let v = cons::new_var(ctx, index, Some(cast_type), vp, None);
          new_value = Some(cons::new_function(ctx, FunctionType::Instanceof, vec![real_selector, tc, v], None));
        }
      }
      _ => return Err(DecompError::illegal_state("Assertion failed: unexpected case")),
    }
    if let Some(nvx) = new_value {
      // make sure we replace the right constant, null can be shared with anything
      let list = switch_data(ctx, stat)?.case_values.get(replace_index).cloned().ok_or_else(|| DecompError::index("case value index"))?;
      let mut new_list = Vec::with_capacity(list.len());
      for u in list {
        let replace = match u {
          Some(e) => match ctx.e(e)?.as_const() {
            Some(c) => get_expr_type(ctx, e)?.type_family == TypeFamily::Integer && c.int_value()? as i64 == i as i64,
            None => false,
          },
          None => false,
        };
        new_list.push(if replace { Some(nvx) } else { u });
      }
      if let Some(slot) = switch_data_mut(ctx, stat)?.case_values.get_mut(replace_index) {
        *slot = new_list;
      }
    }
  }

  let mut replace_with = stat;
  let mut parent = ctx.s(stat)?.parent;
  if let Some(p) = parent {
    if ctx.s(p)?.type_ == StatementType::Sequence && ctx.s(p)?.stats.len() == 2 && *ctx.s(p)?.stats.at(0)? == stat {
      let second = *ctx.s(p)?.stats.at(1)?;
      if ctx.s(second)?.type_ == StatementType::BasicBlock {
        if let Some([only]) = ctx.s(second)?.exprents.as_deref() {
          if matches!(ctx.e(*only)?.as_exit(), Some(x) if x.value.is_some()) {
            replace_with = p;
            parent = ctx.s(p)?.parent;
          }
        }
      }
    }
  }
  if let Some(p) = parent {
    if guarded && ctx.s(p)?.type_ == StatementType::Do {
      // remove the enclosing while(true) loop of a guarded switch
      ctx.replace_with(p, replace_with)?;
      // FIXME: this replacement code looks wrong, doesn't get any coverage in tests
      // update continue-loops into break-switches
      for edge in ctx.get_predecessor_edges(stat, TYPE_CONTINUE)? {
        ctx.edge_change_type(edge, TYPE_BREAK)?;
      }
    }
  }

  // Try to inline:
  // var stackVar = ...
  // Objects.requireNonNull(stackVar)
  // var var1 = stackVar
  // switch (var1) {
  //
  // to:
  // switch (...) {
  let old_selector = real_selector;
  let mut basic_head = ctx.get_basichead(stat)?;
  // In the case of a guarded switch the synthetic variable assignment and requireNonNull is in the previous statement
  if ctx.s(basic_head)?.exprents.as_ref().ok_or_else(|| DecompError::null("basic block without expressions"))?.is_empty() {
    let edges = ctx.get_predecessor_edges(replace_with, TYPE_REGULAR)?;
    if let [only] = edges.as_slice() {
      let src = ctx.edge(*only)?.source;
      if ctx.s(src)?.type_ == StatementType::BasicBlock {
        basic_head = src;
      }
    }
  }
  // inline head
  if ctx.e(real_selector)?.is_var() {
    let last = ctx.s(basic_head)?.exprents.as_ref().and_then(|l| l.last().copied());
    if let Some(last) = last {
      if let Some(assignment) = ctx.e(last)?.as_assignment().cloned() {
        let assigned = assignment.left;
        if ctx.e(assigned)?.is_var() && ops::equals(ctx, real_selector, assigned)? {
          let mut whitelist = vec![assigned];
          let case_values = switch_data(ctx, stat)?.case_values.clone();
          for exp in case_values.iter().flatten().flatten() {
            if let Some(func) = ctx.e(*exp)?.as_function() {
              if func.func_type == FunctionType::Instanceof {
                let op0 = func.operand(0)?;
                if ctx.e(op0)?.is_var() && ops::equals(ctx, op0, real_selector)? {
                  whitelist.push(op0);
                }
              }
            }
          }
          if !var::is_var_referenced_in_stat(ctx, real_selector, root, &whitelist)? {
            real_selector = assignment.right;
            if let Some(l) = ctx.sm(basic_head)?.exprents.as_mut() {
              l.pop();
            }
          }
        }
      }
    }
  }

  if old_selector != real_selector {
    // Replace the original selector with the new selector in instanceof check in case values
    let case_values = switch_data(ctx, stat)?.case_values.clone();
    for exp in case_values.iter().flatten().flatten() {
      let op0 = match ctx.e(*exp)?.as_function() {
        Some(f) if f.func_type == FunctionType::Instanceof => f.operand(0)?,
        _ => continue,
      };
      if ops::equals(ctx, op0, old_selector)? {
        if let Some(f) = ctx.em(*exp)?.as_function_mut() {
          if let Some(slot) = f.lst_operands.get_mut(0) {
            *slot = real_selector;
          }
        }
      }
    }
  }

  // SwitchBootstraps.typeSwitch(o, var1) -> o
  if let Some(h) = ctx.em(head)?.as_switch_head_mut() {
    h.value = real_selector;
  }
  Ok(true)
}

fn set_case_value(ctx: &mut Ctx, stat: StatId, case: usize, index: usize, value: Option<ExprId>) -> Result<()> {
  let d = switch_data_mut(ctx, stat)?;
  let list = d.case_values.get_mut(case).ok_or_else(|| DecompError::index("case value index"))?;
  let slot = list.get_mut(index).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", index)))?;
  *slot = value;
  Ok(())
}

/// `list.add(list.remove(index))`
fn move_to_end<T>(list: &mut Vec<T>, index: usize) -> Result<()> {
  if index >= list.len() {
    return Err(DecompError::index(format!("Index {} out of bounds for length {}", index, list.len())));
  }
  let e = list.remove(index);
  list.push(e);
  Ok(())
}

fn get_index(ctx: &Ctx, check: usize, values: &[Vec<Option<ExprId>>]) -> Result<usize> {
  for (i, list) in values.iter().enumerate() {
    for exp in list.iter().flatten() {
      if let Some(c) = ctx.e(*exp)?.as_const() {
        if matches!(c.value, ConstValue::Int(v) if v as i64 == check as i64) {
          return Ok(i);
        }
      }
    }
  }
  Err(DecompError::illegal_state("Unexpected case in switch pattern matching"))
}

fn eliminate_guard_ref(ctx: &mut Ctx, stat: StatId, guards: &mut HashMap<usize, ExprId>, reference: (StatId, ExprId), simulate: bool) -> Result<bool> {
  // a guard takes the form of exactly
  // `if (!guardCond) { idx = __thisIdx + 1; break; }`
  // at the start of that branch
  // alternatively, it can be inverted as `if (guardCond) { /* regular case code... */ break; } idx = __thisIdx + 1;`
  if ctx.e(reference.1)?.as_assignment().is_none() {
    return Ok(false);
  }
  let assign_stat = reference.0;

  // If a record pattern contains an `instanceof` check then a guard is used so
  // attempt to eliminate it
  let case_statements = switch_data(ctx, stat)?.case_statements.clone();
  for (i, cs) in case_statements.iter().enumerate() {
    if ctx.contains_statement(*cs, assign_stat)? {
      let pattern = identify_switch_record_pattern_match(ctx, stat, *cs, simulate)?;
      if let Some(p) = pattern {
        if !simulate {
          guards.insert(i, p);
        }
        return Ok(true);
      }
      break;
    }
  }

  // Note: This can probably be checked earlier
  if ctx.get_all_predecessor_edges(assign_stat)?.len() > 1 {
    return Ok(false);
  }
  // check if the assignment follows the guard layout
  let mut parent = ctx.s(assign_stat)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
  // sometimes the assignment is after the `if` and it's condition is inverted [see TestSwitchPatternMatchingInstanceof1/2/3]
  let mut invert = true;
  if ctx.s(parent)?.type_ == StatementType::Sequence && ctx.s(parent)?.stats.len() == 2 && *ctx.s(parent)?.stats.at(1)? == assign_stat {
    parent = *ctx.s(parent)?.stats.at(0)?;
    invert = false;
  }

  // the assignment should be alone in a basic block, contained in an `if`, contained in a sequence, within the `switch`
  let assign_alone = ctx.s(assign_stat)?.type_ == StatementType::BasicBlock
    && ctx.s(assign_stat)?.exprents.as_ref().map(|l| l.len() == 1).unwrap_or(false);
  let parent_if = match ctx.s(parent)?.as_if() {
    Some(d) => d.iftype == IFTYPE_IF && d.ifstat.is_some(),
    None => false,
  };
  let grand = ctx.s(parent)?.parent;
  let grand_seq_in_switch = match grand {
    Some(g) => ctx.s(g)?.type_ == StatementType::Sequence && ctx.s(g)?.parent == Some(stat),
    None => false,
  };

  if assign_alone && parent_if && grand_seq_in_switch {
    let continue_edge = *ctx
      .get_successor_edges(assign_stat, TYPE_CONTINUE)?
      .first()
      .ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
    let next = ctx.edge(continue_edge)?.destination;
    if Some(next) == ctx.s(stat)?.parent {
      let guard_if = parent;
      // the condition of the `if` is the guard condition (usually inverted)
      let mut guard_exprent = if_::condition(ctx, head_exprent(ctx, guard_if)?)?;
      // find which case branch we're in (to assign the guard to)
      for (i, cs) in case_statements.iter().enumerate() {
        if !ctx.contains_statement(*cs, reference.0)? {
          continue;
        }
        if simulate {
          // we're not actually removing the guard yet
          return Ok(true);
        }
        // the assignment of the pattern variable may be inside the `if`, take it out and add it to the next statement
        let gfirst = *ctx.s(guard_if)?.stats.at(0)?;
        let guard_exprs = ctx.s(gfirst)?.exprents.clone().ok_or_else(|| DecompError::null("statement without expressions"))?;
        // the assignment might also just not exist, if the switch head is a supertype of the pattern
        let carry_exprs: Vec<ExprId> = guard_exprs.first().copied().into_iter().collect();

        // remove the continue edge
        ctx.edge_remove(continue_edge)?;

        // eliminate the guard `if`
        let gparent = ctx.s(guard_if)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
        ctx.sm(gparent)?.stats.remove(0)?;

        let next_stat;
        if invert {
          // normally the guard condition is inverted, re-invert it here
          let bc = ctx.e(guard_exprent)?.bytecode.clone();
          guard_exprent = cons::new_function1(ctx, FunctionType::BoolNot, guard_exprent, bc.as_ref());
          next_stat = *ctx.s(gparent)?.stats.at(0)?;
        } else {
          next_stat = ctx.s(guard_if)?.as_if().and_then(|d| d.ifstat).ok_or_else(|| DecompError::null("if statement without body"))?;
          // remove assignment
          ctx.sm(gparent)?.stats.remove(0)?;
          ctx.sm(gparent)?.stats.add(next_stat);
        }

        guards.insert(i, guard_exprent);
        ctx.sm(gparent)?.first = Some(next_stat);
        for edge in ctx.get_all_predecessor_edges(next_stat)? {
          ctx.edge_remove(edge)?;
        }
        // add the pattern variable assignment (or case statement for inverted cases) to next statement
        let bh = ctx.get_basichead(next_stat)?;
        if let Some(l) = ctx.sm(bh)?.exprents.as_mut() {
          for (k, e) in carry_exprs.iter().enumerate() {
            l.insert(k, *e);
          }
        }
        return Ok(true);
      }
    }
  } else if parent == stat {
    // an `&& false` guard leaves us with nothing but an assignment and break
    // get the branch we're in
    for (i, cs) in case_statements.iter().enumerate() {
      if !ctx.contains_statement(*cs, reference.0)? {
        continue;
      }
      if simulate {
        return Ok(true);
      }
      let f = cons::new_const_int(ctx, 0, true, None)?;
      guards.insert(i, f);
      let replaced = ctx.replace_with_empty(reference.0)?;
      let fs = ctx.get_first_successor(replaced)?;
      ctx.edge_remove(fs)?;
      let sparent = ctx.s(stat)?.parent.ok_or_else(|| DecompError::null("switch without parent"))?;
      let label_edges: Vec<_> = ctx.s(sparent)?.label_edges.iter().copied().collect();

      // This block is technically unreachable, but most code doesn't
      // really handle that. So a break edge, mirroring the others
      // is added
      let mut multiple_successors = false;
      let mut target: Option<StatId> = None;
      for edge in label_edges {
        let e = ctx.edge(edge)?;
        if e.type_ != TYPE_BREAK {
          continue;
        }
        match target {
          None => target = Some(e.destination),
          Some(t) if e.destination != t => {
            // inconsistent break targets
            multiple_successors = true;
            break;
          }
          _ => {}
        }
      }

      if let (Some(t), false) = (target, multiple_successors) {
        // all breaks go to the same place, so we also add a break to there to help other stages
        ctx.add_new_successor(replaced, StatEdge::with_closure(TYPE_BREAK, replaced, t, Some(sparent)))?;
      }
      // else: no break targets, or multiple targets to use
      // TODO: figure out how to handle this
      return Ok(true);
    }
  }
  Ok(false)
}

fn identify_switch_record_pattern_match(ctx: &mut Ctx, stat: StatId, statement: StatId, simulate: bool) -> Result<Option<ExprId>> {
  let head = ctx.get_basichead(statement)?;
  let first = match &ctx.s(head)?.exprents {
    Some(e) if !e.is_empty() => *e.first().ok_or_else(|| DecompError::index("expression"))?,
    _ => return Ok(None),
  };

  let assigned = match ctx.e(first)?.as_assignment() {
    Some(a) => a.left,
    None => return Ok(None),
  };
  if !ctx.e(assigned)?.is_var() {
    return Ok(None);
  }
  let t = get_expr_type(ctx, assigned)?;
  let pattern = if_pattern_match_processor::identify_record_pattern_match(ctx, stat, statement, assigned, &t, simulate)?;
  if pattern.is_some() && !simulate {
    if let Some(l) = ctx.sm(head)?.exprents.as_mut() {
      if !l.is_empty() {
        l.remove(0);
      }
    }
  }
  Ok(pattern)
}

fn is_switch_pattern_match(ctx: &Ctx, head: ExprId) -> Result<bool> {
  let value = ctx.e(head)?.as_switch_head().map(|h| h.value).ok_or_else(|| DecompError::class_cast("not a SwitchHeadExprent"))?;
  Ok(match ctx.e(value)?.as_invocation() {
    // TODO: test for SwitchBootstraps properly
    Some(invoc) => invoc.invocation_type == InvocationType::Dynamic && (invoc.name == "typeSwitch" || invoc.name == "enumSwitch"),
    None => false,
  })
}

/// `hasPatternMatch(root)`
pub fn has_pattern_match(ctx: &Ctx, root: StatId) -> Result<bool> {
  let mt = ctx.s(root)?.as_root().map(|r| r.mt.clone()).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;
  Ok(mt.bytecode_version.has_switch_pattern_match() && decompiler_context::get_option(prefs::PATTERN_MATCHING))
}

fn is_pattern_matching_cast_assignment(ctx: &Ctx, switch_head: ExprId, assignment: ExprId) -> Result<bool> {
  let right = ctx.e(assignment)?.as_assignment().map(|a| a.right).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
  if let Some(v) = ctx.e(right)?.as_var() {
    return ops::contains_var(ctx, switch_head, v.var_version_pair());
  }
  if let Some(func) = ctx.e(right)?.as_function() {
    if func.func_type != FunctionType::Cast {
      return Ok(false);
    }
    // We expect the assignment to be a literal `n = (Type) m`.
    // Any other operands are not allowed in simple pattern matching.
    if func.lst_operands.len() < 2 {
      return Ok(false);
    }
    let op0 = func.operand(0)?;
    let switch_head_ref = match ctx.e(op0)?.as_var() {
      Some(v) => v.var_version_pair(),
      None => return Ok(false),
    };
    if !ctx.e(func.operand(1)?)?.is_const() {
      return Ok(false);
    }
    // Not the switch head var ref
    return ops::contains_var(ctx, switch_head, switch_head_ref);
  }
  Ok(false)
}
