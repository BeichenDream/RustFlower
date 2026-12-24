//! `Statement.toJava(indent)` for all statement types.

use crate::code::code_constants::{OPC_ASTORE, OPC_MONITOREXIT};
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::StatId;
use crate::modules::decompiler::expr_output::{jmp_wrapper, list_to_java};
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::inferred::get_inferred_expr_type;
use crate::modules::decompiler::exps::to_java::{retyped_const_copy, to_java as expr_to_java, write_case_value};
use crate::modules::decompiler::stat_edge::TYPE_BREAK;
use crate::modules::decompiler::stats::{DoType, StatKind, StatementType, STATEDGE_DIRECT_ALL};
use crate::modules::decompiler::type_names;
use crate::structs::gen::var_type::{CodeType, VarType, VARTYPE_NULL};
use crate::util::depth;
use crate::util::text_buffer::TextBuffer;
use crate::util::text_util::get_indent_string;

/// `statement.toJava(indent)`
pub fn to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let _g = depth::guard()?;
  if let Some(ext) = ctx.s(stat)?.ext.clone() {
    return ext.to_java(ctx, stat, indent);
  }
  base_to_java(ctx, stat, indent)
}

/// `super.toJava(indent)` of a statement subclass.
pub fn base_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let t = ctx.s(stat)?.type_;
  match t {
    StatementType::BasicBlock => basic_block_to_java(ctx, stat, indent),
    StatementType::Sequence => sequence_to_java(ctx, stat, indent),
    StatementType::General => general_to_java(ctx, stat, indent),
    StatementType::Root => root_to_java(ctx, stat, indent),
    StatementType::If => if_to_java(ctx, stat, indent),
    StatementType::Do => do_to_java(ctx, stat, indent),
    StatementType::Switch => switch_to_java(ctx, stat, indent),
    StatementType::Synchronized => synchronized_to_java(ctx, stat, indent),
    StatementType::TryCatch => catch_to_java(ctx, stat, indent),
    StatementType::CatchAll => catch_all_to_java(ctx, stat, indent),
    StatementType::DummyExit | StatementType::Other => Err(DecompError::runtime("not implemented")),
  }
}

fn var_definitions(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let defs = ctx.s(stat)?.var_definitions.clone();
  list_to_java(ctx, &defs, indent)
}

fn label_line(ctx: &Ctx, buf: &mut TextBuffer, stat: StatId, indent: i32) -> Result<()> {
  if ctx.is_labeled(stat)? {
    let id = ctx.s(stat)?.id;
    buf.append_indent(indent).append("label").append_int(id).append(":").append_line_separator();
  }
  Ok(())
}

fn first_of(ctx: &Ctx, stat: StatId) -> Result<StatId> {
  ctx.s(stat)?.first.ok_or_else(|| DecompError::null("statement without first child"))
}

fn basic_block_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut tb = var_definitions(ctx, stat, indent)?;
  if ctx.is_labeled(stat)? {
    let id = ctx.s(stat)?.id;
    tb.append_indent(indent).append("label").append_int(id).append_char(':').append("// $VF: Invalid label!").append_line_separator();
  }

  let exprents = ctx.s(stat)?.exprents.clone().unwrap_or_default();
  let t = list_to_java(ctx, &exprents, indent)?;
  tb.append_buffer(t)?;
  Ok(tb)
}

fn sequence_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();
  let islabeled = ctx.is_labeled(stat)?;
  let mut indent = indent;

  let defs = var_definitions(ctx, stat, indent)?;
  buf.append_buffer(defs)?;

  if islabeled {
    let id = ctx.s(stat)?.id;
    buf.append_indent(indent).append("label").append_int(id).append(": {").append_line_separator();
    indent += 1;
  }

  let mut notempty = false;

  let stats = ctx.stats_of(stat)?;
  for (i, st) in stats.iter().enumerate() {
    let s = jmp_wrapper(ctx, *st, indent, false)?;

    if i > 0 && !s.contains_only_whitespaces() && notempty {
      buf.append_line_separator();
    }

    let s_notempty = !s.contains_only_whitespaces();
    buf.append_buffer(s)?;

    notempty = s_notempty;
  }

  if islabeled {
    buf.append_indent(indent - 1).append("}").append_line_separator();
  }

  Ok(buf)
}

