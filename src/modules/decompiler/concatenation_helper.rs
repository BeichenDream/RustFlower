//! Port of `ConcatenationHelper`: rebuilds string concatenations from `StringBuilder`
//! chains and `makeConcatWithConstants` invocations.

use crate::code::code_constants::CONSTANT_STRING;
use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId};
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{ops, ExprKind, FunctionType};
use crate::structs::consts::{ConstValue, PooledConstant};
use crate::structs::gen::var_type::{CodeType, VarType, VARTYPE_OBJECT, VARTYPE_STRING};
use crate::util::depth;
use crate::util::OffsetSet;

const BUILDER_CLASS: &str = "java/lang/StringBuilder";
const BUFFER_CLASS: &str = "java/lang/StringBuffer";
const STRING_CLASS: &str = "java/lang/String";

// See StringConcatFactory in jdk sources
const TAG_ARG: char = '\u{1}';
const TAG_CONST: char = '\u{2}';

/// `simplifyStringConcat(stat)`
pub fn simplify_string_concat(ctx: &mut Ctx, stat: StatId) -> Result<()> {
  let _g = depth::guard()?;
  for s in ctx.stats_of(stat)? {
    simplify_string_concat(ctx, s)?;
  }

  if ctx.s(stat)?.exprents.is_some() {
    let root = ctx.get_top_parent(stat)?;
    let mut i = 0usize;
    while i < ctx.s(stat)?.exprents.as_ref().map(|e| e.len()).unwrap_or(0) {
      let e = *ctx.s(stat)?.exprents.as_ref().and_then(|l| l.get(i)).ok_or_else(|| DecompError::index("expression"))?;
      if let Some(ret) = simplify_string_concat_expr(ctx, root, e)? {
        if let Some(slot) = ctx.sm(stat)?.exprents.as_mut().and_then(|l| l.get_mut(i)) {
          *slot = ret;
        }
      }
      i += 1;
    }
  }
  Ok(())
}

fn simplify_string_concat_expr(ctx: &mut Ctx, root: StatId, exprent: ExprId) -> Result<Option<ExprId>> {
  let _g = depth::guard()?;
  for cexp in ops::get_all_exprents(ctx, exprent)? {
    if let Some(ret) = simplify_string_concat_expr(ctx, root, cexp)? {
      ops::replace_exprent(ctx, exprent, cexp, ret)?;
      let bc = ctx.e(cexp)?.bytecode.clone();
      ctx.em(ret)?.add_bytecode_offsets(bc.as_ref());
    }
  }

  if ctx.e(exprent)?.as_invocation().is_some() {
    let ret = contract_string_concat(ctx, root, exprent)?;
    if !ops::equals(ctx, exprent, ret)? {
      return Ok(Some(ret));
    }
  }
  Ok(None)
}

fn new_string_const(ctx: &mut Ctx, s: &str, bc: Option<&OffsetSet>) -> Result<ExprId> {
  cons::new_const(ctx, VARTYPE_STRING, ConstValue::str(s.to_string()), bc)
}

