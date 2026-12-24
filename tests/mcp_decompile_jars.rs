#![cfg(feature = "search-mcp")]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use rustflower::fernflower::decompiler::public_libraries::sha1_hex;
use rustflower::search::Result;
use rustflower::DecompError;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn create_jar(path: &Path, name: &str, class: &[u8]) -> Result<()> {
  let mut jar = ZipWriter::new(File::create(path)?);
  jar.start_file(name, SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored))?;
  jar.write_all(class)?;
  jar.start_file("resources/value.txt", SimpleFileOptions::default())?;
  jar.write_all(b"resource")?;
  jar.finish()?;
  Ok(())
}

fn send(input: &mut impl Write, request: Value) -> Result<()> {
  serde_json::to_writer(&mut *input, &request)?;
  writeln!(input)?;
  input.flush()?;
  Ok(())
}

fn call(input: &mut impl Write, output: &mut impl BufRead, id: u32, method: &str, params: Value) -> Result<Value> {
  send(input, json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
  let mut line = String::new();
  while output.read_line(&mut line)? != 0 {
    let mut message: Value = serde_json::from_str(&line)?;
    if message["id"] == id {
      if let Some(result) = message.get_mut("result") {
        return Ok(result.take());
      }
      return Err(DecompError::illegal_state(format!("invalid MCP response: {message}")).into());
    }
    line.clear();
  }
  Err(DecompError::illegal_state("MCP server closed before replying").into())
}

fn connect(profile: &Path, workspace: Option<&str>) -> Result<(Child, ChildStdin, BufReader<ChildStdout>)> {
  let mut command = Command::new(env!("CARGO_BIN_EXE_rustflower"));
  command.env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, profile).arg("--mcp");
  if let Some(workspace) = workspace {
    command.arg("--workspace").arg(workspace);
  }
  let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
  let mut stdin = child.stdin.take().ok_or_else(|| DecompError::illegal_state("MCP stdin unavailable"))?;
  let mut stdout = BufReader::new(child.stdout.take().ok_or_else(|| DecompError::illegal_state("MCP stdout unavailable"))?);
  let initialized = call(
    &mut stdin,
    &mut stdout,
    1,
    "initialize",
    json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"rustflower-test","version":"1"}}),
  )?;
  let instructions = initialized["instructions"].as_str().ok_or_else(|| DecompError::io("missing MCP initialization instructions"))?;
  assert_eq!(initialized["serverInfo"]["name"], "rustflower");
  assert_eq!(initialized["serverInfo"]["title"], "RustFlower");
  assert_eq!(instructions.contains("First call create_workspace"), workspace.is_none());
  assert!(instructions.contains("structuredContent.source"));
  send(&mut stdin, json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}))?;
  Ok((child, stdin, stdout))
}

#[test]
fn match_url_mcp_matches_web_xml_and_nested_controller_annotations() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let war = folder.path().join("library.war");
  let mut zip = ZipWriter::new(File::create(&war)?);
  zip.start_file("WEB-INF/web.xml", SimpleFileOptions::default())?;
  zip.write_all(include_bytes!("data/search/routes-web.xml"))?;
  zip.start_file("WEB-INF/lib/books.jar", SimpleFileOptions::default())?;
  zip.write_all(include_bytes!("data/search/book-routes.jar"))?;
  zip.finish()?;
  let (mut child, mut stdin, mut stdout) = connect(folder.path(), Some("urls"))?;
  let tools = call(&mut stdin, &mut stdout, 2, "tools/list", json!({}))?;
  let tool = tools["tools"].as_array().and_then(|items| items.iter().find(|item| item["name"] == "match_url"))
    .ok_or_else(|| DecompError::illegal_state("missing match_url"))?;
  assert_eq!(tool["inputSchema"]["required"], json!(["url"]));
  let loaded = call(&mut stdin, &mut stdout, 3, "tools/call", json!({"name":"add_jar","arguments":{"path":war}}))?;
  assert_eq!(loaded["structuredContent"]["jar"], 0, "{loaded}");
  let matched = call(&mut stdin, &mut stdout, 4, "tools/call", json!({
    "name":"match_url","arguments":{"url":"https://example.org/api/v1/books/42?lang=en","method":"GET","jar":0}
  }))?;
  let app = &matched["structuredContent"]["results"][0];
  assert_eq!(app["filters"][0]["registration"], "zeta", "{matched}");
  assert_eq!(app["filters"][2]["order"], 3);
  assert_eq!(app["servlets"][0]["registration"], "mvc");
  assert_eq!(app["controllers"][0]["entry"], "WEB-INF/lib/books.jar!/books/BookRoutes.class");
  let bad = call(&mut stdin, &mut stdout, 5, "tools/call", json!({
    "name":"match_url","arguments":{"url":"/shopper/books","context_path":"/shop"}
  }))?;
  assert_eq!(bad["isError"], true);
  drop(stdin);
  assert!(child.wait()?.success());
  Ok(())
}

