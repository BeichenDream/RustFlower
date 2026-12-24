//! Port of `EnumProcessor`.

use crate::code::code_constants::INIT_NAME;
use crate::error::Result;
use crate::ir::ctx::Ctx;
use crate::ir::WrapperId;
use crate::modules::decompiler::stats::statements::{find_first_data, is_invocation_init_constructor};
use crate::util::interpreter_util::make_unique_key;

/// `EnumProcessor.clearEnum(wrapper)`
pub fn clear_enum(ctx: &mut Ctx, wrapper: WrapperId) -> Result<()> {
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();

  // hide values/valueOf methods and super() invocations
  let methods: Vec<_> = ctx.wrapper(wrapper)?.methods.iter().copied().collect();
  for method in methods {
    let mt = ctx.method(method)?.method_struct.clone();
    let name = mt.name.as_str();
    let descriptor = mt.descriptor.as_str();

    if name == "values" {
      if descriptor == format!("()[L{};", cl.qualified_name) {
        ctx.wrapper_mut(wrapper)?.hidden_members.insert(make_unique_key(name, descriptor));
      }
    } else if name == "valueOf" {
      if descriptor == format!("(Ljava/lang/String;)L{};", cl.qualified_name) {
        ctx.wrapper_mut(wrapper)?.hidden_members.insert(make_unique_key(name, descriptor));
      }
    } else if name == INIT_NAME {
      let root = match ctx.method(method)?.root {
        Some(r) => r,
        None => return Err(crate::error::DecompError::null("constructor without root statement")),
      };
      if let Some(first_data) = find_first_data(ctx, root)? {
        let first = ctx.s(first_data)?.exprents.as_ref().and_then(|e| e.first().copied());
        if let Some(exprent) = first {
          if ctx.e(exprent)?.as_invocation().is_some() && is_invocation_init_constructor(ctx, exprent, method, wrapper, false)? {
            if let Some(e) = ctx.sm(first_data)?.exprents.as_mut() {
              e.remove(0);
            }
          }
        }
      }
    }
  }

  // hide synthetic fields of enum and it's constants
  for fd in cl.get_fields().iter() {
    if fd.is_synthetic() && fd.descriptor == format!("[L{};", cl.qualified_name) {
      ctx.wrapper_mut(wrapper)?.hidden_members.insert(make_unique_key(&fd.name, &fd.descriptor));
    }
  }
  Ok(())
}
