//! Port of `ClassesProcessor` (class tree construction and per-class orchestration).

use foldhash::{HashSet, HashSetExt};
use std::sync::Arc;

use crate::code::code_constants::*;
use crate::ir::{ExprId, NodeId, WrapperId};
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;
use crate::structs::gen::var_type::VarType;
use crate::structs::struct_class::StructClass;
use crate::util::interpreter_util::make_unique_key;

pub const AVERAGE_CLASS_SIZE: usize = 16 * 1024;

pub use crate::fernflower::classes_processor_impl::{ClassesProcessor, IdentifierRenamer};

/// `ClassNode.Type`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeType {
  Root,
  Member,
  Anonymous,
  Local,
  Lambda,
}

/// `ClassNode.LambdaInformation`
#[derive(Debug, Clone, Default)]
pub struct LambdaInformation {
  pub method_name: String,
  pub method_descriptor: String,
  pub content_class_name: String,
  pub content_method_name: String,
  pub content_method_descriptor: String,
  /// values from `CONSTANT_MethodHandle_REF_*`
  pub content_method_invocation_type: i32,
  pub content_method_key: String,
  pub is_method_reference: bool,
  pub is_content_method_static: bool,
}

/// `ClassesProcessor.ClassNode`
#[derive(Debug, Clone)]
pub struct ClassNode {
  pub type_: NodeType,
  pub access: i32,
  pub simple_name: Option<String>,
  pub class_struct: Arc<StructClass>,
  pub wrapper: Option<WrapperId>,
  pub enclosing_method: Option<String>,
  /// Super constructor invocation of an anonymous class (in the root's arena).
  pub super_invocation: Option<ExprId>,
  /// `mapFieldsToVars` (iterated in Java `HashMap` order)
  pub map_fields_to_vars: crate::util::java_hash::JavaHashMap<String, VarVersionPair>,
  pub anonymous_class_type: Option<VarType>,
  pub nested: Vec<NodeId>,
  pub enclosing_classes: HashSet<String>,
  pub parent: Option<NodeId>,
  pub lambda_information: Option<LambdaInformation>,
}

impl ClassNode {
  /// `new ClassNode(type, classStruct)`
  pub fn new(type_: NodeType, class_struct: Arc<StructClass>) -> Self {
    let qn = class_struct.qualified_name.clone();
    let simple_name = Some(match qn.rfind('/') {
      Some(p) => qn.get(p + 1..).unwrap_or("").to_string(),
      None => qn.clone(),
    });
    let mut enclosing_method = None;
    if let Some(attr) = class_struct.attributes.enclosing_method() {
      if let (Some(name), Some(desc)) = (&attr.method_name, &attr.method_descriptor) {
        enclosing_method = Some(make_unique_key(name, desc));
      }
    }
    ClassNode {
      type_,
      access: 0,
      simple_name,
      class_struct,
      wrapper: None,
      enclosing_method,
      super_invocation: None,
      map_fields_to_vars: crate::util::java_hash::JavaHashMap::new(),
      anonymous_class_type: None,
      nested: Vec::new(),
      enclosing_classes: HashSet::new(),
      parent: None,
      lambda_information: None,
    }
  }

  /// Lambda class node constructor.
  #[allow(clippy::too_many_arguments)]
  pub fn new_lambda(
    content_class_name: &str,
    content_method_name: &str,
    content_method_descriptor: &str,
    content_method_invocation_type: i32,
    lambda_class_name: &str,
    lambda_method_name: &str,
    lambda_method_descriptor: &str,
    class_struct: Arc<StructClass>,
  ) -> crate::error::Result<Self> {
    let mut info = LambdaInformation {
      method_name: lambda_method_name.to_string(),
      method_descriptor: lambda_method_descriptor.to_string(),
      content_class_name: content_class_name.to_string(),
      content_method_name: content_method_name.to_string(),
      content_method_descriptor: content_method_descriptor.to_string(),
      content_method_invocation_type,
      content_method_key: make_unique_key(content_method_name, content_method_descriptor),
      is_method_reference: false,
      is_content_method_static: false,
    };

    let mut is_method_reference = class_struct.qualified_name != content_class_name;
    if !is_method_reference {
      // content method in the same class, check synthetic flag
      let mt = class_struct.get_method(content_method_name, content_method_descriptor).ok_or_else(|| {
        crate::error::DecompError::null(format!("lambda content method {} not found", content_method_name))
      })?;
      is_method_reference = !mt.is_synthetic(); // if not synthetic -> method reference
    }
    info.is_method_reference = is_method_reference;
    info.is_content_method_static = info.content_method_invocation_type == CONSTANT_METHOD_HANDLE_REF_INVOKE_STATIC;

    Ok(ClassNode {
      type_: NodeType::Lambda,
      access: 0,
      simple_name: None,
      class_struct,
      wrapper: None,
      enclosing_method: None,
      super_invocation: None,
      map_fields_to_vars: crate::util::java_hash::JavaHashMap::new(),
      anonymous_class_type: Some(VarType::from_signature_cl(lambda_class_name, true)?),
      nested: Vec::new(),
      enclosing_classes: HashSet::new(),
      parent: None,
      lambda_information: Some(info),
    })
  }

  pub fn has_modifier(&self, modifier: i32) -> bool {
    (self.access & modifier) == modifier
  }

  pub fn lambda(&self) -> crate::error::Result<&LambdaInformation> {
    self.lambda_information.as_ref().ok_or_else(|| crate::error::DecompError::null("lambda information missing"))
  }
}
