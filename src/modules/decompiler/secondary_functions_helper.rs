//! Port of `SecondaryFunctionsHelper`: simplification of comparison functions, boolean
//! negations, compound assignments, widening casts...

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::{ExprId, StatId, VarProcId};
use crate::modules::decompiler::concatenation_helper;
use crate::modules::decompiler::exps::constructors as cons;
use crate::modules::decompiler::exps::expr_type::get_expr_type;
use crate::modules::decompiler::exps::{helpers, if_, ops, ExprKind, FunctionType, SIDE_EFFECTS_FREE};
use crate::modules::decompiler::stats::{IFTYPE_IF, IFTYPE_IFELSE};
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::consts::ConstValue;
use crate::structs::gen::var_type::{CodeType, TypeFamily, VarType, VARTYPE_BOOLEAN, VARTYPE_INT};
use crate::util::depth;

/// `IdentifySecondaryOptions`
#[derive(Debug, Clone, Copy, Default)]
pub struct IdentifySecondaryOptions {
  pub force_ternary_simplification: bool,
}

impl IdentifySecondaryOptions {
  pub fn force_ternary_simplification(mut self) -> Self {
    self.force_ternary_simplification = true;
    self
  }
}

/// `funcsnot`
fn funcs_not(t: FunctionType) -> Option<FunctionType> {
  Some(match t {
    FunctionType::Eq => FunctionType::Ne,
    FunctionType::Ne => FunctionType::Eq,
    FunctionType::Lt => FunctionType::Ge,
    FunctionType::Ge => FunctionType::Lt,
    FunctionType::Gt => FunctionType::Le,
    FunctionType::Le => FunctionType::Gt,
    FunctionType::BooleanAnd => FunctionType::BooleanOr,
    FunctionType::BooleanOr => FunctionType::BooleanAnd,
    _ => return None,
  })
}

/// `mapNumComparisons`
fn num_comparisons(t: FunctionType) -> Option<[Option<FunctionType>; 3]> {
  use FunctionType as F;
  Some(match t {
    F::Eq => [Some(F::Lt), Some(F::Eq), Some(F::Gt)],
    F::Ne => [Some(F::Ge), Some(F::Ne), Some(F::Le)],
    F::Gt => [Some(F::Ge), Some(F::Gt), None],
    F::Ge => [None, Some(F::Ge), Some(F::Gt)],
    F::Lt => [None, Some(F::Lt), Some(F::Le)],
    F::Le => [Some(F::Lt), Some(F::Le), None],
    _ => return None,
  })
}

fn not_type(t: FunctionType) -> Result<FunctionType> {
  funcs_not(t).ok_or_else(|| DecompError::null(format!("no negation for {:?}", t)))
}

/// `identifySecondaryFunctions(stat, varProc)`
pub fn identify_secondary_functions(ctx: &mut Ctx, stat: StatId, var_proc: VarProcId) -> Result<bool> {
  identify_secondary_functions_opts(ctx, stat, var_proc, IdentifySecondaryOptions::default())
}

