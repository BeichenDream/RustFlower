//! Port of `SwitchHelper`: resugaring of switches on enums (switch maps) and on strings
//! (hash code switches).

use std::collections::VecDeque;
use foldhash::{HashMap, HashMapExt};
use std::sync::Arc;

use crate::code::code_constants::{ACC_ENUM, ACC_FINAL, ACC_STATIC, ACC_SYNTHETIC, CLINIT_NAME};
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::ir::ctx::Ctx;
use crate::ir::{Arena, EdgeId, ExprId, MethodId, NodeId, StatId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{if_, ops, var, ExitType, FunctionType};
use crate::modules::decompiler::flow::flatten_statements_helper::FlattenStatementsHelper;
use crate::modules::decompiler::if_pattern_match_processor;
use crate::modules::decompiler::stat_edge::{TYPE_BREAK, TYPE_REGULAR};
use crate::modules::decompiler::stats::{switch_stat, SwitchData, StatementType, IFTYPE_IFELSE};
use crate::structs::consts::ConstValue;
use crate::structs::gen::descriptor::FieldDescriptor;
use crate::structs::gen::var_type::{TypeFamily, VarType, VARTYPE_INT, VARTYPE_NULL};
use crate::structs::struct_class::StructMethod;
use crate::util::java_hash;

pub const STATIC_FINAL_SYNTHETIC: i32 = ACC_STATIC | ACC_FINAL | ACC_SYNTHETIC;

fn switch_data(ctx: &Ctx, stat: StatId) -> Result<&SwitchData> {
  ctx.s(stat)?.as_switch().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))
}

fn switch_data_mut(ctx: &mut Ctx, stat: StatId) -> Result<&mut SwitchData> {
  ctx.sm(stat)?.as_switch_mut().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))
}

fn switch_head(ctx: &Ctx, stat: StatId) -> Result<ExprId> {
  let head = switch_data(ctx, stat)?.head.ok_or_else(|| DecompError::null("switch statement without head"))?;
  if ctx.e(head)?.as_switch_head().is_none() {
    return Err(DecompError::class_cast("not a SwitchHeadExprent"));
  }
  Ok(head)
}

fn switch_head_value(ctx: &Ctx, head: ExprId) -> Result<ExprId> {
  ctx.e(head)?.as_switch_head().map(|h| h.value).ok_or_else(|| DecompError::class_cast("not a SwitchHeadExprent"))
}

fn exprs_of(ctx: &Ctx, stat: StatId) -> Result<Option<Vec<ExprId>>> {
  Ok(ctx.s(stat)?.exprents.clone())
}

/// `List.remove(Object)` on the body expressions of a statement.
fn remove_equal_exprent(ctx: &mut Ctx, stat: StatId, e: ExprId) -> Result<()> {
  let list = exprs_of(ctx, stat)?.ok_or_else(|| DecompError::null("statement without expressions"))?;
  for (i, x) in list.iter().enumerate() {
    if ops::equals(ctx, *x, e)? {
      if let Some(l) = ctx.sm(stat)?.exprents.as_mut() {
        if i < l.len() {
          l.remove(i);
        }
      }
      break;
    }
  }
  Ok(())
}

/// `simplifySwitches(stat, mt, root)`
pub fn simplify_switches(ctx: &mut Ctx, stat: StatId, mt: &Arc<StructMethod>, root: StatId) -> Result<bool> {
  let _g = crate::util::depth::guard()?;
  let mut ret = false;
  if ctx.s(stat)?.type_ == StatementType::Switch {
    ret = simplify(ctx, stat, mt, root)?;
  }

  let mut i = 0usize;
  while i < ctx.s(stat)?.stats.len() {
    let st = *ctx.s(stat)?.stats.at(i)?;
    ret |= simplify_switches(ctx, st, mt, root)?;
    i += 1;
  }
  Ok(ret)
}

// ----------------------------------------------------------------------------
// java.util.HashMap<Exprent, Exprent> emulation for the enum switch map
// ----------------------------------------------------------------------------

/// `VarType.hashCode()`
fn var_type_hash(t: &VarType) -> i32 {
  let mut result: i32 = 1;
  result = result.wrapping_mul(37).wrapping_add(t.type_ as i32);
  result = result.wrapping_mul(37).wrapping_add(t.array_dim);
  let vh = t.value.as_deref().map(java_hash::string_hash).unwrap_or(0);
  result.wrapping_mul(37).wrapping_add(vh)
}

/// `ConstExprent.hashCode()`; other expressions use identity hash codes (`None`).
fn const_hash(ctx: &Ctx, id: ExprId) -> Result<Option<i32>> {
  let c = match ctx.e(id)?.as_const() {
    Some(c) => c,
    None => return Ok(None),
  };
  let vh = match &c.value {
    ConstValue::None => 0,
    ConstValue::Int(i) => *i,
    ConstValue::Long(l) => java_hash::long_hash(*l),
    ConstValue::Float(f) => java_hash::float_hash(*f),
    ConstValue::Double(d) => java_hash::double_hash(*d),
    ConstValue::Str(s) => java_hash::string_hash(s),
  };
  Ok(Some(var_type_hash(&c.const_type).wrapping_mul(31).wrapping_add(vh)))
}

struct ExprHashMap {
  /// (key, hash, value) in insertion order
  entries: Vec<(ExprId, Option<i32>, Option<ExprId>)>,
  initial_capacity: usize,
}

impl ExprHashMap {
  fn new(initial_capacity: usize) -> Self {
    ExprHashMap { entries: Vec::new(), initial_capacity }
  }

  fn find(&self, ctx: &mut Ctx, key: ExprId) -> Result<Option<usize>> {
    let h = const_hash(ctx, key)?;
    for (i, (k, kh, _)) in self.entries.iter().enumerate() {
      if *k == key {
        return Ok(Some(i));
      }
      if h.is_some() && *kh == h && ops::equals(ctx, key, *k)? {
        return Ok(Some(i));
      }
    }
    Ok(None)
  }

  fn put(&mut self, ctx: &mut Ctx, key: ExprId, value: Option<ExprId>) -> Result<()> {
    match self.find(ctx, key)? {
      Some(i) => {
        if let Some(e) = self.entries.get_mut(i) {
          e.2 = value;
        }
      }
      None => {
        let h = const_hash(ctx, key)?;
        self.entries.push((key, h, value));
      }
    }
    Ok(())
  }

  fn get(&self, ctx: &mut Ctx, key: ExprId) -> Result<Option<ExprId>> {
    Ok(match self.find(ctx, key)? {
      Some(i) => self.entries.get(i).and_then(|e| e.2),
      None => None,
    })
  }

  /// `keySet()` in Java iteration order (identity hashes are approximated by the expression id).
  fn keys(&self) -> Vec<ExprId> {
    let hashes: Vec<i32> = self.entries.iter().map(|(k, h, _)| h.unwrap_or(k.0 as i32)).collect();
    java_hash::hash_map_iteration_order(&hashes, Some(self.initial_capacity))
      .into_iter()
      .filter_map(|i| self.entries.get(i).map(|e| e.0))
      .collect()
  }
}

/// `MethodWrapper.getOrBuildGraph()` + `iterateExprents` over the top level expressions.
fn iterate_method_exprents<F>(ctx: &mut Ctx, method: MethodId, mut f: F) -> Result<()>
where
  F: FnMut(&mut Ctx, ExprId) -> Result<()>,
{
  let root = match ctx.method(method)?.root {
    Some(r) => r,
    None => return Ok(()),
  };
  let mut graph = match ctx.method_mut(method)?.graph.take() {
    Some(g) => g,
    None => FlattenStatementsHelper::build(ctx, root)?,
  };
  let res = graph.iterate_exprents(ctx, |ctx, e| {
    f(ctx, e)?;
    Ok(0)
  });
  ctx.method_mut(method)?.graph = Some(graph);
  res.map(|_| ())
}

