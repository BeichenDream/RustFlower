//! Language specific subclasses of expressions: plugins (Kotlin) replace Java expressions with
//! subclasses that override `toJava` and a few other methods. Here the expression keeps its kind
//! and data and carries an extension object with the overrides.

use std::any::Any;
use std::fmt::Debug;
use std::sync::Arc;

use crate::error::Result;
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;
use crate::structs::gen::var_type::VarType;
use crate::util::text_buffer::TextBuffer;

/// The overrides of an expression subclass.
pub trait ExprExt: Send + Sync + Debug {
  /// `toJava(indent)`
  fn to_java(&self, ctx: &mut Ctx, id: ExprId, indent: i32) -> Result<TextBuffer>;

  /// `getPrecedence()`, `None` for the implementation of the expression kind.
  fn precedence(&self, _ctx: &mut Ctx, _id: ExprId) -> Result<Option<i32>> {
    Ok(None)
  }

  /// `getExprType()`, `None` for the implementation of the expression kind.
  fn expr_type(&self, _ctx: &Ctx, _id: ExprId) -> Result<Option<VarType>> {
    Ok(None)
  }

  /// `getName()` of a variable, from the name of the base implementation.
  fn var_name(&self, _ctx: &Ctx, _id: ExprId, name: String) -> Result<String> {
    Ok(name)
  }

  /// `copy()`: `copy` is the copy of `original` the base implementation made, without extension.
  /// Returns the copy of the subclass; a subclass that doesn't override `copy()` returns `copy`.
  fn copied(&self, _ctx: &mut Ctx, _original: ExprId, copy: ExprId) -> Result<ExprId> {
    Ok(copy)
  }

  fn as_any(&self) -> &dyn Any;
}

/// A shared extension object.
pub type ExprExtRef = Arc<dyn ExprExt>;
