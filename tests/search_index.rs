#![cfg(feature = "search-bench-flat")]

#[path = "search_index/web_routes.rs"]
mod web_routes;
#[path = "search_index/boot_registrations.rs"]
mod boot_registrations;
#[path = "search_index/interceptors.rs"]
mod interceptors;
#[path = "search_index/xml_interceptors.rs"]
mod xml_interceptors;
#[path = "search_index/security_chains.rs"]
mod security_chains;

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use rustflower::search::{run_session, Result};
use rustflower::DecompError;
use zip::write::SimpleFileOptions;

const OVERLOADS: &[u8] = include_bytes!("data/search/OverloadedMethod.class");
const DISPATCH: &[u8] = include_bytes!("data/search/dispatch.jar");

fn archive(path: &Path, entries: &[(&str, &[u8])]) -> Result<()> {
  let mut zip = zip::ZipWriter::new(File::create(path)?);
  for &(name, data) in entries {
    zip.start_file(name, SimpleFileOptions::default())?;
    zip.write_all(data)?;
  }
  zip.finish()?;
  Ok(())
}

fn run(jars: &[PathBuf], commands: &[Value]) -> Result<Vec<Value>> {
  let mut input = Vec::new();
  for command in commands {
    serde_json::to_writer(&mut input, command)?;
    writeln!(input)?;
  }
  let mut output = Vec::new();
  run_session(jars, input.as_slice(), &mut output)?;
  let replies = std::str::from_utf8(&output)?.lines().map(serde_json::from_str::<Value>).collect::<serde_json::Result<Vec<_>>>()?;
  assert_eq!(replies.len(), commands.len());
  for reply in &replies {
    assert_ne!(reply["status"], "error", "{reply}");
  }
  Ok(replies)
}

#[test]
fn name_search_preserves_overloads_case_folding_and_live_jar_ids() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let jar = temp.path().join("names.jar");
  // Same-length UTF-8 substitutions preserve the fixture's constant pool offsets.
  let mut unicode = OVERLOADS.to_vec();
  for (old, new) in [("Ove", "\u{212a}"), ("score", "\u{130}x\u{130}")] {
    let offsets = memchr::memmem::find_iter(&unicode, old).collect::<Vec<_>>();
    for pos in offsets {
      unicode.get_mut(pos..pos + old.len()).ok_or_else(|| DecompError::index("invalid test fixture"))?.copy_from_slice(new.as_bytes());
    }
  }
  archive(&jar, &[("overloads/OverloadedMethod.class", OVERLOADS), ("overloads/Unicode.class", &unicode)])?;
  let other = temp.path().join("other.jar");
  fs::copy(&jar, &other)?;
  let commands = [
    json!({"op":"list_classes","name":"KrLoad","prefix":"overloads."}),
    json!({"op":"list_classes","name":"KrLoad","prefix":"Overloads."}),
    json!({"op":"list_methods","filter":"i\u{307}"}),
    json!({"op":"list_methods","filter":"\u{130}","entry":"overloads/Unicode.class"}),
    json!({"op":"list_methods","filter":"ScORE"}),
    json!({"op":"list_methods","filter":"score","class_name":"overloads.OverloadedMethod"}),
    json!({"op":"add","path":other}),
    json!({"op":"list_methods","filter":"SCORE"}),
    json!({"op":"remove","jar":0}),
    json!({"op":"list_methods","filter":"score"}),
    json!({"op":"list_methods","filter":"score<init>"}),
  ];
  let replies = run(&[jar], &commands)?;
  let [class, wrong_prefix, folded, entry, all, scoped, _, both, _, remaining, absent] = replies.as_slice() else {
    return Err(DecompError::illegal_state("missing name replies").into());
  };
  assert_eq!(class["hits"], 1);
  assert_eq!(wrong_prefix["hits"], 0);
  assert_eq!(folded["hits"], 3);
  assert_eq!(folded, entry);
  assert_eq!(all["hits"], 3);
  assert_eq!(all, scoped);
  assert_eq!(both["hits"], 6);
  assert_eq!(remaining["hits"], 3);
  assert_eq!(remaining["results"][0]["jar"], 1);
  assert_eq!(absent["hits"], 0);
  Ok(())
}

