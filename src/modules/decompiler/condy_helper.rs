//! Port of `CondyHelper`: handles the `java.lang.invoke.ConstantBootstraps` bootstraps.

use crate::code::code_constants::OPC_LDC;
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::{InvFuncType, InvocationExprent, InvocationType};
use crate::modules::decompiler::type_names;
use crate::structs::consts::{ConstValue, LinkConstant, PooledConstant};
use crate::structs::gen::descriptor::{FieldDescriptor, MethodDescriptor};
use crate::structs::gen::var_type::{VarType, VARTYPE_CLASS, VARTYPE_NULL, VARTYPE_OBJECT, VARTYPE_STRING};
use crate::util::list_stack::ListStack;

// TODO: handle other bootstraps (invoke, explicitCast)
const CONSTANT_BOOTSTRAPS_CLASS: &str = "java/lang/invoke/ConstantBootstraps";

fn const_value_string(v: &ConstValue) -> String {
  match v {
    ConstValue::None => "null".to_string(),
    ConstValue::Int(i) => i.to_string(),
    ConstValue::Float(f) => crate::util::java_fmt::float_to_string(*f),
    ConstValue::Long(l) => l.to_string(),
    ConstValue::Double(d) => crate::util::java_fmt::double_to_string(*d),
    ConstValue::Str(s) => s.to_string(),
  }
}

/// `simplifyCondy(condyExpr)`: converts a condy expression into an equivalent "normal
/// java" expression.
pub fn simplify_condy(ctx: &mut Ctx, condy_expr: ExprId) -> Result<ExprId> {
  let inv = match ctx.e(condy_expr)?.as_invocation() {
    Some(i) => i.clone(),
    None => return Ok(condy_expr),
  };
  if inv.invocation_type != InvocationType::ConstantDynamic {
    return Ok(condy_expr);
  }

  let method = inv.bootstrap_method.as_deref().cloned().ok_or_else(|| DecompError::null("condy without bootstrap method"))?;
  if method.classname.as_deref() != Some(CONSTANT_BOOTSTRAPS_CLASS) {
    return Ok(condy_expr);
  }

  let ret = inv.descriptor.ret.clone();
  let args = inv.bootstrap_arguments.clone().unwrap_or_default();

  match &*method.elementname {
    "nullConstant" => {
      // -> null
      // TODO: include target type?
      return cons::new_const_condy(ctx, VARTYPE_NULL, ConstValue::None, None, true);
    }
    "primitiveClass" => {
      // -> int.class
      let desc = inv.name.clone();
      // the name of the constant is the descriptor of the primitive type, check that its valid
      if desc.chars().count() == 1 && "ZCBSIJFDV".contains(desc.as_str()) {
        let t = VarType::from_signature_cl(&desc, false)?;
        let name = type_names::get_cast_type_name(ctx, &t, true)?;
        return cons::new_const_condy(ctx, VARTYPE_CLASS, ConstValue::str(name), None, true);
      }
    }
    "enumConstant" => {
      // MyEnum.NAME
      let type_name = ret.val().to_string();
      let descriptor = FieldDescriptor::parse(&format!("L{};", type_name))?;
      return Ok(cons::new_field_full(ctx, &inv.name, &type_name, true, None, descriptor, None, false, true));
    }
    "getStaticFinal" => {
      // MyClass.fieldName; name of the constant is the field name
      let field_type = ret.val().to_string();
      // if a constant argument is present, that argument must be a class that contains the field
      let owner_class = if args.len() == 1 {
        match args.first() {
          Some(Some(PooledConstant::Primitive(p))) => const_value_string(&p.value),
          _ => return Ok(condy_expr),
        }
      } else {
        // otherwise, the field is declared in the type of the field
        if ret.type_ != VARTYPE_OBJECT.type_ {
          return Ok(condy_expr);
        }
        field_type.clone()
      };
      let descriptor = FieldDescriptor::parse(&field_type)?;
      return Ok(cons::new_field_full(ctx, &inv.name, &owner_class, true, None, descriptor, None, false, true));
    }
    "fieldVarHandle" | "staticFieldVarHandle" => {
      // --> MethodHandles.lookup().find[Static]VarHandle(...)
      if !decompiler_context::get_option(prefs::DECOMPILE_COMPLEX_CONDYS) {
        return Ok(condy_expr);
      }
      let is_static = method.elementname.starts_with("static");
      // first argument is fieldname so should be primitive, second might be condy for primitive classes
      if args.len() != 2 {
        return Ok(condy_expr);
      }
      let owner_class = match args.first() {
        Some(Some(PooledConstant::Primitive(p))) => p.get_string().to_string(),
        _ => return Ok(condy_expr),
      };
      let field_type = args.get(1).cloned().flatten();
      return construct_var_handle(ctx, &inv.name, &owner_class, field_type.as_ref(), is_static);
    }
    "arrayVarHandle" => {
      // --> MethodHandles.arrayElementVarHandle(...)
      if !decompiler_context::get_option(prefs::DECOMPILE_COMPLEX_CONDYS) {
        return Ok(condy_expr);
      }
      // argument is the array class
      if args.len() != 1 {
        return Ok(condy_expr);
      }
      let class_const = args.first().cloned().flatten();
      return construct_array_var_handle_exprent(ctx, class_const.as_ref());
    }
    _ => {}
  }
  Ok(condy_expr)
}