#[test]
fn security_chain_mcp_selects_one_bean_and_links_explicit_filters() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let jar = tmp.path().join("catalog.jar");
  fs::write(&jar, include_bytes!("data/search/book-security.jar"))?;
  let (mut child, mut stdin, mut stdout) = connect(tmp.path(), Some("security"))?;
  let mut id = 2;
  let mut run = |name, arguments| {
    let result = call(&mut stdin, &mut stdout, id, "tools/call", json!({"name":name,"arguments":arguments}));
    id += 1;
    result
  };
  let added = run("add_jar", json!({"path":jar}))?;
  assert_ne!(added["isError"], true, "{added}");
  let routes = run("list_routes", json!({"kind":"security_filter","framework":"spring-security","path":"authors"}))?;
  assert_eq!(routes["structuredContent"]["hits"], 4);
  let reply = run("match_url", json!({"url":"/books/new","method":"GET"}))?;
  let chain = &reply["structuredContent"]["results"][0]["security_chain"];
  assert_eq!(chain["registration"], "bookChain", "{reply}");
  assert_eq!(chain["filter_order_known"], true);
  assert_eq!(chain["filters"][0]["order"], 1);
  assert_eq!(chain["filters"][0]["entry"], "catalog/Earlier.class");
  assert_eq!(chain["filters"][0]["anchor"], "catalog/Early");
  let tied = run("match_url", json!({"url":"/labels/new","method":"POST"}))?;
  let changes = &tied["structuredContent"]["results"][0]["security_chain"];
  assert_eq!(changes["filter_order_known"], false);
  assert!(changes["filters"][0]["order"].is_null());
  drop(stdin);
  assert!(child.wait()?.success());
  Ok(())
}

#[test]
fn mvc_xml_interceptors_over_mcp_preserve_import_order_and_exclusions() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let war = folder.path().join("books.war");
  let mut zip = ZipWriter::new(File::create(&war)?);
  for (name, bytes) in [
    ("WEB-INF/classes/catalog-web.xml", include_bytes!("data/search/catalog-web.xml").as_slice()),
    ("WEB-INF/classes/mvc-shared.xml", include_bytes!("data/search/mvc-shared.xml").as_slice()),
    ("WEB-INF/lib/mvc.jar", include_bytes!("data/search/book-mvc.jar").as_slice()),
  ] {
    zip.start_file(name, SimpleFileOptions::default())?;
    zip.write_all(bytes)?;
  }
  zip.finish()?;
  let (mut child, mut stdin, mut stdout) = connect(folder.path(), Some("xml"))?;
  let mut id = 2;
  let mut run = |name, arguments| {
    let result = call(&mut stdin, &mut stdout, id, "tools/call", json!({"name":name,"arguments":arguments}));
    id += 1;
    result
  };
  let added = run("add_jar", json!({"path":war}))?;
  assert_ne!(added["isError"], true, "{added}");
  let routes = run("list_routes", json!({"kind":"interceptor","scope":{"app_only":true}}))?;
  assert_eq!(routes["structuredContent"]["hits"], 6, "{routes}");
  let reply = run("match_url", json!({"url":"/shelf/skip"}))?;
  let steps = &reply["structuredContent"]["results"][0]["interceptors"];
  assert_eq!(steps[1]["order"], 2, "{reply}");
  assert_eq!(steps[1]["registration_order"], 4);
  assert_eq!(steps[1]["source"], "WEB-INF/classes/mvc-shared.xml");
  assert_eq!(steps[1]["xml_root"], "WEB-INF/classes/catalog-web.xml");
  assert_eq!(steps[1]["entry"], "WEB-INF/lib/mvc.jar!/mvc/First.class");
  assert_eq!(steps[3]["spring_order"], -30000);
  drop(stdin);
  assert!(child.wait()?.success());
  Ok(())
}

#[test]
fn mvc_interceptors_are_listed_and_matched_in_mcp_structured_content() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let jar = tmp.path().join("mvc.jar");
  fs::write(&jar, include_bytes!("data/search/book-mvc.jar"))?;
  let (mut child, mut stdin, mut stdout) = connect(tmp.path(), Some("mvc"))?;
  let mut id = 2;
  let mut run = |name, arguments| {
    let response = call(&mut stdin, &mut stdout, id, "tools/call", json!({"name":name, "arguments":arguments}));
    id += 1;
    response
  };
  let added = run("add_jar", json!({"path":jar}))?;
  assert_ne!(added["isError"], true, "{added}");
  let listed = run("list_routes", json!({"kind":"interceptor","path":"shelf","class_name":"mvc.Books"}))?;
  assert_eq!(listed["structuredContent"]["hits"], 1, "{listed}");
  assert_eq!(listed["structuredContent"]["results"][0]["exclude_patterns"][0], "/books/index");
  let matched = run("match_url", json!({"url":"/books/index","method":"GET"}))?;
  let app = &matched["structuredContent"]["results"][0];
  assert_eq!(app["interceptor_order_known"], true, "{matched}");
  assert_eq!(app["interceptors"][1]["entry"], "mvc/Locale.class");
  assert_eq!(app["interceptors"][1]["order"], 2);
  assert_eq!(app["interceptors"][3]["owner"], "mvc/Alpha");
  assert_eq!(app["conditional_interceptors"][0]["owner"], "mvc/Preview");
  drop(stdin);
  assert!(child.wait()?.success());
  Ok(())
}

