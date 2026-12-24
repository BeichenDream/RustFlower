//! `FunctionExprent.toJava(indent)` and `wrapOperandString`.

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::to_java::{get_precedence, to_java as expr_to_java};
use crate::modules::decompiler::exps::{helpers, pattern, ExprKind, FunctionExprent, FunctionType};
use crate::modules::decompiler::text_types;
use crate::modules::decompiler::type_names;
use crate::structs::consts::ConstValue;
use crate::structs::gen::var_type::{VARTYPE_DOUBLE, VARTYPE_FLOAT, VARTYPE_INT, VARTYPE_OBJECT};
use crate::util::int_helper::adjusted_int_representation;
use crate::util::text_buffer::TextBuffer;

fn func(ctx: &Ctx, id: ExprId) -> Result<FunctionExprent> {
  ctx.e(id)?.as_function().cloned().ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))
}

/// `wrapOperandString(expr, eq, indent, newlineGroup)`
pub fn wrap_operand_string(ctx: &mut Ctx, this: ExprId, expr: ExprId, eq: bool, indent: i32, newline_group: bool) -> Result<TextBuffer> {
  let this_type = func(ctx, this)?.func_type;
  let myprec = get_precedence(ctx, this)?;
  let exprprec = get_precedence(ctx, expr)?;

  let mut parentheses = exprprec > myprec;
  if !parentheses && eq {
    parentheses = exprprec == myprec;
    if parentheses {
      if ctx.e(expr)?.is_function_type(this_type) {
        // Float operations are not assocative!
        let et = get_expr_type(ctx, expr)?;
        if !et.is_constant(&VARTYPE_FLOAT) && !et.is_constant(&VARTYPE_DOUBLE) {
          parentheses = !this_type.is_associative();
        }
      }
    }
  }

  if newline_group && !parentheses && myprec == exprprec {
    if let Some(f) = ctx.e(expr)?.as_function() {
      let mut target = expr;
      if f.func_type == FunctionType::Cast && !f.needs_cast {
        let sub = f.operand(0)?;
        if ctx.e(sub)?.as_function().is_some() {
          target = sub;
        }
      }
      if let Some(tf) = ctx.em(target)?.as_function_mut() {
        tf.disable_newline_group_creation = true;
      }
    }
  }

  let mut res = expr_to_java(ctx, expr, indent)?;

  if parentheses {
    let old_res = res;
    res = TextBuffer::new();
    res.append("(");
    res.push_newline_group(indent, 1);
    res.append_possible_newline();
    res.append_buffer(old_res)?;
    res.append_possible_newline_alt("", true);
    res.pop_newline_group()?;
    res.append(")");
  }

  Ok(res)
}

fn is_int_const(ctx: &Ctx, id: ExprId) -> Result<Option<i32>> {
  if let Some(c) = ctx.e(id)?.as_const() {
    // (a reference comparison in Java: only the constant object, not an equal type)
    if c.const_type.is_constant(&VARTYPE_INT) {
      return match c.value {
        ConstValue::Int(i) => Ok(Some(i)),
        _ => Err(DecompError::class_cast("constant value is not an Integer")),
      };
    }
  }
  Ok(None)
}

