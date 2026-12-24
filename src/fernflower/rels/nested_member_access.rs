//! Port of `NestedMemberAccess`: replaces calls of synthetic accessor methods (`access$000`)
//! with the field accesses / invocations they wrap.

use std::collections::VecDeque;
use foldhash::{HashMap, HashSet, HashSetExt};

use crate::code::code_constants::ACC_STATIC;
use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::collectors::counter_container::VAR_COUNTER;
use crate::fernflower::collectors::var_names_collector::VarNamesCollector;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, MethodId, NodeId, WrapperId};
use crate::modules::decompiler::exps::{constructors, ops, var, ExitType, ExprKind, InvocationExprent};
use crate::modules::decompiler::flow::direct_graph::DirectEdgeType;
use crate::modules::decompiler::record_helper::with_graph;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::util::depth;
use crate::util::interpreter_util::make_unique_key;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MethodAccess {
  Normal,
  FieldGet,
  FieldSet,
  Method,
  Function,
}

/// `NestedMemberAccess`
#[derive(Default)]
pub struct NestedMemberAccess {
  no_synth_flag: bool,
  map_method_type: HashMap<MethodId, MethodAccess>,
}

fn wrapper_of(ctx: &Ctx, node: NodeId) -> Result<WrapperId> {
  ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("class node without wrapper"))
}

fn methods_of(ctx: &Ctx, node: NodeId) -> Result<Vec<MethodId>> {
  let w = wrapper_of(ctx, node)?;
  Ok(ctx.wrapper(w)?.methods.iter().copied().collect())
}

fn is_var_index(ctx: &Ctx, e: Option<ExprId>, index: i32) -> Result<bool> {
  Ok(match e {
    Some(e) => matches!(ctx.e(e)?.as_var(), Some(v) if v.index == index),
    None => false,
  })
}

impl NestedMemberAccess {
  pub fn new() -> Self {
    Self::default()
  }

  /// `propagateMemberAccess(root)`
  pub fn propagate_member_access(&mut self, ctx: &mut Ctx, root: NodeId) -> Result<()> {
    if ctx.node(root)?.nested.is_empty() {
      return Ok(());
    }

    self.no_synth_flag = decompiler_context::get_option(prefs::SYNTHETIC_NOT_SET);

    self.compute_method_types(ctx, root)?;

    self.eliminate_static_access(ctx, root)
  }

  fn compute_method_types(&mut self, ctx: &mut Ctx, node: NodeId) -> Result<()> {
    let _g = depth::guard()?;
    if ctx.node(node)?.type_ == NodeType::Lambda {
      return Ok(());
    }

    for nd in ctx.node(node)?.nested.clone() {
      self.compute_method_types(ctx, nd)?;
    }

    for method in methods_of(ctx, node)? {
      self.compute_method_type(ctx, node, method)?;
    }
    Ok(())
  }

