//! Class file attributes (port of `org.jetbrains.java.decompiler.struct.attr`).
//!
//! The Java implementation stores attributes in a `Map<Key, Object>`; here every known
//! attribute is a typed, optional field of [`Attributes`]. Attributes are immutable after
//! parsing.

use arcstr::ArcStr;

use crate::code::bytecode_version::BytecodeVersion;
use crate::error::{DecompError, Result};
use crate::structs::annotation::{self, Annotation, AnnotationValue, TypeAnnotationData};
use crate::structs::consts::{ConstantPool, LinkConstant, PooledConstant};
use crate::structs::gen::var_type::VarType;
use crate::structs::struct_class::StructField;
use crate::util::data_input::DataInput;
use crate::modules::decompiler::vars::var_version_pair::VarVersionPair;

pub const ATTRIBUTE_CODE: &str = "Code";
pub const ATTRIBUTE_INNER_CLASSES: &str = "InnerClasses";
pub const ATTRIBUTE_SIGNATURE: &str = "Signature";
pub const ATTRIBUTE_ANNOTATION_DEFAULT: &str = "AnnotationDefault";
pub const ATTRIBUTE_EXCEPTIONS: &str = "Exceptions";
pub const ATTRIBUTE_ENCLOSING_METHOD: &str = "EnclosingMethod";
pub const ATTRIBUTE_RUNTIME_VISIBLE_ANNOTATIONS: &str = "RuntimeVisibleAnnotations";
pub const ATTRIBUTE_RUNTIME_INVISIBLE_ANNOTATIONS: &str = "RuntimeInvisibleAnnotations";
pub const ATTRIBUTE_RUNTIME_VISIBLE_PARAMETER_ANNOTATIONS: &str = "RuntimeVisibleParameterAnnotations";
pub const ATTRIBUTE_RUNTIME_INVISIBLE_PARAMETER_ANNOTATIONS: &str = "RuntimeInvisibleParameterAnnotations";
pub const ATTRIBUTE_RUNTIME_VISIBLE_TYPE_ANNOTATIONS: &str = "RuntimeVisibleTypeAnnotations";
pub const ATTRIBUTE_RUNTIME_INVISIBLE_TYPE_ANNOTATIONS: &str = "RuntimeInvisibleTypeAnnotations";
pub const ATTRIBUTE_LOCAL_VARIABLE_TABLE: &str = "LocalVariableTable";
pub const ATTRIBUTE_LOCAL_VARIABLE_TYPE_TABLE: &str = "LocalVariableTypeTable";
pub const ATTRIBUTE_CONSTANT_VALUE: &str = "ConstantValue";
pub const ATTRIBUTE_BOOTSTRAP_METHODS: &str = "BootstrapMethods";
pub const ATTRIBUTE_SYNTHETIC: &str = "Synthetic";
pub const ATTRIBUTE_DEPRECATED: &str = "Deprecated";
pub const ATTRIBUTE_LINE_NUMBER_TABLE: &str = "LineNumberTable";
pub const ATTRIBUTE_METHOD_PARAMETERS: &str = "MethodParameters";
pub const ATTRIBUTE_MODULE: &str = "Module";
pub const ATTRIBUTE_RECORD: &str = "Record";
pub const ATTRIBUTE_PERMITTED_SUBCLASSES: &str = "PermittedSubclasses";
pub const ATTRIBUTE_SOURCE_FILE: &str = "SourceFile";
pub const ATTRIBUTE_NEST_HOST: &str = "NestHost";

/// `StructLineNumberTableAttribute.findLineNumber` over raw `start_pc, line` pairs.
pub fn find_line_number(line_info: &[i32], pc: i32) -> i32 {
  let mut i = line_info.len() as i64 - 2;
  while i >= 0 {
    let iu = i as usize;
    if let (Some(start), Some(line)) = (line_info.get(iu), line_info.get(iu + 1)) {
      if pc >= *start {
        return *line;
      }
    }
    i -= 2;
  }
  -1
}

/// `StructInnerClassesAttribute.Entry`
#[derive(Debug, Clone, PartialEq)]
pub struct InnerClassEntry {
  pub outer_name_idx: i32,
  pub simple_name_idx: i32,
  pub access_flags: i32,
  pub inner_name: String,
  pub enclosing_name: Option<String>,
  pub simple_name: Option<String>,
}

/// `StructEnclosingMethodAttribute`
#[derive(Debug, Clone, PartialEq)]
pub struct EnclosingMethod {
  pub class_name: String,
  pub method_name: Option<String>,
  pub method_descriptor: Option<String>,
}

