//! Ports of `StructMember`, `StructField`, `StructRecordComponent`, `StructMethod` and
//! `StructClass`. The structures are shared via `Arc`; apart from their generic signatures
//! (see [`SharedSignature`]) they are immutable after parsing.

use arcstr::ArcStr;
use foldhash::{HashMap, HashMapExt};
use std::sync::Arc;

use crate::code::bytecode_version::BytecodeVersion;
use crate::code::code_constants::*;
use crate::code::instruction::{ExceptionHandler, ExceptionTable, FullInstructionSequence, Instruction};
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::fernflower::extern_::preferences as prefs;
use crate::modules::renamer::pool_interceptor::PoolInterceptor;
use crate::structs::attr::{self, Attributes, CodeLocation, LocalVariableTable};
#[cfg(feature = "search-bench-flat")]
use crate::structs::consts::ConstantPoolScratch;
use crate::structs::consts::{ConstantPool, PooledConstant, PrimitiveConstant, FIELD, METHOD};
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::gen::generics::{self, GenericClassDescriptor, GenericFieldDescriptor, GenericMethodDescriptor};
use crate::structs::members::{Member, Members};
use crate::util::data_input::DataInput;
use crate::util::interpreter_util::make_unique_key;

pub use crate::structs::plugin_data::PluginData;
use crate::structs::shared_signature::SharedSignature;

/// `StructField` (also used for record components, which have no access flags).
#[derive(Debug, Clone)]
pub struct StructField {
  pub access_flags: i32,
  pub attributes: Attributes,
  pub name: ArcStr,
  pub descriptor: ArcStr,
  signature_cell: SharedSignature<GenericFieldDescriptor>,
  pub version: BytecodeVersion,
  /// Data attached by plugins.
  pub plugin_data: PluginData,
}

impl Member for StructField {
  fn name(&self) -> &str {
    &self.name
  }

  fn descriptor(&self) -> &str {
    &self.descriptor
  }
}

impl Member for StructMethod {
  fn name(&self) -> &str {
    &self.name
  }

  fn descriptor(&self) -> &str {
    &self.descriptor
  }
}

impl PartialEq for StructField {
  fn eq(&self, other: &Self) -> bool {
    self.name == other.name && self.descriptor == other.descriptor && self.access_flags == other.access_flags
  }
}

fn decompile_generics() -> bool {
  !lite_parse() && decompiler_context::get_option(prefs::DECOMPILE_GENERIC_SIGNATURES)
}

/// How much of a class is read (see [`StructClass::create_lite`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReadMode {
  /// All of it.
  Full,
  /// Without what only its own decompilation reads: its generic signatures and the local
  /// variable (type) and line number tables of its methods.
  Lite,
  /// Also without the code of its methods (their lengths are kept) and with only the constant
  /// pool entries the class tree and the batch plan read: the classes, the method references, the
  /// constant values of the fields and the source file.
  Shape,
}

thread_local! {
  /// How the class being read on this thread is read (see [`StructClass::create_lite`]).
  static READ_MODE: std::cell::Cell<ReadMode> = const { std::cell::Cell::new(ReadMode::Full) };
}

fn read_mode() -> ReadMode {
  READ_MODE.try_with(|l| l.get()).unwrap_or(ReadMode::Full)
}

/// Is the class being read on this thread read without its generic signatures and the tables of
/// its code (see [`ReadMode::Lite`])?
pub fn lite_parse() -> bool {
  read_mode() != ReadMode::Full
}

/// Sets [`read_mode`] while it lives.
struct ReadModeScope(ReadMode);

impl ReadModeScope {
  fn enter(mode: ReadMode) -> ReadModeScope {
    ReadModeScope(READ_MODE.try_with(|l| l.replace(mode)).unwrap_or(ReadMode::Full))
  }
}

impl Drop for ReadModeScope {
  fn drop(&mut self) {
    let _ = READ_MODE.try_with(|l| l.set(self.0));
  }
}

impl StructField {
  /// `getSignature()`
  pub fn signature(&self) -> Option<Arc<GenericFieldDescriptor>> {
    self.signature_cell.get()
  }

  pub fn has_signature(&self) -> bool {
    self.signature_cell.is_some()
  }

  /// The in-place repair of `GenericFieldDescriptor.verifyType`.
  pub fn set_signature(&self, signature: Option<GenericFieldDescriptor>) {
    self.signature_cell.set(signature);
  }

