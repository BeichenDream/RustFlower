//! Port of `InitializerProcessor`: moves field initializers from `<clinit>` / constructors into
//! the field declarations.

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};

use crate::code::code_constants::{ACC_ENUM, ACC_FINAL, ACC_INTERFACE, ACC_STATIC, ACC_SYNTHETIC, CLINIT_NAME, INIT_NAME};
use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, MethodId, StatId, WrapperId};
use crate::modules::decompiler::exps::{expr_util, helpers, ops, ExprKind, FieldExprent, FunctionType};
use crate::modules::decompiler::record_helper::with_graph;
use crate::modules::decompiler::stats::statements::{find_first_data, is_invocation_init_constructor};
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::var_type::CodeType;
use crate::structs::struct_class::StructClass;
use crate::util::interpreter_util::make_unique_key;

fn exprents_of(ctx: &Ctx, stat: StatId) -> Result<Vec<ExprId>> {
  ctx.s(stat)?.exprents.clone().ok_or_else(|| DecompError::null("statement without expressions"))
}

fn set_exprents(ctx: &mut Ctx, stat: StatId, list: Vec<ExprId>) -> Result<()> {
  ctx.sm(stat)?.exprents = Some(list);
  Ok(())
}

/// `InitializerProcessor.extractInitializers(wrapper)`
pub fn extract_initializers(ctx: &mut Ctx, wrapper: WrapperId) -> Result<()> {
  let method = ctx.wrapper(wrapper)?.get_method_wrapper(CLINIT_NAME, "()V");
  if let Some(m) = method {
    if ctx.method(m)?.root.is_some() {
      // successfully decompiled static constructor
      if let Err(e) = extract_static_initializers(ctx, wrapper, m) {
        if e.is_cancelled() {
          return Err(e);
        }
        let mt = ctx.method(m)?.method_struct.clone();
        let message = format!(
          "Method {} {} in class {} couldn't be written.",
          mt.name,
          mt.descriptor,
          ctx.wrapper(wrapper)?.class_struct.qualified_name
        );
        decompiler_context::log_err(&message, Severity::Warn, &e);
        ctx.method_mut(m)?.decompile_error = Some(e);
      }
    }
  }

  extract_dynamic_initializers(ctx, wrapper)?;

  // required e.g. if anonymous class is being decompiled as a standard one.
  // This can happen if InnerClasses attributes are erased
  lift_constructor(ctx, wrapper)?;

  if decompiler_context::get_option(prefs::HIDE_EMPTY_SUPER) {
    hide_empty_super(ctx, wrapper)?;
  }
  Ok(())
}

fn methods_of(ctx: &Ctx, wrapper: WrapperId) -> Result<Vec<MethodId>> {
  Ok(ctx.wrapper(wrapper)?.methods.iter().copied().collect())
}

fn lift_constructor(ctx: &mut Ctx, wrapper: WrapperId) -> Result<()> {
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
  for method in methods_of(ctx, wrapper)? {
    let root = match ctx.method(method)?.root {
      Some(r) if ctx.method(method)?.method_struct.name == INIT_NAME => r,
      _ => continue,
    };
    let first_data = match find_first_data(ctx, root)? {
      Some(f) => f,
      None => return Ok(()),
    };

    let mut lst = exprents_of(ctx, first_data)?;
    for index in 0..lst.len() {
      let exprent = match lst.get(index) {
        Some(e) => *e,
        None => break,
      };
      let mut action = 0;

      if let Some(a) = ctx.e(exprent)?.as_assignment() {
        if let (Some(f), true) = (ctx.e(a.left)?.as_field(), ctx.e(a.right)?.is_var()) {
          if f.classname == cl.qualified_name {
            if let Some(sf) = cl.get_field(&f.name, &f.descriptor.descriptor_string) {
              if sf.has_modifier(ACC_FINAL) {
                action = 1;
              }
            }
          }
        }
      } else if index > 0 && ctx.e(exprent)?.as_invocation().is_some() && is_invocation_init_constructor(ctx, exprent, method, wrapper, true)? {
        // this() or super()
        let e = lst.remove(index);
        lst.insert(0, e);
        action = 2;
      }

      if action != 1 {
        break;
      }
    }
    set_exprents(ctx, first_data, lst)?;
  }
  Ok(())
}

