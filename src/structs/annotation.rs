//! Class-file level representation of annotations and annotation element values.
//!
//! The Java implementation stores annotations directly as `Exprent` trees inside the
//! attributes. Class structures are immutable and shared in this port, so annotations are
//! kept as plain data and converted into IR expressions when a method or class is processed.

use crate::error::{DecompError, Result};
use crate::structs::consts::{ConstValue, ConstantPool};
use crate::structs::gen::descriptor::FieldDescriptor;
use crate::structs::gen::var_type::*;
use crate::util::data_input::DataInput;

/// An annotation (`AnnotationExprent`).
#[derive(Debug, Clone, PartialEq)]
pub struct Annotation {
  /// Internal class name of the annotation type.
  pub class_name: String,
  pub par_names: Vec<String>,
  pub par_values: Vec<AnnotationValue>,
}

/// An annotation element value.
#[derive(Debug, Clone, PartialEq)]
pub enum AnnotationValue {
  /// `ConstExprent(type, value)` for primitive and string constants.
  Const { type_: VarType, value: ConstValue },
  /// `ConstExprent(VARTYPE_CLASS, className)` for class literals.
  Class { value: String },
  /// `FieldExprent(constName, className, static, descriptor)` for enum constants.
  Enum { const_name: String, class_name: String, descriptor: String },
  /// `NewExprent` array initializer.
  Array { new_type: VarType, elements: Vec<AnnotationValue> },
  /// Nested annotation.
  Annotation(Annotation),
}

impl AnnotationValue {
  /// Equivalent of `getExprType()` of the expression the value converts to.
  pub fn expr_type(&self) -> Result<VarType> {
    Ok(match self {
      AnnotationValue::Const { type_, .. } => type_.clone(),
      AnnotationValue::Class { .. } => VARTYPE_CLASS,
      AnnotationValue::Enum { descriptor, .. } => FieldDescriptor::parse(descriptor)?.type_,
      AnnotationValue::Array { new_type, .. } => new_type.clone(),
      AnnotationValue::Annotation(_) => VARTYPE_VOID,
    })
  }
}

