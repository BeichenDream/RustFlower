//! Static route declarations. Built while class metadata and deployment descriptors are open.
mod annotations;
mod code;
mod descriptors;
mod gateway;
mod matching;
mod pattern;

use serde::{Deserialize, Serialize};

use super::scope::Scope;
pub(super) use annotations::{class_routes, route_annotation, BEAN};
pub(super) use code::{code_routes, registration_api};
pub(super) use descriptors::{descriptor_routes, is_descriptor, MAX_DESCRIPTOR_BYTES};
pub(super) use matching::{match_url, MatchUrl, UrlMatches};
#[cfg(feature = "search-cli")]
pub(super) use matching::security::SecurityChain;

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "search-cli", derive(clap::Args))]
#[serde(deny_unknown_fields)]
pub struct ListRoutes {
  /// Case-insensitive literal substring of the declared path. Omit to list all patterns.
  /// Pass a template such as /books/{id} or a fragment such as books. No network requests are made.
  #[cfg_attr(feature = "search-cli", arg(value_name = "PATH"))]
  pub(super) path: Option<String>,
  /// HTTP verb, e.g. GET. Includes ANY mappings, which have no declared HTTP verb restriction.
  /// Pass ANY to restrict the results to these mappings.
  #[cfg_attr(feature = "search-cli", arg(long))]
  pub(super) method: Option<String>,
  /// Exact framework (case insensitive). spring, servlet, struts2 (st2), struts1, jaxrs, websocket, micronaut,
  /// play, quarkus, armeria, jooby, solon, nutz, jfinal, vaadin, javalin, vertx, spark, undertow,
  /// helidon, ratpack, httpserver, cxf, jaxws, gateway or zuul. Spring MVC and WebFlux share the spring label.
  /// Spring Boot servlet and filter registrations use servlet. Use spring-boot to restrict to those registrations.
  /// Use spring-security for SecurityFilterChain beans and their explicit filter registrations.
  #[cfg_attr(feature = "search-cli", arg(long))]
  pub(super) framework: Option<String>,
  /// Exact mapping kind: handler, servlet, filter, interceptor, action, websocket, resource, view, endpoint, proxy or registration.
  /// Use interceptor for Spring MVC addInterceptors, mvc:interceptors and XML MappedInterceptor declarations.
  /// Use security_chain for chain selectors or security_filter for explicitly added filters.
  /// A registration identifies the code that registered a path when the callback could not be determined.
  #[cfg_attr(feature = "search-cli", arg(long))]
  pub(super) kind: Option<String>,
  /// Case-insensitive substring of the declaring Java class. Dotted and slash-separated names are accepted.
  #[cfg_attr(feature = "search-cli", arg(long = "class"))]
  pub(super) class_name: Option<String>,
  /// Filter by input ID, package or application code, or page using limit and offset.
  #[serde(default)]
  #[cfg_attr(feature = "search-cli", command(flatten))]
  pub(super) scope: Scope,
}

fn empty(value: &&str) -> bool {
  value.is_empty()
}

/// Store each pattern list as one pooled string. Request paths never contain NUL.
/// Iteration and JSON serialization borrow the mapped data without allocating a list.
#[derive(Clone, Copy)]
pub(super) struct Patterns<'a>(pub(super) &'a str);

impl<'a> Patterns<'a> {
  fn pack(paths: &[&'a str]) -> std::borrow::Cow<'a, str> {
    match paths {
      [] => "".into(),
      [only] => (*only).into(),
      _ => paths.join("\0").into(),
    }
  }

  pub(super) fn iter(self) -> impl Iterator<Item = &'a str> {
    self.0.split('\0').filter(|s| !s.is_empty())
  }
}

impl Serialize for Patterns<'_> {
  fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(self.iter())
  }
}