fn hide_empty_super(ctx: &mut Ctx, wrapper: WrapperId) -> Result<()> {
  for method in methods_of(ctx, wrapper)? {
    let root = match ctx.method(method)?.root {
      Some(r) if ctx.method(method)?.method_struct.name == INIT_NAME => r,
      _ => continue,
    };
    let first_data = ctx.get_basichead(root)?;
    let lst = exprents_of(ctx, first_data)?;
    let exprent = match lst.first() {
      Some(e) => *e,
      None => return Ok(()),
    };

    let inv = match ctx.e(exprent)?.as_invocation() {
      Some(i) => i.clone(),
      None => continue,
    };
    if is_invocation_init_constructor(ctx, exprent, method, wrapper, false)? {
      let mask = expr_util::get_synthetic_parameters_mask_by_name(ctx, &inv.classname, &inv.string_descriptor, inv.lst_parameters.len())?;
      let mut hide_super = true;

      //searching for non-synthetic params
      for (i, t) in inv.descriptor.params.iter().enumerate() {
        if let Some(m) = &mask {
          if m.get(i).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)))?.is_some() {
            continue;
          }
        }
        if t.type_ == CodeType::Object {
          if let Some(node) = ctx.class_node(t.val()) {
            let n = ctx.node(node)?;
            if n.type_ == NodeType::Anonymous || (n.access & ACC_SYNTHETIC) != 0 {
              break; // Should be last
            }
          }
        }
        hide_super = false; // found non-synthetic param so we keep the call
        break;
      }

      if hide_super {
        let mut lst = lst;
        lst.remove(0);
        set_exprents(ctx, first_data, lst)?;
      }
    }
  }
  Ok(())
}

/// `InitializerProcessor.hideInitalizers(wrapper)`: hide initializers with anon class arguments
pub fn hide_initializers(ctx: &mut Ctx, wrapper: WrapperId) -> Result<()> {
  for method in methods_of(ctx, wrapper)? {
    let mt = ctx.method(method)?.method_struct.clone();

    if mt.is_synthetic() && mt.name == INIT_NAME {
      let md = MethodDescriptor::parse(&mt.descriptor)?;
      if let Some(t) = md.params.last() {
        if t.type_ == CodeType::Object {
          if let Some(node) = ctx.class_node(t.val()) {
            let n = ctx.node(node)?;
            if n.type_ == NodeType::Anonymous || (n.access & ACC_SYNTHETIC) != 0 {
              //TODO: Verify that the body is JUST a this([args]) call?
              ctx.wrapper_mut(wrapper)?.hidden_members.insert(make_unique_key(&mt.name, &mt.descriptor));
            }
          }
        }
      }
    }
  }
  Ok(())
}

