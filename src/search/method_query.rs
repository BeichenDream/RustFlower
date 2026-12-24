use serde::Deserialize;

use crate::structs::gen::descriptor::MethodDescriptor;
use crate::DecompError;

use super::model::{normalize_owner, DescriptorMatch, ReferencePattern, Result, Target, METHOD};

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema), schemars(with = "MethodInput"))]
#[serde(try_from = "MethodInput")]
pub struct MethodSearch {
  pub owner: String,
  pub name: String,
  descriptor: String,
  descriptor_match: DescriptorMatch,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(untagged)]
enum MethodInput {
  Jvm(JvmMethod),
  Java(JavaMethod),
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct JvmMethod {
  /// Exact class in dotted or slash-separated JVM form. Use `$` between nested classes.
  owner: String,
  /// Exact JVM method name, such as `run`, `<init>` for a constructor, or `<clinit>` for a class initializer.
  name: String,
  /// Full JVM method descriptor with parameter and return types. Examples `()I` and `(Ljava/lang/String;)V`.
  descriptor: String,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct JavaMethod {
  /// A method name like `com.example.App.run` matches overloads. `com.example.App.run(java.lang.String)`
  /// matches the parameter types, and `com/example/App.run(Ljava/lang/String;)V` selects the full JVM descriptor.
  symbol: String,
}

impl TryFrom<MethodInput> for MethodSearch {
  type Error = Box<dyn std::error::Error>;

  fn try_from(input: MethodInput) -> Result<Self> {
    match input {
      MethodInput::Jvm(JvmMethod { owner, name, descriptor }) => Self::from_jvm(owner, name, descriptor),
      MethodInput::Java(input) => Self::parse(&input.symbol),
    }
  }
}

impl MethodSearch {
  pub(super) fn from_jvm(owner: String, name: String, descriptor: String) -> Result<Self> {
    if owner.is_empty() || name.is_empty() || descriptor.is_empty() {
      return Err(DecompError::illegal_argument("method queries require an owner, name and descriptor").into());
    }
    Ok(Self {
      owner: normalize_owner(owner),
      name,
      descriptor,
      descriptor_match: DescriptorMatch::Exact,
    })
  }

  pub fn exact(owner: &str, name: &str, descriptor: &str) -> Self {
    Self {
      owner: owner.to_owned(),
      name: name.to_owned(),
      descriptor: descriptor.to_owned(),
      descriptor_match: DescriptorMatch::Exact,
    }
  }

  pub fn reference(&self) -> ReferencePattern<'_> {
    ReferencePattern {
      target: Target {
        kind: METHOD,
        owner: &self.owner,
        name: &self.name,
        descriptor: &self.descriptor,
      },
      descriptor_match: self.descriptor_match,
    }
  }

  pub(super) fn parse(symbol: &str) -> Result<Self> {
    let invalid = || DecompError::illegal_argument(format!("invalid Java method symbol: {symbol:?}"));
    let symbol = symbol.trim();
    let (qualified, params) = match symbol.split_once('(') {
      Some((qualified, args)) => {
        if let Some(params) = args.strip_suffix(')') {
          (qualified.trim_end(), Some(params))
        } else if args.contains(')') {
          let descriptor = symbol.get(qualified.len()..).ok_or_else(invalid)?;
          let qualified = qualified.trim_end();
          let qualified = qualified.strip_suffix(':').unwrap_or(qualified).trim_end();
          return Self::parse_jvm_symbol(qualified, descriptor);
        } else {
          return Err(invalid().into());
        }
      }
      None => (symbol, None),
    };
    let (owner, name) = qualified.rsplit_once('.').ok_or_else(invalid)?;
    if !valid_name(name) || !valid_class_name(owner) {
      return Err(invalid().into());
    }

    let mut descriptor = String::new();
    let descriptor_match = if let Some(params) = params {
      descriptor.push('(');
      if !params.trim().is_empty() {
        for param in params.split(',') {
          if !append_parameter(param.trim(), &mut descriptor) {
            return Err(invalid().into());
          }
        }
      }
      descriptor.push(')');
      DescriptorMatch::Parameters
    } else {
      DescriptorMatch::Any
    };
    Ok(Self {
      owner: owner.replace('.', "/"),
      name: name.to_owned(),
      descriptor,
      descriptor_match,
    })
  }

  fn parse_jvm_symbol(qualified: &str, descriptor: &str) -> Result<Self> {
    let (owner, name) = qualified
      .rsplit_once('.')
      .filter(|(owner, name)| valid_class_name(owner) && (valid_name(name) || matches!(*name, "<init>" | "<clinit>")))
      .ok_or_else(|| DecompError::illegal_argument(format!("invalid JVM method symbol: {qualified}{descriptor}")))?;
    MethodDescriptor::parse(descriptor)?;
    Ok(Self::exact(&owner.replace('.', "/"), name, descriptor))
  }
}

fn valid_class_name(name: &str) -> bool {
  name.split(['.', '/']).all(valid_name)
}

fn valid_name(name: &str) -> bool {
  !name.is_empty() && !name.chars().any(|ch| ch.is_whitespace() || ch.is_control() || ".;/[]():,<>\"\\*".contains(ch))
}

fn append_parameter(mut value: &str, descriptor: &mut String) -> bool {
  while let Some(element) = value.strip_suffix("[]") {
    descriptor.push('[');
    value = element.trim_end();
  }
  let primitive = match value {
    "boolean" => 'Z',
    "byte" => 'B',
    "char" => 'C',
    "double" => 'D',
    "float" => 'F',
    "int" => 'I',
    "long" => 'J',
    "short" => 'S',
    "void" => return false,
    reference if valid_class_name(reference) => {
      descriptor.push('L');
      descriptor.extend(reference.chars().map(|ch| if ch == '.' { '/' } else { ch }));
      descriptor.push(';');
      return true;
    }
    _ => return false,
  };
  descriptor.push(primitive);
  true
}
