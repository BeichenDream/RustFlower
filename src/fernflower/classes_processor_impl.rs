//! `ClassesProcessor`: class tree construction (`loadClasses`), per class processing and writing.

use std::collections::VecDeque;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::sync::Arc;

use crate::api::plugin::{self as plugin_api, ClassPassLocation};
use crate::code::code_constants::*;
use crate::error::{DecompError, Result};
use crate::fernflower::classes_processor::{ClassNode, NodeType, AVERAGE_CLASS_SIZE};
use crate::fernflower::collectors::bytecode_source_mapper::BytecodeSourceMapper;
use crate::fernflower::collectors::import_collector::ImportCollector;
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::ir::compact::Capacity;
use crate::ir::ctx::Ctx;
use crate::ir::{NodeId, WrapperId};
use crate::structs::gen::var_type::{VarType, VARTYPE_OBJECT};
use crate::structs::struct_class::StructClass;
use crate::util::interpreter_util::make_unique_key;
use crate::util::text_buffer::TextBuffer;

/// `ClassesProcessor.Inner`
#[derive(Debug, Clone)]
struct Inner {
  simple_name: Option<String>,
  type_: NodeType,
  access_flags: i32,
  source: String,
  enclosing_name: Option<String>,
}

impl Inner {
  fn equal(o1: &Inner, o2: &Inner) -> bool {
    o1.type_ == o2.type_ && o1.access_flags == o2.access_flags && o1.simple_name == o2.simple_name && o1.enclosing_name == o2.enclosing_name
  }

  fn describe(&self) -> String {
    let t = match self.type_ {
      NodeType::Root => "ROOT",
      NodeType::Member => "MEMBER",
      NodeType::Anonymous => "ANONYMOUS",
      NodeType::Local => "LOCAL",
      NodeType::Lambda => "LAMBDA",
    };
    format!(
      "{} {} {} of {}",
      self.simple_name.as_deref().unwrap_or("null"),
      crate::fernflower::class_writer::get_modifiers(self.access_flags),
      t,
      self.enclosing_name.as_deref().unwrap_or("null")
    )
  }
}

pub use crate::fernflower::extern_::identifier_renamer::IdentifierRenamer;
use crate::fernflower::extern_::identifier_renamer::ElementType;

/// `ClassesProcessor`
#[derive(Debug, Default)]
pub struct ClassesProcessor {
  whitelist: HashSet<String>,
}

fn is_anonymous(cl: &StructClass, enclosing_cl: &StructClass) -> bool {
  // checking super class and interfaces
  let interfaces = cl.get_interfaces();
  if !interfaces.is_empty() {
    let has_non_trivial_super_class = match &cl.super_class {
      Some(sc) => VarType::from_signature_cl(sc.get_string(), true).map(|t| t != VARTYPE_OBJECT).unwrap_or(true),
      None => false,
    };
    if has_non_trivial_super_class || interfaces.len() > 1 {
      // can't have multiple 'sources'
      let message = format!("Inconsistent anonymous class definition: '{}'. Multiple interfaces and/or super class defined.", cl.qualified_name);
      decompiler_context::log(&message, Severity::Warn);
      return false;
    }
  } else if cl.super_class.is_none() {
    // neither interface nor super class defined
    let message = format!("Inconsistent anonymous class definition: '{}'. Neither interface nor super class defined.", cl.qualified_name);
    decompiler_context::log(&message, Severity::Warn);
    return false;
  }

  // FIXME: check constructors
  // FIXME: check enclosing class/method

  let pool = enclosing_cl.pool();

  let mut ref_counter = 0;
  let mut ref_not_new = false;

  let enclosing_method = cl.attributes.enclosing_method().and_then(|a| a.method_name.clone());

  // checking references in the enclosing class
  for mt in enclosing_cl.get_methods().iter() {
    if let Some(em) = &enclosing_method {
      if *em != mt.name {
        continue;
      }
    }

    match mt.get_instruction_sequence(pool) {
      Ok(Some(seq)) => {
        for instr in seq.iter() {
          let op0 = match instr.operand(0) {
            Ok(o) => o,
            Err(_) => continue,
          };
          match instr.opcode {
            OPC_CHECKCAST | OPC_INSTANCEOF => {
              if pool.get_primitive_constant(op0).map(|c| c.get_string() == cl.qualified_name).unwrap_or(false) {
                ref_counter += 1;
                ref_not_new = true;
              }
            }
            OPC_NEW | OPC_ANEWARRAY | OPC_MULTIANEWARRAY => {
              if pool.get_primitive_constant(op0).map(|c| c.get_string() == cl.qualified_name).unwrap_or(false) {
                ref_counter += 1;
              }
            }
            OPC_GETSTATIC | OPC_PUTSTATIC
              if pool.get_link_constant(op0).map(|c| c.classname.as_deref() == Some(cl.qualified_name.as_str())).unwrap_or(false) => {
                ref_counter += 1;
                ref_not_new = true;
              }
            _ => {}
          }
        }
      }
      Ok(None) => {}
      Err(_) => {
        let message = format!(
          "Could not read method while checking anonymous class definition: '{}', '{}'",
          enclosing_cl.qualified_name,
          make_unique_key(&mt.name, &mt.descriptor)
        );
        decompiler_context::log(&message, Severity::Warn);
        return false;
      }
    }

    if ref_counter > 1 || ref_not_new {
      let message = format!("Inconsistent references to the class '{}' which is supposed to be anonymous", cl.qualified_name);
      decompiler_context::log(&message, Severity::Warn);
      return false;
    }
  }

  true
}

