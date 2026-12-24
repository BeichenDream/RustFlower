#![cfg(feature = "search-bench-flat")]

use std::fs::{self, File};
use std::io::Write;

use serde_json::Value;
use rustflower::search::{run_session, Result};
use rustflower::DecompError;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

#[test]
fn call_chains_can_start_from_any_caller_when_only_the_target_is_given() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let jar = folder.path().join("callers.jar");
  let mut archive = ZipWriter::new(File::create(&jar)?);
  archive.start_file("META-INF/versions/17/pkg/TestJavadoc.class", SimpleFileOptions::default())?;
  archive.write_all(include_bytes!("data/javadoc/TestJavadoc.class"))?;
  archive.start_file("pkg/TestJavadoc.class", SimpleFileOptions::default())?;
  archive.write_all(include_bytes!("data/javadoc/TestJavadoc.class"))?;
  archive.start_file("pkg/TestMarkdownJavadoc.class", SimpleFileOptions::default())?;
  archive.write_all(include_bytes!("data/javadoc/TestMarkdownJavadoc.class"))?;
  archive.finish()?;

  let requests = concat!(
    "{\"op\":\"find_call_chains\",\"to\":{\"symbol\":\"java/lang/Object.<init>()V\"}}\n",
    "{\"op\":\"find_call_chains\",\"from\":{\"symbol\":\"pkg/TestJavadoc.<init>()V\"},\"to\":{\"symbol\":\"java/lang/Object.<init>()V\"}}\n",
    "{\"op\":\"find_call_chains\",\"to\":{\"symbol\":\"java/lang/Object.<init>()V\"},\"max_paths\":1}\n",
    "{\"op\":\"find_call_chains\",\"to\":{\"symbol\":\"java/lang/Object.<init>()V\"},\"max_paths\":1000}\n",
    "{\"op\":\"list_classes\",\"prefix\":\"pkg.TestJavadoc\"}\n",
    "{\"op\":\"list_methods\",\"class_name\":\"pkg.TestJavadoc\",\"entry\":\"META-INF/versions/17/pkg/TestJavadoc.class\",\"filter\":\"<init>\"}\n",
  );
  let mut output = Vec::new();
  run_session(&[jar], requests.as_bytes(), &mut output)?;
  let replies: Vec<Value> = std::str::from_utf8(&output)?.lines().map(serde_json::from_str).collect::<serde_json::Result<_>>()?;
  let [reverse, between, limited, large_limit, classes, methods] = replies.as_slice() else {
    return Err(DecompError::illegal_state("expected six replies").into());
  };

  assert_eq!(reverse["status"], "call_chains");
  assert_eq!(reverse["hits"], 2);
  assert_eq!(reverse["results"][0][0]["caller"]["owner"], "pkg/TestJavadoc");
  assert_eq!(reverse["results"][0][0]["caller"]["entry"], "pkg/TestJavadoc.class");
  assert_eq!(reverse["results"][1][0]["caller"]["owner"], "pkg/TestMarkdownJavadoc");
  assert_eq!(reverse["results"][0][0]["callee"]["owner"], "java/lang/Object");
  assert_eq!(between["hits"], 1);
  assert_eq!(between["results"][0], reverse["results"][0]);
  assert_eq!(limited["hits"], 1);
  assert_eq!(limited["truncated"], true);
  assert_eq!(large_limit, reverse);
  assert_eq!(classes["hits"], 2);
  assert_eq!(classes["results"][0]["entry"], "META-INF/versions/17/pkg/TestJavadoc.class");
  assert_eq!(methods["hits"], 1);
  assert_eq!(methods["results"][0]["entry"], classes["results"][0]["entry"]);
  assert_eq!(methods["results"][0]["descriptor"], "()V");
  Ok(())
}