  fn compute_method_type(&mut self, ctx: &mut Ctx, node: NodeId, method: MethodId) -> Result<()> {
    let mut t = MethodAccess::Normal;

    if ctx.method(method)?.root.is_some() {
      let mt = ctx.method(method)?.method_struct.clone();
      let node_qn = ctx.node(node)?.class_struct.qualified_name.clone();
      if (self.no_synth_flag || mt.is_synthetic()) && mt.has_modifier(ACC_STATIC) {
        let (node_count, first_exprents) = with_graph(ctx, method, |ctx, graph| {
          let first = graph.first()?;
          Ok((graph.nodes.len(), graph.exprents(ctx, first)?))
        })?;
        if node_count == 2 {
          // incl. dummy exit node
          if let [exprent] = first_exprents.as_slice() {
            let exprent = *exprent;
            let mtdesc = MethodDescriptor::parse(&mt.descriptor)?;
            let parcount = mtdesc.params.len();

            let mut expr_core = exprent;

            if let Some(exexpr) = ctx.e(exprent)?.as_exit() {
              if exexpr.exit_type == ExitType::Return {
                if let Some(v) = exexpr.value {
                  expr_core = v;
                }
              }
            }

            match ctx.e(expr_core)?.kind.clone() {
              ExprKind::Field(fexpr) => {
                if ((parcount == 1 && !fexpr.is_static) || (parcount == 0 && fexpr.is_static)) && fexpr.classname == node_qn {
                  // FIXME: check for private flag of the field
                  if fexpr.is_static || is_var_index(ctx, fexpr.instance, 0)? {
                    t = MethodAccess::FieldGet;
                  }
                }
              }
              ExprKind::Var(v) => {
                // qualified this
                if parcount == 1 {
                  // this or final variable
                  if v.index != 0 {
                    t = MethodAccess::FieldGet;
                  }
                }
              }
              ExprKind::Function(f) => {
                // for now detect only increment/decrement
                if f.func_type.is_ppmm() && ctx.e(f.operand(0)?)?.as_field().is_some() {
                  t = MethodAccess::Function;
                }
              }
              ExprKind::Invocation(_) => {
                t = MethodAccess::Method;
              }
              ExprKind::Assignment(asexpr) => {
                if let (Some(fexpras), Some(right)) = (ctx.e(asexpr.left)?.as_field().cloned(), ctx.e(asexpr.right)?.as_var().cloned()) {
                  if ((parcount == 2 && !fexpras.is_static) || (parcount == 1 && fexpras.is_static)) && fexpras.classname == node_qn {
                    // FIXME: check for private flag of the field
                    if (fexpras.is_static || is_var_index(ctx, fexpras.instance, 0)?) && right.index == parcount as i32 - 1 {
                      t = MethodAccess::FieldSet;
                    }
                  }
                }
              }
              _ => {}
            }

            if t == MethodAccess::Method {
              // FIXME: check for private flag of the method

              t = MethodAccess::Normal;

              let invexpr = ctx.e(expr_core)?.as_invocation().cloned().ok_or_else(|| DecompError::class_cast("not an invocation"))?;

              let is_static = invexpr.is_static;
              if (is_static && invexpr.lst_parameters.len() == parcount)
                || (!is_static && is_var_index(ctx, invexpr.instance, 0)? && invexpr.lst_parameters.len() + 1 == parcount)
              {
                let mut equalpars = true;

                let mut index: i32 = if is_static { 0 } else { 1 };
                for (i, parexpr) in invexpr.lst_parameters.iter().enumerate() {
                  if !is_var_index(ctx, Some(*parexpr), index)? {
                    equalpars = false;
                    break;
                  }
                  let pi = i + if is_static { 0 } else { 1 };
                  index += mtdesc.params.get(pi).map(|p| p.stack_size).ok_or_else(|| DecompError::index(format!("Index {} out of bounds", pi)))?;
                }

                if equalpars {
                  t = MethodAccess::Method;
                }
              }
            }
          } else if let [exprent_first, exprent_second] = first_exprents.as_slice() {
            let (exprent_first, exprent_second) = (*exprent_first, *exprent_second);
            if let (Some(asexpr), Some(exexpr)) = (ctx.e(exprent_first)?.as_assignment().cloned(), ctx.e(exprent_second)?.as_exit().cloned()) {
              let mtdesc = MethodDescriptor::parse(&mt.descriptor)?;
              let parcount = mtdesc.params.len() as i32;

              if let (Some(fexpras), Some(right)) = (ctx.e(asexpr.left)?.as_field().cloned(), ctx.e(asexpr.right)?.as_var().cloned()) {
                if ((parcount == 2 && !fexpras.is_static) || (parcount == 1 && fexpras.is_static)) && fexpras.classname == node_qn {
                  // FIXME: check for private flag of the field
                  if (fexpras.is_static || is_var_index(ctx, fexpras.instance, 0)?) && right.index == parcount - 1 {
                    if exexpr.exit_type == ExitType::Return {
                      if let Some(v) = exexpr.value {
                        if ctx.e(v)?.is_var() && right.index == parcount - 1 {
                          t = MethodAccess::FieldSet;
                        }
                      }
                    }
                  }
                }
              }
            }
          }
        }
      }
    }

    if t != MethodAccess::Normal {
      self.map_method_type.insert(method, t);
    } else {
      self.map_method_type.remove(&method);
    }
    Ok(())
  }

