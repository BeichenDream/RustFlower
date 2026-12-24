//! Port of the `variable-renaming` plugin: renames variables with a common naming scheme
//! (`VariableRenamingPlugin`, `VariableRenamingOptions` and `Renamers`).

pub mod jad_name_provider;
pub mod tiny_name_provider;

use foldhash::{HashMap, HashMapExt};
use std::sync::{Arc, LazyLock, RwLock};

use crate::api::plugin::{Plugin, PluginOptions};
use crate::code::code_constants::ACC_STATIC;
use crate::error::Result;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences::{OptionInfo, OptionType};
use crate::fernflower::extern_::variable_naming::VariableNamingFactory;
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::struct_class::StructMethod;

/// `VariableRenamingOptions.VARIABLE_RENAMER`
pub const VARIABLE_RENAMER: &str = "variable-renaming";
/// `VariableRenamingOptions.RENAME_PARAMETERS`
pub const RENAME_PARAMETERS: &str = "rename-parameters";
/// `VariableRenamingOptions.USE_JAD_VARNAMING`
pub const USE_JAD_VARNAMING: &str = "jad-style-variable-naming";
/// `VariableRenamingOptions.USE_JAD_PARAMETER_NAMING`
pub const USE_JAD_PARAMETER_NAMING: &str = "jad-style-parameter-naming";

/// `Renamers.PROVIDERS`, with the providers `VariableRenamingPlugin` registers.
static PROVIDERS: LazyLock<RwLock<HashMap<String, Arc<dyn VariableNamingFactory>>>> = LazyLock::new(|| {
  let mut providers: HashMap<String, Arc<dyn VariableNamingFactory>> = HashMap::new();
  providers.insert("jad".to_string(), Arc::new(jad_name_provider::JadNameProviderFactory));
  providers.insert("tiny".to_string(), Arc::new(tiny_name_provider::TinyNameProviderFactory));
  RwLock::new(providers)
});

/// `Renamers.registerProvider(name, factory)`
pub fn register_provider(name: &str, factory: Arc<dyn VariableNamingFactory>) {
  if let Ok(mut providers) = PROVIDERS.write() {
    providers.insert(name.to_string(), factory);
  }
}

/// `Renamers.get(name)`
pub fn get_provider(name: &str) -> Option<Arc<dyn VariableNamingFactory>> {
  PROVIDERS.read().ok().and_then(|providers| providers.get(name).cloned())
}

/// `VariableRenamingPlugin`
pub struct VariableRenamingPlugin;

impl Plugin for VariableRenamingPlugin {
  fn id(&self) -> &str {
    "VariableRenaming"
  }

  fn description(&self) -> &str {
    "Allows automatic renaming of variables with a common naming scheme."
  }

  fn get_plugin_options(&self) -> Option<PluginOptions> {
    Some(PluginOptions {
      // the default of VARIABLE_RENAMER is null, which is the same as no value
      defaults: vec![
        (RENAME_PARAMETERS.to_string(), "0".to_string()),
        (USE_JAD_VARNAMING.to_string(), "0".to_string()),
        (USE_JAD_PARAMETER_NAMING.to_string(), "0".to_string()),
      ],
      options: vec![
        OptionInfo {
          key: VARIABLE_RENAMER,
          name: "Variable Renaming",
          description: "Use a custom renamer for variable names. Built-in options include \"jad\" and \"tiny\".",
          short_name: None,
          type_: Some(OptionType::String),
          dynamic_default: None,
        },
        OptionInfo {
          key: RENAME_PARAMETERS,
          name: "Rename Parameters",
          description: "Use the custom renamer for parameters in addition to locals.",
          short_name: None,
          type_: Some(OptionType::Boolean),
          dynamic_default: None,
        },
        OptionInfo {
          key: USE_JAD_VARNAMING,
          name: "[Deprecated] JAD-Style Variable Naming",
          description: "Use JAD-style variable naming. Deprecated, set \"variable-renamer=jad\" instead.",
          short_name: None,
          type_: Some(OptionType::Boolean),
          dynamic_default: None,
        },
        OptionInfo {
          key: USE_JAD_PARAMETER_NAMING,
          name: "[Deprecated] JAD-Style Parameter Naming",
          description: "Alias for \"rename-parameters\". Deprecated, use that option instead.",
          short_name: None,
          type_: Some(OptionType::Boolean),
          dynamic_default: None,
        },
      ],
    })
  }

  fn get_renaming_factory(&self) -> Option<Arc<dyn VariableNamingFactory>> {
    if let Some(name) = decompiler_context::get_property(VARIABLE_RENAMER) {
      return get_provider(&name);
    }

    // Honor legacy option
    if decompiler_context::get_option(USE_JAD_VARNAMING) {
      return get_provider("jad");
    }

    None
  }
}

/// The number of local variable slots taken by `this` and the parameters of a method (the
/// variables below are parameters for the name providers).
fn parameter_slots(method: &StructMethod) -> Result<i32> {
  let mut params = 0;
  if (method.access_flags & ACC_STATIC) != ACC_STATIC {
    params += 1;
  }

  let md = MethodDescriptor::parse(&method.descriptor)?;
  for param in md.params.iter() {
    params += param.stack_size;
  }
  Ok(params)
}
