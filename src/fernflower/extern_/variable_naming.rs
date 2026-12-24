//! Ports of `IVariableNameProvider`, `IVariableNamingFactory` and `IdentityRenamerFactory`.

use std::any::Any;
use foldhash::HashMap;
use std::sync::Arc;

use crate::util::IndexMap;

use crate::code::code_constants::{ACC_ABSTRACT, ACC_NATIVE};
use crate::error::Result;
use crate::ir::ctx::Ctx;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::gen::var_type::VarType;
use crate::structs::struct_class::StructMethod;

/// Variables handed to [`VariableNameProvider::rename`]: type (if known) and cast type name.
pub type RenameInput = IndexMap<VarVersionPair, (Option<VarType>, String)>;

/// The new names returned by [`VariableNameProvider::rename`] (create with `default()` or
/// `collect()`).
pub type RenamedVariables = HashMap<VarVersionPair, String>;

/// `IVariableNameProvider`. Names are `Option`s where the Java names may be `null`.
pub trait VariableNameProvider: Send {
  /// New names of the given variables, `None` to keep all names.
  fn rename(&mut self, variables: &RenameInput) -> Result<Option<RenamedVariables>>;

  fn rename_abstract_parameter(&mut self, name: Option<&str>, _index: i32) -> Option<String> {
    name.map(str::to_string)
  }

  /// `renameParameter(flags, type, name, index)`. The context is the one of the class being
  /// written (type names go through its import collector).
  fn rename_parameter(&mut self, _ctx: &mut Ctx, flags: i32, _var_type: &VarType, name: Option<&str>, index: i32) -> Result<Option<String>> {
    Ok(default_rename_parameter(self, flags, name, index))
  }

  fn add_parent_context(&mut self, parent: &dyn VariableNameProvider) -> Result<()>;

  fn as_any(&self) -> &dyn Any;
}

/// The default implementation of `IVariableNameProvider.renameParameter`.
pub fn default_rename_parameter<P: VariableNameProvider + ?Sized>(provider: &mut P, flags: i32, name: Option<&str>, index: i32) -> Option<String> {
  if (flags & (ACC_ABSTRACT | ACC_NATIVE)) != 0 {
    return provider.rename_abstract_parameter(name, index);
  }
  name.map(str::to_string)
}

/// `IVariableNamingFactory`
pub trait VariableNamingFactory: Send + Sync {
  fn create_factory(&self, method: &Arc<StructMethod>) -> Box<dyn VariableNameProvider>;
}

/// `IdentityRenamerFactory`: keeps all names.
#[derive(Debug, Default, Clone, Copy)]
pub struct IdentityRenamer;

impl VariableNameProvider for IdentityRenamer {
  fn rename(&mut self, _variables: &RenameInput) -> Result<Option<RenamedVariables>> {
    Ok(None)
  }

  fn add_parent_context(&mut self, _parent: &dyn VariableNameProvider) -> Result<()> {
    Ok(())
  }

  fn as_any(&self) -> &dyn Any {
    self
  }
}

impl VariableNamingFactory for IdentityRenamer {
  fn create_factory(&self, _method: &Arc<StructMethod>) -> Box<dyn VariableNameProvider> {
    Box::new(IdentityRenamer)
  }
}

/// Key of the per-method name provider (`StructMethod.renamer`).
pub fn namer_key(mt: &StructMethod) -> String {
  format!("{} {} {}", mt.class_qualified_name, mt.name, mt.descriptor)
}