fn extract_static_initializers(ctx: &mut Ctx, wrapper: WrapperId, method: MethodId) -> Result<()> {
  let root = ctx.method(method)?.root.ok_or_else(|| DecompError::null("method root is null"))?;
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
  let mut whitelist: HashSet<String> = HashSet::new();

  if let Some(first_data) = find_first_data(ctx, root)? {
    let inline_initializers = cl.has_modifier(ACC_INTERFACE) || cl.has_modifier(ACC_ENUM);
    // when we loop back through the list, stores ones we need to remove outside iterator loop
    let mut exprents_to_remove: Vec<ExprId> = Vec::new();
    let mut non_field_assigns: HashMap<i32, ExprId> = HashMap::new();

    // Store fields that have been assigned to more than once. These aren't safe to inline.
    let mut seen: Vec<arcstr::ArcStr> = Vec::new();
    let mut multi_assign: Vec<arcstr::ArcStr> = Vec::new();

    for exprent in exprents_of(ctx, first_data)? {
      if let Some(a) = ctx.e(exprent)?.as_assignment() {
        if let Some(f) = ctx.e(a.left)?.as_field() {
          // If the field has been seen already, add it to the list of multi-assigned fields
          let name = f.name.clone();
          if seen.contains(&name) {
            if !multi_assign.contains(&name) {
              // If this hasn't been seen, add to list of multi assigned variables
              multi_assign.push(name);
            }
          } else {
            // If it hasn't been seen, store it for later to check
            seen.push(name);
          }
        }
      }
    }

    let mut not_inlined: Vec<ExprId> = Vec::new();

    let mut lst = exprents_of(ctx, first_data)?;
    let mut i = 0usize;
    while i < lst.len() {
      let exprent = match lst.get(i) {
        Some(e) => *e,
        None => break,
      };
      let mut removed = false;

      if let Some(a) = ctx.e(exprent)?.as_assignment().cloned() {
        if let Some(f) = ctx.e(a.left)?.as_field().cloned() {
          if f.is_static && f.classname == cl.qualified_name && cl.has_field(&f.name, &f.descriptor.descriptor_string) {
            // interfaces fields should always be initialized inline
            let key_field = make_unique_key(&f.name, &f.descriptor.descriptor_string);
            let fidx = cl.get_fields().index_of_key(&key_field)?;
            let exprent_independent = is_exprent_independent(ctx, &f, a.right, method, &cl, &whitelist, &multi_assign, &not_inlined, fidx, true)?;
            if inline_initializers || exprent_independent {
              if !ctx.wrapper(wrapper)?.static_field_initializers.contains_key(&key_field) {
                if exprent_independent {
                  ctx.wrapper_mut(wrapper)?.static_field_initializers.add_with_key(a.right, key_field.clone());
                  whitelist.insert(key_field);
                  lst.remove(i);
                  removed = true;
                } else if let Some(new_exprent) = ctx.e(a.right)?.as_new().cloned() {
                  //inlineInitializers
                  if let Some(constructor) = new_exprent.constructor {
                    let instance = ctx.e(constructor)?.as_invocation().and_then(|inv| inv.instance);
                    let inst_index = match instance {
                      Some(ins) => ctx.e(ins)?.as_var().map(|v| v.index),
                      None => None,
                    };
                    if let Some(idx) = inst_index.filter(|ix| non_field_assigns.contains_key(ix)) {
                      let non_field_assignment = non_field_assigns.remove(&idx).ok_or_else(|| DecompError::null("assignment"))?;
                      let nfa_right = ctx.e(non_field_assignment)?.as_assignment().map(|x| x.right).ok_or_else(|| DecompError::class_cast("not an assignment"))?;
                      if let Some(inv) = ctx.em(constructor)?.as_invocation_mut() {
                        inv.instance = Some(nfa_right);
                      }
                      exprents_to_remove.push(non_field_assignment);
                      ctx.wrapper_mut(wrapper)?.static_field_initializers.add_with_key(a.right, key_field.clone());
                      whitelist.insert(key_field);
                      lst.remove(i);
                      removed = true;
                    }
                  }
                }
              }
            } else {
              not_inlined.push(a.left);
            }
          }
        } else if inline_initializers {
          if let Some(v) = ctx.e(a.left)?.as_var() {
            non_field_assigns.insert(v.index, exprent);
          }
        }
      }

      if !removed {
        i += 1;
      }
    }

    if !exprents_to_remove.is_empty() {
      // List.removeAll: removes every element equal to one of the given ones
      let mut kept = Vec::with_capacity(lst.len());
      for e in lst {
        let mut remove = false;
        for r in &exprents_to_remove {
          if ops::equals(ctx, *r, e)? {
            remove = true;
            break;
          }
        }
        if !remove {
          kept.push(e);
        }
      }
      lst = kept;
    }
    set_exprents(ctx, first_data, lst)?;
  }

  // Ensure enum fields have been inlined
  if cl.has_modifier(ACC_ENUM) {
    for fd in cl.get_fields().iter() {
      if fd.has_modifier(ACC_ENUM) && ctx.wrapper(wrapper)?.static_field_initializers.get_with_key(&make_unique_key(&fd.name, &fd.descriptor)).is_none() {
        let m = ctx.method_mut(method)?;
        m.add_comment("$VF: Failed to inline enum fields");
        m.add_error_comment = true;
        break;
      }
    }
  }
  Ok(())
}

