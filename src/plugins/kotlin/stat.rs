//! Ports of the Kotlin statement classes (`KSequenceStatement`, `KIfStatement`, `KDoStatement`,
//! `KSwitchStatement`, `KCatchStatement`) and `KExprProcessor.jmpWrapper`.
//!
//! Like the Java constructors, the Kotlin statements are new statements (with new ids) that copy
//! some of the fields of the statement they replace.

use std::any::Any;
use std::sync::Arc;

use crate::code::code_constants::OPC_ASTORE;
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::expr_output::{add_deleted_goto_instruction_mapping, jmp_wrapper as java_jmp_wrapper, list_to_java};
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::inferred::get_inferred_expr_type;
use crate::modules::decompiler::exps::to_java::to_java as expr_to_java;
use crate::modules::decompiler::exps::{ops, ExprKind, FunctionType};
use crate::modules::decompiler::stat_edge::{TYPE_BREAK, TYPE_CONTINUE, TYPE_REGULAR};
use crate::modules::decompiler::stats::to_java::to_java as stat_to_java;
use crate::modules::decompiler::stats::{DoData, DoType, IfData, StatExt, StatKind, StatementType, SwitchData, CatchData, IFTYPE_IF, STATEDGE_DIRECT_ALL};
use crate::structs::consts::ConstValue;
use crate::structs::gen::var_type::{VarType, VARTYPE_BYTE, VARTYPE_CHAR, VARTYPE_INT, VARTYPE_LONG, VARTYPE_SHORT};
use crate::util::java_chars::utf16_len;
use crate::util::text_buffer::TextBuffer;
use crate::util::text_util::get_indent_string;

use super::expr::{self, DeclarationType};
use super::kutils;

/// The Kotlin subclass of a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KStat {
  Sequence,
  If,
  Do,
  Switch,
  Catch,
}

impl StatExt for KStat {
  fn to_java(&self, ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
    match self {
      KStat::Sequence => sequence_to_java(ctx, stat, indent),
      KStat::If => if_to_java(ctx, stat, indent),
      KStat::Do => do_to_java(ctx, stat, indent),
      KStat::Switch => switch_to_java(ctx, stat, indent),
      KStat::Catch => catch_to_java(ctx, stat, indent),
    }
  }

  fn as_any(&self) -> &dyn Any {
    self
  }
}

/// The Kotlin subclass of a statement, if any.
pub fn kstat(ctx: &Ctx, stat: StatId) -> Result<Option<KStat>> {
  Ok(ctx.s(stat)?.ext.as_ref().and_then(|e| e.as_any().downcast_ref::<KStat>()).copied())
}

/// `closure instanceof KSequenceStatement`
fn is_k_sequence(ctx: &Ctx, stat: Option<StatId>) -> Result<bool> {
  match stat {
    Some(s) => Ok(kstat(ctx, s)? == Some(KStat::Sequence)),
    None => Ok(false),
  }
}

/// A new statement of the replaced statement's type with the fields every Kotlin statement copies.
fn new_from(ctx: &mut Ctx, statement: StatId, type_: StatementType, kind: StatKind, k: KStat) -> Result<StatId> {
  let n = ctx.new_statement(type_, kind)?;
  let old = ctx.s(statement)?.clone();
  let s = ctx.sm(n)?;
  s.first = old.first;
  s.stats = old.stats;
  s.parent = old.parent;
  s.exprents = old.exprents;
  for edge in old.label_edges.iter() {
    s.label_edges.insert(*edge);
  }
  s.var_definitions.extend(old.var_definitions);
  s.post = old.post;
  s.last_basic_type = old.last_basic_type;

  s.is_monitor_enter = old.is_monitor_enter;
  s.contains_monitor_exit = old.contains_monitor_exit;
  // statement.containsMonitorExitOrAthrow() && !containsMonitorExit
  s.is_last_athrow = (old.contains_monitor_exit || old.is_last_athrow) && !old.contains_monitor_exit;

  s.continue_set = old.continue_set;
  s.ext = Some(Arc::new(k));
  Ok(n)
}

