//! Port of `ExprUtil` and small helpers shared by the expression output code.

use crate::code::code_constants::{ACC_PRIVATE, ACC_PROTECTED, ACC_PUBLIC, ACC_STATIC, INIT_NAME};
use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::decompiler_context::{self, instance_of};
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::NodeId;
use crate::modules::decompiler::type_names;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::struct_class::{StructClass, StructMethod};
use crate::util::java_chars;
use crate::util::text_buffer::TextBuffer;
use crate::util::java_chars::JavaUnits;

/// `ExprUtil.PRIMITIVE_TYPES`: primitive name of a box class.
pub fn primitive_type_of_box(classname: &str) -> Option<&'static str> {
  Some(match classname {
    "java/lang/Boolean" => "boolean",
    "java/lang/Byte" => "byte",
    "java/lang/Character" => "char",
    "java/lang/Short" => "short",
    "java/lang/Integer" => "int",
    "java/lang/Long" => "long",
    "java/lang/Float" => "float",
    "java/lang/Double" => "double",
    "java/lang/Void" => "void",
    _ => return None,
  })
}

/// `ExprUtil.getSyntheticParametersMask(className, descriptor, parameters)`
pub fn get_synthetic_parameters_mask_by_name(ctx: &Ctx, class_name: &str, descriptor: &str, parameters: usize) -> Result<Option<Vec<Option<VarVersionPair>>>> {
  match ctx.class_node(class_name) {
    Some(node) => get_synthetic_parameters_mask(ctx, node, descriptor, parameters),
    None => Ok(None),
  }
}

/// `ExprUtil.getSyntheticParametersMask(node, descriptor, parameters)`
pub fn get_synthetic_parameters_mask(ctx: &Ctx, node: NodeId, descriptor: &str, parameters: usize) -> Result<Option<Vec<Option<VarVersionPair>>>> {
  let n = ctx.node(node)?;
  match ctx.node_wrapper(node)? {
    Some(w) => match ctx.wrapper(w)?.get_method_wrapper(INIT_NAME, descriptor) {
      None => {
        if decompiler_context::get_option(prefs::IGNORE_INVALID_BYTECODE) {
          return Ok(None);
        }
        Err(DecompError::runtime(format!("Constructor {}.{}{} not found", n.class_struct.qualified_name, INIT_NAME, descriptor)))
      }
      Some(m) => Ok(ctx.method(m)?.synth_parameters.clone()),
    },
    None => {
      if parameters > 0 && n.type_ == NodeType::Member && !is_static(&n.class_struct) {
        let mut mask = vec![None; parameters];
        if let Some(first) = mask.first_mut() {
          *first = Some(VarVersionPair::new(-1, 0));
        }
        Ok(Some(mask))
      } else {
        Ok(None)
      }
    }
  }
}

fn is_static(st: &StructClass) -> bool {
  if st.has_modifier(ACC_STATIC) {
    return true;
  }
  if let Some(entries) = st.attributes.inner_classes() {
    for entry in entries {
      if entry.inner_name == st.qualified_name {
        return (entry.access_flags & ACC_STATIC) == ACC_STATIC;
      }
    }
  }
  false
}

/// `CodeConstants.isSignaturePolymorphic(classname, name, checkReturn)`
fn is_signature_polymorphic(classname: &str, name: &str, check_return: bool) -> bool {
  if classname == "java/lang/invoke/MethodHandle" {
    return name == "invokeExact" || name == "invoke";
  }
  if classname == "java/lang/invoke/VarHandle" {
    const BASE: [&str; 6] = ["compareAndExchange", "getAndSet", "getAndAdd", "getAndBitwiseOr", "getAndBitwiseAnd", "getAndBitwiseXor"];
    let base_match = BASE.iter().any(|b| name == *b || name == format!("{}Acquire", b) || name == format!("{}Release", b));
    let ret = matches!(name, "get" | "getVolatile" | "getOpaque" | "getAcquire") || base_match;
    if check_return {
      return ret;
    }
    return ret
      || matches!(
        name,
        "set" | "setVolatile" | "setOpaque" | "setRelease" | "compareAndSet" | "weakCompareAndSetPlain" | "weakCompareAndSet" | "weakCompareAndSetAcquire" | "weakCompareAndSetRelease"
      );
  }
  false
}

/// `CodeConstants.isReturnPolymorphic(classname, name)`
pub fn is_return_polymorphic(classname: &str, name: &str) -> bool {
  is_signature_polymorphic(classname, name, true)
}

/// `CodeConstants.areParametersPolymorphic(classname, name)`
pub fn are_parameters_polymorphic(classname: &str, name: &str) -> bool {
  is_signature_polymorphic(classname, name, false)
}

/// `ClassWriter.toValidJavaIdentifier(name)`
pub fn to_valid_java_identifier(name: &str) -> String {
  if name.is_empty() {
    return name.to_string();
  }
  let mut changed = false;
  let mut res: Vec<u16> = Vec::with_capacity(name.len());
  for (i, c) in name.java_units().enumerate() {
    let ok = if i == 0 { java_chars::is_java_identifier_start(c) } else { java_chars::is_java_identifier_part(c) };
    if ok {
      res.push(c);
    } else {
      changed = true;
      res.push(u16::from(b'_'));
    }
  }
  if !changed {
    return name.to_string();
  }
  crate::util::java_chars::string_from_units(&res)
}

/// `TextUtil.writeQualifiedSuper(buf, qualifier)`
pub fn write_qualified_super(ctx: &mut Ctx, buf: &mut TextBuffer, qualifier: &str) -> Result<()> {
  let node = ctx.cur.node.ok_or_else(|| DecompError::null("no current class node"))?;
  if qualifier != ctx.node(node)?.class_struct.qualified_name {
    let short = ctx.get_short_name(&type_names::build_java_class_name(qualifier))?;
    buf.append_all_classes(&short, qualifier).append_char('.');
  }
  buf.append("super");
  Ok(())
}

fn is_in_same_package(class1: &str, class2: &str) -> bool {
  let pos1 = class1.rfind('/');
  let pos2 = class2.rfind('/');
  if pos1 != pos2 {
    return false;
  }
  match pos1 {
    None => true,
    Some(p) => class1.get(..p) == class2.get(..p),
  }
}

/// `InvocationExprent.canAccess(currCls, mt)`
pub fn can_access(curr_cls: &StructClass, mt: &StructMethod) -> bool {
  if mt.has_modifier(ACC_PUBLIC) {
    true
  } else if mt.has_modifier(ACC_PRIVATE) {
    mt.class_qualified_name == curr_cls.qualified_name
  } else if mt.has_modifier(ACC_PROTECTED) {
    let same_package = is_in_same_package(&curr_cls.qualified_name, &mt.class_qualified_name);
    same_package || instance_of(&curr_cls.qualified_name, &mt.class_qualified_name)
  } else {
    is_in_same_package(&curr_cls.qualified_name, &mt.class_qualified_name)
  }
}
