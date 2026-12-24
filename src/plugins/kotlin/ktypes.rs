//! Port of `KTypes`: mapping between Kotlin and JVM types and Kotlin type names.

use foldhash::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::modules::decompiler::type_names::{self, UNDEFINED_TYPE_STRING};
use crate::structs::gen::var_type::VarType;

const MAX_KOTLIN_FUNCTION_ARITY: i64 = 22;

/// `KTypes.UNIT`
pub const UNIT: &str = "kotlin/Unit";

static GENERICS_PATTERN: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^(.+)<(.+)>$").ok());

fn java_class_translation(name: &str) -> Option<&'static str> {
  match name {
    "java/lang/Integer" => Some("Int"),
    "java/lang/Object" => Some("Any"),
    _ => None,
  }
}

fn java_generic_translation(name: &str) -> Option<&'static str> {
  match name {
    "java/util/Map" => Some("MutableMap"),
    "java/util/HashMap" => Some("HashMap"),
    "java/util/List" => Some("MutableList"),
    "java/util/ArrayList" => Some("ArrayList"),
    "java/util/Set" => Some("MutableSet"),
    "java/util/HashSet" => Some("HashSet"),
    "java/util/Collection" => Some("MutableCollection"),
    "java/util/Iterator" => Some("MutableIterator"),
    "java/util/Map$Entry" => Some("MutableMap.MutableEntry"),
    "java/lang/Iterable" => Some("MutableIterable"),
    _ => None,
  }
}

/// `KTypes.KOTLIN_TO_JAVA_LANG`
pub static KOTLIN_TO_JAVA_LANG: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
  HashMap::from_iter([
    ("kotlin/Any", "java/lang/Object"),
    ("kotlin/Boolean", "java/lang/Boolean"),
    ("kotlin/Byte", "java/lang/Byte"),
    ("kotlin/Char", "java/lang/Character"),
    ("kotlin/CharSequence", "java/lang/CharSequence"),
    ("kotlin/Comparable", "java/lang/Comparable"),
    ("kotlin/Double", "java/lang/Double"),
    ("kotlin/Enum", "java/lang/Enum"),
    ("kotlin/Float", "java/lang/Float"),
    ("kotlin/Int", "java/lang/Integer"),
    ("kotlin/Long", "java/lang/Long"),
    ("kotlin/Nothing", "java/lang/Void"),
    ("kotlin/Number", "java/lang/Number"),
    ("kotlin/Short", "java/lang/Short"),
    ("kotlin/String", "java/lang/String"),
    ("kotlin/Throwable", "java/lang/Throwable"),
    ("kotlin/collections/MutableIterable", "java/lang/Iterable"),
    ("kotlin/collections/Iterable", "java/lang/Iterable"),
  ])
});

/// `KTypes.KOTLIN_TO_JAVA_UTIL`
pub static KOTLIN_TO_JAVA_UTIL: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
  HashMap::from_iter([
    ("kotlin/collections/MutableCollection", "java/util/Collection"),
    ("kotlin/collections/MutableMap", "java/util/Map"),
    ("kotlin/collections/MutableList", "java/util/List"),
    ("kotlin/collections/MutableSet", "java/util/Set"),
    ("kotlin/collections/MutableIterator", "java/util/Iterator"),
    ("kotlin/collections/MutableListIterator", "java/util/ListIterator"),
    ("kotlin/collections/MutableMap$MutableEntry", "java/util/Map$Entry"),
    ("kotlin/collections/Collection", "java/util/Collection"),
    ("kotlin/collections/Map", "java/util/Map"),
    ("kotlin/collections/List", "java/util/List"),
    ("kotlin/collections/ListIterator", "java/util/ListIterator"),
    ("kotlin/collections/Set", "java/util/Set"),
    ("kotlin/collections/Iterator", "java/util/Iterator"),
    ("kotlin/collections/Map$Entry", "java/util/Map$Entry"),
  ])
});

