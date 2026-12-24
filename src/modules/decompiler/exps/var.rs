//! `VarExprent` behaviour (types, names, LVT handling).

use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::modules::decompiler::exps::*;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::attr::LocalVariable;
use crate::structs::gen::generics;
use crate::structs::gen::var_type::{self as vt, CodeType, VarType, VARTYPE_UNKNOWN};
use crate::util::java_chars;
use crate::util::java_chars::JavaUnits;

fn var(ctx: &Ctx, id: ExprId) -> Result<&VarExprent> {
  ctx.e(id)?.as_var().ok_or_else(|| DecompError::class_cast(format!("{:?} is not a VarExprent", id)))
}

fn var_mut(ctx: &mut Ctx, id: ExprId) -> Result<&mut VarExprent> {
  ctx.em(id)?.as_var_mut().ok_or_else(|| DecompError::class_cast(format!("{:?} is not a VarExprent", id)))
}

/// `VarExprent.getVarType()`
pub fn get_var_type(ctx: &Ctx, id: ExprId) -> Result<VarType> {
  let v = var(ctx, id)?;
  // (the option is looked up only for variables with a local variable table entry)
  if let Some(lvt) = &v.lvt {
    if decompiler_context::get_option(prefs::USE_DEBUG_VAR_NAMES) {
      return VarType::from_signature(&lvt.descriptor);
    }
  }

  let pair = v.var_version_pair();
  let mut t: Option<VarType> = None;
  if let Some(pid) = v.processor {
    let processor = ctx.varproc(pid)?;
    if let Some(name) = processor.get_var_name(pair) {
      t = ctx.inferred_lambda_types.get(name).cloned();
    }
    if t.is_none() {
      t = processor.get_var_type(pair);
      if let Some(qual_name) = processor.this_vars.get(&pair) {
        let cls = decompiler_context::struct_context().and_then(|c| c.get_class(qual_name));
        match cls.as_ref().and_then(|c| c.signature()) {
          Some(sig) => t = Some(sig.generic_type.clone()),
          None => {
            if t.is_none() {
              t = Some(VarType::new(CodeType::Object, 0, Some(qual_name)));
            }
          }
        }
      }
    }
  }

  if t.is_none() || v.var_type.as_ref().map(|vt| vt.type_ != CodeType::Unknown).unwrap_or(false) {
    t = v.var_type.clone();
  }
  Ok(t.unwrap_or(VARTYPE_UNKNOWN))
}

/// `VarExprent.setLVT(lvt)`
pub fn set_lvt(ctx: &mut Ctx, id: ExprId, lvt: Option<LocalVariable>) -> Result<()> {
  set_lvt_shared(ctx, id, lvt.map(std::sync::Arc::new))
}

/// `VarExprent.setLVT(lvt)` with an entry that is shared (e.g. the one of another variable).
pub fn set_lvt_shared(ctx: &mut Ctx, id: ExprId, lvt: Option<std::sync::Arc<LocalVariable>>) -> Result<()> {
  let (processor, pair) = {
    let v = var_mut(ctx, id)?;
    v.lvt = lvt.clone();
    (v.processor, v.var_version_pair())
  };
  if let (Some(pid), Some(l)) = (processor, lvt) {
    let t = l.get_var_type()?;
    ctx.varproc_mut(pid)?.set_var_type(pair, t);
  }
  Ok(())
}

/// `VarExprent.getInferredExprType(upperBound)`
pub fn get_inferred_expr_type(ctx: &Ctx, id: ExprId) -> Result<VarType> {
  let v = var(ctx, id)?;
  if let Some(lvt) = &v.lvt {
    if let Some(sig) = &lvt.signature {
      // TODO; figure out why it's crashing, ugly fix for now
      if let Ok(t) = vt::parse(sig) {
        return Ok(t);
      }
    } else {
      return lvt.get_var_type();
    }
  }
  get_var_type(ctx, id)
}

/// `getVarVerName(pair)`
pub fn var_ver_name(pair: VarVersionPair, version: i32) -> String {
  if pair.version == 0 {
    format!("var{}", pair.var)
  } else {
    format!("var{}_{}", pair.var, version)
  }
}

/// `VarExprent.getName()`
pub fn get_name(ctx: &Ctx, id: ExprId) -> Result<String> {
  let name = base_get_name(ctx, id)?;
  match &ctx.e(id)?.ext {
    Some(ext) => ext.var_name(ctx, id, name),
    None => Ok(name),
  }
}

