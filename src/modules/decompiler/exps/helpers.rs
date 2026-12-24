//! Small expression helpers spread over the Java expression classes.

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::modules::decompiler::exps::constructors as cons;
use crate::structs::consts::{ConstValue, PooledConstant};
use crate::structs::gen::var_type::{CodeType, VarType, VARTYPE_DOUBLE, VARTYPE_FLOAT, VARTYPE_LONG, VARTYPE_NULL};
use crate::util::interpreter_util::make_unique_key;

/// `ConstExprent.hasValueOne()`
pub fn has_value_one(ctx: &Ctx, id: ExprId) -> Result<bool> {
  let c = ctx.e(id)?.as_const().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?;
  Ok(match c.const_type.type_ {
    CodeType::Boolean | CodeType::Char | CodeType::Byte | CodeType::ByteChar | CodeType::Short | CodeType::ShortChar | CodeType::Int => {
      match &c.value {
        ConstValue::Int(i) => *i == 1,
        ConstValue::Long(l) => *l as i32 == 1,
        ConstValue::Float(f) => *f as i32 == 1,
        ConstValue::Double(d) => *d as i32 == 1,
        other => return Err(DecompError::class_cast(format!("{:?} is not a Number", other))),
      }
    }
    CodeType::Long => match &c.value {
      ConstValue::Long(l) => *l == 1,
      other => return Err(DecompError::class_cast(format!("{:?} is not a Long", other))),
    },
    CodeType::Double => match &c.value {
      ConstValue::Double(d) => *d == 1.0,
      other => return Err(DecompError::class_cast(format!("{:?} is not a Double", other))),
    },
    CodeType::Float => match &c.value {
      ConstValue::Float(f) => *f == 1.0,
      other => return Err(DecompError::class_cast(format!("{:?} is not a Float", other))),
    },
    _ => false,
  })
}

/// `ConstExprent.hasBooleanValue()`
pub fn has_boolean_value(ctx: &Ctx, id: ExprId) -> Result<bool> {
  let c = ctx.e(id)?.as_const().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?;
  Ok(match c.const_type.type_ {
    CodeType::Boolean | CodeType::Char | CodeType::Byte | CodeType::ByteChar | CodeType::Short | CodeType::ShortChar | CodeType::Int => {
      let value = c.int_value()?;
      value == 0 || (decompiler_context::get_option(prefs::BOOLEAN_TRUE_ONE) && value == 1)
    }
    _ => false,
  })
}

/// `NewExprent.getLambdaMethodKey()`
pub fn lambda_method_key(ctx: &Ctx, id: ExprId) -> Result<String> {
  let n = ctx.e(id)?.as_new().ok_or_else(|| DecompError::class_cast("not a NewExprent"))?;
  if let (Some(node), Some(ctor)) = (ctx.class_node(n.new_type.val()), n.constructor) {
    let inv = ctx.e(ctor)?.as_invocation().ok_or_else(|| DecompError::class_cast("constructor is not an invocation"))?;
    let descriptor = match inv.bootstrap_arguments.as_ref().and_then(|a| a.first()) {
      Some(Some(PooledConstant::Primitive(p))) => p.get_string().to_string(),
      _ => return Err(DecompError::class_cast("bootstrap argument is not a PrimitiveConstant")),
    };
    let info = ctx.node(node)?.lambda()?;
    return Ok(make_unique_key(&info.method_name, &descriptor));
  }
  Ok(String::new())
}

/// `NewExprent.getLambdaContentMethodKey()`
pub fn lambda_content_method_key(ctx: &Ctx, id: ExprId) -> Result<String> {
  let n = ctx.e(id)?.as_new().ok_or_else(|| DecompError::class_cast("not a NewExprent"))?;
  if let (Some(node), Some(_)) = (ctx.class_node(n.new_type.val()), n.constructor) {
    let info = ctx.node(node)?.lambda()?;
    return Ok(make_unique_key(&info.content_method_name, &info.content_method_descriptor));
  }
  Ok(String::new())
}

/// `ExprProcessor.getDefaultArrayValue(arrType)`
pub fn default_array_value(ctx: &mut Ctx, arr_type: &VarType) -> Result<ExprId> {
  if arr_type.type_ == CodeType::Object || arr_type.array_dim > 0 {
    cons::new_const(ctx, VARTYPE_NULL, ConstValue::None, None)
  } else if arr_type.type_ == CodeType::Float {
    cons::new_const(ctx, VARTYPE_FLOAT, ConstValue::Float(0.0), None)
  } else if arr_type.type_ == CodeType::Long {
    cons::new_const(ctx, VARTYPE_LONG, ConstValue::Long(0), None)
  } else if arr_type.type_ == CodeType::Double {
    cons::new_const(ctx, VARTYPE_DOUBLE, ConstValue::Double(0.0), None)
  } else {
    // integer types
    cons::new_const_int(ctx, 0, true, None)
  }
}

/// `InvocationExprent.UNBOXING_METHODS`
fn unboxing_class(name: &str) -> Option<&'static str> {
  Some(match name {
    "booleanValue" => "java/lang/Boolean",
    "byteValue" => "java/lang/Byte",
    "shortValue" => "java/lang/Short",
    "intValue" => "java/lang/Integer",
    "longValue" => "java/lang/Long",
    "floatValue" => "java/lang/Float",
    "doubleValue" => "java/lang/Double",
    "charValue" => "java/lang/Character",
    _ => return None,
  })
}

