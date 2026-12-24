//! Output helpers of `ExprProcessor`: `getCastedExprent`, `listToJava`, `jmpWrapper`, ...

use foldhash::HashMap;

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::inferred::{get_inferred_expr_type, get_named_generics};
use crate::modules::decompiler::exps::{helpers, to_java, ExprKind, FunctionType, MonitorType};
use crate::modules::decompiler::stat_edge::{TYPE_BREAK, TYPE_CONTINUE, TYPE_REGULAR};
use crate::modules::decompiler::stats::{StatementType, STATEDGE_DIRECT_ALL};
use crate::modules::decompiler::text_types;
use crate::modules::decompiler::type_names::{self, UNDEFINED_TYPE_STRING};
use crate::structs::gen::var_type::{
  equals_exact, CodeType, VarType, VARTYPE_BYTE, VARTYPE_BYTE_OBJ, VARTYPE_INT, VARTYPE_OBJECT, VARTYPE_SHORT, VARTYPE_SHORT_OBJ, WILDCARD_EXTENDS,
  WILDCARD_NO, WILDCARD_SUPER,
};
use crate::util::text_buffer::TextBuffer;

/// `ExprProcessor.NullCastType`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NullCastType {
  /// old boolean true
  Cast,
  /// old boolean false
  DontCast,
  /// old boolean false and don't cast
  DontCastAtAll,
}

impl NullCastType {
  fn cast(self) -> bool {
    self == NullCastType::Cast
  }
}

/// `ExprProcessor.endsWithSemicolon(expr)`
pub fn ends_with_semicolon(ctx: &Ctx, id: ExprId) -> Result<bool> {
  Ok(match &ctx.e(id)?.kind {
    ExprKind::SwitchHead(_) | ExprKind::Monitor(_) | ExprKind::If(_) => false,
    ExprKind::Var(v) => !v.class_def,
    _ => true,
  })
}

/// `ExprProcessor.addDeletedGotoInstructionMapping(stat, buffer)`
pub fn add_deleted_goto_instruction_mapping(ctx: &Ctx, stat: StatId, buffer: &mut TextBuffer) -> Result<()> {
  if let Some(bb) = ctx.s(stat)?.as_basic_block() {
    let block = ctx.block(bb.block)?;
    let offsets = &block.instr_old_offsets;
    // some instructions have been deleted, but we still have offsets
    if !offsets.is_empty() && offsets.len() > block.seq.length() {
      if let Some(last) = offsets.last() {
        // add the last offset
        buffer.add_bytecode_mapping(*last);
      }
    }
  }
  Ok(())
}

/// `ExprProcessor.jmpWrapper(stat, indent, semicolon)`
pub fn jmp_wrapper(ctx: &mut Ctx, stat: StatId, indent: i32, semicolon: bool) -> Result<TextBuffer> {
  let mut buf = crate::modules::decompiler::stats::to_java::to_java(ctx, stat, indent)?;

  let lst_succs = ctx.get_successor_edges(stat, STATEDGE_DIRECT_ALL)?;
  if let [edge] = lst_succs.as_slice() {
    let e = ctx.edge(*edge)?.clone();
    let dest_is_exit = ctx.s(e.destination)?.type_ == StatementType::DummyExit;
    if e.type_ != TYPE_REGULAR && e.explicit && !dest_is_exit {
      buf.append_indent(indent);

      match e.type_ {
        TYPE_BREAK => {
          add_deleted_goto_instruction_mapping(ctx, stat, &mut buf)?;
          buf.append("break");
        }
        TYPE_CONTINUE => {
          add_deleted_goto_instruction_mapping(ctx, stat, &mut buf)?;
          buf.append("continue");
        }
        _ => {}
      }

      if e.labeled {
        let closure = e.closure.ok_or_else(|| DecompError::null("labeled edge without closure"))?;
        let id = ctx.s(closure)?.id;
        buf.append(" label").append_int(id);
      }
      buf.append(";").append_line_separator();
    }
  }

  if buf.length() == 0 && semicolon {
    buf.append_indent(indent).append(";").append_line_separator();
  }

  Ok(buf)
}