/// `identifySecondaryFunctions(stat, varProc, options)`
pub fn identify_secondary_functions_opts(ctx: &mut Ctx, stat: StatId, var_proc: VarProcId, options: IdentifySecondaryOptions) -> Result<bool> {
  let _g = depth::guard()?;
  if ctx.s(stat)?.exprents.is_none() {
    // if(){;}else{...} -> if(!){...}
    if let Some(d) = ctx.s(stat)?.as_if().cloned() {
      let ifelsestat = stat;
      if d.iftype == IFTYPE_IFELSE {
        let ifstat = d.ifstat.ok_or_else(|| DecompError::null("if statement without body"))?;
        let empty_block = matches!(&ctx.s(ifstat)?.exprents, Some(e) if e.is_empty());
        let no_explicit_succ = if empty_block {
          let succs = ctx.get_all_successor_edges(ifstat)?;
          match succs.first() {
            None => true,
            Some(_) => {
              let first = ctx.get_first_successor(ifstat)?;
              !ctx.edge(first)?.explicit
            }
          }
        } else {
          false
        };

        if empty_block && no_explicit_succ {
          // move else to the if position
          let iid = ctx.s(ifstat)?.id;
          ctx.sm(ifelsestat)?.stats.remove_with_key(&iid);

          if let Some(dm) = ctx.sm(ifelsestat)?.as_if_mut() {
            dm.iftype = IFTYPE_IF;
            dm.ifstat = d.elsestat;
            dm.elsestat = None;
          }

          if ctx.get_all_successor_edges(ifelsestat)?.is_empty() && !ctx.get_all_successor_edges(ifstat)?.is_empty() {
            let endedge = ctx.get_first_successor(ifstat)?;

            ctx.remove_successor(ifstat, endedge)?;
            ctx.edge_mut(endedge)?.source = ifelsestat;
            if ctx.edge(endedge)?.closure.is_some() {
              let parent = ctx.s(ifelsestat)?.parent.ok_or_else(|| DecompError::null("statement without parent"))?;
              ctx.add_labeled_edge(parent, endedge)?;
            }
            ctx.add_successor(ifelsestat, endedge)?;
          }

          let first = ctx.first(ifelsestat)?;
          if let Some(ie) = d.ifedge {
            ctx.remove_successor(first, ie)?;
          }

          let head = d.head.ok_or_else(|| DecompError::null("if statement without head"))?;
          let copy = ops::copy(ctx, head)?;
          let negated = if_::negate_if(ctx, copy)?;
          if let Some(dm) = ctx.sm(ifelsestat)?.as_if_mut() {
            dm.ifedge = d.elseedge;
            dm.elseedge = None;
            // negate head expression
            dm.negated = !dm.negated;
            dm.head = Some(negated);
          }
          return Ok(true);
        }
      }
      // Inlining blocks into finally statements will cause some if statements to have inconsistent semantics
      // (the IFTYPE_IF + finally exit case); FIXME: fix the underlying issue here, see also: TestLoopFinally
    }
  }

  let mut ret = false;
  let mut replaced = true;
  let mut guard = 0usize;
  while replaced {
    replaced = false;
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("secondary function identification does not terminate"));
    }

    for st in ctx.stats_of(stat)? {
      if identify_secondary_functions_opts(ctx, st, var_proc, options)? {
        ret = true;
        replaced = true;
        break;
      }
    }

    let exprents = match &ctx.s(stat)?.exprents {
      None => ctx.get_stat_exprents(stat)?,
      Some(e) => crate::modules::decompiler::stats::graph::ExprIdList::from_slice(e),
    };

    for (i, expr) in exprents.iter().enumerate() {
      if let Some(retexpr) = identify_secondary_expr(ctx, stat, *expr, true, var_proc, options)? {
        if ctx.s(stat)?.exprents.is_none() {
          // only head expressions can be replaced!
          ctx.replace_stat_exprent(stat, *expr, retexpr)?;
        } else if let Some(l) = ctx.sm(stat)?.exprents.as_mut() {
          let slot = l.get_mut(i).ok_or_else(|| DecompError::index("expression index"))?;
          *slot = retexpr;
        }
        ret = true;
        replaced = true;
        break;
      }
    }
  }
  Ok(ret)
}

fn func_of(ctx: &Ctx, id: ExprId) -> Option<crate::modules::decompiler::exps::FunctionExprent> {
  ctx.e(id).ok().and_then(|e| e.as_function().cloned())
}

/// `getSimpleCastType() != null && !doesCast()`
fn is_implicit_cast(ctx: &Ctx, id: ExprId) -> Result<bool> {
  Ok(match ctx.e(id)?.as_function() {
    Some(f) => f.func_type.cast_type().is_some() && !f.needs_cast,
    None => false,
  })
}

fn set_needs_cast(ctx: &mut Ctx, id: ExprId, value: bool) -> Result<()> {
  if let Some(f) = ctx.em(id)?.as_function_mut() {
    f.needs_cast = value;
  }
  Ok(())
}

fn const_int(ctx: &Ctx, id: ExprId) -> Result<i32> {
  ctx.e(id)?.as_const().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?.int_value()
}