#[test]
fn routes_refresh_web_xml_without_a_classes_directory_over_mcp() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let app = folder.path().join("sample");
  let web = app.join("WEB-INF");
  fs::create_dir_all(&web)?;
  let mapping = |path: &str| format!("<web-app><servlet-mapping><servlet-name>books</servlet-name><url-pattern>{path}</url-pattern></servlet-mapping></web-app>");
  let (mut child, mut stdin, mut stdout) = connect(folder.path(), Some("routes"))?;
  let tools = call(&mut stdin, &mut stdout, 2, "tools/list", json!({}))?;
  let tool = tools["tools"].as_array().and_then(|items| items.iter().find(|item| item["name"] == "list_routes"))
    .ok_or_else(|| DecompError::illegal_state("missing list_routes"))?;
  assert!(tool["description"].as_str().is_some_and(|s| s.contains("web.xml")));
  assert!(tool["inputSchema"]["properties"].get("kind").is_some());
  let mut id = 3;
  let mut run = |name, arguments| {
    let result = call(&mut stdin, &mut stdout, id, "tools/call", json!({"name":name,"arguments":arguments}));
    id += 1;
    result
  };
  for pattern in ["/books", "/catalog/*"] {
    fs::write(web.join("web.xml"), mapping(pattern))?;
    let added = run("add_jar", json!({"path":app}))?;
    assert_ne!(added["isError"], true, "{added}");
    let result = run("list_routes", json!({"kind":"servlet","scope":{"jar":0}}))?;
    let routes = &result["structuredContent"];
    assert_eq!(routes["hits"], 1, "{result}");
    assert_eq!(routes["results"][0]["path"], pattern);
    assert_eq!(routes["results"][0]["source"], "WEB-INF/web.xml");
  }
  drop(stdin);
  assert!(child.wait()?.success());
  Ok(())
}

#[test]
fn named_workspaces_can_be_created_listed_and_switched_over_mcp() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let jar = folder.path().join("input.jar");
  create_jar(&jar, "pkg/TestJavadoc.class", include_bytes!("data/javadoc/TestJavadoc.class"))?;
  let (mut child, mut stdin, mut stdout) = connect(folder.path(), None)?;
  let mut id = 2;
  let mut tool = |name, arguments| {
    let result = call(&mut stdin, &mut stdout, id, "tools/call", json!({"name":name,"arguments":arguments}));
    id += 1;
    result
  };
  let empty = tool("list_workspaces", json!({}))?;
  assert_eq!(empty["structuredContent"]["total"], 0);
  assert!(empty["structuredContent"]["current"].is_null());
  assert!(tool("current_workspaces", json!({}))?["structuredContent"]["current"].is_null());
  let missing = tool("list_jars", json!({}))?;
  assert_eq!(missing["isError"], true);
  assert!(missing["content"][0]["text"].as_str().is_some_and(|text| text.contains("First call create_workspace")));
  assert_eq!(tool("create_workspace", json!({}))?["isError"], true);

  let selected = tool("create_workspace", json!({"name":"app"}))?;
  assert_eq!(selected["structuredContent"]["loaded"], 0);
  assert_eq!(tool("add_jar", json!({"path":jar}))?["structuredContent"]["jar"], 0);
  let current = tool("current_workspaces", json!({}))?;
  assert_eq!(current["structuredContent"]["current"], "app");
  assert_eq!(current["structuredContent"]["loaded"], 1);
  assert_eq!(current["structuredContent"]["unavailable"], 0);
  let duplicate = tool("create_workspace", json!({"name":"app"}))?;
  assert!(duplicate["content"][0]["text"].as_str().is_some_and(|text| text.contains("already exists")));
  assert_eq!(tool("list_jars", json!({}))?["structuredContent"]["jars"].as_array().map(Vec::len), Some(1));
  for index in 1..=5 {
    let name = format!("empty {index}");
    let switched = tool("create_workspace", json!({"name":name}))?;
    assert_eq!(switched["structuredContent"]["name"], name);
    assert_eq!(switched["structuredContent"]["loaded"], 0);
  }
  assert_eq!(tool("create_workspace", json!({"name":"app"}))?["isError"], true);
  assert_eq!(tool("current_workspaces", json!({}))?["structuredContent"]["current"], "empty 5");
  let recent = tool("list_workspaces", json!({}))?;
  assert_eq!(recent["structuredContent"]["current"], "empty 5");
  assert_eq!(recent["structuredContent"]["total"], 6);
  assert_eq!(recent["structuredContent"]["workspaces"].as_array().map(Vec::len), Some(5));
  let more = tool("list_workspaces", json!({"limit":10}))?;
  assert_eq!(more["structuredContent"]["workspaces"].as_array().map(Vec::len), Some(6));

  let restored = tool("switch_workspace", json!({"name":"app"}))?;
  assert_eq!(restored["structuredContent"]["loaded"], 1);
  assert_eq!(tool("current_workspaces", json!({}))?["structuredContent"]["current"], "app");
  let found = tool("list_classes", json!({"name":"TestJavadoc","jar":0}))?;
  assert_eq!(found["structuredContent"]["hits"], 1);
  drop(stdin);
  assert!(child.wait()?.success());

  create_jar(&jar, "pkg/TestMarkdownJavadoc.class", include_bytes!("data/javadoc/TestMarkdownJavadoc.class"))?;
  let (mut child, mut stdin, mut stdout) = connect(folder.path(), Some("app"))?;
  let found = call(&mut stdin, &mut stdout, 2, "tools/call", json!({"name":"list_classes","arguments":{"name":"Markdown","jar":0}}))?;
  assert_eq!(found["structuredContent"]["hits"], 1);
  drop(stdin);
  assert!(child.wait()?.success());
  Ok(())
}

