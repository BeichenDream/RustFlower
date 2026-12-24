use super::{archive, run};
use std::fs;
use serde_json::{json, Value};
use rustflower::search::Result;
use rustflower::DecompError;

const WEB: &[u8] = include_bytes!("../data/search/web-routes.jar");

#[test]
fn web_routes_resolve_declared_prefixes_composed_annotations_and_code() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let path = tmp.path().join("demo.jar");
  fs::write(&path, WEB)?;
  let cases = [
    ("spring", "/spring/catalog/2", "GET", "get"),
    ("spring", "/local/books", "GET", "books"),
    ("jaxrs", "/rest/books/1", "REPORT", "report"),
    ("jax-rs", "/rest/books", "GET", "all"),
    ("quarkus", "/q/books/3", "GET", "get"),
    ("armeria", "/a/items/4", "POST", "post"),
    ("jooby", "/jooby/list", "GET", "list"),
    ("solon", "/solon/books", "POST", "books"),
    ("nutz", "/nutz/book/1", "GET", "book"),
    ("jfinal", "/jfinal", "GET", "index"),
    ("jfinal", "/jfinal/create", "PUT", "create"),
    ("jfinal", "/lookup", "GET", "search"),
    ("vaadin", "/ui/2", "GET", ""),
    ("vaadin", "/home", "GET", ""),
    ("javalin", "/javalin/1", "GET", "show"),
    ("spark", "/spark/2", "GET", "show"),
    ("vertx", "/vertx/123", "GET", "show"),
    ("vertx", "/numbers/987", "GET", "show"),
    ("vertx", "/replace/6", "PUT", "show"),
    ("spring", "/functional/2", "GET", "show"),
    ("spring", "/reactive/3", "POST", "show"),
    ("undertow", "/undertow/4", "GET", "show"),
    ("jooby", "/jooby/items/5", "PUT", "show"),
    ("helidon", "/helidon/6", "GET", "show"),
    ("httpserver", "/jdk/books/42", "GET", "show"),
    ("ratpack", "/ratpack/42", "GET", "show"),
    ("javalin", "/from-instance", "POST", "register"),
    ("spring", "/store/recent", "GET", "show"),
    ("spark", "/products/popular", "GET", "show"),
    ("javalin", "/admin/catalog", "GET", "show"),
  ];
  let mut queries = vec![json!({"op":"list_routes"})];
  for (_, url, method, _) in cases {
    queries.push(json!({"op":"match_url","url":url,"method":method}));
  }
  for url in ["/client/remote", "/not-a-route", "/jfinal/skip", "/jfinal/search", "/numbers/text", "/books/1", "/undefined",
    "/recent", "/popular", "/catalog"] {
    queries.push(json!({"op":"match_url","url":url}));
  }
  let replies = run(&[path], &queries)?;
  let routes = &replies[0];
  assert!(routes["warnings"].is_null(), "{routes}");
  for ((framework, url, _, name), reply) in cases.iter().zip(&replies[1..]) {
    let row = &reply["results"][0]["controllers"][0];
    assert_eq!(row["framework"], framework.replace('-', ""), "{url} {reply}");
    assert_eq!(row["name"].as_str().unwrap_or_default(), *name, "{url} {reply}");
    if *name == "show" || *name == "register" {
      assert_eq!(row["entry"], "web/WebRoutes.class", "{url}");
      assert_eq!(row["kind"], if *name == "show" { "handler" } else { "registration" });
      assert!(row["registration"].as_str().is_some_and(|v| v.starts_with("web/WebRoutes.") && v.contains('@')));
    }
  }
  for reply in replies.iter().skip(1 + cases.len()) {
    assert_eq!(reply["hits"], 0, "{reply}");
  }
  // Two servlet mappings, two expansions of the servlet-name binding and one URL filter.
  assert_eq!(routes["hits"], cases.len() + 5, "{routes}");
  Ok(())
}

