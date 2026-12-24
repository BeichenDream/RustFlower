//! Additional JVM framework declarations. Match fully qualified annotation
//! names so client-side or unrelated @Get and @Path types are not indexed.
use std::borrow::Cow;

use smallvec::smallvec;

use super::{annotations, emit_paths, join_path, nested, one, paths, values, verb, Annotation, Attributes, Result, Route, Values};
use crate::code::code_constants::{ACC_ABSTRACT, ACC_PUBLIC, ACC_STATIC};
use crate::structs::struct_class::StructMethod;

const ARMERIA: &str = "com/linecorp/armeria/server/annotation/";
const QUARKUS: &str = "io/quarkus/vertx/web/";
const NUTZ: &str = "org/nutz/mvc/annotation/";
const SOLON: &str = "org/noear/solon/annotation/";
const VAADIN: &str = "com/vaadin/flow/router/";
const EXCHANGE: &str = "org/springframework/web/service/annotation/";

fn jooby(name: &str) -> Option<&str> {
  name.strip_prefix("io/jooby/annotation/").or_else(|| name.strip_prefix("org/jooby/mvc/"))
}

pub(super) fn recognized(name: &str) -> bool {
  name.starts_with(ARMERIA) || name.starts_with(QUARKUS) || name.starts_with(NUTZ) || name.starts_with(SOLON)
    || name.starts_with(VAADIN) || name.starts_with(EXCHANGE) || jooby(name).is_some()
    || matches!(name, "com/jfinal/core/Path" | "com/jfinal/core/ActionKey")
}

#[derive(Default)]
pub(super) struct Mappings<'a> {
  armeria: &'a str,
  quarkus: &'a str,
  jooby: Values<'a>,
  nutz: Values<'a>,
  nutz_default: Option<String>,
  solon: &'a str,
  solon_verbs: Values<'static>,
  jfinal: Option<&'a str>,
  spring_controller: bool,
  exchange: &'a str,
}

fn bases<'a>(values: &'a [&'a str]) -> &'a [&'a str] {
  if values.is_empty() { &[""] } else { values }
}

fn verbs_in(attrs: &Attributes, prefix: &str) -> Values<'static> {
  annotations(attrs).filter_map(|a| a.class_name.strip_prefix(prefix).and_then(verb)).collect()
}

fn solon_methods(a: &Annotation) -> Values<'static> {
  values(a, &["method"]).into_iter().filter_map(verb).collect()
}

fn mapped<'a>(attrs: &'a Attributes, name: &str) -> Values<'a> {
  annotations(attrs).filter(|a| a.class_name == name).flat_map(|a| values(a, &["value"])).collect()
}

fn armeria_path<'a>(base: &str, path: &'a str) -> Cow<'a, str> {
  if let Some(prefix) = path.strip_prefix("prefix:") {
    return join_path(base, &join_path(prefix, "**")).into();
  }
  if path.starts_with("regex:") {
    return Cow::Borrowed(path);
  }
  let path = path.strip_prefix("glob:").or_else(|| path.strip_prefix("exact:")).unwrap_or(path);
  join_path(base, path).into()
}

impl<'a> Mappings<'a> {
  pub(super) fn class_annotation(
    &mut self, a: &'a Annotation, base: Route<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>,
  ) -> Result<()> {
    let mapping = a.class_name.as_str();
    match mapping {
      "io/quarkus/vertx/web/RouteBase" => self.quarkus = one(a, "path"),
      "com/linecorp/armeria/server/annotation/PathPrefix" => self.armeria = one(a, "value"),
      "io/jooby/annotation/Path" | "org/jooby/mvc/Path" => self.jooby = paths(a),
      "org/noear/solon/annotation/Mapping" => {
        self.solon = paths(a).first().copied().unwrap_or_default();
        self.solon_verbs = solon_methods(a);
      }
      "org/nutz/mvc/annotation/At" => {
        self.nutz = values(a, &["value"]);
        if self.nutz.is_empty() {
          self.nutz_default = base.owner.rsplit('/').next().map(str::to_lowercase);
        }
      }
      "com/jfinal/core/Path" => self.jfinal = Some(one(a, "value")),
      "org/springframework/stereotype/Controller" | "org/springframework/web/bind/annotation/RestController" => self.spring_controller = true,
      "org/springframework/web/service/annotation/HttpExchange" => {
        self.exchange = values(a, &["value", "url"]).first().copied().unwrap_or_default();
      }
      "com/vaadin/flow/router/Route" | "com/vaadin/flow/router/RouteAlias" => {
        let value = one(a, "value");
        let default;
        let value = if mapping.ends_with("/Route") && !a.par_names.iter().any(|name| name == "value") {
          let class = base.owner.rsplit('/').next().unwrap_or_default();
          default = match class {
            "MainView" | "Main" => String::new(),
            _ => class.strip_suffix("View").unwrap_or(class).to_lowercase(),
          };
          default.as_str()
        } else { value };
        emit(Route { framework: "vaadin", kind: "view", path: &join_path("", value), http_method: "GET", mapping, ..base })?;
      }
      "com/vaadin/flow/router/RouteAlias$Container" | "com/vaadin/flow/router/RouteAliases" => {
        for alias in nested(a) {
          emit(Route { framework: "vaadin", kind: "view", path: &join_path("", one(alias, "value")), http_method: "GET", mapping, ..base })?;
        }
      }
      _ => {}
    }
    Ok(())
  }