#[test]
fn jar_decompilation_scans_subdirectories_and_preserves_output_layout() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let input = folder.path().join("inputs");
  let nested = input.join("nested");
  let output = input.join("sources");
  fs::create_dir_all(&nested)?;
  fs::create_dir_all(&output)?;
  let jar = input.join("same.jar");
  create_jar(&jar, "pkg/TestJavadoc.class", include_bytes!("data/javadoc/TestJavadoc.class"))?;
  create_jar(&nested.join("same.jar"), "pkg/TestMarkdownJavadoc.class", include_bytes!("data/javadoc/TestMarkdownJavadoc.class"))?;
  fs::write(input.join("broken.jar"), b"invalid archive")?;
  fs::write(output.join("ignored.jar"), b"previous output")?;

  let (mut child, mut stdin, mut stdout) = connect(folder.path(), None)?;
  let batch = call(&mut stdin, &mut stdout, 2, "tools/call", json!({"name":"decompile_jars","arguments":{"input":input,"output_dir":output}}))?;
  let file = output.join("same.jar/pkg/TestJavadoc.java");
  let root_source = fs::read(&file)?;
  let single = call(&mut stdin, &mut stdout, 3, "tools/call", json!({"name":"decompile_jars","arguments":{"input":jar,"output_dir":output}}))?;
  let filtered_output = folder.path().join("filtered");
  let cache = folder.path().join("libraries.tsv");
  let sha1 = sha1_hex(&mut File::open(&jar)?, None)?;
  fs::write(&cache, format!("{sha1}\tmaven-central\tfound\tfixture:public:1\n"))?;
  let skipped = call(
    &mut stdin,
    &mut stdout,
    4,
    "tools/call",
    json!({"name":"decompile_jars","arguments":{
      "input":jar, "output_dir":filtered_output, "skip_public_libraries":true, "library_cache":cache
    }}),
  )?;
  assert!(!filtered_output.join("same.jar").exists());
  let unknown = call(
    &mut stdin,
    &mut stdout,
    5,
    "tools/call",
    json!({"name":"decompile_jars","arguments":{
      "input":nested.join("same.jar"), "output_dir":filtered_output, "skip_public_libraries":true, "library_cache":cache
    }}),
  )?;
  drop(stdin);
  assert!(child.wait()?.success());

  let batch = &batch["structuredContent"];
  assert_eq!(batch["succeeded"], 2);
  assert_eq!(batch["failed"], 1);
  assert_eq!(batch["partial"], 0);
  assert_eq!(batch["skipped"], 0);
  assert_eq!(batch["scan_errors"], json!([]));
  assert!(output.join("nested/same.jar/pkg/TestMarkdownJavadoc.java").is_file());
  assert_eq!(fs::read(output.join("same.jar/resources/value.txt"))?, b"resource");
  assert_eq!(single["structuredContent"]["failed"], 1);
  assert_eq!(fs::read(file)?, root_source);
  let skipped = &skipped["structuredContent"];
  assert_eq!(skipped["skipped"], 1);
  assert_eq!(skipped["results"][0]["status"], "skipped");
  assert_eq!(skipped["results"][0]["jar"], json!(dunce::canonicalize(&jar)?));
  let skipped_output = filtered_output.canonicalize()?.join("same.jar");
  assert_eq!(skipped["results"][0]["output_dir"], json!(dunce::simplified(&skipped_output)));
  assert_eq!(skipped["results"][0]["repository"], "maven-central");
  assert_eq!(skipped["results"][0]["gav"], "fixture:public:1");
  assert_eq!(unknown["structuredContent"]["succeeded"], 1);
  assert!(filtered_output.join("same.jar/pkg/TestMarkdownJavadoc.java").is_file());
  Ok(())
}