fn compile_pattern(property: &str) -> Result<Option<regex::Regex>> {
  let re = decompiler_context::get_property_str(property);
  if re.is_empty() {
    return Ok(None);
  }
  // Matcher.matches(): the whole input must match
  regex::Regex::new(&format!("^(?:{})$", re))
    .map(Some)
    .map_err(|e| DecompError::illegal_argument(format!("invalid class name pattern '{}': {}", re, e)))
}

impl ClassesProcessor {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn add_whitelist(&mut self, prefix: &str) {
    self.whitelist.insert(prefix.to_string());
  }

  pub fn is_whitelisted(&self, cls: &str) -> bool {
    self.whitelist.is_empty() || self.whitelist.iter().any(|p| cls.starts_with(p.as_str()))
  }

  /// `loadClasses(renamer)`: builds the class node tree.
  pub fn load_classes(&self, ctx: &mut Ctx, renamer: Option<&dyn IdentifierRenamer>) -> Result<()> {
    let mut map_inner_classes: HashMap<String, Inner> = HashMap::new();
    let mut map_nested_class_references: HashMap<String, HashSet<String>> = HashMap::new();
    let mut map_enclosing_class_references: HashMap<String, HashSet<String>> = HashMap::new();
    let mut map_new_simple_names: HashMap<String, String> = HashMap::new();

    let b_decompile_inner = decompiler_context::get_option(prefs::DECOMPILE_INNER);
    let verify_anonymous_classes = decompiler_context::get_option(prefs::VERIFY_ANONYMOUS_CLASSES);

    let excluded = compile_pattern(prefs::EXCLUDED_CLASSES)?;
    let included = compile_pattern(prefs::INCLUDED_CLASSES)?;

    let sctx = decompiler_context::struct_context().ok_or_else(|| DecompError::illegal_state("no struct context"))?;

    // Filter any duplicate classes
    let own_classes = sctx.get_own_classes()?;
    let mut classes: Vec<Arc<StructClass>> = Vec::new();
    let mut names: HashSet<String> = HashSet::new();

    for cl in own_classes {
      if names.insert(cl.qualified_name.clone()) {
        classes.push(cl);
      } else {
        decompiler_context::log(&format!("Skipping processing already existing class: {}", cl.qualified_name), Severity::Error);
      }
    }

    // create class nodes
    for cl in &classes {
      // Include & exclude
      if let Some(m) = &excluded {
        if m.is_match(&cl.qualified_name) {
          continue;
        }
      }
      if let Some(m) = &included {
        if !m.is_match(&cl.qualified_name) {
          continue;
        }
      }

      if ctx.map_root_classes.contains_key(&cl.qualified_name) {
        continue;
      }
      if b_decompile_inner {
        if let Some(entries) = cl.attributes.inner_classes() {
          for entry in entries {
            let inner_name = entry.inner_name.clone();

            // original simple name
            let mut simple_name = entry.simple_name.clone();
            if let Some(saved) = map_new_simple_names.get(&inner_name) {
              simple_name = Some(saved.clone());
            } else if let (Some(sn), Some(r)) = (&simple_name, renamer) {
              if r.to_be_renamed(ElementType::Class, sn, None, None) {
                let n = r.get_next_class_name(&inner_name, Some(sn));
                map_new_simple_names.insert(inner_name.clone(), n.clone());
                simple_name = Some(n);
              }
            }

            let mut rec = Inner {
              simple_name,
              type_: if entry.simple_name_idx == 0 {
                NodeType::Anonymous
              } else if entry.outer_name_idx == 0 {
                NodeType::Local
              } else {
                NodeType::Member
              },
              access_flags: entry.access_flags,
              source: cl.qualified_name.clone(),
              enclosing_name: None,
            };

            if let Some(en) = &entry.enclosing_name {
              rec.enclosing_name = Some(en.clone());
            } else if let Some(inn) = sctx.get_class(&entry.inner_name) {
              if let Some(attr) = inn.attributes.enclosing_method() {
                rec.enclosing_name = Some(attr.class_name.clone());
              }
            }

            // nested class type
            if entry.simple_name.is_none() {
              rec.type_ = NodeType::Anonymous;
            } else {
              match sctx.get_class(&entry.inner_name) {
                // A referenced library that was not added to the context, make assumptions
                None => rec.type_ = NodeType::Member,
                Some(inn) => match inn.attributes.enclosing_method() {
                  Some(attr) if attr.method_name.is_some() => rec.type_ = NodeType::Local,
                  _ => rec.type_ = NodeType::Member,
                },
              }
            }

            // enclosing class
            let encl_class_name = if entry.outer_name_idx != 0 { entry.enclosing_name.clone() } else { Some(cl.qualified_name.clone()) };
            let encl_class_name = match encl_class_name {
              Some(e) if e != inner_name => e,
              _ => continue, // invalid name or self reference
            };
            if decompiler_context::get_option(prefs::VALIDATE_INNER_CLASSES_NAMES)
              && rec.type_ == NodeType::Member
              && inner_name != format!("{}${}", encl_class_name, entry.simple_name.as_deref().unwrap_or("null"))
            {
              continue; // not a real inner class
            }

            let own_enclosing = sctx.get_class(&encl_class_name).map(|c| c.is_own()).unwrap_or(false);
            if !own_enclosing {
              continue; // own classes only
            }
            match map_inner_classes.get(&inner_name) {
              None => {
                map_inner_classes.insert(inner_name.clone(), rec.clone());
              }
              Some(existing_rec) => {
                if !Inner::equal(existing_rec, &rec) {
                  let prio = |r: &Inner| {
                    if r.source == inner_name {
                      1
                    } else if r.source == encl_class_name {
                      2
                    } else {
                      3
                    }
                  };
                  let old_priority = prio(existing_rec);
                  let new_priority = prio(&rec);
                  if decompiler_context::get_option(prefs::WARN_INCONSISTENT_INNER_CLASSES) {
                    decompiler_context::log(&format!("Inconsistent inner class entries for {}!", inner_name), Severity::Warn);
                    decompiler_context::log(&format!("  {}: {}", existing_rec.source, existing_rec.describe()), Severity::Warn);
                    decompiler_context::log(&format!("  {}: {}", rec.source, rec.describe()), Severity::Warn);
                    if new_priority < old_priority {
                      decompiler_context::log(&format!("Changing mapping to {} -> {}", inner_name, rec.describe()), Severity::Warn);
                    }
                  }
                  if new_priority < old_priority {
                    map_inner_classes.insert(inner_name.clone(), rec.clone());
                  }
                }
              }
            }

            // reference to the nested class
            map_nested_class_references.entry(encl_class_name.clone()).or_default().insert(inner_name.clone());
            // reference to the enclosing class
            map_enclosing_class_references.entry(inner_name.clone()).or_default().insert(encl_class_name.clone());
          }
        }
      }

      if self.is_whitelisted(&cl.qualified_name) {
        let mut node = ClassNode::new(NodeType::Root, cl.clone());
        node.access = cl.access_flags;
        let id = ctx.add_node(node);
        ctx.put_root_class(cl.qualified_name.clone(), id);
      }
    }

    if b_decompile_inner {
      // connect nested classes
      let mut roots: Vec<String> = ctx.map_root_classes.keys().cloned().collect();
      roots.sort();
      for key in roots {
        // root class?
        if map_inner_classes.contains_key(&key) {
          continue;
        }
        let mut set_visited: HashSet<String> = HashSet::new();
        let mut stack: VecDeque<String> = VecDeque::new();

        stack.push_back(key.clone());
        set_visited.insert(key.clone());

        while let Some(super_class) = stack.pop_front() {
          let super_node = match ctx.class_node(&super_class) {
            Some(n) => n,
            None => continue,
          };

          let set_nested_classes = match map_nested_class_references.get(&super_class) {
            Some(s) => s.clone(),
            None => continue,
          };
          let scl = ctx.node(super_node)?.class_struct.clone();
          let entries = match scl.attributes.inner_classes() {
            Some(e) if !e.is_empty() => e,
            _ => {
              decompiler_context::log(&format!("{} does not contain inner classes!", super_class), Severity::Warn);
              continue;
            }
          };

          for entry in entries {
            let nested_class = entry.inner_name.clone();
            if !set_nested_classes.contains(&nested_class) {
              continue;
            }

            let rec = match map_inner_classes.get(&nested_class) {
              Some(r) => r.clone(),
              None => return Err(DecompError::null(format!("inner class record {} not found", nested_class))),
            };
            if rec.enclosing_name.as_deref() != Some(scl.qualified_name.as_str()) {
              continue;
            }

            if !set_visited.insert(nested_class.clone()) {
              continue;
            }

            let nested_node = match ctx.class_node(&nested_class) {
              Some(n) => n,
              None => {
                decompiler_context::log(&format!("Nested class {} missing!", nested_class), Severity::Warn);
                continue;
              }
            };

            //if ((Integer)arr[2] == ClassNode.CLASS_MEMBER) {
            // FIXME: check for consistent naming
            //}

            {
              let nn = ctx.node_mut(nested_node)?;
              nn.simple_name = rec.simple_name.clone();
              nn.type_ = rec.type_;
              // anonymous classes inside of lambdas report the outer method as the enclosing method
              // clear it here, so it gets set to the lambda method later
              // this is crucial for naming the local variables correctly
              // FIXME: figure out a better way of detecting when this information is incorrect and when not
              if nn.type_ == NodeType::Anonymous {
                nn.enclosing_method = None;
              }
              nn.access = rec.access_flags;
            }

            // sanity checks of the class supposed to be anonymous
            let ncs = ctx.node(nested_node)?.class_struct.clone();
            if verify_anonymous_classes && ctx.node(nested_node)?.type_ == NodeType::Anonymous && !is_anonymous(&ncs, &scl) {
              ctx.node_mut(nested_node)?.type_ = NodeType::Local;
            }

            let ntype = ctx.node(nested_node)?.type_;
            if ntype == NodeType::Anonymous {
              // remove static if anonymous class (a common compiler bug)
              let act = match ncs.get_interface(0) {
                Some(i) => VarType::from_signature_cl(i, true)?,
                None => {
                  let sc = ncs.super_class.as_ref().ok_or_else(|| DecompError::null("anonymous class without super class"))?;
                  VarType::from_signature_cl(sc.get_string(), true)?
                }
              };
              let nn = ctx.node_mut(nested_node)?;
              nn.access &= !ACC_STATIC;
              nn.anonymous_class_type = Some(act);
            } else if ntype == NodeType::Local {
              // only abstract and final are permitted (a common compiler bug)
              let mut allowed_flags = ACC_ABSTRACT | ACC_FINAL;
              // in java 16 we have local interfaces and enums
              if scl.get_version().has_local_enums_and_interfaces() {
                allowed_flags |= ACC_INTERFACE | ACC_ENUM;
                if (ctx.node(nested_node)?.access & ACC_ENUM) != 0 {
                  allowed_flags |= ACC_STATIC;
                }
              }
              ctx.node_mut(nested_node)?.access &= allowed_flags;
            }

            ctx.node_mut(super_node)?.nested.push(nested_node);
            ctx.node_mut(nested_node)?.parent = Some(super_node);

            let refs = map_enclosing_class_references.get(&nested_class).cloned().unwrap_or_default();
            ctx.node_mut(nested_node)?.enclosing_classes.extend(refs);

            stack.push_back(nested_class);
          }
          crate::fernflower::rels::lambda_processor::sort_nested(ctx, super_node)?;
        }
      }
    }
    Ok(())
  }

