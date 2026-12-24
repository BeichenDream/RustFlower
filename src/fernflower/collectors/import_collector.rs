//! Port of `ImportCollector`: decides how class names are written and which imports are needed.

use std::collections::VecDeque;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};

use crate::error::Result;
use crate::fernflower::classes_processor::NodeType;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::ctx::Ctx;
use crate::ir::NodeId;
use crate::structs::struct_class::Outline;
use crate::util::text_buffer::TextBuffer;

const JAVA_LANG_PACKAGE: &str = "java.lang";

/// `ExprProcessor.UNREPRESENTABLE_TYPE_STRING`
pub const UNREPRESENTABLE_TYPE_STRING: &str = "<unrepresentable>";

#[derive(Debug, Clone, Default)]
pub struct ImportCollector {
  pub map_simple_names: HashMap<String, String>,
  pub set_not_imported_names: HashSet<String>,
  /// set of field names in this class and all its predecessors.
  pub set_field_names: HashSet<arcstr::ArcStr>,
  pub map_inner_class_names: InnerClassNames,
  pub current_package_slash: String,
  pub current_package_point: String,
  pub write_locked: bool,
  /// `KotlinImportCollector`: Kotlin's implicit imports are not written, imports have no `;`.
  pub kotlin: bool,
}

/// `mapInnerClassNames`: by class, the full names of the inner classes of the class, its super
/// classes and interfaces and of its enclosing classes by simple name. (The Java class copies the
/// map of the enclosing class for every nested class; here the entries of a class are a layer over
/// the layer of its enclosing class.)
#[derive(Debug, Clone, Default)]
pub struct InnerClassNames {
  /// (layer of the enclosing class, own entries)
  layers: Vec<(Option<usize>, HashMap<String, String>)>,
  by_class: HashMap<String, usize>,
}

impl InnerClassNames {
  /// The full name of the inner class with the given simple name in the context of the class.
  pub fn get(&self, class: &str, simple_name: &str) -> Option<&String> {
    let mut layer = self.by_class.get(class).copied();
    while let Some(i) = layer {
      let (enclosing, names) = self.layers.get(i)?;
      if let Some(full_name) = names.get(simple_name) {
        return Some(full_name);
      }
      layer = *enclosing;
    }
    None
  }
}

/// `KotlinImportCollector.AUTO_KOTLIN_IMPORTS`
pub const KOTLIN_AUTO_IMPORTS: [&str; 8] = ["annotation", "collections", "comparisons", "io", "jvm", "ranges", "sequences", "text"];

impl ImportCollector {
  /// `new KotlinImportCollector(this)`: the simple names of the classes Kotlin "overrides" refer to
  /// the Kotlin classes (so the Java classes need their full names).
  pub fn to_kotlin<'a>(&mut self, kotlin_classes: impl IntoIterator<Item = &'a str>) {
    self.kotlin = true;
    for class_name in kotlin_classes {
      let (package, simple) = match class_name.rfind('/') {
        Some(i) => (class_name.get(..i).unwrap_or(""), class_name.get(i + 1..).unwrap_or("")),
        None => ("", class_name),
      };
      if !self.map_simple_names.contains_key(simple) {
        self.map_simple_names.insert(simple.to_string(), package.replace('/', "."));
      }
    }
  }

  pub fn empty() -> Self {
    Self::default()
  }

  /// `new ImportCollector(root)`
  pub fn new(ctx: &Ctx, root: NodeId) -> Result<ImportCollector> {
    let root_node = ctx.node(root)?;
    let cl_name = root_node.class_struct.qualified_name.clone();
    let (current_package_slash, current_package_point) = match cl_name.rfind('/') {
      Some(index) => {
        let package_name = cl_name.get(..index).unwrap_or("");
        (format!("{}/", package_name), package_name.replace('/', "."))
      }
      None => (String::new(), String::new()),
    };

    let mut ic = ImportCollector {
      current_package_slash,
      current_package_point,
      ..Default::default()
    };

    let sctx = decompiler_context::struct_context();
    let mut processed: HashSet<String> = HashSet::new();
    // (the super classes as outlines: with `LOW_MEMORY` a class of another batch is known by it)
    let mut current = Some(Outline::Class(root_node.class_struct.clone()));
    while let Some(cls) = current {
      processed.insert(cls.qualified_name().to_string());
      // all field names for the current class ..
      cls.for_each_field_name(|name| {
        ic.set_field_names.insert(name.clone());
      });
      // .. and traverse through parent.
      current = match (cls.super_class_name(), &sctx) {
        (Some(sup), Some(sc)) => sc.outline(sup),
        _ => None,
      };
      if let Some(c) = &current {
        if processed.contains(c.qualified_name()) {
          current = None;
        }
      }
    }

    ic.collect_conflicting_short_names(ctx, root, None)?;
    Ok(ic)
  }

  fn collect_conflicting_short_names(&mut self, ctx: &Ctx, root: NodeId, enclosing: Option<usize>) -> Result<()> {
    let mut names = HashMap::new();
    get_super_class_inner_classes(ctx, root, &mut names)?;
    let node = ctx.node(root)?;
    let layer = self.map_inner_class_names.layers.len();
    self.map_inner_class_names.layers.push((enclosing, names));
    self.map_inner_class_names.by_class.insert(node.class_struct.qualified_name.clone(), layer);
    for nested in node.nested.clone() {
      self.collect_conflicting_short_names(ctx, nested, Some(layer))?;
    }
    Ok(())
  }

  pub fn set_write_locked(&mut self, locked: bool) {
    self.write_locked = locked;
  }

  /// `writeImports(buffer, addSeparator)`
  pub fn write_imports(&self, buffer: &mut TextBuffer, add_separator: bool) {
    if decompiler_context::get_option(prefs::REMOVE_IMPORTS) {
      return;
    }
    let imports = self.pack_imports();
    for line in &imports {
      buffer.append("import ").append(line);
      if !self.kotlin {
        buffer.append_char(';');
      }
      buffer.append_line_separator();
    }
    if add_separator && !imports.is_empty() {
      buffer.append_line_separator();
    }
  }

  pub fn pack_imports(&self) -> Vec<String> {
    let mut entries: Vec<(&String, &String)> = self.map_simple_names.iter().filter(|(k, v)| self.keep_import(k, v)).collect();
    entries.sort_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)));
    entries.into_iter().map(|(k, v)| format!("{}.{}", v, k)).collect()
  }

  /// Check whether to keep the given entry in the import list.
  fn keep_import(&self, key: &str, value: &str) -> bool {
    let keep = !self.set_not_imported_names.contains(key) && !value.is_empty() && value != JAVA_LANG_PACKAGE && value != self.current_package_point;
    if !keep || !self.kotlin {
      return keep;
    }
    // KotlinImportCollector.keepImport
    if value == "kotlin" {
      return false;
    }
    !KOTLIN_AUTO_IMPORTS.iter().any(|auto| value.strip_prefix("kotlin.") == Some(*auto))
  }
}

