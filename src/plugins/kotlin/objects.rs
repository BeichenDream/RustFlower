//! Ports of `KotlinObjectProcessors` and `KEnumProcessor`.

use std::sync::Arc;

use crate::error::{DecompError, Result};
use crate::ir::ctx::Ctx;
use crate::ir::{NodeId, WrapperId};
use crate::modules::decompiler::enum_processor;
use crate::modules::decompiler::exps::ExprKind;
use crate::util::interpreter_util::make_unique_key;

use super::chooser;
use super::kstruct::{self, KElement, KHiddenElement};
use super::metadata::flags::CLASS_KIND;
use super::metadata::proto::ClassKind;

const ENUM_ENTRIES: &str = "Lkotlin/enums/EnumEntries;";

fn wrapper_of(ctx: &Ctx, node: NodeId) -> Result<WrapperId> {
  ctx.node_wrapper(node)?.ok_or_else(|| DecompError::null("class without wrapper"))
}

/// `wrapper.getStaticFieldInitializers().getWithKey(key) instanceof NewExprent`
fn static_initializer_is_new(ctx: &Ctx, wrapper: WrapperId, key: &str) -> Result<bool> {
  match ctx.wrapper(wrapper)?.static_field_initializers.get_with_key(&key.to_string()) {
    Some(e) => Ok(matches!(ctx.e(*e)?.kind, ExprKind::New(_))),
    None => Ok(false),
  }
}

/// `KotlinObjectProcessors.parseWithCompanion(node)`
pub fn parse_with_companion(ctx: &mut Ctx, node: NodeId) -> Result<()> {
  let wrapper = wrapper_of(ctx, node)?;
  let cl = ctx.node(node)?.class_struct.clone();

  let kt_data = kstruct::kelement_of_class(&cl);
  let cls = match kt_data.as_deref() {
    Some(KElement::Class(cls)) if cls.proto.companion_object_name.is_some() => cls,
    _ => return Ok(()),
  };
  let name = cls.resolver()?.resolve(cls.proto.companion_object_name())?;
  let mut companion = None;
  for n in ctx.node(node)?.nested.clone() {
    if ctx.node(n)?.simple_name.as_deref() == Some(name.as_str()) {
      companion = Some(n);
      break;
    }
  }
  let companion = match companion {
    Some(c) => c,
    None => return Ok(()),
  };

  // Re-parse companion data to associate non-companion entries
  let companion_struct = ctx.node(companion)?.class_struct.clone();
  chooser::parse_metadata_for(&companion_struct);
  let companion_data = kstruct::kelement_of_class(&companion_struct);
  let companion_cls = match companion_data.as_deref() {
    Some(KElement::Class(c)) => c,
    _ => return Err(DecompError::illegal_state(format!("Companion object of {} is not a class", cl.qualified_name))),
  };
  let resolver = companion_cls.resolver.as_deref();
  kstruct::parse_functions(&companion_struct, resolver, companion_cls.proto.type_table.as_ref(), &companion_cls.proto.function, false, Some(&cl))?;
  kstruct::parse_properties(&companion_struct, &companion_cls.proto.property, resolver, Some(&cl))?;

  // Mark the companion field as hidden
  let companion_desc = format!("L{};", companion_struct.qualified_name);
  for fd in kstruct::class_fields(&cl) {
    if fd.descriptor == companion_desc {
      let key = make_unique_key(&fd.name, &fd.descriptor);
      if static_initializer_is_new(ctx, wrapper, &key)? {
        // Likely companion object - no other construction should exist for a companion
        fd.plugin_data.put(kstruct::KELEMENT_KEY, Arc::new(KElement::Hidden(KHiddenElement::CompanionInstance)));
        break;
      }
    }
  }
  Ok(())
}

/// `KotlinObjectProcessors.markObjectInstance(wrapper)`
pub fn mark_object_instance(ctx: &mut Ctx, wrapper: WrapperId) -> Result<()> {
  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
  let kt_data = kstruct::kelement_of_class(&cl);

  let cls = match kt_data.as_deref() {
    Some(KElement::Class(cls)) => cls,
    _ => return Ok(()),
  };

  if CLASS_KIND.get(cls.flags()) != Some(ClassKind::Object) {
    return Ok(());
  }

  let own_desc = format!("L{};", cl.qualified_name);
  for fd in kstruct::class_fields(&cl) {
    if fd.descriptor == own_desc {
      let key = make_unique_key(&fd.name, &fd.descriptor);
      if static_initializer_is_new(ctx, wrapper, &key)? {
        fd.plugin_data.put(kstruct::KELEMENT_KEY, Arc::new(KElement::Hidden(KHiddenElement::ObjectInstance)));
        break;
      }
    }
  }
  Ok(())
}

/// `KEnumProcessor.clearEnum(wrapper)`
pub fn clear_enum(ctx: &mut Ctx, wrapper: WrapperId) -> Result<()> {
  enum_processor::clear_enum(ctx, wrapper)?;

  let cl = ctx.wrapper(wrapper)?.class_struct.clone();
  for fd in kstruct::class_fields(&cl) {
    if fd.is_synthetic() && fd.descriptor == ENUM_ENTRIES {
      let key = make_unique_key(&fd.name, &fd.descriptor);
      ctx.wrapper_mut(wrapper)?.hidden_members.insert(key);
    }
  }
  Ok(())
}