  pub fn read(data: &mut DataInput<'_>, pool: &ConstantPool, cl_qualified_name: &str, version: BytecodeVersion) -> Result<StructField> {
    let access_flags = data.read_u16()? as i32;
    let name_index = data.read_u16()? as i32;
    let descriptor_index = data.read_u16()? as i32;
    let (name, descriptor) = pool.get_class_element(FIELD, cl_qualified_name, name_index, descriptor_index)?;
    let attributes = attr::read_attributes(data, pool, true, version)?;
    let mut signature = None;
    if decompile_generics() {
      if let Some(sig) = &attributes.signature() {
        signature = generics::parse_field_signature(sig);
      }
    }
    Ok(StructField { access_flags, attributes, name, descriptor, signature_cell: SharedSignature::new(signature), version, plugin_data: PluginData::default() })
  }

  /// `StructRecordComponent.create`
  pub fn read_record_component(data: &mut DataInput<'_>, pool: &ConstantPool, version: BytecodeVersion) -> Result<StructField> {
    let name_index = data.read_u16()? as i32;
    let descriptor_index = data.read_u16()? as i32;
    let name = match pool.get_constant(name_index)? {
      crate::structs::consts::PooledConstant::Primitive(p) => p.shared_string(),
      _ => return Err(DecompError::class_cast("record component name is not a primitive constant")),
    };
    let descriptor = match pool.get_constant(descriptor_index)? {
      crate::structs::consts::PooledConstant::Primitive(p) => p.shared_string(),
      _ => return Err(DecompError::class_cast("record component descriptor is not a primitive constant")),
    };
    let attributes = attr::read_attributes(data, pool, true, version)?;
    let mut signature = None;
    if decompile_generics() {
      if let Some(sig) = &attributes.signature() {
        signature = generics::parse_field_signature(sig);
      }
    }
    Ok(StructField { access_flags: 0, attributes, name, descriptor, signature_cell: SharedSignature::new(signature), version, plugin_data: PluginData::default() })
  }

  pub fn has_modifier(&self, modifier: i32) -> bool {
    (self.access_flags & modifier) == modifier
  }

  pub fn is_synthetic(&self) -> bool {
    self.has_modifier(ACC_SYNTHETIC) || self.attributes.synthetic()
  }

  pub fn key(&self) -> String {
    make_unique_key(&self.name, &self.descriptor)
  }
}

/// `StructMethod`
#[derive(Debug, Clone)]
pub struct StructMethod {
  pub access_flags: i32,
  pub attributes: Attributes,
  pub name: ArcStr,
  pub descriptor: ArcStr,
  pub bytecode_version: BytecodeVersion,
  pub local_variables: i32,
  code_and_exceptions: Option<Arc<[u8]>>,
  /// The length of the code (also when the code is not kept, see [`ReadMode::Shape`]).
  code_length: u32,
  pub class_qualified_name: ArcStr,
  signature_cell: SharedSignature<GenericMethodDescriptor>,
  /// Data attached by plugins.
  pub plugin_data: PluginData,
  /// The parsed `descriptor` (parsed on first use; `None`: invalid, see
  /// [`StructMethod::parsed_descriptor`]).
  parsed_descriptor: std::sync::OnceLock<Option<Box<MethodDescriptor>>>,
}


impl StructMethod {
  pub fn read(
    data: &mut DataInput<'_>,
    pool: &ConstantPool,
    cl_qualified_name: &ArcStr,
    bytecode_version: BytecodeVersion,
    own: bool,
  ) -> Result<StructMethod> {
    Self::read_with_location(data, pool, cl_qualified_name, bytecode_version, own, None)
  }

