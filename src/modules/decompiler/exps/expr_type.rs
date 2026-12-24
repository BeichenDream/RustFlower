//! `Exprent.getExprType()` for all expression kinds.

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::modules::decompiler::exps::{var, ExprKind, FunctionType};
use crate::structs::gen::var_type::{CodeType, VarType, VARTYPE_BOOLEAN, VARTYPE_DOUBLE, VARTYPE_FLOAT, VARTYPE_INT, VARTYPE_LONG, VARTYPE_NULL, VARTYPE_VOID};
use crate::util::depth;

/// `FunctionExprent.getMaxVarType(arr)`
pub fn get_max_var_type(arr: &[&VarType]) -> VarType {
  const TYPE_PRIMITIVES: [(CodeType, VarType); 3] =
    [(CodeType::Double, VARTYPE_DOUBLE), (CodeType::Float, VARTYPE_FLOAT), (CodeType::Long, VARTYPE_LONG)];
  for (t, v) in TYPE_PRIMITIVES {
    for an in arr {
      if an.type_ == t {
        return v;
      }
    }
  }
  VARTYPE_INT
}

/// `getExprType()`
pub fn get_expr_type(ctx: &Ctx, id: ExprId) -> Result<VarType> {
  let _g = depth::guard()?;
  if let Some(ext) = &ctx.e(id)?.ext {
    if let Some(t) = ext.expr_type(ctx, id)? {
      return Ok(t);
    }
  }
  base_expr_type(ctx, id)
}

/// `super.getExprType()` of an expression subclass.
pub fn base_expr_type(ctx: &Ctx, id: ExprId) -> Result<VarType> {
  let e = ctx.e(id)?;
  match &e.kind {
    ExprKind::Array(a) => {
      let expr_type = get_expr_type(ctx, a.array)?;
      if expr_type == VARTYPE_NULL {
        Ok(a.hard_type.clone())
      } else {
        Ok(expr_type.decrease_array_dim())
      }
    }
    ExprKind::Assignment(a) => {
      // join the types on the lattice
      let left = get_expr_type(ctx, a.left)?;
      let right = get_expr_type(ctx, a.right)?;
      // No possible result? Return the left's type.
      Ok(VarType::join(&left, &right).unwrap_or(left))
    }
    ExprKind::Const(c) => Ok(c.const_type.clone()),
    ExprKind::Field(f) => Ok(f.descriptor.type_.clone()),
    ExprKind::Function(f) => function_type(ctx, f.func_type, &f.lst_operands, f.implicit_type.as_ref()),
    ExprKind::Invocation(i) => Ok(i.descriptor.ret.clone()),
    ExprKind::New(n) => {
      if n.anonymous {
        let node = ctx
          .class_node(n.new_type.val())
          .ok_or_else(|| DecompError::null(format!("class node {} not found", n.new_type.val())))?;
        ctx
          .node(node)?
          .anonymous_class_type
          .clone()
          .ok_or_else(|| DecompError::null(format!("anonymous class type of {} not set", n.new_type.val())))
      } else {
        Ok(n.new_type.clone())
      }
    }
    ExprKind::Pattern(p) => Ok(p.var_type.clone()),
    ExprKind::Switch(s) => Ok(s.type_.clone()),
    ExprKind::SwitchHead(s) => get_expr_type(ctx, s.value),
    ExprKind::Var(_) => var::get_var_type(ctx, id),
    ExprKind::Yield(y) => Ok(y.ret_type.clone()),
    ExprKind::Annotation(_) | ExprKind::Assert(_) | ExprKind::Exit(_) | ExprKind::If(_) | ExprKind::Monitor(_) => Ok(VARTYPE_VOID),
  }
}

fn operand(lst: &[ExprId], i: usize) -> Result<ExprId> {
  lst.get(i).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i, lst.len())))
}

/// `FunctionExprent.getExprType()`
fn function_type(ctx: &Ctx, func_type: FunctionType, lst_operands: &[ExprId], implicit_type: Option<&VarType>) -> Result<VarType> {
  if let Some(t) = func_type.static_type() {
    return Ok(t);
  }

  use FunctionType::*;
  match func_type {
    Imm | Mmi | Ipp | Ppi => implicit_type.cloned().ok_or_else(|| DecompError::null("increment without implicit type")),
    Shl | Shr | Ushr | BitNot | Neg => {
      let t = get_expr_type(ctx, operand(lst_operands, 0)?)?;
      Ok(get_max_var_type(&[&t]))
    }
    Add | Sub | Mul | Div | Rem => {
      let t1 = get_expr_type(ctx, operand(lst_operands, 0)?)?;
      let t2 = get_expr_type(ctx, operand(lst_operands, 1)?)?;
      Ok(get_max_var_type(&[&t1, &t2]))
    }
    And | Or | Xor => {
      let type1 = get_expr_type(ctx, operand(lst_operands, 0)?)?;
      let type2 = get_expr_type(ctx, operand(lst_operands, 1)?)?;
      if type1.type_ == CodeType::Boolean && type2.type_ == CodeType::Boolean {
        Ok(VARTYPE_BOOLEAN)
      } else {
        Ok(get_max_var_type(&[&type1, &type2]))
      }
    }
    Cast => get_expr_type(ctx, operand(lst_operands, 1)?),
    Ternary => {
      let param1 = operand(lst_operands, 1)?;
      let param2 = operand(lst_operands, 2)?;
      let t1 = get_expr_type(ctx, param1)?;
      let t2 = get_expr_type(ctx, param2)?;
      let supertype = VarType::join(&t1, &t2).ok_or_else(|| DecompError::illegal_state("No common supertype for ternary expression"))?;

      if ctx.e(param1)?.is_const()
        && ctx.e(param2)?.is_const()
        && supertype.type_ != CodeType::Boolean
        && VARTYPE_INT.higher_equal_in_lattice_than(&supertype)
      {
        Ok(VARTYPE_INT)
      } else {
        Ok(supertype)
      }
    }
    Other => Err(DecompError::runtime("cannot infer the type of a plugin-only function")),
    _ => Err(DecompError::illegal_state(format!("No type for funcType={:?}", func_type))),
  }
}