  fn eliminate_static_access(&mut self, ctx: &mut Ctx, node: NodeId) -> Result<()> {
    let _g = depth::guard()?;
    if ctx.node(node)?.type_ == NodeType::Lambda {
      return Ok(());
    }

    for meth in methods_of(ctx, node)? {
      if ctx.method(meth)?.root.is_none() {
        continue;
      }
      let mut graph = match ctx.method_mut(meth)?.graph.take() {
        Some(g) => g,
        None => {
          let root = ctx.method(meth)?.root.ok_or_else(|| DecompError::null("method root is null"))?;
          crate::modules::decompiler::flow::flatten_statements_helper::FlattenStatementsHelper::build(ctx, root)?
        }
      };

      let res = (|| -> Result<bool> {
        let mut replaced = false;
        let mut set_visited = HashSet::new();
        let mut stack = VecDeque::new();
        stack.push_back(graph.first()?);

        while let Some(nd) = stack.pop_front() {
          // TODO: replace with interface iterator?
          if !set_visited.insert(nd) {
            continue;
          }

          let mut i = 0usize;
          while i < graph.exprent_count(ctx, nd)? {
            if let Some(exprent) = graph.exprent_at(ctx, nd, i)? {
              replaced |= self.replace_invocations(ctx, node, meth, exprent)?;

              if ctx.e(exprent)?.as_invocation().is_some() {
                if let Some(ret) = self.replace_access_exprent(ctx, node, meth, exprent)? {
                  graph.set_exprent(ctx, nd, i, ret)?;
                  replaced = true;
                }
              }
            }
            i += 1;
          }

          for suc in graph.node(nd)?.successors(DirectEdgeType::Regular).to_vec() {
            stack.push_back(suc.destination);
          }
        }
        Ok(replaced)
      })();
      ctx.method_mut(meth)?.graph = Some(graph);

      if res? {
        self.compute_method_type(ctx, node, meth)?;
      }
    }

    for child in ctx.node(node)?.nested.clone() {
      self.eliminate_static_access(ctx, child)?;
    }
    Ok(())
  }

  fn replace_invocations(&mut self, ctx: &mut Ctx, caller: NodeId, meth: MethodId, exprent: ExprId) -> Result<bool> {
    let _g = depth::guard()?;
    let mut res = false;

    for expr in ops::get_all_exprents(ctx, exprent)? {
      res |= self.replace_invocations(ctx, caller, meth, expr)?;
    }

    let mut guard = 0usize;
    loop {
      guard += 1;
      if guard > 1_000_000 {
        return Err(DecompError::illegal_state("accessor replacement does not terminate"));
      }
      let mut found = false;

      for expr in ops::get_all_exprents(ctx, exprent)? {
        if ctx.e(expr)?.as_invocation().is_some() {
          if let Some(newexpr) = self.replace_access_exprent(ctx, caller, meth, expr)? {
            ops::replace_exprent(ctx, exprent, expr, newexpr)?;
            found = true;
            res = true;
            break;
          }
        }
      }

      if !found {
        break;
      }
    }

    Ok(res)
  }

  fn same_tree(ctx: &Ctx, caller: NodeId, callee: NodeId) -> Result<bool> {
    if ctx.node(caller)?.class_struct.qualified_name == ctx.node(callee)?.class_struct.qualified_name {
      return Ok(false);
    }

    let top = |mut n: NodeId| -> Result<NodeId> {
      let mut guard = 0usize;
      while let Some(p) = ctx.node(n)?.parent {
        n = p;
        guard += 1;
        if guard > ctx.nodes.len() + 1 {
          return Err(DecompError::illegal_state("cyclic class nodes"));
        }
      }
      Ok(n)
    };

    Ok(top(caller)? == top(callee)?)
  }

