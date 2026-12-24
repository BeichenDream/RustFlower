//! Generic expression operations corresponding to the virtual methods of `Exprent`.

use foldhash::{HashSet, HashSetExt};
use smallvec::SmallVec;

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::*;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::consts::ConstValue;
use crate::util::OffsetSet;

/// The direct children of an expression (`getAllExprents()`): mostly a handful, kept inline.
pub type ExprList = SmallVec<[ExprId; 6]>;

/// All (nested) expressions of an expression (`getAllExprents(true)`): mostly small trees, kept
/// inline.
pub type ExprTree = SmallVec<[ExprId; 16]>;

/// Direct children (`getAllExprents()`), appended to `list`.
/// Adds the direct children (`getAllExprents()`) to `list`.
pub fn push_children(ctx: &Ctx, id: ExprId, list: &mut impl Extend<ExprId>) -> Result<()> {
  push_kind_children(ctx, &ctx.e(id)?.kind, list)
}

/// Appends children when the caller already has the expression kind.
pub(in crate::modules::decompiler) fn push_kind_children(ctx: &Ctx, kind: &ExprKind, list: &mut impl Extend<ExprId>) -> Result<()> {
  match kind {
    ExprKind::Annotation(a) => list.extend(a.par_values.iter().copied()),
    ExprKind::Array(a) => list.extend([a.array, a.index]),
    ExprKind::Assert(a) => list.extend(a.parameters.iter().flatten().copied()),
    ExprKind::Assignment(a) => list.extend([a.left, a.right]),
    ExprKind::Const(_) => {}
    ExprKind::Exit(e) => list.extend(e.value),
    ExprKind::Field(f) => list.extend(f.instance),
    ExprKind::Function(f) => list.extend(f.lst_operands.iter().copied()),
    ExprKind::If(i) => list.extend([i.condition]),
    ExprKind::Invocation(i) => {
      list.extend(i.instance);
      list.extend(i.lst_parameters.iter().copied());
    }
    ExprKind::Monitor(m) => list.extend([m.value]),
    ExprKind::New(n) => {
      if n.new_type.array_dim != 0 {
        list.extend(n.lst_dims.iter().copied());
        list.extend(n.lst_array_elements.iter().copied());
      } else if let Some(c) = n.constructor {
        if let ExprKind::Invocation(inv) = &ctx.e(c)?.kind {
          // should be true only for a lambda expression with a virtual content method
          list.extend(inv.instance);
          list.extend(inv.lst_parameters.iter().copied());
        }
      }
    }
    ExprKind::Pattern(p) => list.extend(p.exprents.iter().copied()),
    ExprKind::Switch(_) => {}
    ExprKind::SwitchHead(s) => list.extend([s.value]),
    ExprKind::Var(_) => {}
    ExprKind::Yield(y) => list.extend([y.content]),
  }
  Ok(())
}

/// `getAllExprents()`: direct children.
pub fn get_all_exprents(ctx: &Ctx, id: ExprId) -> Result<ExprList> {
  let mut list = ExprList::new();
  push_children(ctx, id, &mut list)?;
  Ok(list)
}

fn get_all_exprents_into(ctx: &Ctx, id: ExprId, recursive: bool, list: &mut ExprTree, depth: u32) -> Result<()> {
  if depth > crate::ir::ctx::MAX_DEPTH {
    return Err(DecompError::stack_overflow());
  }
  let start = list.len();
  push_children(ctx, id, list)?;
  let end = list.len();
  if recursive {
    let mut i = end;
    while i > start {
      i -= 1;
      let child = match list.get(i) {
        Some(c) => *c,
        None => continue,
      };
      get_all_exprents_into(ctx, child, true, list, depth + 1)?;
    }
  }
  Ok(())
}

/// `getAllExprents(recursive)`
pub fn get_all_exprents_rec(ctx: &Ctx, id: ExprId, recursive: bool) -> Result<ExprTree> {
  let mut list = ExprTree::new();
  get_all_exprents_into(ctx, id, recursive, &mut list, 0)?;
  Ok(list)
}

/// Appends the same order as `get_all_exprents_self(ctx, id, true)`, including repeated IDs.
pub(in crate::modules::decompiler) fn append_exprent_tree(ctx: &Ctx, id: ExprId, list: &mut ExprTree) -> Result<()> {
  get_all_exprents_into(ctx, id, true, list, 0)?;
  list.push(id);
  Ok(())
}