/// The Kotlin replacement of a statement (`new KSequenceStatement(st)`, ...), `None` for the
/// statement types without one.
pub fn new_k_statement(ctx: &mut Ctx, st: StatId) -> Result<Option<StatId>> {
  let kind = ctx.s(st)?.kind.clone();
  let n = match kind {
    StatKind::Sequence => new_from(ctx, st, StatementType::Sequence, StatKind::Sequence, KStat::Sequence)?,
    StatKind::Do(d) => {
      let data = DoData { looptype: d.looptype, init: d.init, condition: d.condition, inc: d.inc };
      new_from(ctx, st, StatementType::Do, StatKind::Do(Box::new(data)), KStat::Do)?
    }
    StatKind::Switch(d) => {
      let data = SwitchData {
        case_statements: d.case_statements.clone(),
        case_edges: d.case_edges.clone(),
        case_values: d.case_values.clone(),
        case_guards: d.case_guards.clone(),
        //TODO: check if scoped case statements are needed?
        scoped_case_statements: Default::default(),
        default_edge: None,
        head: d.head,
      };
      let phantom = ctx.s(st)?.phantom;
      let n = new_from(ctx, st, StatementType::Switch, StatKind::Switch(Box::new(data)), KStat::Switch)?;
      // Only type of statement that can be phantom
      ctx.sm(n)?.phantom = phantom;
      // Set up default edge
      ctx.init_simple_copy(n)?;
      n
    }
    StatKind::If(d) => {
      // the if type is not copied
      let data = IfData {
        iftype: IFTYPE_IF,
        ifstat: d.ifstat,
        elsestat: d.elsestat,
        ifedge: d.ifedge,
        elseedge: d.elseedge,
        negated: d.negated,
        pattern_matched: d.pattern_matched,
        has_ppmm: d.has_ppmm,
        head: d.head,
      };
      new_from(ctx, st, StatementType::If, StatKind::If(Box::new(data)), KStat::If)?
    }
    StatKind::TryCatch(d) => {
      let data = CatchData { exctstrings: d.exctstrings.clone(), vars: d.vars.clone(), resources: d.resources.clone() };
      new_from(ctx, st, StatementType::TryCatch, StatKind::TryCatch(Box::new(data)), KStat::Catch)?
    }
    _ => return Ok(None),
  };
  Ok(Some(n))
}

fn first_of(ctx: &Ctx, stat: StatId) -> Result<StatId> {
  ctx.s(stat)?.first.ok_or_else(|| DecompError::null("statement without first child"))
}

fn var_definitions(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let defs = ctx.s(stat)?.var_definitions.clone();
  list_to_java(ctx, &defs, indent)
}

/// `KExprProcessor.jmpWrapper(stat, indent, isSwitch)`
pub fn jmp_wrapper(ctx: &mut Ctx, stat: StatId, indent: i32, is_switch: bool) -> Result<TextBuffer> {
  let mut buf = stat_to_java(ctx, stat, indent)?;

  let successors = ctx.get_successor_edges(stat, STATEDGE_DIRECT_ALL)?;
  if successors.len() == 1 {
    let edge_id = *successors.first().ok_or_else(|| DecompError::index("no successor"))?;
    let edge = ctx.edge(edge_id)?.clone();
    if edge.type_ != TYPE_REGULAR && edge.explicit && ctx.s(edge.destination)?.type_ != StatementType::DummyExit {
      let mut inner_buf = TextBuffer::new();
      inner_buf.append_indent(indent);

      match edge.type_ {
        TYPE_BREAK => {
          add_deleted_goto_instruction_mapping(ctx, stat, &mut buf)?;
          if !is_switch || edge.labeled {
            if is_k_sequence(ctx, edge.closure)? {
              inner_buf.append("return");
            } else {
              inner_buf.append("break");
            }
          }
        }
        TYPE_CONTINUE => {
          add_deleted_goto_instruction_mapping(ctx, stat, &mut buf)?;
          inner_buf.append("continue");
        }
        _ => {}
      }

      if edge.labeled {
        let closure = edge.closure.ok_or_else(|| DecompError::null("labeled edge without closure"))?;
        inner_buf.append("@label").append_int(ctx.s(closure)?.id);
      } else if is_k_sequence(ctx, edge.closure)? {
        inner_buf.append("@run");
      }

      if !inner_buf.contains_only_whitespaces() {
        buf.append_buffer(inner_buf)?.append_line_separator();
      }
    }
  }

  Ok(buf)
}