/// Imports collected (key, value) pairs of another arena into the active one.
fn import_pairs(ctx: &mut Ctx, src: Option<&Arena>, pairs: Vec<(ExprId, Option<ExprId>)>) -> Result<Vec<(ExprId, Option<ExprId>)>> {
  let src = match src {
    None => return Ok(pairs),
    Some(s) => s,
  };
  let mut res = Vec::with_capacity(pairs.len());
  for (k, v) in pairs {
    let nk = ctx.import_expr(src, k)?;
    let nv = match v {
      Some(v) => Some(ctx.import_expr(src, v)?),
      None => None,
    };
    res.push((nk, nv));
  }
  Ok(res)
}

/// Switch map built with a static field (`$SwitchMap$...` in javac / `WhenMappings` in Kotlin).
fn collect_field_mapping(ctx: &mut Ctx, class_node: NodeId, method: MethodId, array_field: ExprId) -> Result<Vec<(ExprId, Option<ExprId>)>> {
  let foreign = ctx.is_foreign_node(class_node)?;
  // the array field is compared with expressions of the switch map class
  let mut tmp = Arena::new();
  let field_in_tmp = if foreign { Some(tmp.import_expr_from(&ctx.arena, array_field)?) } else { None };

  ctx.with_node_arena(
    class_node,
    |ctx| {
      let array_field = match field_in_tmp {
        Some(f) => ctx.import_expr(&tmp, f)?,
        None => array_field,
      };
      let root = ctx.method(method)?.root.ok_or_else(|| DecompError::null("method without root"))?;
      // The enum array field's assignments if the field is built with a temporary local variable.
      // We need this to find the array field's values from the container class.
      let mut field_assignments = get_assignments_of_within_one_statement(ctx, root, array_field)?;
      // If assigned more than once => not what we're looking for and discard the list
      if field_assignments.len() > 1 {
        field_assignments.clear();
      }

      // Keep track of whether the assignment of the array field has already happened.
      // The same local variable might be used for multiple arrays (like with Kotlin, for example.)
      let mut field_assignment_encountered = false;
      let mut pairs: Vec<(ExprId, Option<ExprId>)> = Vec::new();

      iterate_method_exprents(ctx, method, |ctx, exprent| {
        let (left, right) = match ctx.e(exprent)?.as_assignment() {
          Some(a) => (a.left, a.right),
          None => return Ok(()),
        };
        if let Some(arr) = ctx.e(left)?.as_array().cloned() {
          let assignment_array = arr.array;
          // If the assignment target is a field, we have the assignment we want.
          let mut targets_field = ops::equals(ctx, assignment_array, array_field)?;

          // If the target is a local variable, this gets more complicated.
          // Kotlin (as mentioned above) creates its enum arrays by storing the array
          // in a local first, so we need to check if the variable is later uniquely
          // assigned to the enum array.
          if !targets_field && ctx.e(assignment_array)?.is_var() && !field_assignment_encountered {
            for fa in &field_assignments {
              let fr = ctx.e(*fa)?.as_assignment().map(|a| a.right).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
              if ops::equals(ctx, fr, assignment_array)? {
                targets_field = true;
                break;
              }
            }
          }

          if targets_field {
            if let Some(inv) = ctx.e(arr.index)?.as_invocation() {
              pairs.push((right, inv.instance));
            }
          }
        } else {
          for fa in &field_assignments {
            if ops::equals(ctx, *fa, exprent)? {
              field_assignment_encountered = true;
              break;
            }
          }
        }
        Ok(())
      })?;
      Ok(pairs)
    },
    import_pairs,
  )
}

/// Switch map built with a synthetic method (`$SWITCH_TABLE$...` in ECJ).
fn collect_invocation_mapping(ctx: &mut Ctx, class_node: NodeId, method: MethodId) -> Result<Vec<(ExprId, Option<ExprId>)>> {
  ctx.with_node_arena(
    class_node,
    |ctx| {
      let mut pairs: Vec<(ExprId, Option<ExprId>)> = Vec::new();
      iterate_method_exprents(ctx, method, |ctx, exprent| {
        let (left, right) = match ctx.e(exprent)?.as_assignment() {
          Some(a) => (a.left, a.right),
          None => return Ok(()),
        };
        if let Some(arr) = ctx.e(left)?.as_array() {
          let inv = ctx.e(arr.index)?.as_invocation().ok_or_else(|| DecompError::class_cast("array index is not an InvocationExprent"))?;
          pairs.push((right, inv.instance));
        }
        Ok(())
      })?;
      Ok(pairs)
    },
    import_pairs,
  )
}

fn simplify(ctx: &mut Ctx, switch_statement: StatId, mt: &Arc<StructMethod>, root: StatId) -> Result<bool> {
  if simplify_switch_on_enum_j21(ctx, switch_statement, root)? {
    return Ok(true);
  }

  let switch_head_exprent = switch_head(ctx, switch_statement)?;
  let value = switch_head_value(ctx, switch_head_exprent)?;
  let array = match get_enum_array_exprent(ctx, value, root)? {
    Some(a) => a,
    None => return try_simplify_string_switch(ctx, switch_statement, value),
  };

  let case_values = switch_data(ctx, switch_statement)?.case_values.clone();
  let mut mapping = ExprHashMap::new(case_values.len());
  let (arr_array, arr_index) = ctx.e(array)?.as_array().map(|a| (a.array, a.index)).ok_or_else(|| DecompError::class_cast("not an ArrayExprent"))?;

  if let Some(array_field) = ctx.e(arr_array)?.as_field().cloned() {
    if let Some(class_node) = ctx.class_node(&array_field.classname) {
      if let Some(class_wrapper) = ctx.node_wrapper(class_node)? {
        if let Some(wrapper) = ctx.wrapper(class_wrapper)?.get_method_wrapper(CLINIT_NAME, "()V") {
          if ctx.method(wrapper)?.root.is_some() {
            for (k, v) in collect_field_mapping(ctx, class_node, wrapper, arr_array)? {
              mapping.put(ctx, k, v)?;
            }
          }
        }
      }
    }
  } else {
    // Invocation
    let invocation = ctx.e(arr_array)?.as_invocation().cloned().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?;
    if let Some(class_node) = ctx.class_node(&invocation.classname) {
      match ctx.node_wrapper(class_node)? {
        Some(class_wrapper) => {
          if let Some(wrapper) = ctx.wrapper(class_wrapper)?.get_method_wrapper(&invocation.name, "()[I") {
            if ctx.method(wrapper)?.root.is_some() {
              for (k, v) in collect_invocation_mapping(ctx, class_node, wrapper)? {
                mapping.put(ctx, k, v)?;
              }
            }
          }
        }
        // Need to wait til last minute processing
        None => return Ok(false),
      }
    }
  }

  let mut nullable = false;
  let mut real_case_values: Vec<Vec<Option<ExprId>>> = Vec::with_capacity(case_values.len());
  for case_value in &case_values {
    let mut values: Vec<Option<ExprId>> = Vec::with_capacity(case_value.len());
    'cases: for exprent in case_value {
      let exprent = match exprent {
        None => {
          values.push(None);
          continue;
        }
        Some(e) => *e,
      };
      match mapping.get(ctx, exprent)? {
        Some(real_const) => {
          values.push(Some(ops::copy(ctx, real_const)?));
        }
        None => {
          if let Some(const_label) = ctx.e(exprent)?.as_const() {
            if const_label.const_type.type_family == TypeFamily::Integer {
              let int_label = const_label.int_value()?;
              // check for -1, used by nullable switches for the null branch
              if int_label == -1 {
                values.push(Some(cons::new_const(ctx, VARTYPE_NULL, ConstValue::None, None)?));
                nullable = true;
                continue;
              }
              // other values can show up in a `tableswitch`, such as in [-1, fall-through synthetic 0, 1, 2, ...]
              // they must have a valid value later though
              // TODO: more tests
              for key in mapping.keys() {
                let greater = match ctx.e(key)?.as_const() {
                  Some(kc) => kc.const_type.type_family == TypeFamily::Integer && kc.int_value()? > int_label,
                  None => false,
                };
                if greater {
                  values.push(Some(ops::copy(ctx, key)?));
                  continue 'cases;
                }
              }
            }
          }
          ctx.root_add_comment(root, "$VF: Unable to simplify switch on enum", true)?;
          decompiler_context::logger().write_message(
            &format!(
              "Unable to simplify switch on enum: {:?} not found, available: {} entries in method {} {}",
              exprent,
              mapping.entries.len(),
              mt.class_qualified_name,
              mt.name
            ),
            Severity::Error,
          );
          return Ok(false);
        }
      }
    }
    real_case_values.push(values);
  }
  switch_data_mut(ctx, switch_statement)?.case_values = real_case_values;

  let index_instance = ctx
    .e(arr_index)?
    .as_invocation()
    .ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?
    .instance
    .ok_or_else(|| DecompError::null("ordinal() without instance"))?;
  let new_expr = ops::copy(ctx, index_instance)?;
  ops::replace_exprent(ctx, switch_head_exprent, value, new_expr)?;
  let bc = ctx.e(value)?.bytecode.clone();
  ctx.em(new_expr)?.add_bytecode_offsets(bc.as_ref());

  // If we replaced the only use of the local var, the variable should be removed altogether.
  if ctx.e(value)?.is_var() {
    let mut references: Vec<(StatId, ExprId)> = Vec::new();
    find_exprents(ctx, root, |ctx, e| var::is_var_referenced_in_exprent(ctx, value, e, &[]), false, |st, e| references.push((st, e)))?;

    // If we only have one reference...
    if let [(rs, re)] = references.as_slice() {
      let (rs, re) = (*rs, *re);
      // ...and if it's just an assignment, remove it.
      if let Some(a) = ctx.e(re)?.as_assignment() {
        let left = a.left;
        if ops::equals(ctx, left, value)? {
          remove_equal_exprent(ctx, rs, re)?;
        }
      }
    }
  }

  // Java 17 preview uses a switch map and creates a synthetic variable if there is a null case
  let head = ctx.get_basichead(switch_statement)?;
  if nullable {
    let last = exprs_of(ctx, head)?.ok_or_else(|| DecompError::null("basic block without expressions"))?.last().copied();
    if let Some(last) = last {
      if let Some(assignment) = ctx.e(last)?.as_assignment().cloned() {
        let used_var = switch_head_value(ctx, switch_head_exprent)?;
        if ctx.e(assignment.left)?.is_var()
          && ctx.e(used_var)?.is_var()
          && ops::equals_versions(ctx, assignment.left, used_var)?
          && !var::is_var_referenced_in_stat(ctx, assignment.left, root, &[used_var])?
        {
          if let Some(l) = ctx.sm(head)?.exprents.as_mut() {
            l.pop();
          }
          if let Some(h) = ctx.em(switch_head_exprent)?.as_switch_head_mut() {
            h.value = assignment.right;
          }
        }
      }
    }
  }
  Ok(true)
}