/// `getAllExprents(recursive, true)`: also includes the expression itself at the end.
pub fn get_all_exprents_self(ctx: &Ctx, id: ExprId, recursive: bool) -> Result<ExprTree> {
  let mut list = get_all_exprents_rec(ctx, id, recursive)?;
  list.push(id);
  Ok(list)
}

/// `getAllVariables()`
pub fn get_all_variables(ctx: &Ctx, id: ExprId) -> Result<HashSet<VarVersionPair>> {
  let mut set = HashSet::new();
  for e in get_all_exprents_self(ctx, id, true)? {
    if let ExprKind::Var(v) = &ctx.e(e)?.kind {
      set.insert(v.var_version_pair());
    }
  }
  Ok(set)
}

/// `containsVar(var)`
pub fn contains_var(ctx: &Ctx, id: ExprId, var: VarVersionPair) -> Result<bool> {
  if let ExprKind::Var(v) = &ctx.e(id)?.kind {
    return Ok(v.var_version_pair() == var);
  }
  let lst = get_all_exprents(ctx, id)?;
  for e in lst.iter().rev() {
    if contains_var(ctx, *e, var)? {
      return Ok(true);
    }
  }
  Ok(false)
}

/// `containsExprent(exprent)` (structural equality, like Java `equals`).
pub fn contains_exprent(ctx: &mut Ctx, id: ExprId, target: ExprId) -> Result<bool> {
  for ex in get_all_exprents_self(ctx, id, true)? {
    if equals(ctx, ex, target)? {
      return Ok(true);
    }
  }
  Ok(false)
}

/// Java object equality of constant values (`Integer.equals`, `Float.equals`, ...).
pub fn const_value_equals(a: &ConstValue, b: &ConstValue) -> bool {
  match (a, b) {
    (ConstValue::None, ConstValue::None) => true,
    (ConstValue::Int(x), ConstValue::Int(y)) => x == y,
    (ConstValue::Long(x), ConstValue::Long(y)) => x == y,
    (ConstValue::Float(x), ConstValue::Float(y)) => x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan()),
    (ConstValue::Double(x), ConstValue::Double(y)) => x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan()),
    (ConstValue::Str(x), ConstValue::Str(y)) => x == y,
    _ => false,
  }
}

fn opt_equals(ctx: &Ctx, a: Option<ExprId>, b: Option<ExprId>) -> Result<bool> {
  match (a, b) {
    (None, None) => Ok(true),
    (Some(x), Some(y)) => equals(ctx, x, y),
    _ => Ok(false),
  }
}

/// `InterpreterUtil.equalLists` over expressions.
pub fn list_equals(ctx: &Ctx, a: &[ExprId], b: &[ExprId]) -> Result<bool> {
  if a.len() != b.len() {
    return Ok(false);
  }
  for (x, y) in a.iter().zip(b.iter()) {
    if !equals(ctx, *x, *y)? {
      return Ok(false);
    }
  }
  Ok(true)
}

/// `Exprent.equals(Object)` (structural, per kind).
pub fn equals(ctx: &Ctx, a: ExprId, b: ExprId) -> Result<bool> {
  if a == b {
    return Ok(true);
  }
  ctx.enter()?;
  let r = equals_inner(ctx, a, b);
  ctx.leave();
  r
}