#[test]
fn reference_pages_equal_slices_of_the_filtered_result_across_archives() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let war = temp.path().join("application.war");
  archive(&war, &[("WEB-INF/classes/overloads/OverloadedMethod.class", OVERLOADS), ("WEB-INF/lib/dispatch.jar", DISPATCH)])?;
  let jars = [war, temp.path().join("a.jar"), temp.path().join("b.jar"), temp.path().join("c.jar")];
  for jar in jars.iter().skip(1) {
    fs::write(jar, DISPATCH)?;
  }
  let pages = [(0, 1), (1, 2), (3, 5), (5, 1), (7, 4), (18, 8), (usize::MAX, 2)];
  let mut commands = Vec::new();
  for mut command in [
    json!({"op":"query","query":{"kind":"subtypes","owner":"java.lang.Object"},"scope":{}}),
    json!({"op":"query","query":{"kind":"subtypes","owner":"dispatch.Contract","include_interfaces":true},"scope":{"package":"dispatch"}}),
    json!({"op":"query","query":{"kind":"dispatch_references","symbol":"dispatch.Contract.label"},"scope":{"package":"dispatch."}}),
    json!({"op":"query","query":{"kind":"method_references","symbol":"dispatch.Contract.label()Ljava/lang/String;"},"scope":{"app_only":true}}),
    json!({"op":"query","query":{"kind":"string_references","value":"base"},"scope":{}}),
    json!({"op":"query","query":{"kind":"strings","value":"ase"},"scope":{"package":"dispatch"}}),
    json!({"op":"type_uses","owner":"java.lang.String","scope":{"app_only":true}}),
    json!({"op":"type_uses","owner":"java.lang.String","kind":"method_signature","scope":{"package":"dispatch","app_only":true}}),
  ] {
    commands.push(command.clone());
    for (offset, limit) in pages {
      command["scope"]["offset"] = json!(offset);
      command["scope"]["limit"] = json!(limit);
      commands.push(command.clone());
    }
  }
  let replies = run(&jars, &commands)?;
  for group in replies.chunks_exact(pages.len() + 1) {
    let Some((first, rest)) = group.split_first() else { return Err(DecompError::illegal_state("missing results").into()) };
    let full = first["results"].as_array().ok_or_else(|| DecompError::illegal_state("expected search results"))?;
    assert!(!full.is_empty());
    assert_eq!(first["hits"], full.len());
    for (page, (offset, limit)) in rest.iter().zip(pages) {
      let start = offset.min(full.len());
      let end = (start + limit).min(full.len());
      assert_eq!(page["hits"], full.len());
      assert_eq!(page["results"], json!(full.get(start..end)));
      assert_eq!(page["next_offset"], json!((end < full.len()).then_some(end)));
    }
  }
  Ok(())
}

#[test]
fn subtype_pages_follow_classpath_priority_after_removal() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let jars = [temp.path().join("a.jar"), temp.path().join("b.jar")];
  for jar in &jars {
    fs::write(jar, DISPATCH)?;
  }
  let query = json!({"kind":"subtypes","owner":"dispatch.Contract","direct":true,"include_interfaces":true});
  let replies = run(&jars, &[
    json!({"op":"query","query":query,"scope":{"jar":1}}),
    json!({"op":"remove","jar":0}),
    json!({"op":"query","query":query,"scope":{"jar":1,"limit":1}}),
    json!({"op":"query","query":{"kind":"subtypes","owner":"dispatch.Contract"},"scope":{"offset":1,"limit":1}}),
  ])?;
  let [shadowed, _, direct, transitive] = replies.as_slice() else {
    return Err(DecompError::illegal_state("missing subtype replies").into());
  };
  assert_eq!(shadowed["hits"], 0);
  assert_eq!(direct["hits"], 1);
  assert_eq!(direct["results"][0]["name"], "dispatch/Narrow");
  assert_eq!(direct["results"][0]["interface"], true);
  assert_eq!(transitive["hits"], 3);
  assert_eq!(transitive["results"][0]["jar"], 1);
  assert_eq!(transitive["results"][0]["name"], "dispatch/Inherited");
  assert_eq!(transitive["next_offset"], 2);
  Ok(())
}