// ----------------------------------------------------------------------------
// string switches
// ----------------------------------------------------------------------------

/// Switch on string gets compiled into two sequential switch statements.
/// The first is a switch on the hashcode of the string with the case statement
/// being the actual if equal to string literal check.
/// Hashcode collisions result in an else if chain.
/// The body of the if block sets the switch variable for the following switch.
///
/// The switch statement block has the case statements of the original switch
/// and may also be inlined directly into the first switch's default block.
///
/// It is not guaranteed to exist, for example if the cases return out of the switch statement.
/// In this scenario, instead of an intermediate variable the result is returned directly.
#[derive(Debug, Clone, Copy)]
enum StringSwitch {
  /// The standard type: two consecutive switch statements where the first switch yields an
  /// intermediate case variable that is used by the second switch.
  Split { first: StatId, target: StatId },
  /// The same as `Split` except the second switch is inlined into the first switch's default case block.
  InlineSplit { first: StatId, target: StatId },
  /// This is maybe suspected to be a Java 17 preview feature that isn't really seen anymore.
  NullableSplit { first: StatId, target: StatId, expr: ExprId, null_check: StatId },
  /// Similar to `Split` but the first switch contains all the necessary information, so a second isn't needed.
  Merged { first: StatId, target: StatId },
}

impl StringSwitch {
  fn first(&self) -> StatId {
    match self {
      StringSwitch::Split { first, .. }
      | StringSwitch::InlineSplit { first, .. }
      | StringSwitch::NullableSplit { first, .. }
      | StringSwitch::Merged { first, .. } => *first,
    }
  }

  fn target(&self) -> StatId {
    match self {
      StringSwitch::Split { target, .. }
      | StringSwitch::InlineSplit { target, .. }
      | StringSwitch::NullableSplit { target, .. }
      | StringSwitch::Merged { target, .. } => *target,
    }
  }

  fn is_merged(&self) -> bool {
    matches!(self, StringSwitch::Merged { .. })
  }
}

fn string_switch_match(ctx: &mut Ctx, stat: StatId) -> Result<Option<StringSwitch>> {
  // Split
  let edges = ctx.get_successor_edges(stat, TYPE_REGULAR)?;
  if let [only] = edges.as_slice() {
    let found = ctx.edge(*only)?.destination;
    if ctx.s(found)?.type_ == StatementType::Switch {
      let matched = StringSwitch::Split { first: stat, target: found };
      if string_switch_is_valid(ctx, &matched)? {
        return Ok(Some(matched));
      }
    }
  }

  // InlineSplit
  if let Some(default_edge) = switch_data(ctx, stat)?.default_edge {
    let default_dest = ctx.edge(default_edge)?.destination;
    let target = if ctx.s(default_dest)?.type_ == StatementType::Switch {
      Some(default_dest)
    } else if ctx.s(default_dest)?.type_ == StatementType::Sequence {
      let f = ctx.first(default_dest)?;
      if ctx.s(f)?.type_ == StatementType::Switch {
        Some(f)
      } else {
        None
      }
    } else {
      None
    };
    if let Some(target) = target {
      let matched = StringSwitch::InlineSplit { first: stat, target };
      if string_switch_is_valid(ctx, &matched)? {
        return Ok(Some(matched));
      }
    }
  }

  // NullableSplit
  if let Some(m) = match_nullable_split(ctx, stat)? {
    if string_switch_is_valid(ctx, &m)? {
      return Ok(Some(m));
    }
  }

  // Merged
  let matched = StringSwitch::Merged { first: stat, target: stat };
  Ok(if string_switch_is_valid(ctx, &matched)? { Some(matched) } else { None })
}

