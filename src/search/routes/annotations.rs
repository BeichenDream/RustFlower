mod extensions;

use smallvec::{smallvec, SmallVec};

use crate::code::code_constants::{ACC_ANNOTATION, ACC_BRIDGE, ACC_SYNTHETIC};
use crate::structs::annotation::{Annotation, AnnotationValue};
use crate::structs::attr::Attributes;
use crate::structs::consts::ConstValue;
use crate::structs::struct_class::StructClass;

use super::super::model::Result;
use super::{join_path, Route};

const SPRING: &str = "org/springframework/web/bind/annotation/";
const ORDER: &str = "org/springframework/core/annotation/Order";
const COMPONENT: &str = "org/springframework/stereotype/Component";
pub(in crate::search) const BEAN: &str = "org/springframework/context/annotation/Bean";
const MICRONAUT: &str = "io/micronaut/http/annotation/";
const STRUTS: &str = "org/apache/struts2/convention/annotation/";
type Values<'a> = SmallVec<[&'a str; 2]>;

/// Called by the existing type-use pass. Only inspect methods again on classes
/// that carry at least one relevant annotation.
pub(in crate::search) fn route_annotation(name: &str) -> bool {
  name.starts_with(SPRING) || name.starts_with(STRUTS) || name.starts_with(MICRONAUT) || extensions::recognized(name)
    || matches!(name, "org/springframework/stereotype/Controller" | ORDER | COMPONENT)
    || name.strip_prefix("javax/").or_else(|| name.strip_prefix("jakarta/")).is_some_and(|name| {
      name.starts_with("ws/rs/") || matches!(name, "servlet/annotation/WebServlet" | "servlet/annotation/WebFilter" | "websocket/server/ServerEndpoint")
    })
}

fn annotations(attrs: &Attributes) -> impl Iterator<Item = &Annotation> {
  [true, false].into_iter().filter_map(|visible| attrs.annotations(visible)).flatten()
}

fn elements<'a>(annotation: &'a Annotation, key: &str) -> &'a [AnnotationValue] {
  let Some(id) = annotation.par_names.iter().position(|name| name == key) else { return &[] };
  match annotation.par_values.get(id) {
    Some(AnnotationValue::Array { elements, .. }) => elements,
    Some(value) => std::slice::from_ref(value),
    None => &[],
  }
}

fn values<'a>(annotation: &'a Annotation, keys: &[&str]) -> Values<'a> {
  for key in keys {
    let values: Values<'a> = elements(annotation, key).iter().filter_map(|v| match v {
      AnnotationValue::Const { value, .. } => value.as_str(),
      AnnotationValue::Enum { const_name, .. } => Some(const_name.as_str()),
      _ => None,
    }).collect();
    if !values.is_empty() {
      return values;
    }
  }
  Values::new()
}

fn one<'a>(annotation: &'a Annotation, key: &str) -> &'a str {
  values(annotation, &[key]).first().copied().unwrap_or_default()
}

pub(super) fn bean_name<'a>(attrs: &'a Attributes, method: &'a str) -> Option<&'a str> {
  let bean = annotations(attrs).find(|a| a.class_name == BEAN)?;
  Some(values(bean, &["name", "value"]).first().copied().unwrap_or(method))
}

fn order_value(a: &Annotation) -> i32 {
  match elements(a, "value").first() {
    Some(AnnotationValue::Const { value: ConstValue::Int(n), .. }) => *n,
    _ => i32::MAX,
  }
}

pub(super) fn declared_order(attributes: &Attributes) -> Option<i32> {
  annotations(attributes).find(|a| a.class_name == ORDER).map(order_value)
}

pub(super) fn default_web_security(class: &StructClass, method: &Attributes) -> bool {
  annotations(&class.attributes).chain(annotations(method)).any(|a| {
    a.class_name == "org/springframework/boot/autoconfigure/security/ConditionalOnDefaultWebSecurity"
  })
}

pub(super) fn class_order(class: &StructClass) -> i32 {
  declared_order(&class.attributes).unwrap_or(i32::MAX)
}

pub(super) fn conditional(class: &StructClass, method: Option<&Attributes>) -> bool {
  let owner = class.qualified_name.as_str();
  // Boot imports these configurations selectively. ErrorPageFilterConfiguration
  // is installed by SpringBootServletInitializer for external container deployment.
  owner.strip_prefix("org/springframework/boot/").is_some_and(|path| {
    path.starts_with("autoconfigure/") || path.contains("/autoconfigure/")
      || path == "web/servlet/support/ErrorPageFilterConfiguration"
  }) || annotations(&class.attributes).chain(method.into_iter().flat_map(annotations)).any(|a| {
    let name = a.class_name.as_str();
    matches!(name, "org/springframework/context/annotation/Conditional" | "org/springframework/context/annotation/Profile")
      || name.starts_with("org/springframework/boot/autoconfigure/condition/ConditionalOn")
  })
}