fn general_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();

  label_line(ctx, &mut buf, stat, indent)?;

  buf.append_indent(indent).append("abstract statement {").append_line_separator();
  for st in ctx.stats_of(stat)? {
    let t = to_java(ctx, st, indent + 1)?;
    buf.append_buffer(t)?;
  }
  buf.append_indent(indent).append("}");
  buf.append_line_separator();

  Ok(buf)
}

fn root_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut buf = var_definitions(ctx, stat, indent)?;
  let first = first_of(ctx, stat)?;
  let t = to_java(ctx, first, indent)?;
  buf.append_buffer(t)?;
  Ok(buf)
}

fn if_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();

  let defs = var_definitions(ctx, stat, indent)?;
  buf.append_buffer(defs)?;

  let first = first_of(ctx, stat)?;
  let ft = to_java(ctx, first, indent)?;
  buf.append_buffer(ft)?;

  label_line(ctx, &mut buf, stat, indent)?;

  let data = ctx.s(stat)?.as_if().cloned().ok_or_else(|| DecompError::class_cast("not an IfStatement"))?;

  buf.append_indent(indent);
  // Condition can be null in early processing stages
  match data.head {
    Some(condition) => {
      let t = expr_to_java(ctx, condition, indent)?;
      buf.append_buffer(t)?;
    }
    None => {
      buf.append("if <null condition>");
    }
  }
  buf.append(" {").append_line_separator();

  match data.ifstat {
    None => {
      let ifedge = data.ifedge.ok_or_else(|| DecompError::null("if statement without if edge"))?;
      let e = ctx.edge(ifedge)?.clone();
      let mut semicolon = false;
      if e.explicit {
        semicolon = true;
        if e.type_ == TYPE_BREAK {
          // break
          buf.append_indent(indent + 1).append("break");
        } else {
          // continue
          buf.append_indent(indent + 1).append("continue");
        }

        if e.labeled {
          buf.append(" label");
          match e.closure {
            None => {
              buf.append("<unknownclosure>");
            }
            Some(c) => {
              let id = ctx.s(c)?.id;
              buf.append_int(id);
            }
          }
        }
      }
      if semicolon {
        buf.append(";").append_line_separator();
      }
    }
    Some(ifstat) => {
      let t = jmp_wrapper(ctx, ifstat, indent + 1, true)?;
      buf.append_buffer(t)?;
    }
  }

  let mut elseif = false;

  if let Some(elsestat) = data.elsestat {
    if is_else_if(ctx, elsestat)? {
      // else if
      buf.append_indent(indent).append("} else ");

      let mut content = jmp_wrapper(ctx, elsestat, indent, false)?;
      content.set_start(crate::util::java_chars::utf16_len(&get_indent_string(indent)) as i32);
      buf.append_buffer(content)?;

      elseif = true;
    } else {
      let content = jmp_wrapper(ctx, elsestat, indent + 1, false)?;

      if content.length() > 0 {
        buf.append_indent(indent).append("} else {").append_line_separator();
        buf.append_buffer(content)?;
      }
    }
  }

  if !elseif {
    buf.append_indent(indent).append("}").append_line_separator();
  }

  Ok(buf)
}

fn is_else_if(ctx: &Ctx, elsestat: StatId) -> Result<bool> {
  let s = ctx.s(elsestat)?;
  if s.type_ != StatementType::If || !s.var_definitions.is_empty() {
    return Ok(false);
  }
  let first = s.first.ok_or_else(|| DecompError::null("statement without first child"))?;
  match &ctx.s(first)?.exprents {
    Some(e) if e.is_empty() => {}
    _ => return Ok(false),
  }
  if ctx.is_labeled(elsestat)? {
    return Ok(false);
  }
  let succs = ctx.get_successor_edges(elsestat, STATEDGE_DIRECT_ALL)?;
  match succs.first() {
    None => Ok(true),
    Some(e) => Ok(!ctx.edge(*e)?.explicit),
  }
}