  /// `processClass(cl)`: decompiles all methods of a top level class and its nested classes.
  pub fn process_class(&self, ctx: &mut Ctx, cl: &Arc<StructClass>) -> Result<()> {
    let root = ctx.class_node(&cl.qualified_name).ok_or_else(|| DecompError::null(format!("class node {} not found", cl.qualified_name)))?;
    if ctx.node(root)?.type_ != NodeType::Root {
      return Ok(());
    }

    let package_info = cl.is_synthetic() && ctx.node(root)?.simple_name.as_deref() == Some("package-info");
    let module_info = cl.has_modifier(ACC_MODULE) && cl.attributes.module().is_some();

    let logger = decompiler_context::logger();
    logger.start_processing_class(&cl.qualified_name);

    // every class is processed in a new context (`ContextUnit.setContext`): the `CURRENT_*`
    // properties are only set later (by `ClassWrapper.init`)
    ctx.activate_arena(root);
    ctx.cur = crate::ir::ctx::Current::default();
    // DecompilerContext.startClass(importCollector)
    ctx.imports = ImportCollector::new(ctx, root)?;
    ctx.counter = ctx.new_counter();
    ctx.mapper = BytecodeSourceMapper::new();

    let res = (|| -> Result<()> {
      if !package_info && !module_info {
        plugin_api::run_class_passes(ctx, ClassPassLocation::BeforeProcessing, root)?;
        crate::fernflower::rels::lambda_processor::process_class(ctx, root)?;

        // add simple class names to implicit import
        add_class_name_to_import(ctx, root)?;

        let spec = plugin_api::language_spec(cl);

        // build wrappers for all nested classes (that's where actual processing takes place)
        init_wrappers(ctx, root, spec.as_deref())?;

        match &spec {
          None => {
            // Java specific last minute processing
            crate::fernflower::rels::nested_class_processor::process_class(ctx, root, root)?;

            crate::fernflower::rels::nested_member_access::NestedMemberAccess::new().propagate_member_access(ctx, root)?;
          }
          Some(s) => {
            if let Some(rp) = &s.root_processor {
              rp.run(ctx, root)?;
            }
          }
        }

        plugin_api::run_class_passes(ctx, ClassPassLocation::AfterProcessing, root)?;
      }
      Ok(())
    })();

    if res.is_ok() {
      // (the class is written next: the capacity is used again)
      compact_arena(ctx, cl, Capacity::Keep);
    }
    logger.end_processing_class();
    res
  }