#[test]
fn dispatch_follows_inherited_declarations_and_keeps_each_chain_hop_separate() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let jar = folder.path().join("dispatch.jar");
  fs::write(&jar, include_bytes!("data/search/dispatch.jar"))?;
  let requests = concat!(
    "{\"op\":\"query\",\"query\":{\"kind\":\"subtypes\",\"owner\":\"dispatch/Contract\",\"direct\":false,\"include_interfaces\":true}}\n",
    "{\"op\":\"query\",\"query\":{\"kind\":\"dispatch_references\",\"symbol\":\"dispatch.Inherited.label()Ljava/lang/String;\"}}\n",
    "{\"op\":\"query\",\"query\":{\"kind\":\"dispatch_references\",\"symbol\":\"dispatch.Inherited.label()\"}}\n",
    "{\"op\":\"query\",\"query\":{\"kind\":\"dispatch_references\",\"symbol\":\"dispatch.Contract.label\"}}\n",
    "{\"op\":\"query\",\"query\":{\"kind\":\"dispatch_references\",\"symbol\":\"dispatch.EmptyContract.pending\"}}\n",
    "{\"op\":\"query\",\"query\":{\"kind\":\"dispatch_references\",\"symbol\":\"dispatch.InheritedDefault.label\"}}\n",
    "{\"op\":\"find_call_chains\",\"from\":{\"symbol\":\"dispatch.Calls.entry\"},\"to\":{\"symbol\":\"dispatch.Inherited.label\"},\"polymorphic\":true,\"max_depth\":2}\n",
    "{\"op\":\"query\",\"query\":{\"kind\":\"dispatch_references\",\"symbol\":\"dispatch.Inherited.label(I)Ljava/lang/String;\"}}\n",
  );
  let mut output = Vec::new();
  run_session(&[jar], requests.as_bytes(), &mut output)?;
  let replies: Vec<Value> = std::str::from_utf8(&output)?.lines().map(serde_json::from_str).collect::<serde_json::Result<_>>()?;
  let [subtypes, inherited, by_parameters, interface, empty, default, chains, wrong_descriptor] = replies.as_slice() else {
    return Err(DecompError::illegal_state("expected eight hierarchy replies").into());
  };
  let callers = |reply: &Value| -> Result<Vec<String>> {
    let hits = reply["results"].as_array().ok_or_else(|| DecompError::illegal_state(format!("missing result list: {reply}")))?;
    let mut methods: Vec<_> = hits.iter().filter_map(|hit| hit["name"].as_str().map(str::to_owned)).collect();
    methods.sort_unstable();
    Ok(methods)
  };
  assert_eq!(inherited, by_parameters);
  assert_eq!(subtypes["hits"], 4);
  assert_eq!(wrong_descriptor["hits"], 0);
  assert_eq!(callers(inherited)?, ["label", "viaBase", "viaContract", "viaInherited", "viaNarrow"]);
  let super_call = inherited["results"].as_array().and_then(|hits| hits.iter().find(|hit| hit["name"] == "label"))
    .ok_or_else(|| DecompError::illegal_state("missing exact super call"))?;
  assert_eq!(super_call["opcode"], 183);
  assert_eq!(super_call["target"]["owner"], "dispatch/Inherited");
  assert_eq!(callers(interface)?, ["viaBase", "viaContract", "viaInherited", "viaNarrow", "viaOverride"]);
  assert_eq!(callers(empty)?, ["viaEmpty"]);
  assert_eq!(callers(default)?, ["viaDefault", "viaInheritedDefault"]);
  assert_eq!(chains["hits"], 1);
  let paths = chains["results"].as_array().ok_or_else(|| DecompError::illegal_state("missing call chains"))?;
  let two_hops = paths.iter().find(|path| path.as_array().is_some_and(|hops| hops.len() == 2))
    .ok_or_else(|| DecompError::illegal_state("missing two-hop path"))?;
  assert_eq!(two_hops[0]["caller"]["name"], "entry");
  assert_eq!(two_hops[0]["callee"]["name"], "viaNarrow");
  assert_eq!(two_hops[0]["sites"][0]["target"]["owner"], "dispatch/Calls");
  assert_eq!(two_hops[1]["callee"]["owner"], "dispatch/Base");
  assert_eq!(two_hops[1]["callee"]["entry"], "dispatch/Base.class");
  assert_eq!(two_hops[1]["sites"][0]["target"]["owner"], "dispatch/Narrow");
  assert_eq!(two_hops[1]["sites"][0]["via_hierarchy"], true);
  Ok(())
}