  fn read_with_location(
    data: &mut DataInput<'_>, pool: &ConstantPool, cl_qualified_name: &ArcStr, bytecode_version: BytecodeVersion, own: bool,
    mut code_location: Option<&mut Option<CodeLocation>>,
  ) -> Result<StructMethod> {
    let access_flags = data.read_u16()? as i32;
    let name_index = data.read_u16()? as i32;
    let descriptor_index = data.read_u16()? as i32;
    let (name, descriptor) = pool.get_class_element(METHOD, cl_qualified_name, name_index, descriptor_index)?;
    let mut attributes = attr::read_attributes_with_location(data, pool, own, bytecode_version, code_location.as_deref_mut())?;

    let captured = code_location.as_deref().and_then(Option::as_ref);
    let (local_variables, code_and_exceptions, code_length) = if let Some(code) = captured {
      (code.local_variables, None, u32::try_from(code.bytes.len().saturating_add(4)).unwrap_or(u32::MAX))
    } else {
      match attributes.take_code() {
        Some((lv, bytes)) if own => {
          let length = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
          // (a shape keeps the length of the code only)
          (lv, if read_mode() == ReadMode::Shape { None } else { Some(Arc::from(bytes)) }, length)
        }
        _ => (-1, None, 0),
      }
    };

    let mut signature = None;
    if decompile_generics() {
      if let Some(sig) = &attributes.signature() {
        signature = generics::parse_method_signature(sig);
      }
    }

    Ok(StructMethod {
      access_flags,
      attributes,
      name,
      descriptor,
      bytecode_version,
      local_variables,
      code_and_exceptions,
      code_length,
      class_qualified_name: cl_qualified_name.clone(),
      signature_cell: SharedSignature::new(signature),
      plugin_data: PluginData::default(),
      parsed_descriptor: std::sync::OnceLock::new(),
    })
  }

  /// `MethodDescriptor.parseDescriptor(descriptor)`, parsed once (the descriptors of a class's
  /// methods are compared over and over, e.g. when looking for overridden methods).
  pub fn parsed_descriptor(&self) -> Result<&MethodDescriptor> {
    match self.parsed_descriptor.get_or_init(|| MethodDescriptor::parse(&self.descriptor).ok().map(Box::new)) {
      Some(md) => Ok(md),
      // the error of the descriptor
      None => MethodDescriptor::parse(&self.descriptor).and_then(|_| Err(crate::error::DecompError::illegal_state("descriptor parsed inconsistently"))),
    }
  }

  /// `getSignature()`
  pub fn signature(&self) -> Option<Arc<GenericMethodDescriptor>> {
    self.signature_cell.get()
  }

  pub fn has_signature(&self) -> bool {
    self.signature_cell.is_some()
  }

  /// The in-place repair of `GenericMethodDescriptor.verifyTypes`.
  pub fn set_signature(&self, signature: Option<GenericMethodDescriptor>) {
    self.signature_cell.set(signature);
  }

  /// The shared signature itself (`MethodDescriptor.genericInfo` references the same object).
  pub fn signature_handle(&self) -> SharedSignature<GenericMethodDescriptor> {
    self.signature_cell.clone()
  }

  pub fn has_modifier(&self, modifier: i32) -> bool {
    (self.access_flags & modifier) == modifier
  }

  pub fn is_synthetic(&self) -> bool {
    self.has_modifier(ACC_SYNTHETIC) || self.attributes.synthetic()
  }

  pub fn contains_code(&self) -> bool {
    self.code_length > 0 || self.code_and_exceptions.is_some()
  }

  /// Size of the code attribute in bytes (0 without code).
  pub fn code_size(&self) -> usize {
    self.code_length as usize
  }

  pub fn key(&self) -> String {
    make_unique_key(&self.name, &self.descriptor)
  }

  /// `methodDescriptor()`
  /// `methodDescriptor()` (`MethodDescriptor.parseDescriptor(this, null)`): the generic info is the
  /// method's own signature object.
  pub fn method_descriptor(&self) -> Result<MethodDescriptor> {
    let mut md = self.parsed_descriptor()?.clone();
    if self.has_signature() {
      md.add_shared_generic_descriptor(self.signature_handle());
    }
    Ok(md)
  }

  pub fn local_variable_attr(&self) -> Option<&LocalVariableTable> {
    self.attributes.local_variable_table()
  }

  /// `expandData` + `getInstructionSequence`: decodes the bytecode of this method.
  pub fn get_instruction_sequence(&self, pool: &ConstantPool) -> Result<Option<FullInstructionSequence>> {
    match &self.code_and_exceptions {
      None => Ok(None),
      Some(bytes) => {
        let mut input = DataInput::new(bytes);
        Ok(Some(self.parse_bytecode(&mut input, pool)?))
      }
    }
  }