#[test]
fn readding_a_replaced_jar_keeps_its_id_and_rebuilds_hierarchy() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let jar = folder.path().join("input.jar");
  let entry = "pkg/TestJavadoc.class";
  let class = include_bytes!("data/javadoc/TestJavadoc.class");
  create_jar(&jar, entry, class)?;

  let (mut child, mut stdin, mut stdout) = connect(folder.path(), Some("readd"))?;
  let mut id = 2;
  let mut tool = |name, arguments| {
    let result = call(&mut stdin, &mut stdout, id, "tools/call", json!({"name":name,"arguments":arguments}));
    id += 1;
    result
  };
  let original_hash = format!("{:x}", Sha256::digest(fs::read(&jar)?));
  let first = tool("add_jar", json!({"path":jar}))?;
  assert_eq!(first["structuredContent"]["jar"], 0);
  assert_eq!(first["structuredContent"]["sha256"], original_hash);
  let duplicate = tool("add_jar", json!({"path":jar}))?;
  assert_eq!(duplicate["structuredContent"]["changed"], false);
  assert_eq!(duplicate["structuredContent"]["sha256"], original_hash);
  let before = tool("class_info", json!({"class":"pkg.TestJavadoc","jar":0}))?;
  let definition = &before["structuredContent"]["results"][0];
  assert_eq!(definition["modifiers"], json!(["public"]));
  assert!(definition.get("access_flags").is_none());
  assert_eq!(definition["fields"][0], json!({"name":"field","descriptor":"I","modifiers":["public"]}));
  assert_eq!(definition["methods"][1],
    json!({"name":"method","descriptor":"()V","modifiers":["public"]}));
  let classes = tool("list_classes", json!({"name":"TestJavadoc"}))?;
  let listed_class = &classes["structuredContent"]["results"][0];
  assert_eq!(listed_class["modifiers"], json!(["public"]));
  assert!(listed_class.get("access_flags").is_none());
  let methods = tool("list_methods", json!({"class_name":"pkg.TestJavadoc","filter":"method"}))?;
  let method = &methods["structuredContent"]["results"][0];
  assert_eq!(method["modifiers"], json!(["public"]));
  assert!(method.get("access_flags").is_none());
  let initial_source = tool("get_class", json!({"entry":entry,"jar":0}))?;

  let same = folder.path().join("same.jar");
  fs::copy(&jar, &same)?;
  fs::rename(&jar, folder.path().join("old.jar"))?;
  fs::rename(&same, &jar)?;
  let reused = tool("add_jar", json!({"path":jar}))?;
  assert_eq!(reused["structuredContent"]["jar"], 0);
  assert_eq!(reused["structuredContent"]["changed"], false);
  assert_eq!(reused["structuredContent"]["sha256"], original_hash);
  assert_eq!(tool("get_class", json!({"entry":entry,"jar":0}))?, initial_source);

  let replacement = folder.path().join("replacement.jar");
  let old_metadata = fs::metadata(&jar)?;
  let mut modified = class.to_vec();
  let offset = class.windows(5).position(|bytes| bytes == b"field")
    .ok_or_else(|| DecompError::illegal_state("fixture has no field name"))?;
  modified[offset..offset + 5].copy_from_slice(b"other");
  create_jar(&replacement, entry, &modified)?;
  let file = fs::OpenOptions::new().write(true).open(&replacement)?;
  assert_eq!(file.metadata()?.len(), old_metadata.len());
  file.set_modified(old_metadata.modified()?)?;
  drop(file);

  fs::rename(&jar, folder.path().join("old-copy.jar"))?;
  fs::write(&jar, b"broken replacement")?;
  assert_eq!(tool("add_jar", json!({"path":jar}))?["isError"], true);
  let retained = tool("list_jars", json!({}))?;
  assert_eq!(retained["structuredContent"]["jars"][0]["jar"], 0);
  assert_eq!(retained["structuredContent"]["jars"][0]["sha256"], original_hash);
  fs::rename(replacement, &jar)?;
  assert_eq!(fs::metadata(&jar)?.modified()?, old_metadata.modified()?);
  let added = tool("add_jar", json!({"path":jar}))?;
  assert_eq!(added["structuredContent"]["jar"], 0);
  assert_eq!(added["structuredContent"]["changed"], true);
  let replacement_hash = format!("{:x}", Sha256::digest(fs::read(&jar)?));
  assert_ne!(replacement_hash, original_hash);
  assert_eq!(added["structuredContent"]["sha256"], replacement_hash);
  assert_eq!(tool("list_jars", json!({}))?["structuredContent"]["jars"][0]["sha256"], replacement_hash);
  let after = tool("class_info", json!({"class":"pkg.TestJavadoc","jar":0}))?;
  assert_eq!(after["structuredContent"]["results"][0]["fields"][0]["name"], "other");
  assert_eq!(tool("add_jar", json!({"path":jar}))?["structuredContent"]["changed"], false);
  fs::write(&jar, fs::read(folder.path().join("old.jar"))?)?;
  fs::OpenOptions::new().write(true).open(&jar)?.set_modified(old_metadata.modified()?)?;
  let overwritten = tool("add_jar", json!({"path":jar}))?;
  assert_eq!(overwritten["structuredContent"]["jar"], 0);
  assert_eq!(overwritten["structuredContent"]["changed"], true);
  assert_eq!(overwritten["structuredContent"]["sha256"], original_hash);
  drop(stdin);
  assert!(child.wait()?.success());
  Ok(())
}