fn equals_inner(ctx: &Ctx, a: ExprId, b: ExprId) -> Result<bool> {
  match (&ctx.e(a)?.kind, &ctx.e(b)?.kind) {
    (ExprKind::Annotation(x), ExprKind::Annotation(y)) => {
      Ok(x.class_name == y.class_name && x.par_names == y.par_names && list_equals(ctx, &x.par_values, &y.par_values)?)
    }
    (ExprKind::Array(x), ExprKind::Array(y)) => Ok(equals(ctx, x.array, y.array)? && equals(ctx, x.index, y.index)?),
    (ExprKind::Assignment(x), ExprKind::Assignment(y)) => {
      Ok(equals(ctx, x.left, y.left)? && equals(ctx, x.right, y.right)? && x.cond_type == y.cond_type)
    }
    (ExprKind::Const(x), ExprKind::Const(y)) => Ok(x.const_type == y.const_type && const_value_equals(&x.value, &y.value)),
    (ExprKind::Exit(x), ExprKind::Exit(y)) => Ok(x.exit_type == y.exit_type && opt_equals(ctx, x.value, y.value)?),
    (ExprKind::Field(x), ExprKind::Field(y)) => Ok(x.name == y.name
      && x.classname == y.classname
      && x.is_static == y.is_static
      && opt_equals(ctx, x.instance, y.instance)?
      && x.descriptor == y.descriptor),
    (ExprKind::Function(x), ExprKind::Function(y)) => {
      Ok(x.func_type == y.func_type && list_equals(ctx, &x.lst_operands, &y.lst_operands)?)
    }
    (ExprKind::If(x), ExprKind::If(y)) => equals(ctx, x.condition, y.condition),
    (ExprKind::Invocation(x), ExprKind::Invocation(y)) => Ok(x.name == y.name
      && x.classname == y.classname
      && x.is_static == y.is_static
      && opt_equals(ctx, x.instance, y.instance)?
      && x.descriptor == y.descriptor
      && x.functype == y.functype
      && list_equals(ctx, &x.lst_parameters, &y.lst_parameters)?),
    (ExprKind::Monitor(x), ExprKind::Monitor(y)) => Ok(x.mon_type == y.mon_type && equals(ctx, x.value, y.value)?),
    (ExprKind::New(x), ExprKind::New(y)) => Ok(x.new_type == y.new_type
      && list_equals(ctx, &x.lst_dims, &y.lst_dims)?
      && opt_equals(ctx, x.constructor, y.constructor)?
      && x.direct_array_init == y.direct_array_init
      && list_equals(ctx, &x.lst_array_elements, &y.lst_array_elements)?),
    (ExprKind::SwitchHead(x), ExprKind::SwitchHead(y)) => equals(ctx, x.value, y.value),
    (ExprKind::Var(x), ExprKind::Var(y)) => {
      if x.index != y.index || x.version != y.version {
        return Ok(false);
      }
      let ta = super::var::get_var_type(ctx, a)?;
      let tb = super::var::get_var_type(ctx, b)?;
      Ok(ta == tb)
    }
    // Assert, Pattern, Switch and Yield use identity equality
    _ => Ok(false),
  }
}

/// `VarExprent.equalsVersions(o)`
pub fn equals_versions(ctx: &Ctx, a: ExprId, b: ExprId) -> Result<bool> {
  if a == b {
    return Ok(true);
  }
  match (&ctx.e(a)?.kind, &ctx.e(b)?.kind) {
    (ExprKind::Var(x), ExprKind::Var(y)) => Ok(x.index == y.index && x.version == y.version),
    _ => Ok(false),
  }
}

/// `replaceExprent(oldExpr, newExpr)` (identity based).
pub fn replace_exprent(ctx: &mut Ctx, id: ExprId, old: ExprId, new: ExprId) -> Result<()> {
  // NewExprent delegates to its constructor first
  let ctor = match &ctx.e(id)?.kind {
    ExprKind::New(n) => n.constructor,
    _ => None,
  };
  let rep = |x: &mut ExprId| {
    if *x == old {
      *x = new;
    }
  };
  match &mut ctx.em(id)?.kind {
    ExprKind::Annotation(_) | ExprKind::Const(_) | ExprKind::Switch(_) | ExprKind::Var(_) | ExprKind::Pattern(_) => {}
    ExprKind::Array(a) => {
      rep(&mut a.array);
      rep(&mut a.index);
    }
    ExprKind::Assert(a) => {
      for p in a.parameters.iter_mut() {
        if *p == Some(old) {
          *p = Some(new);
        }
      }
    }
    ExprKind::Assignment(a) => {
      rep(&mut a.left);
      rep(&mut a.right);
    }
    ExprKind::Exit(e) => {
      if e.value == Some(old) {
        e.value = Some(new);
      }
    }
    ExprKind::Field(f) => {
      if f.instance == Some(old) {
        f.instance = Some(new);
      }
    }
    ExprKind::Function(f) => f.lst_operands.iter_mut().for_each(rep),
    ExprKind::If(i) => rep(&mut i.condition),
    ExprKind::Invocation(i) => {
      if i.instance == Some(old) {
        i.instance = Some(new);
      }
      i.lst_parameters.iter_mut().for_each(rep);
    }
    ExprKind::Monitor(m) => rep(&mut m.value),
    ExprKind::New(n) => {
      if n.constructor == Some(old) {
        n.constructor = Some(new);
      }
      n.lst_dims.iter_mut().for_each(rep);
      n.lst_array_elements.iter_mut().for_each(rep);
    }
    ExprKind::SwitchHead(s) => rep(&mut s.value),
    ExprKind::Yield(y) => rep(&mut y.content),
  }
  if let Some(c) = ctor {
    // `constructor.replaceExprent(oldExpr, newExpr)` uses the (possibly replaced) constructor
    let current = match &ctx.e(id)?.kind {
      ExprKind::New(n) => n.constructor,
      _ => None,
    };
    let target = current.unwrap_or(c);
    if matches!(ctx.e(target)?.kind, ExprKind::Invocation(_)) {
      replace_exprent(ctx, target, old, new)?;
    }
  }
  Ok(())
}

