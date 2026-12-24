#![cfg(feature = "search-cli")]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use rustflower::search::Result;
use rustflower::DecompError;

fn run_cli(commands: &str) -> Result<Output> {
  let profile = tempfile::tempdir()?;
  run_cli_with_workspace(profile.path(), Some("test"), commands)
}

fn cli_command(profile: &Path, workspace: Option<&str>) -> Command {
  let mut command = Command::new(env!("CARGO_BIN_EXE_rustflower"));
  command.env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, profile).arg("cli");
  if let Some(workspace) = workspace {
    command.arg("--workspace").arg(workspace);
  }
  command
}

fn run_cli_with_workspace(profile: &Path, workspace: Option<&str>, commands: &str) -> Result<Output> {
  let mut command = cli_command(profile, workspace);
  let mut child = command
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()?;
  child.stdin.take().ok_or_else(|| DecompError::illegal_state("CLI stdin unavailable"))?.write_all(commands.as_bytes())?;
  Ok(child.wait_with_output()?)
}

#[test]
fn security_chain_cli_displays_custom_filter_order_and_ties() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let web = tmp.path().join("WEB-INF");
  fs::create_dir_all(web.join("lib"))?;
  fs::write(web.join("lib/catalog.jar"), include_bytes!("data/search/book-security.jar"))?;
  fs::write(web.join("web.xml"), r#"<web-app>
    <filter><filter-name>springSecurityFilterChain</filter-name><filter-class>org.springframework.web.filter.DelegatingFilterProxy</filter-class></filter>
    <filter><filter-name>after</filter-name><filter-class>demo.Last</filter-class></filter>
    <filter-mapping><filter-name>springSecurityFilterChain</filter-name><url-pattern>/*</url-pattern></filter-mapping>
    <filter-mapping><filter-name>after</filter-name><url-pattern>/*</url-pattern></filter-mapping>
  </web-app>"#)?;
  let output = run_cli(&format!("add \"{}\"\nroutes --kind security_chain\nurl /books/new --method GET\nurl /labels/new --method POST\nurl /books/preview/1 --method GET\nexit\n", tmp.path().display()))?;
  let stdout = String::from_utf8(output.stdout)?;
  let stderr = String::from_utf8(output.stderr)?;
  assert!(output.status.success() && stderr.is_empty(), "{stdout}\n{stderr}");
  let mut rest = stdout.as_str();
  for token in ["[spring-security security_chain]", "SecurityFilterChain (explicit filters)", "name=bookChain",
    "SecurityFilter 1  catalog/Earlier addFilterBefore catalog/Early", "SecurityFilter 2  catalog/Early addFilterBefore",
    "SecurityFilter 3  catalog/Middle addFilterAt", "SecurityFilter 4  catalog/Late addFilterAfter",
    "name=changes", "SecurityFilter ?  catalog/Early", "SecurityFilter ?  catalog/Late",
    "Filter 1 ", "Conditional SecurityFilterChain", "name=preview", "Conditional SecurityFilterChain", "name=bookChain", "Filter 2 "] {
    rest = rest.split_once(token).ok_or_else(|| DecompError::illegal_state(format!("missing {token} in {stdout}")))?.1;
  }
  Ok(())
}

#[test]
fn match_url_cli_renders_the_chain_in_dispatch_order() -> Result<()> {
  let inputs = tempfile::tempdir()?;
  let web = inputs.path().join("WEB-INF");
  fs::create_dir_all(web.join("lib"))?;
  fs::write(web.join("lib/books.jar"), include_bytes!("data/search/book-routes.jar"))?;
  fs::write(web.join("web.xml"), include_bytes!("data/search/routes-web.xml"))?;
  let output = run_cli(&format!(
    "add \"{}\"\nmatch-url https://example.org/shop/api/v1/books/42?x=1 --method GET --context-path /shop\nurl /api/v1/books/42 --dispatcher FORWARD\nexit\n",
    inputs.path().display(),
  ))?;
  let stdout = String::from_utf8(output.stdout)?;
  let stderr = String::from_utf8(output.stderr)?;
  assert!(output.status.success() && stderr.is_empty(), "{stdout}\n{stderr}");
  let mut rest = stdout.as_str();
  for token in ["Filter 1", "books/Zeta", "Filter 2", "books/Alpha", "Filter 3", "books/Named", "Servlet   ", "DispatcherServlet",
    "Controller [spring]", "books/BookRoutes.get(J)Ljava/lang/String;", "dispatcher=FORWARD", "Filter 1", "books/Forward"] {
    rest = rest.split_once(token).ok_or_else(|| DecompError::illegal_state(format!("missing {token} in {stdout}")))?.1;
  }
  assert!(!stdout.contains("?x=1"));
  Ok(())
}

#[test]
fn mvc_xml_cli_shows_xml_before_java_in_an_exploded_war() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let web = tmp.path().join("WEB-INF");
  fs::create_dir_all(web.join("lib"))?;
  fs::write(web.join("lib/mvc.jar"), include_bytes!("data/search/book-mvc.jar"))?;
  fs::write(web.join("catalog-web.xml"), include_bytes!("data/search/catalog-web.xml"))?;
  fs::write(web.join("mvc-shared.xml"), include_bytes!("data/search/mvc-shared.xml"))?;
  let output = run_cli(&format!("add \"{}\"\nroutes --kind interceptor\nurl /books/42\nexit\n", tmp.path().display()))?;
  let stdout = String::from_utf8(output.stdout)?;
  let stderr = String::from_utf8(output.stderr)?;
  assert!(output.status.success() && stderr.is_empty(), "{stdout}\n{stderr}");
  let mut rest = stdout.as_str();
  for token in ["MappedInterceptor", "Interceptor 1 ", "mvc/Zeta", "xml_order=1", "Interceptor 2 ", "mvc/Late",
    "mvc:interceptor", "exclude=", "/books/index", "Interceptor 3 ", "mvc/Zeta", "Interceptor 4 ", "mvc/Books",
    "xml_order=5", "Interceptor 5 ", "mvc/Alpha", "Interceptor 6 ", "mvc/First", "spring_order=-30000",
    "Controller [spring]"] {
    rest = rest.split_once(token).ok_or_else(|| DecompError::illegal_state(format!("missing {token} in {stdout}")))?.1;
  }
  Ok(())
}

#[test]
fn mvc_cli_displays_interceptors_between_servlet_and_controller() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let web = tmp.path().join("WEB-INF");
  fs::create_dir_all(web.join("lib"))?;
  fs::write(web.join("lib/mvc.jar"), include_bytes!("data/search/book-mvc.jar"))?;
  fs::write(web.join("web.xml"), include_bytes!("data/search/routes-web.xml"))?;
  let output = run_cli(&format!(
    "add \"{}\"\nroutes --kind interceptor --class mvc.Books\nurl /api/books/42 --method GET\nexit\n", tmp.path().display(),
  ))?;
  let stdout = String::from_utf8(output.stdout)?;
  let stderr = String::from_utf8(output.stderr)?;
  assert!(output.status.success() && stderr.is_empty(), "{stdout}\n{stderr}");
  let mut rest = stdout.as_str();
  for token in ["[spring interceptor] mvc/Books", "exclude=", "/books/index", "Servlet   ", "DispatcherServlet",
    "Interceptor 1 ", "mvc/First", "spring_order=-30000 (order)", "Interceptor 2 ", "mvc/Books", "Interceptor 3 ",
    "mvc/Locale", "Interceptor 4 ", "mvc/Zeta", "Interceptor 5 ", "mvc/Alpha", "Interceptor 6 ", "mvc/Books",
    "Controller [spring]", "mvc/BookController.get", "Conditional Interceptor", "mvc/Preview"] {
    rest = rest.split_once(token).ok_or_else(|| DecompError::illegal_state(format!("missing {token} in {stdout}")))?.1;
  }
  Ok(())
}

#[test]
fn routes_cli_lists_handlers_and_servlet_bound_filters() -> Result<()> {
  let inputs = tempfile::tempdir()?;
  let jar = inputs.path().join("books.jar");
  fs::write(&jar, include_bytes!("data/search/book-routes.jar"))?;
  let output = run_cli(&format!(
    "add \"{}\"\nroutes books --framework spring --method get --limit 1\nurls --kind filter --jar 0\nexit\n", jar.display(),
  ))?;
  let stdout = String::from_utf8(output.stdout)?;
  let stderr = String::from_utf8(output.stderr)?;
  assert!(output.status.success() && stderr.is_empty(), "{stdout}\n{stderr}");
  assert!(stdout.contains("GET /v1/books/{id} [spring handler] books/BookRoutes.get(J)Ljava/lang/String;"), "{stdout}");
  assert!(stdout.contains("ANY /read [servlet filter] books/BookFilter"), "{stdout}");
  assert!(stdout.contains("servlet=books.BookServlet dispatcher=REQUEST,ASYNC"), "{stdout}");
  Ok(())
}

#[test]
fn cli_requires_a_name_and_can_create_and_switch_workspaces() -> Result<()> {
  let profile = tempfile::tempdir()?;
  let missing = run_cli_with_workspace(profile.path(), None, "exit\n")?;
  assert!(!missing.status.success());
  assert!(String::from_utf8(missing.stderr)?.contains("--workspace NAME"));
  let output = run_cli_with_workspace(
    profile.path(), Some("first"), "create-workspace \"other workspace\"\nworkspaces --limit 12\nworkspace first\ncurrent-workspace\nexit\n",
  )?;
  assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
  let stdout = String::from_utf8(output.stdout)?;
  assert!(stdout.contains("Workspace other workspace: 0 loaded") && stdout.contains("other workspace (current)"));
  assert!(stdout.contains("2 of 2 workspaces"));
  assert_eq!(stdout.matches("Workspace first: 0 loaded").count(), 2);
  Ok(())
}

#[test]
fn rustflower_branding_and_version() -> Result<()> {
  let program = env!("CARGO_BIN_EXE_rustflower");
  let version = Command::new(program).arg("--version").output()?;
  assert!(version.status.success());
  assert_eq!(String::from_utf8(version.stdout)?.trim(), format!("RustFlower {}", rustflower::VERSION));
  let help = Command::new(program).arg("--help").output()?;
  assert!(help.status.success());
  let text = String::from_utf8(help.stdout)?;
  assert!(text.contains("RustFlower Decompiler") && text.contains("rustflower cli"));
  assert!(!text.to_lowercase().contains("vineflower"));
  let shell = run_cli("help\nexit\n")?;
  assert!(shell.status.success());
  let text = String::from_utf8(shell.stdout)?;
  assert!(text.contains("Usage: rustflower cli <COMMAND>"));
  assert!(!text.contains("search shell."));
  Ok(())
}

#[test]
fn legacy_workspaces_keep_ids_locks_and_share_the_recent_list() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let profile = tmp.path();
  let jar = profile.join("original.jar");
  fs::write(&jar, include_bytes!("data/search/dispatch.jar"))?;
  let old = run_cli_with_workspace(profile, Some("old"), &format!("add \"{}\"\nexit\n", jar.display()))?;
  assert!(old.status.success() && old.stderr.is_empty());
  let current = profile.join(".rustflower");
  let legacy = profile.join(".vineflower");
  fs::rename(&current, &legacy)?;
  let saved = fs::read_dir(legacy.join("workspaces"))?.next().transpose()?
    .ok_or_else(|| DecompError::io("missing legacy workspace"))?.path();
  let result = run_cli_with_workspace(profile, Some("new"), "workspaces\nworkspace old\njars\nexit\n")?;
  let stdout = String::from_utf8(result.stdout)?;
  assert!(result.status.success() && result.stderr.is_empty(), "{stdout}");
  assert!(stdout.contains("2 of 2 workspaces") && stdout.contains("Workspace old: 1 loaded"), "{stdout}");
  assert!(stdout.lines().any(|l| l.starts_with("[0] ") && l.contains("original.jar")), "{stdout}");
  assert_eq!(fs::read_dir(current.join("workspaces"))?.count(), 1);
  let lock = fs::OpenOptions::new().read(true).write(true).open(saved.join("workspace.lock"))?;
  lock.try_lock()?;
  let busy = run_cli_with_workspace(profile, Some("old"), "exit\n")?;
  assert!(!busy.status.success());
  assert!(String::from_utf8(busy.stderr)?.contains("cannot lock search workspace"));
  Ok(())
}

#[test]
fn workspace_rebuilds_indexes_and_persists_only_inputs() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let profile = temp.path();
  let workspace = Some("saved search");
  let libs = temp.path().join("jars");
  fs::create_dir(&libs)?;
  let a = libs.join("a.jar");
  let b = libs.join("b.jar");
  fs::write(&a, include_bytes!("data/search/dispatch.jar"))?;
  fs::copy(&a, &b)?;

  let queries = "jars\nstrings base\nstring-refs base\nsubtypes dispatch.Contract --include-interfaces\nsource dispatch/Base --jar 0\nexit\n";
  let before = run_cli_with_workspace(profile, workspace, &format!("add \"{}\" --jobs 4\n{queries}", libs.display()))?;
  assert!(before.status.success() && before.stderr.is_empty(), "{:?}", before);
  let workspaces = profile.join(".rustflower/workspaces");
  let mut entries = fs::read_dir(workspaces)?;
  let directory = entries.next().transpose()?.ok_or_else(|| DecompError::io("missing named workspace"))?.path();
  assert!(entries.next().is_none());
  let files = fs::read_dir(&directory)?.map(|entry| entry.map(|entry| entry.file_name())).collect::<std::io::Result<std::collections::BTreeSet<_>>>()?;
  assert_eq!(files, ["workspace.json".into(), "workspace.lock".into()].into_iter().collect());
  let manifest: serde_json::Value = serde_json::from_reader(fs::File::open(directory.join("workspace.json"))?)?;
  assert_eq!(manifest["name"], "saved search");
  assert_eq!(manifest["jars"].as_array().map(Vec::len), Some(2));

  let after = run_cli_with_workspace(profile, workspace, queries)?;
  assert!(after.status.success() && after.stderr.is_empty(), "{:?}", after);
  let before = String::from_utf8(before.stdout)?;
  let after = String::from_utf8(after.stdout)?;
  let baseline = before.lines().skip_while(|line| !line.starts_with("[0] ")).filter(|line| !line.starts_with("Elapsed: "));
  assert!(after.lines().filter(|line| !line.starts_with("Elapsed: ")).eq(baseline));
  assert!(after.contains("class Base implements Narrow") && after.contains("matches"));

  zip::ZipWriter::new(fs::File::create(&a)?).finish()?;
  let changed = run_cli_with_workspace(profile, workspace, "classes Base --jar 0\nclasses Base --jar 1\nexit\n")?;
  assert!(changed.status.success() && changed.stderr.is_empty(), "{:?}", changed);
  let stdout = String::from_utf8(changed.stdout)?;
  assert!(stdout.contains("0 classes") && stdout.contains("dispatch/Base.class"), "{stdout}");
  let backup = libs.join("temporarily-unavailable.zip");
  fs::rename(&b, &backup)?;
  let removed = run_cli_with_workspace(profile, workspace, "remove 1\nexit\n")?;
  assert!(removed.status.success(), "{:?}", removed);
  assert!(String::from_utf8(removed.stderr)?.contains("could not restore JAR [1]"));
  assert!(String::from_utf8(removed.stdout)?.contains("Unloaded [1]"));
  fs::rename(backup, &b)?;
  let readded = run_cli_with_workspace(profile, workspace, &format!("jars\nadd \"{}\"\nexit\n", b.display()))?;
  assert!(readded.status.success() && readded.stderr.is_empty(), "{:?}", readded);
  let stdout = String::from_utf8(readded.stdout)?;
  assert!(stdout.contains("Loaded [2]") && !stdout.lines().any(|line| line.starts_with("[1] ")));
  Ok(())
}

#[test]
fn workspace_rejects_a_second_writer() -> Result<()> {
  let profile = tempfile::tempdir()?;
  let workspace = Some("busy");
  assert!(run_cli_with_workspace(profile.path(), workspace, "exit\n")?.status.success());
  let folder = fs::read_dir(profile.path().join(".rustflower/workspaces"))?.next().transpose()?
    .ok_or_else(|| DecompError::io("missing named workspace"))?.path();
  let lock = fs::OpenOptions::new().read(true).write(true).open(folder.join("workspace.lock"))?;
  lock.try_lock()?;
  let busy = run_cli_with_workspace(profile.path(), workspace, "jars\nexit\n")?;
  assert!(!busy.status.success());
  assert!(String::from_utf8(busy.stderr)?.contains("cannot lock search workspace"));
  drop(lock);
  let available = run_cli_with_workspace(profile.path(), workspace, "jars\nexit\n")?;
  assert!(available.status.success());
  Ok(())
}

#[test]
fn refresh_replaces_an_index_while_the_workspace_is_open() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let workspace = Some("refresh");
  let jar = temp.path().join("input.jar");
  fs::write(&jar, include_bytes!("data/search/dispatch.jar"))?;
  let mut child = cli_command(temp.path(), workspace)
    .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
  let mut input = child.stdin.take().ok_or_else(|| DecompError::io("missing CLI stdin"))?;
  let mut output = BufReader::new(child.stdout.take().ok_or_else(|| DecompError::io("missing CLI stdout"))?);
  let mut send = |command: &str| -> Result<String> {
    writeln!(input, "{command}")?;
    input.flush()?;
    let mut response = String::new();
    let mut line = String::new();
    loop {
      if output.read_line(&mut line)? == 0 {
        return Err(DecompError::io("CLI closed before the command completed").into());
      }
      if line.starts_with("Elapsed: ") {
        return Ok(response);
      }
      response.push_str(&line);
      line.clear();
    }
  };
  assert!(send(&format!("add \"{}\"", jar.display()))?.contains("Loaded [0]"));
  zip::ZipWriter::new(fs::File::create(&jar)?).finish()?;
  let refreshed = send("refresh --jar 0")?;
  assert!(refreshed.contains("Updated [0]"), "{refreshed}");
  assert!(send("classes Base --jar 0")?.contains("0 classes"));
  send("exit")?;
  let result = child.wait_with_output()?;
  assert!(result.status.success() && result.stderr.is_empty(), "{result:?}");

  let restarted = run_cli_with_workspace(temp.path(), workspace, "classes Base --jar 0\nexit\n")?;
  assert!(restarted.status.success() && restarted.stderr.is_empty(), "{restarted:?}");
  assert!(String::from_utf8(restarted.stdout)?.contains("0 classes"));
  Ok(())
}

#[test]
fn searches_and_reads_application_classes_and_nested_jars() -> Result<()> {
  let temp = tempfile::tempdir()?;
  for (i, (suffix, prefix, libraries, compression)) in [
    ("jar", "BOOT-INF/classes/", "BOOT-INF/lib/", zip::CompressionMethod::Stored),
    ("war", "WEB-INF/classes/", "WEB-INF/lib-provided/", zip::CompressionMethod::Deflated),
  ].into_iter().enumerate() {
    let input = temp.path().join(format!("packaged.{suffix}"));
    let name = format!("workspace-{i}");
    let workspace = Some(name.as_str());
    let mut archive = zip::ZipWriter::new(fs::File::create(&input)?);
    let options = zip::write::SimpleFileOptions::default();
    let application = format!("{prefix}pkg/TestJavadoc.class");
    let dependency = format!("{libraries}library.jar");
    archive.start_file(&application, options)?;
    archive.write_all(include_bytes!("data/javadoc/TestJavadoc.class"))?;
    archive.start_file(&dependency, options.compression_method(compression))?;
    archive.write_all(include_bytes!("data/search/dispatch.jar"))?;
    archive.finish()?;

    let queries = format!("classes TestJavadoc\nstrings base\nmethod-refs dispatch.Contract.label\nsource {dependency}!/dispatch/Base.class\nexit\n");
    let added = run_cli_with_workspace(temp.path(), workspace, &format!("add \"{}\"\n{queries}", input.display()))?;
    let restored = run_cli_with_workspace(temp.path(), workspace, &queries)?;
    for run in [added, restored] {
      assert!(run.status.success() && run.stderr.is_empty(), "{run:?}");
      let stdout = String::from_utf8(run.stdout)?;
      assert!(stdout.contains(&application) && stdout.contains(&format!("{dependency}!/dispatch/Base.class")), "{stdout}");
      assert!(stdout.contains("class Base implements Narrow") && stdout.contains("matches"), "{stdout}");
    }
  }
  Ok(())
}

#[test]
fn exploded_war_class_directory_is_indexed_and_restored_with_its_dependencies() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let workspace = Some("exploded war");
  let input = temp.path().join("webapps/app/nested");
  let classes = input.join("WEB-INF/classes");
  let application = classes.join("pkg/TestJavadoc.class");
  let lib = input.join("WEB-INF/lib");
  fs::create_dir_all(classes.join("pkg"))?;
  fs::create_dir_all(&lib)?;
  fs::write(&application, include_bytes!("data/javadoc/TestJavadoc.class"))?;
  fs::write(lib.join("library.jar"), include_bytes!("data/search/dispatch.jar"))?;
  let commands = format!("add \"{}\"\nadd \"{}\"\nclasses TestJavadoc\nclasses Base\nclass-info pkg.TestJavadoc\nsource pkg/TestJavadoc.class\nexit\n",
    classes.display(), temp.path().join("webapps").display());
  let added = run_cli_with_workspace(temp.path(), workspace, &commands)?;
  assert!(added.status.success() && added.stderr.is_empty(), "{added:?}");
  let stdout = String::from_utf8(added.stdout)?;
  assert!(stdout.contains("1 added, 1 already loaded, 0 failed"), "{stdout}");
  assert!(stdout.contains("[0] public pkg/TestJavadoc  pkg/TestJavadoc.class") && stdout.contains("[1] dispatch/Base"), "{stdout}");
  assert!(stdout.contains("[0] public pkg/TestJavadoc pkg/TestJavadoc.class [active]") && stdout.contains("  field public field:I"), "{stdout}");
  assert!(stdout.contains("class TestJavadoc"), "{stdout}");

  fs::remove_file(application)?;
  let restored = run_cli_with_workspace(temp.path(), workspace, "classes TestJavadoc\nclasses Base\nexit\n")?;
  assert!(restored.status.success() && restored.stderr.is_empty(), "{restored:?}");
  let stdout = String::from_utf8(restored.stdout)?;
  assert!(stdout.contains("0 classes") && stdout.contains("[1] dispatch/Base"), "{stdout}");
  Ok(())
}

#[test]
fn add_accepts_a_directory_and_lists_the_outcome_for_each_jar() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let input = folder.path().join("libs with spaces");
  let nested = input.join("sub/deeper");
  fs::create_dir_all(&nested)?;
  fs::write(input.join("a-broken.jar"), b"invalid archive")?;
  let preloaded = input.join("b-app.jar");
  let archive = include_bytes!("data/search/dispatch.jar");
  fs::write(&preloaded, archive)?;
  fs::write(nested.join("app.JAR"), archive)?;
  fs::write(input.join("ignored.zip"), archive)?;

  let output = run_cli(&format!(
    concat!(
      "add \"{}\"\nadd \"{directory}\"\nadd \"{directory}\"\n",
      "classes InHeRiTeD\nclasses --name inherited\n",
      "classes dispatch.Inherited\nclasses Dispatch.Inherited\nclasses ispatch.Inherited\n",
      "classes --name Dispatch.Inherited\nclasses Dispatch.Inherited --prefix dispatch.InheritedDefault --jar 1\n",
      "classes --prefix dispatch.Base\njars\nremove 0\nexit\n",
    ),
    preloaded.display(), directory = input.display()
  ))?;
  let stdout = String::from_utf8(output.stdout)?;
  assert!(output.status.success() && output.stderr.is_empty(), "{stdout}");
  let preloaded = dunce::canonicalize(&preloaded)?;
  for label in ["Loaded [0]", "Already loaded [0]", "[0]", "Unloaded [0]"] {
    let expected = format!("{label} {}", preloaded.display());
    assert!(stdout.lines().any(|line| line == expected), "{stdout}");
  }
  assert!(stdout.lines().any(|line| line.starts_with("Loaded [1]") && line.ends_with("app.JAR")));
  assert!(stdout.lines().any(|line| line.starts_with("Failed ") && line.contains("a-broken.jar")));
  assert!(stdout.contains("1 added, 1 already loaded, 1 failed"));
  assert!(stdout.contains("0 added, 2 already loaded, 1 failed"));
  let counts: Vec<_> = stdout.lines().filter(|line| line.ends_with(" classes")).collect();
  assert_eq!(counts, ["4 classes", "4 classes", "4 classes", "0 classes", "0 classes", "4 classes", "1 classes", "2 classes"]);
  assert!(!stdout.contains("ignored.zip"));
  Ok(())
}

#[test]
fn each_cli_command_prints_its_elapsed_time() -> Result<()> {
  let output = run_cli("\n  \t\njars\nhelp classes\nunknown-command\nremove 99\nexit\njars\n")?;
  let stdout = String::from_utf8(output.stdout)?;
  let stderr = String::from_utf8(output.stderr)?;
  assert!(output.status.success(), "{stderr}");
  assert!(stderr.contains("unknown-command") && stderr.contains("unknown JAR ID: 99"));
  assert_eq!(stdout.lines().next(), Some("No JARs loaded"));
  assert!(stdout.contains("[NAME]") && stdout.contains("--prefix"));
  assert!(stdout.lines().last().is_some_and(|line| line.starts_with("Elapsed: ")));
  let mut timings = 0;
  for elapsed in stdout.lines().filter_map(|line| line.strip_prefix("Elapsed: ")) {
    let milliseconds = elapsed.strip_suffix(" ms").ok_or_else(|| DecompError::illegal_state("expected milliseconds"))?.parse::<f64>()?;
    assert!(milliseconds.is_finite() && milliseconds >= 0.0);
    timings += 1;
  }
  assert_eq!(timings, 5, "{stdout}");
  Ok(())
}

#[test]
fn inspects_methods_class_details_and_paginated_references() -> Result<()> {
  let commands = concat!(
    "add tests/data/search/dispatch.jar\n",
    "subtypes dispatch.Contract --include-interfaces --jar 0 --package dispatch --limit 1\n",
    "strings base --jar 0 --package other --limit 1\n",
    "calls-from dispatch.Inherited.<init>()V\n",
    "class-info dispatch.Inherited\n",
    "class-info dispatch.Base\n",
    "methods dispatch.Base\n",
    "type-uses dispatch.Base --kind extends\n",
    "method-source dispatch.Base.label()Ljava/lang/String;\n",
    "method-bytecode dispatch.Base.label()Ljava/lang/String;\n",
    "refresh --jar 0\nexit\n",
  );
  let output = run_cli(commands)?;
  assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
  let stdout = String::from_utf8(output.stdout)?;
  assert!(stdout.contains("Next page: --offset 1") && stdout.contains("0 matches"), "{stdout}");
  assert!(stdout.contains("dispatch/Base.<init>()V") && stdout.contains("1 calls"), "{stdout}");
  assert!(stdout.contains("extends dispatch/Base") && stdout.contains("[extends]") && stdout.contains("[active]"), "{stdout}");
  assert!(stdout.lines().any(|line| line == "  method public label()Ljava/lang/String;"), "{stdout}");
  assert!(stdout.contains("[0] public dispatch/Base.label()Ljava/lang/String;"), "{stdout}");
  assert!(stdout.contains("return \"base\";") && stdout.contains("areturn"), "{stdout}");
  assert!(stdout.contains("0 added, 0 updated, 0 removed, 1 unchanged, 0 failed"), "{stdout}");
  Ok(())
}

#[test]
fn source_resolves_an_exact_class_without_a_jar_id() -> Result<()> {
  let folder = tempfile::tempdir()?;
  let first = folder.path().join("first.jar");
  let second = folder.path().join("second.jar");
  fs::write(&first, include_bytes!("data/search/dispatch.jar"))?;
  fs::copy(&first, &second)?;

  let output = run_cli(&format!(
    concat!(
      "add \"{}\"\n",
      "source dispatch/Base\nsource dispatch.Base\nsource dispatch/Base.class\n",
      "source dispatch/Bas\n",
      "add \"{}\"\nsource dispatch/Base\n",
      "source dispatch/Base --jar 0\nsource --jar 1 dispatch.Base\nsource 0 dispatch/Base.class\n",
      "source dispatch/Bas --jar 0\nsource dispatch/Base --jar 99\nexit\n",
    ),
    first.display(), second.display(),
  ))?;
  let stdout = String::from_utf8(output.stdout)?;
  let stderr = String::from_utf8(output.stderr)?;
  assert!(output.status.success(), "{stderr}");
  assert_eq!(stdout.matches("class Base implements Narrow {").count(), 6, "{stdout}\n{stderr}");
  let errors: Vec<_> = stderr.lines().collect();
  assert_eq!(
    errors,
    [
      "invalid argument: no loaded JAR contains \"dispatch/Bas\"",
      "invalid argument: class \"dispatch/Base\" is present in JAR IDs [0, 1]. Specify a JAR ID.",
      "invalid argument: JAR ID 0 does not contain \"dispatch/Bas\"",
      "invalid argument: unknown JAR ID: 99",
    ],
  );
  Ok(())
}