/// `StructBootstrapMethodsAttribute`
#[derive(Debug, Clone, Default)]
pub struct BootstrapMethods {
  pub method_refs: Vec<LinkConstant>,
  pub method_arguments: Vec<Vec<Option<PooledConstant>>>,
}

impl BootstrapMethods {
  pub fn methods_number(&self) -> usize {
    self.method_refs.len()
  }

  pub fn method_reference(&self, index: usize) -> Result<&LinkConstant> {
    self.method_refs.get(index).ok_or_else(|| DecompError::index(format!("bootstrap method {} out of bounds", index)))
  }

  pub fn method_arguments(&self, index: usize) -> Result<&[Option<PooledConstant>]> {
    self
      .method_arguments
      .get(index)
      .map(|v| v.as_slice())
      .ok_or_else(|| DecompError::index(format!("bootstrap method {} out of bounds", index)))
  }
}

/// `StructMethodParametersAttribute.Entry`
#[derive(Debug, Clone, PartialEq)]
pub struct MethodParameter {
  pub name: Option<String>,
  pub access_flags: i32,
}

/// `StructModuleAttribute.RequiresEntry`
#[derive(Debug, Clone, PartialEq)]
pub struct RequiresEntry {
  pub module_name: String,
  pub flags: i32,
  pub module_version: Option<String>,
}

/// `StructModuleAttribute.ExportsEntry` / `OpensEntry`
#[derive(Debug, Clone, PartialEq)]
pub struct ExportsEntry {
  pub package_name: String,
  pub flags: i32,
  pub to_modules: Vec<String>,
}

/// `StructModuleAttribute.ProvidesEntry`
#[derive(Debug, Clone, PartialEq)]
pub struct ProvidesEntry {
  pub interface_name: String,
  pub implementation_names: Vec<String>,
}

/// `StructModuleAttribute`
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleAttribute {
  pub module_name: String,
  pub module_flags: i32,
  pub module_version: Option<String>,
  pub requires: Vec<RequiresEntry>,
  pub exports: Vec<ExportsEntry>,
  pub opens: Vec<ExportsEntry>,
  pub uses: Vec<String>,
  pub provides: Vec<ProvidesEntry>,
}

/// `StructLocalVariableTableAttribute.LocalVariable`
#[derive(Debug, Clone, PartialEq)]
pub struct LocalVariable {
  pub start_pc: i32,
  pub length: i32,
  pub name: ArcStr,
  pub descriptor: ArcStr,
  pub index: i32,
  pub signature: Option<ArcStr>,
  pub version: VarVersionPair,
}

impl LocalVariable {
  pub fn new(start_pc: i32, length: i32, name: ArcStr, descriptor: ArcStr, index: i32) -> Self {
    LocalVariable { start_pc, length, name, descriptor, index, signature: None, version: VarVersionPair::new(index, 0) }
  }

  pub fn compare(&self, o: &LocalVariable) -> std::cmp::Ordering {
    self.index.cmp(&o.index).then(self.start_pc.cmp(&o.start_pc)).then(self.length.cmp(&o.length))
  }

  pub fn get_start(&self) -> i32 {
    self.start_pc
  }

  pub fn get_end(&self) -> i32 {
    self.start_pc + self.length
  }

  pub fn get_var_type(&self) -> Result<VarType> {
    VarType::from_signature(&self.descriptor)
  }

  pub fn rename(&self, new_name: &str) -> LocalVariable {
    let mut ret = LocalVariable::new(self.start_pc, self.length, ArcStr::from(new_name), self.descriptor.clone(), self.index);
    ret.signature = self.signature.clone();
    ret
  }
}

/// `StructLocalVariableTableAttribute` (also used as the backing store of the type table).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalVariableTable {
  pub local_variables: Vec<LocalVariable>,
}

impl LocalVariableTable {
  fn read(data: &mut DataInput<'_>, pool: &ConstantPool) -> Result<LocalVariableTable> {
    let len = data.read_u16()? as usize;
    let mut vars = Vec::with_capacity(len);
    for _ in 0..len {
      let start_pc = data.read_u16()? as i32;
      let length = data.read_u16()? as i32;
      let name_index = data.read_u16()? as i32;
      let descriptor_index = data.read_u16()? as i32;
      let var_index = data.read_u16()? as i32;
      vars.push(LocalVariable::new(start_pc, length, pool.get_shared_string(name_index)?, pool.get_shared_string(descriptor_index)?, var_index));
    }
    vars.sort_by(|a, b| a.compare(b));
    let mut t = LocalVariableTable { local_variables: vars };
    t.version_variables();
    Ok(t)
  }