fn measure(ctx: &Ctx, id: ExprId, values: &mut OffsetSet, depth: u32) -> Result<()> {
  if depth > crate::ir::ctx::MAX_DEPTH {
    return Err(DecompError::stack_overflow());
  }
  let e = ctx.e(id)?;
  let children: Vec<ExprId> = match &e.kind {
    ExprKind::Annotation(a) => a.par_values.clone(),
    ExprKind::Array(a) => vec![a.array, a.index],
    ExprKind::Assert(a) => a.parameters.iter().flatten().copied().collect(),
    ExprKind::Assignment(a) => vec![a.left, a.right],
    ExprKind::Const(_) | ExprKind::Var(_) | ExprKind::Switch(_) => Vec::new(),
    ExprKind::Exit(x) => x.value.into_iter().collect(),
    ExprKind::Field(f) => f.instance.into_iter().collect(),
    ExprKind::Function(f) => f.lst_operands.clone(),
    ExprKind::If(i) => vec![i.condition],
    ExprKind::Invocation(i) => {
      let mut v = i.lst_parameters.clone();
      v.extend(i.instance);
      v
    }
    ExprKind::Monitor(m) => vec![m.value],
    ExprKind::New(n) => {
      let mut v = n.lst_array_elements.clone();
      v.extend(n.lst_dims.iter().copied());
      v.extend(n.constructor);
      v
    }
    ExprKind::Pattern(p) => p.exprents.clone(),
    ExprKind::SwitchHead(s) => {
      let mut v: Vec<ExprId> = s.case_values.iter().flatten().flatten().copied().collect();
      v.push(s.value);
      v
    }
    ExprKind::Yield(y) => vec![y.content],
  };
  for c in children {
    measure(ctx, c, values, depth + 1)?;
  }
  if let Some(b) = &ctx.e(id)?.bytecode {
    values.extend(b.iter().copied());
  }
  Ok(())
}

/// `getBytecodeRange(values)`
pub fn get_bytecode_range(ctx: &Ctx, id: ExprId, values: &mut OffsetSet) -> Result<()> {
  measure(ctx, id, values, 0)
}

/// `Exprent.copy()`
pub fn copy(ctx: &mut Ctx, id: ExprId) -> Result<ExprId> {
  ctx.enter()?;
  let r = copy_inner(ctx, id);
  ctx.leave();
  let copy = r?;
  // subclasses that override copy()
  match ctx.e(id)?.ext.clone() {
    Some(ext) => ext.copied(ctx, id, copy),
    None => Ok(copy),
  }
}

/// `DecHelper.copyExprentList(lst)`
pub fn copy_list(ctx: &mut Ctx, lst: &[ExprId]) -> Result<Vec<ExprId>> {
  let mut res = Vec::with_capacity(lst.len());
  for e in lst {
    res.push(copy(ctx, *e)?);
  }
  Ok(res)
}

fn copy_opt(ctx: &mut Ctx, e: Option<ExprId>) -> Result<Option<ExprId>> {
  match e {
    Some(x) => Ok(Some(copy(ctx, x)?)),
    None => Ok(None),
  }
}