fn do_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();

  let defs = var_definitions(ctx, stat, indent)?;
  buf.append_buffer(defs)?;

  label_line(ctx, &mut buf, stat, indent)?;

  let data = ctx.s(stat)?.as_do().cloned().ok_or_else(|| DecompError::class_cast("not a DoStatement"))?;
  let first = first_of(ctx, stat)?;
  let cond = || data.condition.ok_or_else(|| DecompError::null("loop condition is null"));

  match data.looptype {
    DoType::Infinite => {
      buf.append_indent(indent).append("while (true) {").append_line_separator();
      let t = jmp_wrapper(ctx, first, indent + 1, false)?;
      buf.append_buffer(t)?;
      buf.append_indent(indent).append("}").append_line_separator();
    }
    DoType::DoWhile => {
      buf.append_indent(indent).append("do {").append_line_separator();
      let t = jmp_wrapper(ctx, first, indent + 1, false)?;
      buf.append_buffer(t)?;
      buf.append_indent(indent).append("} while (");
      buf.push_newline_group(indent, 1);
      buf.append_possible_newline();
      let c = expr_to_java(ctx, cond()?, indent)?;
      buf.append_buffer(c)?;
      buf.append_possible_newline_alt("", true);
      buf.pop_newline_group()?;
      buf.append(");").append_line_separator();
    }
    DoType::While => {
      buf.append_indent(indent).append("while (");
      buf.push_newline_group(indent, 1);
      buf.append_possible_newline();
      let c = expr_to_java(ctx, cond()?, indent)?;
      buf.append_buffer(c)?;
      buf.append_possible_newline_alt("", true);
      buf.pop_newline_group()?;
      buf.append(") {").append_line_separator();
      let t = jmp_wrapper(ctx, first, indent + 1, false)?;
      buf.append_buffer(t)?;
      buf.append_indent(indent).append("}").append_line_separator();
    }
    DoType::For => {
      buf.append_indent(indent);
      buf.push_newline_group(indent, 1);
      buf.append("for (");
      if let Some(init) = data.init {
        let t = expr_to_java(ctx, init, indent)?;
        buf.append_buffer(t)?;
      }
      buf.append(";").append_possible_newline_str(" ");
      let c = expr_to_java(ctx, cond()?, indent)?;
      buf.append_buffer(c)?;
      buf.append(";").append_possible_newline_str(" ");
      let inc = data.inc.ok_or_else(|| DecompError::null("loop increment is null"))?;
      let i = expr_to_java(ctx, inc, indent)?;
      buf.append_buffer(i)?;
      buf.append_possible_newline_alt("", true);
      buf.pop_newline_group()?;
      buf.append(") {").append_line_separator();
      let t = jmp_wrapper(ctx, first, indent + 1, false)?;
      buf.append_buffer(t)?;
      buf.append_indent(indent).append("}").append_line_separator();
    }
    DoType::ForEach => {
      let init = data.init.ok_or_else(|| DecompError::null("loop initializer is null"))?;
      let inc = data.inc.ok_or_else(|| DecompError::null("loop increment is null"))?;
      buf.append_indent(indent).append("for (");
      let it = expr_to_java(ctx, init, indent)?;
      buf.append_buffer(it)?;
      get_inferred_expr_type(ctx, inc, None)?; //TODO: Find a better then null? For now just calls it to clear casts if needed
      buf.append(" : ");
      let t = expr_to_java(ctx, inc, indent)?;
      buf.append_buffer(t)?;
      buf.append(") {").append_line_separator();
      let b = jmp_wrapper(ctx, first, indent + 1, true)?;
      buf.append_buffer(b)?;
      buf.append_indent(indent).append("}").append_line_separator();
    }
  }

  Ok(buf)
}