  fn parse_bytecode(&self, input: &mut DataInput<'_>, pool: &ConstantPool) -> Result<FullInstructionSequence> {
    let mut instructions: Vec<Instruction> = Vec::new();
    let mut offset_to_index: HashMap<i32, i32> = HashMap::new();

    let length = input.read_i32()?;
    crate::code::bytecode::walk::<true, DecompError>(input, length, self.bytecode_version, |decoded| {
      let instr = Instruction::create(
        decoded.opcode, decoded.wide, decoded.group, self.bytecode_version, decoded.operands, decoded.offset, decoded.length,
      );
      offset_to_index.insert(decoded.offset, instructions.len() as i32);
      instructions.push(instr);
      Ok(())
    })?;

    // initialize exception table
    let mut handlers = Vec::new();
    let exception_count = input.read_u16()? as usize;
    for _ in 0..exception_count {
      let from_off = input.read_u16()? as i32;
      let from = *offset_to_index
        .get(&from_off)
        .ok_or_else(|| DecompError::null(format!("exception range start {} is not an instruction", from_off)))?;
      // catch block can go to the end of the method
      let to_off = input.read_u16()? as i32;
      let to = offset_to_index.get(&to_off).copied().unwrap_or(instructions.len() as i32);
      let handler_off = input.read_u16()? as i32;
      let handler = *offset_to_index
        .get(&handler_off)
        .ok_or_else(|| DecompError::null(format!("exception handler {} is not an instruction", handler_off)))?;
      let exc_class = input.read_u16()? as i32;
      let exception_class = if exc_class == 0 { None } else { Some(pool.get_string(exc_class)?) };
      handlers.push(ExceptionHandler { from, to, handler, exception_class });
    }

    for instr in instructions.iter_mut() {
      instr.init_instruction(&offset_to_index)?;
    }

    Ok(FullInstructionSequence { instructions, offset_to_index, exception_table: ExceptionTable { handlers } })
  }
}

impl std::fmt::Display for StructMethod {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(f, "{} {}", self.name, self.descriptor)
  }
}

/// `StructClass`
#[derive(Debug)]
pub struct StructClass {
  pub access_flags: i32,
  pub attributes: Attributes,
  pub qualified_name: String,
  pub super_class: Option<PrimitiveConstant>,
  own: bool,
  version: BytecodeVersion,
  interfaces: Vec<i32>,
  interface_names: Vec<String>,
  fields: Members<StructField>,
  methods: Members<StructMethod>,
  signature_cell: SharedSignature<GenericClassDescriptor>,
  pool: ConstantPool,
  /// `genericHiarachy` cache of `getAllGenerics()`
  generic_hierarchy: std::sync::OnceLock<Arc<GenericHierarchy>>,
  /// Data attached by plugins.
  pub plugin_data: PluginData,
  /// Read without its generic signatures and the tables of its code (see [`StructClass::create_lite`]).
  lite: bool,
}

/// `Map<String, Map<VarType, VarType>>` of `StructClass.getAllGenerics()`.
pub type GenericHierarchy = HashMap<String, crate::util::java_hash::JavaHashMap<crate::structs::gen::var_type::VarType, crate::structs::gen::var_type::VarType>>;

impl StructClass {
  /// `StructClass.create(in, own)`
  /// `StructClass.create(in, own)`; the strings of the pool are shared through the interner.
  pub fn create(
    bytes: &[u8],
    own: bool,
    interceptor: Option<Arc<PoolInterceptor>>,
    interner: Option<&Arc<crate::structs::interner::StringInterner>>,
  ) -> Result<StructClass> {
    Self::create_lite(bytes, own, interceptor, interner, ReadMode::Full)
  }

  /// [`StructClass::create`], reading only what `mode` says (`LOW_MEMORY`: the classes are read
  /// again in full before they are decompiled, see [`StructClass::is_lite`]).
  pub fn create_lite(
    bytes: &[u8],
    own: bool,
    interceptor: Option<Arc<PoolInterceptor>>,
    interner: Option<&Arc<crate::structs::interner::StringInterner>>,
    mode: ReadMode,
  ) -> Result<StructClass> {
    let _mode = ReadModeScope::enter(mode);
    // The type names of signatures are shared like the strings in the pool.
    let _names = crate::structs::gen::var_type::ClassNames::new(interner);
    let mut input = DataInput::new(bytes);
    let version = Self::read_version(&mut input)?;
    let pool = ConstantPool::read(&mut input, interceptor, interner.map(Arc::as_ref))?;
    Self::read_body(&mut input, pool, own, mode, version, None)
  }