  pub(super) fn convention(
    &self, method: &StructMethod, route: Route<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>,
  ) -> Result<()> {
    if self.jfinal.is_none() && !annotations(&method.attributes).any(|a| a.class_name == "com/jfinal/core/ActionKey") {
      return Ok(());
    }
    if method.access_flags & (ACC_PUBLIC | ACC_STATIC | ACC_ABSTRACT) != ACC_PUBLIC || !method.descriptor.ends_with(")V")
      || route.name.starts_with('<')
    {
      return Ok(());
    }
    let mut action = None;
    for a in annotations(&method.attributes) {
      match a.class_name.as_str() {
        "com/jfinal/core/NotAction" => return Ok(()),
        "com/jfinal/core/ActionKey" => action = Some(one(a, "value")),
        _ => {}
      }
    }
    let (path, mapping) = match action {
      Some(key) => (join_path("", key), "com/jfinal/core/ActionKey"),
      None => (join_path(self.jfinal.unwrap_or_default(), if route.name == "index" { "" } else { route.name }), "com/jfinal/core/Path"),
    };
    emit(Route { framework: "jfinal", kind: "action", path: &path, mapping, ..route })
  }

  pub(super) fn method_annotation(
    &self, a: &Annotation, attrs: &Attributes, route: Route<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>,
  ) -> Result<()> {
    let mapping = a.class_name.as_str();
    if let Some(short) = mapping.strip_prefix(QUARKUS) {
      if matches!(short, "Routes" | "Route$Routes" | "Route$List") {
        for item in nested(a) {
          self.method_annotation(item, attrs, Route { mapping: &item.class_name, ..route }, emit)?;
        }
      } else if short == "Route" {
        let methods = values(a, &["methods"]);
        let regex = one(a, "regex");
        let value = one(a, "path");
        let path = if !regex.is_empty() {
          format!("regex:{regex}")
        } else if value.is_empty() {
          use heck::ToKebabCase;
          join_path(self.quarkus, &route.name.to_kebab_case())
        } else {
          join_path(self.quarkus, value)
        };
        for &http_method in if methods.is_empty() { &["ANY"][..] } else { &methods } {
          emit(Route { framework: "quarkus", path: &path, http_method, ..route })?;
        }
      }
    } else if let Some(short) = mapping.strip_prefix(ARMERIA) {
      if let Some(http_method) = verb(short) {
        let mut routes = values(a, &["value"]);
        if routes.is_empty() {
          routes = mapped(attrs, "com/linecorp/armeria/server/annotation/Path");
          for container in annotations(attrs).filter(|a| a.class_name.ends_with("/Paths") || a.class_name.ends_with("/Path$Container")) {
            routes.extend(nested(container).filter(|p| p.class_name == "com/linecorp/armeria/server/annotation/Path").map(|p| one(p, "value")));
          }
        }
        for &path in bases(&routes) {
          emit(Route { framework: "armeria", path: &armeria_path(self.armeria, path), http_method, ..route })?;
        }
      } else if short.ends_with('s') || short.ends_with("$Container") {
        for item in nested(a).filter(|a| a.class_name.strip_prefix(ARMERIA).and_then(verb).is_some()) {
          self.method_annotation(item, attrs, Route { mapping: &item.class_name, ..route }, emit)?;
        }
      }
    } else if let Some(http_method) = jooby(mapping).and_then(verb) {
      let mut relative = values(a, &["value"]);
      if relative.is_empty() {
        relative = annotations(attrs).filter(|a| jooby(&a.class_name) == Some("Path")).flat_map(|a| values(a, &["value"])).collect();
      }
      emit_paths(Route { framework: "jooby", ..route }, bases(&self.jooby), bases(&relative), &[http_method], emit)?;
    } else if mapping == "org/noear/solon/annotation/Mapping" {
      let mut methods = solon_methods(a);
      if methods.is_empty() { methods = verbs_in(attrs, SOLON); }
      if methods.is_empty() { methods.extend_from_slice(&self.solon_verbs); }
      emit_paths(Route { framework: "solon", ..route }, &[self.solon], &paths(a), &methods, emit)?;
    } else if mapping == "org/nutz/mvc/annotation/At" {
      let default;
      let mut relative = values(a, &["value"]);
      if relative.is_empty() {
        default = route.name.to_lowercase();
        relative.push(&default);
      }
      let fallback = [self.nutz_default.as_deref().unwrap_or_default()];
      let prefixes = if self.nutz.is_empty() { &fallback[..] } else { &self.nutz };
      emit_paths(Route { framework: "nutz", ..route }, prefixes, &relative, &verbs_in(attrs, NUTZ), emit)?;
    } else if let Some(short) = mapping.strip_prefix(EXCHANGE).filter(|_| self.spring_controller) {
      let methods = match short {
        "HttpExchange" => values(a, &["method"]),
        _ => match short.strip_suffix("Exchange").and_then(verb) {
          Some(method) => smallvec![method],
          None => return Ok(()),
        },
      };
      let urls = values(a, &["value", "url"]);
      emit_paths(Route { framework: "spring", ..route }, &[self.exchange], bases(&urls), &methods, emit)?;
    }
    Ok(())
  }
}