fn kotlin_primitive_type(name: &str) -> Option<&'static str> {
  match name {
    "kotlin/Int" => Some("I"),
    "kotlin/Long" => Some("J"),
    "kotlin/Short" => Some("S"),
    "kotlin/Byte" => Some("B"),
    "kotlin/Boolean" => Some("Z"),
    "kotlin/Char" => Some("C"),
    "kotlin/Float" => Some("F"),
    "kotlin/Double" => Some("D"),
    "kotlin/Unit" => Some("V"),
    _ => None,
  }
}

/// `String.split(regex)` for a single literal character: trailing empty strings are removed.
pub fn java_split(s: &str, separator: char) -> Vec<&str> {
  if !s.contains(separator) {
    return vec![s];
  }
  let mut parts: Vec<&str> = s.split(separator).collect();
  while parts.last().is_some_and(|p| p.is_empty()) {
    parts.pop();
  }
  parts
}

/// `getJavaSignature(kotlinType, isNullable)`
pub fn get_java_signature(kotlin_type: &str, is_nullable: bool) -> Result<String> {
  let mut kotlin_type = kotlin_type.to_string();
  if kotlin_type.starts_with('L') && kotlin_type.ends_with(';') {
    kotlin_type = kotlin_type.get(1..kotlin_type.len().saturating_sub(1)).unwrap_or("").to_string();
  }

  // Kotlin uses . instead of $ when referring to inner classes in metadata but keeps $ in the bytecode
  if kotlin_type.contains('.') {
    kotlin_type = kotlin_type.replace('.', "$");
  }

  if kotlin_type.starts_with("kotlin/") {
    if let (Some(p), false) = (kotlin_primitive_type(&kotlin_type), is_nullable) {
      return Ok(p.to_string());
    } else if kotlin_type.ends_with("$Companion") && kotlin_primitive_type(&kotlin_type.replace("$Companion", "")).is_some() {
      // kotlinType.split("/")[1].split("\\$")[0]
      let after_slash = java_split(&kotlin_type, '/').get(1).copied().ok_or_else(|| DecompError::index("Index 1 out of bounds for length 1"))?;
      let base = java_split(after_slash, '$').first().copied().unwrap_or("");
      return Ok(format!("Lkotlin/jvm/internal/{}CompanionObject;", base));
    } else if kotlin_type.ends_with("Array") {
      if let Some(p) = kotlin_primitive_type(&kotlin_type.replace("Array", "")) {
        return Ok(format!("[{}", p));
      }
    }
    if let Some(j) = KOTLIN_TO_JAVA_LANG.get(kotlin_type.as_str()) {
      return Ok(format!("L{};", j));
    } else if let Some(j) = KOTLIN_TO_JAVA_UTIL.get(kotlin_type.as_str()) {
      return Ok(format!("L{};", j));
    } else if let Some(arity) = kotlin_type.strip_prefix("kotlin/Function") {
      // Integer.parseInt: Not a function type with arity if it fails
      if let Some(n) = parse_java_int(arity) {
        if n > MAX_KOTLIN_FUNCTION_ARITY {
          return Ok("Lkotlin/jvm/functions/FunctionN;".to_string());
        }
        return Ok(format!("Lkotlin/jvm/functions{};", kotlin_type.get("kotlin".len()..).unwrap_or("")));
      }
    }
  }
  Ok(format!("L{};", kotlin_type))
}

/// `Integer.parseInt(s)`, `None` for a `NumberFormatException`.
pub fn parse_java_int(s: &str) -> Option<i64> {
  let digits = s.strip_prefix(['-', '+']).unwrap_or(s);
  if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
    return None;
  }
  s.parse::<i32>().ok().map(i64::from)
}

/// `getKotlinType(type)`
pub fn get_kotlin_type(ctx: &mut Ctx, t: Option<&VarType>) -> Result<String> {
  get_kotlin_type_outer(ctx, t, true)
}

fn value_of(t: &VarType) -> Result<&str> {
  t.value.as_ref().map(|v| v.as_str()).ok_or_else(|| DecompError::null("type without value"))
}