/// `Exprent.sortIndexed(lst)`: runs of variable definitions are (stably) sorted by index.
fn sort_indexed(ctx: &Ctx, lst: &[ExprId]) -> Result<Vec<ExprId>> {
  let mut ret: Vec<ExprId> = Vec::with_capacity(lst.len());
  let mut defs: Vec<(i32, ExprId)> = Vec::new();

  for &e in lst {
    match ctx.e(e)?.as_var() {
      Some(v) if v.definition => defs.push((v.index, e)),
      _ => {
        if !defs.is_empty() {
          defs.sort_by_key(|d| d.0);
          ret.extend(defs.drain(..).map(|d| d.1));
        }
        ret.push(e);
      }
    }
  }
  if !defs.is_empty() {
    defs.sort_by_key(|d| d.0);
    ret.extend(defs.drain(..).map(|d| d.1));
  }
  Ok(ret)
}

/// `ExprProcessor.listToJava(lst, indent)`
pub fn list_to_java(ctx: &mut Ctx, lst: &[ExprId], indent: i32) -> Result<TextBuffer> {
  if lst.is_empty() {
    return Ok(TextBuffer::new());
  }

  let mut buf = TextBuffer::new();
  let lst = sort_indexed(ctx, lst)?;

  for expr in lst {
    let class_def = matches!(&ctx.e(expr)?.kind, ExprKind::Var(v) if v.class_def);
    if buf.length() > 0 && class_def {
      // separates local class definition from previous statements
      buf.append_line_separator();
    }

    get_inferred_expr_type(ctx, expr, None)?;

    let content = to_java::to_java(ctx, expr, indent)?;

    if content.length() > 0 {
      if !class_def {
        buf.append_indent(indent);
      }
      buf.append_buffer(content)?;
      if let Some(m) = ctx.e(expr)?.as_monitor() {
        if m.mon_type == MonitorType::Enter {
          buf.append("{} // $VF: monitorenter "); // empty synchronized block
        }
      }
      let semicolon = match crate::plugins::language_spec_ends_with_semicolon(ctx, expr)? {
        Some(s) => s,
        None => ends_with_semicolon(ctx, expr)?,
      };
      if semicolon {
        buf.append_char(';');
      }
      buf.append_line_separator();
    }
  }

  Ok(buf)
}

/// `ExprProcessor.getCastedExprent(exprent, leftType, buffer, indent, castNull)`
pub fn get_casted_exprent_simple(ctx: &mut Ctx, exprent: ExprId, left_type: &VarType, buffer: &mut TextBuffer, indent: i32, cast_null: bool) -> Result<bool> {
  get_casted_exprent(
    ctx,
    exprent,
    left_type,
    buffer,
    indent,
    if cast_null { NullCastType::Cast } else { NullCastType::DontCast },
    false,
    false,
    false,
  )
}