fn switch_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();
  let defs = var_definitions(ctx, stat, indent)?;
  buf.append_buffer(defs)?;
  let first = first_of(ctx, stat)?;
  let ft = to_java(ctx, first, indent)?;
  buf.append_buffer(ft)?;

  let show_phantom = decompiler_context::get_option(prefs::SHOW_HIDDEN_STATEMENTS);
  let phantom = ctx.s(stat)?.phantom;

  // Is phantom and we don't want to show- just return what we have so far
  if phantom && !show_phantom {
    return Ok(buf);
  }

  label_line(ctx, &mut buf, stat, indent)?;

  buf.append_indent(indent);
  if phantom {
    buf.append("/*");
  }

  let sw = ctx.s(stat)?.as_switch().cloned().ok_or_else(|| DecompError::class_cast("not a SwitchStatement"))?;
  let head = sw.head.ok_or_else(|| DecompError::null("switch head is null"))?;
  let ht = expr_to_java(ctx, head, indent)?;
  buf.append_buffer(ht)?.append(" {").append_line_separator();

  let switch_type = get_expr_type(ctx, head)?;

  for (i, case_stat) in sw.case_statements.iter().enumerate() {
    let case_stat = *case_stat;
    let edges = sw.case_edges.get(i).cloned().ok_or_else(|| DecompError::index("case edges"))?;
    let values = sw.case_values.get(i).cloned().ok_or_else(|| DecompError::index("case values"))?;
    let guard = sw.case_guards.get(i).copied().flatten();
    let scoped = sw.scoped_case_statements.contains(&case_stat);

    for (j, edge) in edges.iter().enumerate() {
      if Some(*edge) == sw.default_edge {
        buf.append_indent(indent + 1).append("default:");
        if scoped && j == edges.len() - 1 {
          buf.append(" {");
        }

        buf.append_line_separator();
      } else {
        let value = values.get(j).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", j, values.len())))?;
        let mut value = value.ok_or_else(|| DecompError::null("case value is null"))?;

        buf.append_indent(indent + 1).append("case ");

        if ctx.e(value)?.is_const() && get_expr_type(ctx, value)? != VARTYPE_NULL {
          value = retyped_const_copy(ctx, value, &switch_type)?;
        }
        write_case_value(ctx, &mut buf, value, indent)?;

        if let Some(g) = guard {
          let t = expr_to_java(ctx, g, 0)?;
          buf.append(" when ").append_buffer(t)?;
        }

        buf.append(":");
        if scoped && j == edges.len() - 1 {
          buf.append(" {");
        }
        buf.append_line_separator();
      }
    }

    let t = jmp_wrapper(ctx, case_stat, indent + 2, false)?;
    buf.append_buffer(t)?;

    if scoped {
      buf.append_indent(indent + 1);
      buf.append("}");
      buf.append_line_separator();
    }
  }

  buf.append_indent(indent).append("}").append_line_separator();

  if phantom {
    buf.append("*/");
  }

  Ok(buf)
}

fn synchronized_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();
  let defs = var_definitions(ctx, stat, indent)?;
  buf.append_buffer(defs)?;
  let first = first_of(ctx, stat)?;
  let ft = to_java(ctx, first, indent)?;
  buf.append_buffer(ft)?;

  label_line(ctx, &mut buf, stat, indent)?;

  let data = ctx.s(stat)?.as_sync().cloned().ok_or_else(|| DecompError::class_cast("not a SynchronizedStatement"))?;

  buf.append_indent(indent);
  // monitor can be null in early processing stages
  match data.head {
    Some(h) => {
      let t = expr_to_java(ctx, h, indent)?;
      buf.append_buffer(t)?;
    }
    None => {
      buf.append("synchronized <null condition> ");
    }
  }
  buf.append(" {").append_line_separator();

  let body = data.body.ok_or_else(|| DecompError::null("synchronized statement without body"))?;
  let t = jmp_wrapper(ctx, body, indent + 1, true)?;
  buf.append_buffer(t)?;

  buf.append_indent(indent).append("}");
  map_monitor_exit_instr(ctx, body, &mut buf)?;
  buf.append_line_separator();

  Ok(buf)
}

fn map_monitor_exit_instr(ctx: &Ctx, body: StatId, buffer: &mut TextBuffer) -> Result<()> {
  let head = ctx.get_basichead(body)?;
  let bb = ctx.s(head)?.as_basic_block().ok_or_else(|| DecompError::class_cast("not a BasicBlockStatement"))?;
  let block = ctx.block(bb.block)?;
  if let Some(last) = block.seq.last() {
    if last.opcode == OPC_MONITOREXIT {
      let offset = block.get_old_offset(block.size().saturating_sub(1));
      if offset > -1 {
        buffer.add_bytecode_mapping(offset);
      }
    }
  }
  Ok(())
}