  pub fn add(&mut self, other: &LocalVariableTable) {
    self.local_variables.extend(other.local_variables.iter().cloned());
    self.version_variables();
  }

  // Note: the Java implementation never increments the version (post-increment of a boxed
  // Integer that is immediately overwritten), so every variable ends up with version 1.
  fn version_variables(&mut self) {
    for var in &mut self.local_variables {
      var.version = VarVersionPair::new(var.index, 1);
    }
  }

  pub fn get_name(&self, index: i32, visible_offset: i32) -> Option<String> {
    self.matching_vars_at(index, visible_offset).next().map(|v| v.name.to_string())
  }

  pub fn get_descriptor(&self, index: i32, visible_offset: i32) -> Option<String> {
    self.matching_vars_at(index, visible_offset).next().map(|v| v.descriptor.to_string())
  }

  pub fn matching_vars_at(&self, index: i32, visible_offset: i32) -> impl Iterator<Item = &LocalVariable> {
    self
      .local_variables
      .iter()
      .filter(move |v| v.index == index && visible_offset >= v.start_pc && visible_offset < v.start_pc + v.length)
  }

  pub fn matching_vars(&self, index: i32) -> impl Iterator<Item = &LocalVariable> {
    self.local_variables.iter().filter(move |v| v.index == index)
  }

  pub fn get_range(&self, start: i32, end: i32) -> impl Iterator<Item = &LocalVariable> {
    self.local_variables.iter().filter(move |v| v.get_start() >= start && v.get_end() <= end)
  }

  pub fn contains_name(&self, name: &str) -> bool {
    self.local_variables.iter().any(|v| v.name == name)
  }

  /// `getMapNames()`: version -> name, later entries win.
  pub fn get_map_names(&self) -> foldhash::HashMap<VarVersionPair, String> {
    let mut m = <foldhash::HashMap<_, _> as foldhash::HashMapExt>::new();
    for v in &self.local_variables {
      m.insert(v.version, v.name.to_string());
    }
    m
  }

  pub fn variables(&self) -> &[LocalVariable] {
    &self.local_variables
  }

  /// `mergeSignatures(lvtt)`
  pub fn merge_signatures(&mut self, lvtt: &LocalVariableTable) {
    for t in &lvtt.local_variables {
      if let Some(lv) = self.local_variables.iter_mut().find(|v| v.compare(t) == std::cmp::Ordering::Equal) {
        lv.signature = Some(t.descriptor.clone());
      }
    }
  }

  /// `StructLocalVariableTypeTableAttribute.getSignature`
  pub fn get_signature(&self, index: i32, visible_offset: i32) -> Option<String> {
    self.get_descriptor(index, visible_offset)
  }
}

/// `StructCodeAttribute` (only used while parsing a method).
#[derive(Debug, Clone, Default)]
pub struct CodeAttribute {
  pub local_variables: i32,
  pub code_and_exception_data: Vec<u8>,
  pub code_attributes: Attributes,
}

/// The original bytecode and exception table span within a class entry.
#[cfg_attr(not(feature = "search-bench-flat"), allow(dead_code))]
pub(crate) struct CodeLocation {
  pub bytes: std::ops::Range<usize>,
  pub length: i32,
  pub exception_count: usize,
  pub local_variables: i32,
}

/// One known attribute.
#[derive(Debug, Clone)]
enum Attribute {
  Code(Box<CodeAttribute>),
  InnerClasses(Vec<InnerClassEntry>),
  Signature(ArcStr),
  AnnotationDefault(Box<AnnotationValue>),
  Exceptions(Vec<i32>),
  EnclosingMethod(Box<EnclosingMethod>),
  RuntimeVisibleAnnotations(Vec<Annotation>),
  RuntimeInvisibleAnnotations(Vec<Annotation>),
  RuntimeVisibleParameterAnnotations(Vec<Vec<Annotation>>),
  RuntimeInvisibleParameterAnnotations(Vec<Vec<Annotation>>),
  RuntimeVisibleTypeAnnotations(Vec<TypeAnnotationData>),
  RuntimeInvisibleTypeAnnotations(Vec<TypeAnnotationData>),
  LocalVariableTable(LocalVariableTable),
  LocalVariableTypeTable(LocalVariableTable),
  ConstantValue(i32),
  BootstrapMethods(Box<BootstrapMethods>),
  Synthetic,
  Deprecated,
  LineNumberTable(Vec<i32>),
  MethodParameters(Vec<MethodParameter>),
  Module(Box<ModuleAttribute>),
  Record(Vec<StructField>),
  PermittedSubclasses(Vec<String>),
  SourceFile(i32),
  NestHost(i32),
}