  /// `writeClass(cl, buffer)`
  pub fn write_class(&self, ctx: &mut Ctx, cl: &Arc<StructClass>, buffer: &mut TextBuffer) -> Result<()> {
    let root = ctx.class_node(&cl.qualified_name).ok_or_else(|| DecompError::null(format!("class node {} not found", cl.qualified_name)))?;
    if ctx.node(root)?.type_ != NodeType::Root {
      return Ok(());
    }

    let package_info = cl.is_synthetic() && ctx.node(root)?.simple_name.as_deref() == Some("package-info");
    let module_info = cl.has_modifier(ACC_MODULE) && cl.attributes.module().is_some();

    let logger = decompiler_context::logger();
    logger.start_reading_class(&cl.qualified_name);

    // the class is written in its own context, as left by processing
    ctx.activate_arena(root);

    let res = (|| -> Result<()> {
      if package_info {
        crate::fernflower::class_writer::package_info_to_java(ctx, cl, buffer)?;

        let imports = ctx.imports.clone();
        imports.write_imports(buffer, false);
      } else if module_info {
        let mut module_buffer = TextBuffer::with_capacity(AVERAGE_CLASS_SIZE);
        crate::fernflower::class_writer::module_info_to_java(ctx, cl, &mut module_buffer)?;

        let imports = ctx.imports.clone();
        imports.write_imports(buffer, true);

        buffer.append_buffer(module_buffer)?;
      } else {
        let spec = plugin_api::language_spec(cl);
        let mut class_buffer = TextBuffer::with_capacity(AVERAGE_CLASS_SIZE);

        plugin_api::run_class_passes(ctx, ClassPassLocation::BeforeWriting, root)?;

        match &spec {
          Some(s) => s.writer.write_class(ctx, root, &mut class_buffer, 0)?,
          None => crate::fernflower::class_writer::write_class(ctx, root, &mut class_buffer, 0)?,
        }
        class_buffer.reformat()?;

        let sctx = decompiler_context::struct_context();
        for ((class_name, method_key), mut tracer) in class_buffer.get_tracers()? {
          // get the class by name
          if let Some(clazz) = sctx.as_ref().and_then(|c| c.get_class(&class_name)) {
            if let Some(method) = clazz.get_method_by_key(&method_key) {
              tracer.set_line_number_table(method.attributes.line_number_table().map(|v| v.to_vec()));
              ctx.mapper.add_tracer(&class_name, &method_key, &mut tracer);
            }
          }
        }

        match &spec {
          Some(s) => s.writer.write_class_header(ctx, cl, buffer)?,
          None => crate::fernflower::class_writer::write_class_header(ctx, cl, buffer)?,
        }
        let offset_lines = buffer.count_lines();

        buffer.append_buffer(class_buffer)?;

        if decompiler_context::get_option(prefs::BYTECODE_SOURCE_MAPPING) {
          ctx.mapper.add_total_offset(offset_lines);
          if decompiler_context::get_option(prefs::DUMP_ORIGINAL_LINES) {
            let mapping = ctx.mapper.get_original_lines_mapping();
            buffer.dump_original_line_numbers(&mapping);
          }
          if decompiler_context::get_option(prefs::UNIT_TEST_MODE) {
            buffer.append_line_separator();
            ctx.mapper.dump_mapping(buffer, true);
          }
        }
      }
      Ok(())
    })();

    // destroyWrappers(root)
    ctx.node_mut(root)?.wrapper = None;
    for mt in cl.get_methods().iter() {
      ctx.clear_variable_namer(mt);
    }
    // the code of the top-level class itself is garbage now (the nested classes stay: other
    // classes may still write their anonymous classes etc.)
    if res.is_ok() {
      compact_arena(ctx, cl, Capacity::Release);
    }
    logger.end_reading_class();
    res
  }
}