fn extract_dynamic_initializers(ctx: &mut Ctx, wrapper: WrapperId) -> Result<()> {
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();

  let node = ctx.class_node(&cl.qualified_name).ok_or_else(|| DecompError::null(format!("class node {} not found", cl.qualified_name)))?;
  let is_anonymous = ctx.node(node)?.type_ == NodeType::Anonymous;

  let mut lst_first: Vec<StatId> = Vec::new();
  let mut lst_method_wrappers: Vec<MethodId> = Vec::new();

  for method in methods_of(ctx, wrapper)? {
    let root = match ctx.method(method)?.root {
      Some(r) if ctx.method(method)?.method_struct.name == INIT_NAME => r,
      _ => continue,
    };
    // successfully decompiled constructor
    let first_data = match find_first_data(ctx, root)? {
      Some(f) => f,
      None => continue,
    };
    let exprent = match exprents_of(ctx, first_data)?.first() {
      Some(e) => *e,
      None => continue,
    };
    if !is_anonymous {
      // FIXME: doesn't make sense
      if ctx.e(exprent)?.as_invocation().is_none() || !is_invocation_init_constructor(ctx, exprent, method, wrapper, false)? {
        continue;
      }
    }
    lst_first.push(first_data);
    lst_method_wrappers.push(method);
  }

  if lst_first.is_empty() {
    return Ok(());
  }

  let mut whitelist: HashSet<String> = ctx.wrapper(wrapper)?.static_field_initializers.keys().iter().flatten().cloned().collect();
  let mut prev_fidx = 0usize;
  let pos = if is_anonymous { 0 } else { 1 };

  loop {
    let mut field_with_descr: Option<String> = None;
    let mut value: Option<ExprId> = None;

    for (i, first) in lst_first.iter().enumerate() {
      let lst = exprents_of(ctx, *first)?;

      if lst.len() < pos + 1 {
        return Ok(());
      }

      let exprent = *lst.get(pos).ok_or_else(|| DecompError::index("initializer"))?;

      let mut found = false;

      if let Some(a) = ctx.e(exprent)?.as_assignment().cloned() {
        if let Some(f) = ctx.e(a.left)?.as_field().cloned() {
          // check for the physical existence of the field. Could be defined in a superclass.
          if !f.is_static && f.classname == cl.qualified_name && cl.has_field(&f.name, &f.descriptor.descriptor_string) {
            let field_key = make_unique_key(&f.name, &f.descriptor.descriptor_string);
            let fidx = cl.get_fields().index_of_key(&field_key)?;
            let mw = *lst_method_wrappers.get(i).ok_or_else(|| DecompError::index("method wrapper"))?;
            if prev_fidx <= fidx && is_exprent_independent(ctx, &f, a.right, mw, &cl, &whitelist, &[], &[], fidx, false)? {
              prev_fidx = fidx;
              match (&field_with_descr, value) {
                (None, _) => {
                  field_with_descr = Some(field_key);
                  value = Some(a.right);
                }
                (Some(fwd), Some(v)) => {
                  if *fwd != field_key || !ops::equals(ctx, v, a.right)? {
                    return Ok(());
                  }
                }
                (Some(_), None) => return Err(DecompError::null("initializer value is null")),
              }
              found = true;
            }
          }
        }
      }

      if !found {
        return Ok(());
      }
    }

    let fwd = field_with_descr.ok_or_else(|| DecompError::null("field key is null"))?;
    if !ctx.wrapper(wrapper)?.dynamic_field_initializers.contains_key(&fwd) {
      // Some very last minute things to catch bugs with initializing and inlining
      let v = process_dynamic_initializer(ctx, value.ok_or_else(|| DecompError::null("initializer value is null"))?)?;
      ctx.wrapper_mut(wrapper)?.dynamic_field_initializers.add_with_key(v, fwd.clone());
      whitelist.insert(fwd);

      for first in &lst_first {
        let mut lst = exprents_of(ctx, *first)?;
        if pos < lst.len() {
          lst.remove(pos);
        }
        set_exprents(ctx, *first, lst)?;
      }
    } else {
      return Ok(());
    }
  }
}

