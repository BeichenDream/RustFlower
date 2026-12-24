use super::{archive, run};
use serde_json::json;
use std::fs;
use rustflower::search::Result;
use rustflower::DecompError;

const MVC: &[u8] = include_bytes!("../data/search/book-mvc.jar");

#[test]
fn mvc_interceptor_patterns_are_scoped_to_one_registration() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let jar = tmp.path().join("mvc.jar");
  fs::write(&jar, MVC)?;
  let responses = run(&[jar], &[
    json!({"op":"list_routes","kind":"interceptor","framework":"spring-mvc"}),
    json!({"op":"list_routes","kind":"interceptor","path":"shelf","class_name":"mvc.Books"}),
    json!({"op":"list_routes","path":"/unused"}),
    json!({"op":"match_url","url":"/books/13/page"}),
    json!({"op":"match_url","url":"/dynamic"}),
    json!({"op":"match_url","url":"/books/42","method":"POST"}),
  ])?;
  let [all, shelf, unused, page, dynamic, post] = responses.as_slice() else {
    return Err(DecompError::illegal_state("unexpected response count").into());
  };
  assert_eq!(all["hits"], 9, "{all}");
  assert_eq!(shelf["hits"], 1, "{shelf}");
  let books = &shelf["results"][0];
  assert_eq!(books["include_patterns"], json!(["/books/**", "/shelf/**", "/books/{id}"]));
  assert_eq!(books["exclude_patterns"], json!(["/books/index", "/shelf/skip", "/books/omit"]));
  assert_eq!(books["spring_order"], -10);
  assert_eq!(books["registration_order"], 1);
  assert_eq!(books["source"], "mvc/BookMvc.class");
  assert_eq!(books["entry"], "mvc/Books.class");
  assert_eq!(unused["hits"], 0);
  let app = &page["results"][0];
  assert_eq!(app["controllers"][0]["owner"], "mvc/BookController");
  assert_eq!(app["interceptors"][4]["entry"], "mvc/Pages.class", "{app}");
  assert_eq!(app["conditional_interceptors"][0]["owner"], "mvc/Preview");
  let app = &dynamic["results"][0];
  assert_eq!(app["interceptor_order_known"], false);
  assert!(app["interceptors"].as_array().is_some_and(|v| v.len() == 3 && v.iter().all(|r| r["order"].is_null())));
  assert_eq!(app["interceptors"][2]["order_source"], "unknown");
  assert_eq!(post["results"][0]["interceptors"], json!([]));
  Ok(())
}

#[test]
fn mvc_interceptors_follow_dispatcher_relative_paths_and_stable_registration_order() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let war = tmp.path().join("catalog.war");
  let xml = br#"<web-app>
    <servlet><servlet-name>mvc</servlet-name><servlet-class>org.springframework.web.servlet.DispatcherServlet</servlet-class></servlet>
    <servlet-mapping><servlet-name>mvc</servlet-name><url-pattern>/api/*</url-pattern></servlet-mapping>
    <servlet><servlet-name>other</servlet-name><servlet-class>mvc.OtherServlet</servlet-class></servlet>
    <servlet-mapping><servlet-name>other</servlet-name><url-pattern>/api/books/raw</url-pattern></servlet-mapping>
    <filter><filter-name>trace</filter-name><filter-class>mvc.TraceFilter</filter-class></filter>
    <filter-mapping><filter-name>trace</filter-name><url-pattern>/api/*</url-pattern></filter-mapping>
  </web-app>"#;
  archive(&war, &[("WEB-INF/lib/book-mvc.jar", MVC), ("WEB-INF/web.xml", xml)])?;
  // Observed with Spring MVC 6.1.13 MockMvc using the fixture's configurers.
  let cases: &[(&str, &[&str])] = &[
    ("/books/42", &["First", "Books", "Locale", "Zeta", "Alpha", "Books"]),
    ("/books/index", &["First", "Locale", "Zeta", "Alpha"]),
    ("/books/omit", &["First", "Locale", "Zeta", "Alpha"]),
    ("/books/13/page", &["Books", "Locale", "Zeta", "Alpha", "Pages"]),
    ("/shelf/skip", &["First", "Zeta", "Alpha"]),
    ("/shelf/1", &["First", "Books", "Zeta", "Alpha"]),
    ("/shelf", &["Books", "Zeta", "Alpha"]),
    ("/other", &["Alpha"]),
  ];
  let mut requests: Vec<_> = cases.iter().map(|(path, _)| {
    json!({"op":"match_url","url":format!("https://example.org/shop/api{path}?view=pages"),"context_path":"/shop","method":"GET"})
  }).collect();
  requests.push(json!({"op":"match_url","url":"/api/books/raw"}));
  requests.push(json!({"op":"match_url","url":"/books/42"}));
  let replies = run(&[war], &requests)?;
  for (reply, (path, expected)) in replies.iter().zip(cases) {
    let app = &reply["results"][0];
    assert_eq!(app["servlets"][0]["registration"], "mvc");
    assert_eq!(app["filters"][0]["registration"], "trace");
    assert_eq!(app["interceptor_order_known"], true, "{app}");
    let steps = app["interceptors"].as_array().ok_or_else(|| DecompError::illegal_state("missing interceptors"))?;
    assert_eq!(steps.len(), expected.len(), "{path} {app}");
    for (i, (step, owner)) in steps.iter().zip(*expected).enumerate() {
      assert_eq!(step["order"], i + 1);
      assert_eq!(step["entry"], format!("WEB-INF/lib/book-mvc.jar!/mvc/{owner}.class"), "{path} {app}");
    }
  }
  let steps = &replies[0]["results"][0]["interceptors"];
  assert_eq!(steps[0]["spring_order"], -30000);
  assert_eq!(steps[2]["spring_order"], 0);
  assert_eq!(steps[2]["order_source"], "default");
  assert_eq!(steps[5]["spring_order"], 100000);
  assert_ne!(steps[1]["registration"], steps[5]["registration"]);
  let raw = &replies[cases.len()]["results"][0];
  assert_eq!(raw["servlets"][0]["registration"], "other");
  assert_eq!(raw["interceptors"], json!([]));
  assert!(raw["conditional_interceptors"].is_null());
  assert_eq!(replies[cases.len() + 1]["hits"], 0);
  Ok(())
}