#[test]
fn web_routes_resolve_servlet_context_and_filter_varargs() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let path = tmp.path().join("programmatic.jar");
  fs::write(&path, WEB)?;
  let replies = run(&[path], &[
    json!({"op":"match_url","url":"/direct/index"}),
    json!({"op":"match_url","url":"/item.catalog","dispatcher":"forward"}),
    json!({"op":"match_url","url":"/item.catalog","dispatcher":"include"}),
    json!({"op":"match_url","url":"/assets/styles.css"}),
  ])?;
  for reply in replies.iter().take(2) {
    let result = &reply["results"][0];
    assert_eq!(result["servlets"][0]["owner"], "web/CatalogServlet", "{reply}");
    assert_eq!(result["servlets"][0]["entry"], "web/CatalogServlet.class");
    assert_eq!(result["filters"][0]["target_servlet"], "catalog", "{reply}");
    assert_eq!(result["filters"][0]["owner"], "web/CatalogFilter");
    assert_eq!(result["filters"][0]["dispatchers"], "REQUEST,FORWARD");
  }
  assert_eq!(replies[2]["results"][0]["filters"], json!([]));
  assert_eq!(replies[3]["results"][0]["filters"][0]["registration"], "assets");
  Ok(())
}

#[test]
fn web_routes_gateway_profiles_and_xml_endpoints_have_distinct_origins() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let war = tmp.path().join("application.war");
  archive(&war, &[
    ("WEB-INF/classes/application.yml", br#"
spring:
  cloud:
    gateway:
      routes:
        - id: public-books
          uri: http://destination.invalid
          predicates:
            - Path=/gw/books/{id},/gw/list
            - Method=GET,POST
---
spring.cloud.gateway.server.webflux.routes:
  - id: admin-books
    predicates:
      - name: Path
        args:
          patterns:
            - /staff/**
      - name: Method
        args:
          methods: [PUT]
"#),
    ("WEB-INF/classes/application-test.properties", br#"
spring.cloud.gateway.mvc.routes[0].id=photos
spring.cloud.gateway.mvc.routes[0].predicates[0]=Path=/photos/**
spring.cloud.gateway.mvc.routes[0].predicates[1]=Method=GET
zuul.routes.files.path=/files/**
"#),
    ("WEB-INF/sun-jaxws.xml", br#"<endpoints><endpoint name="news" implementation="demo.NewsService" url-pattern="/soap/news"/></endpoints>"#),
    ("WEB-INF/cxf.xml", br##"<beans xmlns:jaxws="http://cxf.apache.org/jaxws">
      <bean id="bookService" class="demo.BookService"/>
      <jaxws:endpoint id="books" implementor="#bookService" address="/soap/books"/>
      <jaxws:client id="remote" address="https://example.org/remote"/>
    </beans>"##),
    ("WEB-INF/classes/application-bad.yaml", b"spring.cloud.gateway.routes: [invalid"),
  ])?;
  let replies = run(&[war], &[
    json!({"op":"list_routes","framework":"spring-cloud-gateway"}),
    json!({"op":"match_url","url":"/gw/books/7","method":"POST"}),
    json!({"op":"match_url","url":"/gw/books/7","method":"PATCH"}),
    json!({"op":"match_url","url":"/staff/data","method":"PUT"}),
    json!({"op":"match_url","url":"/photos/2020","method":"GET"}),
    json!({"op":"match_url","url":"/files/b"}),
    json!({"op":"match_url","url":"/soap/news"}),
    json!({"op":"match_url","url":"/soap/books"}),
    json!({"op":"match_url","url":"/remote"}),
  ])?;
  let [listed, get, no, put, photos, files, news, books, remote] = replies.as_slice() else {
    return Err(DecompError::illegal_state("missing gateway replies").into());
  };
  assert_eq!(listed["hits"], 6, "{listed}");
  assert_eq!(listed["warnings"][0]["source"], "WEB-INF/classes/application-bad.yaml");
  assert!(!listed.to_string().contains("destination.invalid"));
  assert_eq!(no["hits"], 0);
  assert_eq!(remote["hits"], 0);
  for (reply, id) in [(get, "public-books"), (put, "admin-books"), (photos, "photos"), (files, "files")] {
    let row: &Value = &reply["results"][0]["controllers"][0];
    assert_eq!(row["kind"], "proxy", "{reply}");
    assert_eq!(row["registration"], id);
  }
  assert_eq!(news["results"][0]["controllers"][0]["owner"], "demo/NewsService");
  assert_eq!(books["results"][0]["controllers"][0]["owner"], "demo/BookService");
  Ok(())
}