/// `(Integer) cexpr.getValue()`
fn const_integer_value(ctx: &Ctx, id: ExprId) -> Result<i32> {
  match &ctx.e(id)?.as_const().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?.value {
    ConstValue::Int(i) => Ok(*i),
    ConstValue::None => Err(DecompError::null("unboxing a null Integer")),
    other => Err(DecompError::class_cast(format!("{:?} cannot be cast to java.lang.Integer", other))),
  }
}

fn identify_secondary_expr(
  ctx: &mut Ctx,
  stat: StatId,
  exprent: ExprId,
  statement_level: bool,
  var_proc: VarProcId,
  options: IdentifySecondaryOptions,
) -> Result<Option<ExprId>> {
  let _g = depth::guard()?;
  if let Some(fexpr) = func_of(ctx, exprent) {
    match fexpr.func_type {
      FunctionType::BoolNot => {
        if let Some(retparam) = propagate_bool_not(ctx, exprent)? {
          return Ok(Some(retparam));
        }
      }
      FunctionType::Eq | FunctionType::Ne | FunctionType::Gt | FunctionType::Ge | FunctionType::Lt | FunctionType::Le => {
        let mut expr1 = fexpr.operand(0)?;
        let mut expr2 = fexpr.operand(1)?;

        if ctx.e(expr1)?.is_const() {
          expr2 = expr1;
          expr1 = fexpr.operand(1)?;
        }

        if let (Some(funcexpr), true) = (func_of(ctx, expr1), ctx.e(expr2)?.is_const()) {
          let functype = funcexpr.func_type;
          if matches!(functype, FunctionType::Lcmp | FunctionType::Fcmpg | FunctionType::Fcmpl | FunctionType::Dcmpg | FunctionType::Dcmpl) {
            let mut desttype: Option<FunctionType> = None;

            if let Some(destcons) = num_comparisons(fexpr.func_type) {
              let index = const_int(ctx, expr2)?.wrapping_add(1);
              if (0..=2).contains(&index) {
                if let Some(Some(destcon)) = destcons.get(index as usize) {
                  desttype = Some(*destcon);
                }
              }
            }

            if let Some(desttype) = desttype {
              let bc = ctx.e(expr1)?.bytecode.clone();
              if functype != FunctionType::Lcmp {
                let one_for_nan = functype == FunctionType::Dcmpl || functype == FunctionType::Fcmpl;
                let true_for_one = desttype == FunctionType::Lt || desttype == FunctionType::Le;
                let true_for_nan = one_for_nan == true_for_one;
                if true_for_nan {
                  let inner = cons::new_function(ctx, not_type(desttype)?, funcexpr.lst_operands.clone(), bc.as_ref());
                  return Ok(Some(cons::new_function(ctx, FunctionType::BoolNot, vec![inner], bc.as_ref())));
                }
              }
              return Ok(Some(cons::new_function(ctx, desttype, funcexpr.lst_operands.clone(), bc.as_ref())));
            }
          }
        }
      }
      // if ++i or --i is being used as a statement rather than expression we may replace with i++/i--
      FunctionType::Ppi | FunctionType::Mmi
        if statement_level => {
          let t = if fexpr.func_type == FunctionType::Ppi { FunctionType::Ipp } else { FunctionType::Imm };
          let implicit = get_expr_type(ctx, exprent)?;
          let bc = ctx.e(exprent)?.bytecode.clone();
          let func = cons::new_function(ctx, t, fexpr.lst_operands.clone(), bc.as_ref());
          if let Some(f) = ctx.em(func)?.as_function_mut() {
            f.implicit_type = Some(implicit);
          }
          return Ok(Some(func));
        }
      _ => {}
    }
  }

  let mut ret: Option<ExprId> = None;

  let mut replaced = true;
  let mut guard = 0usize;
  while replaced {
    replaced = false;
    guard += 1;
    if guard > 1_000_000 {
      return Err(DecompError::illegal_state("secondary function identification does not terminate"));
    }

    for expr in ops::get_all_exprents(ctx, exprent)? {
      if let Some(retexpr) = identify_secondary_expr(ctx, stat, expr, false, var_proc, options)? {
        ops::replace_exprent(ctx, exprent, expr, retexpr)?;
        let bc = ctx.e(expr)?.bytecode.clone();
        ctx.em(retexpr)?.add_bytecode_offsets(bc.as_ref());
        replaced = true;
        ret = Some(exprent);
        break;
      }
    }
  }

  // only what is needed of the expression (no copy of the whole expression)
  enum Shape {
    Function(FunctionType, smallvec::SmallVec<[ExprId; 4]>),
    Assignment { conditional: bool, left: ExprId, right: ExprId },
    Invocation,
    Other,
  }
  let shape = match &ctx.e(exprent)?.kind {
    ExprKind::Function(f) => Shape::Function(f.func_type, f.lst_operands.iter().copied().collect()),
    ExprKind::Assignment(a) => Shape::Assignment { conditional: a.cond_type.is_some(), left: a.left, right: a.right },
    ExprKind::Invocation(_) => Shape::Invocation,
    _ => Shape::Other,
  };
  match shape {
    Shape::Function(func_type, lst_operands) => {
      let bc = ctx.e(exprent)?.bytecode.clone();
      let op = |i: usize| lst_operands.get(i).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)));

      match func_type {
        FunctionType::Xor => {
          for i in 0..2usize {
            let operand = op(i)?;
            let operandtype = get_expr_type(ctx, operand)?;

            if ctx.e(operand)?.is_const() && operandtype.type_ != CodeType::Boolean {
              let val: i64 = match &ctx.e(operand)?.as_const().ok_or_else(|| DecompError::class_cast("not a ConstExprent"))?.value {
                ConstValue::Long(l) if operandtype.type_ == CodeType::Long => *l,
                ConstValue::Int(v) if operandtype.type_ != CodeType::Long => *v as i64,
                ConstValue::None => return Err(DecompError::null("unboxing a null constant")),
                other => return Err(DecompError::class_cast(format!("{:?} cannot be cast", other))),
              };

              if val == -1 {
                let other = op(1 - i)?;
                return Ok(Some(cons::new_function(ctx, FunctionType::BitNot, vec![other], bc.as_ref())));
              }
            }
          }
        }
        FunctionType::Eq | FunctionType::Ne => {
          let t0 = get_expr_type(ctx, op(0)?)?.type_;
          let t1 = get_expr_type(ctx, op(1)?)?.type_;
          if t0 == CodeType::Boolean && t1 == CodeType::Boolean {
            for i in 0..2usize {
              let o = op(i)?;
              if ctx.e(o)?.is_const() {
                let val = const_integer_value(ctx, o)?;

                if (func_type == FunctionType::Eq && val == 1) || (func_type == FunctionType::Ne && val == 0) {
                  return Ok(Some(op(1 - i)?));
                }
                let other = op(1 - i)?;
                return Ok(Some(cons::new_function(ctx, FunctionType::BoolNot, vec![other], bc.as_ref())));
              }
            }
          }
        }
        FunctionType::BoolNot => {
          let o = op(0)?;
          if ctx.e(o)?.is_const() {
            let val = const_int(ctx, o)?;
            let v = if val == 0 { 1 } else { 0 };
            return Ok(Some(cons::new_const(ctx, VARTYPE_BOOLEAN, ConstValue::Int(v), bc.as_ref())?));
          }
        }
        FunctionType::Ternary => {
          let expr0 = op(0)?;
          let expr1 = op(1)?;
          let expr2 = op(2)?;

          if ctx.e(expr1)?.is_const() && ctx.e(expr2)?.is_const() {
            let t1 = get_expr_type(ctx, expr1)?.type_;
            let t2 = get_expr_type(ctx, expr2)?.type_;
            if t1 == CodeType::Boolean && t2 == CodeType::Boolean {
              let v1 = const_int(ctx, expr1)?;
              let v2 = const_int(ctx, expr2)?;
              if v1 == 0 && v2 != 0 {
                return Ok(Some(cons::new_function1(ctx, FunctionType::BoolNot, expr0, bc.as_ref())));
              } else if v1 != 0 && v2 == 0 {
                return Ok(Some(expr0));
              }
            }
          }

          if decompiler_context::get_option(prefs::TERNARY_CONSTANT_SIMPLIFICATION) || options.force_ternary_simplification {
            let e1_bool = get_expr_type(ctx, expr1)?.type_ == CodeType::Boolean;
            let e2_bool = get_expr_type(ctx, expr2)?.type_ == CodeType::Boolean;
            if ctx.e(expr1)?.is_const() && e1_bool {
              let val = const_int(ctx, expr1)? != 0;

              if val {
                // bl ? true : bl2 <-> bl || bl2
                return Ok(Some(cons::new_function(ctx, FunctionType::BooleanOr, vec![expr0, expr2], bc.as_ref())));
              }
              // bl ? false : bl2 <-> !bl && bl2
              let fnot = cons::new_function1(ctx, FunctionType::BoolNot, expr0, bc.as_ref());
              return Ok(Some(cons::new_function(ctx, FunctionType::BooleanAnd, vec![fnot, expr2], bc.as_ref())));
            } else if ctx.e(expr2)?.is_const() && e2_bool {
              let val = const_int(ctx, expr2)? != 0;

              if val {
                // bl ? bl2 : true <-> !bl || bl2
                let fnot = cons::new_function1(ctx, FunctionType::BoolNot, expr0, bc.as_ref());
                return Ok(Some(cons::new_function(ctx, FunctionType::BooleanOr, vec![fnot, expr1], bc.as_ref())));
              }
              // bl ? bl2 : false <-> bl && bl2
              return Ok(Some(cons::new_function(ctx, FunctionType::BooleanAnd, vec![expr0, expr1], bc.as_ref())));
            } else if e1_bool && ops::equals(ctx, expr1, expr0)? {
              // bl ? bl : bl2 <-> bl || bl2
              return Ok(Some(cons::new_function(ctx, FunctionType::BooleanOr, vec![expr0, expr2], bc.as_ref())));
            } else if e2_bool && ops::equals(ctx, expr2, expr0)? {
              // bl ? bl2 : bl <-> bl && bl2
              return Ok(Some(cons::new_function(ctx, FunctionType::BooleanAnd, vec![expr0, expr1], bc.as_ref())));
            }
          }
        }
        FunctionType::Lcmp | FunctionType::Fcmpl | FunctionType::Fcmpg | FunctionType::Dcmpl | FunctionType::Dcmpg => {
          let var = ctx.next_var_index()?;
          let type_ = get_expr_type(ctx, op(0)?)?;

          let v1 = cons::new_var(ctx, var, Some(type_.clone()), Some(var_proc), None);
          let z1 = cons::zero_constant(ctx, type_.type_)?;
          let lt = cons::new_function(ctx, FunctionType::Lt, vec![v1, z1], None);
          let m1 = cons::new_const(ctx, VARTYPE_INT, ConstValue::Int(-1), None)?;
          let p1 = cons::new_const(ctx, VARTYPE_INT, ConstValue::Int(1), None)?;
          let iff = cons::new_function(ctx, FunctionType::Ternary, vec![lt, m1, p1], None);

          let v2 = cons::new_var(ctx, var, Some(type_.clone()), Some(var_proc), None);
          let sub = cons::new_function(ctx, FunctionType::Sub, vec![op(0)?, op(1)?], None);
          let assign = cons::new_assignment(ctx, v2, sub, None, None);
          let z2 = cons::zero_constant(ctx, type_.type_)?;
          let head = cons::new_function(ctx, FunctionType::Eq, vec![assign, z2], None);

          ctx.varproc_mut(var_proc)?.set_var_type(VarVersionPair::new(var, 0), type_);

          let zero = cons::new_const(ctx, VARTYPE_INT, ConstValue::Int(0), None)?;
          return Ok(Some(cons::new_function(ctx, FunctionType::Ternary, vec![head, zero, iff], bc.as_ref())));
        }
        FunctionType::I2B | FunctionType::I2C | FunctionType::I2S
        | FunctionType::I2L | FunctionType::I2F | FunctionType::I2D
        | FunctionType::L2F | FunctionType::L2D | FunctionType::F2D => {
          if matches!(func_type, FunctionType::I2B | FunctionType::I2C | FunctionType::I2S) {
            let o = op(0)?;
            if let Some(inner) = func_of(ctx, o) {
              if inner.func_type.cast_type().map(|t| t.is_constant(&VARTYPE_INT)).unwrap_or(false) {
                // longs, floats and doubles are converted to ints before being converted to bytes, shorts or chars
                set_needs_cast(ctx, o, false)?;
                return Ok(ret);
              }
            }
            // fallthrough
          }
          let expr_type = get_expr_type(ctx, op(0)?)?;
          let cast_type = func_type.cast_type().ok_or_else(|| DecompError::null("cast type"))?;

          // Simplify widening cast
          if cast_type.type_family == TypeFamily::Integer {
            if cast_type.higher_in_lattice_than(&expr_type) {
              set_needs_cast(ctx, exprent, false)?;
              return Ok(ret);
            }
          } else if cast_type.type_family.is_greater(expr_type.type_family) {
            set_needs_cast(ctx, exprent, false)?;
            return Ok(ret);
          }
        }
        FunctionType::Add | FunctionType::Sub | FunctionType::Mul | FunctionType::Div => {
          let left = op(0)?;
          let right = op(1)?;
          let left_implicit = is_implicit_cast(ctx, left)?;
          let right_implicit = is_implicit_cast(ctx, right)?;

          if left_implicit && right_implicit && get_expr_type(ctx, right)? == get_expr_type(ctx, left)? {
            // Only a single cast is needed explicitly
            set_needs_cast(ctx, left, true)?;
          }
        }
        FunctionType::Shl | FunctionType::Shr | FunctionType::Ushr => {
          let o = op(0)?;
          if is_implicit_cast(ctx, o)? {
            set_needs_cast(ctx, o, true)?;
          }
        }
        _ => {}
      }
    }
    // check for conditional assignment
    Shape::Assignment { conditional, left: assign_left, right: assign_right } => {
      if conditional {
        return Ok(ret);
      }

      let mut right = assign_right;
      let left = assign_left;

      if let Some(mut func) = func_of(ctx, right) {
        if is_simple(ctx, left, None)? {
          let mut midlayer: Option<VarType> = None;
          if func.func_type.cast_type().is_some() {
            right = func.operand(0)?;
            midlayer = func.func_type.cast_type();
            match func_of(ctx, right) {
              Some(f) => func = f,
              None => return Ok(ret),
            }
          }

          let lst_func_operands = &func.lst_operands;
          let fop = |i: usize| lst_func_operands.get(i).copied().ok_or_else(|| DecompError::index(format!("Index {} out of bounds", i)));

          let mut cond: Option<ExprId> = None;

          let ft = func.func_type;
          let commutative = matches!(ft, FunctionType::Add | FunctionType::And | FunctionType::Or | FunctionType::Xor);
          let other = matches!(
            ft,
            FunctionType::Sub | FunctionType::Mul | FunctionType::Div | FunctionType::Rem | FunctionType::Shl | FunctionType::Shr | FunctionType::Ushr
          );
          if commutative || other {
            // FIXME: only do this if the cond is pure
            if commutative && ops::equals(ctx, left, fop(1)?)? {
              cond = Some(fop(0)?);
            } else if ops::equals(ctx, left, fop(0)?)? {
              cond = Some(fop(1)?);
            }
          }

          if let Some(c) = cond {
            let midlayer_ok = match &midlayer {
              None => true,
              Some(m) => *m == get_expr_type(ctx, c)?,
            };
            if midlayer_ok && is_simple(ctx, left, Some(c))? {
              if let Some(a) = ctx.em(exprent)?.as_assignment_mut() {
                a.right = c;
                a.cond_type = Some(ft);
              }
              // changed
              ret = Some(exprent);
            }
          }
        }
      }
    }
    Shape::Invocation => {
      if helpers::is_boxing_call(ctx, exprent)? {
        let param = ctx.e(exprent)?.as_invocation().ok_or_else(|| DecompError::class_cast("not an invocation"))?.param(0)?;
        // Keep casts of boxed exprents
        if is_implicit_cast(ctx, param)? {
          set_needs_cast(ctx, param, true)?;
        }
      }

      if !statement_level {
        // simplify if exprent is a real expression. The opposite case is pretty absurd, can still happen however (and happened at least once).
        let top = ctx.get_top_parent(stat)?;
        let retexpr = concatenation_helper::contract_string_concat(ctx, top, exprent)?;
        if !ops::equals(ctx, exprent, retexpr)? {
          return Ok(Some(retexpr));
        }
      } else if helpers::is_boxing_call(ctx, exprent)? {
        // Force boxing at statement level, wouldn't want a 3; just lying around
        if let Some(inv) = ctx.em(exprent)?.as_invocation_mut() {
          inv.boxing.force_boxing = true;
        }
      }
    }
    _ => {}
  }

  Ok(ret)
}