fn process_dynamic_initializer(ctx: &mut Ctx, expr: ExprId) -> Result<ExprId> {
  if ctx.e(expr)?.as_function().is_some() {
    let mut temp = expr;
    // Find function inside casts
    let mut guard = 0usize;
    while let Some(f) = ctx.e(temp)?.as_function() {
      if f.func_type.cast_type().is_some() || f.func_type == FunctionType::Cast {
        temp = f.operand(0)?;
      } else {
        break;
      }
      guard += 1;
      if guard > 100_000 {
        return Err(DecompError::illegal_state("cast chain does not terminate"));
      }
    }

    if ctx.e(temp)?.as_function().is_some() {
      // Force unwrap boxing in function
      unwrap_box(ctx, temp)?;
      return Ok(temp);
    }
    Ok(expr)
  } else {
    // boolean b = obj; -> boolean b = (Boolean)obj;
    process_boxing_cast(ctx, expr)
  }
}

/// `FunctionExprent.unwrapBox()`: make sure that any boxing that is required is properly expressed
pub fn unwrap_box(ctx: &mut Ctx, func: ExprId) -> Result<()> {
  let operands = ctx.e(func)?.as_function().map(|f| f.lst_operands.clone()).ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))?;
  let mut new_ops = Vec::with_capacity(operands.len());
  for op in operands {
    new_ops.push(process_boxing_cast(ctx, op)?);
  }
  if let Some(f) = ctx.em(func)?.as_function_mut() {
    f.lst_operands = new_ops;
  }
  Ok(())
}

fn process_boxing_cast(ctx: &mut Ctx, expr: ExprId) -> Result<ExprId> {
  if helpers::is_unboxing_call(ctx, expr)? {
    if let Some(inner) = ctx.e(expr)?.as_invocation().and_then(|i| i.instance) {
      if ctx.e(inner)?.is_function_type(FunctionType::Cast) {
        let bc = ctx.e(expr)?.bytecode.clone();
        ctx.em(inner)?.add_bytecode_offsets(bc.as_ref());
        return Ok(inner);
      }
    }
  }
  Ok(expr)
}

