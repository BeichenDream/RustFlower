use super::{archive, run};
use serde_json::json;
use rustflower::search::Result;
use rustflower::DecompError;

const JAVA: &[u8] = include_bytes!("../data/search/book-mvc.jar");
const XML: &[u8] = include_bytes!("../data/search/catalog-web.xml");
const SHARED: &[u8] = include_bytes!("../data/search/mvc-shared.xml");

#[test]
fn mvc_xml_resolves_java_factory_refs_and_keeps_unknown_bindings_conditional() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let app = tmp.path().join("catalog.war");
  let xml = br#"<beans xmlns:cfg="http://www.springframework.org/schema/mvc" xmlns:other="urn:other">
    <cfg:interceptors>
      <cfg:interceptor><cfg:mapping path="/other"/><ref bean="pages"/></cfg:interceptor>
      <ref bean="cycle"/>
    </cfg:interceptors>
    <alias name="loop" alias="cycle"/><alias name="cycle" alias="loop"/>
    <cfg:interceptors path-matcher="custom"><bean class="mvc.Custom"/></cfg:interceptors>
    <other:interceptors><bean class="mvc.Ignored"/></other:interceptors>
  </beans>"#;
  archive(&app, &[("WEB-INF/dispatch.xml", xml), ("WEB-INF/lib/controllers.jar", JAVA)])?;
  let replies = run(&[app], &[json!({"op":"match_url","url":"/other"})])?;
  let app = &replies[0]["results"][0];
  assert_eq!(app["interceptors"][0]["owner"], "mvc/Pages", "{app}");
  assert_eq!(app["interceptors"][0]["entry"], "WEB-INF/lib/controllers.jar!/mvc/Pages.class");
  assert_eq!(app["interceptors"][1]["owner"], "mvc/Alpha");
  assert_eq!(app["interceptors"].as_array().map(Vec::len), Some(2));
  assert_eq!(app["conditional_interceptors"].as_array().map(Vec::len), Some(2));
  Ok(())
}

#[test]
fn mvc_xml_and_java_match_mockmvc_including_duplicate_registrations() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let war = tmp.path().join("books.war");
  archive(&war, &[
    ("WEB-INF/web.xml", include_bytes!("../data/search/routes-web.xml")),
    ("WEB-INF/lib/book-mvc.jar", JAVA),
    // The imported file comes first on disk, but loads in the middle of catalog-web.xml.
    ("WEB-INF/classes/mvc-shared.xml", SHARED),
    ("WEB-INF/classes/catalog-web.xml", XML),
  ])?;
  // Spring MVC 6.1.13, @ImportResource("classpath:/catalog-web.xml") with BookMvc.
  let cases = [
    ("/books/42", "Zeta,Late,Zeta,Books,Alpha,First,Books,Locale,Zeta,Alpha,Books"),
    ("/books/index", "Zeta,Books,Alpha,First,Locale,Zeta,Alpha"),
    ("/books/omit", "Zeta,Late,Alpha,First,Locale,Zeta,Alpha"),
    ("/books/13/page", "Zeta,Late,Books,Alpha,Books,Locale,Zeta,Alpha,Pages"),
    ("/shelf/skip", "Zeta,First,Alpha,First,Zeta,Alpha"),
    ("/shelf/1", "Zeta,Late,First,Books,Alpha,First,Books,Zeta,Alpha"),
    ("/shelf", "Zeta,Late,First,Books,Alpha,Books,Zeta,Alpha"),
    ("/other", "Zeta,Alpha,Alpha"),
  ];
  let mut requests: Vec<_> = cases.iter().map(|(path, _)| {
    json!({"op":"match_url","url":format!("/shop/api{path}?view=pages"),"context_path":"/shop","method":"GET"})
  }).collect();
  requests.push(json!({"op":"match_url","url":"/api/dynamic"}));
  requests.push(json!({"op":"list_routes","kind":"interceptor","framework":"spring-mvc"}));
  let replies = run(&[war], &requests)?;
  for ((path, expected), reply) in cases.iter().zip(&replies) {
    let app = &reply["results"][0];
    assert_eq!(app["interceptor_order_known"], true, "{path} {reply}");
    let steps = app["interceptors"].as_array().ok_or_else(|| DecompError::illegal_state("missing interceptor chain"))?;
    assert_eq!(steps.len(), expected.split(',').count(), "{path} {reply}");
    for (i, (step, name)) in steps.iter().zip(expected.split(',')).enumerate() {
      assert_eq!(step["owner"], format!("mvc/{name}"), "{path} {reply}");
      assert_eq!(step["order"], i + 1);
    }
  }
  let steps = &replies[0]["results"][0]["interceptors"];
  assert_eq!(steps[0]["registration"], "shared");
  assert_eq!(steps[0]["order_source"], "xml");
  assert!(steps[0]["spring_order"].is_null() && steps[0]["configurer_order"].is_null());
  assert_eq!(steps[1]["exclude_patterns"], json!(["/books/index","/shelf/skip"]));
  assert_eq!(steps[2]["registration"], "shared");
  assert_eq!(steps[3]["registration"], "bookDelegate");
  assert_eq!(steps[3]["registration_order"], 5);
  assert_eq!(steps[3]["exclude_patterns"], json!(["/books/omit","/shelf/skip"]));
  assert_eq!(steps[5]["spring_order"], -30000);
  let imported = &replies[5]["results"][0]["interceptors"][2];
  assert_eq!(imported["source"], "WEB-INF/classes/mvc-shared.xml");
  assert_eq!(imported["xml_root"], "WEB-INF/classes/catalog-web.xml");
  assert_eq!(imported["registration_order"], 4);
  let dynamic = &replies[cases.len()]["results"][0];
  assert_eq!(dynamic["interceptor_order_known"], false);
  assert_eq!(dynamic["interceptors"][1]["order"], 2);
  assert!(dynamic["interceptors"][2]["order"].is_null());
  assert_eq!(replies[cases.len()+1]["hits"], 15);
  Ok(())
}

