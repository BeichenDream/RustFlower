use super::{archive, run};
use std::fs;
use serde_json::{json, Value};
use rustflower::search::Result;
use rustflower::DecompError;

const BOOT: &[u8] = include_bytes!("../data/search/boot-routes.jar");

fn filters(app: &Value) -> Result<&[Value]> {
  app["filters"].as_array().map(Vec::as_slice).ok_or_else(|| DecompError::illegal_state("missing filters").into())
}

#[test]
fn boot_filters_use_spring_order_then_servlet_mapping_phases() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let path = tmp.path().join("books.jar");
  fs::write(&path, BOOT)?;
  let replies = run(&[path], &[
    json!({"op":"match_url","url":"/books/42"}),
    json!({"op":"match_url","url":"/books/special"}),
    json!({"op":"match_url","url":"/books/special","dispatcher":"error"}),
    json!({"op":"match_url","url":"/books/42","dispatcher":"forward"}),
    json!({"op":"match_url","url":"/elsewhere"}),
    json!({"op":"list_routes","framework":"spring-boot","kind":"servlet"}),
    json!({"op":"list_routes","framework":"servlet","kind":"filter"}),
    json!({"op":"match_url","url":"/books/special","dispatcher":"include"}),
  ])?;
  let [books, special, error, forward, other, servlets, all, include] = replies.as_slice() else {
    return Err(DecompError::illegal_state("unexpected response count").into());
  };
  let app = &books["results"][0];
  assert!(books["warnings"].is_null(), "{books}");
  assert_eq!(app["servlets"][0]["registration"], "library", "{app}");
  assert_eq!(app["servlets"][0]["owner"], "books/BookServlet");
  assert_eq!(app["filter_order_known"], true, "{app}");
  let chain = filters(app)?;
  let expected = [
    ("earlyBooks", i32::MIN, "setOrder"), ("catalog", -12, "@Order"), ("middle", 0, "setOrder"),
    ("read", 30, "@Order"), ("last", i32::MAX, "default"), ("afterXml", -40, "setOrder"), ("named", -300, "setOrder"),
  ];
  assert_eq!(chain.len(), expected.len(), "{app}");
  for (i, (hit, (name, order, source))) in chain.iter().zip(expected).enumerate() {
    assert_eq!(hit["registration"], name, "{app}");
    assert_eq!(hit["order"], i + 1);
    assert_eq!(hit["spring_order"], order);
    assert_eq!(hit["order_source"], source);
    assert_eq!(hit["match_after"], name == "afterXml");
  }
  assert_eq!(chain[0]["entry"], "books/InjectedFilter.class");
  assert_eq!(chain[0]["source"], "books/BootRoutes.class");
  assert_eq!(chain[0]["dispatchers"], "REQUEST,FORWARD");
  assert_eq!(chain[6]["target_servlet"], "library");
  assert_eq!(special["results"][0]["servlets"][0]["registration"], "special");
  assert_eq!(filters(&special["results"][0])?.len(), 6);
  assert_eq!(error["results"][0]["filters"][1]["registration"], "byName");
  assert_eq!(filters(&forward["results"][0])?.len(), 2);
  assert_eq!(filters(&other["results"][0])?.len(), 2);
  assert_eq!(servlets["hits"], 4, "{servlets}");
  assert_eq!(app["conditional_filters"][0]["registration"], "previewFilter");
  assert_eq!(app["conditional_filters"][0]["spring_order"], -70);
  assert_eq!(app["conditional_filters"][0]["owner"], "books/BootRoutes");
  assert_eq!(app["conditional_filters"][0]["dispatchers"], "REQUEST,FORWARD,INCLUDE,ERROR,ASYNC");
  assert_eq!(app["conditional_servlets"][0]["registration"], "preview");
  assert_eq!(app["conditional_servlets"][0]["path"], "/*");
  assert_eq!(other["results"][0]["servlets"], json!([]));
  let wrapped = &include["results"][0]["filters"][1];
  assert_eq!(wrapped["owner"], "books/PageFilter", "{include}");
  assert_eq!(wrapped["spring_order"], 100000);
  assert_eq!(wrapped["target_servlet"], "special");
  let rows = all["results"].as_array().ok_or_else(|| DecompError::illegal_state("missing registrations"))?;
  assert!(rows.iter().all(|r| r["path"] != "/discard" && r["registration"] != "disabled"
    && r["registration"] != "mutedFilter" && r["registration"] != "injectedFilter"));
  Ok(())
}

#[test]
fn boot_ties_and_dynamic_order_keep_uncertain_positions_unset() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let path = tmp.path().join("books.jar");
  fs::write(&path, BOOT)?;
  let replies = run(&[path], &[
    json!({"op":"match_url","url":"/tie"}),
    json!({"op":"match_url","url":"/dynamic"}),
  ])?;
  let [tie, dynamic] = replies.as_slice() else { return Err(DecompError::illegal_state("unexpected reply count").into()) };
  let app = &tie["results"][0];
  assert_eq!(app["filter_order_known"], false, "{tie}");
  let chain = filters(app)?;
  assert_eq!(chain.len(), 3);
  assert!(chain[0]["order"].is_null() && chain[1]["order"].is_null());
  assert_eq!(chain[2]["order"], 3);
  let app = &dynamic["results"][0];
  assert_eq!(app["filter_order_known"], false);
  assert!(filters(app)?.iter().all(|f| f["order"].is_null()));
  assert!(filters(app)?.iter().any(|f| f["order_source"] == "unknown" && f["spring_order"].is_null()));
  Ok(())
}

#[test]
fn boot_match_after_brackets_web_xml_filters_in_a_war() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let path = tmp.path().join("books.war");
  let xml = br#"<web-app>
    <filter><filter-name>xml</filter-name><filter-class>books.XmlFilter</filter-class></filter>
    <filter-mapping><filter-name>xml</filter-name><url-pattern>/*</url-pattern></filter-mapping>
  </web-app>"#;
  archive(&path, &[("WEB-INF/lib/books.jar", BOOT), ("WEB-INF/web.xml", xml)])?;
  let replies = run(&[path], &[json!({"op":"match_url","url":"/books/1"})])?;
  let app = &replies[0]["results"][0];
  let chain = filters(app)?;
  assert_eq!(app["filter_order_known"], true, "{app}");
  assert_eq!(chain.len(), 8, "{app}");
  assert_eq!(chain[4]["registration"], "last");
  assert_eq!(chain[5]["registration"], "xml");
  assert_eq!(chain[6]["registration"], "afterXml");
  assert_eq!(chain[7]["registration"], "named");
  assert_eq!(chain[7]["entry"], "WEB-INF/lib/books.jar!/books/BaseFilter.class");
  Ok(())
}