  fn replace_access_exprent(&mut self, ctx: &mut Ctx, caller: NodeId, methdest: MethodId, invexpr_id: ExprId) -> Result<Option<ExprId>> {
    let invexpr: InvocationExprent = ctx.e(invexpr_id)?.as_invocation().cloned().ok_or_else(|| DecompError::class_cast("not an invocation"))?;
    let node = ctx.class_node(&invexpr.classname);

    let mut methsource: Option<MethodId> = None;
    if let Some(n) = node {
      if let Some(w) = ctx.node_wrapper(n)? {
        methsource = ctx.wrapper(w)?.get_method_wrapper(&invexpr.name, &invexpr.string_descriptor);
      }
    }

    let (node, methsource) = match (node, methsource) {
      (Some(n), Some(m)) if self.map_method_type.contains_key(&m) => (n, m),
      _ => return Ok(None),
    };

    // if same method, return
    let src_mt = ctx.method(methsource)?.method_struct.clone();
    let dst_mt = ctx.method(methdest)?.method_struct.clone();
    if ctx.node(node)?.class_struct.qualified_name == ctx.node(caller)?.class_struct.qualified_name
      && src_mt.name == dst_mt.name
      && src_mt.descriptor == dst_mt.descriptor
    {
      // no recursive invocations permitted!
      return Ok(None);
    }

    let t = *self.map_method_type.get(&methsource).ok_or_else(|| DecompError::null("method access type"))?;

    //		// FIXME: impossible case. MethodAccess.NORMAL is not saved in the map
    //		if(type == MethodAccess.NORMAL) {
    //			return null;
    //		}

    if !Self::same_tree(ctx, caller, node)? {
      return Ok(None);
    }

    let source = with_graph(ctx, methsource, |ctx, graph| {
      let first = graph.first()?;
      Ok(graph.exprents(ctx, first)?.first().copied())
    })?
    .ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;

    let mut retexprent: Option<ExprId> = None;

    match t {
      MethodAccess::FieldGet => {
        let exsource = ctx.e(source)?.as_exit().cloned().ok_or_else(|| DecompError::class_cast("not an ExitExprent"))?;
        let value = exsource.value.ok_or_else(|| DecompError::null("return value is null"))?;
        if let Some(v) = ctx.e(value)?.as_var().cloned() {
          // qualified this
          let svp = ctx.method(methsource)?.varproc;
          // may be `null` (e.g. an unnamed mandated parameter), as in Java
          let varname = ctx.varproc(svp)?.get_var_name(v.var_version_pair()).cloned();

          let contained = {
            let m = ctx.method(methdest)?;
            match &varname {
              Some(n) => m.set_outer_var_names.contains(n),
              None => m.set_outer_var_names_null,
            }
          };
          if !contained {
            let mut vnc = VarNamesCollector::new();
            vnc.add_name_opt(varname.as_deref());

            let dvp = ctx.method(methdest)?.varproc;
            ctx.varproc_mut(dvp)?.refresh_var_names(&mut vnc);
            let m = ctx.method_mut(methdest)?;
            match &varname {
              Some(n) => {
                m.set_outer_var_names.insert(n.clone());
              }
              None => m.set_outer_var_names_null = true,
            }
          }

          let counter = ctx.method(methdest)?.counter;
          let index = ctx.counters.get_mut(counter.idx()).ok_or_else(|| DecompError::index("counter container not found"))?.get_counter_and_increment(VAR_COUNTER);
          let dvp = ctx.method(methdest)?.varproc;
          let vt = var::get_var_type(ctx, value)?;
          let ret = constructors::new_var(ctx, index, Some(vt), Some(dvp), None);
          ctx.varproc_mut(dvp)?.set_var_name_opt(VarVersionPair::new(index, 0), varname);

          retexprent = Some(ret);
        } else {
          // field
          let ret = ops::copy(ctx, value)?;
          let f = ctx.e(ret)?.as_field().cloned().ok_or_else(|| DecompError::class_cast("not a FieldExprent"))?;
          if !f.is_static {
            let inst = f.instance.ok_or_else(|| DecompError::null("field instance is null"))?;
            ops::replace_exprent(ctx, ret, inst, invexpr.param(0)?)?;
          }
          retexprent = Some(ret);
        }
      }
      MethodAccess::FieldSet => {
        let ret = match ctx.e(source)?.as_exit() {
          Some(extex) => {
            let v = extex.value.ok_or_else(|| DecompError::null("return value is null"))?;
            ops::copy(ctx, v)?
          }
          None => ops::copy(ctx, source)?,
        };
        let a = ctx.e(ret)?.as_assignment().cloned().ok_or_else(|| DecompError::class_cast("not an AssignmentExprent"))?;
        let fexpr = ctx.e(a.left)?.as_field().cloned().ok_or_else(|| DecompError::class_cast("not a FieldExprent"))?;

        if fexpr.is_static {
          ops::replace_exprent(ctx, ret, a.right, invexpr.param(0)?)?;
        } else {
          ops::replace_exprent(ctx, ret, a.right, invexpr.param(1)?)?;
          let inst = fexpr.instance.ok_or_else(|| DecompError::null("field instance is null"))?;
          ops::replace_exprent(ctx, a.left, inst, invexpr.param(0)?)?;
        }

        // do not use copied bytecodes
        let a2 = ctx.e(ret)?.as_assignment().cloned().ok_or_else(|| DecompError::class_cast("not an AssignmentExprent"))?;
        ctx.em(a2.left)?.bytecode = None;
        ctx.em(a2.right)?.bytecode = None;

        retexprent = Some(ret);
      }
      MethodAccess::Function => {
        retexprent = replace_function(ctx, &invexpr, source)?;
      }
      MethodAccess::Method => {
        let mut src = source;
        if let Some(x) = ctx.e(source)?.as_exit() {
          src = x.value.ok_or_else(|| DecompError::null("return value is null"))?;
        }

        let invret = ops::copy(ctx, src)?;
        let iv = ctx.e(invret)?.as_invocation().cloned().ok_or_else(|| DecompError::class_cast("not an invocation"))?;

        let mut index = 0;
        if !iv.is_static {
          let inst = iv.instance.ok_or_else(|| DecompError::null("invocation instance is null"))?;
          ops::replace_exprent(ctx, invret, inst, invexpr.param(0)?)?;
          index = 1;
        }

        let params = ctx.e(invret)?.as_invocation().map(|i| i.lst_parameters.clone()).unwrap_or_default();
        for (i, p) in params.iter().enumerate() {
          ops::replace_exprent(ctx, invret, *p, invexpr.param(i + index)?)?;
        }

        retexprent = Some(invret);
      }
      MethodAccess::Normal => {}
    }

    if let Some(r) = retexprent {
      // preserve original bytecodes
      let bc = ctx.e(invexpr_id)?.bytecode.clone();
      ctx.em(r)?.bytecode = None;
      ctx.em(r)?.add_bytecode_offsets(bc.as_ref());

      // hide synthetic access method
      let mut hide = true;

      let n = ctx.node(node)?;
      if (n.type_ == NodeType::Root || (n.access & ACC_STATIC) != 0) && !src_mt.is_synthetic() {
        hide = false;
      }
      if hide {
        let w = wrapper_of(ctx, node)?;
        ctx.wrapper_mut(w)?.hidden_members.insert(make_unique_key(&invexpr.name, &invexpr.string_descriptor));
      }
    }

    Ok(retexprent)
  }
}

fn replace_function(ctx: &mut Ctx, invexpr: &InvocationExprent, source: ExprId) -> Result<Option<ExprId>> {
  let value = ctx.e(source)?.as_exit().and_then(|x| x.value).ok_or_else(|| DecompError::class_cast("not an ExitExprent"))?;
  let function_exprent = ops::copy(ctx, value)?;

  let lst_parameters = &invexpr.lst_parameters;

  let field = ctx.e(function_exprent)?.as_function().map(|f| f.operand(0)).ok_or_else(|| DecompError::class_cast("not a FunctionExprent"))??;
  let fe = ctx.e(field)?.as_field().cloned().ok_or_else(|| DecompError::class_cast("not a FieldExprent"))?;
  if fe.is_static {
    if !lst_parameters.is_empty() {
      return Ok(None);
    }
    return Ok(Some(function_exprent));
  }

  if lst_parameters.len() != 1 {
    return Ok(None);
  }

  let inst = fe.instance.ok_or_else(|| DecompError::null("field instance is null"))?;
  ops::replace_exprent(ctx, field, inst, *lst_parameters.first().ok_or_else(|| DecompError::index("Index 0 out of bounds"))?)?;
  Ok(Some(function_exprent))
}
