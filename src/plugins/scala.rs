//! Port of the `scala` plugin. It has no passes of its own (Scala classes are decompiled as Java)
//! and is not part of the Vineflower distribution, so it is not a built-in plugin.

use crate::api::plugin::Plugin;

/// `ScalaPlugin`
pub struct ScalaPlugin;

impl Plugin for ScalaPlugin {
  fn id(&self) -> &str {
    "Scala"
  }

  fn description(&self) -> &str {
    "Detects and decompiles Scala class files."
  }
}