fn copy_inner(ctx: &mut Ctx, id: ExprId) -> Result<ExprId> {
  // one copy of the source, whose parts are moved into the new expression
  let Exprent { bytecode, kind, .. } = ctx.e(id)?.clone();
  let bc = bytecode.as_ref();
  match kind {
    ExprKind::Annotation(a) => {
      let vals = copy_list(ctx, &a.par_values)?;
      Ok(cons::new_annotation(ctx, &a.class_name, a.par_names, vals))
    }
    ExprKind::Array(a) => {
      let array = copy(ctx, a.array)?;
      let index = copy(ctx, a.index)?;
      Ok(cons::new_array(ctx, array, index, a.hard_type, bc))
    }
    // the Java implementation shares the parameters
    ExprKind::Assert(a) => Ok(cons::new_assert(ctx, a.parameters)),
    ExprKind::Assignment(a) => {
      let left = copy(ctx, a.left)?;
      let right = copy(ctx, a.right)?;
      Ok(cons::new_assignment(ctx, left, right, a.cond_type, bc))
    }
    ExprKind::Const(c) => cons::new_const_condy(ctx, c.const_type, c.value, bc, c.was_condy),
    ExprKind::Exit(e) => {
      let value = copy_opt(ctx, e.value)?;
      cons::new_exit(ctx, e.exit_type, value, e.ret_type, bc, e.method_descriptor)
    }
    ExprKind::Field(f) => {
      let instance = copy_opt(ctx, f.instance)?;
      Ok(cons::new_field_full(ctx, &f.name, &f.classname, f.is_static, instance, f.descriptor, bc, f.force_qualified, f.was_condy))
    }
    ExprKind::Function(f) => {
      let ops = copy_list(ctx, &f.lst_operands)?;
      let n = cons::new_function(ctx, f.func_type, ops, bc);
      if let Some(nf) = ctx.em(n)?.as_function_mut() {
        nf.implicit_type = f.implicit_type;
      }
      Ok(n)
    }
    ExprKind::If(i) => {
      let cond = copy(ctx, i.condition)?;
      Ok(cons::new_if(ctx, cond, bc))
    }
    ExprKind::Invocation(inv) => copy_invocation(ctx, *inv, bc),
    ExprKind::Monitor(m) => {
      let value = copy(ctx, m.value)?;
      Ok(cons::new_monitor(ctx, m.mon_type, value, bc))
    }
    ExprKind::New(n) => {
      let dims = copy_list(ctx, &n.lst_dims)?;
      let ret = cons::new_new(ctx, n.new_type, dims, bc)?;
      let ctor = copy_opt(ctx, n.constructor)?;
      let elems = copy_list(ctx, &n.lst_array_elements)?;
      if let Some(ne) = ctx.em(ret)?.as_new_mut() {
        ne.constructor = ctor;
        ne.lst_array_elements = elems;
        ne.direct_array_init = n.direct_array_init;
        ne.anonymous = n.anonymous;
        ne.enum_const = n.enum_const;
      }
      Ok(ret)
    }
    ExprKind::Pattern(p) => {
      let exprs = copy_list(ctx, &p.exprents)?;
      cons::new_pattern(ctx, p.data, p.var_type, exprs)
    }
    ExprKind::Switch(s) => Ok(cons::new_switch(ctx, s.backing, s.type_, s.fallthrough, s.standalone)),
    ExprKind::SwitchHead(s) => {
      let value = copy(ctx, s.value)?;
      let n = cons::new_switch_head(ctx, value, bc);
      let case_values = super::switch_head::case_values(ctx, id)?;
      if let Some(sh) = ctx.em(n)?.as_switch_head_mut() {
        sh.case_values = case_values;
      }
      Ok(n)
    }
    ExprKind::Var(v) => {
      let var_type = super::var::get_var_type(ctx, id)?;
      let n = cons::new_var(ctx, v.index, Some(var_type), v.processor, bc);
      if let Some(nv) = ctx.em(n)?.as_var_mut() {
        nv.definition = v.definition;
        nv.version = v.version;
        nv.class_def = v.class_def;
        nv.stack = v.stack;
      }
      super::var::set_lvt_shared(ctx, n, v.lvt)?;
      if let Some(nv) = ctx.em(n)?.as_var_mut() {
        nv.is_effectively_final = v.is_effectively_final;
        nv.is_catch_temp_var = v.is_catch_temp_var;
      }
      Ok(n)
    }
    ExprKind::Yield(y) => {
      let content = copy(ctx, y.content)?;
      Ok(cons::new_yield(ctx, content, y.ret_type))
    }
  }
}