#[test]
fn failed_source_rendering_returns_bytecode_comments() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let entry = "pkg/TestJavadoc.class";
  let fixture = include_bytes!("data/javadoc/TestJavadoc.class");
  let class_jar = folder.path().join("bad-field.jar");
  let mut class = fixture.to_vec();
  let descriptor = class.windows(4).position(|bytes| bytes == b"\x01\x00\x01I")
    .ok_or_else(|| DecompError::illegal_state("fixture has no field descriptor"))?;
  class[descriptor + 3] = b'?';
  create_jar(&class_jar, entry, &class)?;

  let method_jar = folder.path().join("bad-stack.jar");
  let mut class = fixture.to_vec();
  let code = class.windows(7).position(|bytes| bytes == b"\x00\x00\x00\x01\xb1\x00\x00")
    .ok_or_else(|| DecompError::illegal_state("fixture has no method code"))?;
  // The opcode decodes, but the method has no value on the stack to throw.
  class[code + 4] = 0xbf;
  create_jar(&method_jar, entry, &class)?;

  let (mut child, mut stdin, mut stdout) = connect(folder.path(), Some("fallback"))?;
  let tools = call(&mut stdin, &mut stdout, 2, "tools/list", json!({}))?;
  let tools = tools["tools"].as_array().ok_or_else(|| DecompError::illegal_state("missing MCP tools"))?;
  for name in ["get_class", "decompile_class", "method_source"] {
    let description = tools.iter().find(|item| item["name"] == name).and_then(|item| item["description"].as_str());
    assert!(description.is_some_and(|text| text.contains("structuredContent.source")), "{name}");
  }
  let mut id = 3;
  let mut tool = |name, arguments| {
    let result = call(&mut stdin, &mut stdout, id, "tools/call", json!({"name":name,"arguments":arguments}));
    id += 1;
    result
  };

  assert_eq!(tool("add_jar", json!({"path":class_jar}))?["structuredContent"]["jar"], 0);
  for reply in [
    tool("get_class", json!({"entry":entry,"jar":0}))?,
    tool("decompile_class", json!({"input":class_jar,"class":entry}))?,
  ] {
    let source = reply["structuredContent"]["source"].as_str()
      .ok_or_else(|| DecompError::illegal_state(format!("missing commented source: {reply}")))?;
    assert!(source.starts_with("// $VF: Unable to decompile pkg/TestJavadoc: invalid argument: Invalid type: ?"), "{source}");
    assert!(source.lines().all(|line| line.starts_with("//")), "{source}");
    assert!(source.contains("// Bytecode:") && source.contains("// 0: return"), "{source}");
  }

  assert_eq!(tool("add_jar", json!({"path":method_jar}))?["structuredContent"]["jar"], 1);
  let reply = tool("method_source", json!({"method":{"symbol":"pkg.TestJavadoc.method()V"},"jar":1}))?;
  let source = reply["structuredContent"]["source"].as_str()
    .ok_or_else(|| DecompError::illegal_state(format!("missing commented method: {reply}")))?;
  assert!(source.contains("public void method()") && source.contains("// 0: athrow"), "{source}");
  assert!(source.contains("pop on empty stack"), "{source}");
  drop(stdin);
  assert!(child.wait()?.success());
  Ok(())
}