const BOOKS: &[u8] = include_bytes!("data/search/book-routes.jar");
const WEB_XML: &[u8] = br#"<web-app xmlns="https://jakarta.ee/xml/ns/jakartaee">
  <filter-mapping><filter-name>pages</filter-name><servlet-name>books</servlet-name>
    <dispatcher>FORWARD</dispatcher><dispatcher>ASYNC</dispatcher></filter-mapping>
  <filter-mapping><filter-name>pages</filter-name><url-pattern>/public/*</url-pattern></filter-mapping>
  <filter><filter-name>pages</filter-name><filter-class>books.PageFilter</filter-class></filter>
  <servlet-mapping><servlet-name>books</servlet-name>
    <url-pattern>/books/*</url-pattern><url-pattern>*.book</url-pattern></servlet-mapping>
  <servlet><servlet-name>books</servlet-name><servlet-class>overloads.OverloadedMethod</servlet-class></servlet>
</web-app>"#;

#[test]
fn routes_resolve_web_xml_registrations_in_packed_and_exploded_wars() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let war = temp.path().join("books.war");
  let web = temp.path().join("one/two/catalog/WEB-INF");
  let classes = web.join("classes");
  fs::create_dir_all(classes.join("overloads"))?;
  fs::write(classes.join("overloads/OverloadedMethod.class"), OVERLOADS)?;
  fs::write(web.join("web.xml"), WEB_XML)?;
  archive(&war, &[("WEB-INF/web.xml", WEB_XML), ("WEB-INF/classes/overloads/OverloadedMethod.class", OVERLOADS)])?;
  for (path, entry, jobs) in [
    (war, "WEB-INF/classes/overloads/OverloadedMethod.class", 1),
    (temp.path().join("one"), "overloads/OverloadedMethod.class", 4),
  ] {
    let replies = run(&[], &[
      json!({"op":"add","path":path,"jobs":jobs}),
      json!({"op":"list_routes","kind":"servlet","scope":{"jar":0,"limit":1}}),
      json!({"op":"list_routes","kind":"filter","class_name":"books.pagefilter","method":"get"}),
      json!({"op":"list_routes","path":"BOOKS","scope":{"package":"books"}}),
    ])?;
    let [_, servlets, filters, selected] = replies.as_slice() else {
      return Err(DecompError::illegal_state("missing route replies").into());
    };
    assert_eq!(servlets["hits"], 2, "{servlets}");
    assert_eq!(servlets["next_offset"], 1);
    let servlet = &servlets["results"][0];
    assert_eq!(servlet["registration"], "books");
    assert_eq!(servlet["entry"], entry);
    assert_eq!(servlet["source"], "WEB-INF/web.xml");
    assert_eq!(filters["hits"], 3, "{filters}");
    assert_eq!(filters["results"][0]["path"], "*.book");
    assert_eq!(filters["results"][1]["path"], "/books/*");
    assert_eq!(filters["results"][2]["path"], "/public/*");
    assert_eq!(filters["results"][2]["dispatchers"], "REQUEST");
    assert_eq!(selected["hits"], 1);
    let filter = &selected["results"][0];
    assert_eq!(filter["target_servlet"], "books");
    assert_eq!(filter["target_resolved"], true);
    assert_eq!(filter["owner"], "books/PageFilter");
    assert_eq!(filter["registration"], "pages");
    assert_eq!(filter["dispatchers"], "FORWARD,ASYNC");
    assert_eq!(filter["http_method"], "ANY");
  }
  Ok(())
}

#[test]
fn routes_index_class_annotations_in_boot_archives_and_nested_jars() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let jar = temp.path().join("catalog.jar");
  let mut controller = Vec::new();
  let mut books = zip::ZipArchive::new(std::io::Cursor::new(BOOKS))?;
  std::io::Read::read_to_end(&mut books.by_name("books/BookRoutes.class")?, &mut controller)?;
  let entry = "BOOT-INF/classes/books/BookRoutes.class";
  archive(&jar, &[(entry, &controller), ("BOOT-INF/lib/books.jar", BOOKS)])?;
  let replies = run(&[jar], &[
    json!({"op":"list_routes","framework":"spring","method":"GET","scope":{"app_only":true}}),
    json!({"op":"list_routes","method":"PUT","path":"save","scope":{"limit":1,"offset":2}}),
    json!({"op":"list_routes","framework":"st2"}),
    json!({"op":"list_routes","framework":"jax-rs","method":"post"}),
    json!({"op":"list_routes","kind":"filter"}),
    json!({"op":"list_routes","kind":"websocket"}),
    json!({"op":"list_routes","framework":"micronaut"}),
  ])?;
  let [spring, save, actions, rest, filters, socket, micronaut] = replies.as_slice() else {
    return Err(DecompError::illegal_state("missing annotation replies").into());
  };
  assert_eq!(spring["hits"], 4, "{spring}");
  assert_eq!(spring["results"][0]["path"], "/v1/books/{id}");
  assert_eq!(spring["results"][3]["path"], "/v2/items/{id}");
  assert_eq!(spring["results"][0]["name"], "get");
  assert_eq!(spring["results"][0]["descriptor"], "(J)Ljava/lang/String;");
  assert_eq!(spring["results"][0]["entry"], entry);
  assert_eq!(save["hits"], 4);
  assert_eq!(save["results"][0]["path"], "/v2/save");
  assert_eq!(save["next_offset"], 3);
  assert_eq!(actions["hits"], 2, "{actions}");
  assert_eq!(actions["results"][0]["path"], "/library/open");
  assert_eq!(actions["results"][0]["entry"], "BOOT-INF/lib/books.jar!/books/BookAction.class");
  assert_eq!(rest["results"][0]["path"], "/catalog");
  assert_eq!(filters["hits"], 2);
  assert_eq!(filters["results"][0]["path"], "/download");
  assert_eq!(filters["results"][0]["target_servlet"], "books.BookServlet");
  assert_eq!(filters["results"][0]["dispatchers"], "REQUEST,ASYNC");
  assert_eq!(socket["results"][0]["path"], "/updates/{id}");
  assert_eq!(micronaut["results"][0]["path"], "/store/inventory");
  Ok(())
}

#[test]
fn routes_keep_unresolved_filter_names_and_descriptor_diagnostics() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let war = temp.path().join("books.war");
  let fragment = temp.path().join("fragment.jar");
  archive(&fragment, &[("META-INF/web-fragment.xml", br#"<web-fragment>
    <filter-mapping><filter-name>copies</filter-name><servlet-name>books</servlet-name></filter-mapping>
    <filter-mapping><filter-name>copies</filter-name><servlet-name>other</servlet-name></filter-mapping>
  </web-fragment>"#)])?;
  archive(&war, &[
    ("WEB-INF/web.xml", WEB_XML),
    ("WEB-INF/lib/fragment.jar", &fs::read(fragment)?),
    ("WEB-INF/classes/spring-bad.xml", b"<beans>"),
    ("WEB-INF/classes/struts.xml", br#"<!DOCTYPE struts PUBLIC "-//Apache Software Foundation//DTD Struts Configuration 2.5//EN" "struts-2.5.dtd">
       <struts><package name="p" namespace="/library"><action name="read" class="books.Open" method="show"/></package></struts>"#),
    ("WEB-INF/struts-config.xml", br#"<struts-config><action-mappings><action path="/old" type="books.Legacy"/></action-mappings></struts-config>"#),
    ("WEB-INF/spring/urls.xml", br#"<beans xmlns:mvc="http://www.springframework.org/schema/mvc">
      <mvc:resources mapping="/static/**" location="/public/"/><mvc:view-controller path="/about"/>
      <bean id="books" class="books.Books"/><bean class="org.springframework.web.servlet.handler.SimpleUrlHandlerMapping">
      <property name="urlMap"><map><entry key="/all" value-ref="books"/></map></property></bean></beans>"#),
    ("conf/routes", b"# Index\nGET  /catalog/:id  controllers.Books.show(id: Long)\n"),
  ])?;
  let replies = run(&[war], &[
    json!({"op":"list_routes","kind":"filter"}),
    json!({"op":"list_routes","kind":"filter","scope":{"app_only":true}}),
    json!({"op":"list_routes","framework":"struts2"}),
    json!({"op":"list_routes","framework":"struts1"}),
    json!({"op":"list_routes","framework":"spring"}),
    json!({"op":"list_routes","framework":"play"}),
  ])?;
  let [filters, local, struts, legacy, spring, play] = replies.as_slice() else {
    return Err(DecompError::illegal_state("missing configuration replies").into());
  };
  assert_eq!(filters["hits"], 6, "{filters}");
  assert_eq!(filters["results"][0]["target_servlet"], "other");
  assert_eq!(filters["results"][0]["target_resolved"], false);
  assert_eq!(filters["results"][0]["path"], "");
  assert_eq!(filters["warnings"][0]["source"], "WEB-INF/classes/spring-bad.xml");
  assert_eq!(local["hits"], 3);
  assert_eq!(struts["results"][0]["path"], "/library/read", "{struts}");
  assert_eq!(struts["results"][0]["name"], "show");
  assert_eq!(legacy["results"][0]["owner"], "books/Legacy");
  assert_eq!(spring["hits"], 3, "{spring}");
  assert_eq!(spring["results"][1]["owner"], "books/Books");
  assert_eq!(play["results"][0]["path"], "/catalog/:id");
  assert_eq!(play["results"][0]["owner"], "controllers/Books");
  Ok(())
}

#[test]
fn routes_distinguish_empty_patterns_and_page_across_inputs() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let jars = [temp.path().join("one.war"), temp.path().join("two.war")];
  for jar in &jars {
    archive(jar, &[("WEB-INF/web.xml", br#"<web-app>
      <filter-mapping><filter-name>all</filter-name><servlet-name>*</servlet-name></filter-mapping>
      <servlet-mapping><servlet-name>root</servlet-name><url-pattern/></servlet-mapping>
      <servlet-mapping><servlet-name>images</servlet-name><url-pattern>/assets/*</url-pattern>
        <url-pattern>/assets/*</url-pattern></servlet-mapping>
    </web-app>"#)])?;
  }
  let replies = run(&jars, &[
    json!({"op":"list_routes","kind":"filter","scope":{"limit":2,"offset":1}}),
    json!({"op":"list_routes","scope":{"offset":30}}),
  ])?;
  let [filters, past] = replies.as_slice() else {
    return Err(DecompError::illegal_state("missing route pages").into());
  };
  assert_eq!(filters["hits"], 4);
  assert_eq!(filters["next_offset"], 3);
  assert_eq!(filters["results"][0]["jar"], 0);
  assert_eq!(filters["results"][0]["path"], "/assets/*");
  assert_eq!(filters["results"][1]["jar"], 1);
  assert_eq!(filters["results"][1]["path"], "");
  assert_eq!(filters["results"][1]["target_resolved"], true);
  assert_eq!(past["hits"], 8);
  assert_eq!(past["results"], json!([]));
  assert!(past["next_offset"].is_null());
  Ok(())
}

const DISPATCH_WEB: &[u8] = include_bytes!("data/search/routes-web.xml");

#[test]
fn match_url_selects_one_servlet_and_orders_filters_before_the_controller() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let war = temp.path().join("catalog.war");
  archive(&war, &[("WEB-INF/web.xml", DISPATCH_WEB), ("WEB-INF/lib/books.jar", BOOKS)])?;
  let commands = [
    json!({"op":"match_url","url":"https://example.org/shop/api/v1/books/4%32;view=page?lang=en#summary","context_path":"/shop","method":"get"}),
    json!({"op":"match_url","url":"/api/v1/books/42","dispatcher":"forward","method":"POST"}),
    json!({"op":"match_url","url":"/api/v1/books/fixed"}),
    json!({"op":"match_url","url":"/api/pages/notes.book"}),
    json!({"op":"match_url","url":"/api/pages"}),
    json!({"op":"match_url","url":"/apix/notes.book"}),
    json!({"op":"match_url","url":"/API/v1/books/42"}),
    json!({"op":"match_url","url":"/api/v1/books/42","method":"HEAD"}),
  ];
  let replies = run(&[war], &commands)?;
  let [get, forward, exact, prefix, bare, extension, fallback, head] = replies.as_slice() else {
    return Err(DecompError::illegal_state("missing matched URL replies").into());
  };
  assert_eq!(get["path"], "/api/v1/books/42");
  assert_eq!(get["dispatcher"], "REQUEST");
  assert_eq!(get["hits"], 1, "{get}");
  let app = &get["results"][0];
  assert_eq!(app["filter_order_known"], true);
  let filters = app["filters"].as_array().ok_or_else(|| DecompError::illegal_state("missing filter chain"))?;
  assert_eq!(filters.len(), 3, "{app}");
  for ((i, hit), (name, mapping)) in filters.iter().enumerate().zip([("zeta", 2), ("alpha", 3), ("named", 1)]) {
    assert_eq!(hit["order"], i + 1);
    assert_eq!(hit["registration"], name);
    assert_eq!(hit["mapping_order"], mapping);
  }
  assert_eq!(app["servlets"][0]["registration"], "mvc");
  assert_eq!(app["controllers"][0]["path"], "/v1/books/{id}");
  assert_eq!(app["controllers"][0]["owner"], "books/BookRoutes");
  assert_eq!(app["controllers"][0]["descriptor"], "(J)Ljava/lang/String;");
  assert_eq!(app["controllers"][0]["entry"], "WEB-INF/lib/books.jar!/books/BookRoutes.class");
  assert_eq!(forward["results"][0]["filters"][0]["registration"], "forward");
  assert!(forward["results"][0]["filters"][1].is_null());
  assert_eq!(forward["results"][0]["controllers"], json!([]));
  assert_eq!(exact["results"][0]["servlets"][0]["registration"], "book");
  assert_eq!(exact["results"][0]["controllers"], json!([]));
  assert!(exact["results"][0]["filters"][2].is_null());
  assert_eq!(prefix["results"][0]["servlets"][0]["registration"], "pages");
  assert_eq!(bare["results"][0]["servlets"][0]["registration"], "pages");
  assert_eq!(extension["results"][0]["servlets"][0]["registration"], "files");
  assert_eq!(extension["results"][0]["filters"][0]["registration"], "alpha");
  assert_eq!(fallback["results"][0]["servlets"][0]["registration"], "fallback");
  assert_eq!(head["results"][0]["controllers"][0]["name"], "get");
  Ok(())
}

#[test]
fn match_url_prefers_literal_routes_and_honors_regex_and_path_boundaries() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let jar = temp.path().join("templates.jar");
  archive(&jar, &[
    ("spring-routes.xml", br#"<beans>
      <bean id="numbers" class="books.Number"/>
      <bean class="org.springframework.web.servlet.handler.SimpleUrlHandlerMapping">
        <property name="urlMap"><map><entry key="/books/{id:\d{2,4}}" value-ref="numbers"/></map></property>
      </bean>
      <bean name="/books/42" class="books.Literal"/>
      <bean name="/books/*" class="books.One"/>
      <bean name="/books/**" class="books.Many"/>
      <bean name="/download/{file}.txt" class="books.Text"/>
      <bean name="/reports/{*name}" class="books.Report"/>
    </beans>"#),
    ("conf/routes", b"GET /users/:id controllers.Users.view(id: Long)\n"),
  ])?;
  let commands = ["/books/42", "/books/234", "/books/a", "/books/1/2", "/books", "/bookshelf/42",
    "/download/readme.txt", "/reports/a/b", "/users/1", "/users/1/extra"]
    .map(|url| json!({"op":"match_url","url":url}));
  let replies = run(&[jar], &commands)?;
  for (reply, name) in replies.iter().zip(["Literal", "Number", "One", "Many", "Many", "", "Text", "Report", "Users", ""]) {
    if name.is_empty() {
      assert_eq!(reply["hits"], 0, "{reply}");
    } else {
      let handlers = &reply["results"][0]["controllers"];
      assert!(handlers[0]["owner"].as_str().is_some_and(|owner| owner.ends_with(name)), "{reply}");
      assert!(handlers[1].is_null(), "{reply}");
    }
  }
  Ok(())
}

#[test]
fn match_url_handles_annotated_servlets_and_conventional_action_extensions() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let jar = temp.path().join("books.jar");
  fs::write(&jar, BOOKS)?;
  let replies = run(&[jar], &[
    json!({"op":"match_url","url":"/read","dispatcher":"async"}),
    json!({"op":"match_url","url":"/read","dispatcher":"ERROR"}),
    json!({"op":"match_url","url":"/library/open.action"}),
    json!({"op":"match_url","url":"/v2/save"}),
    json!({"op":"match_url","url":"/v2/save","method":"GET"}),
    json!({"op":"match_url","url":"/catalog/3","method":"GET"}),
  ])?;
  let [read, error, action, save, wrong_verb, rest] = replies.as_slice() else {
    return Err(DecompError::illegal_state("missing URL results").into());
  };
  let app = &read["results"][0];
  assert_eq!(app["servlets"][0]["entry"], "books/BookServlet.class");
  assert_eq!(app["filters"][0]["target_servlet"], "books.BookServlet");
  assert_eq!(app["filters"][0]["order"], 1);
  assert_eq!(error["results"][0]["filters"], json!([]));
  assert_eq!(action["results"][0]["controllers"][0]["name"], "index");
  assert_eq!(save["results"][0]["controllers"][0]["http_method"], "POST");
  assert_eq!(save["results"][0]["controllers"][1]["http_method"], "PUT");
  assert_eq!(wrong_verb["hits"], 0);
  assert_eq!(rest["results"][0]["controllers"][0]["framework"], "jaxrs");
  Ok(())
}

#[test]
fn match_url_groups_exploded_libraries_and_preserves_uncertain_fragment_order() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let web = temp.path().join("first/WEB-INF");
  fs::create_dir_all(web.join("lib"))?;
  fs::create_dir_all(web.join("classes"))?;
  fs::write(web.join("web.xml"), DISPATCH_WEB)?;
  fs::write(web.join("lib/books.jar"), BOOKS)?;
  archive(&web.join("lib/fragment.jar"), &[("META-INF/web-fragment.xml", br#"<web-fragment>
    <filter-mapping><filter-name>other</filter-name><url-pattern>/*</url-pattern></filter-mapping>
    <filter-mapping><filter-name>byName</filter-name><servlet-name>mvc</servlet-name></filter-mapping>
  </web-fragment>"#)])?;
  archive(&temp.path().join("second.war"), &[("WEB-INF/web.xml", WEB_XML)])?;
  let replies = run(&[], &[
    json!({"op":"add","path":temp.path(),"jobs":4}),
    json!({"op":"match_url","url":"/api/v2/books/1"}),
    json!({"op":"match_url","url":"/books/1","dispatcher":"FORWARD"}),
    json!({"op":"match_url","url":"/books/1","dispatcher":"FORWARD","jar":0}),
  ])?;
  let [_, combined, split, scoped] = replies.as_slice() else {
    return Err(DecompError::illegal_state("missing exploded route matches").into());
  };
  assert_eq!(combined["hits"], 1, "{combined}");
  let first = &combined["results"][0];
  assert_eq!(first["filter_order_known"], false, "{first}");
  assert_eq!(first["controllers"][0]["owner"], "books/BookRoutes");
  assert_ne!(first["controllers"][0]["jar"], first["servlets"][0]["jar"]);
  let filters = first["filters"].as_array().ok_or_else(|| DecompError::illegal_state("missing merged filters"))?;
  assert!(filters.iter().all(|hit| hit["order"].is_null()));
  assert!(filters.iter().any(|hit| hit["registration"] == "byName" && hit["target_resolved"] == true));
  assert_eq!(split["hits"], 2, "{split}");
  assert_eq!(split["results"][1]["filters"][0]["registration"], "pages");
  assert_eq!(scoped["hits"], 1);
  assert_eq!(scoped["results"][0], split["results"][0]);
  Ok(())
}