/// `FunctionExprent.toJava(indent)`
pub fn to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let f = func(ctx, id)?;
  if f.func_type == FunctionType::Other {
    return Err(DecompError::plugin("cannot write a plugin-only function as Java"));
  }

  let bc = ctx.e(id)?.bytecode.clone();
  let mut buf = TextBuffer::new();
  buf.add_bytecode_mapping_set(bc.as_ref());

  // If we're an unsigned right shift or lower, this function can be represented as a single leftHand + functionType + rightHand operation.
  if f.func_type.is_arithmetic_binary_operation() {
    let left = f.operand(0)?;
    let right = f.operand(1)?;

    // Minecraft specific hot fix: If we're doing arithmetic or bitwise math by a char value, we can assume that it's wrong behavior.
    // We check for this and then fix it by resetting the param to be an int instead of a char.
    // This fixes cases where "& 65535" and "& 0xFFFF" get wrongly decompiled as "& '￿'".
    // Checks to see if the right expression is a constant and then adjust the type from char to int if the left is an int.
    // Failing that, check the left hand side and then do the same.
    if ctx.e(right)?.is_const() {
      let lt = get_expr_type(ctx, left)?;
      helpers::adjust_const_type(ctx, right, &lt)?;
    } else if ctx.e(left)?.is_const() {
      let rt = get_expr_type(ctx, right)?;
      helpers::adjust_const_type(ctx, left, &rt)?;
    }

    // Initialize the operands with the defaults
    let mut left_operand = wrap_operand_string(ctx, id, left, false, indent, true)?;
    let mut right_operand = wrap_operand_string(ctx, id, right, true, indent, true)?;

    // Check for special cased integers on the right and left hand side, and then return if they are found.
    // This only applies to bitwise and as well as bitwise or functions.
    if f.func_type == FunctionType::And || f.func_type == FunctionType::Or {
      // Check if the right is an int constant and adjust accordingly
      if let Some(value) = is_int_const(ctx, right)? {
        right_operand.set_length(0);
        right_operand.append(&adjusted_int_representation(value));
      }

      // Check if the left is an int constant and adjust accordingly
      if let Some(value) = is_int_const(ctx, left)? {
        left_operand.set_length(0);
        left_operand.append(&adjusted_int_representation(value));
      }
    }

    // Return the applied operands and operators.
    let disable = func(ctx, id)?.disable_newline_group_creation;
    if !disable {
      buf.push_newline_group(indent, 1);
    }
    buf.append_buffer(left_operand)?;
    buf.append_possible_newline_str(" ").append(f.func_type.operator()).append(" ");
    buf.append_buffer(right_operand)?;
    if !disable {
      buf.pop_newline_group()?;
    }

    return Ok(buf);
  }

  // try to determine more accurate type for 'char' literals
  if f.func_type >= FunctionType::Eq {
    let left = f.operand(0)?;
    let right = f.operand(1)?;

    if f.func_type <= FunctionType::Le {
      if ctx.e(right)?.is_const() {
        let other = get_expr_type(ctx, left)?;
        helpers::adjust_const_type(ctx, right, &other)?;
      } else if ctx.e(left)?.is_const() {
        let other = get_expr_type(ctx, right)?;
        helpers::adjust_const_type(ctx, left, &other)?;
      }
    }

    let disable = func(ctx, id)?.disable_newline_group_creation;
    if !disable {
      buf.push_newline_group(indent, 1);
    }
    let lo = wrap_operand_string(ctx, id, left, false, indent, true)?;
    buf.append_buffer(lo)?;
    buf.append_possible_newline_str(" ").append(f.func_type.operator()).append(" ");
    let ro = wrap_operand_string(ctx, id, right, true, indent, true)?;
    buf.append_buffer(ro)?;
    if !disable {
      buf.pop_newline_group()?;
    }
    return Ok(buf);
  }

  match f.func_type {
    FunctionType::BitNot | FunctionType::BoolNot | FunctionType::Neg | FunctionType::Mmi | FunctionType::Ppi => {
      let mut t = wrap_operand_string(ctx, id, f.operand(0)?, true, indent, false)?;
      t.prepend(f.func_type.operator());
      buf.append_buffer(t)?;
      return Ok(buf);
    }
    FunctionType::Ipp | FunctionType::Imm => {
      let mut t = wrap_operand_string(ctx, id, f.operand(0)?, true, indent, false)?;
      t.append(f.func_type.operator());
      buf.append_buffer(t)?;
      return Ok(buf);
    }
    FunctionType::Cast => {
      if !f.needs_cast {
        let t = expr_to_java(ctx, f.operand(0)?, indent)?;
        buf.append_buffer(t)?;
        return Ok(buf);
      }
      for (i, op) in f.lst_operands.iter().enumerate().skip(1) {
        if i > 1 {
          buf.append(" & ");
        }
        let t = expr_to_java(ctx, *op, indent)?;
        buf.append_buffer(t)?;
      }
      buf.enclose_with_parens();
      let t = wrap_operand_string(ctx, id, f.operand(0)?, true, indent, false)?;
      buf.append_buffer(t)?;
      return Ok(buf);
    }
    FunctionType::ArrayLength => {
      let arr = f.operand(0)?;

      let t = wrap_operand_string(ctx, id, arr, false, indent, false)?;
      buf.append_buffer(t)?;
      if get_expr_type(ctx, arr)?.array_dim == 0 {
        let obj_arr = VARTYPE_OBJECT.resize_array_dim(1); // type family does not change
        let name = type_names::get_cast_type_name(ctx, &obj_arr, true)?;
        buf.enclose(&format!("(({})", name), ")");
        text_types::add_type_name_token(ctx, &mut buf, &obj_arr, 2)?;
      }
      buf.append(".length");
      return Ok(buf);
    }
    FunctionType::Ternary => {
      buf.push_newline_group(indent, 1);
      let a = wrap_operand_string(ctx, id, f.operand(0)?, true, indent, false)?;
      buf.append_buffer(a)?;
      buf.append_possible_newline_str(" ").append("? ");
      let b = wrap_operand_string(ctx, id, f.operand(1)?, true, indent, false)?;
      buf.append_buffer(b)?;
      buf.append_possible_newline_str(" ").append(": ");
      let c = wrap_operand_string(ctx, id, f.operand(2)?, true, indent, false)?;
      buf.append_buffer(c)?;
      buf.pop_newline_group()?;
      return Ok(buf);
    }
    FunctionType::Instanceof => {
      let a = wrap_operand_string(ctx, id, f.operand(0)?, true, indent, false)?;
      buf.append_buffer(a)?;
      buf.append(" instanceof ");

      if f.lst_operands.len() > 2 {
        // Pattern instanceof creation- only happens when we have more than 2 exprents
        let pat = f.operand(2)?;
        if !pattern::is_pattern(ctx, pat)? {
          return Err(DecompError::class_cast("instanceof operand is not a Pattern"));
        }
        for var in pattern::get_pattern_vars(ctx, pat)? {
          if let Some(v) = ctx.em(var)?.as_var_mut() {
            v.writing_pattern = true;
          }
        }

        let t = wrap_operand_string(ctx, id, pat, true, indent, false)?;
        buf.append_buffer(t)?;
      } else {
        let t = wrap_operand_string(ctx, id, f.operand(1)?, true, indent, false)?;
        buf.append_buffer(t)?;
      }

      return Ok(buf);
    }
    FunctionType::Lcmp | FunctionType::Fcmpl | FunctionType::Fcmpg | FunctionType::Dcmpl | FunctionType::Dcmpg => {
      // shouldn't appear in the final code
      let mut a = wrap_operand_string(ctx, id, f.operand(0)?, true, indent, false)?;
      a.prepend(&format!("{}(", f.func_type.operator()));
      buf.append_buffer(a)?;
      buf.append(", ");
      let b = wrap_operand_string(ctx, id, f.operand(1)?, true, indent, false)?;
      buf.append_buffer(b)?;
      buf.append(")");
      return Ok(buf);
    }
    _ => {}
  }

  if let Some(cast_type) = f.func_type.cast_type() {
    // We can't directly cast some object types, so we need to make sure the unboxing happens.
    // The types seem to be inconsistant but there is no harm in forcing the unboxing when not strictly needed.
    // Type   | Works | Doesn't
    // Integer| LFD   | BCS
    // Long   | FD    | I
    // Float  | D     | IL
    // Double |       | ILF
    let op0 = f.operand(0)?;
    if matches!(ctx.e(op0)?.kind, ExprKind::Invocation(_)) && helpers::is_unboxing_call(ctx, op0)? {
      if let Some(inv) = ctx.em(op0)?.as_invocation_mut() {
        inv.boxing.force_unboxing = true;
      }
    }

    if !f.needs_cast {
      let t = expr_to_java(ctx, op0, indent)?;
      buf.append_buffer(t)?;
      return Ok(buf);
    }

    let name = type_names::get_type_name(ctx, &cast_type, true)?;
    buf.append(&name);
    buf.enclose_with_parens();
    let t = wrap_operand_string(ctx, id, op0, true, indent, false)?;
    buf.append_buffer(t)?;
    return Ok(buf);
  }

  //        return "<unknown function>";
  Err(DecompError::runtime("invalid function"))
}
