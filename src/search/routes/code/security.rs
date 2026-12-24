//! Read a servlet SecurityFilterChain factory as a single registration.
//! AuthorizeHttpRequests.requestMatchers belongs to the selected chain and
//! must never change HttpSecurity.securityMatcher.
use super::super::annotations::{conditional, declared_order, default_web_security};
use super::super::{Patterns, SecurityRegistration};
use super::{boot, LinkConstant, Result, Route, Site, Value};

const HTTP: &str = "org/springframework/security/config/annotation/web/builders/HttpSecurity";
const ANT: &str = "org/springframework/security/web/util/matcher/AntPathRequestMatcher";
const MVC: &str = "org/springframework/security/web/servlet/util/matcher/MvcRequestMatcher";
const MVC_BUILDER: &str = "org/springframework/security/web/servlet/util/matcher/MvcRequestMatcher$Builder";
const PATH_BUILDER: &str = "org/springframework/security/web/servlet/util/matcher/PathPatternRequestMatcher$Builder";

pub(super) fn chain_type(descriptor: &str) -> bool {
  descriptor.ends_with(")Lorg/springframework/security/web/SecurityFilterChain;")
    || descriptor.ends_with(")Lorg/springframework/security/web/DefaultSecurityFilterChain;")
}

pub(super) fn factory(site: &Site<'_>) -> bool {
  site.bean_name.is_some() && chain_type(site.descriptor)
}

#[derive(Clone, Copy)]
struct Selector<'a> {
  matcher: &'static str,
  path: &'a str,
  method: &'a str,
}

impl<'a> Selector<'a> {
  fn new(matcher: &'static str, path: &'a str, method: &'a str) -> Option<Self> {
    literal(path).then_some(Self { matcher, path, method })
  }
}

fn literal(path: &str) -> bool {
  path.starts_with('/') && !path.contains("${") && !path.contains("#{")
}

struct Filter<'a> {
  owner: &'a str,
  mapping: &'a str,
  anchor: &'a str,
}

#[derive(Default)]
pub(super) struct Chain<'a> {
  matchers: Vec<Option<Selector<'a>>>,
  matcher: &'static str,
  method: &'a str,
  patterns: Vec<&'a str>,
  filters: Vec<Filter<'a>>,
  built: bool,
  uncertain: bool,
  returned: bool,
}

impl<'a> Chain<'a> {
  pub(super) fn for_site(site: &Site<'_>) -> Option<Self> {
    factory(site).then(|| Self { matcher: "default", method: "ANY", ..Self::default() })
  }

  pub(super) fn branch(&mut self) {
    self.uncertain = true;
  }

  pub(super) fn finish(&mut self) {
    self.uncertain |= self.returned;
    self.returned = true;
  }

  fn reference(&mut self, selector: Option<Selector<'a>>) -> Value<'a> {
    let id = self.matchers.len();
    self.matchers.push(selector);
    Value::Matcher(id)
  }

  pub(super) fn allocate(&mut self, owner: &str) -> Option<Value<'a>> {
    matches!(owner, ANT | MVC).then(|| self.reference(None))
  }