fn match_nullable_split(ctx: &mut Ctx, stat: StatId) -> Result<Option<StringSwitch>> {
  // if we're the only thing in an if statement,
  let parent = match ctx.s(stat)?.parent {
    Some(p) if ctx.s(p)?.type_ == StatementType::If => p,
    _ => return Ok(None),
  };
  if ctx.has_successor(stat, TYPE_REGULAR)? {
    return Ok(None);
  }

  // and it's a null check with `else` branch,
  let d = ctx.s(parent)?.as_if().cloned().ok_or_else(|| DecompError::class_cast("not an IfStatement"))?;
  let if_cond = if_::condition(ctx, d.head.ok_or_else(|| DecompError::null("if statement without head"))?)?;
  let func = match ctx.e(if_cond)?.as_function() {
    Some(f) if d.iftype == IFTYPE_IFELSE && f.func_type == FunctionType::Ne && f.lst_operands.len() == 2 => f.clone(),
    _ => return Ok(None),
  };

  let right = func.operand(1)?;
  if !ctx.e(right)?.is_const() || !get_expr_type(ctx, right)?.is_constant(&VARTYPE_NULL) {
    return Ok(None);
  }

  // and the `else` only assigns a variable,
  // the else branch of the containing `if` will have an assignment exprent to get the null case from
  let else_stat = match d.elsestat {
    Some(e) => e,
    None => return Ok(None),
  };
  if ctx.s(else_stat)?.type_ != StatementType::BasicBlock {
    return Ok(None);
  }
  let null_assign_expr = match exprs_of(ctx, else_stat)?.as_deref() {
    Some([only]) if ctx.e(*only)?.as_assignment().is_some() => *only,
    _ => return Ok(None),
  };

  let edges = ctx.get_successor_edges(parent, TYPE_REGULAR)?;
  let found = match edges.as_slice() {
    [only] => ctx.edge(*only)?.destination,
    _ => return Ok(None),
  };
  if ctx.s(found)?.type_ != StatementType::Switch {
    return Ok(None);
  }

  // then we're probably a nullable string-switch
  Ok(Some(StringSwitch::NullableSplit { first: stat, target: found, expr: null_assign_expr, null_check: parent }))
}

fn inv_instance(ctx: &Ctx, inv: ExprId) -> Result<ExprId> {
  ctx.e(inv)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an InvocationExprent"))?.instance.ok_or_else(|| DecompError::null("invocation without instance"))
}

/// `!(oper instanceof InvocationExprent condInvoc) || !condInvoc.getName().equals("equals")
///  || !condInvoc.getInstance().equals(head instance) && (dupVar != null && !condInvoc.getInstance().equals(dupVar))`
fn is_invalid_case_condition(ctx: &mut Ctx, oper: ExprId, head_instance: Option<ExprId>, dup_var: Option<ExprId>) -> Result<bool> {
  let name_ok = match ctx.e(oper)?.as_invocation() {
    Some(i) => i.name == "equals",
    None => return Ok(true),
  };
  if !name_ok {
    return Ok(true);
  }
  let instance = inv_instance(ctx, oper)?;
  let same_head = match head_instance {
    Some(h) => ops::equals(ctx, instance, h)?,
    None => false,
  };
  if same_head {
    return Ok(false);
  }
  match dup_var {
    Some(d) => Ok(!ops::equals(ctx, instance, d)?),
    None => Ok(false),
  }
}

fn string_switch_is_valid(ctx: &mut Ctx, sw: &StringSwitch) -> Result<bool> {
  // Is the first expression in the switch head a function call like `var0.hashCode()`?
  let first = sw.first();
  let first_head_val = switch_head_value(ctx, switch_head(ctx, first)?)?;
  let first_head_instance = match ctx.e(first_head_val)?.as_invocation() {
    Some(i) if i.name == "hashCode" && i.classname == "java/lang/String" => i.instance,
    _ => return Ok(false),
  };
  let first_case = *switch_data(ctx, first)?.case_statements.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
  if ctx.s(first_case)?.type_ != StatementType::If {
    return Ok(false);
  }

  // Get the intermediate variable used in all string-switch types other than merged.
  let mut intermediate: Option<ExprId> = None;
  if !sw.is_merged() {
    let tv = switch_head_value(ctx, switch_head(ctx, sw.target())?)?;
    if !ctx.e(tv)?.is_var() {
      return Ok(false);
    }
    intermediate = Some(tv);

    if let StringSwitch::NullableSplit { expr, .. } = sw {
      let left = ctx.e(*expr)?.as_assignment().map(|a| a.left).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
      if !ops::equals(ctx, left, tv)? {
        // wrong assignment across `if`
        return Ok(false);
      }
    }
  }

  // Get the synthetic duplicate variable sometimes used in the switch head exprent or the case if statements
  let possible_dup_var = find_synthetic_dup_var(ctx, sw)?.map(|r| r.tmp_var);

  // Validate all the case statements in the switch to make sure it matches the type.
  let (case_statements, case_edges, default_edge) = {
    let d = switch_data(ctx, first)?;
    (d.case_statements.clone(), d.case_edges.clone(), d.default_edge)
  };
  for (i, case_stat) in case_statements.iter().enumerate() {
    let curr_edge = case_edges.get(i).ok_or_else(|| DecompError::index("case edge index"))?;

    // Skip default case because we only determine a string-switch is valid based on all the cases with values.
    if let Some(de) = default_edge {
      if curr_edge.contains(&de) {
        continue;
      }
    }

    // Validate the case's if/else blocks
    let mut curr_stat = Some(*case_stat);
    let mut guard = 0usize;
    while let Some(cs) = curr_stat {
      guard += 1;
      if guard > ctx.arena.stats.len() + 1 {
        return Err(DecompError::illegal_state("cyclic if chain"));
      }
      let if_data = match ctx.s(cs)?.as_if() {
        Some(d) => d.clone(),
        None => return Ok(false),
      };

      let mut if_cond = if_::condition(ctx, if_data.head.ok_or_else(|| DecompError::null("if statement without head"))?)?;
      if let Some(f) = ctx.e(if_cond)?.as_function() {
        if f.func_type == FunctionType::Ne || f.func_type == FunctionType::BoolNot {
          if_cond = f.operand(0)?;
        }
      }

      if let Some(cond_func) = ctx.e(if_cond)?.as_function().cloned() {
        // If it's a func exprent and all operands do equals on the head exprent stack var
        for oper in &cond_func.lst_operands {
          if is_invalid_case_condition(ctx, *oper, first_head_instance, possible_dup_var)? {
            return Ok(false);
          }
        }
      } else if is_invalid_case_condition(ctx, if_cond, first_head_instance, possible_dup_var)? {
        // The if statement not containing an equals on the switch head exprent/duplicate stack var
        // with the case string means that this is not a string-switch.
        return Ok(false);
      }

      // TODO: If break checks might not be needed here anymore?
      let basichead = ctx.get_basichead(cs)?;
      let is_if_break = if_data.ifstat.is_none()
        && if_data.elsestat.is_none()
        && if_data.ifedge.is_some()
        && if_data.elseedge.is_none()
        && ctx.has_successor(basichead, TYPE_REGULAR)?
        && ctx.get_successor_edges(basichead, TYPE_BREAK)?.len() == 1;

      if !is_if_break {
        // Non if-break switches only have 1 statement inside the if (an assignment or return)
        let block = match if_data.ifstat {
          Some(s) => exprs_of(ctx, s)?,
          None => None,
        };
        let only = match block.as_deref() {
          Some([only]) => *only,
          _ => return Ok(false),
        };

        // Single/merged string-switch always has a return statement
        if sw.is_merged() && !is_const_return(ctx, only)? {
          return Ok(false);
        }

        // Split string-switch always has a variable assignment statement
        if !sw.is_merged() && !is_const_assign_with_var(ctx, only, intermediate)? {
          return Ok(false);
        }
      } else if let Some(default_case) = switch_stat::get_default_case(ctx, first)? {
        // If the break isn't pointing to the default block
        let default_break = *ctx.get_all_successor_edges(default_case)?.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
        let ifedge = if_data.ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))?;
        let (it, idest) = {
          let e = ctx.edge(ifedge)?;
          (e.type_, e.destination)
        };
        if it != TYPE_BREAK || idest != ctx.edge(default_break)?.destination {
          return Ok(false);
        }
      }

      // All of our desired checks have passed, we know for sure that it's a valid string-switch. Yippee!
      // Validate the else blocks if they exist as well because multiple hash collision use if-else chains.
      curr_stat = if_data.elsestat;
    }
  }
  Ok(true)
}

