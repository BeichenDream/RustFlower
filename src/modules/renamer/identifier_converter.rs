//! Port of `IdentifierConverter` and `ClassWrapperNode`: renames classes, methods and fields that the
//! identifier renamer rejects (e.g. obfuscated names) by registering new names with the pool interceptor.

use std::collections::VecDeque;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::sync::Arc;

use crate::code::code_constants::{ACC_INTERFACE, ACC_NATIVE, ACC_PRIVATE};
use crate::error::{DecompError, Result};
use crate::fernflower::extern_::identifier_renamer::{ElementType, IdentifierRenamer};
use crate::modules::renamer::converter_helper::ConverterHelper;
use crate::modules::renamer::pool_interceptor::PoolInterceptor;
use crate::structs::context::StructContext;
use crate::structs::gen::descriptor::{FieldDescriptor, MethodDescriptor};
use crate::structs::struct_class::StructClass;
use crate::util::depth;

/// A renamer must eventually propose a free name; this bounds the search for misbehaving renamers.
const MAX_NAME_ATTEMPTS: usize = 1_000_000;

/// `ClassWrapperNode` (nodes live in the converter's arena and reference their subclasses by index).
struct ClassWrapperNode {
  class_struct: Arc<StructClass>,
  subclasses: Vec<usize>,
}

/// `IdentifierConverter`
pub struct IdentifierConverter {
  context: Arc<StructContext>,
  helper: Arc<dyn IdentifierRenamer>,
  interceptor: Arc<PoolInterceptor>,
  nodes: Vec<ClassWrapperNode>,
  root_classes: Vec<usize>,
  root_interfaces: Vec<usize>,
  interface_name_maps: HashMap<String, HashMap<String, String>>,
}

type NameMap = HashMap<String, String>;

impl IdentifierConverter {
  pub fn new(context: Arc<StructContext>, helper: Arc<dyn IdentifierRenamer>, interceptor: Arc<PoolInterceptor>) -> Self {
    IdentifierConverter {
      context,
      helper,
      interceptor,
      nodes: Vec::new(),
      root_classes: Vec::new(),
      root_interfaces: Vec::new(),
      interface_name_maps: HashMap::new(),
    }
  }

  /// `rename()`
  pub fn rename(&mut self) -> Result<()> {
    self.build_inheritance_tree()?;
    self.rename_all_classes()?;
    self.rename_interfaces()?;
    self.rename_classes()?;
    self.context.reload_context().map_err(|e| {
      if e.is_cancelled() {
        e
      } else {
        DecompError::runtime(format!("renaming failed: {}", e.summary()))
      }
    })
  }

  fn node(&self, index: usize) -> Result<&ClassWrapperNode> {
    self.nodes.get(index).ok_or_else(|| DecompError::index("class wrapper node not found"))
  }