pub(super) fn injection_name(attrs: &Attributes, parameter: usize) -> Option<&str> {
  let qualifier = attrs.parameter_annotations(true).and_then(|list| list.get(parameter))
    .and_then(|list| list.iter().find(|a| a.class_name == "org/springframework/beans/factory/annotation/Qualifier"))
    .map(|a| one(a, "value")).filter(|name| !name.is_empty());
  qualifier.or_else(|| attrs.method_parameters()?.get(parameter)?.name.as_deref())
}

fn component_name(owner: &str) -> String {
  let simple = owner.rsplit('/').next().unwrap_or(owner).replace('$', ".");
  let mut chars = simple.chars();
  let Some(first) = chars.next() else { return simple };
  if first.is_uppercase() && !chars.as_str().chars().next().is_some_and(char::is_uppercase) {
    format!("{}{}", first.to_lowercase(), chars.as_str())
  } else {
    simple
  }
}

fn paths(annotation: &Annotation) -> Values<'_> {
  let paths = values(annotation, &["path", "value", "uris", "uri"]);
  if paths.is_empty() { smallvec![""] } else { paths }
}

fn nested(annotation: &Annotation) -> impl Iterator<Item = &Annotation> {
  elements(annotation, "value").iter().filter_map(|value| match value {
    AnnotationValue::Annotation(inner) => Some(inner),
    _ => None,
  })
}

fn jaxrs(name: &str) -> Option<&str> {
  name.strip_prefix("javax/ws/rs/").or_else(|| name.strip_prefix("jakarta/ws/rs/"))
}

fn verb(name: &str) -> Option<&'static str> {
  match name {
    "Get" | "GET" => Some("GET"),
    "Post" | "POST" => Some("POST"),
    "Put" | "PUT" => Some("PUT"),
    "Delete" | "DELETE" => Some("DELETE"),
    "Patch" | "PATCH" => Some("PATCH"),
    "Options" | "OPTIONS" => Some("OPTIONS"),
    "Head" | "HEAD" => Some("HEAD"),
    "Trace" | "TRACE" => Some("TRACE"),
    "Connect" | "CONNECT" => Some("CONNECT"),
    _ => None,
  }
}

fn emit_paths(
  route: Route<'_>, bases: &[&str], paths: &[&str], methods: &[&str], emit: &mut impl FnMut(Route<'_>) -> Result<()>,
) -> Result<()> {
  let methods = if methods.is_empty() { &["ANY"][..] } else { methods };
  for &base in bases {
    for &path in paths {
      let path = join_path(base, path);
      for &http_method in methods {
        emit(Route { path: &path, http_method, ..route })?;
      }
    }
  }
  Ok(())
}