/// A type annotation (`TypeAnnotation`).
#[derive(Debug, Clone, PartialEq)]
pub struct TypeAnnotationData {
  pub target: i32,
  pub path: Vec<PathValue>,
  pub annotation: Annotation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PathKind {
  DeeperArray,
  DeeperNested,
  OnWildcard,
  GenericArgument,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PathValue {
  pub kind: PathKind,
  pub type_arg: i32,
}

pub const CLASS_TYPE_PARAMETER: i32 = 0x00;
pub const METHOD_TYPE_PARAMETER: i32 = 0x01;
pub const SUPER_TYPE_REFERENCE: i32 = 0x10;
pub const CLASS_TYPE_PARAMETER_BOUND: i32 = 0x11;
pub const METHOD_TYPE_PARAMETER_BOUND: i32 = 0x12;
pub const FIELD: i32 = 0x13;
pub const METHOD_RETURN_TYPE: i32 = 0x14;
pub const METHOD_RECEIVER: i32 = 0x15;
pub const METHOD_PARAMETER: i32 = 0x16;
pub const THROWS_REFERENCE: i32 = 0x17;
pub const LOCAL_VARIABLE: i32 = 0x40;
pub const RESOURCE_VARIABLE: i32 = 0x41;
pub const CATCH_CLAUSE: i32 = 0x42;
pub const EXPR_INSTANCEOF: i32 = 0x43;
pub const EXPR_NEW: i32 = 0x44;
pub const EXPR_CONSTRUCTOR_REF: i32 = 0x45;
pub const EXPR_METHOD_REF: i32 = 0x46;
pub const TYPE_ARG_CAST: i32 = 0x47;
pub const TYPE_ARG_CONSTRUCTOR_CALL: i32 = 0x48;
pub const TYPE_ARG_METHOD_CALL: i32 = 0x49;
pub const TYPE_ARG_CONSTRUCTOR_REF: i32 = 0x4A;
pub const TYPE_ARG_METHOD_REF: i32 = 0x4B;

impl TypeAnnotationData {
  pub fn target_type(&self) -> i32 {
    self.target >> 24
  }

  pub fn index(&self) -> i32 {
    self.target & 0xFFFF
  }

  pub fn is_top_level(&self) -> bool {
    self.path.is_empty()
  }
}

/// `StructAnnotationAttribute.parseAnnotations`
pub fn parse_annotations(pool: &ConstantPool, data: &mut DataInput<'_>) -> Result<Vec<Annotation>> {
  let len = data.read_u16()? as usize;
  let mut annotations = Vec::with_capacity(len);
  for _ in 0..len {
    annotations.push(parse_annotation(data, pool)?);
  }
  Ok(annotations)
}

/// `StructAnnotationAttribute.parseAnnotation`
pub fn parse_annotation(data: &mut DataInput<'_>, pool: &ConstantPool) -> Result<Annotation> {
  let class_name = pool.get_string(data.read_u16()? as i32)?;
  let len = data.read_u16()? as usize;
  let mut par_names = Vec::with_capacity(len);
  let mut par_values = Vec::with_capacity(len);
  for _ in 0..len {
    par_names.push(pool.get_string(data.read_u16()? as i32)?);
    par_values.push(parse_annotation_element(data, pool)?);
  }
  let class_name = VarType::from_signature(&class_name)?.val().to_string();
  Ok(Annotation { class_name, par_names, par_values })
}

/// `StructAnnotationAttribute.parseAnnotationElement`
pub fn parse_annotation_element(data: &mut DataInput<'_>, pool: &ConstantPool) -> Result<AnnotationValue> {
  let tag = data.read_u8()? as char;
  match tag {
    'e' => {
      // enum constant
      let class_name = pool.get_string(data.read_u16()? as i32)?;
      let const_name = pool.get_string(data.read_u16()? as i32)?;
      let descr = FieldDescriptor::parse(&class_name)?;
      Ok(AnnotationValue::Enum {
        const_name,
        class_name: descr.type_.val().to_string(),
        descriptor: descr.descriptor_string.to_string(),
      })
    }
    'c' => {
      // class
      let descriptor = pool.get_string(data.read_u16()? as i32)?;
      let t = FieldDescriptor::parse(&descriptor)?.type_;
      let value = match t.type_ {
        CodeType::Object => t.val().to_string(),
        CodeType::Byte => "byte".to_string(),
        CodeType::Char => "char".to_string(),
        CodeType::Double => "double".to_string(),
        CodeType::Float => "float".to_string(),
        CodeType::Int => "int".to_string(),
        CodeType::Long => "long".to_string(),
        CodeType::Short => "short".to_string(),
        CodeType::Boolean => "boolean".to_string(),
        CodeType::Void => "void".to_string(),
        other => return Err(DecompError::runtime(format!("invalid class type: {:?}", other))),
      };
      Ok(AnnotationValue::Class { value })
    }
    '[' => {
      // array
      let len = data.read_u16()? as usize;
      let mut elements = Vec::with_capacity(len);
      for _ in 0..len {
        elements.push(parse_annotation_element(data, pool)?);
      }
      let new_type = match elements.first() {
        None => VarType::new(CodeType::Object, 1, Some("java/lang/Object")),
        Some(first) => {
          let et = first.expr_type()?;
          VarType::new_shared(et.type_, 1, et.value.clone())
        }
      };
      Ok(AnnotationValue::Array { new_type, elements })
    }
    '@' => Ok(AnnotationValue::Annotation(parse_annotation(data, pool)?)),
    _ => {
      let cn = pool.get_primitive_constant(data.read_u16()? as i32)?;
      let type_ = match tag {
        'B' => VARTYPE_BYTE,
        'C' => VARTYPE_CHAR,
        'D' => VARTYPE_DOUBLE,
        'F' => VARTYPE_FLOAT,
        'I' => VARTYPE_INT,
        'J' => VARTYPE_LONG,
        'S' => VARTYPE_SHORT,
        'Z' => VARTYPE_BOOLEAN,
        's' => VARTYPE_STRING,
        _ => return Err(DecompError::runtime("invalid element type!")),
      };
      Ok(AnnotationValue::Const { type_, value: cn.into_owned().value })
    }
  }
}

/// `StructTypeAnnotationAttribute.parse`
pub fn parse_type_annotation(data: &mut DataInput<'_>, pool: &ConstantPool) -> Result<TypeAnnotationData> {
  let target_type = data.read_u8()? as i32;
  let mut target = target_type << 24;
  match target_type {
    CLASS_TYPE_PARAMETER | METHOD_TYPE_PARAMETER | METHOD_PARAMETER => {
      target |= data.read_u8()? as i32;
    }
    SUPER_TYPE_REFERENCE | CLASS_TYPE_PARAMETER_BOUND | METHOD_TYPE_PARAMETER_BOUND | THROWS_REFERENCE | CATCH_CLAUSE
    | EXPR_INSTANCEOF | EXPR_NEW | EXPR_CONSTRUCTOR_REF | EXPR_METHOD_REF => {
      target |= data.read_u16()? as i32;
    }
    TYPE_ARG_CAST | TYPE_ARG_CONSTRUCTOR_CALL | TYPE_ARG_METHOD_CALL | TYPE_ARG_CONSTRUCTOR_REF | TYPE_ARG_METHOD_REF => {
      data.discard(3)?;
    }
    LOCAL_VARIABLE | RESOURCE_VARIABLE => {
      let n = data.read_u16()? as usize;
      data.discard(n * 6)?;
    }
    FIELD | METHOD_RETURN_TYPE | METHOD_RECEIVER => {}
    _ => return Err(DecompError::runtime(format!("unknown target type: {}", target_type))),
  }

  let path_length = data.read_u8()? as usize;
  let mut path = Vec::with_capacity(path_length);
  for _ in 0..path_length {
    let kind_idx = data.read_i8()?;
    let type_arg = data.read_i8()? as i32;
    let kind = match kind_idx {
      0 => PathKind::DeeperArray,
      1 => PathKind::DeeperNested,
      2 => PathKind::OnWildcard,
      3 => PathKind::GenericArgument,
      k => return Err(DecompError::index(format!("Index {} out of bounds for length 4", k))),
    };
    if kind != PathKind::GenericArgument && type_arg != 0 {
      return Err(DecompError::illegal_state("Illegal path data"));
    }
    path.push(PathValue { kind, type_arg });
  }

  let annotation = parse_annotation(data, pool)?;
  Ok(TypeAnnotationData { target, path, annotation })
}