fn construct_var_handle(ctx: &mut Ctx, field_name: &str, field_owner: &str, field_type: Option<&PooledConstant>, is_static: bool) -> Result<ExprId> {
  // makes an invocation exprent for MethodHandles.lookup().find[Static]VarHandle(fieldOwner.class, fieldName, fieldType.class)
  let lookup_exprent = construct_lookup_exprent(ctx)?;
  let owner_class_class = VarType::from_signature_cl(field_owner, false)?;
  let owner_name = type_names::get_cast_type_name(ctx, &owner_class_class, true)?;
  let owner_class_const = cons::new_const(ctx, VARTYPE_CLASS, ConstValue::str(owner_name), None)?;
  let field_name_const = cons::new_const(ctx, VARTYPE_STRING, ConstValue::str(field_name.to_string()), None)?;
  let field_type_const = to_class_exprent(ctx, field_type)?;
  construct_find_var_handle_exprent(ctx, is_static, lookup_exprent, owner_class_const, field_name_const, field_type_const)
}

fn to_class_exprent(ctx: &mut Ctx, constant: Option<&PooledConstant>) -> Result<ExprId> {
  // if the constant is a primitive constant (assumed a class), makes a class constant
  match constant {
    Some(PooledConstant::Primitive(p)) => {
      let t = VarType::from_signature_cl(p.get_string(), false)?;
      let name = type_names::get_cast_type_name(ctx, &t, true)?;
      cons::new_const(ctx, VARTYPE_CLASS, ConstValue::str(name), None)
    }
    // otherwise we have a condy, expand and simplify it like normal
    Some(PooledConstant::Link(l)) => to_condy_exprent(ctx, l),
    None => Err(DecompError::null("missing bootstrap argument")),
  }
}

fn to_condy_exprent(ctx: &mut Ctx, field_type: &LinkConstant) -> Result<ExprId> {
  // TODO: is this correct in non-trivial cases?
  let cl = ctx.cur.class.clone().ok_or_else(|| DecompError::null("no current class"))?;
  // same as in ExprProcessor, use bootstrap attribute from current file to link the constant to bootstrap method
  let (bootstrap_method, const_args) = match cl.attributes.bootstrap_methods() {
    Some(b) => (
      Some(b.method_reference(field_type.index1 as usize)?.clone()),
      Some(b.method_arguments(field_type.index1 as usize)?.to_vec()),
    ),
    None => (None, None),
  };
  let mut empty = ListStack::new();
  let arg = cons::new_invocation_from_stack(ctx, OPC_LDC, field_type, bootstrap_method, const_args, &mut empty, None)?;
  // simplify nested condys, for e.g. fieldVarHandle(...int.class)
  let field_type_const = simplify_condy(ctx, arg)?;
  if let Some(c) = ctx.em(field_type_const)?.as_const_mut() {
    c.was_condy = false; // comment is redundant for nested condys
  }
  Ok(field_type_const)
}

fn static_invocation(name: &str, classname: &str, desc: &str, is_static: bool) -> Result<InvocationExprent> {
  let mut exprent = InvocationExprent::empty();
  exprent.name = arcstr::ArcStr::from(name);
  exprent.classname = arcstr::ArcStr::from(classname);
  exprent.string_descriptor = arcstr::ArcStr::from(desc);
  exprent.descriptor = MethodDescriptor::parse(desc)?;
  exprent.functype = InvFuncType::General;
  exprent.is_static = is_static;
  Ok(exprent)
}

fn construct_lookup_exprent(ctx: &mut Ctx) -> Result<ExprId> {
  // creates an exprent for MethodHandles.lookup()
  let exprent = static_invocation("lookup", "java/lang/invoke/MethodHandles", "()Ljava/lang/invoke/MethodHandles$Lookup;", true)?;
  Ok(cons::add_invocation(ctx, exprent, None))
}

fn construct_find_var_handle_exprent(
  ctx: &mut Ctx,
  is_static: bool,
  lookup: ExprId,
  owner_class: ExprId,
  field_name: ExprId,
  field_class: ExprId,
) -> Result<ExprId> {
  // creates an exprent for [lookup()].find[Static]VarHandle(Owner.class, "name", Type.class)
  let mut exprent = static_invocation(
    if is_static { "findStaticVarHandle" } else { "findVarHandle" },
    "java/lang/invoke/MethodHandles$Lookup",
    "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
    false,
  )?;
  exprent.instance = Some(lookup);
  exprent.lst_parameters = vec![owner_class, field_name, field_class];
  exprent.was_lazy_condy = true;
  Ok(cons::add_invocation(ctx, exprent, None))
}

fn construct_array_var_handle_exprent(ctx: &mut Ctx, class_const: Option<&PooledConstant>) -> Result<ExprId> {
  // creates an exprent for MethodHandles.arrayElementVarHandle(Array[].class)
  let mut exprent = static_invocation(
    "arrayElementVarHandle",
    "java/lang/invoke/MethodHandles",
    "(Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
    true,
  )?;
  let class_expr = to_class_exprent(ctx, class_const)?;
  exprent.lst_parameters = vec![class_expr];
  exprent.was_lazy_condy = true;
  Ok(cons::add_invocation(ctx, exprent, None))
}
