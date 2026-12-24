//! Port of `KotlinChooser`: Kotlin classes carry `@kotlin.Metadata`, whose data is parsed into the
//! Kotlin elements of the class and its members.

use std::sync::Arc;

use prost::Message;

use crate::api::plugin::LanguageChooser;
use crate::error::{DecompError, Result};
use crate::fernflower::decompiler_context;
use crate::fernflower::extern_::logger::Severity;
use crate::structs::annotation::{Annotation, AnnotationValue};
use crate::structs::consts::ConstValue;
use crate::structs::struct_class::StructClass;

use super::kstruct::{self, KClass, KElement, KFile, KFunction};
use super::metadata::proto;
use super::metadata::{decode_bytes, MetadataNameResolver};
use super::{ALWAYS_EXPORT_METADATA, DECOMPILE_KOTLIN};

/// `KotlinChooser`
pub struct KotlinChooser;

impl LanguageChooser for KotlinChooser {
  fn is_language(&self, cl: &StructClass) -> bool {
    is_language(cl)
  }

  // Processing a class with a companion object parses the metadata of the companion again
  // (`KotlinObjectProcessors.parseWithCompanion`), which changes the Kotlin data of methods: the
  // property accessors of the companion (their properties then know the fields in the class) and
  // static methods of the class (the bridges and default argument methods of companion members
  // become hidden). The functions of the companion get equal data again. The processing of a call
  // reads the data of the called method (`KInvocationExprent`).
  fn shares_processing_state(&self, cl: &StructClass, name: &str, descriptor: &str) -> bool {
    parse_metadata_for(cl);
    let element = match kstruct::kelement_of_class(cl) {
      Some(e) => e,
      None => return false,
    };
    let c = match &*element {
      KElement::Class(c) => c,
      _ => return false,
    };
    let method = match kstruct::find_method(cl, name, descriptor) {
      Some(m) => m,
      None => return false,
    };
    let is_companion = super::metadata::flags::CLASS_KIND.get(c.flags()) == Some(super::metadata::proto::ClassKind::CompanionObject);
    if is_companion && kstruct::property_method(&method).is_some() {
      return true;
    }
    if c.proto.companion_object_name.is_none() {
      return false;
    }
    if method.has_modifier(crate::code::code_constants::ACC_STATIC) {
      return true;
    }
    // a member of the class named like a member of the companion is marked as its bridge
    let companion_name = match c.resolver().and_then(|r| r.resolve(c.proto.companion_object_name())) {
      Ok(n) => n,
      Err(_) => return true,
    };
    match decompiler_context::struct_context().and_then(|sc| sc.get_class(&format!("{}${}", cl.qualified_name, companion_name))) {
      Some(companion) => kstruct::find_method(&companion, name, descriptor).is_some(),
      None => true,
    }
  }
}

/// `new KotlinChooser().isLanguage(cl)`
pub fn is_language(cl: &StructClass) -> bool {
  let decomp_enabled = decompiler_context::get_option(DECOMPILE_KOTLIN);
  if !decomp_enabled && !decompiler_context::get_option(ALWAYS_EXPORT_METADATA) {
    return false;
  }

  // Try to find @Metadata()
  if metadata_annotation(cl).is_some() {
    parse_metadata_for(cl);
    return decomp_enabled;
  }

  false
}

/// The `@kotlin.Metadata` annotation (runtime visible annotations first).
fn metadata_annotation(cl: &StructClass) -> Option<&Annotation> {
  for list in [cl.attributes.runtime_visible_annotations(), cl.attributes.runtime_invisible_annotations()].into_iter().flatten() {
    if let Some(a) = list.iter().find(|a| a.class_name == "kotlin/Metadata") {
      return Some(a);
    }
  }
  None
}

/// `KotlinChooser.parseMetadataFor(cl)`
pub fn parse_metadata_for(cl: &StructClass) {
  if kstruct::kelement_of_class(cl).is_some() {
    return;
  }

  let anno = match metadata_annotation(cl) {
    Some(a) => a.clone(),
    None => return,
  };

  if let Err(e) = parse(cl, &anno) {
    if e.is_cancelled() {
      return;
    }
    decompiler_context::log_err(&format!("Failed to parse metadata for class {}", cl.qualified_name), Severity::Warn, &e);
  }
}

fn par_index(anno: &Annotation, name: &str) -> Option<usize> {
  anno.par_names.iter().position(|n| n == name)
}

fn par_value(anno: &Annotation, index: usize) -> Result<&AnnotationValue> {
  anno.par_values.get(index).ok_or_else(|| DecompError::index(format!("Index {} out of bounds for length {}", index, anno.par_values.len())))
}

/// `(String) ((ConstExprent) value).getValue()`
fn string_value(v: &AnnotationValue) -> Result<String> {
  match v {
    AnnotationValue::Const { value: ConstValue::Str(s), .. } => Ok(s.to_string()),
    AnnotationValue::Const { .. } => Err(DecompError::class_cast("the annotation value is no String")),
    _ => Err(DecompError::class_cast("the annotation value is no ConstExprent")),
  }
}

