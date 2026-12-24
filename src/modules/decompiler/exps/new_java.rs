//! `NewExprent.toJava(indent)`, `getQualifiedNewInstance` and `setLambdaGenericTypes`.

use std::collections::VecDeque;
use foldhash::{HashMap, HashMapExt};

use crate::code::code_constants::ACC_STATIC;
use crate::error::{DecompError, Result};
use crate::fernflower::class_writer;
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::modules::decompiler::expr_output;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::invocation_java;
use crate::modules::decompiler::exps::to_java::{append_parameters, to_java as expr_to_java};
use crate::modules::decompiler::exps::{helpers, ExitType, NewExprent};
use crate::modules::decompiler::text_types;
use crate::modules::decompiler::type_names;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::generics::GenericMethodDescriptor;
use crate::structs::gen::var_type::{equals_exact, get_generic_super_type, map_gen_vars_to, CodeType, VarType, VARTYPE_INT, VARTYPE_VOID};
use crate::util::text_buffer::TextBuffer;

fn new_of(ctx: &Ctx, id: ExprId) -> Result<NewExprent> {
  ctx.e(id)?.as_new().cloned().ok_or_else(|| DecompError::class_cast("not a NewExprent"))
}

/// `NewExprent.getQualifiedNewInstance(classname, lstParams, indent)`
pub fn get_qualified_new_instance(ctx: &mut Ctx, classname: &str, lst_params: &[ExprId], indent: i32) -> Result<Option<TextBuffer>> {
  let node = match ctx.class_node(classname) {
    Some(n) => n,
    None => return Ok(None),
  };
  let n = ctx.node(node)?;
  if n.type_ != NodeType::Root && n.type_ != NodeType::Local && (n.access & ACC_STATIC) == 0 {
    if let Some(&enclosing) = lst_params.first() {
      let mut is_qualified_new = false;

      if let Some(var_enclosing) = ctx.e(enclosing)?.as_var().cloned() {
        let cur = ctx.cur.node.ok_or_else(|| DecompError::null("no current class node"))?;
        let current_class = ctx.node(cur)?.class_struct.qualified_name.clone();
        let p = var_enclosing.processor.ok_or_else(|| DecompError::null("variable without processor"))?;
        let this_classname = ctx.varproc(p)?.this_vars.get(&VarVersionPair::new(var_enclosing.index, var_enclosing.version)).cloned();

        if Some(current_class) != this_classname {
          is_qualified_new = true;
        }
      } else {
        is_qualified_new = true;
      }

      if is_qualified_new {
        return Ok(Some(expr_to_java(ctx, enclosing, indent)?));
      }
    }
  }

  Ok(None)
}