fn get_super_class_inner_classes(ctx: &Ctx, node: NodeId, names: &mut HashMap<String, String>) -> Result<()> {
  let sctx = match decompiler_context::struct_context() {
    Some(s) => s,
    None => return Ok(()),
  };
  let mut processed: HashSet<String> = HashSet::new();
  let mut queue: VecDeque<String> = VecDeque::new();
  // (the super types as outlines: with `LOW_MEMORY` a class of another batch is known by it)
  let mut current = Some(Outline::Class(ctx.node(node)?.class_struct.clone()));

  while let Some(cls) = current {
    processed.insert(cls.qualified_name().to_string());
    if let Some(sup) = cls.super_class_name() {
      queue.push_back(sup.to_string());
    }
    for i in cls.interface_names() {
      queue.push_back(i.clone());
    }

    // .. all inner classes for the current class ..
    cls.for_each_member_class(|simple, inner_name| {
      names.insert(simple.to_string(), inner_name.replace(['/', '$'], "."));
    });

    // .. and traverse through parent.
    current = None;
    while current.is_none() {
      let next = match queue.pop_front() {
        Some(n) => n,
        None => break,
      };
      current = sctx.outline(&next);
      if let Some(c) = &current {
        if processed.contains(c.qualified_name()) {
          // Class already processed, skipping.
          current = None;
        }
      }
    }
  }
  Ok(())
}

impl Ctx {
  /// `getShortNameInClassContext(classToName)`
  pub fn get_short_name_in_class_context(&mut self, class_to_name: &str) -> Result<String> {
    let short_name = self.get_short_name(class_to_name)?;
    if self.imports.set_field_names.contains(short_name.as_str()) {
      Ok(class_to_name.to_string())
    } else {
      Ok(short_name)
    }
  }

  /// `getShortName(fullName)`
  pub fn get_short_name(&mut self, full_name: &str) -> Result<String> {
    self.get_short_name_imported(full_name, true)
  }

  /// `getShortName(fullName, imported)`; a Java `null` result is rendered as `"null"`.
  pub fn get_short_name_imported(&mut self, full_name: &str, imported: bool) -> Result<String> {
    Ok(self.get_short_name_opt(full_name, imported)?.unwrap_or_else(|| "null".to_string()))
  }