  fn rename_classes(&mut self) -> Result<()> {
    let lst_classes = self.get_reverse_post_order_list_iterative(&self.root_classes)?;
    let mut class_name_maps: HashMap<String, NameMap> = HashMap::new();

    for node in lst_classes {
      let (cl, has_subclasses) = {
        let n = self.node(node)?;
        (n.class_struct.clone(), !n.subclasses.is_empty())
      };
      let mut names = NameMap::new();

      // merge information on super class
      if let Some(super_class) = &cl.super_class {
        if let Some(map_class) = class_name_maps.get(super_class.get_string()) {
          names.extend(map_class.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
      }

      // merge information on interfaces
      for if_name in cl.get_interface_names() {
        match self.interface_name_maps.get(if_name) {
          Some(map_int) => names.extend(map_int.iter().map(|(k, v)| (k.clone(), v.clone()))),
          None => {
            if let Some(clintr) = self.context.get_class(if_name) {
              let external = self.process_external_interface(&clintr)?;
              names.extend(external);
            }
          }
        }
      }

      self.rename_class_identifiers(&cl, &mut names)?;

      if has_subclasses {
        class_name_maps.insert(cl.qualified_name.clone(), names);
      }
    }
    Ok(())
  }

  fn process_external_interface(&self, cl: &StructClass) -> Result<NameMap> {
    let _g = depth::guard()?;
    let mut names = NameMap::new();

    for if_name in cl.get_interface_names() {
      match self.interface_name_maps.get(if_name) {
        Some(map_int) => names.extend(map_int.iter().map(|(k, v)| (k.clone(), v.clone()))),
        None => {
          if let Some(clintr) = self.context.get_class(if_name) {
            let external = self.process_external_interface(&clintr)?;
            names.extend(external);
          }
        }
      }
    }

    self.rename_class_identifiers(cl, &mut names)?;

    Ok(names)
  }

  fn rename_interfaces(&mut self) -> Result<()> {
    let lst_interfaces = self.get_reverse_post_order_list_iterative(&self.root_interfaces)?;
    let mut interface_name_maps: HashMap<String, NameMap> = HashMap::new();

    // rename methods and fields
    for node in lst_interfaces {
      let cl = self.node(node)?.class_struct.clone();
      let mut names = NameMap::new();

      // merge information on super interfaces
      for if_name in cl.get_interface_names() {
        if let Some(map_int) = interface_name_maps.get(if_name) {
          names.extend(map_int.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
      }

      self.rename_class_identifiers(&cl, &mut names)?;

      interface_name_maps.insert(cl.qualified_name.clone(), names);
    }

    self.interface_name_maps = interface_name_maps;
    Ok(())
  }

  fn rename_all_classes(&mut self) -> Result<()> {
    // order not important
    let mut lst_all_classes = self.get_reverse_post_order_list_iterative(&self.root_interfaces)?;
    lst_all_classes.extend(self.get_reverse_post_order_list_iterative(&self.root_classes)?);

    // rename all interfaces and classes
    for node in lst_all_classes {
      let cl = self.node(node)?.class_struct.clone();
      self.rename_class(&cl)?;
    }
    Ok(())
  }

  fn rename_class(&self, cl: &StructClass) -> Result<()> {
    if !cl.is_own() {
      return Ok(());
    }

    let class_old_full_name = &cl.qualified_name;

    // TODO: rename packages
    let cl_simple_name = ConverterHelper::get_simple_class_name(class_old_full_name);
    if self.helper.to_be_renamed(ElementType::Class, cl_simple_name, None, None) {
      let mut attempts = 0usize;
      let class_new_full_name = loop {
        let classname = self.helper.get_next_class_name(class_old_full_name, Some(ConverterHelper::get_simple_class_name(class_old_full_name)));
        let candidate = ConverterHelper::replace_simple_class_name(class_old_full_name, &classname);
        if !self.context.has_class(&candidate) {
          break candidate;
        }
        attempts += 1;
        if attempts > MAX_NAME_ATTEMPTS {
          return Err(DecompError::illegal_state(format!("No free class name found for {}", class_old_full_name)));
        }
      };

      self.interceptor.add_name(class_old_full_name, &class_new_full_name);
    }
    Ok(())
  }

  fn rename_class_identifiers(&self, cl: &StructClass, names: &mut NameMap) -> Result<()> {
    // all classes are already renamed
    let class_old_full_name = cl.qualified_name.clone();
    let class_new_full_name = self.interceptor.get_name(&class_old_full_name).unwrap_or_else(|| class_old_full_name.clone());

    // methods
    let set_method_names: HashSet<&str> = cl.get_methods().iter().map(|m| m.name.as_str()).collect();

    let methods = cl.get_methods();
    for i in 0..methods.len() {
      let mt = match methods.get(i) {
        Some(m) => m.clone(),
        None => continue,
      };
      let key = mt.key();

      let is_private = mt.has_modifier(ACC_PRIVATE);

      let mut name = mt.name.to_string();
      if !cl.is_own() || mt.has_modifier(ACC_NATIVE) {
        // external and native methods must not be renamed
        if !is_private {
          names.insert(key, name);
        }
      } else if self.helper.to_be_renamed(ElementType::Method, &class_old_full_name, Some(&name), Some(&mt.descriptor)) {
        if is_private || !names.contains_key(&key) {
          let mut attempts = 0usize;
          loop {
            name = self.helper.get_next_method_name(&class_old_full_name, &name, &mt.descriptor);
            if !set_method_names.contains(name.as_str()) {
              break;
            }
            attempts += 1;
            if attempts > MAX_NAME_ATTEMPTS {
              return Err(DecompError::illegal_state(format!("No free method name found in {}", class_old_full_name)));
            }
          }

          if !is_private {
            names.insert(key, name.clone());
          }
        } else if let Some(n) = names.get(&key) {
          name = n.clone();
        }

        self.interceptor.add_name(
          &format!("{} {} {}", class_old_full_name, mt.name, mt.descriptor),
          &format!("{} {} {}", class_new_full_name, name, self.build_new_descriptor(false, &mt.descriptor)?),
        );
      }
    }

    // external fields are not being renamed
    if !cl.is_own() {
      return Ok(());
    }

    // fields
    // FIXME: should overloaded fields become the same name?
    let set_field_names: HashSet<&str> = cl.get_fields().iter().map(|f| f.name.as_str()).collect();

    for fd in cl.get_fields().iter() {
      if self.helper.to_be_renamed(ElementType::Field, &class_old_full_name, Some(&fd.name), Some(&fd.descriptor)) {
        let mut attempts = 0usize;
        let new_name = loop {
          let candidate = self.helper.get_next_field_name(&class_old_full_name, &fd.name, &fd.descriptor);
          if !set_field_names.contains(candidate.as_str()) {
            break candidate;
          }
          attempts += 1;
          if attempts > MAX_NAME_ATTEMPTS {
            return Err(DecompError::illegal_state(format!("No free field name found in {}", class_old_full_name)));
          }
        };

        self.interceptor.add_name(
          &format!("{} {} {}", class_old_full_name, fd.name, fd.descriptor),
          &format!("{} {} {}", class_new_full_name, new_name, self.build_new_descriptor(true, &fd.descriptor)?),
        );
      }
    }
    Ok(())
  }

  /// `buildNewClassname(className)` (the `NewClassNameBuilder` implementation)
  fn build_new_classname(&self, class_name: &str) -> Option<String> {
    self.interceptor.get_name(class_name)
  }

  fn build_new_descriptor(&self, is_field: bool, descriptor: &str) -> Result<String> {
    let builder = |c: &str| self.build_new_classname(c);
    let new_descriptor = if is_field {
      FieldDescriptor::parse(descriptor)?.build_new_descriptor(&builder)
    } else {
      MethodDescriptor::parse(descriptor)?.build_new_descriptor(&builder)
    };
    Ok(new_descriptor.unwrap_or_else(|| descriptor.to_string()))
  }

  fn get_reverse_post_order_list_iterative(&self, roots: &[usize]) -> Result<Vec<usize>> {
    let mut res: VecDeque<usize> = VecDeque::new();

    let mut stack_node: Vec<usize> = roots.to_vec();
    let mut stack_index: Vec<usize> = vec![0; roots.len()];

    let mut set_visited: HashSet<usize> = HashSet::new();

    while let Some(&node) = stack_node.last() {
      let mut index = stack_index.pop().ok_or_else(|| DecompError::illegal_state("inconsistent traversal stacks"))?;

      set_visited.insert(node);

      let lst_subs = &self.node(node)?.subclasses;

      while index < lst_subs.len() {
        let sub = match lst_subs.get(index) {
          Some(s) => *s,
          None => break,
        };
        if !set_visited.contains(&sub) {
          stack_index.push(index + 1);
          stack_node.push(sub);
          stack_index.push(0);
          break;
        }
        index += 1;
      }

      if index == lst_subs.len() {
        res.push_front(node);
        stack_node.pop();
      }
    }

    Ok(res.into_iter().collect())
  }

  fn build_inheritance_tree(&mut self) -> Result<()> {
    let mut nodes_by_name: HashMap<String, usize> = HashMap::new();
    let classes = self.context.get_own_classes()?;

    let mut root_classes: Vec<usize> = Vec::new();
    let mut root_interfaces: Vec<usize> = Vec::new();

    for cl in classes {
      let mut stack: VecDeque<Arc<StructClass>> = VecDeque::new();
      let mut stack_sub_nodes: VecDeque<Option<usize>> = VecDeque::new();

      stack.push_back(cl);
      stack_sub_nodes.push_back(None);

      while let Some(cl_str) = stack.pop_front() {
        let child = stack_sub_nodes.pop_front().flatten();

        let (node, is_new_node) = match nodes_by_name.get(&cl_str.qualified_name) {
          Some(&n) => (n, false),
          None => {
            self.nodes.push(ClassWrapperNode { class_struct: cl_str.clone(), subclasses: Vec::new() });
            let n = self.nodes.len() - 1;
            nodes_by_name.insert(cl_str.qualified_name.clone(), n);
            (n, true)
          }
        };

        if let Some(child) = child {
          self.nodes.get_mut(node).ok_or_else(|| DecompError::index("class wrapper node not found"))?.subclasses.push(child);
        }

        if !is_new_node {
          break;
        }

        let is_interface = cl_str.has_modifier(ACC_INTERFACE);
        let mut found_parent = false;

        if is_interface {
          for if_name in cl_str.get_interface_names() {
            if let Some(cl_parent) = self.context.get_class(if_name) {
              stack.push_back(cl_parent);
              stack_sub_nodes.push_back(Some(node));
              found_parent = true;
            }
          }
        } else if let Some(super_class) = &cl_str.super_class {
          // null iff java/lang/Object
          if let Some(cl_parent) = self.context.get_class(super_class.get_string()) {
            stack.push_back(cl_parent);
            stack_sub_nodes.push_back(Some(node));
            found_parent = true;
          }
        }

        if !found_parent {
          // no super class or interface
          if is_interface {
            root_interfaces.push(node);
          } else {
            root_classes.push(node);
          }
        }
      }
    }

    self.root_classes = root_classes;
    self.root_interfaces = root_interfaces;
    Ok(())
  }
}