/// The known attributes of a class, field, method or record component. Only the present ones are
/// stored (every class and member has the structure, most have none or a few of the attributes),
/// at most one of every kind.
#[derive(Debug, Clone, Default)]
pub struct Attributes {
  list: Box<[Attribute]>,
}

/// `attributes.put(name, attribute)` of the Java map: replaces the attribute of the same kind.
fn put(list: &mut Vec<Attribute>, attribute: Attribute) {
  let kind = std::mem::discriminant(&attribute);
  match list.iter_mut().find(|a| std::mem::discriminant(&**a) == kind) {
    Some(slot) => *slot = attribute,
    None => list.push(attribute),
  }
}

macro_rules! attribute_accessors {
  ($($name:ident: $variant:ident -> $ty:ty;)*) => {
    $(
      pub fn $name(&self) -> Option<&$ty> {
        self.list.iter().find_map(|a| match a {
          Attribute::$variant(v) => Some(&**v),
          _ => None,
        })
      }
    )*
  };
}

macro_rules! index_accessors {
  ($($name:ident: $variant:ident;)*) => {
    $(
      pub fn $name(&self) -> Option<i32> {
        self.list.iter().find_map(|a| match a {
          Attribute::$variant(v) => Some(*v),
          _ => None,
        })
      }
    )*
  };
}

impl Attributes {
  attribute_accessors! {
    inner_classes: InnerClasses -> [InnerClassEntry];
    signature: Signature -> str;
    annotation_default: AnnotationDefault -> AnnotationValue;
    exceptions: Exceptions -> [i32];
    enclosing_method: EnclosingMethod -> EnclosingMethod;
    runtime_visible_annotations: RuntimeVisibleAnnotations -> [Annotation];
    runtime_invisible_annotations: RuntimeInvisibleAnnotations -> [Annotation];
    runtime_visible_parameter_annotations: RuntimeVisibleParameterAnnotations -> [Vec<Annotation>];
    runtime_invisible_parameter_annotations: RuntimeInvisibleParameterAnnotations -> [Vec<Annotation>];
    runtime_visible_type_annotations: RuntimeVisibleTypeAnnotations -> [TypeAnnotationData];
    runtime_invisible_type_annotations: RuntimeInvisibleTypeAnnotations -> [TypeAnnotationData];
    bootstrap_methods: BootstrapMethods -> BootstrapMethods;
    line_number_table: LineNumberTable -> [i32];
    method_parameters: MethodParameters -> [MethodParameter];
    module: Module -> ModuleAttribute;
    record: Record -> [StructField];
    permitted_subclasses: PermittedSubclasses -> [String];
  }

  index_accessors! {
    constant_value: ConstantValue;
    source_file: SourceFile;
    nest_host: NestHost;
  }

  pub fn local_variable_table(&self) -> Option<&LocalVariableTable> {
    self.list.iter().find_map(|a| match a {
      Attribute::LocalVariableTable(t) => Some(t),
      _ => None,
    })
  }

  pub fn local_variable_type_table(&self) -> Option<&LocalVariableTable> {
    self.list.iter().find_map(|a| match a {
      Attribute::LocalVariableTypeTable(t) => Some(t),
      _ => None,
    })
  }

  pub fn synthetic(&self) -> bool {
    self.list.iter().any(|a| matches!(a, Attribute::Synthetic))
  }

  pub fn deprecated(&self) -> bool {
    self.list.iter().any(|a| matches!(a, Attribute::Deprecated))
  }

