use super::{archive, run};
use serde_json::{json, Value};
use rustflower::search::Result;
use rustflower::DecompError;

const SECURITY: &[u8] = include_bytes!("../data/search/book-security.jar");

#[test]
fn security_chain_selection_matches_spring_security_6_3_3() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let app = tmp.path().join("books.jar");
  std::fs::write(&app, SECURITY)?;
  // First matching chain from FilterChainProxy.getFilterChains(), limited to
  // explicitly registered catalog.Step instances to exclude runtime defaults.
  let cases = [
    ("GET", "/books/new", "bookChain", "Earlier,Early,Middle,Late"),
    ("GET", "/books/42", "bookChain", "Earlier,Early,Middle,Late"),
    ("GET", "/authors/1", "bookChain", "Earlier,Early,Middle,Late"),
    ("GET", "/obsolete/42", "fallback", "Fallback"),
    ("GET", "/shelf/new", "catalog", "AllBooks"),
    ("GET", "/labels/new", "labels", "Label"),
    ("POST", "/labels/new", "changes", "Early,Late"),
    ("PUT", "/labels/new", "fallback", "Fallback"),
    ("GET", "/other", "fallback", "Fallback"),
  ];
  let mut requests: Vec<_> = cases.iter().map(|(method, path, _, _)| {
    json!({"op":"match_url","method":method,"url":format!("https://example.org/shop{path}?view=list"),"context_path":"/shop"})
  }).collect();
  requests.push(json!({"op":"list_routes","kind":"security_chain","framework":"spring-security"}));
  requests.push(json!({"op":"list_routes","kind":"security_filter","path":"authors","class_name":"catalog.Earlier"}));
  requests.push(json!({"op":"match_url","url":"/books/preview/new","method":"GET"}));
  requests.push(json!({"op":"match_url","url":"/labels/new"}));
  let replies = run(&[app], &requests)?;
  for ((method, path, registration, expected), reply) in cases.iter().zip(&replies) {
    let app = &reply["results"][0];
    let chain = &app["security_chain"];
    assert_eq!(chain["registration"], *registration, "{method} {path} {reply}");
    assert!(app["conditional_security_chains"].is_null());
    assert_eq!(chain["entry"], "catalog/BookSecurity.class");
    assert_eq!(chain["filter_scope"], "explicit");
    let filters = chain["filters"].as_array().ok_or_else(|| DecompError::illegal_state("missing chain filters"))?;
    assert_eq!(filters.len(), expected.split(',').count());
    let tied = *registration == "changes";
    assert_eq!(chain["filter_order_known"], !tied);
    for (i, (filter, owner)) in filters.iter().zip(expected.split(',')).enumerate() {
      assert_eq!(filter["owner"], format!("catalog/{owner}"), "{reply}");
      assert_eq!(filter["entry"], format!("catalog/{owner}.class"));
      assert_eq!(filter["order"], if tied { Value::Null } else { json!(i+1) });
    }
  }
  let chain = &replies[0]["results"][0]["security_chain"];
  assert_eq!(chain["spring_order"], -2);
  assert_eq!(chain["matcher_patterns"], json!(["/books/**", "/authors/**"]));
  assert_eq!(chain["filters"][0]["mapping"], "addFilterBefore");
  assert_eq!(chain["filters"][0]["anchor"], "catalog/Early");
  assert_eq!(chain["filters"][0]["registration_order"], 4);
  assert_eq!(chain["filters"][2]["mapping"], "addFilterAt");
  assert_eq!(chain["filters"][3]["mapping"], "addFilterAfter");
  assert_eq!(replies[2]["results"][0]["security_chain"]["path"], "/authors/**");
  assert_eq!(replies[cases.len()]["hits"], 6);
  assert_eq!(replies[cases.len()+1]["hits"], 1);
  for (i, names) in [(2, &["preview", "bookChain"][..]), (3, &["labels", "changes", "fallback"][..])] {
    let result = &replies[cases.len()+i]["results"][0];
    assert!(result["security_chain"].is_null());
    let options = result["conditional_security_chains"].as_array().ok_or_else(|| DecompError::illegal_state("missing alternatives"))?;
    assert_eq!(options.len(), names.len(), "{result}");
    for (candidate, name) in options.iter().zip(names) { assert_eq!(candidate["registration"], *name); }
  }
  Ok(())
}

#[test]
fn conditional_defaults_tied_chains_and_dynamic_matchers_preserve_uncertainty() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let app = tmp.path().join("conditions.jar");
  archive(&app, &[("catalog/BookConditions.class", include_bytes!("../data/search/BookConditions.class"))])?;
  let replies = run(&[app], &[
    json!({"op":"match_url","url":"/events/1"}),
    json!({"op":"match_url","url":"/events/42"}),
    json!({"op":"match_url","url":"/other"}),
    json!({"op":"list_routes","kind":"security_chain","path":"/events"}),
  ])?;
  let events = &replies[0]["results"][0]["security_chain"];
  assert_eq!(events["registration"], "events", "{replies:?}");
  assert_eq!(events["filters"][0]["owner"], "catalog/Early");
  let tied = &replies[1]["results"][0];
  assert!(tied["security_chain"].is_null());
  assert_eq!(tied["conditional_security_chains"].as_array().map(Vec::len), Some(2));
  let dynamic = &replies[2]["results"][0]["conditional_security_chains"];
  assert_eq!(dynamic.as_array().map(Vec::len), Some(1));
  assert_eq!(dynamic[0]["registration"], "custom");
  assert_eq!(dynamic[0]["matcher"], "dynamic");
  assert_eq!(replies[3]["hits"], 2);
  Ok(())
}

#[test]
fn security_chain_is_nested_inside_the_matching_servlet_proxy() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let app = tmp.path().join("books.war");
  let web = br#"<web-app>
    <filter><filter-name>springSecurityFilterChain</filter-name>
      <filter-class>org.springframework.web.filter.DelegatingFilterProxy</filter-class></filter>
    <filter-mapping><filter-name>springSecurityFilterChain</filter-name><url-pattern>/books/*</url-pattern></filter-mapping>
  </web-app>"#;
  archive(&app, &[("WEB-INF/web.xml", web), ("WEB-INF/lib/security.jar", SECURITY),
    ("WEB-INF/lib/mvc.jar", include_bytes!("../data/search/book-mvc.jar"))])?;
  let replies = run(&[app], &[json!({"op":"match_url","url":"/books/42","method":"GET"}),
    json!({"op":"match_url","url":"/other","method":"GET"})])?;
  let app = &replies[0]["results"][0];
  assert_eq!(app["security_chain"]["proxy_order"], 1, "{app}");
  assert_eq!(app["security_chain"]["filters"][0]["entry"], "WEB-INF/lib/security.jar!/catalog/Earlier.class");
  assert_eq!(app["interceptors"][0]["owner"], "mvc/First");
  assert_eq!(app["controllers"][0]["owner"], "mvc/BookController");
  assert!(replies[1]["results"][0]["security_chain"].is_null());
  Ok(())
}
