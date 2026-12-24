//! `CheckTypesResult` and the `checkExprTypeBounds()` methods of the expressions.

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{helpers, switch_head, ExitType, ExprKind, FunctionType, PatternData};
use crate::structs::gen::var_type::{self as vt, CodeType, VarType, VARTYPE_BOOLEAN, VARTYPE_BYTECHAR, VARTYPE_INT, VARTYPE_STRING};

/// `CheckTypesResult`
#[derive(Debug, Clone, Default)]
pub struct CheckTypesResult {
  pub upper_bounds: Vec<(ExprId, VarType)>,
  pub lower_bounds: Vec<(ExprId, VarType)>,
}

impl CheckTypesResult {
  pub fn add_upper(&mut self, e: ExprId, t: VarType) {
    self.upper_bounds.push((e, t));
  }

  pub fn add_lower(&mut self, e: ExprId, t: VarType) {
    self.lower_bounds.push((e, t));
  }
}

fn op(lst: &[ExprId], i: usize) -> Result<ExprId> {
  lst.get(i).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i, lst.len())))
}

fn required(t: Option<VarType>) -> Result<VarType> {
  t.ok_or_else(|| DecompError::null("Null not expected here"))
}

/// `Exprent.checkExprTypeBounds()`
pub fn check_expr_type_bounds(ctx: &Ctx, id: ExprId) -> Result<Option<CheckTypesResult>> {
  let e = ctx.e(id)?;
  let mut result = CheckTypesResult::default();
  match &e.kind {
    ExprKind::Array(a) => {
      result.add_lower(a.index, VARTYPE_BYTECHAR);
      result.add_upper(a.index, VARTYPE_INT);
    }
    ExprKind::Assignment(a) => {
      let type_left = get_expr_type(ctx, a.left)?;
      let mut type_right = get_expr_type(ctx, a.right)?;

      if type_left.type_family.is_greater(type_right.type_family) {
        result.add_lower(a.right, VarType::find_family_bottom(type_left.type_family));
      } else if type_left.type_family.is_lesser(type_right.type_family) {
        result.add_lower(a.left, type_right);
      } else {
        // Ternaries with constants always return int, but our own type might be more restrictive (e.g., byte v = (byte) b ? 0 : 1).
        if ctx.e(a.right)?.is_function_type(FunctionType::Ternary) && type_right == VARTYPE_INT {
          type_right = VARTYPE_BYTECHAR;
        }
        result.add_lower(a.left, required(VarType::join(&type_left, &type_right))?);
      }
    }
    ExprKind::Exit(x) => {
      if x.exit_type == ExitType::Return && x.ret_type.type_ != CodeType::Void {
        let value = x.value.ok_or_else(|| DecompError::null("Null not expected here"))?;
        result.add_lower(value, VarType::find_family_bottom(x.ret_type.type_family));
        result.add_upper(value, x.ret_type.clone());
      }
    }
    ExprKind::Function(f) => {
      let lst = &f.lst_operands;
      let param1 = op(lst, 0)?;
      let type1 = get_expr_type(ctx, param1)?;
      let (param2, type2) = if lst.len() > 1 {
        let p2 = op(lst, 1)?;
        (Some(p2), Some(get_expr_type(ctx, p2)?))
      } else {
        (None, None)
      };
      let p2 = || param2.ok_or_else(|| DecompError::index("Index 1 out of bounds"));
      let t2 = || type2.clone().ok_or_else(|| DecompError::null("missing second operand type"));

      use FunctionType::*;
      match f.func_type {
        Ternary => {
          let supertype = get_expr_type(ctx, id)?;
          result.add_lower(param1, VARTYPE_BOOLEAN);
          result.add_upper(param1, VARTYPE_BOOLEAN);

          let p3 = op(lst, 2)?;
          result.add_lower(p2()?, VarType::find_family_bottom(supertype.type_family));
          result.add_lower(p3, VarType::find_family_bottom(supertype.type_family));
          result.add_upper(p2()?, supertype.clone());
          result.add_upper(p3, supertype);
        }
        I2L | I2F | I2D | I2B | I2C | I2S => {
          result.add_lower(param1, VARTYPE_BYTECHAR);
          result.add_upper(param1, VARTYPE_INT);
        }
        Imm | Ipp | Mmi | Ppi => {
          let it = required(f.implicit_type.clone())?;
          result.add_lower(param1, it.clone());
          result.add_upper(param1, it);
        }
        Add | Sub | Mul | Div | Rem | Shl | Shr | Ushr | Lt | Ge | Gt | Le => {
          result.add_lower(p2()?, VARTYPE_BYTECHAR);
          result.add_lower(param1, VARTYPE_BYTECHAR);
        }
        BitNot | Neg => {
          result.add_lower(param1, VARTYPE_BYTECHAR);
        }
        And | Or | Xor | Eq | Ne => {
          let type2 = t2()?;
          let param2 = p2()?;
          if type1.type_ == CodeType::Boolean {
            if type2.higher_in_lattice_than(&type1) {
              result.add_lower(param1, VARTYPE_BYTECHAR);
            } else {
              // both are booleans
              let param1_false_boolean = ctx.e(param1)?.is_const() && !helpers::has_boolean_value(ctx, param1)?;
              let param2_false_boolean = ctx.e(param2)?.is_const() && !helpers::has_boolean_value(ctx, param2)?;

              if param1_false_boolean || param2_false_boolean {
                result.add_lower(param1, VARTYPE_BYTECHAR);
                result.add_lower(param2, VARTYPE_BYTECHAR);
              }
            }
          } else if type2.type_ == CodeType::Boolean && type1.higher_in_lattice_than(&type2) {
            result.add_lower(param2, VARTYPE_BYTECHAR);
          }
        }
        Instanceof => {
          if lst.len() > 2 {
            let p3 = op(lst, 2)?;
            if ctx.e(p3)?.is_var() {
              // pattern matching instanceof: the type of the defined var must be the type being tested
              result.add_lower(p3, get_expr_type(ctx, op(lst, 1)?)?);
            }
          }
        }
        StrConcat => {
          let t = f.implicit_type.clone().unwrap_or(VARTYPE_STRING);
          // Inform children of the type of string concat that we are
          if type1.type_family == t.type_family {
            result.add_lower(param1, t.clone());
          }
          if t2()?.type_family == t.type_family {
            result.add_lower(p2()?, t);
          }
        }
        Cast => {
          let type2 = t2()?;
          result.add_lower(param1, VarType::find_family_bottom(type2.type_family));
          result.add_upper(param1, type2);
        }
        Other => return Err(DecompError::runtime("cannot check the operand types of a plugin-only function")),
        _ => {}
      }
    }
    ExprKind::Invocation(inv) => {
      if let Some(instance) = inv.instance {
        let it = get_expr_type(ctx, instance)?;
        result.add_lower(instance, VarType::find_family_bottom(it.type_family));
        result.add_upper(instance, it);
      }

      for (i, parameter) in inv.lst_parameters.iter().enumerate() {
        let left_type = inv
          .descriptor
          .params
          .get(i)
          .cloned()
          .ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", i, inv.descriptor.params.len())))?;
        result.add_lower(*parameter, VarType::find_family_bottom(left_type.type_family));
        result.add_upper(*parameter, left_type);
      }
    }
    ExprKind::New(n) => {
      if n.new_type.array_dim != 0 {
        for dim in &n.lst_dims {
          result.add_lower(*dim, VARTYPE_BYTECHAR);
          result.add_upper(*dim, VARTYPE_INT);
        }

        if n.new_type.array_dim == 1 {
          let left_type = n.new_type.decrease_array_dim();
          for element in &n.lst_array_elements {
            result.add_lower(*element, VarType::find_family_bottom(left_type.type_family));
            result.add_upper(*element, left_type.clone());
          }
        }
      } else if let Some(c) = n.constructor {
        return check_expr_type_bounds(ctx, c);
      }
    }
    ExprKind::Pattern(p) => {
      let PatternData::Record(cl) = &p.data;
      let components = cl.get_record_components().ok_or_else(|| DecompError::illegal_state("Assertion failed: Must not be null!"))?;
      if components.len() != p.exprents.len() {
        return Err(DecompError::illegal_state("Assertion failed: Record component size and expr list size must be equal!"));
      }
      // The type lower bound must be at least the type of the record. However, we might have found a stronger lower bound, use that instead in that case.
      for (i, e) in p.exprents.iter().enumerate() {
        match p.bound_types.get(i).cloned().flatten() {
          Some(t) => result.add_lower(*e, t),
          None => {
            let comp = components.get(i).ok_or_else(|| DecompError::index("record component"))?;
            result.add_lower(*e, VarType::from_signature(&comp.descriptor)?);
          }
        }
      }
    }
    ExprKind::SwitchHead(s) => {
      // TODO: this surely can't be right with switch on enum and string?
      result.add_lower(s.value, VARTYPE_BYTECHAR);
      result.add_upper(s.value, VARTYPE_INT);

      let mut val_type = Some(get_expr_type(ctx, s.value)?);
      for lst in switch_head::case_values(ctx, id)? {
        for expr in lst.into_iter().flatten() {
          let case_type = match ctx.e(expr)?.as_function() {
            Some(f) if f.lst_operands.len() == 3 => get_expr_type(ctx, op(&f.lst_operands, 1)?)?,
            _ => get_expr_type(ctx, expr)?,
          };
          if Some(&case_type) != val_type.as_ref() {
            let vt_ = match &val_type {
              Some(v) => v.clone(),
              None => return Err(DecompError::illegal_state("Invalid switch case set")),
            };
            // allow coercion of primitive -> boxes [see TestSwitchPatternMatching18]
            if let Some(unboxed) = vt::unboxing_type(&vt_) {
              if unboxed.higher_equal_in_lattice_than(&case_type) {
                continue;
              }
            }
            val_type = VarType::join(&case_type, &vt_);
            if let Some(v) = &val_type {
              result.add_lower(s.value, v.clone());
            }
          }
        }
      }
    }
    ExprKind::Var(v) => {
      // TODO: variables should not bound themelves! Find another way to introduce bounds!
      if let Some(lvt) = &v.lvt {
        result.add_lower(id, lvt.get_var_type()?);
        return Ok(Some(result));
      }
      if let Some(bt) = &v.bound_type {
        result.add_lower(id, (**bt).clone());
        return Ok(Some(result));
      }
      return Ok(None);
    }
    ExprKind::Yield(y) => {
      if y.ret_type.type_ != CodeType::Void {
        result.add_lower(y.content, VarType::find_family_bottom(y.ret_type.type_family));
        result.add_upper(y.content, y.ret_type.clone());
      }
    }
    ExprKind::Annotation(_)
    | ExprKind::Assert(_)
    | ExprKind::Const(_)
    | ExprKind::Field(_)
    | ExprKind::If(_)
    | ExprKind::Monitor(_)
    | ExprKind::Switch(_) => return Ok(None),
  }
  Ok(Some(result))
}