  /// Whether an attribute with the given (Java) name is present.
  pub fn has(&self, name: &str) -> bool {
    self.list.iter().any(|a| {
      name
        == match a {
          Attribute::Code(_) => ATTRIBUTE_CODE,
          Attribute::InnerClasses(_) => ATTRIBUTE_INNER_CLASSES,
          Attribute::Signature(_) => ATTRIBUTE_SIGNATURE,
          Attribute::AnnotationDefault(_) => ATTRIBUTE_ANNOTATION_DEFAULT,
          Attribute::Exceptions(_) => ATTRIBUTE_EXCEPTIONS,
          Attribute::EnclosingMethod(_) => ATTRIBUTE_ENCLOSING_METHOD,
          Attribute::RuntimeVisibleAnnotations(_) => ATTRIBUTE_RUNTIME_VISIBLE_ANNOTATIONS,
          Attribute::RuntimeInvisibleAnnotations(_) => ATTRIBUTE_RUNTIME_INVISIBLE_ANNOTATIONS,
          Attribute::RuntimeVisibleParameterAnnotations(_) => ATTRIBUTE_RUNTIME_VISIBLE_PARAMETER_ANNOTATIONS,
          Attribute::RuntimeInvisibleParameterAnnotations(_) => ATTRIBUTE_RUNTIME_INVISIBLE_PARAMETER_ANNOTATIONS,
          Attribute::RuntimeVisibleTypeAnnotations(_) => ATTRIBUTE_RUNTIME_VISIBLE_TYPE_ANNOTATIONS,
          Attribute::RuntimeInvisibleTypeAnnotations(_) => ATTRIBUTE_RUNTIME_INVISIBLE_TYPE_ANNOTATIONS,
          Attribute::LocalVariableTable(_) => ATTRIBUTE_LOCAL_VARIABLE_TABLE,
          Attribute::LocalVariableTypeTable(_) => ATTRIBUTE_LOCAL_VARIABLE_TYPE_TABLE,
          Attribute::ConstantValue(_) => ATTRIBUTE_CONSTANT_VALUE,
          Attribute::BootstrapMethods(_) => ATTRIBUTE_BOOTSTRAP_METHODS,
          Attribute::Synthetic => ATTRIBUTE_SYNTHETIC,
          Attribute::Deprecated => ATTRIBUTE_DEPRECATED,
          Attribute::LineNumberTable(_) => ATTRIBUTE_LINE_NUMBER_TABLE,
          Attribute::MethodParameters(_) => ATTRIBUTE_METHOD_PARAMETERS,
          Attribute::Module(_) => ATTRIBUTE_MODULE,
          Attribute::Record(_) => ATTRIBUTE_RECORD,
          Attribute::PermittedSubclasses(_) => ATTRIBUTE_PERMITTED_SUBCLASSES,
          Attribute::SourceFile(_) => ATTRIBUTE_SOURCE_FILE,
          Attribute::NestHost(_) => ATTRIBUTE_NEST_HOST,
        }
    })
  }

  /// Removes the `Code` attribute of a method and puts the attributes of the code (variable and
  /// line number tables, ..) into the attributes of the method (`attributes.putAll(codeAttributes)`).
  /// Returns the number of local variables and the code (with the exception table).
  pub fn take_code(&mut self) -> Option<(i32, Vec<u8>)> {
    let position = self.list.iter().position(|a| matches!(a, Attribute::Code(_)))?;
    let mut list = std::mem::take(&mut self.list).into_vec();
    let code = match list.swap_remove(position) {
      Attribute::Code(code) => Some(*code),
      other => {
        list.push(other);
        None
      }
    };
    let result = code.map(|code| {
      for attribute in code.code_attributes.list.into_vec() {
        put(&mut list, attribute);
      }
      (code.local_variables, code.code_and_exception_data)
    });
    self.list = list.into_boxed_slice();
    result
  }

  /// Annotations by attribute key (visible / invisible).
  pub fn annotations(&self, visible: bool) -> Option<&[Annotation]> {
    if visible {
      self.runtime_visible_annotations()
    } else {
      self.runtime_invisible_annotations()
    }
  }

  pub fn parameter_annotations(&self, visible: bool) -> Option<&[Vec<Annotation>]> {
    if visible {
      self.runtime_visible_parameter_annotations()
    } else {
      self.runtime_invisible_parameter_annotations()
    }
  }

  pub fn type_annotations(&self, visible: bool) -> Option<&[TypeAnnotationData]> {
    if visible {
      self.runtime_visible_type_annotations()
    } else {
      self.runtime_invisible_type_annotations()
    }
  }
}

/// `StructMember.readAttributes(in, pool, readCode, version)`
pub fn read_attributes(data: &mut DataInput<'_>, pool: &ConstantPool, read_code: bool, version: BytecodeVersion) -> Result<Attributes> {
  read_attributes_with_location(data, pool, read_code, version, None)
}

