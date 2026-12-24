//! Port of `ClassReference14Processor`: `class$("x.Y")` lookups of pre Java 5 class files become
//! class literals.

use foldhash::{HashSet, HashSetExt};

use crate::code::code_constants::{ACC_STATIC, INIT_NAME};
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, MethodId, NodeId, WrapperId};
use crate::modules::decompiler::exps::{constructors, ops, ExitType, FunctionType, InvFuncType, InvocationExprent};
use crate::modules::decompiler::record_helper::with_graph;
use crate::modules::decompiler::stats::StatementType;
use crate::structs::consts::ConstValue;
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::var_type::{CodeType, VarType, VARTYPE_CLASS, VARTYPE_NULL, VARTYPE_STRING};
use crate::util::interpreter_util::make_unique_key;

/// `BODY_EXPR`: `return Class.forName(var0);`
fn body_expr(ctx: &mut Ctx) -> Result<ExprId> {
  let param = constructors::new_var(ctx, 0, Some(VARTYPE_STRING), None, None);
  let mut inv = InvocationExprent::empty();
  inv.name = arcstr::literal!("forName");
  inv.classname = arcstr::literal!("java/lang/Class");
  inv.string_descriptor = arcstr::literal!("(Ljava/lang/String;)Ljava/lang/Class;");
  inv.descriptor = MethodDescriptor::parse("(Ljava/lang/String;)Ljava/lang/Class;")?;
  inv.is_static = true;
  inv.lst_parameters = vec![param];
  let inv_for = constructors::add_invocation(ctx, inv, None);
  constructors::new_exit(ctx, ExitType::Return, Some(inv_for), VARTYPE_CLASS, None, None)
}

/// `HANDLER_EXPR`: `throw new NoClassDefFoundError().initCause(var2);`
fn handler_expr(ctx: &mut Ctx) -> Result<ExprId> {
  let mut ctor = InvocationExprent::empty();
  ctor.name = arcstr::ArcStr::from(INIT_NAME);
  ctor.classname = arcstr::literal!("java/lang/NoClassDefFoundError");
  ctor.string_descriptor = arcstr::literal!("()V");
  ctor.functype = InvFuncType::Init;
  ctor.descriptor = MethodDescriptor::parse("()V")?;
  let ctor = constructors::add_invocation(ctx, ctor, None);
  let new_expr = constructors::new_new(ctx, VarType::new(CodeType::Object, 0, Some("java/lang/NoClassDefFoundError")), Vec::new(), None)?;
  if let Some(n) = ctx.em(new_expr)?.as_new_mut() {
    n.constructor = Some(ctor);
  }
  let cause = constructors::new_var(ctx, 2, Some(VarType::new(CodeType::Object, 0, Some("java/lang/ClassNotFoundException"))), None, None);
  let mut inv_cause = InvocationExprent::empty();
  inv_cause.name = arcstr::literal!("initCause");
  inv_cause.classname = arcstr::literal!("java/lang/NoClassDefFoundError");
  inv_cause.string_descriptor = arcstr::literal!("(Ljava/lang/Throwable;)Ljava/lang/Throwable;");
  inv_cause.descriptor = MethodDescriptor::parse("(Ljava/lang/Throwable;)Ljava/lang/Throwable;")?;
  inv_cause.instance = Some(new_expr);
  inv_cause.lst_parameters = vec![cause];
  let inv_cause = constructors::add_invocation(ctx, inv_cause, None);
  constructors::new_exit(ctx, ExitType::Throw, Some(inv_cause), crate::structs::gen::var_type::VARTYPE_VOID, None, None)
}

fn wrapper_of(ctx: &Ctx, node: NodeId) -> Result<WrapperId> {
  ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("class node without wrapper"))
}

/// `ClassReference14Processor.processClassReferences(node)`
pub fn process_class_references(ctx: &mut Ctx, node: NodeId) -> Result<()> {
  // find the synthetic method Class class$(String) if present
  let mut map_class_meths: Vec<(WrapperId, MethodId)> = Vec::new();
  map_class_methods(ctx, node, &mut map_class_meths)?;
  if map_class_meths.is_empty() {
    return Ok(());
  }

  let mut set_found: HashSet<WrapperId> = HashSet::new();
  process_class_rec(ctx, node, &map_class_meths, &mut set_found)?;

  for (wrp, meth) in &map_class_meths {
    if set_found.contains(wrp) {
      let mt = ctx.method(*meth)?.method_struct.clone();
      ctx.wrapper_mut(*wrp)?.hidden_members.insert(make_unique_key(&mt.name, &mt.descriptor));
    }
  }
  Ok(())
}