/// `new InvocationExprent(InvocationExprent expr)` (copy constructor), from a copy of the source.
fn copy_invocation(ctx: &mut Ctx, expr: InvocationExprent, bytecode: Option<&OffsetSet>) -> Result<ExprId> {
  let mut inv = InvocationExprent::empty();
  inv.name = expr.name;
  inv.classname = expr.classname;
  inv.is_static = expr.is_static;
  inv.can_ignore_boxing = expr.can_ignore_boxing;
  inv.functype = expr.functype;
  inv.instance = copy_opt(ctx, expr.instance)?;
  inv.invocation_type = expr.invocation_type;
  inv.invoke_dynamic_class_suffix = expr.invoke_dynamic_class_suffix;
  inv.string_descriptor = expr.string_descriptor;
  inv.descriptor = expr.descriptor;
  inv.lst_parameters = copy_list(ctx, &expr.lst_parameters)?;
  inv.bootstrap_method = expr.bootstrap_method;
  inv.bootstrap_arguments = expr.bootstrap_arguments;
  inv.is_synthetic_null_check = expr.is_synthetic_null_check;
  inv.was_lazy_condy = expr.was_lazy_condy;

  if inv.invocation_type == InvocationType::Dynamic && !inv.is_static && inv.instance.is_some() && !inv.lst_parameters.is_empty() {
    // method reference, instance and first param are expected to be the same var object
    inv.instance = inv.lst_parameters.first().copied();
  }

  Ok(cons::add_invocation(ctx, inv, bytecode))
}

/// `getExprentUse()`
pub fn get_exprent_use(ctx: &Ctx, id: ExprId) -> Result<i32> {
  Ok(match &ctx.e(id)?.kind {
    ExprKind::Array(a) => get_exprent_use(ctx, a.array)? & get_exprent_use(ctx, a.index)? & MULTIPLE_USES,
    ExprKind::Const(_) | ExprKind::Var(_) => MULTIPLE_USES | SIDE_EFFECTS_FREE,
    ExprKind::Field(f) => match f.instance {
      None => MULTIPLE_USES,
      Some(i) => get_exprent_use(ctx, i)? & MULTIPLE_USES,
    },
    ExprKind::Function(f) => {
      if f.func_type >= FunctionType::Imm && f.func_type <= FunctionType::Ppi {
        0
      } else {
        let mut ret = MULTIPLE_USES | SIDE_EFFECTS_FREE;
        for e in &f.lst_operands {
          ret &= get_exprent_use(ctx, *e)?;
        }
        ret
      }
    }
    _ => 0,
  })
}

/// `setInvocationInstance()`
pub fn set_invocation_instance(ctx: &mut Ctx, id: ExprId) -> Result<()> {
  let target = match &ctx.e(id)?.kind {
    ExprKind::Function(f) if f.func_type == FunctionType::Cast => f.lst_operands.first().copied(),
    ExprKind::New(n) => n.constructor,
    ExprKind::Invocation(_) => {
      if let Some(i) = ctx.em(id)?.as_invocation_mut() {
        i.is_invocation_instance = true;
      }
      return Ok(());
    }
    _ => None,
  };
  if let Some(t) = target {
    set_invocation_instance(ctx, t)?;
  }
  Ok(())
}

/// `setIsQualifier()`
pub fn set_is_qualifier(ctx: &mut Ctx, id: ExprId) -> Result<()> {
  let target = match &mut ctx.em(id)?.kind {
    ExprKind::Field(f) => {
      f.is_qualifier = true;
      None
    }
    ExprKind::Invocation(i) => {
      i.is_qualifier = true;
      None
    }
    ExprKind::Function(f) if f.func_type == FunctionType::Cast && !f.needs_cast => f.lst_operands.first().copied(),
    _ => None,
  };
  if let Some(t) = target {
    set_is_qualifier(ctx, t)?;
  }
  Ok(())
}