/// Tries to simplify a string switch
fn try_simplify_string_switch(ctx: &mut Ctx, switch_stat: StatId, switch_head_value: ExprId) -> Result<bool> {
  // Get the type of switch by matching against each type
  let switch_info = match string_switch_match(ctx, switch_stat)? {
    Some(s) => s,
    None => return Ok(false),
  };

  // Replace the target switch condition to the first.
  let target_head = switch_head(ctx, switch_info.target())?;
  let target_val = self::switch_head_value(ctx, target_head)?;
  let instance = inv_instance(ctx, switch_head_value)?;
  ops::replace_exprent(ctx, target_head, target_val, instance)?;

  // If it's merged, we need to unwrap the statements inside each if (which are returns usually).
  // Especially in the case of hashcode collisions, we need to change the case values differently as well
  // Then we can return safely, because there's nothing else to do.
  if switch_info.is_merged() {
    if !unwrap_merged_switch_cases(ctx, &switch_info)? {
      return Ok(false);
    }

    merge_duplicate_case_stats(ctx, &switch_info)?;
    remove_synthetic_dup_var(ctx, &switch_info)?;
    return Ok(true);
  }

  // Replace case values of target switch to the correct ones from first switch
  let case_map = get_string_switch_case_map(ctx, &switch_info)?;
  let real_case_values = get_string_switch_real_case_values(ctx, &switch_info, &case_map)?;
  switch_data_mut(ctx, switch_info.target())?.case_values = real_case_values;

  // Remove lingering variable that is now unused. This is the intermediate variable shared between both switches.
  let first_basic = ctx.get_basichead(switch_stat)?;
  if let Some(l) = ctx.sm(first_basic)?.exprents.as_mut() {
    l.pop();
  }

  // Remove all connecting edges to the removed elements.
  for e in ctx.get_all_predecessor_edges(first_basic)? {
    ctx.remove_predecessor(first_basic, e)?;
  }
  for e in ctx.get_all_successor_edges(first_basic)? {
    ctx.remove_successor(first_basic, e)?;
  }

  // Replace the target/replacement's basichead with the first's bc after replacing the switch,
  //   the basichead can sometimes be the target's, which means anything in the first basichead gets left behind.
  let target_basic = ctx.get_basichead(switch_info.target())?;
  let first_exprs = exprs_of(ctx, first_basic)?;
  if let (true, Some(fe)) = (ctx.s(target_basic)?.exprents.is_some(), first_exprs) {
    if let Some(t) = ctx.sm(target_basic)?.exprents.as_mut() {
      t.extend(fe);
    }
    if let Some(f) = ctx.sm(first_basic)?.exprents.as_mut() {
      f.clear();
    }
  }

  // The switch statement being in the default block has a parent sequence we want to keep.
  let mut replacement = first_basic;
  if let StringSwitch::InlineSplit { target, .. } = switch_info {
    replacement = match ctx.s(target)?.parent {
      Some(p) if ctx.s(p)?.type_ == StatementType::Sequence => p,
      _ => target,
    };
  }

  // Replace the entire first switch with the replacement
  for e in ctx.get_all_predecessor_edges(replacement)? {
    ctx.remove_predecessor(replacement, e)?;
  }
  ctx.replace_with(switch_stat, replacement)?;

  if let StringSwitch::NullableSplit { null_check, target, .. } = switch_info {
    // remove the containing `if` and not used edges
    let replaced = ctx.replace_with_empty(null_check)?;
    let label_edges: Vec<EdgeId> = ctx.s(replaced)?.label_edges.iter().copied().collect();
    for (k, e) in label_edges.iter().enumerate() {
      if k > 0 {
        // HashSet.forEach after removing an element through removeClosure()
        return Err(DecompError::illegal_state("nullable string switch has multiple label edges"));
      }
      ctx.remove_predecessor(target, *e)?;
      ctx.edge_remove_closure(*e)?;
    }
  }

  // Remove phantom references from old switch statement.
  // Ignore the first statement as that has been extracted out of the switch.
  for e in ctx.get_all_predecessor_edges(switch_info.target())? {
    let source = ctx.edge(e)?.source;
    if ctx.contains_statement(switch_stat, source)? && source != first_basic {
      ctx.remove_successor(source, e)?;
    }
  }

  remove_synthetic_dup_var(ctx, &switch_info)?;
  Ok(true)
}

fn unwrap_merged_switch_cases(ctx: &mut Ctx, switch_info: &StringSwitch) -> Result<bool> {
  let first = switch_info.first();
  let mut processed_cases_idx = 0usize;

  let mut i = 0usize;
  while i < switch_data(ctx, first)?.case_statements.len() {
    let stat = *switch_data(ctx, first)?.case_statements.get(i).ok_or_else(|| DecompError::index("case statement index"))?;
    i += 1;
    let root_if = match ctx.s(stat)?.as_if() {
      Some(d) => d.clone(),
      None => continue,
    };

    let ifstat = root_if.ifstat.ok_or_else(|| DecompError::null("if statement without body"))?;
    let only = match exprs_of(ctx, ifstat)?.as_deref() {
      Some([only]) => *only,
      _ => continue,
    };

    // If the only statement inside the if is a return
    match ctx.e(only)?.as_exit() {
      Some(x) if x.exit_type == ExitType::Return => {}
      _ => continue,
    }

    let mut curr_if = Some(stat);

    // Remove all case data for this case as we create new values/edges/stats later.
    switch_stat::remove_case(ctx, first, processed_cases_idx)?;

    // Remove normal edge between case and default block if it exists
    if ctx.has_successor(stat, TYPE_REGULAR)? {
      let e = *ctx.get_successor_edges(stat, TYPE_REGULAR)?.first().ok_or_else(|| DecompError::index("edge"))?;
      ctx.edge_remove(e)?;
    }

    // Process the if and optionally the if-else/else chain if it exists too
    let mut guard = 0usize;
    while let Some(ci) = curr_if {
      guard += 1;
      if guard > ctx.arena.stats.len() + 1 {
        return Err(DecompError::illegal_state("cyclic if chain"));
      }
      let cd = ctx.s(ci)?.as_if().cloned().ok_or_else(|| DecompError::class_cast("not an IfStatement"))?;
      let else_stat = match cd.elsestat {
        Some(e) if ctx.s(e)?.type_ == StatementType::If => Some(e),
        Some(_) => return Err(DecompError::class_cast("else statement is not an IfStatement")),
        None => None,
      };

      // Remove break that connects from the if to the block after the switch if it exists
      if ctx.has_successor(ci, TYPE_BREAK)? {
        let e = *ctx.get_successor_edges(ci, TYPE_BREAK)?.first().ok_or_else(|| DecompError::index("edge"))?;
        ctx.edge_remove(e)?;
      }

      // Disconnect any blocks connected to this if basichead (such as if stat, else stat, etc.)
      let bh = ctx.get_basichead(ci)?;
      for e in ctx.get_all_successor_edges(bh)? {
        ctx.edge_remove(e)?;
      }

      // Create a new case for it
      let mut cases: Vec<Option<ExprId>> = Vec::new();
      let if_cond = if_::condition(ctx, cd.head.ok_or_else(|| DecompError::null("if statement without head"))?)?;
      if let Some(cond_func) = ctx.e(if_cond)?.as_function().cloned() {
        for oper in &cond_func.lst_operands {
          if let Some(inv) = ctx.e(*oper)?.as_invocation() {
            cases.push(Some(inv.param(0)?));
          }
        }
      } else if let Some(inv) = ctx.e(if_cond)?.as_invocation() {
        cases.push(Some(inv.param(0)?));
      } else {
        return Ok(false);
      }

      let body = cd.ifstat.ok_or_else(|| DecompError::null("if statement without body"))?;
      switch_stat::add_case_at(ctx, first, processed_cases_idx, cases, body)?;

      processed_cases_idx += 1;
      curr_if = else_stat;
    }
  }
  Ok(processed_cases_idx > 0)
}