impl std::fmt::Debug for Patterns<'_> {
  fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    fmt.debug_list().entries(self.iter()).finish()
  }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(super) struct MvcRegistration<'a> {
  pub include_patterns: Patterns<'a>,
  pub exclude_patterns: Patterns<'a>,
  pub registration_order: u32,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub configurer_order: Option<i32>,
  /// XML root that defines the registration sequence, including static imports.
  #[serde(skip_serializing_if = "empty")]
  pub xml_root: &'a str,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(super) struct SecurityRegistration<'a> {
  pub matcher: &'a str,
  pub matcher_patterns: Patterns<'a>,
  #[serde(skip_serializing_if = "std::ops::Not::not")]
  pub default_web_security: bool,
  #[serde(skip_serializing_if = "empty")]
  pub anchor: &'a str,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub registration_order: Option<u32>,
  // An ordering key from FilterOrderRegistration, never a position in the servlet chain.
  #[serde(skip)]
  pub slot: Option<i32>,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Route<'a> {
  pub path: &'a str,
  pub http_method: &'a str,
  pub framework: &'a str,
  pub kind: &'a str,
  #[serde(skip_serializing_if = "empty")]
  pub owner: &'a str,
  #[serde(skip_serializing_if = "empty")]
  pub name: &'a str,
  #[serde(skip_serializing_if = "empty")]
  pub descriptor: &'a str,
  pub source: &'a str,
  pub mapping: &'a str,
  #[serde(skip_serializing_if = "empty")]
  pub registration: &'a str,
  #[serde(skip_serializing_if = "empty")]
  pub target_servlet: &'a str,
  /// A resolved empty URL pattern means the context root.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub target_resolved: Option<bool>,
  #[serde(skip_serializing_if = "empty")]
  pub dispatchers: &'a str,
  /// One-based filter-mapping position within one descriptor. Annotations have no such order.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub mapping_order: Option<u32>,
  /// Spring's signed ordering key. This differs from the position in a matched chain.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub spring_order: Option<i32>,
  #[serde(skip_serializing_if = "empty")]
  pub order_source: &'a str,
  /// Whether the dynamic mapping follows declarative mappings in its phase.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub match_after: Option<bool>,
  /// Registration depends on an unresolved Spring profile, condition or deployment mode.
  #[serde(skip_serializing_if = "std::ops::Not::not")]
  pub conditional: bool,
  #[serde(flatten)]
  pub(super) interceptor: Option<MvcRegistration<'a>>,
  #[serde(flatten)]
  pub(super) security: Option<SecurityRegistration<'a>>,
}

#[derive(Serialize)]
pub struct RouteHit<'a> {
  pub jar: usize,
  #[serde(flatten)]
  pub route: Route<'a>,
  /// Exact class entry when the definition is in the input containing the mapping.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub entry: Option<&'a str>,
}

#[derive(Serialize)]
pub struct RouteWarning<'a> {
  pub jar: usize,
  pub source: &'a str,
  pub message: &'a str,
}

fn contains(value: &str, part: &str) -> bool {
  if part.is_empty() {
    true
  } else if value.is_ascii() && part.is_ascii() {
    value.as_bytes().windows(part.len()).any(|bytes| bytes.eq_ignore_ascii_case(part.as_bytes()))
  } else {
    value.to_lowercase().contains(&part.to_lowercase())
  }
}

impl ListRoutes {
  pub(super) fn normalize(mut self) -> Self {
    self.class_name = self.class_name.map(super::model::normalize_owner);
    if let Some(framework) = &mut self.framework {
      framework.make_ascii_lowercase();
      match framework.as_str() {
        "st2" | "struts" => *framework = "struts2".into(),
        "jax-rs" => *framework = "jaxrs".into(),
        "vert.x" => *framework = "vertx".into(),
        "spring-mvc" | "spring-webflux" | "webflux" => *framework = "spring".into(),
        "springsecurity" | "security" => *framework = "spring-security".into(),
        "spring-cloud-gateway" => *framework = "gateway".into(),
        "jax-ws" => *framework = "jaxws".into(),
        _ => {}
      }
    }
    self.scope = self.scope.normalize();
    self
  }

  pub(super) fn matches(&self, route: &Route<'_>) -> bool {
    self.framework.as_deref().is_none_or(|framework| match framework {
      "spring-boot" | "springboot" => route.framework == "servlet" && route.mapping.starts_with("org/springframework/"),
      _ => route.framework == framework,
    })
      && self.kind.as_deref().is_none_or(|kind| route.kind.eq_ignore_ascii_case(kind) || matches!((kind, route.kind),
        ("security-chain" | "security-filter-chain" | "security_filter_chain", "security_chain") | ("security-filter", "security_filter")))
      && self.method.as_deref().is_none_or(|method| route.http_method == "ANY" || route.http_method.eq_ignore_ascii_case(method))
      && self.path.as_deref().is_none_or(|part| route.interceptor.map(|mvc| mvc.include_patterns)
        .or_else(|| route.security.map(|s| s.matcher_patterns))
        .map_or_else(|| contains(route.path, part), |patterns| patterns.iter().any(|p| contains(p, part))))
      && self.class_name.as_deref().is_none_or(|part| contains(route.owner, part))
  }
}

/// Join only at the mapping boundary. Preserve trailing slashes, wildcards, placeholders and regexes.
pub(super) fn join_path(base: &str, path: &str) -> String {
  let mut result = String::with_capacity(base.len() + path.len() + 2);
  if !base.is_empty() {
    if !base.starts_with('/') {
      result.push('/');
    }
    result.push_str(base);
  }
  if !path.is_empty() {
    if !result.ends_with('/') {
      result.push('/');
    }
    result.push_str(path.strip_prefix('/').unwrap_or(path));
  }
  if result.is_empty() {
    result.push('/');
  }
  result
}
