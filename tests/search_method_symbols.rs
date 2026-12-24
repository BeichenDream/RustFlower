#![cfg(feature = "search-bench-flat")]

use std::fs::{self, File};
use std::io::Write;

use serde_json::{json, Value};
use rustflower::search::{run_session, Query, Result};
use rustflower::DecompError;

#[test]
fn method_references_accept_the_full_signature_displayed_by_the_cli() -> Result<()> {
  for kind in ["method_references", "dispatch_references"] {
    for symbol in [
      "org/objectweb/asm/signature/SignatureWriter.visitTypeVariable(Ljava/lang/String;)V",
      "org.objectweb.asm.signature.SignatureWriter.visitTypeVariable:(Ljava/lang/String;)V",
    ] {
      let query: Query = serde_json::from_value(json!({ "kind": kind, "symbol": symbol }))?;
      let reference = query.reference().ok_or_else(|| DecompError::illegal_state("missing method reference pattern"))?;
      assert_eq!(reference.target.owner, "org/objectweb/asm/signature/SignatureWriter");
      assert_eq!(reference.target.name, "visitTypeVariable");
      assert!(reference.matches_descriptor("(Ljava/lang/String;)V"));
      assert!(!reference.matches_descriptor("(Ljava/lang/String;)I"));
    }
  }
  Ok(())
}

#[test]
fn method_queries_accept_shorthand_and_normalize_dotted_owners() -> Result<()> {
  let owner = "org.antlr.v4.runtime.ANTLRFileStream";
  let name = "load";
  let signature = "(Ljava/lang/String;Ljava/nio/charset/Charset;)V";
  let alternate = "(Ljava/lang/String;)V";
  let symbol = format!("{owner}.{name}");
  let exact_symbol = format!("{symbol}{signature}");
  for (input, matches_alternate, polymorphic) in [
    (json!({"symbol":symbol}), true, false),
    (json!({"symbol":exact_symbol}), false, false),
    (json!({"owner":owner,"name":name,"descriptor":signature}), false, false),
    (json!({"kind":"method_references","owner":owner,"name":name,"descriptor":signature}), false, false),
    (json!({"kind":"dispatch_references","owner":owner,"name":name,"descriptor":signature}), false, true),
    (json!({"kind":"dispatch_references","symbol":symbol}), true, true),
  ] {
    let query: Query = serde_json::from_value(input)?;
    let reference = query.reference().ok_or_else(|| DecompError::illegal_state("missing method reference pattern"))?;
    assert_eq!(reference.target.owner, "org/antlr/v4/runtime/ANTLRFileStream");
    assert_eq!(reference.target.name, name);
    assert!(reference.matches_descriptor(signature));
    assert_eq!(reference.matches_descriptor(alternate), matches_alternate);
    assert_eq!(query.needs_hierarchy(), polymorphic);
  }
  assert!(serde_json::from_value::<Query>(json!({"kind":"field_references","symbol":symbol})).is_err());
  assert!(serde_json::from_value::<Query>(json!({"symbol":symbol,"name":name})).is_err());
  Ok(())
}

#[test]
fn field_type_and_subtype_queries_accept_dotted_and_internal_names() -> Result<()> {
  let internal_name = "parity/pkg/Base$Nested";
  for owner in ["parity.pkg.Base$Nested", internal_name] {
    let field: Query = serde_json::from_value(json!({
      "kind": "field_references", "owner": owner, "name": "value", "descriptor": "Ljava/lang/String;"
    }))?;
    let target = field.reference().ok_or_else(|| DecompError::illegal_state("missing field reference pattern"))?.target;
    assert_eq!(target.owner, internal_name);
    assert_eq!(target.name, "value");
    assert_eq!(target.descriptor, "Ljava/lang/String;");

    let class: Query = serde_json::from_value(json!({"kind": "type_references", "owner": owner}))?;
    assert_eq!(class.reference().ok_or_else(|| DecompError::illegal_state("missing type reference pattern"))?.target.owner, internal_name);

    let subtypes: Query = serde_json::from_value(json!({"kind": "subtypes", "owner": owner, "direct": true, "include_interfaces": true}))?;
    assert!(matches!(subtypes, Query::Subtypes { owner, direct: true, include_interfaces: true } if owner == internal_name));
  }
  Ok(())
}

#[test]
fn method_source_renders_matching_overloads_from_one_definition() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let jar = temp.path().join("overloads.jar");
  let mut zip = zip::ZipWriter::new(File::create(&jar)?);
  zip.start_file("overloads/OverloadedMethod.class", zip::write::SimpleFileOptions::default())?;
  zip.write_all(include_bytes!("data/search/OverloadedMethod.class"))?;
  zip.finish()?;
  let duplicate = temp.path().join("duplicate.jar");
  fs::copy(&jar, &duplicate)?;

  let owner = "overloads.OverloadedMethod";
  let symbol = format!("{owner}.score");
  let short = "(Ljava/lang/String;Ljava/lang/String;)I";
  let long = "(Ljava/lang/String;Ljava/lang/String;J)I";
  let commands = [
    json!({"op":"method_source","method":{"symbol":symbol}}),
    json!({"op":"method_source","method":{"symbol":format!("{symbol}(java.lang.String, java.lang.String)")}}),
    json!({"op":"method_source","method":{"owner":owner,"name":"score","descriptor":long}}),
    json!({"op":"method_bytecode","method":{"symbol":symbol}}),
    json!({"op":"add","path":duplicate}),
    json!({"op":"method_source","method":{"symbol":symbol}}),
    json!({"op":"method_source","method":{"symbol":symbol},"jar":1}),
  ];
  let mut input = Vec::new();
  for command in commands {
    serde_json::to_writer(&mut input, &command)?;
    writeln!(input)?;
  }
  let mut output = Vec::new();
  run_session(&[jar], input.as_slice(), &mut output)?;
  let output = std::str::from_utf8(&output)?;
  let replies = output.lines().map(serde_json::from_str::<Value>).collect::<std::result::Result<Vec<_>, _>>()?;
  let [all, parameters, exact, bytecode, added, ambiguous, selected] = replies.as_slice() else {
    return Err(DecompError::illegal_state(format!("unexpected responses: {output}")).into());
  };
  for (reply, jar) in [(all, 0), (selected, 1)] {
    assert_eq!(reply["status"], "method_source", "{reply}");
    assert_eq!(reply["jar"], jar);
    assert_eq!(reply["descriptors"], json!([short, long]));
    assert!(reply.get("descriptor").is_none());
    let source = reply["source"].as_str().ok_or_else(|| DecompError::illegal_state("missing source"))?;
    assert_eq!(source.matches("int score(").count(), 2, "{source}");
    assert!(!source.contains("scoreOther"), "{source}");
  }
  for (reply, descriptor) in [(parameters, short), (exact, long)] {
    assert_eq!(reply["descriptor"], descriptor, "{reply}");
    assert!(reply.get("descriptors").is_none());
    let source = reply["source"].as_str().ok_or_else(|| DecompError::illegal_state("missing source"))?;
    assert_eq!(source.matches("int score(").count(), 1, "{source}");
  }
  assert_eq!(bytecode["status"], "error");
  assert_eq!(added["jar"], 1);
  assert_eq!(ambiguous["status"], "error");
  Ok(())
}