/// `getKotlinType(type, includeOuterClasses)`
pub fn get_kotlin_type_outer(ctx: &mut Ctx, t: Option<&VarType>, include_outer_classes: bool) -> Result<String> {
  let t = match t {
    Some(t) => t,
    //TODO: prevent passing null
    None => return Ok("*".to_string()),
  };

  let value = value_of(t)?.to_string();
  let type_str = if is_function_type(t)? {
    function_type_to_kotlin(ctx, t)?
  } else if let Some(tr) = java_class_translation(&value) {
    tr.to_string()
  } else if let (Some(generic_name), true) = (java_generic_translation(&value), t.is_generic()) {
    let arguments: Vec<Option<VarType>> = t.arguments().to_vec();
    if arguments.is_empty() {
      generic_name.to_string()
    } else {
      let mut builder = String::from(generic_name);
      builder.push('<');
      for (i, a) in arguments.iter().enumerate() {
        if i != 0 {
          builder.push_str(", ");
        }
        builder.push_str(&get_kotlin_type(ctx, a.as_ref())?);
      }
      builder.push('>');
      builder
    }
  } else {
    let mut s = type_names::get_cast_type_name(ctx, t, true)?;
    if s == UNDEFINED_TYPE_STRING {
      s = "Any".to_string();
    }
    // When going this path, arrays already get captured so no need to fall through to the array handling
    if !include_outer_classes {
      s = match s.rfind('.') {
        Some(i) => s.get(i + 1..).unwrap_or("").to_string(),
        None => s,
      };
    }

    return Ok(map_java_type_to_kotlin(&s));
  };
  let dim = t.array_dim.max(0) as usize;
  Ok(format!("{}{}{}", "Array<".repeat(dim), type_str, ">".repeat(dim)))
}

/// `String.trim()`
fn java_trim(s: &str) -> &str {
  s.trim_matches(|c: char| (c as u32) <= 0x20)
}

/// `mapJavaTypeToKotlin(type)`
pub fn map_java_type_to_kotlin(t: &str) -> String {
  if t.starts_with('?') {
    if t == "?" {
      return "*".to_string();
    } else if let Some(rest) = t.strip_prefix("? extends ") {
      return format!("out {}", rest);
    } else if let Some(rest) = t.strip_prefix("? super ") {
      return format!("in {}", rest);
    }
  }

  if let Some(base_type) = t.strip_suffix("[]") {
    return match base_type {
      "boolean" | "byte" | "char" | "short" | "int" | "long" | "float" | "double" => format!("{}Array", map_java_type_to_kotlin(base_type)),
      _ => format!("Array<{}>", map_java_type_to_kotlin(base_type)),
    };
  }

  match t {
    "boolean" => "Boolean".to_string(),
    "byte" => "Byte".to_string(),
    "char" => "Char".to_string(),
    "short" => "Short".to_string(),
    "int" => "Int".to_string(),
    "long" => "Long".to_string(),
    "float" => "Float".to_string(),
    "double" => "Double".to_string(),
    "void" => "Unit".to_string(),
    _ => {
      let mut sb = String::new();
      let mut append_dot = false;
      for part in java_split(t, '.') {
        if append_dot {
          sb.push('.');
        }
        append_dot = true;

        match GENERICS_PATTERN.as_ref().and_then(|p| p.captures(part)) {
          Some(m) => {
            let g1 = m.get(1).map(|g| g.as_str()).unwrap_or("");
            let g2 = m.get(2).map(|g| g.as_str()).unwrap_or("");
            sb.push_str(&map_java_type_to_kotlin(g1));
            sb.push('<');
            let mut append_comma = false;
            for generic in java_split(g2, ',') {
              if append_comma {
                sb.push_str(", ");
              }
              sb.push_str(&map_java_type_to_kotlin(java_trim(generic)));
              append_comma = true;
            }
            sb.push('>');
          }
          None => sb.push_str(part),
        }
      }
      sb
    }
  }
}

/// `isFunctionType(type)`
pub fn is_function_type(t: &VarType) -> Result<bool> {
  Ok(value_of(t)?.starts_with("kotlin/jvm/functions/Function"))
}

