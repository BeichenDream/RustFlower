//! Rendering of type names (`ExprProcessor.getTypeName` / `getCastTypeName`,
//! `GenericType.getCastName`, `GenericMain.getGenericCastTypeName`).

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::ir::ctx::Ctx;
use crate::structs::gen::generics::primitive_type_name;
use crate::structs::gen::var_type::{CodeType, VarType, WILDCARD_EXTENDS, WILDCARD_SUPER};

pub const UNDEFINED_TYPE_STRING: &str = "<undefinedtype>";
pub const UNREPRESENTABLE_TYPE_STRING: &str = crate::fernflower::collectors::import_collector::UNREPRESENTABLE_TYPE_STRING;
pub const UNKNOWN_TYPE_STRING: &str = "<unknown>";
pub const NULL_TYPE_STRING: &str = "<null>";

/// `ExprProcessor.isInvalidTypeName(name)`
pub fn is_invalid_type_name(name: &str) -> bool {
  name == UNDEFINED_TYPE_STRING || name == NULL_TYPE_STRING || name == UNKNOWN_TYPE_STRING
}

/// `ExprProcessor.buildJavaClassName(name)`
pub fn build_java_class_name(name: &str) -> String {
  let mut res = name.replace('/', ".");
  if res.contains('$') {
    // attempt to invoke foreign member classes correctly
    let own = decompiler_context::struct_context().and_then(|c| c.get_class(name)).map(|c| c.is_own()).unwrap_or(false);
    if !own {
      res = res.replace('$', ".");
    }
  }
  res
}

/// `ExprProcessor.getTypeName(type, getShort)`
pub fn get_type_name(ctx: &mut Ctx, t: &VarType, get_short: bool) -> Result<String> {
  let tp = t.type_;
  if tp <= CodeType::Boolean {
    return Ok(primitive_type_name(tp).unwrap_or("").to_string());
  }
  match tp {
    CodeType::Unknown => Ok(UNKNOWN_TYPE_STRING.to_string()), // INFO: should not occur
    CodeType::Null => Ok(NULL_TYPE_STRING.to_string()),       // INFO: should not occur
    CodeType::Void => Ok("void".to_string()),
    CodeType::GenVar if t.is_generic() => Ok(t.val().to_string()),
    CodeType::Object => {
      if t.is_generic() {
        return get_cast_name(ctx, t);
      }
      let mut ret = Some(build_java_class_name(t.val()));
      if get_short {
        if let Some(r) = &ret {
          ret = ctx.get_short_name_opt(r, true)?;
        }
      }
      Ok(ret.unwrap_or_else(|| UNDEFINED_TYPE_STRING.to_string()))
    }
    // Unrepresentable: only for debugging
    CodeType::ByteChar => Ok("<bytechar>".to_string()),
    CodeType::ShortChar => Ok("<shortchar>".to_string()),
    _ => Err(DecompError::runtime(format!("invalid type: {:?}", tp))),
  }
}

/// `ExprProcessor.getCastTypeName(type, getShort)`
pub fn get_cast_type_name(ctx: &mut Ctx, t: &VarType, get_short: bool) -> Result<String> {
  let mut s = get_type_name(ctx, t, get_short)?;
  for _ in 0..t.array_dim.max(0) {
    s.push_str("[]");
  }
  Ok(s)
}

/// `GenericType.getCastName()`
pub fn get_cast_name(ctx: &mut Ctx, t: &VarType) -> Result<String> {
  let cls_name = match t.parent() {
    None => ctx.get_short_name(&t.val().replace('/', "."))?,
    Some(parent) => {
      let parent = parent.clone();
      if parent.is_generic() {
        let pname = get_cast_name(ctx, &parent)?;
        let rest = t.val().get(parent.val().len() + 1..).unwrap_or("");
        format!("{}.{}", pname, rest)
      } else {
        let pname = ctx.get_short_name(&parent.val().replace('/', "."))?;
        let v = t.val();
        let rest = match v.rfind('.') {
          Some(p) => v.get(p + 1..).unwrap_or(""),
          None => v,
        };
        format!("{}.{}", pname, rest)
      }
    }
  };
  Ok(cls_name + &get_type_arguments(ctx, t)?)
}

/// `VarType.toString()`, dispatching to `GenericType.toString()` for generic type instances
/// (which prints the wildcard and the type arguments, resolving class names through the import collector).
pub fn java_to_string(ctx: &mut Ctx, t: &VarType) -> Result<String> {
  if !t.is_generic_instance() {
    return Ok(t.base_string());
  }
  let mut buf = String::new();
  match t.wildcard() {
    WILDCARD_EXTENDS => buf.push_str("? extends "),
    WILDCARD_SUPER => buf.push_str("? super "),
    _ => {}
  }
  buf.push_str(&t.base_string());
  buf.push_str(&get_type_arguments(ctx, t)?);
  Ok(buf)
}

fn get_type_arguments(ctx: &mut Ctx, t: &VarType) -> Result<String> {
  let args: Vec<Option<VarType>> = t.arguments().to_vec();
  let mut buffer = String::new();
  if !args.is_empty() {
    buffer.push('<');
    for (i, par) in args.iter().enumerate() {
      if i > 0 {
        buffer.push_str(", ");
      }
      match par {
        None => buffer.push('?'), // Wildcard unbound
        Some(par) if par.is_generic() => {
          match par.wildcard() {
            WILDCARD_EXTENDS => buffer.push_str("? extends "),
            WILDCARD_SUPER => buffer.push_str("? super "),
            _ => {}
          }
          buffer.push_str(&get_generic_cast_type_name(ctx, par)?);
        }
        Some(par) => buffer.push_str(&get_cast_type_name(ctx, par, true)?),
      }
    }
    buffer.push('>');
  }
  Ok(buffer)
}

/// `GenericMain.getGenericCastTypeName(type)`
pub fn get_generic_cast_type_name(ctx: &mut Ctx, t: &VarType) -> Result<String> {
  let mut s = generic_type_name(ctx, t)?;
  for _ in 0..t.array_dim.max(0) {
    s.push_str("[]");
  }
  Ok(s)
}

fn generic_type_name(ctx: &mut Ctx, t: &VarType) -> Result<String> {
  let tp = t.type_;
  if tp <= CodeType::Boolean {
    return Ok(primitive_type_name(tp).unwrap_or("").to_string());
  }
  match tp {
    CodeType::Void => Ok("void".to_string()),
    CodeType::GenVar => Ok(t.val().to_string()),
    CodeType::Object => get_cast_name(ctx, t),
    _ => Err(DecompError::runtime(format!("Invalid type: {}", t))),
  }
}