  #[cfg(feature = "search-bench-flat")]
  pub(crate) fn create_for_search(
    bytes: &[u8], locations: &mut Vec<Option<CodeLocation>>, scratch: &mut ConstantPoolScratch,
  ) -> Result<Self> {
    locations.clear();
    let mode = ReadMode::Lite;
    let _mode = ReadModeScope::enter(mode);
    let _names = crate::structs::gen::var_type::ClassNames::new(None);
    let mut input = DataInput::new(bytes);
    let version = Self::read_version(&mut input)?;
    let pool = ConstantPool::read_with_scratch(&mut input, None, None, scratch)?;
    Self::read_body(&mut input, pool, true, mode, version, Some(locations))
  }

  #[cfg(feature = "search-bench-flat")]
  pub(crate) fn recycle_search_pool(self, scratch: &mut ConstantPoolScratch) {
    scratch.recycle(self.pool);
  }

  fn read_version(input: &mut DataInput<'_>) -> Result<BytecodeVersion> {
    input.discard(4)?;
    let minor_version = input.read_u16()? as i32;
    let major_version = input.read_u16()? as i32;
    Ok(BytecodeVersion::new(major_version, minor_version))
  }

  fn read_body(
    input: &mut DataInput<'_>, pool: ConstantPool, own: bool, mode: ReadMode, bytecode_version: BytecodeVersion,
    mut locations: Option<&mut Vec<Option<CodeLocation>>>,
  ) -> Result<Self> {
    let access_flags = input.read_u16()? as i32;
    let this_class_idx = input.read_u16()? as i32;
    let super_class_idx = input.read_u16()? as i32;
    let qualified_name = pool.get_string(this_class_idx)?;
    // the name of the class in its methods
    let shared_name = pool.get_shared_string(this_class_idx)?;
    let super_class = if super_class_idx == 0 || pool.get_constant_opt(super_class_idx).is_none() {
      None
    } else {
      Some(pool.get_primitive_constant(super_class_idx)?.into_owned())
    };

    let length = input.read_u16()? as usize;
    let mut interfaces = Vec::with_capacity(length);
    let mut interface_names = Vec::with_capacity(length);
    for _ in 0..length {
      let idx = input.read_u16()? as i32;
      interfaces.push(idx);
      interface_names.push(pool.get_string(idx)?);
    }

    let length = input.read_u16()? as usize;
    let mut fields = Members::with_capacity(length);
    for _ in 0..length {
      let field = StructField::read(input, &pool, &qualified_name, bytecode_version)?;
      fields.push(Arc::new(field));
    }

    let length = input.read_u16()? as usize;
    let mut methods = Members::with_capacity(length);
    for _ in 0..length {
      let method = if let Some(locations) = locations.as_deref_mut() {
        let mut location = None;
        let method = StructMethod::read_with_location(input, &pool, &shared_name, bytecode_version, own, Some(&mut location))?;
        locations.push(location);
        method
      } else {
        StructMethod::read(input, &pool, &shared_name, bytecode_version, own)?
      };
      if methods.push(Arc::new(method)) {
        if let Some(method) = methods.last() {
          let full_name = format!("{}.{}{}", qualified_name, method.name, method.descriptor);
          decompiler_context::log(&format!("Duplicate method {}", full_name), Severity::Warn);
        }
      }
    }

    let attributes = attr::read_attributes(input, &pool, true, bytecode_version)?;

    let mut signature = None;
    if decompile_generics() {
      if let Some(sig) = &attributes.signature() {
        signature = generics::parse_class_signature(&qualified_name, sig);
      }
    }

    // a shape: the entries of the pool the class tree and the batch plan read (classes, method
    // references, the constant values of the fields, the source file)
    let pool = if mode == ReadMode::Shape {
      let mut indices: Vec<usize> = fields.iter().filter_map(|f| f.attributes.constant_value()).filter_map(|i| usize::try_from(i).ok()).collect();
      indices.extend(attributes.source_file().and_then(|i| usize::try_from(i).ok()));
      indices.sort_unstable();
      pool.retain(|i, c| match c {
        PooledConstant::Primitive(p) => p.type_ == CONSTANT_CLASS || indices.binary_search(&i).is_ok(),
        PooledConstant::Link(l) => l.type_ == CONSTANT_METHODREF || l.type_ == CONSTANT_INTERFACE_METHODREF,
      })
    } else {
      pool
    };

    Ok(StructClass {
      access_flags,
      attributes,
      qualified_name,
      super_class,
      own,
      version: bytecode_version,
      interfaces,
      interface_names,
      fields,
      methods,
      signature_cell: SharedSignature::new(signature),
      pool,
      generic_hierarchy: std::sync::OnceLock::new(),
      plugin_data: PluginData::default(),
      lite: mode != ReadMode::Full,
    })
  }