#[allow(clippy::too_many_arguments)]
fn is_exprent_independent(
  ctx: &mut Ctx,
  _field: &FieldExprent,
  exprent: ExprId,
  method: MethodId,
  cl: &StructClass,
  whitelist: &HashSet<String>,
  multi_assign: &[arcstr::ArcStr],
  not_inlined: &[ExprId],
  fidx: usize,
  is_static: bool,
) -> Result<bool> {
  let lst = ops::get_all_exprents_self(ctx, exprent, true)?;
  let vp = ctx.method(method)?.varproc;

  for expr in lst {
    match &ctx.e(expr)?.kind {
      ExprKind::Var(v) => {
        let var_pair = v.var_version_pair();
        if !ctx.varproc(vp)?.external_vars.contains(&var_pair) {
          let var_name = ctx.varproc(vp)?.get_var_name(var_pair).cloned();
          match var_name {
            // FIXME: remove direct comparison with strings
            Some(n) if n == "this" || n.ends_with(".this") => {}
            _ => return Ok(false),
          }
        }
      }
      ExprKind::Field(fexpr) => {
        let fexpr = fexpr.clone();
        for ni in not_inlined {
          if ops::equals(ctx, *ni, expr)? {
            return Ok(false);
          }
        }

        if cl.has_field(&fexpr.name, &fexpr.descriptor.descriptor_string) {
          let key = make_unique_key(&fexpr.name, &fexpr.descriptor.descriptor_string);
          if is_static {
            // If this field has been assigned to more than once, we can't assume it's safe to inline
            if multi_assign.contains(&fexpr.name) {
              return Ok(false);
            }

            if !fexpr.is_static {
              return Ok(false);
            } else if cl.get_fields().index_of_key(&key)? >= fidx {
              if let Some(f) = ctx.em(expr)?.as_field_mut() {
                f.force_qualified = true;
              }
            }
          } else if !whitelist.contains(&key) || cl.get_fields().index_of_key(&key)? > fidx {
            return Ok(false);
          }
        } else if !fexpr.is_static && fexpr.instance.is_none() {
          return Ok(false);
        }
      }
      ExprKind::New(_) => {
        qualify_field_references(ctx, expr, cl, fidx)?;
      }
      _ => {}
    }
  }

  Ok(true)
}

/// Qualifies field references to future static fields in lambdas
fn qualify_field_references(ctx: &mut Ctx, nexpr: ExprId, cl: &StructClass, fidx: usize) -> Result<()> {
  let _g = crate::util::depth::guard()?;
  let is_static = cl.get_fields().at(fidx)?.has_modifier(ACC_STATIC);
  let n = ctx.e(nexpr)?.as_new().cloned().ok_or_else(|| DecompError::class_cast("not a NewExprent"))?;
  if is_static && n.lambda && !n.method_reference {
    let child = ctx.class_node(n.new_type.val()).ok_or_else(|| DecompError::null("lambda class node not found"))?;
    let parent = ctx.node(child)?.parent.ok_or_else(|| DecompError::null("lambda without parent"))?;
    let key = ctx.node(child)?.lambda()?.content_method_key.clone();
    let pw = ctx.node_wrapper(parent)?.ok_or_else(|| DecompError::null("class node without wrapper"))?;
    let wrapper = ctx.wrapper(pw)?.get_method_wrapper_by_key(&key).ok_or_else(|| DecompError::null(format!("method {} not found", key)))?;
    if ctx.method(wrapper)?.root.is_none() && ctx.method(wrapper)?.graph.is_none() {
      return Err(DecompError::null("lambda method has no graph"));
    }

    let mut s: Vec<ExprId> = Vec::new();
    with_graph(ctx, wrapper, |ctx, graph| {
      graph.iterate_exprents_deep(ctx, |ctx, e| {
        if matches!(ctx.e(e)?.kind, ExprKind::Field(_) | ExprKind::New(_)) && !s.contains(&e) {
          s.push(e);
        }
        Ok(0)
      })?;
      Ok(())
    })?;
    for e in s {
      match &ctx.e(e)?.kind {
        ExprKind::Field(fe) => {
          let fe = fe.clone();
          if cl.qualified_name == fe.classname && fe.is_static && cl.has_field(&fe.name, &fe.descriptor.descriptor_string) {
            let key = make_unique_key(&fe.name, &fe.descriptor.descriptor_string);
            if fe.instance.is_none() && cl.get_fields().index_of_key(&key)? > fidx {
              if let Some(f) = ctx.em(e)?.as_field_mut() {
                f.force_qualified = true;
              }
            }
          }
        }
        ExprKind::New(_) => qualify_field_references(ctx, e, cl, fidx)?,
        _ => {}
      }
    }
  }
  Ok(())
}