/// Frees the IR of the active arena that is no longer reachable (Java's garbage collection, see
/// [`Ctx::compact_arena`]). A failure leaves the arena unchanged.
fn compact_arena(ctx: &mut Ctx, cl: &Arc<StructClass>, capacity: Capacity) {
  if let Err(e) = ctx.compact_arena(capacity) {
    decompiler_context::log_err(&format!("Could not free the unused code of class {}", cl.qualified_name), Severity::Warn, &e);
  }
}

fn init_wrappers(ctx: &mut Ctx, node: NodeId, spec: Option<&crate::api::plugin::LanguageSpec>) -> Result<()> {
  let _g = crate::util::depth::guard()?;
  if ctx.node(node)?.type_ == NodeType::Lambda {
    return Ok(());
  }

  let nested = ctx.node(node)?.nested.clone();
  let mut nested_copy = nested.clone();

  for nd in &nested {
    if should_init_early(ctx, *nd)? {
      init_wrappers(ctx, *nd, spec)?;
      if let Some(p) = nested_copy.iter().position(|x| x == nd) {
        nested_copy.remove(p);
      }
    }
  }

  let cs = ctx.node(node)?.class_struct.clone();
  let wid = WrapperId(ctx.wrappers.len() as u32);
  let mut wrapper = crate::fernflower::rels::class_wrapper::ClassWrapper::new(node, cs);
  wrapper.arena_owner = ctx.arena_owner;
  if let Some(owner) = ctx.arena_owner {
    ctx.wrappers_by_owner.entry(owner).or_default().push(wid);
  }
  ctx.wrappers.push(wrapper);
  crate::fernflower::rels::class_wrapper_init::init(ctx, wid, spec)?;

  ctx.node_mut(node)?.wrapper = Some(wid);

  for nd in nested_copy {
    init_wrappers(ctx, nd, spec)?;
  }
  Ok(())
}