  /// Was the class read without its generic signatures and the tables of its code (see
  /// [`StructClass::create_lite`])?
  pub fn is_lite(&self) -> bool {
    self.lite
  }

  /// `getSignature()`
  pub fn signature(&self) -> Option<Arc<GenericClassDescriptor>> {
    self.signature_cell.get()
  }

  pub fn has_signature(&self) -> bool {
    self.signature_cell.is_some()
  }

  /// The class as the classes of other batches see it with `LOW_MEMORY`: its name, access flags
  /// and version only (no members, attributes, super types or constants). The registry does not
  /// have it (see `StructContext::hide_class`); its node in the class tree has the stub.
  pub fn stub(&self) -> StructClass {
    StructClass {
      access_flags: self.access_flags,
      attributes: Attributes::default(),
      qualified_name: self.qualified_name.clone(),
      super_class: None,
      own: self.own,
      version: self.version,
      interfaces: Vec::new(),
      interface_names: Vec::new(),
      fields: Members::default(),
      methods: Members::default(),
      signature_cell: SharedSignature::new(None),
      pool: ConstantPool::empty(),
      generic_hierarchy: std::sync::OnceLock::new(),
      plugin_data: PluginData::default(),
      lite: false,
    }
  }

  /// Is this a stub (see [`StructClass::stub`])?
  pub fn is_stub(&self) -> bool {
    self.pool.is_empty()
  }

  /// The in-place repair of `GenericClassDescriptor.verifyTypes`.
  pub fn set_signature(&self, signature: Option<GenericClassDescriptor>) {
    self.signature_cell.set(signature);
  }

  pub fn get_version(&self) -> BytecodeVersion {
    self.version
  }

  pub fn has_modifier(&self, modifier: i32) -> bool {
    (self.access_flags & modifier) == modifier
  }

  pub fn is_synthetic(&self) -> bool {
    self.has_modifier(ACC_SYNTHETIC) || self.attributes.synthetic()
  }

  pub fn has_attribute(&self, name: &str) -> bool {
    self.attributes.has(name)
  }

  pub fn has_field(&self, name: &str, descriptor: &str) -> bool {
    self.get_field(name, descriptor).is_some()
  }

  pub fn get_field(&self, name: &str, descriptor: &str) -> Option<&Arc<StructField>> {
    self.fields.find(name, descriptor)
  }

  pub fn get_method_by_key(&self, key: &str) -> Option<&Arc<StructMethod>> {
    self.methods.get_with_key(key)
  }

  pub fn get_method(&self, name: &str, descriptor: &str) -> Option<&Arc<StructMethod>> {
    self.methods.find(name, descriptor)
  }

  pub fn get_interface(&self, i: usize) -> Option<&str> {
    self.interface_names.get(i).map(|s| s.as_str())
  }

  pub fn pool(&self) -> &ConstantPool {
    &self.pool
  }

  /// Record components; `None` if this class is not a record.
  pub fn get_record_components(&self) -> Option<Vec<StructField>> {
    match self.attributes.record() {
      Some(r) => Some(r.to_vec()),
      None => {
        // If our class extends j.l.Record but also has no components, it's probably malformed.
        // Force processing as a record anyway, in the hopes that we can come to a better result.
        if self.super_class.as_ref().map(|s| s.get_string() == "java/lang/Record").unwrap_or(false) {
          return Some(Vec::new());
        }
        None
      }
    }
  }

  pub fn get_interfaces(&self) -> &[i32] {
    &self.interfaces
  }

  pub fn get_interface_names(&self) -> &[String] {
    &self.interface_names
  }

  pub fn get_methods(&self) -> &Members<StructMethod> {
    &self.methods
  }

  pub fn get_fields(&self) -> &Members<StructField> {
    &self.fields
  }

  pub fn is_own(&self) -> bool {
    self.own
  }

  /// Name of the super class, if any.
  pub fn super_class_name(&self) -> Option<&str> {
    self.super_class.as_ref().map(|s| s.get_string())
  }