/// `getDataFromExpr((NewExprent) value)`
fn data_from_expr(v: &AnnotationValue) -> Result<Vec<String>> {
  match v {
    AnnotationValue::Array { elements, .. } => elements.iter().map(string_value).collect(),
    _ => Err(DecompError::class_cast("the annotation value is no NewExprent")),
  }
}

fn parse(cl: &StructClass, anno: &Annotation) -> Result<()> {
  let k_index = par_index(anno, "k");
  let d1_index = par_index(anno, "d1");
  let d2_index = par_index(anno, "d2");

  let k_index = match k_index {
    Some(i) => i,
    None => {
      decompiler_context::log(
        &format!("No k attribute (type) in class metadata for class {}, cannot continue Kotlin parsing", cl.qualified_name),
        Severity::Warn,
      );
      return Ok(());
    }
  };

  // (int) ((ConstExprent) anno.getParValues().get(kIndex)).getValue()
  let k = match par_value(anno, k_index)? {
    AnnotationValue::Const { value: ConstValue::Int(k), .. } => *k,
    AnnotationValue::Const { .. } => return Err(DecompError::class_cast("k is no Integer")),
    _ => return Err(DecompError::class_cast("k is no ConstExprent")),
  };

  let d1_index = match d1_index {
    Some(i) => i,
    None => {
      let super_class = cl.super_class.as_ref().ok_or_else(|| DecompError::null("class without super class"))?;
      let function_ref = super_class.get_string() == "kotlin/jvm/internal/FunctionReferenceImpl";
      if function_ref {
        kstruct::put_class_element(cl, KElement::FunctionReference);
      }

      let resolution = if function_ref { "assuming function reference" } else { "cannot continue Kotlin parsing" };
      decompiler_context::log(&format!("No d1 attribute (data) in class metadata for class {}, {}", cl.qualified_name, resolution), Severity::Warn);
      return Ok(());
    }
  };

  if d2_index.is_none() {
    decompiler_context::log(&format!("No d2 attribute (strings) in class metadata for class {}", cl.qualified_name), Severity::Warn);
  }

  let data1 = data_from_expr(par_value(anno, d1_index)?)?;

  let buf = decode_bytes(&data1)?;
  let mut input: &[u8] = &buf;

  let resolver = match d2_index {
    Some(i) => {
      let data2 = data_from_expr(par_value(anno, i)?)?;
      // parseDelimitedFrom returns null at the end of the stream (the resolver then fails)
      if input.is_empty() {
        return Err(DecompError::null("no string table types in the metadata"));
      }
      let types = proto::StringTableTypes::decode_length_delimited(&mut input).map_err(|e| DecompError::io(e.to_string()))?;
      Some(Arc::new(MetadataNameResolver::new(types, data2)))
    }
    None => None,
  };
  let r = resolver.as_deref();

  let decode_err = |e: prost::DecodeError| DecompError::io(e.to_string());
  match k {
    1 => {
      // Class file
      let pcl = proto::Class::decode(input).map_err(decode_err)?;
      kstruct::parse_properties(cl, &pcl.property, r, None)?;
      kstruct::parse_functions(cl, r, pcl.type_table.as_ref(), &pcl.function, false, None)?;
      kstruct::parse_constructors(cl, &pcl, r)?;
      kstruct::put_class_element(cl, KElement::Class(KClass { proto: pcl, resolver }));
    }
    2 => {
      // File facade
      let pcl = proto::Package::decode(input).map_err(decode_err)?;
      kstruct::parse_properties(cl, &pcl.property, r, None)?;
      kstruct::parse_functions(cl, r, pcl.type_table.as_ref(), &pcl.function, false, None)?;
      kstruct::put_class_element(cl, KElement::File(KFile { proto: pcl, resolver, multifile_name: None }));
    }
    3 => {
      // Synthetic class
      let func = proto::Function::decode(input).map_err(decode_err)?;
      kstruct::parse_functions(cl, r, func.type_table.as_ref(), std::slice::from_ref(&func), true, None)?;
      if kstruct::kelement_of_class(cl).is_none() {
        kstruct::put_class_element(cl, KElement::Function(KFunction::failed_lambda()));
      }
    }
    4 => {
      // Multi-file facade
      kstruct::put_class_element(cl, KElement::MultifileFacade(data1));
    }
    5 => {
      // Multi-file part
      let pcl = proto::Package::decode(input).map_err(decode_err)?;
      kstruct::parse_properties(cl, &pcl.property, r, None)?;
      kstruct::parse_functions(cl, r, pcl.type_table.as_ref(), &pcl.function, false, None)?;

      let multifile_name = match par_index(anno, "xs") {
        Some(xs) => string_value(par_value(anno, xs)?)?,
        None => {
          decompiler_context::log(
            &format!("No xs attribute (extra string; multifile part name) in class metadata for class {}", cl.qualified_name),
            Severity::Warn,
          );
          // cl.qualifiedName.split("__")[0]
          cl.qualified_name.split("__").next().unwrap_or("").to_string()
        }
      };

      kstruct::put_class_element(cl, KElement::File(KFile { proto: pcl, resolver, multifile_name: Some(multifile_name) }));
    }
    _ => {}
  }
  Ok(())
}