fn process_class_rec(ctx: &mut Ctx, node: NodeId, map: &[(WrapperId, MethodId)], set_found: &mut HashSet<WrapperId>) -> Result<()> {
  let _g = crate::util::depth::guard()?;
  let wrapper = wrapper_of(ctx, node)?;

  // search code
  let methods: Vec<MethodId> = ctx.wrapper(wrapper)?.methods.iter().copied().collect();
  for meth in methods {
    if ctx.method(meth)?.root.is_some() {
      with_graph(ctx, meth, |ctx, graph| {
        graph.iterate_exprents(ctx, |ctx, exprent| {
          for (w, m) in map {
            if replace_invocations(ctx, exprent, *w, *m)? {
              set_found.insert(*w);
            }
          }
          Ok(0)
        })?;
        Ok(())
      })?;
    }
  }

  // search initializers
  for j in 0..2 {
    let len = if j == 0 { ctx.wrapper(wrapper)?.static_field_initializers.len() } else { ctx.wrapper(wrapper)?.dynamic_field_initializers.len() };
    for i in 0..len {
      for (w, m) in map {
        let exprent = {
          let wr = ctx.wrapper(wrapper)?;
          let inits = if j == 0 { &wr.static_field_initializers } else { &wr.dynamic_field_initializers };
          *inits.at(i)?
        };
        if replace_invocations(ctx, exprent, *w, *m)? {
          set_found.insert(*w);
        }

        if let Some(cl) = is_class14_invocation(ctx, exprent, *w, *m)? {
          let bc = ctx.e(exprent)?.bytecode.clone();
          let c = constructors::new_const(ctx, VARTYPE_CLASS, ConstValue::str(cl.replace('.', "/")), bc.as_ref())?;
          let wr = ctx.wrapper_mut(wrapper)?;
          let inits = if j == 0 { &mut wr.static_field_initializers } else { &mut wr.dynamic_field_initializers };
          inits.set(i, c)?;
          set_found.insert(*w);
        }
      }
    }
  }

  // iterate nested classes
  for nd in ctx.node(node)?.nested.clone() {
    process_class_rec(ctx, nd, map, set_found)?;
  }
  Ok(())
}

fn map_class_methods(ctx: &mut Ctx, node: NodeId, map: &mut Vec<(WrapperId, MethodId)>) -> Result<()> {
  let _g = crate::util::depth::guard()?;
  let no_synth_flag = decompiler_context::get_option(prefs::SYNTHETIC_NOT_SET);

  let wrapper = wrapper_of(ctx, node)?;

  let methods: Vec<MethodId> = ctx.wrapper(wrapper)?.methods.iter().copied().collect();
  for method in methods {
    let mt = ctx.method(method)?.method_struct.clone();

    if (no_synth_flag || mt.is_synthetic()) && mt.descriptor == "(Ljava/lang/String;)Ljava/lang/Class;" && mt.has_modifier(ACC_STATIC) {
      let root = match ctx.method(method)?.root {
        Some(r) => r,
        None => continue,
      };
      let cst = match ctx.s(root)?.first {
        Some(f) if ctx.s(f)?.type_ == StatementType::TryCatch => f,
        _ => continue,
      };
      let stats = ctx.stats_of(cst)?;
      let first = ctx.s(cst)?.first;
      let var0 = ctx.s(cst)?.as_catch().and_then(|c| c.vars.first().copied());
      if let ([body, handler], Some(body0), Some(var0)) = (stats.as_slice(), first, var0) {
        let var_type = crate::modules::decompiler::exps::var::get_var_type(ctx, var0)?;
        if ctx.s(body0)?.type_ == StatementType::BasicBlock
          && ctx.s(*handler)?.type_ == StatementType::BasicBlock
          && var_type == VarType::new(CodeType::Object, 0, Some("java/lang/ClassNotFoundException"))
        {
          let _ = body;
          let be = ctx.s(body0)?.exprents.clone().unwrap_or_default();
          let he = ctx.s(*handler)?.exprents.clone().unwrap_or_default();
          if let ([b], [h]) = (be.as_slice(), he.as_slice()) {
            let body_t = body_expr(ctx)?;
            let handler_t = handler_expr(ctx)?;
            if ops::equals(ctx, body_t, *b)? && ops::equals(ctx, handler_t, *h)? {
              map.push((wrapper, method));
              break;
            }
          }
        }
      }
    }
  }

  // iterate nested classes
  for nd in ctx.node(node)?.nested.clone() {
    map_class_methods(ctx, nd, map)?;
  }
  Ok(())
}