  /// `getShortName(fullName, imported)`, `None` mirroring a Java `null` result.
  pub fn get_short_name_opt(&mut self, full_name: &str, imported: bool) -> Result<Option<String>> {
    let mut full_name = full_name.to_string();
    let mut result: Option<String> = None;

    if let Some(mut node_id) = self.class_node(&full_name.replace('.', "/")) {
      if self.node(node_id)?.class_struct.is_own() {
        let mut node = self.node(node_id)?;
        result = node.simple_name.clone();
        while let Some(parent) = node.parent {
          let pnode = self.node(parent)?;
          if pnode.simple_name.is_none() || node.type_ != NodeType::Member {
            break;
          }
          result = Some(format!("{}.{}", pnode.simple_name.clone().unwrap_or_default(), result.clone().unwrap_or_default()));
          node_id = parent;
          node = self.node(node_id)?;
        }

        if node.type_ == NodeType::Root {
          full_name = node.class_struct.qualified_name.replace('/', ".");
        } else {
          if result.is_none() && node.type_ == NodeType::Anonymous {
            result = Some(UNREPRESENTABLE_TYPE_STRING.to_string());
          }
          return Ok(result);
        }
      } else {
        full_name = full_name.replace('$', ".");
      }
    } else {
      full_name = full_name.replace('$', ".");
    }

    let mut short_name = full_name.clone();
    let mut package_name = String::new();

    let mut last_dot = full_name.rfind('.').map(|p| p as i64).unwrap_or(-1);
    if last_dot >= 0 {
      short_name = full_name.get(last_dot as usize + 1..).unwrap_or("").to_string();
      package_name = full_name.get(..last_dot as usize).unwrap_or("").to_string();
    }

    let sctx = decompiler_context::struct_context();
    // (with `LOW_MEMORY` the classes of other batches are not loaded: their names are known)
    let low_memory = decompiler_context::get_option(crate::fernflower::extern_::preferences::LOW_MEMORY);
    let has_class = |name: &str| -> bool {
      sctx.as_ref().map(|c| if low_memory { c.has_class(name) } else { c.get_class(name).is_some() }).unwrap_or(false)
    };

    // check for another class which could 'shadow' this one. Three cases:
    // 1) class with the same short name in the current package
    // 2) class with the same short name in the default package
    // 3) inner class with the same short name in the current class, a super class, or an implemented interface
    let mut exists_default_class = (has_class(&format!("{}{}", self.imports.current_package_slash, short_name))
      && package_name != self.imports.current_package_point)
      || (has_class(&short_name) && !self.imports.current_package_point.is_empty());

    let map_key: &str = match self.cur.node {
      Some(n) => &self.node(n)?.class_struct.qualified_name,
      None => "",
    };
    let inner_class_names = &self.imports.map_inner_class_names;
    let inner_class_name = |name: &str| inner_class_names.get(map_key, name);

    if !exists_default_class && inner_class_name(&short_name).map(|v| *v != full_name).unwrap_or(false) {
      // if the class being accessed is also an inner class
      // attempt to import the outer class and reference OuterClass.InnerClass
      if has_class(&format!("{}${}", package_name.replace('.', "/"), short_name)) {
        let search_end = if last_dot >= 1 { last_dot - 1 } else { -1 };
        last_dot = if search_end >= 0 {
          full_name.get(..=search_end as usize).and_then(|s| s.rfind('.')).map(|p| p as i64).unwrap_or(-1)
        } else {
          -1
        };
        if last_dot >= 0 {
          let ld = last_dot as usize;
          result = Some(full_name.get(ld + 1..).unwrap_or("").to_string());
          short_name = package_name.get(ld + 1..).unwrap_or("").to_string();
          package_name = package_name.get(..ld).unwrap_or("").to_string();

          if inner_class_name(&short_name)
            .map(|v| *v != format!("{}.{}", package_name, short_name))
            .unwrap_or(false)
          {
            exists_default_class = true;
            result = None;
          }
        }
      } else {
        exists_default_class = true;
      }
    }

    let simple_conflict = self.imports.map_simple_names.get(&short_name).map(|p| *p != package_name).unwrap_or(false);
    if exists_default_class || simple_conflict {
      //  don't return full name because if the class is a inner class, full name refers to the parent full name, not the child full name
      return Ok(Some(match result {
        None => full_name,
        Some(r) => {
          if package_name.is_empty() {
            r
          } else {
            format!("{}.{}", package_name, r)
          }
        }
      }));
    } else if !self.imports.map_simple_names.contains_key(&short_name) && !self.imports.write_locked {
      self.imports.map_simple_names.insert(short_name.clone(), package_name.clone());
      if !imported {
        self.imports.set_not_imported_names.insert(short_name.clone());
      }
    }

    Ok(Some(result.unwrap_or(short_name)))
  }

  /// Runs `f` with the import collector write-locked (`try (var lock = imports.lock())`).
  pub fn with_imports_locked<R>(&mut self, f: impl FnOnce(&mut Ctx) -> Result<R>) -> Result<R> {
    let prev = self.imports.write_locked;
    self.imports.write_locked = true;
    let r = f(self);
    self.imports.write_locked = prev;
    r
  }
}