/// `InvocationExprent.isUnboxingCall()`
pub fn is_unboxing_call(ctx: &Ctx, id: ExprId) -> Result<bool> {
  match ctx.e(id)?.as_invocation() {
    Some(inv) => Ok(!inv.is_static && inv.lst_parameters.is_empty() && unboxing_class(&inv.name) == Some(inv.classname.as_str())),
    None => Ok(false),
  }
}

/// `InvocationExprent.getClassNameForPrimitiveType(type)`
fn class_name_for_primitive_type(t: CodeType) -> Option<&'static str> {
  Some(match t {
    CodeType::Boolean => "java/lang/Boolean",
    CodeType::Byte | CodeType::ByteChar => "java/lang/Byte",
    CodeType::Char => "java/lang/Character",
    CodeType::Short | CodeType::ShortChar => "java/lang/Short",
    CodeType::Int => "java/lang/Integer",
    CodeType::Long => "java/lang/Long",
    CodeType::Float => "java/lang/Float",
    CodeType::Double => "java/lang/Double",
    _ => return None,
  })
}

/// `InvocationExprent.isBoxingCall()`
pub fn is_boxing_call(ctx: &Ctx, id: ExprId) -> Result<bool> {
  let inv = match ctx.e(id)?.as_invocation() {
    Some(i) => i,
    None => return Ok(false),
  };
  if inv.is_static && inv.name == "valueOf" && inv.lst_parameters.len() == 1 {
    let p0 = inv.param(0)?;
    let pt = crate::modules::decompiler::exps::expr_type::get_expr_type(ctx, p0)?;
    let param_type = pt.type_;

    // special handling for ambiguous types
    if ctx.e(p0)?.is_const() {
      // 'Integer.valueOf(1)' has '1' type detected as TYPE_BYTECHAR, so we check the type family instead
      if pt.type_family == crate::structs::gen::var_type::TypeFamily::Integer && inv.classname == "java/lang/Integer" {
        return Ok(true);
      }
      if (param_type == CodeType::ByteChar || param_type == CodeType::ShortChar)
        && (inv.classname == "java/lang/Character" || inv.classname == "java/lang/Short")
      {
        return Ok(true);
      }
    }

    return Ok(class_name_for_primitive_type(param_type) == Some(inv.classname.as_str()));
  }
  Ok(false)
}

/// `exprent.getBytecodeRange(target.bytecode)`: merges the bytecode range of `source`
/// into the bytecode set of `target` (no-op when the target has no set).
pub fn merge_bytecode_range_into(ctx: &mut Ctx, source: ExprId, target: ExprId) -> Result<()> {
  if ctx.e(target)?.bytecode.is_none() {
    return Ok(());
  }
  let mut values = ctx.e(target)?.bytecode.clone().unwrap_or_default();
  crate::modules::decompiler::exps::ops::get_bytecode_range(ctx, source, &mut values)?;
  ctx.em(target)?.bytecode = Some(values);
  Ok(())
}

/// `ConstExprent.CHAR_ESCAPES`
pub fn char_escape(c: i32) -> Option<&'static str> {
  Some(match c {
    0x8 => r"\b",  // U+0008: backspace BS
    0x9 => r"\t",  // U+0009: horizontal tab HT
    0xA => r"\n",  // U+000A: linefeed LF
    0xC => r"\f",  // U+000C: form feed FF
    0xD => r"\r",  // U+000D: carriage return CR
    0x27 => r"\'", // U+0027: single quote
    0x5C => r"\\", // U+005C: backslash
    _ => return None,
  })
}

/// `ConstExprent.adjustConstType(expectedType)`
pub fn adjust_const_type(ctx: &mut Ctx, id: ExprId, expected_type: &VarType) -> Result<()> {
  use crate::structs::gen::var_type::{TypeFamily, VARTYPE_BYTECHAR, VARTYPE_CHAR, VARTYPE_CHARACTER, VARTYPE_INT, VARTYPE_INTEGER, VARTYPE_SHORTCHAR};
  let c = ctx.e(id)?.as_const().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?;
  let const_type = c.const_type.clone();
  // BYTECHAR and SHORTCHAR => CHAR in the CHAR context
  if (*expected_type == VARTYPE_CHAR || *expected_type == VARTYPE_CHARACTER) && (const_type == VARTYPE_BYTECHAR || const_type == VARTYPE_SHORTCHAR) {
    let int_value = c.int_value()?;
    if (32..127).contains(&int_value) || char_escape(int_value).is_some() {
      if let Some(cm) = ctx.em(id)?.as_const_mut() {
        cm.const_type = VARTYPE_CHAR;
      }
    }
  }
  // BYTE, BYTECHAR, SHORTCHAR, SHORT, CHAR => INT in the INT context
  else if (*expected_type == VARTYPE_INT || *expected_type == VARTYPE_INTEGER) && const_type.type_family == TypeFamily::Integer {
    if let Some(cm) = ctx.em(id)?.as_const_mut() {
      cm.const_type = VARTYPE_INT;
    }
  }
  Ok(())
}
