//! Inbound path predicates only. Do not include destination URIs, headers or
//! unrecognized configuration values in the index or parser diagnostics.
use std::collections::BTreeMap;

use serde::Deserialize;
use serde_yaml_ng::Value;

use super::super::model::Result;
use super::Route;
use crate::DecompError;

pub(super) fn selected(name: &str) -> bool {
  let Some((stem, ext)) = name.rsplit_once('.') else { return false };
  matches!(ext, "properties" | "yml" | "yaml") && ["application", "bootstrap", "gateway"].iter().any(|prefix| {
    stem == *prefix || stem.strip_prefix(prefix).is_some_and(|suffix| suffix.starts_with('-'))
  })
}

#[derive(Default)]
struct Predicate {
  name: String,
  args: Vec<String>,
}

#[derive(Default)]
struct Proxy {
  id: String,
  predicates: BTreeMap<String, Predicate>,
}

type Routes = BTreeMap<(&'static str, String), Proxy>;

fn property(routes: &mut Routes, key: &str, value: &str) {
  if let Some(id) = key.strip_prefix("zuul.routes.").and_then(|k| k.strip_suffix(".path")) {
    let proxy = routes.entry(("zuul", id.to_owned())).or_default();
    proxy.id = id.to_owned();
    proxy.predicates.insert(String::new(), Predicate { name: "Path".into(), args: vec![value.to_owned()] });
    return;
  }
  let Some(gateway) = key.strip_prefix("spring.cloud.gateway.") else { return };
  let Some(tail) = ["routes[", "mvc.routes[", "server.webflux.routes[", "server.webmvc.routes["].iter()
    .find_map(|prefix| gateway.strip_prefix(prefix)) else { return };
  let Some((ordinal, field)) = tail.split_once("].") else { return };
  let proxy = routes.entry(("gateway", ordinal.to_owned())).or_default();
  if field == "id" {
    proxy.id = value.to_owned();
    return;
  }
  let Some((index, part)) = field.strip_prefix("predicates[").and_then(|s| s.split_once(']')) else { return };
  let predicate = proxy.predicates.entry(index.to_owned()).or_default();
  if part.is_empty() {
    if let Some((name, args)) = value.split_once('=') {
      predicate.name = name.trim().to_owned();
      if matches!(predicate.name.as_str(), "Path" | "Method") {
        predicate.args.push(args.to_owned());
      }
    }
  } else if part == ".name" {
    predicate.name = value.to_owned();
  } else if part.starts_with(".args.") || part.starts_with(".args[") {
    predicate.args.push(value.to_owned());
  }
}

fn yaml(routes: &mut Routes, key: &mut String, current: &Value) {
  let len = key.len();
  match current {
    Value::Mapping(fields) => {
      for (name, next) in fields {
        let Some(name) = name.as_str() else { continue };
        if len == 0 && !matches!(name.split('.').next(), Some("spring" | "zuul")) {
          continue;
        }
        if len > 0 { key.push('.'); }
        key.push_str(name);
        yaml(routes, key, next);
        key.truncate(len);
      }
    }
    Value::Sequence(items) => {
      for (i, next) in items.iter().enumerate() {
        key.push('[');
        key.push_str(&i.to_string());
        key.push(']');
        yaml(routes, key, next);
        key.truncate(len);
      }
    }
    Value::String(value) => property(routes, key, value),
    _ => {}
  }
}

fn emit_proxies(routes: Routes, base: Route<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
  for ((framework, _), proxy) in routes {
    let mut methods = Vec::new();
    let mut paths = Vec::new();
    for p in proxy.predicates.values() {
      for arg in &p.args {
        match p.name.as_str() {
          "Method" => methods.extend(arg.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_uppercase)),
          "Path" => {
            // Do not split quantifiers such as {id:[0-9]{1,4}}.
            let mut depth = 0usize;
            paths.extend(arg.split(|ch| match ch {
              '{' => { depth += 1; false }
              '}' => { depth = depth.saturating_sub(1); false }
              _ => ch == ',' && depth == 0,
            }).map(str::trim).filter(|part| part.starts_with('/')));
          }
          _ => {}
        }
      }
    }
    if methods.is_empty() { methods.push("ANY".into()); }
    for path in paths {
      for method in &methods {
        emit(Route { framework, path, http_method: method, kind: "proxy", mapping: "Path", registration: &proxy.id, ..base })?;
      }
    }
  }
  Ok(())
}

pub(super) fn read(content: &str, base: Route<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
  if !content.contains("routes") || !(content.contains("gateway") || content.contains("zuul")) {
    return Ok(());
  }
  if base.source.ends_with(".properties") {
    let mut routes = Routes::new();
    java_properties::PropertiesIter::new(content.as_bytes()).read_into(|k, v| property(&mut routes, &k, &v))
      .map_err(|_| DecompError::io("invalid gateway properties"))?;
    emit_proxies(routes, base, emit)?;
  } else {
    for document in serde_yaml_ng::Deserializer::from_str(content) {
      let value = Value::deserialize(document).map_err(|_| DecompError::io("invalid gateway YAML"))?;
      let mut routes = Routes::new();
      yaml(&mut routes, &mut String::new(), &value);
      emit_proxies(routes, base, emit)?;
    }
  }
  Ok(())
}