/// `NewExprent.toJava(indent)`
pub fn to_java(ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer> {
  let n = new_of(ctx, id)?;
  let mut buf = TextBuffer::new();

  if n.anonymous {
    let child = ctx.class_node(n.new_type.val()).ok_or_else(|| DecompError::null(format!("class node {} not found", n.new_type.val())))?;
    let child_type = ctx.node(child)?.anonymous_class_type.clone().ok_or_else(|| DecompError::null("anonymous class type not set"))?;

    let self_reference = ctx.cur.node == Some(child);
    let lambda_to_anon = decompiler_context::get_option(prefs::LAMBDA_TO_ANONYMOUS_CLASS);

    // IDEA-204310 - avoid backtracking later on for lambdas (causes spurious imports)
    if !n.enum_const && (!n.lambda || lambda_to_anon) {
      let mut enclosing: Option<TextBuffer> = None;

      if !n.lambda {
        if let Some(c) = n.constructor {
          let params = ctx.e(c)?.as_invocation().map(|i| i.lst_parameters.clone()).ok_or_else(|| DecompError::class_cast("constructor is not an invocation"))?;
          enclosing = get_qualified_new_instance(ctx, child_type.val(), &params, indent)?;
          if let Some(e) = &enclosing {
            buf.append_buffer_ref(e)?.append_char('.');
          }
        }
      }

      buf.append("new ");

      if self_reference {
        buf.append("<anonymous constructor>");
      } else {
        let mut typename = type_names::get_cast_type_name(ctx, &child_type, true)?;
        if enclosing.is_some() {
          match ctx.class_node(child_type.val()) {
            Some(anonymous_node) => {
              typename = ctx.node(anonymous_node)?.simple_name.clone().ok_or_else(|| DecompError::null("class node without simple name"))?;
            }
            None => {
              let start = typename.rfind('.').map(|p| p + 1).unwrap_or(0);
              typename = typename.get(start..).unwrap_or("").to_string();
            }
          }
        }

        let mut append_type = true;
        if let Some(w) = ctx.node_wrapper(child)? {
          let cs = ctx.wrapper(w)?.class_struct.clone();
          if let Some(descriptor) = &cs.signature() {
            if descriptor.superinterfaces.is_empty() {
              let sc = descriptor.superclass.clone().ok_or_else(|| DecompError::null("anonymous class signature without superclass"))?;
              text_types::append_cast_type_name(ctx, &mut buf, &sc)?;
            } else {
              if descriptor.superinterfaces.len() > 1 && !n.lambda {
                let qn = ctx.node(child)?.class_struct.qualified_name.clone();
                decompiler_context::log(&format!("Inconsistent anonymous class signature: {}", qn), Severity::Warn);
              }
              let si = descriptor.superinterfaces.first().cloned().ok_or_else(|| DecompError::index("superinterface"))?;
              text_types::append_cast_type_name(ctx, &mut buf, &si)?;
            }
            append_type = false;
          }
        }

        if append_type {
          text_types::append_cast_type_name_str(ctx, &mut buf, &typename, &child_type)?;
        }
      }
    }

    match (n.lambda, n.constructor) {
      (false, Some(c)) => {
        let ga = ctx.e(c)?.as_invocation().map(|i| i.generic_args.clone()).unwrap_or_default();
        append_parameters(ctx, &mut buf, &ga)?;
        buf.append_char('(');
        let pl = invocation_java::append_param_list(ctx, c, indent)?;
        buf.append_buffer(pl)?;
      }
      _ => {
        let ga = new_of(ctx, id)?.generic_args;
        append_parameters(ctx, &mut buf, &ga)?;
        buf.append_char('(');
      }
    }

    buf.append_char(')');

    if n.enum_const && buf.length() == 2 {
      buf.set_length(0);
    }

    if n.lambda {
      if !lambda_to_anon {
        buf.set_length(0); // remove the usual 'new <class>()', it will be replaced with lambda style '() ->'
      }
      set_lambda_generic_types(ctx, id)?;
      let method_object = match n.constructor {
        Some(c) => ctx.e(c)?.as_invocation().and_then(|i| i.instance),
        None => None,
      };
      class_writer::class_lambda_to_java(ctx, child, &mut buf, method_object, indent)?;
    } else if !self_reference {
      // the anonymous class may belong to another top-level class (e.g. Kotlin reuses the
      // anonymous classes of inline functions), its code lives in the arena of that class
      ctx.with_node_arena(child, |ctx| class_writer::write_class(ctx, child, &mut buf, indent), |_, _, t| Ok(t))?;
    }
  } else if n.direct_array_init {
    let left_type = n.new_type.decrease_array_dim();
    buf.append_char('{');
    if !n.lst_array_elements.is_empty() {
      buf.push_newline_group(indent, 2);
      buf.append_possible_newline();
      buf.push_newline_group(indent, 0);
    }
    for (i, el) in n.lst_array_elements.iter().enumerate() {
      if i > 0 {
        buf.append(",").append_possible_newline_str(" ");
      }
      expr_output::get_casted_exprent_simple(ctx, *el, &left_type, &mut buf, indent, false)?;
    }
    if !n.lst_array_elements.is_empty() {
      buf.pop_newline_group()?;
      buf.append_possible_newline_alt("", true);
      buf.pop_newline_group()?;
    }
    buf.append_char('}');
  } else if n.new_type.array_dim == 0 {
    if !n.enum_const {
      let mut enclosing: Option<TextBuffer> = None;

      if let Some(c) = n.constructor {
        let params = ctx.e(c)?.as_invocation().map(|i| i.lst_parameters.clone()).ok_or_else(|| DecompError::class_cast("constructor is not an invocation"))?;
        enclosing = get_qualified_new_instance(ctx, n.new_type.val(), &params, indent)?;
        if let Some(e) = &enclosing {
          buf.append_buffer_ref(e)?.append_char('.');
        }
      }

      buf.append("new ");

      let mut typename = type_names::get_type_name(ctx, &n.new_type, true)?;
      if enclosing.is_some() {
        match ctx.class_node(n.new_type.val()) {
          Some(new_node) => {
            typename = ctx.node(new_node)?.simple_name.clone().ok_or_else(|| DecompError::null("class node without simple name"))?;
          }
          None => {
            let start = typename.rfind('.').map(|p| p + 1).unwrap_or(0);
            typename = typename.get(start..).unwrap_or("").to_string();
          }
        }
      }
      text_types::append_type_name_str(ctx, &mut buf, &typename, &n.new_type)?;
    }

    if let Some(c) = n.constructor {
      let start = if n.enum_const { 2 } else { 0 };
      let (nparams, ga) = ctx.e(c)?.as_invocation().map(|i| (i.lst_parameters.len(), i.generic_args.clone())).unwrap_or_default();
      if !n.enum_const || start < nparams {
        append_parameters(ctx, &mut buf, &ga)?;
        buf.append_char('(');
        let pl = invocation_java::append_param_list(ctx, c, indent)?;
        buf.append_buffer(pl)?;
        buf.append_char(')');
      }
    }
  } else if n.is_var_arg_param {
    // just print the array elements
    let left_type = n.new_type.decrease_array_dim();
    for (i, el) in n.lst_array_elements.iter().enumerate() {
      if i > 0 {
        buf.append(",").append_possible_newline_str(" ");
      }

      // new String[][]{{"abc"}, {"DEF"}} => new String[]{"abc"}, new String[]{"DEF"}
      if let Some(ne) = ctx.em(*el)?.as_new_mut() {
        ne.direct_array_init = false;
      }
      expr_output::get_casted_exprent_simple(ctx, *el, &left_type, &mut buf, indent, false)?;
    }

    // if there is just one element of Object[] type it needs to be casted to resolve ambiguity
    if let [only] = n.lst_array_elements.as_slice() {
      let element_type = get_expr_type(ctx, *only)?;
      if element_type.type_ == CodeType::Object && element_type.val() == "java/lang/Object" && element_type.array_dim >= 1 {
        buf.prepend("(Object)");
        buf.add_class_token(1, 6, "java/lang/Object");
      }
    }
  } else {
    buf.append("new ");
    text_types::append_type_name(ctx, &mut buf, &n.new_type)?;

    if n.lst_array_elements.is_empty() {
      for i in 0..n.new_type.array_dim.max(0) as usize {
        buf.append_char('[');
        if let Some(&dim) = n.lst_dims.get(i) {
          if ctx.e(dim)?.is_const() {
            helpers::adjust_const_type(ctx, dim, &VARTYPE_INT)?;
          }
          let t = expr_to_java(ctx, dim, indent)?;
          buf.append_buffer(t)?;
        }
        buf.append_char(']');
      }
    } else {
      for _ in 0..n.new_type.array_dim.max(0) {
        buf.append("[]");
      }

      let left_type = n.new_type.decrease_array_dim();
      buf.append_char('{');
      buf.push_newline_group(indent, 1);
      buf.append_possible_newline();
      buf.push_newline_group(indent, 0);
      for (i, el) in n.lst_array_elements.iter().enumerate() {
        if i > 0 {
          buf.append(",").append_possible_newline_str(" ");
        }
        expr_output::get_casted_exprent_simple(ctx, *el, &left_type, &mut buf, indent, false)?;
      }
      buf.pop_newline_group()?;
      buf.append_possible_newline_alt("", true);
      buf.append_char('}');
      buf.pop_newline_group()?;
    }
  }

  Ok(buf)
}

/// `NewExprent.setLambdaGenericTypes()`
fn set_lambda_generic_types(ctx: &mut Ctx, id: ExprId) -> Result<()> {
  let n = new_of(ctx, id)?;
  let mut inferred_lambda_type = match n.inferred_lambda_type.clone() {
    Some(t) => t,
    None => return Ok(()),
  };

  let sctx = match decompiler_context::struct_context() {
    Some(s) => s,
    None => return Ok(()),
  };
  let node = ctx.class_node(n.new_type.val());
  let mut cls = sctx.get_class(inferred_lambda_type.val());

  let (node, cls0) = match (node, cls.clone()) {
    (Some(nd), Some(c)) => (nd, c),
    _ => return Ok(()),
  };

  let desc = cls0.get_method_by_key(&helpers::lambda_method_key(ctx, id)?).cloned();
  let wrapper = ctx.node_wrapper(node)?;
  let li = ctx.node(node)?.lambda()?.clone();
  let method_wrapper = match wrapper {
    Some(w) => ctx.wrapper(w)?.get_method_wrapper(&li.content_method_name, &li.content_method_descriptor),
    None => None,
  };

  let (desc, method_wrapper) = match (desc, method_wrapper) {
    (Some(d), Some(m)) if d.signature().is_some() && ctx.method(m)?.root.is_some() => (d, m),
    _ => return Ok(()),
  };
  let dsig = desc.signature().clone().ok_or_else(|| DecompError::null("signature"))?;

  if desc.class_qualified_name != inferred_lambda_type.val() {
    let candidate = sctx.get_class(&desc.class_qualified_name).ok_or_else(|| DecompError::null(format!("class {} not found", desc.class_qualified_name)))?;
    if let Some(csig) = &candidate.signature() {
      inferred_lambda_type = get_generic_super_type(&inferred_lambda_type, &csig.generic_type);
      cls = Some(candidate.clone());
    }
  }
  if let Some(nm) = ctx.em(id)?.as_new_mut() {
    nm.inferred_lambda_type = Some(inferred_lambda_type.clone());
  }

  let mut temp_map: HashMap<VarType, Option<VarType>> = HashMap::new();
  if inferred_lambda_type.is_generic() {
    let cs = cls.as_ref().and_then(|c| c.signature().clone()).ok_or_else(|| DecompError::null("class signature is null"))?;
    map_gen_vars_to(&cs.generic_type, &inferred_lambda_type, &mut temp_map);
  }

  let md_content = MethodDescriptor::parse(&li.content_method_descriptor)?;
  let md_lambda = MethodDescriptor::parse(&li.method_descriptor)?;

  let mut index: i32 = if li.is_content_method_static { 0 } else { 1 };
  let start_index = md_content.params.len() as i64 - md_lambda.params.len() as i64;

  let mvp = ctx.method(method_wrapper)?.varproc;
  let mut j = 0usize;
  for (i, p) in md_content.params.iter().enumerate() {
    if i as i64 >= start_index {
      let vpp = VarVersionPair::new(index, 0);
      let cur_type = ctx.varproc(mvp)?.get_var_type(vpp);
      let pt = dsig.parameter_types.get(j).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", j)))?;
      j += 1;
      let inf_type = pt.remap(&temp_map);

      if let (Some(inf), Some(cur)) = (inf_type, cur_type) {
        if inf != VARTYPE_VOID && (cur != inf || (inf.is_generic() && !equals_exact(&inf, &cur))) {
          ctx.varproc_mut(mvp)?.set_var_type(vpp, inf.clone());
          let param_name = ctx.varproc(mvp)?.get_var_name(vpp).cloned();

          let mut nested: VecDeque<crate::ir::NodeId> = ctx.node(node)?.nested.iter().copied().collect();
          let mut guard = 0usize;
          while let Some(child_node) = nested.pop_front() {
            nested.extend(ctx.node(child_node)?.nested.iter().copied());
            guard += 1;
            if guard > ctx.nodes.len().saturating_mul(4) + 16 {
              return Err(DecompError::illegal_state("cyclic class nodes"));
            }

            let cn = ctx.node(child_node)?;
            if cn.type_ == NodeType::Lambda {
              let cli = cn.lambda()?.clone();
              if !cli.is_method_reference {
                let w = wrapper.ok_or_else(|| DecompError::null("lambda node without wrapper"))?;
                if let Some(enclosed_method) = ctx.wrapper(w)?.get_method_wrapper(&cli.content_method_name, &cli.content_method_descriptor) {
                  let evp = ctx.method(enclosed_method)?.varproc;
                  let pn = param_name.clone().ok_or_else(|| DecompError::null("parameter name is null"))?;
                  if ctx.varproc(evp)?.get_var_name(vpp) == Some(&pn) {
                    ctx.varproc_mut(evp)?.set_var_type(vpp, inf.clone());
                  }
                }
              }
            }
          }
        }
      }
    }
    index += p.stack_size;
  }

  let cur_type = md_content.ret.clone();
  let inf_type = dsig.return_type.remap(&temp_map);

  if let Some(inf) = inf_type {
    if inf != VARTYPE_VOID && (cur_type != inf || (inf.is_generic() && !equals_exact(&inf, &cur_type))) {
      let gen_desc = GenericMethodDescriptor {
        type_parameters: Vec::new(),
        type_parameter_bounds: Vec::new(),
        parameter_types: Vec::new(),
        return_type: inf,
        exception_types: Vec::new(),
      };
      let root = ctx.method(method_wrapper)?.root.ok_or_else(|| DecompError::null("method root is null"))?;
      let dummy_exit = ctx.s(root)?.as_root().map(|r| r.dummy_exit).ok_or_else(|| DecompError::class_cast("not a RootStatement"))?;

      for edge in ctx.get_all_predecessor_edges(dummy_exit)? {
        let source = ctx.edge(edge)?.source;
        let last = match &ctx.s(source)?.exprents {
          Some(l) if !l.is_empty() => l.last().copied(),
          _ => None,
        };
        if let Some(expr) = last {
          if let Some(ex) = ctx.e(expr)?.as_exit() {
            if ex.exit_type == ExitType::Return {
              let md = ex.method_descriptor.ok_or_else(|| DecompError::null("return without method descriptor"))?;
              ctx.arena.md_mut(md)?.add_generic_descriptor(gen_desc);
              break; // desc var should be the same for all returns
            }
          }
        }
      }
    }
  }
  Ok(())
}