fn replace_invocations(ctx: &mut Ctx, exprent: ExprId, wrapper: WrapperId, meth: MethodId) -> Result<bool> {
  let _g = crate::util::depth::guard()?;
  let mut res = false;

  loop {
    let mut found = false;

    for expr in ops::get_all_exprents(ctx, exprent)? {
      if let Some(cl) = is_class14_invocation(ctx, expr, wrapper, meth)? {
        let bc = ctx.e(expr)?.bytecode.clone();
        let c = constructors::new_const(ctx, VARTYPE_CLASS, ConstValue::str(cl.replace('.', "/")), bc.as_ref())?;
        ops::replace_exprent(ctx, exprent, expr, c)?;
        found = true;
        res = true;
        break;
      }

      res |= replace_invocations(ctx, expr, wrapper, meth)?;
    }

    if !found {
      break;
    }
  }

  Ok(res)
}

fn is_class14_invocation(ctx: &mut Ctx, exprent: ExprId, wrapper: WrapperId, meth: MethodId) -> Result<Option<String>> {
  let fexpr = match ctx.e(exprent)?.as_function() {
    Some(f) if f.func_type == FunctionType::Ternary => f.clone(),
    _ => return Ok(None),
  };
  let headexpr = match ctx.e(fexpr.operand(0)?)?.as_function() {
    Some(h) if h.func_type == FunctionType::Eq => h.clone(),
    _ => return Ok(None),
  };
  let h0 = headexpr.operand(0)?;
  let h1 = headexpr.operand(1)?;
  let field = match (ctx.e(h0)?.as_field(), ctx.e(h1)?.as_const()) {
    (Some(f), Some(c)) if c.const_type == VARTYPE_NULL => f.clone(),
    _ => return Ok(None),
  };

  let cs = ctx.wrapper(wrapper)?.class_struct.clone();
  let fieldnode = match ctx.class_node(&field.classname) {
    Some(n) => n,
    None => return Ok(None),
  };
  if ctx.node(fieldnode)?.class_struct.qualified_name != cs.qualified_name {
    // source class
    return Ok(None);
  }
  // FIXME: can be null! why??
  let fd = match cs.get_field(&field.name, &field.descriptor.descriptor_string) {
    Some(f) => f.clone(),
    None => return Ok(None),
  };

  if !(fd.has_modifier(ACC_STATIC) && (fd.is_synthetic() || decompiler_context::get_option(prefs::SYNTHETIC_NOT_SET))) {
    return Ok(None);
  }

  let op1 = fexpr.operand(1)?;
  let op2 = fexpr.operand(2)?;
  let asexpr = match ctx.e(op1)?.as_assignment() {
    Some(a) => a.clone(),
    None => return Ok(None),
  };
  if !ops::equals(ctx, op2, h0)? {
    return Ok(None);
  }
  if !ops::equals(ctx, asexpr.left, h0)? {
    return Ok(None);
  }
  let invexpr = match ctx.e(asexpr.right)?.as_invocation() {
    Some(i) => i.clone(),
    None => return Ok(None),
  };
  let mt = ctx.method(meth)?.method_struct.clone();
  if invexpr.classname == cs.qualified_name && invexpr.name == mt.name && invexpr.string_descriptor == mt.descriptor {
    let p0 = invexpr.param(0)?;
    if let Some(c) = ctx.e(p0)?.as_const() {
      let value = match &c.value {
        ConstValue::Str(s) => s.to_string(),
        ConstValue::Int(i) => i.to_string(),
        ConstValue::Long(l) => l.to_string(),
        ConstValue::Float(f) => crate::util::java_fmt::float_to_string(*f),
        ConstValue::Double(d) => crate::util::java_fmt::double_to_string(*d),
        ConstValue::None => return Err(DecompError::null("constant value is null")),
      };
      // hide synthetic field
      ctx.wrapper_mut(wrapper)?.hidden_members.insert(make_unique_key(&fd.name, &fd.descriptor));
      return Ok(Some(value));
    }
  }

  Ok(None)
}