#[test]
fn mvc_xml_keeps_independent_roots_uncertain_until_context_order_is_known() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let first = br#"<beans xmlns:m="http://www.springframework.org/schema/mvc">
    <m:interceptors><ref bean="page"/><ref bean="page"/><ref bean="missing"/></m:interceptors>
    <bean name="main,page" class="mvc.Pages"/>
    <beans profile="test"><m:interceptors><bean class="mvc.TestOnly"/></m:interceptors></beans>
  </beans>"#;
  let second = br#"<beans>
    <bean class="org.springframework.web.servlet.handler.MappedInterceptor">
      <constructor-arg><null/></constructor-arg>
      <constructor-arg value="/books/index,/books/omit"/>
      <constructor-arg><ref bean="abc"/></constructor-arg>
    </bean>
    <bean id="abc" class="mvc.Books"/>
  </beans>"#;
  let servlet = br#"<web-app><servlet><servlet-name>mvc</servlet-name>
    <servlet-class>org.springframework.web.servlet.DispatcherServlet</servlet-class>
    <init-param><param-name>contextConfigLocation</param-name><param-value>/WEB-INF/b.xml /WEB-INF/a.xml</param-value></init-param>
    </servlet><servlet-mapping><servlet-name>mvc</servlet-name><url-pattern>/</url-pattern></servlet-mapping></web-app>"#;
  for ordered in [false, true] {
    let path = tmp.path().join(format!("{ordered}.war"));
    let mut files = vec![("WEB-INF/a.xml", first.as_slice()), ("WEB-INF/b.xml", second.as_slice()), ("WEB-INF/lib/mvc.jar", JAVA)];
    if ordered { files.push(("WEB-INF/web.xml", servlet)); }
    archive(&path, &files)?;
    let replies = run(&[path], &[
      json!({"op":"match_url","url":"/other"}),
      json!({"op":"match_url","url":"/books/index"}),
    ])?;
    let app = &replies[0]["results"][0];
    assert_eq!(app["interceptor_order_known"], ordered, "{app}");
    let steps = &app["interceptors"];
    if ordered {
      assert_eq!(steps[0]["owner"], "mvc/Books");
      assert_eq!(steps[2]["order"], 3);
    } else {
      assert!(steps[0]["order"].is_null() && steps[2]["order"].is_null());
    }
    assert_eq!(steps[3]["owner"], "mvc/Alpha");
    assert_eq!(steps[3]["order"], 4);
    assert_eq!(app["conditional_interceptors"].as_array().map(Vec::len), Some(2));
    let index = &replies[1]["results"][0];
    assert_eq!(index["interceptor_order_known"], true);
    assert_eq!(index["interceptors"][0]["owner"], "mvc/Pages");
    assert_eq!(index["interceptors"][1]["owner"], "mvc/Pages");
  }
  Ok(())
}