fn merge_duplicate_case_stats(ctx: &mut Ctx, switch_info: &StringSwitch) -> Result<()> {
  let first = switch_info.first();
  let mut i = 0usize;
  while i < switch_data(ctx, first)?.case_statements.len() {
    let stat = *switch_data(ctx, first)?.case_statements.get(i).ok_or_else(|| DecompError::index("case statement index"))?;

    let stat_exprs = exprs_of(ctx, stat)?;
    if matches!(&stat_exprs, Some(l) if l.len() != 1) {
      i += 1;
      continue;
    }

    let mut j = i + 1;
    while j < switch_data(ctx, first)?.case_statements.len() {
      let next = *switch_data(ctx, first)?.case_statements.get(j).ok_or_else(|| DecompError::index("case statement index"))?;
      let next_first = match exprs_of(ctx, next)? {
        Some(l) if !l.is_empty() => l.first().copied(),
        _ => None,
      };
      // If they contain the same exact exprent, merge the next's case value into the current stat's case list
      let same = match next_first {
        Some(nf) => {
          let sf = *stat_exprs
            .as_ref()
            .ok_or_else(|| DecompError::null("statement without expressions"))?
            .first()
            .ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
          ops::equals(ctx, sf, nf)?
        }
        None => false,
      };
      if !same {
        j += 1;
        continue;
      }

      let edge = {
        let d = switch_data_mut(ctx, first)?;
        let extra = d.case_values.get(j).cloned().ok_or_else(|| DecompError::index("case value index"))?;
        d.case_values.get_mut(i).ok_or_else(|| DecompError::index("case value index"))?.extend(extra);
        *d.case_edges.get(j).and_then(|l| l.first()).ok_or_else(|| DecompError::index("case edge index"))?
      };

      // Move case edge from jth to ith case
      let case_i = *switch_data(ctx, first)?.case_statements.get(i).ok_or_else(|| DecompError::index("case statement index"))?;
      ctx.edge_mut(edge)?.destination = case_i;
      {
        let d = switch_data_mut(ctx, first)?;
        let mut new_lst = d.case_edges.get(i).cloned().ok_or_else(|| DecompError::index("case edge index"))?;
        new_lst.push(edge);
        if let Some(slot) = d.case_edges.get_mut(i) {
          *slot = new_lst;
        }
      }

      switch_stat::remove_case(ctx, first, j)?;
    }
    i += 1;
  }
  Ok(())
}

struct SyntheticDupVarResult {
  switch_head: ExprId,
  /// The statement owning the head expressions
  head_stat: StatId,
  dup_var_idx: usize,
  tmp_var: ExprId,
  real_var: ExprId,
}

/// Attempts to find the synthetic stack variable that can exist to be used by string switches.
fn find_synthetic_dup_var(ctx: &mut Ctx, switch_info: &StringSwitch) -> Result<Option<SyntheticDupVarResult>> {
  let switch_head_e = match switch_data(ctx, switch_info.target())?.head {
    Some(h) if ctx.e(h)?.as_switch_head().is_some() => h,
    _ => return Ok(None),
  };

  let head = match switch_info {
    StringSwitch::NullableSplit { null_check, .. } => ctx.get_basichead(*null_check)?,
    _ => ctx.get_basichead(switch_info.target())?,
  };

  let head_exprs = match exprs_of(ctx, head)? {
    Some(l) => l,
    None => return Ok(None),
  };
  let dup_var_idx = if matches!(switch_info, StringSwitch::NullableSplit { .. }) { 2 } else { 1 };
  if head_exprs.len() < dup_var_idx {
    return Ok(None);
  }

  let candidate = *head_exprs.get(head_exprs.len() - dup_var_idx).ok_or_else(|| DecompError::index("expression"))?;
  let (tmp_var, real_expr) = match ctx.e(candidate)?.as_assignment() {
    Some(a) if ctx.e(a.left)?.is_var() => (a.left, a.right),
    _ => return Ok(None),
  };

  let value = switch_head_value(ctx, switch_head_e)?;
  let head_var = match ctx.e(value)?.as_invocation() {
    Some(inv) => inv.instance.ok_or_else(|| DecompError::null("invocation without instance"))?,
    None => value,
  };
  if !ctx.e(head_var)?.is_var() {
    return Err(DecompError::class_cast("switch head value is not a VarExprent"));
  }

  // If the dup var is not in the switch head,
  //   and the dup var is referenced somewhere else other than the switch head...
  //   then check all case statements that are ifs that are equals and see if they all use the dup var
  let first_parent = ctx.s(switch_info.first())?.parent.ok_or_else(|| DecompError::null("switch without parent"))?;
  if !ops::equals_versions(ctx, tmp_var, head_var)? && var::is_var_referenced_in_stat(ctx, tmp_var, first_parent, &[head_var])? {
    let mut is_dup_var_used_in_all_case_ifs = true;
    for stat in switch_data(ctx, switch_info.first())?.case_statements.clone() {
      let d = match ctx.s(stat)?.as_if() {
        Some(d) => d.clone(),
        None => continue,
      };

      let mut if_cond = if_::condition(ctx, d.head.ok_or_else(|| DecompError::null("if statement without head"))?)?;
      if let Some(f) = ctx.e(if_cond)?.as_function() {
        if f.func_type == FunctionType::Ne {
          if_cond = f.operand(0)?;
        }
      }

      let instance = match ctx.e(if_cond)?.as_invocation() {
        Some(i) => i.instance,
        None => continue,
      };

      is_dup_var_used_in_all_case_ifs = is_dup_var_used_in_all_case_ifs
        && match instance {
          Some(inst) => ops::equals_versions(ctx, tmp_var, inst)?,
          None => false,
        };
    }

    // If the temp var is not in the switch head or the dup var is not used in the all the if conditions
    if !ops::equals_versions(ctx, tmp_var, head_var)? || !is_dup_var_used_in_all_case_ifs {
      return Ok(None);
    }
  }

  Ok(Some(SyntheticDupVarResult { switch_head: switch_head_e, head_stat: head, dup_var_idx, tmp_var, real_var: real_expr }))
}

/// Removes all instances of the synthetic stack variable that is commonly found in string-switches.
fn remove_synthetic_dup_var(ctx: &mut Ctx, switch_info: &StringSwitch) -> Result<()> {
  let result = match find_synthetic_dup_var(ctx, switch_info)? {
    Some(r) => r,
    None => return Ok(()),
  };

  // Replace synthetic var in switch head
  let value = switch_head_value(ctx, result.switch_head)?;
  ops::replace_exprent(ctx, result.switch_head, value, result.real_var)?;
  if !matches!(switch_info, StringSwitch::NullableSplit { .. }) {
    if let Some(l) = ctx.sm(result.head_stat)?.exprents.as_mut() {
      let idx = l.len().checked_sub(result.dup_var_idx).ok_or_else(|| DecompError::index("dup var index"))?;
      if idx < l.len() {
        l.remove(idx);
      }
    }
  }
  Ok(())
}

/// Checks that the given exprent is a return with a constant value.
fn is_const_return(ctx: &Ctx, expr: ExprId) -> Result<bool> {
  Ok(match ctx.e(expr)?.as_exit() {
    Some(x) => {
      x.exit_type == ExitType::Return
        && match x.value {
          Some(v) => ctx.e(v)?.is_const(),
          None => false,
        }
    }
    None => false,
  })
}

/// Checks that the given exprent is a const assignment and that the assignment variable matches the var exprent.
fn is_const_assign_with_var(ctx: &mut Ctx, expr: ExprId, var_expr: Option<ExprId>) -> Result<bool> {
  let (left, right) = match ctx.e(expr)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(false),
  };
  if !ctx.e(right)?.is_const() {
    return Ok(false);
  }
  match var_expr {
    Some(v) => ops::equals(ctx, left, v),
    None => Ok(false),
  }
}

fn const_int_of(ctx: &Ctx, e: ExprId) -> Result<i32> {
  ctx.e(e)?.as_const().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?.int_value()
}

