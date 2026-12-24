mod mvc;

use std::borrow::Cow;

use foldhash::HashMap;
use roxmltree::{Document, Node, ParsingOptions};

use super::super::model::Result;
use super::{join_path, Route};

pub(crate) const MAX_DESCRIPTOR_BYTES: usize = 8 * 1024 * 1024;

fn leaf(entry: &str) -> &str {
  entry.rsplit('/').next().unwrap_or(entry)
}

pub(crate) fn is_descriptor(entry: &str) -> bool {
  let name = leaf(entry);
  if !name.ends_with(".xml") {
    return name == "routes" || name.ends_with(".routes") || super::gateway::selected(name);
  }
  // An import or a DispatcherServlet may point at an arbitrarily named XML file.
  name != "pom.xml"
}

fn known_xml(entry: &str) -> bool {
  let name = leaf(entry);
  matches!(name, "web.xml" | "web-fragment.xml" | "struts.xml" | "struts2.xml" | "struts-config.xml")
    || name.starts_with("struts-") || name.starts_with("spring") || name.starts_with("applicationContext")
    || name == "sun-jaxws.xml" || name.starts_with("cxf") || name.ends_with("-cxf.xml")
    || name.ends_with("-servlet.xml") || entry.starts_with("spring/") || entry.contains("/spring/")
}

fn children<'a, 'input>(
  node: Node<'a, 'input>, tag: &'static str,
) -> impl Iterator<Item = Node<'a, 'input>> {
  node.children().filter(move |node| node.has_tag_name(tag))
}

fn text<'a>(node: Node<'a, '_>, tag: &'static str) -> &'a str {
  children(node, tag).find_map(|child| child.text()).unwrap_or_default().trim()
}

fn owner(value: &str) -> Cow<'_, str> {
  if value.contains('.') { value.replace('.', "/").into() } else { Cow::Borrowed(value) }
}

pub(crate) fn descriptor_routes(entry: &str, bytes: &[u8], mut emit: impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
  if entry.ends_with(".xml") && !known_xml(entry) && !mvc::candidate(bytes) {
    return Ok(());
  }
  if bytes.len() > MAX_DESCRIPTOR_BYTES {
    return Err(crate::DecompError::io("route descriptor exceeds 8 MiB").into());
  }
  let content = std::str::from_utf8(bytes)?.trim_start_matches('\u{feff}');
  let base = Route { source: entry, http_method: "ANY", ..Route::default() };
  if super::gateway::selected(leaf(entry)) {
    return super::gateway::read(content, base, &mut emit);
  }
  if !entry.ends_with(".xml") {
    return play(content, base, &mut emit);
  }
  // Accept legacy web.xml and Struts DOCTYPEs. roxmltree only parses the supplied
  // string and does not fetch DTDs or resolve files on the host.
  let doc = Document::parse_with_options(content, ParsingOptions { allow_dtd: true, nodes_limit: 200_000 })?;
  let root = doc.root_element();
  match root.tag_name().name() {
    "web-app" | "web-fragment" => web(root, base, &mut emit)?,
    "struts" => {
      for package in children(root, "package") {
        let namespace = package.attribute("namespace").unwrap_or_default();
        for action in children(package, "action") {
          let Some(name) = action.attribute("name") else { continue };
          let path = join_path(namespace, name);
          let class = owner(action.attribute("class").unwrap_or_default());
          emit(Route {
            path: &path, framework: "struts2", kind: "action", owner: &class, mapping: "action",
            name: action.attribute("method").unwrap_or("execute"), ..base
          })?;
        }
      }
    }
    "struts-config" => {
      for action in children(root, "action-mappings").flat_map(|mappings| children(mappings, "action")) {
        let Some(path) = action.attribute("path") else { continue };
        let class = owner(action.attribute("type").unwrap_or_default());
        emit(Route { path, framework: "struts1", kind: "action", owner: &class, mapping: "action", ..base })?;
      }
    }
    "beans" => spring(root, base, &mut emit)?,
    "interceptors" => mvc::read(root, base, &mut emit)?,
    "endpoints" if leaf(entry) == "sun-jaxws.xml" => {
      for endpoint in children(root, "endpoint") {
        let Some(path) = endpoint.attribute("url-pattern") else { continue };
        let class = owner(endpoint.attribute("implementation").unwrap_or_default());
        emit(Route {
          path, framework: "jaxws", kind: "endpoint", owner: &class, mapping: "endpoint",
          registration: endpoint.attribute("name").unwrap_or_default(), ..base
        })?;
      }
    }
    _ => {}
  }
  Ok(())
}