pub(crate) fn read_attributes_with_location(
  data: &mut DataInput<'_>, pool: &ConstantPool, read_code: bool, version: BytecodeVersion,
  mut code_location: Option<&mut Option<CodeLocation>>,
) -> Result<Attributes> {
  let length = data.read_u16()? as usize;
  let mut attrs: Vec<Attribute> = if code_location.is_some() { Vec::new() } else { Vec::with_capacity(length) };
  for _ in 0..length {
    let name_index = data.read_u16()? as i32;
    let name = pool.get_str(name_index)?;
    let att_length = data.read_i32()?;
    let att_len_usize = usize::try_from(att_length).map_err(|_| DecompError::io("negative attribute length"))?;
    // the tables of the code are read when the class itself is decompiled (see `StructClass::create_lite`)
    if matches!(&*name, ATTRIBUTE_LOCAL_VARIABLE_TABLE | ATTRIBUTE_LOCAL_VARIABLE_TYPE_TABLE | ATTRIBUTE_LINE_NUMBER_TABLE)
      && crate::structs::struct_class::lite_parse()
    {
      data.discard(att_len_usize)?;
      continue;
    }

    match &*name {
      ATTRIBUTE_CODE => {
        if !read_code {
          data.discard(att_len_usize)?;
          continue;
        }
        let predates_java = version.predates_java();
        data.discard(if predates_java { 1 } else { 2 })?;
        let local_variables = if predates_java { data.read_u8()? as i32 } else { data.read_u16()? as i32 };
        let code_len = if predates_java { data.read_u16()? as usize } else {
          usize::try_from(data.read_i32()?).map_err(|_| DecompError::io("negative code length"))?
        };
        let code_start = data.position() as usize;
        let code_data = data.read_slice(code_len)?;
        let exc_length = data.read_u16()? as usize;
        let exception_data = data.read_slice(exc_length * 8)?;
        if let Some(location) = code_location.as_deref_mut() {
          *location = Some(CodeLocation {
            bytes: code_start..data.position() as usize,
            length: code_len as i32,
            exception_count: exc_length,
            local_variables,
          });
          // Validate nested attributes just as for a complete method.
          read_attributes(data, pool, true, version)?;
          continue;
        }
        let mut buf = Vec::with_capacity(code_data.len() + 6 + exception_data.len());
        buf.extend_from_slice(&(code_data.len() as i32).to_be_bytes());
        buf.extend_from_slice(code_data);
        buf.extend_from_slice(&(exc_length as u16).to_be_bytes());
        buf.extend_from_slice(exception_data);
        let code_attributes = read_attributes(data, pool, true, version)?;
        put(&mut attrs, Attribute::Code(Box::new(CodeAttribute { local_variables, code_and_exception_data: buf, code_attributes })));
      }
      ATTRIBUTE_INNER_CLASSES => {
        let len = data.read_u16()? as usize;
        let mut entries = Vec::with_capacity(len);
        for _ in 0..len {
          let inner_name_idx = data.read_u16()? as i32;
          let outer_name_idx = data.read_u16()? as i32;
          let simple_name_idx = data.read_u16()? as i32;
          let access_flags = data.read_u16()? as i32;
          let inner_name = pool.get_string(inner_name_idx)?;
          let outer_name = if outer_name_idx != 0 { Some(pool.get_string(outer_name_idx)?) } else { None };
          let simple_name = if simple_name_idx != 0 { Some(pool.get_string(simple_name_idx)?) } else { None };
          entries.push(InnerClassEntry {
            outer_name_idx,
            simple_name_idx,
            access_flags,
            inner_name,
            enclosing_name: outer_name,
            simple_name,
          });
        }
        put(&mut attrs, Attribute::InnerClasses(entries));
      }
      ATTRIBUTE_CONSTANT_VALUE => {
        put(&mut attrs, Attribute::ConstantValue(data.read_u16()? as i32));
      }
      ATTRIBUTE_SIGNATURE => {
        let index = data.read_u16()? as i32;
        put(&mut attrs, Attribute::Signature(pool.get_shared_string(index)?));
      }
      ATTRIBUTE_ANNOTATION_DEFAULT => {
        put(&mut attrs, Attribute::AnnotationDefault(Box::new(annotation::parse_annotation_element(data, pool)?)));
      }
      ATTRIBUTE_EXCEPTIONS => {
        let len = data.read_u16()? as usize;
        let mut v = Vec::with_capacity(len);
        for _ in 0..len {
          v.push(data.read_u16()? as i32);
        }
        put(&mut attrs, Attribute::Exceptions(v));
      }
      ATTRIBUTE_ENCLOSING_METHOD => {
        let class_index = data.read_u16()? as i32;
        let method_index = data.read_u16()? as i32;
        let class_name = pool.get_string(class_index)?;
        let (method_name, method_descriptor) = if method_index != 0 {
          let lk = pool.get_link_constant(method_index)?;
          (Some(lk.elementname.to_string()), Some(lk.descriptor.to_string()))
        } else {
          (None, None)
        };
        put(&mut attrs, Attribute::EnclosingMethod(Box::new(EnclosingMethod { class_name, method_name, method_descriptor })));
      }
      ATTRIBUTE_RUNTIME_VISIBLE_ANNOTATIONS => {
        put(&mut attrs, Attribute::RuntimeVisibleAnnotations(annotation::parse_annotations(pool, data)?));
      }
      ATTRIBUTE_RUNTIME_INVISIBLE_ANNOTATIONS => {
        put(&mut attrs, Attribute::RuntimeInvisibleAnnotations(annotation::parse_annotations(pool, data)?));
      }
      ATTRIBUTE_RUNTIME_VISIBLE_PARAMETER_ANNOTATIONS | ATTRIBUTE_RUNTIME_INVISIBLE_PARAMETER_ANNOTATIONS => {
        let len = data.read_u8()? as usize;
        let mut params = Vec::with_capacity(len);
        for _ in 0..len {
          params.push(annotation::parse_annotations(pool, data)?);
        }
        if name == ATTRIBUTE_RUNTIME_VISIBLE_PARAMETER_ANNOTATIONS {
          put(&mut attrs, Attribute::RuntimeVisibleParameterAnnotations(params));
        } else {
          put(&mut attrs, Attribute::RuntimeInvisibleParameterAnnotations(params));
        }
      }
      ATTRIBUTE_RUNTIME_VISIBLE_TYPE_ANNOTATIONS | ATTRIBUTE_RUNTIME_INVISIBLE_TYPE_ANNOTATIONS => {
        let len = data.read_u16()? as usize;
        let mut v = Vec::with_capacity(len);
        for _ in 0..len {
          v.push(annotation::parse_type_annotation(data, pool)?);
        }
        if name == ATTRIBUTE_RUNTIME_VISIBLE_TYPE_ANNOTATIONS {
          put(&mut attrs, Attribute::RuntimeVisibleTypeAnnotations(v));
        } else {
          put(&mut attrs, Attribute::RuntimeInvisibleTypeAnnotations(v));
        }
      }
      ATTRIBUTE_LOCAL_VARIABLE_TABLE => {
        let table = LocalVariableTable::read(data, pool)?;
        // merge all variable tables
        match attrs.iter_mut().find_map(|a| match a {
          Attribute::LocalVariableTable(t) => Some(t),
          _ => None,
        }) {
          Some(existing) => existing.add(&table),
          None => attrs.push(Attribute::LocalVariableTable(table)),
        }
      }
      ATTRIBUTE_LOCAL_VARIABLE_TYPE_TABLE => {
        let table = LocalVariableTable::read(data, pool)?;
        match attrs.iter_mut().find_map(|a| match a {
          Attribute::LocalVariableTypeTable(t) => Some(t),
          _ => None,
        }) {
          Some(existing) => existing.add(&table),
          None => attrs.push(Attribute::LocalVariableTypeTable(table)),
        }
      }
      ATTRIBUTE_BOOTSTRAP_METHODS => {
        let method_number = data.read_u16()? as usize;
        let mut bm = BootstrapMethods::default();
        for _ in 0..method_number {
          let bootstrap_method_ref = data.read_u16()? as i32;
          let num_args = data.read_u16()? as usize;
          let mut args = Vec::with_capacity(num_args);
          for _ in 0..num_args {
            let arg_ref = data.read_u16()? as i32;
            args.push(pool.get_constant_opt(arg_ref).cloned());
          }
          bm.method_refs.push(pool.get_link_constant(bootstrap_method_ref)?.into_owned());
          bm.method_arguments.push(args);
        }
        put(&mut attrs, Attribute::BootstrapMethods(Box::new(bm)));
      }
      ATTRIBUTE_SYNTHETIC => {
        data.discard(att_len_usize)?;
        put(&mut attrs, Attribute::Synthetic);
      }
      ATTRIBUTE_DEPRECATED => {
        data.discard(att_len_usize)?;
        put(&mut attrs, Attribute::Deprecated);
      }
      ATTRIBUTE_LINE_NUMBER_TABLE => {
        let len = data.read_u16()? as usize * 2;
        let mut info = Vec::with_capacity(len);
        let mut i = 0;
        while i < len {
          info.push(data.read_u16()? as i32);
          info.push(data.read_u16()? as i32);
          i += 2;
        }
        put(&mut attrs, Attribute::LineNumberTable(info));
      }
      ATTRIBUTE_METHOD_PARAMETERS => {
        let len = data.read_u8()? as usize;
        let mut entries = Vec::with_capacity(len);
        for _ in 0..len {
          let name_index = data.read_u16()? as i32;
          let name = if name_index != 0 { Some(pool.get_string(name_index)?) } else { None };
          let access_flags = data.read_u16()? as i32;
          entries.push(MethodParameter { name, access_flags });
        }
        put(&mut attrs, Attribute::MethodParameters(entries));
      }
      ATTRIBUTE_MODULE => {
        put(&mut attrs, Attribute::Module(Box::new(read_module(data, pool)?)));
      }
      ATTRIBUTE_RECORD => {
        let count = data.read_u16()? as usize;
        let mut components = Vec::with_capacity(count);
        for _ in 0..count {
          components.push(StructField::read_record_component(data, pool, version)?);
        }
        put(&mut attrs, Attribute::Record(components));
      }
      ATTRIBUTE_PERMITTED_SUBCLASSES => {
        let count = data.read_u16()? as usize;
        let mut classes = Vec::with_capacity(count);
        for _ in 0..count {
          classes.push(pool.get_string(data.read_u16()? as i32)?);
        }
        put(&mut attrs, Attribute::PermittedSubclasses(classes));
      }
      ATTRIBUTE_SOURCE_FILE => {
        put(&mut attrs, Attribute::SourceFile(data.read_u16()? as i32));
      }
      ATTRIBUTE_NEST_HOST => {
        put(&mut attrs, Attribute::NestHost(data.read_u16()? as i32));
      }
      _ => {
        // Unknown attribute
        data.discard(att_len_usize)?;
      }
    }
  }

  let mut lvt = None;
  let mut lvtt = None;
  for a in attrs.iter_mut() {
    match a {
      Attribute::LocalVariableTable(t) => lvt = Some(t),
      Attribute::LocalVariableTypeTable(t) => lvtt = Some(&*t),
      _ => {}
    }
  }
  if let (Some(lvt), Some(lvtt)) = (lvt, lvtt) {
    lvt.merge_signatures(lvtt);
  }
  Ok(Attributes { list: attrs.into_boxed_slice() })
}

