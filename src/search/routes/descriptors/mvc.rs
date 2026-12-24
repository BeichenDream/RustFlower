//! In document order, every mvc:interceptors child becomes a MappedInterceptor
//! bean, just like an explicit top-level bean of that type.
use memchr::memmem;
use roxmltree::Node;
use smallvec::SmallVec;

use super::super::{MvcRegistration, Patterns};
use super::{children, owner, text, Result, Route};

const MAPPED: &str = "org.springframework.web.servlet.handler.MappedInterceptor";

pub(super) fn candidate(bytes: &[u8]) -> bool {
  memmem::find(bytes, b"springframework.org/schema/beans").is_some()
    || memmem::find(bytes, b"springframework.org/schema/mvc").is_some()
    || memmem::find(bytes, b"<beans").is_some()
}

fn mvc(node: Node<'_, '_>, tag: &str) -> bool {
  node.has_tag_name(tag) && matches!(node.tag_name().namespace(),
    Some("http://www.springframework.org/schema/mvc" | "https://www.springframework.org/schema/mvc"))
}

fn beans(node: Node<'_, '_>, tag: &str) -> bool {
  node.has_tag_name(tag) && matches!(node.tag_name().namespace(),
    None | Some("http://www.springframework.org/schema/beans" | "https://www.springframework.org/schema/beans"))
}

fn names(value: &str) -> impl Iterator<Item = &str> {
  value.split([',', ';', ' ', '\t', '\n', '\r']).filter(|s| !s.is_empty())
}

fn ids<'a>(node: Node<'a, '_>) -> impl Iterator<Item = &'a str> {
  node.attribute("id").into_iter().chain(names(node.attribute("name").unwrap_or_default()))
}

fn dynamic(value: &str) -> bool {
  value.contains("${") || value.contains("#{")
}

fn profiled(node: Node<'_, '_>) -> bool {
  node.ancestors().any(|n| beans(n, "beans") && n.has_attribute("profile"))
}

// These rows are consumed before writing the index. No file or URL from
// the descriptor is ever opened.
fn import(resource: &str, base: Route<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
  if !resource.is_empty() && !dynamic(resource) && !resource.contains(['*', '?']) {
    emit(Route { kind: "mvc-import", registration: resource, ..base })?;
  }
  Ok(())
}

pub(super) fn context_locations(root: Node<'_, '_>, base: Route<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
  let mut dispatchers = children(root, "servlet").filter(|s| text(*s, "servlet-class").ends_with(".DispatcherServlet"));
  let Some(servlet) = dispatchers.next() else { return Ok(()) };
  if dispatchers.next().is_some() { return Ok(()); }
  for param in children(servlet, "init-param").filter(|p| text(*p, "param-name") == "contextConfigLocation") {
    for resource in names(text(param, "param-value")) {
      import(resource, base, emit)?;
    }
  }
  Ok(())
}

pub(super) fn read(root: Node<'_, '_>, base: Route<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
  let mut position = 0;
  for node in root.descendants().filter(Node::is_element) {
    let Some(parent) = node.parent_element() else { continue };
    let item = if mvc(parent, "interceptors") {
      let mut item = Item { conditional: parent.has_attribute("path-matcher"), ..Item::default() };
      if mvc(node, "interceptor") {
        item.mapping = "mvc:interceptor";
        for child in node.children().filter(Node::is_element) {
          if mvc(child, "mapping") || mvc(child, "exclude-mapping") {
            item.pattern(child.attribute("path").unwrap_or_default(), mvc(child, "exclude-mapping"));
          } else {
            item.delegate(child);
          }
        }
      } else if beans(node, "bean") || beans(node, "ref") {
        item.mapping = "mvc:interceptors";
        item.delegate(node);
      } else {
        continue;
      }
      item
    } else if beans(parent, "beans") {
      if beans(node, "import") && !profiled(node) {
        import(node.attribute("resource").unwrap_or_default(), base, emit)?;
        continue;
      }
      if beans(node, "alias") {
        if let (Some(alias), Some(name)) = (node.attribute("alias"), node.attribute("name")) {
          emit(Route { kind: "mvc-alias", registration: alias, owner: name, conditional: profiled(node), ..base })?;
        }
        continue;
      }
      if !beans(node, "bean") { continue; }
      let Some(class) = node.attribute("class") else { continue };
      if class != MAPPED {
        if !dynamic(class) && !node.has_attribute("factory-method") {
          let class = owner(class);
          for id in ids(node) {
            emit(Route { kind: "mvc-bean", registration: id, owner: &class, conditional: profiled(node), ..base })?;
          }
        }
        continue;
      }
      if node.attribute("abstract") == Some("true") { continue; }
      mapped(node)
    } else {
      continue;
    };
    position += 1;
    item.emit(base, position, profiled(node), emit)?;
  }
  Ok(())
}