  fn select(&mut self, name: &'static str, args: &[Value<'a>]) {
    // A subsequent securityMatcher call replaces all previously selected patterns.
    self.patterns.clear();
    self.method = "ANY";
    self.matcher = "dynamic";
    match args {
      [Value::Matcher(id)] => {
        if let Some(Some(s)) = self.matchers.get(*id) {
          self.matcher = s.matcher;
          self.method = s.method;
          self.patterns.push(s.path);
        }
      }
      [Value::Provided("org/springframework/security/web/util/matcher/AnyRequestMatcher")] => {
        self.matcher = "anyRequest";
        self.patterns.push("/**");
      }
      _ if !args.is_empty() && args.iter().all(|v| v.text().is_some_and(literal)) => {
        self.matcher = name;
        self.patterns.extend(args.iter().filter_map(|v| v.text()));
      }
      _ => {}
    }
  }

  pub(super) fn call(
    &mut self, link: &'a LinkConstant, receiver: Value<'a>, args: &[Value<'a>], beans: &boot::Beans<'a>,
  ) -> Option<Value<'a>> {
    let owner = link.class();
    let name = link.elementname.as_str();
    if let Value::Matcher(id) = receiver {
      let selector = self.matchers.get_mut(id)?;
      *selector = match (owner, name, args) {
        (ANT, "<init>", [Value::Text(path)] | [Value::Text(path), Value::Null]) => Selector::new("antMatcher", path, "ANY"),
        (ANT, "<init>", [Value::Text(path), Value::Text(method)]) => Selector::new("antMatcher", path, method),
        (MVC, "<init>", [_, Value::Text(path)]) => Selector::new("mvcMatcher", path, "ANY"),
        (MVC, "setMethod", [Value::Verb(method)]) => selector.map(|s| Selector { method, ..s }),
        _ => None,
      };
      return Some(Value::Unknown);
    }
    if matches!((owner, name), (ANT, "antMatcher") | (MVC_BUILDER, "pattern") | (PATH_BUILDER, "matcher")) {
      let matcher = if owner == MVC_BUILDER { "mvcMatcher" } else if owner == ANT { "antMatcher" } else { "pathPattern" };
      let selector = match args {
        [Value::Text(path)] => Selector::new(matcher, path, "ANY"),
        [Value::Verb(method), Value::Text(path)] => Selector::new(matcher, path, method),
        _ => None,
      };
      return Some(self.reference(selector));
    }
    if owner != HTTP {
      // A helper taking the builder can change the matcher or add filters.
      if args.iter().any(|v| matches!(v, Value::Provided(HTTP))) { self.uncertain = true; }
      return None;
    }
    match name {
      "build" => self.built = true,
      "securityMatcher" | "requestMatcher" => self.select("securityMatcher", args),
      "antMatcher" => self.select("antMatcher", args),
      "mvcMatcher" => self.select("mvcMatcher", args),
      "securityMatchers" | "requestMatchers" | "regexMatcher" => self.select("dynamic", &[]),
      "addFilterBefore" | "addFilterAfter" | "addFilterAt" | "addFilter" => {
        let filter = match args.first() {
          Some(Value::Class(class) | Value::Provided(class)) if !boot::filter_interface(class) => *class,
          Some(Value::FilterFactory(bean)) => beans.provider(bean).map_or("", |(_, class)| class),
          _ => "",
        };
        let anchor = match args.get(1) {
          Some(Value::Class(class)) => *class,
          _ => "",
        };
        self.filters.push(Filter { owner: filter, mapping: name, anchor });
      }
      _ => {}
    }
    Some(boot::returned(link))
  }

  pub(super) fn emit(self, site: &Site<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
    let Some(registration) = site.bean_name else { return Ok(()) };
    let order = declared_order(site.attributes);
    let matcher = if self.uncertain || !self.built || !self.returned { "dynamic" } else { self.matcher };
    let paths = match matcher {
      "default" => &["/**"][..],
      "dynamic" => &[],
      _ => self.patterns.as_slice(),
    };
    let packed = Patterns::pack(paths);
    let default_web_security = default_web_security(site.class, site.attributes);
    let security = SecurityRegistration {
      default_web_security,
      matcher, matcher_patterns: Patterns(&packed), anchor: "", registration_order: None, slot: None,
    };
    let base = Route {
      framework: "spring-security", source: site.source, registration,
      path: paths.first().copied().unwrap_or("<dynamic>"),
      http_method: if matcher == "dynamic" { "ANY" } else { self.method },
      conditional: matcher == "dynamic" || default_web_security || conditional(site.class, Some(site.attributes)),
      ..Route::default()
    };
    emit(Route {
      kind: "security_chain", owner: &site.class.qualified_name, name: site.method, descriptor: site.descriptor,
      mapping: "SecurityFilterChain", spring_order: Some(order.unwrap_or(i32::MAX)),
      order_source: if order.is_some() { "@Order" } else { "default" },
      security: Some(security), ..base
    })?;
    for (index, filter) in self.filters.iter().enumerate() {
      emit(Route {
        kind: "security_filter", owner: filter.owner, mapping: filter.mapping,
        security: Some(SecurityRegistration {
          anchor: filter.anchor, registration_order: Some(u32::try_from(index + 1)?), ..security
        }), ..base
      })?;
    }
    Ok(())
  }
}