/// `contractStringConcat(root, expr)`
pub fn contract_string_concat(ctx: &mut Ctx, root: StatId, expr: ExprId) -> Result<ExprId> {
  let mut expr_tmp: Option<ExprId> = None;
  let mut cltype: Option<VarType> = None;
  let expr_bc = ctx.e(expr)?.bytecode.clone();

  // first quick test
  if let Some(iex) = ctx.e(expr)?.as_invocation().cloned() {
    if iex.name == "toString" {
      if iex.classname == BUILDER_CLASS {
        cltype = Some(VarType::new(CodeType::Object, 0, Some(BUILDER_CLASS)));
      } else if iex.classname == BUFFER_CLASS {
        cltype = Some(VarType::new(CodeType::Object, 0, Some(BUFFER_CLASS)));
      }
      if cltype.is_some() {
        expr_tmp = iex.instance;
      }
    } else if iex.name == "makeConcatWithConstants" || iex.name == "makeConcat" {
      // java 9 style
      let mut parameters = extract_parameters(ctx, root, iex.bootstrap_arguments.as_deref(), expr)?;

      // Check if we need to add an empty string to the param list to convert from objects or primitives to strings.
      let mut add_empty_string = true;
      for p in parameters.iter().take(2) {
        // If we hit a string, we know that we don't need to add an empty string to the list, so quit processing.
        if get_expr_type(ctx, *p)? == VARTYPE_STRING {
          add_empty_string = false;
          break;
        }
      }

      // If we need to add an empty string to the param list, do so here
      if add_empty_string || parameters.len() == 1 {
        // Make single variable concat nicer by appending the string at the end
        let index = if parameters.len() == 1 { 1 } else { 0 };
        let c = new_string_const(ctx, "", expr_bc.as_ref())?;
        if index > parameters.len() {
          return Err(DecompError::index("Index out of bounds"));
        }
        parameters.insert(index, c);
      }

      if parameters.len() >= 2 {
        return create_concat_exprent(ctx, &parameters, expr_bc.as_ref());
      }
    }
  }

  let (mut expr_tmp, cltype) = match (expr_tmp, cltype) {
    (Some(e), Some(t)) => (e, t),
    _ => return Ok(expr),
  };

  // iterate in depth, collecting possible operands
  let mut lst_operands: Vec<ExprId> = Vec::new();

  let mut guard = 0usize;
  loop {
    let mut found = 0;

    match &ctx.e(expr_tmp)?.kind {
      ExprKind::Invocation(iex) => {
        if is_append_concat(iex, &cltype) {
          lst_operands.insert(0, iex.param(0)?);
          match iex.instance {
            Some(i) => expr_tmp = i,
            None => return Err(DecompError::null("append without instance")),
          }
          found = 1;
        }
      }
      ExprKind::New(nex)
        if is_new_concat(ctx, nex, &cltype)? => {
          let ctor = nex.constructor.ok_or_else(|| DecompError::null("constructor"))?;
          let inv = ctx.e(ctor)?.as_invocation().ok_or_else(|| DecompError::class_cast("constructor is not an invocation"))?;
          if inv.descriptor.params.len() == 1 {
            lst_operands.insert(0, inv.param(0)?);
          }
          found = 2;
        }
      _ => {}
    }

    if found == 0 {
      return Ok(expr);
    } else if found == 2 {
      break;
    }
    guard += 1;
    if guard > 10_000_000 {
      return Err(DecompError::illegal_state("cyclic concatenation chain"));
    }
  }

  let mut first2str = 0;
  for (index, op) in lst_operands.iter().take(2).enumerate() {
    if get_expr_type(ctx, *op)? == VARTYPE_STRING {
      first2str |= (index + 1) as i32;
    }
  }

  if first2str == 0 {
    let c = new_string_const(ctx, "", expr_bc.as_ref())?;
    lst_operands.insert(0, c);
  }

  // remove redundant String.valueOf
  for i in 0..lst_operands.len() {
    let cur = *lst_operands.get(i).ok_or_else(|| DecompError::index("operand"))?;
    let rep = remove_string_value_of(ctx, cur)?;

    let mut ok = i > 1;
    if !ok {
      let isstr = get_expr_type(ctx, rep)? == VARTYPE_STRING;
      ok = isstr || first2str != (i as i32) + 1;

      if i == 0 {
        first2str &= 2;
      }
    }

    if ok {
      if let Some(slot) = lst_operands.get_mut(i) {
        *slot = rep;
      }
    }
  }
  create_concat_exprent(ctx, &lst_operands, expr_bc.as_ref())
}

fn create_concat_exprent(ctx: &mut Ctx, lst_operands: &[ExprId], bytecode: Option<&OffsetSet>) -> Result<ExprId> {
  // build exprent to return
  let mut func = *lst_operands.first().ok_or_else(|| DecompError::index("Index 0 out of bounds for length 0"))?;

  for oper in lst_operands.iter().skip(1) {
    let tmp = cons::new_function(ctx, FunctionType::StrConcat, vec![func, *oper], bytecode);
    // Try to pick the non-string type. One is guaranteed to be string.
    let ft = get_expr_type(ctx, func)?;
    let implicit = if ft == VARTYPE_STRING { get_expr_type(ctx, *oper)? } else { ft };
    if let Some(f) = ctx.em(tmp)?.as_function_mut() {
      f.implicit_type = Some(implicit);
    }
    func = tmp;
  }
  Ok(func)
}