fn read_string_list(data: &mut DataInput<'_>, pool: &ConstantPool) -> Result<Vec<String>> {
  let count = data.read_u16()? as usize;
  let mut v = Vec::with_capacity(count);
  for _ in 0..count {
    v.push(pool.get_string(data.read_u16()? as i32)?);
  }
  Ok(v)
}

fn read_module(data: &mut DataInput<'_>, pool: &ConstantPool) -> Result<ModuleAttribute> {
  let module_name = pool.get_string(data.read_u16()? as i32)?;
  let module_flags = data.read_u16()? as i32;
  let version_index = data.read_u16()? as i32;
  let module_version = if version_index != 0 { Some(pool.get_string(version_index)?) } else { None };

  let requires_count = data.read_u16()? as usize;
  let mut requires = Vec::with_capacity(requires_count);
  for _ in 0..requires_count {
    let name_index = data.read_u16()? as i32;
    let flags = data.read_u16()? as i32;
    let version_index = data.read_u16()? as i32;
    let module_name = pool.get_string(name_index)?;
    let version = if version_index == 0 { None } else { Some(pool.get_string(version_index)?) };
    requires.push(RequiresEntry { module_name, flags, module_version: version });
  }

  let exports_count = data.read_u16()? as usize;
  let mut exports = Vec::with_capacity(exports_count);
  for _ in 0..exports_count {
    let package_index = data.read_u16()? as i32;
    let flags = data.read_u16()? as i32;
    let to_modules = read_string_list(data, pool)?;
    exports.push(ExportsEntry { package_name: pool.get_string(package_index)?, flags, to_modules });
  }

  let opens_count = data.read_u16()? as usize;
  let mut opens = Vec::with_capacity(opens_count);
  for _ in 0..opens_count {
    let package_index = data.read_u16()? as i32;
    let flags = data.read_u16()? as i32;
    let to_modules = read_string_list(data, pool)?;
    opens.push(ExportsEntry { package_name: pool.get_string(package_index)?, flags, to_modules });
  }

  let uses = read_string_list(data, pool)?;

  let provides_count = data.read_u16()? as usize;
  let mut provides = Vec::with_capacity(provides_count);
  for _ in 0..provides_count {
    let interface_name = pool.get_string(data.read_u16()? as i32)?;
    let implementation_names = read_string_list(data, pool)?;
    provides.push(ProvidesEntry { interface_name, implementation_names });
  }

  Ok(ModuleAttribute { module_name, module_flags, module_version, requires, exports, opens, uses, provides })
}