/// whether `exprent = exprent + ...` can be simplified to `exprent += ...`
fn is_simple(ctx: &Ctx, exprent: ExprId, other: Option<ExprId>) -> Result<bool> {
  Ok(match &ctx.e(exprent)?.kind {
    ExprKind::Var(_) | ExprKind::Const(_) => true,
    ExprKind::Array(a) => is_super_simple(ctx, a.index)? && is_super_simple(ctx, a.array)?,
    ExprKind::Field(_) => match other {
      None => true,
      Some(o) => (ops::get_exprent_use(ctx, o)? & SIDE_EFFECTS_FREE) != 0,
    },
    _ => false,
  })
}

fn is_super_simple(ctx: &Ctx, exprent: ExprId) -> Result<bool> {
  Ok(matches!(ctx.e(exprent)?.kind, ExprKind::Var(_) | ExprKind::Const(_)))
}

fn has_pattern(ctx: &Ctx, exprent: ExprId) -> Result<bool> {
  for ex in ops::get_all_exprents_self(ctx, exprent, false)? {
    match &ctx.e(ex)?.kind {
      ExprKind::Pattern(_) => return Ok(true),
      ExprKind::Function(f) if f.func_type == FunctionType::Instanceof && f.lst_operands.len() > 2 => return Ok(true),
      _ => {}
    }
  }
  Ok(false)
}