/// Check for synthetic classes that hold switchmaps and assert fields
fn should_init_early(ctx: &Ctx, node: NodeId) -> Result<bool> {
  let cs = &ctx.node(node)?.class_struct;
  if cs.has_modifier(ACC_SYNTHETIC) {
    let methods = cs.get_methods();
    if methods.len() == 1 && methods.first().map(|m| m.name == CLINIT_NAME).unwrap_or(false) {
      let sfs = crate::modules::decompiler::switch_helper::STATIC_FINAL_SYNTHETIC;
      return Ok(cs.get_fields().iter().all(|f| (f.descriptor == "[I" || f.descriptor == "Z") && f.has_modifier(sfs)));
    }
  }
  Ok(false)
}

fn add_class_name_to_import(ctx: &mut Ctx, node: NodeId) -> Result<()> {
  let _g = crate::util::depth::guard()?;
  let n = ctx.node(node)?.clone();
  if let Some(sn) = &n.simple_name {
    if !sn.is_empty() {
      let name = if n.type_ == NodeType::Root { n.class_struct.qualified_name.clone() } else { sn.clone() };
      ctx.get_short_name_imported(&name, false)?;
    }
  }

  for nd in n.nested {
    add_class_name_to_import(ctx, nd)?;
  }
  Ok(())
}