fn extract_parameters(ctx: &mut Ctx, root: StatId, bootstrap_arguments: Option<&[Option<PooledConstant>]>, expr: ExprId) -> Result<Vec<ExprId>> {
  // Remove unnecessary String.valueOf() calls to resolve Vineflower#151
  let params = ctx.e(expr)?.as_invocation().map(|i| i.lst_parameters.clone()).unwrap_or_default();
  let mut replaced = Vec::with_capacity(params.len());
  for p in params {
    replaced.push(remove_string_value_of(ctx, p)?);
  }
  if let Some(inv) = ctx.em(expr)?.as_invocation_mut() {
    inv.lst_parameters = replaced.clone();
  }
  let parameters = replaced;
  let bc = ctx.e(expr)?.bytecode.clone();

  if let Some(args) = bootstrap_arguments {
    let mut recipe: Option<String> = None;
    match args.first() {
      Some(Some(PooledConstant::Primitive(p))) if p.type_ == CONSTANT_STRING => recipe = Some(p.get_string().to_string()),
      Some(_) => {}
      None => {
        // makeConcat has no recipe, need to fake it (see StringConcatFactory#makeConcat)
        recipe = Some(TAG_ARG.to_string().repeat(parameters.len()));
      }
    }

    if let Some(recipe) = recipe {
      let mut res = Vec::new();
      let mut acc = String::new();
      let mut parameter_id = 0usize;
      for c in recipe.chars() {
        if c == TAG_CONST || c == TAG_ARG {
          // Detected a special tag, flush all accumulated characters as a constant first:
          if !acc.is_empty() {
            res.push(new_string_const(ctx, &acc, bc.as_ref())?);
            acc.clear();
          }

          if c == TAG_ARG {
            match parameters.get(parameter_id) {
              None => {
                ctx.root_add_comment(root, "$VF: Could not fully resugar string concatentation!", false)?;
                continue;
              }
              Some(p) => {
                res.push(*p);
                parameter_id += 1;
              }
            }
          }
        } else {
          // Not a special characters, this is a constant embedded into the recipe itself.
          acc.push(c);
        }
      }

      // Flush the remaining characters as constant:
      if !acc.is_empty() {
        res.push(new_string_const(ctx, &acc, bc.as_ref())?);
      }
      return Ok(res);
    }
  }

  Ok(parameters)
}

fn is_append_concat(expr: &crate::modules::decompiler::exps::InvocationExprent, cltype: &VarType) -> bool {
  if expr.name == "append" {
    let md = &expr.descriptor;
    if md.ret == *cltype && md.params.len() == 1 {
      if let Some(param) = md.params.first() {
        return match param.type_ {
          CodeType::Object => *param == VARTYPE_STRING || *param == VARTYPE_OBJECT,
          CodeType::Boolean | CodeType::Char | CodeType::Double | CodeType::Float | CodeType::Int | CodeType::Long => true,
          _ => false,
        };
      }
    }
  }
  false
}

fn is_new_concat(ctx: &Ctx, expr: &crate::modules::decompiler::exps::NewExprent, cltype: &VarType) -> Result<bool> {
  if expr.new_type == *cltype {
    let ctor = expr.constructor.ok_or_else(|| DecompError::null("new expression without constructor"))?;
    let params = &ctx.e(ctor)?.as_invocation().ok_or_else(|| DecompError::class_cast("constructor is not an invocation"))?.descriptor.params;
    return Ok(params.is_empty() || (params.len() == 1 && params.first() == Some(&VARTYPE_STRING)));
  }
  Ok(false)
}

fn remove_string_value_of(ctx: &Ctx, exprent: ExprId) -> Result<ExprId> {
  if let Some(iex) = ctx.e(exprent)?.as_invocation() {
    if iex.name == "valueOf" && iex.classname == STRING_CLASS {
      let md = &iex.descriptor;
      if md.params.len() == 1 {
        if let Some(param) = md.params.first() {
          let ok = match param.type_ {
            CodeType::Object => *param == VARTYPE_OBJECT,
            CodeType::Boolean | CodeType::Char | CodeType::Double | CodeType::Float | CodeType::Int | CodeType::Long => true,
            _ => false,
          };
          if ok {
            return iex.param(0);
          }
        }
      }
    }
  }
  Ok(exprent)
}