/// `propagateBoolNot(exprent)`
pub fn propagate_bool_not(ctx: &mut Ctx, exprent: ExprId) -> Result<Option<ExprId>> {
  let _g = depth::guard()?;
  let fexpr = match func_of(ctx, exprent) {
    Some(f) if f.func_type == FunctionType::BoolNot => f,
    _ => return Ok(None),
  };

  let param = fexpr.operand(0)?;
  let fparam = match func_of(ctx, param) {
    Some(f) => f,
    None => return Ok(None),
  };

  let ftype = fparam.func_type;
  // Can't change any patterns, except for nested '!' which we can peek through
  if has_pattern(ctx, param)? && ftype != FunctionType::BoolNot {
    return Ok(None);
  }

  let mut can_simplify = false;
  match ftype {
    FunctionType::BoolNot => {
      let newexpr = fparam.operand(0)?;
      let retexpr = propagate_bool_not(ctx, newexpr)?;
      return Ok(Some(retexpr.unwrap_or(newexpr)));
    }
    FunctionType::Ternary => {
      // Wrap branches
      let fex1 = cons::new_function1(ctx, FunctionType::BoolNot, fparam.operand(1)?, None);
      let fex2 = cons::new_function1(ctx, FunctionType::BoolNot, fparam.operand(2)?, None);

      // Propagate both branches
      let ex1 = propagate_bool_not(ctx, fex1)?;
      let ex2 = propagate_bool_not(ctx, fex2)?;

      // Set both branches to new version if it was created, or old if it wasn't
      if let Some(f) = ctx.em(param)?.as_function_mut() {
        if let Some(slot) = f.lst_operands.get_mut(1) {
          *slot = ex1.unwrap_or(fex1);
        }
        if let Some(slot) = f.lst_operands.get_mut(2) {
          *slot = ex2.unwrap_or(fex2);
        }
      }
      return Ok(Some(param));
    }
    FunctionType::BooleanAnd | FunctionType::BooleanOr => {
      let n = fparam.lst_operands.len();
      for i in 0..n {
        let operand = *ctx
          .e(param)?
          .as_function()
          .and_then(|f| f.lst_operands.get(i))
          .ok_or_else(|| DecompError::index("operand index"))?;
        let bc = ctx.e(operand)?.bytecode.clone();
        let newparam = cons::new_function1(ctx, FunctionType::BoolNot, operand, bc.as_ref());

        let retparam = propagate_bool_not(ctx, newparam)?;
        if let Some(f) = ctx.em(param)?.as_function_mut() {
          if let Some(slot) = f.lst_operands.get_mut(i) {
            *slot = retparam.unwrap_or(newparam);
          }
        }
      }
      // fallthrough to EQ / NE
      can_simplify = true;
    }
    FunctionType::Eq | FunctionType::Ne => {
      can_simplify = true;
    }
    FunctionType::Lt | FunctionType::Ge | FunctionType::Gt | FunctionType::Le => {}
    _ => return Ok(None),
  }

  // LT / GE / GT / LE (and the fallthrough cases)
  if !can_simplify {
    let left = get_expr_type(ctx, fparam.operand(0)?)?;
    let right = get_expr_type(ctx, fparam.operand(1)?)?;
    if let Some(common) = VarType::join(&left, &right) {
      can_simplify = common.type_ != CodeType::Float && common.type_ != CodeType::Double;
    }
  }
  if can_simplify {
    let nt = not_type(ftype)?;
    if let Some(f) = ctx.em(param)?.as_function_mut() {
      f.func_type = nt;
    }
    return Ok(Some(param));
  }
  Ok(None)
}