/// `super.getName()` of a variable subclass.
pub fn base_get_name(ctx: &Ctx, id: ExprId) -> Result<String> {
  let v = var(ctx, id)?;
  let pair = v.var_version_pair();

  if let Some(pid) = v.processor {
    let processor = ctx.varproc(pid)?;
    // Clashing names take precedence over lvt names (as they are lvt names with an 'x' applied to differentiate them)
    if let Some(clashing) = processor.get_clashing_name(pair) {
      return Ok(clashing.clone());
    }
  }

  if decompiler_context::get_option(prefs::USE_DEBUG_VAR_NAMES) {
    if let Some(lvt) = &v.lvt {
      return Ok(lvt.name.to_string());
    }
  }

  if let Some(pid) = v.processor {
    if let Some(name) = ctx.varproc(pid)?.get_var_name(pair) {
      return Ok(name.clone());
    }
  }

  Ok(var_ver_name(pair, v.version))
}

/// `VarExprent.isValidName(name)`
pub fn is_valid_name(name: &str) -> bool {
  // Needed for later processing
  if name == VAR_NAMELESS_ENCLOSURE {
    return true;
  }
  for (i, c) in name.java_units().enumerate() {
    if (i == 0 && !java_chars::is_java_identifier_start(c)) || (i > 0 && !java_chars::is_java_identifier_part(c)) {
      return false;
    }
  }
  true
}

/// `VarExprent.getDefinitionVarType()`
pub fn get_definition_var_type(ctx: &Ctx, id: ExprId) -> Result<VarType> {
  let v = var(ctx, id)?;
  if decompiler_context::get_option(prefs::USE_DEBUG_VAR_NAMES) {
    if let Some(lvt) = &v.lvt {
      if decompiler_context::get_option(prefs::DECOMPILE_GENERIC_SIGNATURES) {
        if let Some(sig) = &lvt.signature {
          if let Some(mut descriptor) = generics::parse_field_signature(sig) {
            descriptor.verify_loosely(&lvt.get_var_type()?);
            return Ok(descriptor.type_);
          }
        }
      }
      return get_var_type(ctx, id);
    }

    if let Some(method) = ctx.current_method() {
      let original_index = match v.processor {
        Some(pid) => ctx.varproc(pid)?.get_var_original_index(v.index),
        None => None,
      };
      // BitSet.length(): highest set bit + 1
      let visible_offset = match &ctx.e(id)?.bytecode {
        None => -1,
        Some(b) => b.iter().next_back().map(|m| m + 1).unwrap_or(0),
      };
      if let Some(original_index) = original_index {
        // Try loading the type from LVT attributes:
        // First try the signature if it's available and matches a known descriptor.
        // If signature not available, then try the descriptor.
        // If neither are present, fall back to the context-inferred type.
        let mut t: Option<VarType> = None;
        if let Some(lvt) = method.method_struct.local_variable_attr() {
          if let Some(descriptor) = lvt.get_descriptor(original_index, visible_offset) {
            t = Some(VarType::from_signature(&descriptor)?);
          }
        }

        if decompiler_context::get_option(prefs::DECOMPILE_GENERIC_SIGNATURES) {
          if let Some(lvtt) = method.method_struct.attributes.local_variable_type_table() {
            if let Some(signature) = lvtt.get_signature(original_index, visible_offset) {
              if let Some(mut descriptor) = generics::parse_field_signature(&signature) {
                if let Some(tt) = &t {
                  descriptor.verify_loosely(tt);
                }
                return Ok(descriptor.type_);
              }
            }
          }
        }

        if let Some(tt) = t {
          return Ok(tt);
        }
      }
    }
  }
  get_var_type(ctx, id)
}

/// `VarExprent.isVarReferenced(stat, whitelist...)` for an expression.
pub fn is_var_referenced_in_exprent(ctx: &Ctx, this: ExprId, exp: ExprId, whitelist: &[ExprId]) -> Result<bool> {
  let pair = var(ctx, this)?.var_version_pair();
  for e in super::ops::get_all_exprents_self(ctx, exp, true)? {
    if e == this {
      continue;
    }
    if let Some(ve) = ctx.e(e)?.as_var() {
      if ve.var_version_pair() == pair && !whitelist.contains(&e) {
        return Ok(true);
      }
    }
  }
  Ok(false)
}

/// `VarExprent.isVarReferenced(stat, whitelist...)` for a statement.
pub fn is_var_referenced_in_stat(ctx: &Ctx, this: ExprId, stat: crate::ir::StatId, whitelist: &[ExprId]) -> Result<bool> {
  let _g = crate::util::depth::guard()?;
  match &ctx.s(stat)?.exprents {
    None => {
      for st in ctx.stats_of(stat)? {
        if is_var_referenced_in_stat(ctx, this, st, whitelist)? {
          return Ok(true);
        }
      }
      for exp in ctx.get_stat_exprents(stat)? {
        if is_var_referenced_in_exprent(ctx, this, exp, whitelist)? {
          return Ok(true);
        }
      }
    }
    Some(exprs) => {
      for exp in exprs {
        if is_var_referenced_in_exprent(ctx, this, *exp, whitelist)? {
          return Ok(true);
        }
      }
    }
  }
  Ok(false)
}