/// Gets a case map for the given string switch.
fn get_string_switch_case_map(ctx: &mut Ctx, switch_info: &StringSwitch) -> Result<HashMap<i32, Vec<Option<ExprId>>>> {
  let mut case_map: HashMap<i32, Vec<Option<ExprId>>> = HashMap::new();
  let first = switch_info.first();

  let case_statements = switch_data(ctx, first)?.case_statements.clone();
  for (i, cs) in case_statements.iter().enumerate() {
    let mut curr_stat = Some(*cs);
    let mut guard = 0usize;
    while let Some(st) = curr_stat {
      guard += 1;
      if guard > ctx.arena.stats.len() + 1 {
        return Err(DecompError::illegal_state("cyclic if chain"));
      }
      let d = match ctx.s(st)?.as_if() {
        Some(d) => d.clone(),
        None => break,
      };
      let mut condition = if_::condition(ctx, d.head.ok_or_else(|| DecompError::null("if statement without head"))?)?;

      if let Some(f) = ctx.e(condition)?.as_function() {
        if f.func_type == FunctionType::Ne {
          condition = f.operand(0)?;
        }
      }

      if let Some(cond_invoc) = ctx.e(condition)?.as_invocation().cloned() {
        if cond_invoc.lst_parameters.len() == 1 {
          let ifstat = d.ifstat.ok_or_else(|| DecompError::null("if statement without body"))?;
          // An if stat with a null exprents list is found, so we should probably skip this chain safely.
          let if_exprs = match exprs_of(ctx, ifstat)? {
            Some(l) => l,
            None => {
              curr_stat = None;
              continue;
            }
          };

          let if_eq_first_expr = *if_exprs.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
          let real_val = cond_invoc.param(0)?;

          // Split switches are guaranteed to have a unique intermediary even with hashcode collision.
          // Merged switches, however, may contain multiple case labels/strings sharing 1 intermediary.
          // This is commonly found where switches have explicit return values.
          if let Some(assign_expr) = ctx.e(if_eq_first_expr)?.as_assignment() {
            let intermediate = const_int_of(ctx, assign_expr.right)?;
            case_map.entry(intermediate).or_default().push(Some(real_val));
          } else if ctx.e(if_eq_first_expr)?.as_exit().is_some() {
            let curr_case_val = switch_data(ctx, first)?.case_values.get(i).cloned().ok_or_else(|| DecompError::index("case value index"))?;
            for val in curr_case_val {
              let val = val.ok_or_else(|| DecompError::null("null case value"))?;
              let hash_code = const_int_of(ctx, val)?;
              case_map.entry(hash_code).or_default().push(Some(real_val));
            }
          }
        }
      }

      curr_stat = d.elsestat;
    }
  }

  if let StringSwitch::NullableSplit { expr, .. } = switch_info {
    let right = ctx.e(*expr)?.as_assignment().map(|a| a.right).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
    let old_val = const_int_of(ctx, right)?;
    let val = cons::new_const(ctx, VARTYPE_NULL, ConstValue::None, None)?;
    case_map.entry(old_val).or_default().push(Some(val));
  }
  Ok(case_map)
}

fn get_string_switch_real_case_values(
  ctx: &mut Ctx,
  switch_info: &StringSwitch,
  case_map: &HashMap<i32, Vec<Option<ExprId>>>,
) -> Result<Vec<Vec<Option<ExprId>>>> {
  let target = switch_info.target();
  let mut real_case_values = Vec::new();

  let mut i = 0usize;
  while i < switch_data(ctx, target)?.case_values.len() {
    let mut real_case_val: Vec<Option<ExprId>> = Vec::new();

    let mut j = 0usize;
    loop {
      let (target_val, target_edge, default_edge) = {
        let d = switch_data(ctx, target)?;
        let vals = d.case_values.get(i).ok_or_else(|| DecompError::index("case value index"))?;
        if j >= vals.len() {
          break;
        }
        let tv = *vals.get(j).ok_or_else(|| DecompError::index("case value index"))?;
        let te = *d.case_edges.get(i).and_then(|l| l.get(j)).ok_or_else(|| DecompError::index("case edge index"))?;
        (tv, te, d.default_edge)
      };

      let intermediate = match target_val {
        Some(v) if ctx.e(v)?.is_const() => Some(const_int_of(ctx, v)?),
        _ => None,
      };

      // If the real return val exists (in the case of merged switches usually) then create new cases for them.
      let real_val = intermediate.and_then(|k| case_map.get(&k));
      // If the second switch is a tableswitch, it can have a synthetic value that jumps to the default label
      //   to fill out the table, even if this value is unreachable from the preceding switch.
      //   See TestSwitchDefaultBefore for an example.
      // If the real case value is null, it means this case wasn't linked between
      //   both first and second switches and is thus an invalid case (can be safely removed).
      match real_val {
        None => {
          // Synthetic values jump to the same place always (default label).
          let synthetic = match default_edge {
            Some(de) => target_edge != de && ctx.edge(target_edge)?.destination == ctx.edge(de)?.destination,
            None => false,
          };
          if synthetic {
            let d = switch_data_mut(ctx, target)?;
            if let Some(l) = d.case_edges.get_mut(i) {
              l.remove(j);
            }
            if let Some(l) = d.case_values.get_mut(i) {
              l.remove(j);
            }
            continue;
          }
          // Default case requires a case val with only null.
          real_case_val.push(None);
        }
        Some(rv) => real_case_val.extend(rv.iter().copied()),
      }
      j += 1;
    }

    real_case_values.push(real_case_val);
    i += 1;
  }
  Ok(real_case_values)
}

fn simplify_switch_on_enum_j21(ctx: &mut Ctx, switch_st: StatId, root: StatId) -> Result<bool> {
  let head = switch_head(ctx, switch_st)?;
  let inner = switch_head_value(ctx, head)?;

  // HashMap<ConstExprent, String>: keys are distinct by equals, the first inserted key is kept
  let mut mapping_keys: Vec<ExprId> = Vec::new();
  let mut values = switch_data(ctx, switch_st)?.case_values.clone();
  for list in &values {
    for v in list.iter().flatten() {
      // Default case - fine
      if !ctx.e(*v)?.is_const() {
        // no const? can't do anything
        return Ok(false);
      }
      if get_expr_type(ctx, *v)?.type_family != TypeFamily::Integer {
        // no integer, can't process
        return Ok(false);
      }
      let mut present = false;
      for k in &mapping_keys {
        if ops::equals(ctx, *k, *v)? {
          present = true;
          break;
        }
      }
      if !present {
        mapping_keys.push(*v);
      }
    }
  }

  // Best guess based on the ordinal
  let inv_inner = match ctx.e(inner)?.as_invocation() {
    Some(i) if i.name == "ordinal" => i.clone(),
    _ => return Ok(false),
  };
  let class_struct = decompiler_context::struct_context().and_then(|c| c.get_class(&inv_inner.classname));
  let class_struct = match class_struct {
    Some(c) => c,
    None => {
      ctx.root_add_comment(root, "$VF: Unable to simplify switch-on-enum, as the enum class was not able to be found.", true)?;
      return Ok(false);
    }
  };

  // Check for enum
  if !class_struct.has_modifier(ACC_ENUM) {
    return Ok(false);
  }

  // Capture fields
  let enum_names: Vec<String> = class_struct.get_fields().iter().filter(|fd| fd.has_modifier(ACC_ENUM)).map(|fd| fd.name.to_string()).collect();

  let descriptor = FieldDescriptor::parse(&format!("L{};", inv_inner.classname))?;
  for e in &mapping_keys {
    for lst in values.iter_mut() {
      for slot in lst.iter_mut() {
        if *slot == Some(*e) {
          // now do the replacement
          let idx = const_int_of(ctx, *e)?;
          let name = usize::try_from(idx)
            .ok()
            .and_then(|i| enum_names.get(i))
            .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", idx, enum_names.len())))?
            .clone();
          *slot = Some(cons::new_field(ctx, &name, &inv_inner.classname, true, None, descriptor.clone(), None));
        }
      }
    }
  }
  switch_data_mut(ctx, switch_st)?.case_values = values.clone();

  // Success! now let's clean it up. Remove "default -> throw new MatchException", if it exists
  // Only do this for switch expression (phantom) switches. Otherwise we might accidentally obliterate
  // definite assignment for a variable.
  if ctx.s(switch_st)?.phantom {
    for (i, list) in values.iter().enumerate() {
      // default by itself
      if list.len() == 1 && list.first() == Some(&None) {
        let st = *switch_data(ctx, switch_st)?.case_statements.get(i).ok_or_else(|| DecompError::index("case statement index"))?;
        if if_pattern_match_processor::is_statement_match_throw(ctx, st)? {
          // Replace it with an empty block
          ctx.replace_with_empty(st)?;
        }
      }
    }
  }

  // Now replace the 'var.ordinal()' with 'var'
  let instance = inv_inner.instance.ok_or_else(|| DecompError::null("ordinal() without instance"))?;
  ops::replace_exprent(ctx, head, inner, instance)?;
  Ok(true)
}