/// `KSequenceStatement.toJava(indent)`
fn sequence_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut indent = indent;
  let mut buf = TextBuffer::new();
  let labeled = ctx.is_labeled(stat)?;

  let defs = var_definitions(ctx, stat, indent)?;
  buf.append_buffer(defs)?;

  if labeled {
    let id = ctx.s(stat)?.id;
    buf.append_indent(indent).append("run label").append_int(id).append("@{").append_line_separator();
    indent += 1;
  }

  let mut not_empty = false;
  for (i, st) in ctx.stats_of(stat)?.into_iter().enumerate() {
    let s = jmp_wrapper(ctx, st, indent, false)?;

    if i > 0 && !s.contains_only_whitespaces() && not_empty {
      buf.append_line_separator();
    }

    let s_not_empty = !s.contains_only_whitespaces();
    buf.append_buffer(s)?;

    not_empty = s_not_empty;
  }

  if labeled {
    indent -= 1;
    buf.append_indent(indent).append("}").append_line_separator();
  }

  Ok(buf)
}

/// `KIfStatement.toJava(indent)`
fn if_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();

  let defs = var_definitions(ctx, stat, indent)?;
  buf.append_buffer(defs)?;

  let first = first_of(ctx, stat)?;
  let f = stat_to_java(ctx, first, indent)?;
  buf.append_buffer(f)?;

  if ctx.is_labeled(stat)? {
    let id = ctx.s(stat)?.id;
    buf.append_indent(indent).append("label").append_int(id).append("@").append_line_separator();
  }

  let data = ctx.s(stat)?.as_if().cloned().ok_or_else(|| DecompError::class_cast("not an IfStatement"))?;
  let condition = data.head.ok_or_else(|| DecompError::null("if statement without head"))?;
  let c = expr_to_java(ctx, condition, indent)?;
  buf.append_indent(indent).append_buffer(c)?.append(" {").append_line_separator();

  match data.ifstat {
    None => {
      let ifedge = data.ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))?;
      let edge = ctx.edge(ifedge)?.clone();
      if edge.explicit {
        buf.append_indent(indent + 1);
        if edge.type_ == TYPE_BREAK {
          if is_k_sequence(ctx, edge.closure)? {
            buf.append("return");
          } else {
            buf.append("break");
          }
        } else {
          buf.append("continue");
        }

        if edge.labeled {
          let closure = edge.closure.ok_or_else(|| DecompError::null("labeled edge without closure"))?;
          buf.append("@label").append_int(ctx.s(closure)?.id);
        } else if is_k_sequence(ctx, edge.closure)? {
          buf.append("@run");
        }

        buf.append_line_separator();
      }
    }
    Some(ifstat) => {
      let t = jmp_wrapper(ctx, ifstat, indent + 1, false)?;
      buf.append_buffer(t)?;
    }
  }

  let mut else_if = false;

  if let Some(elsestat) = data.elsestat {
    let is_k_if = kstat(ctx, elsestat)? == Some(KStat::If);
    let simple_else_if = is_k_if && ctx.s(elsestat)?.var_definitions.is_empty() && {
      let else_first = first_of(ctx, elsestat)?;
      matches!(&ctx.s(else_first)?.exprents, Some(e) if e.is_empty())
    } && !ctx.is_labeled(elsestat)? && {
      let succs = ctx.get_successor_edges(elsestat, STATEDGE_DIRECT_ALL)?;
      match succs.first() {
        None => true,
        Some(e) => !ctx.edge(*e)?.explicit,
      }
    };
    if simple_else_if {
      else_if = true;
      buf.append_indent(indent).append("} else ");

      let mut content = jmp_wrapper(ctx, elsestat, indent, false)?;
      content.set_start(utf16_len(&get_indent_string(indent)) as i32);
      buf.append_buffer(content)?;
    } else {
      let content = jmp_wrapper(ctx, elsestat, indent + 1, false)?;

      if content.length() > 0 {
        buf.append_indent(indent).append("} else {").append_line_separator();
        buf.append_buffer(content)?;
      }
    }
  }

  if !else_if {
    buf.append_indent(indent).append("}").append_line_separator();
  }

  Ok(buf)
}

/// `KDoStatement.isIntegerType(type)`
fn is_integer_type(t: &VarType) -> bool {
  *t == VARTYPE_INT || *t == VARTYPE_BYTE || *t == VARTYPE_SHORT || *t == VARTYPE_CHAR || *t == VARTYPE_LONG
}