fn catch_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let mut buf = TextBuffer::new();

  let defs = var_definitions(ctx, stat, indent)?;
  buf.append_buffer(defs)?;

  label_line(ctx, &mut buf, stat, indent)?;

  let data = ctx.s(stat)?.as_catch().cloned().ok_or_else(|| DecompError::class_cast("not a CatchStatement"))?;

  if data.resources.is_empty() {
    buf.append_indent(indent).append("try {").append_line_separator();
  } else {
    buf.append_indent(indent).append("try (");

    if data.resources.len() > 1 {
      buf.append_line_separator();
      let t = list_to_java(ctx, &data.resources, indent + 1)?;
      buf.append_buffer(t)?;
      buf.append_indent(indent);
    } else {
      let r = *data.resources.first().ok_or_else(|| DecompError::index("Index 0 out of bounds"))?;
      let t = expr_to_java(ctx, r, indent + 1)?;
      buf.append_buffer(t)?;
    }
    buf.append(") {").append_line_separator();
  }

  let first = first_of(ctx, stat)?;
  let t = jmp_wrapper(ctx, first, indent + 1, true)?;
  buf.append_buffer(t)?;
  buf.append_indent(indent).append("}");

  let stats = ctx.stats_of(stat)?;
  for (i, st) in stats.iter().enumerate().skip(1) {
    let st = *st;
    // map first instruction storing the exception to the catch statement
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

    let exception_types = data.exctstrings.get(i - 1).cloned().ok_or_else(|| DecompError::index("exception types"))?;
    for (exc_index, et) in exception_types.iter().enumerate() {
      let name = type_names::get_cast_type_name(ctx, &VarType::new(CodeType::Object, 0, Some(et)), true)?;
      if exception_types.len() > 1 && exc_index > 0 {
        // multi-catch, Java 7 style
        buf.append(" | ");
      }
      buf.append(&name);
    }

    buf.append(" ");

    let var = *data.vars.get(i - 1).ok_or_else(|| DecompError::index("catch variable"))?;

    // Temporarily set variable as not a definition, since we just wrote the type above
    let was_definition = ctx.e(var)?.as_var().map(|v| v.definition).ok_or_else(|| DecompError::class_cast("not a VarExprent"))?;
    if let Some(v) = ctx.em(var)?.as_var_mut() {
      v.definition = false;
    }
    let vt = expr_to_java(ctx, var, indent);
    if let Some(v) = ctx.em(var)?.as_var_mut() {
      v.definition = was_definition;
    }
    buf.append_buffer(vt?)?;

    buf.append(") {").append_line_separator();
    let t = jmp_wrapper(ctx, st, indent + 1, false)?;
    buf.append_buffer(t)?.append_indent(indent).append("}");
  }
  buf.append_line_separator();

  Ok(buf)
}

fn catch_all_to_java(ctx: &mut Ctx, stat: StatId, indent: i32) -> Result<TextBuffer> {
  let new_line_separator = decompiler_context::get_new_line_separator();

  let mut buf = TextBuffer::new();

  let defs = var_definitions(ctx, stat, indent)?;
  buf.append_buffer(defs)?;

  let labeled = ctx.is_labeled(stat)?;
  if labeled {
    let id = ctx.s(stat)?.id;
    buf.append_indent(indent).append("label").append_int(id).append(":").append_line_separator();
  }

  let data = ctx.s(stat)?.as_catch_all().cloned().ok_or_else(|| DecompError::class_cast("not a CatchAllStatement"))?;
  let first = first_of(ctx, stat)?;

  let lst_succs = ctx.get_successor_edges(first, STATEDGE_DIRECT_ALL)?;
  let first_s = ctx.s(first)?;
  let first_is_catch = matches!(first_s.kind, StatKind::TryCatch(_));
  let first_defs_empty = first_s.var_definitions.is_empty();
  let succ_ok = match lst_succs.first() {
    None => true,
    Some(e) => !ctx.edge(*e)?.explicit,
  };
  if first_is_catch && first_defs_empty && data.is_finally && !labeled && !ctx.is_labeled(first)? && succ_ok {
    let mut content = jmp_wrapper(ctx, first, indent, true)?;
    let l = content.length() - crate::util::java_chars::utf16_len(new_line_separator) as i32;
    content.set_length(l);
    buf.append_buffer(content)?;
  } else {
    buf.append_indent(indent).append("try {").append_line_separator();
    let t = jmp_wrapper(ctx, first, indent + 1, true)?;
    buf.append_buffer(t)?;
    buf.append_indent(indent).append("}");
  }

  if data.is_finally {
    buf.append(" finally");
  } else {
    let v = *data.vars.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;
    let t = expr_to_java(ctx, v, indent)?;
    buf.append(" catch (").append_buffer(t)?.append(")");
  }
  buf.append(" {").append_line_separator();

  if let Some(m) = data.monitor {
    let t = expr_to_java(ctx, m, indent)?;
    buf.append_indent(indent + 1).append("if (").append_buffer(t)?.append(") {").append_line_separator();
  }

  let handler = data.handler.ok_or_else(|| DecompError::null("catch all statement without handler"))?;
  let t = jmp_wrapper(ctx, handler, indent + 1 + if data.monitor.is_some() { 1 } else { 0 }, true)?;
  buf.append_buffer(t)?;

  if data.monitor.is_some() {
    buf.append_indent(indent + 1).append("}").append_line_separator();
  }

  buf.append_indent(indent).append("}").append_line_separator();

  Ok(buf)
}