#[test]
fn direct_class_decompilation_resolves_names_and_entries_without_loading_a_jar() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let jar = folder.path().join("app.jar");
  let entry = "BOOT-INF/classes/pkg/TestJavadoc.class";
  create_jar(&jar, entry, include_bytes!("data/javadoc/TestJavadoc.class"))?;

  let (mut child, mut stdin, mut stdout) = connect(folder.path(), Some("direct"))?;
  let mut id = 2;
  let mut tool = |name, arguments| {
    let response = call(&mut stdin, &mut stdout, id, "tools/call", json!({"name":name,"arguments":arguments}));
    id += 1;
    response
  };
  let mut sources = Vec::new();
  let expected_hash = format!("{:x}", Sha256::digest(fs::read(&jar)?));
  for class in ["pkg.TestJavadoc", "pkg/TestJavadoc", entry] {
    let response = tool("decompile_class", json!({"input":jar,"class":class}))?;
    let result = &response["structuredContent"];
    assert_eq!(result["input"], json!(dunce::canonicalize(&jar)?));
    assert_eq!(result["sha256"], expected_hash);
    assert_eq!(result["entry"], entry, "{response}");
    assert_eq!(result["name"], "pkg/TestJavadoc");
    assert_eq!(result["source_class"], "pkg/TestJavadoc");
    let source = result["source"].as_str().ok_or_else(|| DecompError::illegal_state("MCP class response is missing source"))?;
    assert!(source.contains("public class TestJavadoc"));
    sources.push(source.to_owned());
  }
  assert!(sources.windows(2).all(|pair| pair[0] == pair[1]));
  let missing = tool("decompile_class", json!({"input":jar,"class":"pkg.Missing"}))?;
  assert_eq!(missing["isError"], true);
  assert!(missing.to_string().contains("unknown class"));
  let listed = tool("list_jars", json!({}))?;
  assert_eq!(listed["structuredContent"]["jars"], json!([]));
  let missing = tool("get_class", json!({"entry":entry}))?;
  assert_eq!(missing["isError"], true);
  assert!(missing.to_string().contains("no loaded JAR contains"));

  let added = tool("add_jar", json!({"path":jar}))?;
  assert_eq!(added["structuredContent"]["jar"], 0);
  let loaded = tool("get_class", json!({"entry":entry}))?;
  let loaded = &loaded["structuredContent"];
  assert_eq!(loaded["jar"], 0);
  assert_eq!(loaded["status"], "class");
  assert!(sources.iter().all(|source| loaded["source"] == source.as_str()));
  for name in ["pkg.TestJavadoc", "pkg/TestJavadoc"] {
    let by_name = tool("get_class", json!({"entry":name}))?;
    assert_eq!(&by_name["structuredContent"], loaded);
  }

  let duplicate = folder.path().join("duplicate.jar");
  fs::copy(&jar, &duplicate)?;
  let added = tool("add_jar", json!({"path":duplicate}))?;
  assert_eq!(added["structuredContent"]["jar"], 1);
  for name in [entry, "pkg.TestJavadoc", "pkg/TestJavadoc"] {
    let ambiguous = tool("get_class", json!({"entry":name}))?;
    assert_eq!(ambiguous["isError"], true);
    assert!(ambiguous.to_string().contains("JAR IDs [0, 1]. Specify a JAR ID."));
  }
  let selected = tool("get_class", json!({"jar":0,"entry":entry}))?;
  assert_eq!(&selected["structuredContent"], loaded);

  drop(stdin);
  assert!(child.wait()?.success());
  Ok(())
}

#[test]
fn add_jar_loads_directories_recursively_and_reports_each_archive() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let input = folder.path().join("input");
  let nested = input.join("nested/deeper");
  fs::create_dir_all(&nested)?;
  fs::write(input.join("a-broken.jar"), b"invalid archive")?;
  let root = input.join("b-app.jar");
  let class = include_bytes!("data/javadoc/TestJavadoc.class");
  create_jar(&root, "pkg/TestJavadoc.class", class)?;
  create_jar(&input.join("c-app.JAR"), "pkg/TestJavadoc.class", class)?;
  create_jar(&input.join("ignored.zip"), "pkg/TestJavadoc.class", class)?;
  create_jar(&nested.join("b-app.jar"), "pkg/TestMarkdownJavadoc.class", include_bytes!("data/javadoc/TestMarkdownJavadoc.class"))?;

  let (mut child, mut stdin, mut stdout) = connect(folder.path(), Some("directory"))?;
  let mut id = 2;
  let mut tool = |name, arguments| {
    let response = call(&mut stdin, &mut stdout, id, "tools/call", json!({"name":name,"arguments":arguments}));
    id += 1;
    response
  };
  let single = tool("add_jar", json!({"path":root}))?;
  assert_eq!(single["structuredContent"]["status"], "added");
  assert_eq!(single["structuredContent"]["jar"], 0);
  assert_eq!(single["structuredContent"]["changed"], true);
  let root_path = json!(dunce::canonicalize(&root)?);
  assert_eq!(single["structuredContent"]["path"], root_path);

  assert_eq!(tool("add_jar", json!({"path":input,"jobs":0}))?["isError"], true);
  let directory = tool("add_jar", json!({"path":input,"jobs":4}))?;
  let report = &directory["structuredContent"];
  assert_eq!(report["status"], "added_directory");
  assert_eq!(report["path"], json!(dunce::canonicalize(&input)?));
  assert_eq!(report["added"], 2);
  assert_eq!(report["already_loaded"], 1);
  assert_eq!(report["failed"], 1);
  assert_eq!(report["scan_errors"], json!([]));
  let Some([broken, preloaded, uppercase, nested]) = report["results"].as_array().map(Vec::as_slice) else {
    return Err(DecompError::illegal_state("expected four directory results").into());
  };
  assert_eq!(broken["status"], "failed");
  assert!(broken["path"].as_str().is_some_and(|path| path.ends_with("a-broken.jar")));
  assert_eq!(preloaded["jar"], 0);
  assert_eq!(preloaded["changed"], false);
  assert_eq!(preloaded["path"], root_path);
  assert_eq!(uppercase["jar"], 1);
  assert!(uppercase["path"].as_str().is_some_and(|path| path.ends_with("c-app.JAR")));
  assert_eq!(nested["jar"], 2);
  assert_eq!(nested["status"], "added");

  let repeated = tool("add_jar", json!({"path":input}))?;
  let repeated = &repeated["structuredContent"];
  assert_eq!(repeated["added"], 0);
  assert_eq!(repeated["already_loaded"], 3);
  assert_eq!(repeated["failed"], 1);
  let search = tool("search", json!({"query":{"symbol":"java.lang.Object.<init>()V"}}))?;
  let search = &search["structuredContent"];
  assert_eq!(search["hits"], 3);
  assert_eq!(search["results"][2]["jar"], 2);
  assert_eq!(search["results"][2]["entry"], "pkg/TestMarkdownJavadoc.class");
  let listed = tool("list_jars", json!({}))?;
  assert_eq!(listed["structuredContent"]["jars"][0]["path"], root_path);
  let removed = tool("remove_jar", json!({"jar":0}))?;
  assert_eq!(removed["structuredContent"]["path"], root_path);

  tool("create_workspace", json!({"name":"directory serial"}))?;
  let serial_single = tool("add_jar", json!({"path":root,"jobs":1}))?;
  assert_eq!(serial_single["structuredContent"], single["structuredContent"]);
  let serial = tool("add_jar", json!({"path":input,"jobs":1}))?;
  assert_eq!(&serial["structuredContent"], report);
  let serial_search = tool("search", json!({"query":{"symbol":"java.lang.Object.<init>()V"}}))?;
  assert_eq!(&serial_search["structuredContent"], search);

  drop(stdin);
  assert!(child.wait()?.success());
  Ok(())
}