/// `KUtils.replaceExprent(expr)` or the expression itself.
fn kotlin_or_self(ctx: &mut Ctx, e: Option<ExprId>) -> Result<Option<ExprId>> {
  match e {
    None => Ok(None),
    Some(e) => Ok(Some(kutils::replace_exprent(ctx, e)?.unwrap_or(e))),
  }
}

/// `KDoStatement.toJava(indent)`
fn do_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut indent = indent;
  let mut buf = TextBuffer::new();
  let labeled = ctx.is_labeled(stat)?;
  let id = ctx.s(stat)?.id;
  let data = ctx.s(stat)?.as_do().cloned().ok_or_else(|| DecompError::class_cast("not a DoStatement"))?;
  let first = first_of(ctx, stat)?;

  if data.looptype != DoType::For {
    let defs = var_definitions(ctx, stat, indent)?;
    buf.append_buffer(defs)?;

    buf.append_indent(indent);

    if labeled {
      buf.append("label").append_int(id).append("@ ");
    }
  }

  match data.looptype {
    DoType::Infinite => {
      buf.append("while (true) {").append_line_separator();
      let t = jmp_wrapper(ctx, first, indent + 1, false)?;
      buf.append_buffer(t)?;
      buf.append_indent(indent).append("}").append_line_separator();
    }
    DoType::DoWhile => {
      let expr = kotlin_or_self(ctx, data.condition)?.ok_or_else(|| DecompError::null("do-while loop without condition"))?;

      buf.append("do {").append_line_separator();
      let t = jmp_wrapper(ctx, first, indent + 1, false)?;
      buf.append_buffer(t)?;
      buf.append_indent(indent).append("} while (");
      buf.push_newline_group(indent, 1);
      buf.append_possible_newline();
      let c = expr_to_java(ctx, expr, indent)?;
      buf.append_buffer(c)?;
      buf.append_possible_newline_alt("", true);
      buf.pop_newline_group()?;
      buf.append(")").append_line_separator();
    }
    DoType::While => {
      let expr = kotlin_or_self(ctx, data.condition)?.ok_or_else(|| DecompError::null("while loop without condition"))?;

      buf.append("while (");
      buf.push_newline_group(indent, 1);
      buf.append_possible_newline();
      let c = expr_to_java(ctx, expr, indent)?;
      buf.append_buffer(c)?;
      buf.append_possible_newline_alt("", true);
      buf.pop_newline_group()?;
      buf.append(") {").append_line_separator();
      let t = jmp_wrapper(ctx, first, indent + 1, false)?;
      buf.append_buffer(t)?;
      buf.append_indent(indent).append("}").append_line_separator();
    }
    DoType::ForEach => {
      let init_expr = data.init.ok_or_else(|| DecompError::null("for-each loop without variable"))?;
      if !matches!(ctx.e(init_expr)?.kind, ExprKind::Var(_)) {
        return Err(DecompError::class_cast("for-each loop variable is no VarExprent"));
      }
      let init = expr::new_k_var(ctx, init_expr, DeclarationType::ForLoopVariable)?;

      let inc = kotlin_or_self(ctx, data.inc)?.ok_or_else(|| DecompError::null("for-each loop without iterable"))?;

      let i = expr_to_java(ctx, init, indent)?;
      buf.append("for (").append_buffer(i)?;
      get_inferred_expr_type(ctx, inc, None)?; //TODO: see DoStatement
      let t = expr_to_java(ctx, inc, indent)?;
      buf.append(" in ").append_buffer(t)?.append(") {").append_line_separator();
      let body = jmp_wrapper(ctx, first, indent + 1, false)?;
      buf.append_buffer(body)?;
      buf.append_indent(indent).append("}").append_line_separator();
    }
    DoType::For => {
      buf.append_indent(indent);

      // `break resugar` leaves the whole labeled if, the loop isn't written at all then
      if for_range_to_java(ctx, &mut buf, &data, first, indent, labeled, id)? == Resugar::NoMatch {
        //TODO other cases
        let init = kotlin_or_self(ctx, data.init)?;
        let condition = kotlin_or_self(ctx, data.condition)?;
        let inc = kotlin_or_self(ctx, data.inc)?;

        if labeled {
          buf.set_length(0); // Clear buffer, label needs to be treated differently
          buf.append_indent(indent);
        }

        buf.append("// $VF: Unable to resugar Kotlin loop from Java for loop").append_line_separator().append_indent(indent);

        if labeled {
          indent += 1;
          buf.append("run label").append_int(id).append("@{").append_line_separator().append_indent(indent);
        }

        if let Some(init) = init {
          let t = expr_to_java(ctx, init, indent)?;
          buf.append_buffer(t)?.append_line_separator().append_indent(indent);
        }

        buf.append("while (true) {").append_line_separator();
        buf.append_indent(indent + 1);
        buf.append("if (");
        let condition = condition.ok_or_else(|| DecompError::null("for loop without condition"))?;
        let c = expr_to_java(ctx, condition, indent + 1)?;
        buf.append_buffer(c)?;
        buf.append(") break").append_line_separator();
        let body = jmp_wrapper(ctx, first, indent + 1, false)?;
        buf.append_buffer(body)?;
        buf.append_line_separator();
        let inc = inc.ok_or_else(|| DecompError::null("for loop without increment"))?;
        let i = expr_to_java(ctx, inc, indent + 1)?;
        buf.append_indent(indent + 1).append_buffer(i)?.append_line_separator();
        buf.append_indent(indent).append("}").append_line_separator();

        if labeled {
          indent -= 1;
          buf.append_indent(indent).append("}").append_line_separator();
        }
      }
    }
  }

  Ok(buf)
}