/// `ExprProcessor.getCastedExprent(exprent, leftType, buffer, indent, castNull, castAlways, castNarrowing, unbox)`
#[allow(clippy::too_many_arguments)]
pub fn get_casted_exprent(
  ctx: &mut Ctx,
  exprent: ExprId,
  left_type: &VarType,
  buffer: &mut TextBuffer,
  indent: i32,
  cast_null: NullCastType,
  cast_always: bool,
  cast_narrowing: bool,
  unbox: bool,
) -> Result<bool> {
  let mut exprent = exprent;
  let mut left_type = left_type.clone();

  if unbox {
    // "unbox" invocation parameters, e.g. 'byteSet.add((byte)123)' or 'new ShortContainer((short)813)'
    if let Some(inv) = ctx.e(exprent)?.as_invocation().cloned() {
      if helpers::is_boxing_call(ctx, exprent)? && !inv.boxing.force_boxing {
        exprent = inv.param(0)?;
        let param_type = inv.descriptor.params.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?.type_;
        if let Some(c) = ctx.e(exprent)?.as_const() {
          if c.const_type.type_ != param_type {
            left_type = VarType::of(param_type);
          }
        }
      }
    }
  }

  let right_type = get_inferred_expr_type(ctx, exprent, Some(&left_type))?;
  exprent = narrow_generic_cast_type(ctx, exprent, &left_type)?;

  let do_cast = !left_type.higher_equal_in_lattice_than(&right_type) && (right_type == VARTYPE_OBJECT || left_type.type_ != CodeType::Object);
  let do_cast_null = cast_null.cast() && right_type.type_ == CodeType::Null && type_names::get_type_name(ctx, &left_type, true)? != UNDEFINED_TYPE_STRING;
  let do_cast_narrowing = cast_narrowing && is_int_constant(ctx, exprent)? && is_narrowed_int_type(&left_type);
  let do_cast_generics = do_generic_types_cast(ctx, &left_type, &right_type)?;

  let mut cast = cast_always || do_cast || do_cast_null || do_cast_narrowing || do_cast_generics;

  if cast_null == NullCastType::DontCastAtAll && right_type.type_ == CodeType::Null {
    cast = cast_always;
  }

  let cast_lambda = !cast
    && match ctx.e(exprent)?.as_new() {
      Some(n) => left_type != right_type && lambda_needs_cast(ctx, &left_type, exprent, n.lambda, n.method_reference)?,
      None => false,
    };

  let quote = cast && to_java::get_precedence(ctx, exprent)? >= FunctionType::Cast.precedence();

  // cast instead to 'byte' / 'short' when int constant is used as a value for 'Byte' / 'Short'
  if cast_narrowing {
    if let Some(c) = ctx.e(exprent)?.as_const() {
      if !c.is_null() {
        if left_type == VARTYPE_BYTE_OBJ {
          left_type = VARTYPE_BYTE;
        } else if left_type == VARTYPE_SHORT_OBJ {
          left_type = VARTYPE_SHORT;
        }
      }
    }
  }

  if cast {
    buffer.append_char('(');
    text_types::append_cast_type_name(ctx, buffer, &left_type)?;
    buffer.append_char(')');
  }

  if cast_lambda {
    buffer.append_char('(');
    text_types::append_cast_type_name(ctx, buffer, &right_type)?;
    buffer.append_char(')');
  }

  if quote {
    buffer.append_char('(');
  }

  if ctx.e(exprent)?.is_const() {
    helpers::adjust_const_type(ctx, exprent, &left_type)?;
  }

  if cast {
    // Don't cast vararg array creation! Force regular array creation instead
    if let Some(n) = ctx.em(exprent)?.as_new_mut() {
      if n.is_var_arg_param {
        n.is_var_arg_param = false;
      }
    }
  }

  let t = to_java::to_java(ctx, exprent, indent)?;
  buffer.append_buffer(t)?;

  if quote {
    buffer.append_char(')');
  }

  Ok(cast)
}

/// `ExprProcessor.narrowGenericCastType(expr, type)`: `(Obj)expr; -> (Obj<T>)expr;`
pub fn narrow_generic_cast_type(ctx: &mut Ctx, expr: ExprId, t: &VarType) -> Result<ExprId> {
  if !t.is_generic() {
    return Ok(expr);
  }
  let func = match ctx.e(expr)?.as_function() {
    Some(f) if f.func_type == FunctionType::Cast => f.clone(),
    _ => return Ok(expr),
  };
  let func_type = get_expr_type(ctx, expr)?;

  if func_type.val() == t.val() && !t.arguments().is_empty() {
    // Trying to cast to a generic type but the cast isn't generic- invalid!
    if !func_type.is_generic() {
      let cast = func.operand(1)?;
      match ctx.em(cast)?.as_const_mut() {
        Some(c) => c.const_type = t.clone(),
        None => return Err(DecompError::class_cast("cast type is not a ConstExprent")),
      }
    } else if equals_exact(t, &func_type) && !func.needs_cast {
      if let Some(f) = ctx.em(expr)?.as_function_mut() {
        f.needs_cast = true;
      }
    }
  }
  Ok(expr)
}

/// `ExprProcessor.doGenericTypesCast(ex, left, right)`: checks if two generic types should cast based on their type parameters.
fn do_generic_types_cast(ctx: &Ctx, left: &VarType, right: &VarType) -> Result<bool> {
  let named = get_named_generics(ctx)?;

  if left.is_generic() && right.is_generic() {
    if should_generic_types_cast(&named, left, Some(right)) {
      return Ok(true);
    }

    let la = left.arguments();
    let ra = right.arguments();
    if la.len() != ra.len() {
      return Ok(false);
    }

    for (left_type, right_type) in la.iter().zip(ra.iter()) {
      if right_type.is_none() && left_type.is_some() {
        return Ok(true);
      }

      if let Some(lt) = left_type {
        if should_generic_types_cast(&named, lt, right_type.as_ref()) {
          return Ok(true);
        }
      }
    }
  }

  Ok(false)
}