  /// The outline of the class (see [`ClassOutline`]).
  pub fn outline(&self) -> ClassOutline {
    ClassOutline {
      qualified_name: self.qualified_name.clone(),
      super_class: self.super_class_name().map(str::to_string),
      interface_names: self.interface_names.clone().into_boxed_slice(),
      field_names: self.fields.iter().map(|f| f.name.clone()).collect(),
      instance_methods: self.methods.iter().filter(|m| !m.has_modifier(ACC_STATIC)).map(|m| (m.name.clone(), m.descriptor.clone())).collect(),
      member_classes: member_classes(self).map(|(simple, name)| (simple.to_string(), name.to_string())).collect(),
      sealed: self.attributes.permitted_subclasses().is_some(),
    }
  }
}

/// The member classes of `cl`: the `InnerClasses` entries it encloses that have a simple name
/// (simple name, class name).
fn member_classes(cl: &StructClass) -> impl Iterator<Item = (&str, &str)> {
  cl.attributes
    .inner_classes()
    .into_iter()
    .flatten()
    .filter(|e| e.enclosing_name.as_deref() == Some(cl.qualified_name.as_str()))
    .filter_map(|e| e.simple_name.as_deref().map(|simple| (simple, e.inner_name.as_str())))
}

/// What decides how its subclasses are written, next to the code of a class: its super types, the
/// names of its fields and of its member classes (they shadow the names of other classes in its
/// subclasses), its instance methods (the methods of its subclasses that override them are
/// `@Override`) and whether it is sealed (its subclasses are `non-sealed`). With `LOW_MEMORY` the
/// classes of other batches are known by their outlines only (see `StructContext::hide_class`).
#[derive(Debug)]
pub struct ClassOutline {
  qualified_name: String,
  super_class: Option<String>,
  interface_names: Box<[String]>,
  field_names: Box<[ArcStr]>,
  /// The methods that are not static: name, descriptor.
  instance_methods: Box<[(ArcStr, ArcStr)]>,
  /// See [`member_classes`].
  member_classes: Box<[(String, String)]>,
  sealed: bool,
}

/// The outline of a class (see [`ClassOutline`]): read from its structure, or, for a class of
/// another batch (`LOW_MEMORY`), the outline that was kept of it (see `StructContext::outline`).
#[derive(Clone)]
pub enum Outline {
  Class(Arc<StructClass>),
  Kept(Arc<ClassOutline>),
}

impl Outline {
  pub fn qualified_name(&self) -> &str {
    match self {
      Outline::Class(c) => &c.qualified_name,
      Outline::Kept(o) => &o.qualified_name,
    }
  }

  pub fn super_class_name(&self) -> Option<&str> {
    match self {
      Outline::Class(c) => c.super_class_name(),
      Outline::Kept(o) => o.super_class.as_deref(),
    }
  }

  pub fn interface_names(&self) -> &[String] {
    match self {
      Outline::Class(c) => c.get_interface_names(),
      Outline::Kept(o) => &o.interface_names,
    }
  }

  /// Calls `f` with the name of every field of the class.
  pub fn for_each_field_name(&self, mut f: impl FnMut(&ArcStr)) {
    match self {
      Outline::Class(c) => c.fields.iter().for_each(|field| f(&field.name)),
      Outline::Kept(o) => o.field_names.iter().for_each(f),
    }
  }

  /// Calls `f` with the simple name and the class name of every member class of the class.
  pub fn for_each_member_class(&self, mut f: impl FnMut(&str, &str)) {
    match self {
      Outline::Class(c) => member_classes(c).for_each(|(simple, name)| f(simple, name)),
      Outline::Kept(o) => o.member_classes.iter().for_each(|(simple, name)| f(simple, name)),
    }
  }

  /// Does the class have a method `name` with the descriptor `md` that is not static?
  pub fn has_instance_method(&self, name: &str, md: &MethodDescriptor) -> Result<bool> {
    match self {
      Outline::Class(c) => {
        for method in c.methods.iter() {
          if *md == *method.parsed_descriptor()? && name == method.name && !method.has_modifier(ACC_STATIC) {
            return Ok(true);
          }
        }
        Ok(false)
      }
      Outline::Kept(o) => {
        for (method_name, descriptor) in o.instance_methods.iter() {
          if name == method_name.as_str() && *md == MethodDescriptor::parse(descriptor)? {
            return Ok(true);
          }
        }
        Ok(false)
      }
    }
  }