/// The outcome of the `resugar:` block of the `FOR` case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resugar {
  /// the condition of the labeled if is false: the else branch runs
  NoMatch,
  /// `break resugar`: neither branch writes anything more
  Broken,
  Written,
}

/// The `resugar:` block of the `FOR` case: a Java for loop over an integer range.
fn for_range_to_java(ctx: &mut Ctx, buf: &mut TextBuffer, data: &DoData, first: StatId, indent: i32, labeled: bool, id: i32) -> Result<Resugar> {
  let init = match data.init {
    Some(i) => i,
    None => return Ok(Resugar::NoMatch),
  };
  let (var_left, init_right) = match ctx.e(init)?.as_assignment() {
    Some(a) => (a.left, a.right),
    None => return Ok(Resugar::NoMatch),
  };
  if !matches!(ctx.e(var_left)?.kind, ExprKind::Var(_)) || !is_integer_type(&get_expr_type(ctx, var_left)?) {
    return Ok(Resugar::NoMatch);
  }
  let inc = match data.inc {
    Some(i) => i,
    None => return Ok(Resugar::NoMatch),
  };
  let inc_type = match ctx.e(inc)?.as_function() {
    Some(f) if f.func_type.is_ppmm() => f.func_type,
    _ => return Ok(Resugar::NoMatch),
  };
  let condition = match data.condition {
    Some(c) => c,
    None => return Ok(Resugar::NoMatch),
  };
  let cond_ops = match ctx.e(condition)?.as_function() {
    Some(f) if f.func_type == FunctionType::Lt => f.lst_operands.clone(),
    _ => return Ok(Resugar::NoMatch),
  };

  // Turn for loop into range
  let var_expr = expr::new_k_var(ctx, var_left, DeclarationType::ForLoopVariable)?;

  let op0 = *cond_ops.first().ok_or_else(|| DecompError::index("Index 0 out of bounds"))?;
  let op1 = *cond_ops.get(1).ok_or_else(|| DecompError::index("Index 1 out of bounds"))?;
  // new KConstExprent(c) / new KVarExprent(compareVar): new expressions
  let mut condition_expr = if matches!(ctx.e(op1)?.kind, ExprKind::Const(_)) {
    expr::k_const_copy(ctx, op1)?
  } else if matches!(ctx.e(op0)?.kind, ExprKind::Const(_)) {
    expr::k_const_copy(ctx, op0)?
  } else {
    let left = op0;
    let right = op1;
    if matches!(ctx.e(left)?.kind, ExprKind::Var(_)) && ops::equals(ctx, left, var_expr)? && matches!(ctx.e(right)?.kind, ExprKind::Var(_)) {
      expr::k_var_copy(ctx, right)?
    } else if matches!(ctx.e(right)?.kind, ExprKind::Var(_)) && ops::equals(ctx, right, var_expr)? && matches!(ctx.e(left)?.kind, ExprKind::Var(_)) {
      expr::k_var_copy(ctx, left)?
    } else {
      return Ok(Resugar::Broken);
    }
  };

  let var_type = get_expr_type(ctx, var_expr)?;
  if let Some(c) = ctx.e(condition_expr)?.as_const().cloned() {
    if let Some(cc) = ctx.em(condition_expr)?.as_const_mut() {
      cc.const_type = var_type.clone();
    }
    if let ConstValue::Int(i) = c.value {
      let new_value = if inc_type.is_pp() { i.wrapping_sub(1) } else { i.wrapping_add(1) };
      let bytecode = ctx.e(condition_expr)?.bytecode.clone();
      condition_expr = expr::new_k_const(ctx, var_type.clone(), None, ConstValue::Int(new_value), false, bytecode.as_ref())?;
    }
  }

  if ctx.e(init_right)?.as_const().is_some() {
    if let Some(cc) = ctx.em(init_right)?.as_const_mut() {
      cc.const_type = var_type.clone();
    }
  }

  let starts_at_zero = matches!(ctx.e(init_right)?.as_const().map(|c| &c.value), Some(ConstValue::Int(0)));
  if inc_type.is_pp() && starts_at_zero {
    let c = expr_to_java(ctx, condition_expr, 0)?;
    buf.append("repeat(").append_buffer(c)?.append(") ");

    if labeled {
      buf.append("label").append_int(id).append("@");
    }

    buf.append("{");

    if crate::modules::decompiler::exps::var::get_name(ctx, var_expr)? != "it" {
      let v = expr_to_java(ctx, var_expr, indent)?;
      buf.append(" ").append_buffer(v)?.append(" ->");
    }
    buf.append_line_separator();
  } else {
    if labeled {
      buf.append("label").append_int(id).append("@ ");
    }

    let v = expr_to_java(ctx, var_expr, indent)?;
    let r = expr_to_java(ctx, init_right, 0)?;
    let c = expr_to_java(ctx, condition_expr, 0)?;
    buf.append("for (")
      .append_buffer(v)?
      .append(" in ")
      .append_buffer(r)?
      .append(if inc_type.is_pp() { ".." } else { " downTo " })
      .append_buffer(c)?
      .append(") {")
      .append_line_separator();
  }

  let body = jmp_wrapper(ctx, first, indent + 1, false)?;
  buf.append_buffer(body)?;
  buf.append_indent(indent).append("}").append_line_separator();
  Ok(Resugar::Written)
}

