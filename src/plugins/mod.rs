//! Built-in plugins (the plugins of the Vineflower distribution, in its loading order).

pub mod idea_not_null;
pub mod kotlin;
pub mod scala;
pub mod variable_renaming;

use std::sync::Arc;

use crate::api::plugin::Plugin;

/// The plugins that are always available (`PluginSources.PLUGIN_SOURCES`: the jars in
/// `META-INF/plugins` of the distribution).
pub fn builtin_plugins() -> Vec<Arc<dyn Plugin>> {
  vec![Arc::new(idea_not_null::IdeaNotNullPlugin), Arc::new(kotlin::KotlinPlugin), Arc::new(variable_renaming::VariableRenamingPlugin)]
}

use crate::error::Result;
use crate::ir::ctx::Ctx;
use crate::ir::ExprId;

/// `spec.writer.endsWithSemicolon(expr)` of the language spec of the current class, `None` for Java classes.
pub fn language_spec_ends_with_semicolon(ctx: &Ctx, expr: ExprId) -> Result<Option<bool>> {
  let cl = match &ctx.cur.class {
    Some(c) => c.clone(),
    None => return Ok(None),
  };
  match crate::api::plugin::language_spec(&cl) {
    Some(spec) => Ok(Some(spec.writer.ends_with_semicolon(ctx, expr)?)),
    None => Ok(None),
  }
}