  /// Is the class sealed (does it have a `PermittedSubclasses` attribute)?
  pub fn is_sealed(&self) -> bool {
    match self {
      Outline::Class(c) => c.attributes.permitted_subclasses().is_some(),
      Outline::Kept(o) => o.sealed,
    }
  }
}

impl std::fmt::Display for StructClass {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str(&self.qualified_name)
  }
}

impl StructClass {
  /// `getGenericMap(type)`
  fn get_generic_map(&self, t: Option<&crate::structs::gen::var_type::VarType>) -> Result<crate::util::java_hash::JavaHashMap<crate::structs::gen::var_type::VarType, crate::structs::gen::var_type::VarType>> {
    use crate::structs::gen::var_type as vt;
    let mut ret = crate::util::java_hash::JavaHashMap::new();
    let (sig, t) = match (self.signature(), t) {
      (Some(s), Some(t)) if t.is_generic() => (s, t),
      _ => return Ok(ret),
    };
    let args = t.arguments();
    //Invalid instance type?
    if args.len() != sig.fparameters.len() {
      return Ok(ret);
    }
    for (x, p) in sig.fparameters.iter().enumerate() {
      if let Some(Some(var)) = args.get(x) {
        ret.insert(vt::parse(&format!("T{};", p))?, var.clone());
      }
    }
    Ok(ret)
  }

  /// `getAllGenerics()`
  pub fn get_all_generics(&self) -> Result<Arc<GenericHierarchy>> {
    use crate::structs::gen::var_type as vt;
    use crate::util::java_hash::JavaHashMap;
    if let Some(h) = self.generic_hierarchy.get() {
      return Ok(h.clone());
    }
    let _g = crate::util::depth::guard()?;
    let sctx = decompiler_context::struct_context();

    let mut ret: GenericHierarchy = HashMap::new();
    if let Some(sig) = &self.signature() {
      if !sig.fparameters.is_empty() {
        let mut mine = JavaHashMap::new();
        for par in &sig.fparameters {
          let t = vt::parse(&format!("T{};", par))?;
          mine.insert(t.clone(), t);
        }
        ret.insert(self.qualified_name.clone(), mine);
      }
    }

    //Is there a better way? Is the signature forced to contain all interfaces?
    let mut visited: foldhash::HashSet<String> = <foldhash::HashSet<_> as foldhash::HashSetExt>::new();
    if let Some(sig) = &self.signature() {
      for intf in &sig.superinterfaces {
        visited.insert(intf.val().to_string());

        if let Some(cls) = sctx.as_ref().and_then(|c| c.get_class(intf.val())) {
          let m = cls.get_generic_map(Some(intf))?;
          let all = cls.get_all_generics()?;
          for (k, v) in all.iter() {
            if v.is_empty() {
              ret.insert(k.clone(), v.clone());
            } else {
              let mut sub = JavaHashMap::new();
              for (k2, v2) in v.iter() {
                sub.insert(k2.clone(), m.get(v2).cloned().unwrap_or_else(|| v2.clone()));
              }
              ret.insert(k.clone(), sub);
            }
          }
        }
      }
    }

    for intf in &self.interface_names {
      if visited.contains(intf) {
        continue;
      }
      if let Some(cls) = sctx.as_ref().and_then(|c| c.get_class(intf)) {
        let all = cls.get_all_generics()?;
        for (k, v) in all.iter() {
          ret.insert(k.clone(), v.clone());
        }
      }
    }

    if let Some(sc) = &self.super_class {
      if let Some(cls) = sctx.as_ref().and_then(|c| c.get_class(sc.get_string())) {
        let m = match &self.signature() {
          None => JavaHashMap::new(),
          Some(sig) => cls.get_generic_map(sig.superclass.as_ref())?,
        };
        let all = cls.get_all_generics()?;
        if m.is_empty() {
          for (k, v) in all.iter() {
            ret.insert(k.clone(), v.clone());
          }
        } else {
          for (k, v) in all.iter() {
            if v.is_empty() {
              ret.insert(k.clone(), v.clone());
            } else {
              let mut sub = JavaHashMap::new();
              for (k2, v2) in v.iter() {
                sub.insert(k2.clone(), m.get(v2).cloned().unwrap_or_else(|| v2.clone()));
              }
              ret.insert(k.clone(), sub);
            }
          }
        }
      }
    }

    let h = Arc::new(ret);
    let _ = self.generic_hierarchy.set(h.clone());
    Ok(h)
  }
}