pub(in crate::search) fn class_routes(class: &StructClass, entry: &str, mut emit: impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
  let base = Route { source: entry, owner: &class.qualified_name, http_method: "ANY", kind: "handler", ..Route::default() };
  if class.access_flags & ACC_ANNOTATION != 0 {
    // Declarations and uses may arrive in either order. These internal records
    // are resolved and removed before the route section is written.
    for a in annotations(&class.attributes) {
      let mapping = a.class_name.as_str();
      if mapping == "org/springframework/web/bind/annotation/RequestMapping" && !class.qualified_name.starts_with(SPRING) {
        let methods = values(a, &["method"]);
        for path in paths(a) {
          for &http_method in if methods.is_empty() { &["ANY"][..] } else { &methods } {
            emit(Route { kind: "annotation", framework: "spring", mapping, http_method, path, ..base })?;
          }
        }
      } else if jaxrs(mapping) == Some("HttpMethod") && jaxrs(&class.qualified_name).is_none() {
        emit(Route { kind: "annotation", framework: "jaxrs", mapping, http_method: one(a, "value"), ..base })?;
      }
    }
    return Ok(());
  }
  let mut spring = smallvec![""];
  let mut controller = false;
  let mut spring_methods = Values::new();
  let mut rest = None;
  let mut micronaut = None;
  let mut namespaces = Values::new();
  let mut client = false;
  let mut extra = extensions::Mappings::default();
  for a in annotations(&class.attributes) {
    let mapping = a.class_name.as_str();
    match mapping {
      ORDER => {
        emit(Route { kind: "spring-order", spring_order: Some(order_value(a)), order_source: "@Order", ..base })?;
      }
      COMPONENT => {
        let name = one(a, "value");
        let default_name;
        let registration = if name.is_empty() {
          default_name = component_name(base.owner);
          &default_name
        } else { name };
        emit(Route { kind: "spring-auto", framework: "servlet", registration, path: "/*", mapping,
          conditional: conditional(class, None), ..base })?;
      }
      "org/springframework/web/bind/annotation/RequestMapping" => {
        controller = true;
        spring = paths(a);
        spring_methods = values(a, &["method"]);
      }
      "org/springframework/cloud/openfeign/FeignClient" | "org/springframework/cloud/netflix/feign/FeignClient" => client = true,
      "javax/ws/rs/Path" | "jakarta/ws/rs/Path" => rest = Some(one(a, "value")),
      "javax/ws/rs/ApplicationPath" | "jakarta/ws/rs/ApplicationPath" => {
        emit(Route { kind: "application", framework: "jaxrs", mapping, path: one(a, "value"), ..base })?;
      }
      "org/springframework/stereotype/Controller" | "org/springframework/web/bind/annotation/RestController" => {
        controller = true;
        extra.class_annotation(a, base, &mut emit)?;
      }
      "io/micronaut/http/annotation/Controller" => micronaut = Some(paths(a)),
      "org/apache/struts2/convention/annotation/Namespace" => namespaces.push(one(a, "value")),
      "org/apache/struts2/convention/annotation/Namespaces" => namespaces.extend(nested(a).map(|ns| one(ns, "value"))),
      "javax/websocket/server/ServerEndpoint" | "jakarta/websocket/server/ServerEndpoint" => {
        emit(Route { framework: "websocket", kind: "websocket", path: one(a, "value"), mapping, ..base })?;
      }
      "javax/servlet/annotation/WebServlet" | "jakarta/servlet/annotation/WebServlet"
      | "javax/servlet/annotation/WebFilter" | "jakarta/servlet/annotation/WebFilter" => {
        let filter = mapping.ends_with("/WebFilter");
        let registration = one(a, if filter { "filterName" } else { "name" });
        let default_name;
        let registration = if registration.is_empty() {
          default_name = class.qualified_name.replace('/', ".");
          default_name.as_str()
        } else {
          registration
        };
        let dispatchers = values(a, &["dispatcherTypes"]).join(",");
        let route = Route {
          framework: "servlet", kind: if filter { "filter" } else { "servlet" },
          registration,
          dispatchers: if filter && dispatchers.is_empty() { "REQUEST" } else { &dispatchers }, mapping, ..base
        };
        for path in values(a, &["urlPatterns", "value"]) {
          emit(Route { path, ..route })?;
        }
        for target_servlet in values(a, &["servletNames"]) {
          emit(Route { target_servlet, ..route })?;
        }
      }
      _ => extra.class_annotation(a, base, &mut emit)?,
    }
  }

  for method in class.get_methods() {
    if method.access_flags & (ACC_BRIDGE | ACC_SYNTHETIC) != 0 {
      continue;
    }
    let route = Route { name: &method.name, descriptor: &method.descriptor, ..base };
    extra.convention(method, route, &mut emit)?;
    let mut rest_path = "";
    let mut rest_verbs = Values::new();
    let mut custom = SmallVec::<[&Annotation; 1]>::new();
    for a in annotations(&method.attributes) {
      let mapping = a.class_name.as_str();
      let handler = Route { mapping, ..route };
      if let Some(short) = mapping.strip_prefix(SPRING).filter(|_| !client) {
        let mut methods = match short {
          "RequestMapping" => values(a, &["method"]),
          "GetMapping" | "PostMapping" | "PutMapping" | "DeleteMapping" | "PatchMapping" => {
            let Some(verb) = short.strip_suffix("Mapping").and_then(verb) else { continue };
            smallvec![verb]
          }
          _ => continue,
        };
        for &verb in &spring_methods {
          if !methods.contains(&verb) {
            methods.push(verb);
          }
        }
        emit_paths(Route { framework: "spring", ..handler }, &spring, &paths(a), &methods, &mut emit)?;
      } else if let Some(short) = jaxrs(mapping) {
        match short {
          "Path" => rest_path = one(a, "value"),
          "GET" | "PUT" | "POST" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS" => rest_verbs.push(short),
          _ => {}
        }
      } else if let Some(short) = mapping.strip_prefix(STRUTS) {
        let actions = (short == "Action").then_some(a).into_iter().chain(nested(a).filter(|_| short == "Actions"));
        for action in actions {
          let name = one(action, "value");
          if name.is_empty() {
            continue;
          }
          let bases = if namespaces.is_empty() || name.starts_with('/') { &[""][..] } else { &namespaces };
          emit_paths(Route { framework: "struts2", kind: "action", ..handler }, bases, &[name], &[], &mut emit)?;
        }
      } else if let (Some(bases), Some(verb)) = (&micronaut, mapping.strip_prefix(MICRONAUT).and_then(verb)) {
        emit_paths(Route { framework: "micronaut", ..handler }, bases, &paths(a), &[verb], &mut emit)?;
      } else if extensions::recognized(mapping) {
        extra.method_annotation(a, &method.attributes, handler, &mut emit)?;
      } else if (controller || rest.is_some()) && !client && !mapping.starts_with("java/") && !mapping.starts_with("kotlin/") {
        custom.push(a);
      }
    }
    if !rest_verbs.is_empty() && (rest.is_some() || !rest_path.is_empty()) {
      emit_paths(Route { framework: "jaxrs", mapping: "@Path", ..route }, &[rest.unwrap_or_default()], &[rest_path], &rest_verbs, &mut emit)?;
    }
    for annotation in custom {
      let pending = Route { kind: "annotation-use", mapping: &annotation.class_name, ..route };
      if controller {
        for &prefix in &spring {
          for path in paths(annotation) {
            emit(Route { framework: "spring", registration: prefix, path, ..pending })?;
          }
        }
      }
      if let Some(prefix) = rest {
        emit(Route { framework: "jaxrs", registration: prefix, path: rest_path, ..pending })?;
      }
    }
  }
  Ok(())
}