/// `KSwitchStatement.toJava(indent)`
fn switch_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut indent = indent;
  let mut buf = TextBuffer::new();
  let defs = var_definitions(ctx, stat, indent)?;
  buf.append_buffer(defs)?;

  let labeled = ctx.is_labeled(stat)?;
  let id = ctx.s(stat)?.id;
  if labeled {
    buf.append_indent(indent).append("run label").append_int(id).append("@{").append_line_separator();
    indent += 1;
  }

  let first = first_of(ctx, stat)?;
  let first_buf = stat_to_java(ctx, first, 0)?;
  let first_buf_length = first_buf.length();
  buf.append_indent(indent).append_buffer(first_buf)?;

  let show_if_hidden = decompiler_context::get_option(prefs::SHOW_HIDDEN_STATEMENTS);

  let phantom = ctx.s(stat)?.phantom;
  if phantom {
    if !show_if_hidden {
      return Ok(buf);
    } else {
      buf.append_indent(indent).append("/*").append_line_separator();
    }
  }

  if first_buf_length > 0 {
    buf.append_indent(indent);
  }

  let data = ctx.s(stat)?.as_switch().cloned().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))?;
  let head = data.head.ok_or_else(|| DecompError::null("switch statement without head"))?;
  let h = expr_to_java(ctx, head, indent)?;
  buf.append_buffer(h)?.append(" {").append_line_separator();

  for (i, stat_i) in data.case_statements.iter().enumerate() {
    let edges = data.case_edges.get(i).cloned().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;
    let values = data.case_values.get(i).cloned().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?;

    let mut any_non_default = false;
    for (j, edge) in edges.iter().enumerate() {
      if Some(*edge) == data.default_edge {
        continue; // Default / "else" edges must show up alone
      }

      any_non_default = true;

      let value = values.get(j).copied().flatten().ok_or_else(|| DecompError::null("switch case without value"))?;

      if j == 0 {
        buf.append_indent(indent + 1);
      } else {
        buf.append(", ");
      }

      // (a retyped copy of constant values is made and thrown away)
      match ctx.e(value)?.kind.clone() {
        ExprKind::Field(field) if field.is_static => {
          // enum
          let short = ctx.get_short_name(&field.classname)?;
          buf.append_class(&short, false, &field.classname)
            .append_char('.')
            .append_field(&field.name, false, &field.classname, &field.name, &field.descriptor.descriptor_string);
        }
        _ => {
          let v = expr_to_java(ctx, value, indent)?;
          buf.append_buffer(v)?;
        }
      }
    }

    if any_non_default {
      buf.append(" -> ");
      write_case(ctx, indent + 1, &mut buf, *stat_i)?;
    }
  }

  if let Some(default_edge) = data.default_edge {
    buf.append_indent(indent + 1).append("else -> ");

    let destination = ctx.edge(default_edge)?.destination;
    write_case(ctx, indent + 1, &mut buf, destination)?;
  }

  buf.append_indent(indent).append("}").append_line_separator();

  if labeled {
    indent -= 1;
    buf.append_indent(indent).append("}").append_line_separator();
  }

  if phantom {
    buf.append_indent(indent).append("*/").append_line_separator();
  }

  Ok(buf)
}