/// `functionTypeToKotlin(type)`
fn function_type_to_kotlin(ctx: &mut Ctx, t: &VarType) -> Result<String> {
  if !is_function_type(t)? {
    return Err(DecompError::illegal_argument(format!("Not a function type: {}", t)));
  }

  let value = value_of(t)?.to_string();
  let param_count = value.get("kotlin/jvm/functions/Function".len()..).unwrap_or("").to_string();
  // `type instanceof GenericType`
  if param_count == "N" || !t.is_generic_instance() {
    // TODO: support FunctionN properly
    let type_str = type_names::get_cast_type_name(ctx, t, true)?;
    if type_str == UNDEFINED_TYPE_STRING {
      return Ok("Any".to_string());
    }
    return Ok(map_java_type_to_kotlin(&type_str));
  }

  let params: Vec<Option<VarType>> = t.arguments().to_vec();

  let param_count_int = parse_java_int(&param_count).ok_or_else(|| DecompError::number_format(format!("For input string: \"{}\"", param_count)))?;
  let param = |i: i64| -> Result<Option<VarType>> {
    usize::try_from(i)
      .ok()
      .and_then(|i| params.get(i))
      .cloned()
      .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i, params.len())))
  };
  let mut sb = String::from("(");
  for i in 0..param_count_int.max(0) {
    if i > 0 {
      sb.push_str(", ");
    }

    let p = param(i)?;
    let mut param_str = get_kotlin_type(ctx, p.as_ref())?;
    let p = p.ok_or_else(|| DecompError::null("function type argument"))?;
    if is_function_type(&p)? {
      param_str = format!("({})", param_str);
    }
    sb.push_str(&param_str);
    // TODO: check for nullability in types
    sb.push('?');
  }

  sb.push_str(") -> ");
  let return_type = param(param_count_int)?;
  let mut return_str = get_kotlin_type(ctx, return_type.as_ref())?;
  let return_type = return_type.ok_or_else(|| DecompError::null("function type return type"))?;
  if is_function_type(&return_type)? {
    return_str = format!("({})", return_str);
  }
  sb.push_str(&return_str);

  Ok(sb)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn java_signatures() {
    assert_eq!(get_java_signature("kotlin/Int", false).ok().as_deref(), Some("I"));
    assert_eq!(get_java_signature("kotlin/Int", true).ok().as_deref(), Some("Ljava/lang/Integer;"));
    assert_eq!(get_java_signature("kotlin/IntArray", false).ok().as_deref(), Some("[I"));
    assert_eq!(get_java_signature("kotlin/Int.Companion", false).ok().as_deref(), Some("Lkotlin/jvm/internal/IntCompanionObject;"));
    assert_eq!(get_java_signature("kotlin/Function2", false).ok().as_deref(), Some("Lkotlin/jvm/functions/Function2;"));
    assert_eq!(get_java_signature("kotlin/Function23", false).ok().as_deref(), Some("Lkotlin/jvm/functions/FunctionN;"));
    assert_eq!(get_java_signature("kotlin/collections/Map.Entry", false).ok().as_deref(), Some("Ljava/util/Map$Entry;"));
    assert_eq!(get_java_signature("a/B.C", false).ok().as_deref(), Some("La/B$C;"));
  }

  #[test]
  fn java_types_map_to_kotlin() {
    assert_eq!(map_java_type_to_kotlin("int[]"), "IntArray");
    assert_eq!(map_java_type_to_kotlin("String[]"), "Array<String>");
    assert_eq!(map_java_type_to_kotlin("? extends Foo"), "out Foo");
    assert_eq!(map_java_type_to_kotlin("List<int[]>"), "List<IntArray>");
    assert_eq!(map_java_type_to_kotlin("Map.Entry<K, V>"), "Map.Entry<K, V>");
  }

  #[test]
  fn split_drops_trailing_empty_parts() {
    assert_eq!(java_split("a.b.", '.'), vec!["a", "b"]);
    assert_eq!(java_split("..", '.'), Vec::<&str>::new());
    assert_eq!(java_split("", '.'), vec![""]);
  }
}