/// Simplifies assignment exprents that can be represented as a compound assignment.
/// Example: "a = a + b" becomes "a += b"
pub fn update_assignments(ctx: &mut Ctx, stat: StatId) -> Result<bool> {
  let _g = depth::guard()?;
  let mut res = false;

  for st in ctx.stats_of(stat)? {
    res |= update_assignments(ctx, st)?;
  }

  let exprents = match &ctx.s(stat)?.exprents {
    None => ctx.get_stat_exprents(stat)?,
    Some(e) => crate::modules::decompiler::stats::graph::ExprIdList::from_slice(e),
  };

  for exprent in exprents {
    let assignment = match ctx.e(exprent)?.as_assignment() {
      Some(a) => a.clone(),
      None => continue,
    };

    // Get params of the assignment exprent
    let params = ops::get_all_exprents(ctx, exprent)?;
    let lhs = *params.first().ok_or_else(|| DecompError::index("Index 0 out of bounds"))?;
    let rhs = *params.get(1).ok_or_else(|| DecompError::index("Index 1 out of bounds"))?;

    // We only want expressions that are standard assignments where the left hand side is a variable and the right hand side is a function.
    if assignment.cond_type.is_some() || !ctx.e(lhs)?.is_var() {
      continue;
    }
    let rhs_func = match func_of(ctx, rhs) {
      Some(f) => f,
      None => continue,
    };

    let func_params = ops::get_all_exprents(ctx, rhs)?;
    let fp0 = *func_params.first().ok_or_else(|| DecompError::index("Index 0 out of bounds"))?;

    // Make sure that the function is a mathematical or bit shift function
    if rhs_func.func_type.is_arithmetic_binary_operation() && ctx.e(fp0)?.is_var() {
      // Check if the left hand side of the assignment and the left hand side of the function are the same variable
      // TODO: maybe we should be checking for var version equality too?
      let li = ctx.e(lhs)?.as_var().map(|v| v.index);
      let fi = ctx.e(fp0)?.as_var().map(|v| v.index);
      if li == fi {
        let fp1 = *func_params.get(1).ok_or_else(|| DecompError::index("Index 1 out of bounds"))?;
        // If all the checks succeed, set the assignment to be a compound assignment and set the right hand side to be the 2nd part of the function
        if let Some(a) = ctx.em(exprent)?.as_assignment_mut() {
          a.cond_type = Some(rhs_func.func_type);
          a.right = fp1;
        }
        // TODO: doesn't hit all instances, see ClientWorld
        res = true;
      }
    }
  }
  Ok(res)
}