/// When Java introduced Enums they added the ability to use them in Switch statements.
/// This was done in a pure syntax sugar way using the old switch on int methods.
/// The compiler creates a synthetic class with a static int array field.
/// To support enums changing post compile, It initializes this field with a length of the current enum length.
/// And then for every referenced enum value it adds a mapping in the form of:
/// `try { field[Enum.VALUE.ordinal()] = 1; } catch (FieldNotFoundException e) {}`
///
/// Note: SOME compilers name the field starting with $SwitchMap, so if we do not have full context this can be a guess.
/// But Obfuscated/renamed code could cause issues
fn is_enum_array(ctx: &Ctx, exprent: ExprId) -> Result<bool> {
  let (tmp, index) = match ctx.e(exprent)?.as_array() {
    Some(a) => (a.array, a.index),
    None => return Ok(false),
  };
  if let Some(field) = ctx.e(tmp)?.as_field() {
    let class_node = ctx.class_node(&field.classname);

    let class_node = match class_node {
      Some(cn) if field.descriptor.descriptor_string == "[I" => cn,
      _ => {
        // TODO: tighten up this check to avoid false positives
        let ordinal_index = matches!(ctx.e(index)?.as_invocation(), Some(i) if i.name == "ordinal");
        //This is non-standard but we don't have any more information so..
        return Ok(field.name.starts_with("$SwitchMap") || (ordinal_index && field.is_static));
      }
    };

    let node = ctx.node(class_node)?;
    let class_struct = match ctx.node_wrapper(class_node)? {
      None => node.class_struct.clone(),
      Some(w) => ctx.wrapper(w)?.class_struct.clone(),
    };
    let st_field = class_struct
      .get_field(&field.name, &field.descriptor.descriptor_string)
      .ok_or_else(|| DecompError::null(format!("field {} not found", field.name)))?;

    if (st_field.access_flags & STATIC_FINAL_SYNTHETIC) != STATIC_FINAL_SYNTHETIC {
      return Ok(false);
    }

    if class_struct.has_modifier(ACC_SYNTHETIC) {
      //TODO: Find a way to check the structure of the initializer?
      return Ok(true);
    }
  } else if let Some(inv) = ctx.e(tmp)?.as_invocation() {
    // More nonstandard behavior. Seems like eclipse compiler stuff: https://bugs.eclipse.org/bugs/show_bug.cgi?id=544521 TODO: needs tests!
    if inv.name.starts_with("$SWITCH_TABLE$") {
      return Ok(true);
    }
  }
  Ok(false)
}

/// Gets the enum array exprent (or `None` if not found) corresponding to
/// the switch head. If the switch head itself is an enum array, returns the head.
/// If it's a variable only assigned to an enum array, returns that array.
fn get_enum_array_exprent(ctx: &mut Ctx, switch_head: ExprId, root: StatId) -> Result<Option<ExprId>> {
  let mut candidate = switch_head;

  // Check for switches on a ternary expression like `a != null ? ...SwitchMap[a.ordinal()] : -1` (nullable switch)
  if let Some(func) = ctx.e(switch_head)?.as_function().cloned() {
    if func.func_type == FunctionType::Ternary && func.lst_operands.len() == 3 {
      let ops_ = &func.lst_operands;
      let op0 = *ops_.first().ok_or_else(|| DecompError::index("operand"))?;
      if let Some(nn) = ctx.e(op0)?.as_function().cloned() {
        if nn.func_type == FunctionType::Ne && ctx.e(nn.operand(0)?)?.is_var() && get_expr_type(ctx, nn.operand(1)?)? == VARTYPE_NULL {
          // TODO: consider if verifying the variable used is necessary
          // probably not, since the array is checked to be generated (?) so user written code shouldn't encounter bad resugaring
          let op2 = *ops_.get(2).ok_or_else(|| DecompError::index("operand"))?;
          if let Some(minus_one) = ctx.e(op2)?.as_const() {
            if minus_one.const_type == VARTYPE_INT && minus_one.int_value()? == -1 {
              candidate = *ops_.get(1).ok_or_else(|| DecompError::index("operand"))?;
            }
          }
        }
      }
    }
  }

  if ctx.e(switch_head)?.is_var() {
    // Check for switches with intermediary assignment of enum array index
    // This happens with Kotlin when expressions on enums.
    if var::get_var_type(ctx, switch_head)?.to_string() != "I" {
      // Enum array index must be int
      return Ok(None);
    }

    let assignments = get_assignments_of_within_one_statement(ctx, root, switch_head)?;
    match assignments.as_slice() {
      [] => {}
      [assignment] => {
        candidate = ctx.e(*assignment)?.as_assignment().map(|a| a.right).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
      }
      // more than 1 assignment to variable => can't be what we're looking for
      _ => return Ok(None),
    }
  }

  Ok(if is_enum_array(ctx, candidate)? { Some(candidate) } else { None })
}

/// Recursively searches for assignments of the target that happen within one statement.
/// This is done as a list because the intended outcomes of the "1 found" (unique) and "2+ found" (non-unique) cases
/// are different.
fn get_assignments_of_within_one_statement(ctx: &mut Ctx, start: StatId, target: ExprId) -> Result<Vec<ExprId>> {
  let mut exprents = Vec::new();
  find_exprents(
    ctx,
    start,
    |ctx, e| match ctx.e(e)?.as_assignment() {
      Some(a) => {
        let left = a.left;
        ops::equals(ctx, left, target)
      }
      None => Ok(false),
    },
    true,
    |_, e| exprents.push(e),
  )?;
  Ok(exprents)
}

/// `findExprents(start, exprClass, predicate, onlyOneStat, consumer)`: breadth-first search of the
/// body expressions of all statements below `start` (the class filter is part of `predicate`).
pub fn find_exprents<P, C>(ctx: &mut Ctx, start: StatId, mut predicate: P, only_one_stat: bool, mut consumer: C) -> Result<()>
where
  P: FnMut(&mut Ctx, ExprId) -> Result<bool>,
  C: FnMut(StatId, ExprId),
{
  let mut stat_queue: VecDeque<StatId> = VecDeque::new();
  stat_queue.push_back(start);

  while let Some(stat) = stat_queue.pop_front() {
    stat_queue.extend(ctx.stats_of(stat)?);

    if let Some(exprents) = ctx.s(stat)?.exprents.clone() {
      let mut found_any = false;

      for expr in exprents {
        if predicate(ctx, expr)? {
          consumer(stat, expr);
          found_any = true;
        }
      }

      if only_one_stat && found_any {
        break;
      }
    }
  }
  Ok(())
}