fn web(root: Node<'_, '_>, base: Route<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
  mvc::context_locations(root, base, emit)?;
  for (kind, name, class, mapping) in [
    ("servlet", "servlet-name", "servlet-class", "servlet-mapping"),
    ("filter", "filter-name", "filter-class", "filter-mapping"),
  ] {
    // Registration and mapping order are independent. A name may have many mapping blocks.
    let components: HashMap<_, _> = children(root, kind).map(|node| (text(node, name), owner(text(node, class)))).collect();
    for (position, node) in children(root, mapping).enumerate() {
      let registration = text(node, name);
      let dispatchers = children(node, "dispatcher").filter_map(|node| node.text()).map(str::trim).collect::<Vec<_>>().join(",");
      let route = Route {
        framework: "servlet", kind, mapping, registration,
        mapping_order: if kind == "filter" { Some(u32::try_from(position + 1)?) } else { None },
        owner: components.get(registration).map_or("", Cow::as_ref),
        dispatchers: if kind == "filter" && dispatchers.is_empty() { "REQUEST" } else { &dispatchers },
        ..base
      };
      for pattern in children(node, "url-pattern") {
        emit(Route { path: pattern.text().unwrap_or_default().trim(), ..route })?;
      }
      if kind == "filter" {
        for target in children(node, "servlet-name").filter_map(|target| target.text()) {
          emit(Route { target_servlet: target.trim(), ..route })?;
        }
      }
    }
  }
  Ok(())
}

fn spring(root: Node<'_, '_>, base: Route<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
  mvc::read(root, base, emit)?;
  let beans: HashMap<_, _> = root.descendants().filter(|node| node.has_tag_name("bean")).filter_map(|node| {
    Some((node.attribute("id")?, owner(node.attribute("class")?)))
  }).collect();
  for node in root.descendants().filter(Node::is_element) {
    let mapping = node.tag_name().name();
    let route = Route { framework: "spring", mapping, ..base };
    match mapping {
      "endpoint" | "server" if node.tag_name().namespace() == Some("http://cxf.apache.org/jaxws") => {
        let Some(address) = node.attribute("address") else { continue };
        let url = url::Url::parse(address).ok();
        let path = url.as_ref().map_or(address, url::Url::path);
        let implementor = node.attribute("implementor").or_else(|| node.attribute("serviceClass")).unwrap_or_default();
        let class = match implementor.strip_prefix('#') {
          Some(id) => Cow::Borrowed(beans.get(id).map_or("", Cow::as_ref)),
          None => owner(implementor),
        };
        emit(Route {
          path, framework: "cxf", kind: "endpoint", owner: &class, registration: node.attribute("id").unwrap_or_default(), ..route
        })?;
      }
      "resources" => {
        if let Some(path) = node.attribute("mapping") {
          emit(Route { path, kind: "resource", ..route })?;
        }
      }
      "view-controller" | "redirect-view-controller" | "status-controller" => {
        if let Some(path) = node.attribute("path") {
          emit(Route { path, kind: "view", ..route })?;
        }
      }
      "bean" => {
        let class = owner(node.attribute("class").unwrap_or_default());
        for names in [node.attribute("name"), node.attribute("id")].into_iter().flatten() {
          for path in names.split([',', ';', ' ']).filter(|name| name.starts_with('/')) {
            emit(Route { path, kind: "handler", owner: &class, ..route })?;
          }
        }
        if class == "org/springframework/web/servlet/handler/SimpleUrlHandlerMapping" {
          for property in children(node, "property").filter(|p| matches!(p.attribute("name"), Some("mappings" | "urlMap"))) {
            for item in property.descendants().filter(|n| n.has_tag_name("prop") || n.has_tag_name("entry")) {
              let Some(path) = item.attribute("key") else { continue };
              let bean = item.attribute("value-ref").or_else(|| item.attribute("value")).or_else(|| item.text()).unwrap_or_default().trim();
              emit(Route { path, kind: "handler", registration: bean, owner: beans.get(bean).map_or("", Cow::as_ref), ..route })?;
            }
          }
        }
      }
      _ => {}
    }
  }
  Ok(())
}

fn play(input: &str, route: Route<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
  for line in input.lines() {
    let mut fields = line.split_whitespace();
    let (Some(verb), Some(path), Some(handler)) = (fields.next(), fields.next(), fields.next()) else { continue };
    if !matches!(verb, "GET" | "PUT" | "POST" | "PATCH" | "DELETE" | "OPTIONS" | "HEAD") || !path.starts_with('/') {
      continue;
    }
    let target = handler.split('(').next().unwrap_or_default().trim_start_matches('@');
    let Some((class, name)) = target.rsplit_once('.') else { continue };
    emit(Route { framework: "play", path, http_method: verb, owner: &owner(class), name, kind: "handler", mapping: "routes", ..route })?;
  }
  Ok(())
}