#[derive(Default)]
struct Item<'a> {
  mapping: &'static str,
  include: SmallVec<[&'a str; 2]>,
  exclude: SmallVec<[&'a str; 2]>,
  class: &'a str,
  bean: &'a str,
  conditional: bool,
}

impl<'a> Item<'a> {
  fn pattern(&mut self, path: &'a str, exclude: bool) {
    let path = path.trim();
    if dynamic(path) || path.is_empty() {
      self.conditional = true;
    } else if exclude {
      self.exclude.push(path);
    } else {
      self.include.push(path);
    }
  }

  fn delegate(&mut self, node: Node<'a, '_>) {
    if beans(node, "ref") {
      self.bean = node.attribute("bean").or_else(|| node.attribute("local")).or_else(|| node.attribute("parent")).unwrap_or_default();
    } else if beans(node, "bean") {
      self.bean = ids(node).next().unwrap_or_default();
      self.class = node.attribute("class").unwrap_or_default();
      self.conditional |= node.has_attribute("factory-method") || dynamic(self.class);
    }
  }

  fn patterns(&mut self, arg: Node<'a, '_>, exclude: bool) {
    if arg.has_attribute("ref") {
      self.conditional = true;
    } else if let Some(value) = arg.attribute("value") {
      for part in value.split(',') {
        self.pattern(part, exclude);
      }
    } else {
      for node in arg.children().filter(Node::is_element) {
        match node.tag_name().name() {
          "null" => {}
          "value" => {
            for part in node.text().unwrap_or_default().split(',') {
              self.pattern(part, exclude);
            }
          }
          "array" | "list" | "set" => {
            for value in node.children().filter(Node::is_element) {
              if beans(value, "value") {
                self.pattern(value.text().unwrap_or_default(), exclude);
              } else {
                self.conditional = true;
              }
            }
          }
          _ => self.conditional = true,
        }
      }
    }
  }

  fn emit(&self, base: Route<'_>, position: u32, profiled: bool, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
    let include = if self.include.is_empty() { &["/**"][..] } else { self.include.as_slice() };
    let included = Patterns::pack(include);
    let excluded = Patterns::pack(&self.exclude);
    let reference = self.class.is_empty() && !self.bean.is_empty();
    emit(Route {
      framework: "spring", kind: if reference { "mvc-ref" } else { "interceptor" },
      mapping: self.mapping, owner: &owner(self.class), registration: self.bean,
      path: include.first().copied().unwrap_or("/**"), order_source: "xml",
      conditional: self.conditional || profiled || (!reference && self.class.is_empty()),
      interceptor: Some(MvcRegistration {
        include_patterns: Patterns(&included), exclude_patterns: Patterns(&excluded),
        registration_order: position, configurer_order: None, xml_root: base.source,
      }),
      ..base
    })
  }
}

// MappedInterceptor accepts (include, delegate), (include, exclude, delegate)
// and an optional fourth parser argument. Indexed arguments may be out of order.
fn mapped<'a>(node: Node<'a, '_>) -> Item<'a> {
  let mut item = Item { mapping: MAPPED, ..Item::default() };
  let delegate = if children(node, "constructor-arg").count() == 2 { 1 } else { 2 };
  let mut args = [None; 4];
  for arg in children(node, "constructor-arg") {
    let index = match (arg.attribute("index"), arg.attribute("name")) {
      (Some(index), _) => index.parse::<usize>().ok(),
      (_, Some("includePatterns")) => Some(0),
      (_, Some("excludePatterns")) => Some(1),
      (_, Some("interceptor")) => Some(delegate),
      (_, Some("parser")) => Some(3),
      (None, None) => continue,
      _ => None,
    };
    if let Some(slot) = index.and_then(|i| args.get_mut(i)) {
      *slot = Some(arg);
    } else {
      item.conditional = true;
    }
  }
  let mut rest = children(node, "constructor-arg").filter(|arg| !arg.has_attribute("index") && !arg.has_attribute("name"));
  for (i, arg) in args.into_iter().enumerate() {
    let Some(arg) = arg.or_else(|| rest.next()) else { continue };
    if i < delegate {
      item.patterns(arg, i == 1);
    } else if i == delegate {
      if let Some(name) = arg.attribute("ref") {
        item.bean = name;
      } else if let Some(child) = arg.children().find(Node::is_element) {
        item.delegate(child);
      }
    } else if !arg.children().any(|n| beans(n, "null")) {
      item.conditional = true;
    }
  }
  item.conditional |= children(node, "property").any(|p| p.attribute("name") == Some("pathMatcher"));
  item
}