#[test]
fn class_names_support_case_insensitive_substrings_and_both_search_forms() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let first = folder.path().join("first.jar");
  let second = folder.path().join("second.jar");
  create_jar(&first, "pkg/TestJavadoc.class", include_bytes!("data/javadoc/TestJavadoc.class"))?;
  create_jar(&second, "pkg/TestMarkdownJavadoc.class", include_bytes!("data/javadoc/TestMarkdownJavadoc.class"))?;

  let (mut child, mut stdin, mut stdout) = connect(folder.path(), Some("classes"))?;
  let mut id = 2;
  let mut tool = |name, arguments| {
    let response = call(&mut stdin, &mut stdout, id, "tools/call", json!({"name":name,"arguments":arguments}));
    id += 1;
    response
  };
  assert_eq!(tool("add_jar", json!({"path":first}))?["structuredContent"]["jar"], 0);
  assert_eq!(tool("add_jar", json!({"path":second}))?["structuredContent"]["jar"], 1);

  let listed = tool("list_classes", json!({"name":"JAVADOC"}))?;
  let matching = &listed["structuredContent"];
  assert_eq!(matching["status"], "classes");
  assert_eq!(matching["hits"], 2);
  assert_eq!(matching["results"][0]["name"], "pkg/TestJavadoc");
  assert_eq!(matching["results"][1]["name"], "pkg/TestMarkdownJavadoc");

  let types = tool("search", json!({"query":{"kind":"types","name":"javadoc"}}))?;
  let classes = tool("search", json!({"query":{"kind":"class","value":"javaDOC"}}))?;
  assert_eq!(&types["structuredContent"], matching);
  assert_eq!(&classes["structuredContent"], matching);

  let restricted = tool("list_classes", json!({"jar":1,"prefix":"pkg.Test","name":"MARKDOWN"}))?;
  assert_eq!(restricted["structuredContent"]["hits"], 1);
  assert_eq!(restricted["structuredContent"]["results"][0], matching["results"][1]);
  let restricted = tool("search", json!({"query":{"kind":"types","name":"pkg.Test","jar":0}}))?;
  assert_eq!(restricted["structuredContent"]["hits"], 1);
  assert_eq!(restricted["structuredContent"]["results"][0], matching["results"][0]);
  let case_mismatch = tool("search", json!({"query":{"kind":"types","name":"PKG.TEST","jar":0}}))?;
  assert_eq!(case_mismatch["structuredContent"]["hits"], 0);
  let qualified = tool("search", json!({"query":{"kind":"class","value":"pkg.TestMarkdown"}}))?;
  assert_eq!(qualified["structuredContent"]["hits"], 1);
  assert_eq!(qualified["structuredContent"]["results"][0], matching["results"][1]);
  let mid_package = tool("search", json!({"query":{"kind":"class","value":"kg.Test"}}))?;
  assert_eq!(mid_package["structuredContent"]["hits"], 0);
  let substring = tool("list_classes", json!({"name":"PKG.TEST","jar":0}))?;
  assert_eq!(substring["structuredContent"], restricted["structuredContent"]);
  let prefix = tool("list_classes", json!({"prefix":"Javadoc"}))?;
  assert_eq!(prefix["structuredContent"]["hits"], 0);
  let literal = tool("list_classes", json!({"name":"Test*Javadoc"}))?;
  assert_eq!(literal["structuredContent"]["hits"], 0);

  drop(stdin);
  assert!(child.wait()?.success());
  Ok(())
}