fn should_generic_types_cast(named: &HashMap<VarType, Vec<VarType>>, left_type: &VarType, right_type: Option<&VarType>) -> bool {
  if !left_type.is_generic() {
    return false;
  }
  // the callers return before passing a missing (`null` in Java) right type
  let right_type = match right_type {
    Some(r) => r,
    None => return false,
  };

  if right_type.is_generic() {
    let lw = left_type.wildcard();
    let rw = right_type.wildcard();

    if left_type.higher_equal_in_lattice_than(right_type) {
      // Casting Clazz<?> to Clazz<T> or Clazz<Concrete>
      if (lw == WILDCARD_NO || lw == WILDCARD_EXTENDS) && rw == WILDCARD_SUPER {
        let mut ok = true;
        if lw == WILDCARD_EXTENDS {
          // Equals, ignoring wildcards
          if !left_type.arguments().is_empty() && !right_type.arguments().is_empty() && left_type == right_type {
            ok = false;
          }
        }

        if ok {
          return true;
        }
      }
    } else {
      if lw == WILDCARD_EXTENDS && rw == WILDCARD_SUPER {
        return true;
      }
      // Trying to cast two independent generics to each other? Check if they're both the base generic type (i.e. Object)
      // and force a cast if so.
      if left_type.type_ == CodeType::GenVar && right_type.type_ == CodeType::GenVar && lw == WILDCARD_NO {
        if let (Some(l), Some(r)) = (named.get(left_type), named.get(right_type)) {
          if l.contains(&VARTYPE_OBJECT) && r.contains(&VARTYPE_OBJECT) {
            return true;
          }
        }
      }
    }

    if (lw == WILDCARD_NO || lw == WILDCARD_SUPER) && rw == WILDCARD_EXTENDS {
      return true;
    }

    // Recurse on the type
    // Notably, *only* recurse if the current wildcard types are the same- otherwise we may run into incorrect casting behavior
    let la = left_type.arguments();
    let ra = right_type.arguments();
    if la.len() != ra.len() {
      return false;
    }

    if lw == rw {
      for (lt, rt) in la.iter().zip(ra.iter()) {
        // Subset of Type<?> -> Type<T> check: Only check for genvars. If T is concrete, then don't force casting.
        if let (None, Some(l)) = (rt, lt) {
          if l.type_ == CodeType::GenVar {
            return true;
          }
        }

        if let (Some(l), Some(r)) = (lt, rt) {
          if should_generic_types_cast(named, l, Some(r)) {
            return true;
          }
        }
      }
    }
  } else {
    // Right is not generic
    // Check for casting a concrete rightType to a specific left generic
    // e.g. (List<T>)list where 'list' is List<Object>
    if left_type.wildcard() == WILDCARD_NO && left_type.arguments().is_empty() {
      return true;
    }
  }

  false
}

fn is_int_constant(ctx: &Ctx, exprent: ExprId) -> Result<bool> {
  Ok(match ctx.e(exprent)?.as_const() {
    Some(c) => matches!(c.const_type.type_, CodeType::Byte | CodeType::ByteChar | CodeType::Short | CodeType::ShortChar | CodeType::Int),
    None => false,
  })
}

fn is_narrowed_int_type(t: &VarType) -> bool {
  VARTYPE_INT.higher_in_lattice_than(t) || *t == VARTYPE_BYTE_OBJ || *t == VARTYPE_SHORT_OBJ
}

fn lambda_needs_cast(ctx: &Ctx, left: &VarType, exprent: ExprId, lambda: bool, method_reference: bool) -> Result<bool> {
  if lambda && !method_reference {
    let cls = decompiler_context::struct_context().and_then(|c| c.get_class(left.val()));
    return Ok(match cls {
      None => true,
      Some(c) => c.get_method_by_key(&helpers::lambda_method_key(ctx, exprent)?).is_none(),
    });
  }
  Ok(false)
}