/// `KSwitchStatement.writeCase(indent, buf, stat)`
fn write_case(ctx: &mut Ctx, indent: i32, buf: &mut TextBuffer, stat: StatId) -> Result<()> {
  let mut body = jmp_wrapper(ctx, stat, indent + 1, true)?;
  if body.count_lines() > 1 {
    buf.append("{").append_line_separator().append_buffer(body)?.append_indent(indent).append("}").append_line_separator();
  } else if !body.contains_only_whitespaces() {
    let indent_size = utf16_len(&decompiler_context::get_property_str(prefs::INDENT_STRING)) as i32;
    body.set_start(indent_size * (indent + 1));
    buf.append_buffer(body)?;
  } else {
    buf.append("{}").append_line_separator();
  }
  Ok(())
}

/// `KCatchStatement.toJava(indent)`
fn catch_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut indent = indent;
  let mut buf = TextBuffer::new();
  let defs = var_definitions(ctx, stat, indent)?;
  buf.append_buffer(defs)?;

  if ctx.is_labeled(stat)? {
    let id = ctx.s(stat)?.id;
    buf.append_indent(indent).append("label").append_int(id).append("@ ");
  }

  buf.append_indent(indent).append("try {").append_line_separator();
  indent += 1;

  let data = ctx.s(stat)?.as_catch().cloned().ok_or_else(|| DecompError::class_cast("not a CatchStatement"))?;
  for resource in &data.resources {
    // (TextBuffer.append(int): the indentation as a number)
    buf.append_int(indent);
    indent += 1;
    let r = expr_to_java(ctx, *resource, indent)?;
    buf.append_buffer(r)?.append(".use {").append_line_separator();
  }

  let first = first_of(ctx, stat)?;
  let t = java_jmp_wrapper(ctx, first, indent, false)?;
  buf.append_buffer(t)?;

  indent -= 1;
  buf.append_indent(indent).append("}");
  for _ in &data.resources {
    buf.append_line_separator();
    indent -= 1;
    buf.append_indent(indent).append("}");
  }

  let stats = ctx.stats_of(stat)?;
  for (i, st) in stats.iter().enumerate().skip(1) {
    let st = *st;

    let head = ctx.get_basichead(st)?;
    let bb = ctx.s(head)?.as_basic_block().ok_or_else(|| DecompError::class_cast("not a BasicBlockStatement"))?;
    let block = ctx.block(bb.block)?;
    if let Some(first_instr) = block.seq.instructions().first() {
      if first_instr.opcode == OPC_ASTORE {
        let offset = block.get_old_offset(0);
        if offset > -1 {
          buf.add_bytecode_mapping(offset);
        }
      }
    }

    buf.append(" catch (");
    let var = data.vars.get(i - 1).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i - 1)))?;
    let v = expr_to_java(ctx, var, indent)?;
    buf.append_buffer(v)?;
    buf.append(") {").append_line_separator();
    let s = stat_to_java(ctx, st, indent + 1)?;
    buf.append_buffer(s)?;
    buf.append_indent(indent).append("}");
  }

  buf.append_line_separator();

  Ok(buf)
}
