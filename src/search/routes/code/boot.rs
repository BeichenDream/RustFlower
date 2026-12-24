//! Track registration objects by identity until the factory returns. A JVM dup,
//! a local alias and the receiver of a setter must refer to the same bean.
use super::{dispatcher_names, LinkConstant, MethodDescriptor, Result, Route, Site, Value};
use super::super::annotations::{conditional, injection_name};
use crate::structs::gen::var_type::CodeType;

pub(super) fn is_registration(owner: &str) -> bool {
  owner.ends_with("RegistrationBean") && matches!(owner.strip_prefix("org/springframework/boot/web/servlet/")
    .or_else(|| owner.strip_prefix("org/springframework/boot/context/embedded/")),
    Some("FilterRegistrationBean" | "ServletRegistrationBean"))
}

pub(super) fn filter_interface(owner: &str) -> bool {
  matches!(owner, "javax/servlet/Filter" | "jakarta/servlet/Filter")
}

pub(super) fn object_type(descriptor: &str) -> Option<&str> {
  descriptor.strip_prefix('L')?.strip_suffix(';')
}

pub(super) fn return_type(descriptor: &str) -> Option<&str> {
  object_type(descriptor.rsplit_once(')')?.1)
}

pub(super) fn returned(link: &LinkConstant) -> Value<'_> {
  match return_type(&link.descriptor) {
    Some(owner) if servlet_bean(owner) => Value::ServletFactory(&link.elementname),
    Some(owner) if filter_interface(owner) => Value::FilterFactory(&link.elementname),
    Some(owner) => Value::Provided(owner),
    None => Value::Unknown,
  }
}

fn servlet_bean(owner: &str) -> bool {
  owner.ends_with("/ServletRegistrationBean") && is_registration(owner)
}

pub(super) fn parameters<'a>(site: &Site<'a>, locals: &mut foldhash::HashMap<i32, Value<'a>>) -> Result<()> {
  if site.descriptor.starts_with("()") {
    return Ok(());
  }
  let descriptor = MethodDescriptor::parse(site.descriptor)?;
  let mut slot = i32::from(!site.is_static);
  // Borrow the original class names. The parsed signature gives us JVM slot widths.
  let mut objects = site.descriptor.split_terminator(';').filter_map(|s| s.split_once('L').map(|(_, name)| name));
  for (i, ty) in descriptor.params.iter().enumerate() {
    if ty.type_ == CodeType::Object {
      if let Some(owner) = objects.next().filter(|_| ty.array_dim == 0) {
        let name = || injection_name(site.attributes, i).unwrap_or_default();
        let value = if servlet_bean(owner) { Value::ServletFactory(name()) }
          else if filter_interface(owner) { Value::FilterFactory(name()) } else { Value::Provided(owner) };
        locals.insert(slot, value);
      }
    }
    slot += ty.stack_size;
  }
  Ok(())
}

pub(super) fn collection(link: &LinkConstant) -> bool {
  matches!((link.class(), link.elementname.as_str()),
    ("java/util/List" | "java/util/Set", "of") | ("java/util/Arrays", "asList")
    | ("java/util/Collections", "singleton" | "singletonList" | "emptyList" | "emptySet"))
}

struct Bean<'a> {
  api: &'a str,
  method: &'a str,
  bean_name: &'a str,
  registration: &'a str,
  component: Value<'a>,
  returned: bool,
  enabled: Option<bool>,
  conditional: bool,
  always_map: bool,
  order: Option<i32>,
  order_source: &'static str,
  match_after: Option<bool>,
  dispatchers: Option<u8>,
  paths: Vec<Value<'a>>,
  names: Vec<Value<'a>>,
  servlets: Vec<Value<'a>>,
}

impl Bean<'_> {
  fn filter(&self) -> bool {
    self.api.ends_with("/FilterRegistrationBean")
  }
}

#[derive(Default)]
pub(super) struct Beans<'a> {
  registrations: Vec<Bean<'a>>,
  providers: Vec<(&'a str, &'a str, &'a str)>,
}

impl<'a> Beans<'a> {
  /// The class graph and its @Order annotation may follow this factory in the archive.
  pub(super) fn auto_filter(
    &mut self, site: &Site<'a>, registration: &'a str, owner: &'a str, emit: &mut impl FnMut(Route<'_>) -> Result<()>,
  ) -> Result<()> {
    if return_type(site.descriptor).is_some_and(filter_interface) {
      self.providers.push((site.method, registration, owner));
    }
    let mapping = format!("org/springframework/context/annotation/Bean#{}", site.method);
    emit(Route { source: site.source, owner, registration, mapping: &mapping, framework: "servlet",
      kind: "spring-auto", http_method: "ANY", path: "/*", conditional: conditional(site.class, Some(site.attributes)),
      ..Route::default() })
  }

  pub(super) fn allocate(&mut self, api: &'a str, site: &Site<'a>) -> Value<'a> {
    if !is_registration(api) {
      return Value::Class(api);
    }
    let id = self.registrations.len();
    let bean_name = site.bean_name.unwrap_or(site.method);
    self.registrations.push(Bean {
      api, method: site.method, bean_name, registration: bean_name, component: Value::Unknown,
      returned: false, enabled: Some(true), conditional: conditional(site.class, Some(site.attributes)),
      always_map: true, order: Some(i32::MAX), order_source: "default",
      match_after: Some(false), dispatchers: None, paths: Vec::new(), names: Vec::new(), servlets: Vec::new(),
    });
    Value::Bean(id)
  }

  pub(super) fn configure(&mut self, id: usize, link: &LinkConstant, args: &[Value<'a>]) {
    let Some(bean) = self.registrations.get_mut(id) else { return };
    let first = args.first().copied().unwrap_or_default();
    let name = link.elementname.as_str();
    match name {
      "<init>" => {
        let Some((&component, rest)) = args.split_first() else { return };
        bean.component = component;
        if bean.filter() {
          bean.servlets.extend_from_slice(rest);
        } else if link.descriptor.contains(";Z[Ljava/lang/String;") {
          if let Some((&flag, paths)) = rest.split_first() {
            bean.always_map = flag.boolean() == Some(true);
            bean.paths.extend_from_slice(paths);
          }
        } else {
          bean.paths.extend_from_slice(rest);
        }
      }
      "setServlet" | "setFilter" => bean.component = first,
      "setName" => {
        if let Some(name) = first.text() { bean.registration = name; }
      }
      "setEnabled" => bean.enabled = first.boolean(),
      "setMatchAfter" => bean.match_after = first.boolean(),
      "setOrder" => {
        bean.order = match first { Value::Index(n) => Some(n), _ => None };
        bean.order_source = if bean.order.is_some() { "setOrder" } else { "unknown" };
      }
      "setDispatcherTypes" => {
        bean.dispatchers = if matches!(first, Value::Null) { None } else {
          Some(args.iter().fold(0, |mask, value| match value {
            Value::Dispatchers(bits) => mask | bits,
            _ => mask,
          }))
        };
      }
      "setUrlPatterns" | "addUrlPatterns" | "setUrlMappings" | "addUrlMappings"
      | "setServletNames" | "addServletNames" | "setServletRegistrationBeans" | "addServletRegistrationBeans" => {
        let values = if name.ends_with("ServletNames") { &mut bean.names }
          else if name.ends_with("RegistrationBeans") { &mut bean.servlets } else { &mut bean.paths };
        if name.starts_with("set") { values.clear(); }
        values.extend_from_slice(args);
      }
      _ => {}
    }
  }

  pub(super) fn finish(&mut self, site: &Site<'a>, value: Value<'a>, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
    match value {
      Value::Bean(id) => {
        if let Some(bean) = self.registrations.get_mut(id) { bean.returned = true; }
      }
      Value::Class(owner) | Value::Provided(owner) => {
        if let Some(name) = site.bean_name {
          self.auto_filter(site, name, owner, emit)?;
        }
      }
      _ => {}
    }
    Ok(())
  }

  fn servlet_name(&self, value: Value<'a>) -> Option<&'a str> {
    let servlet = match value {
      Value::Bean(id) => self.registrations.get(id)?,
      Value::ServletFactory(name) => {
        let mut candidates = self.registrations.iter().filter(|b| b.returned && !b.filter());
        if name.is_empty() {
          let first = candidates.next()?;
          if candidates.next().is_some() { return None; }
          first
        } else {
          candidates.find(|b| b.method == name || b.bean_name == name)?
        }
      }
      _ => return None,
    };
    (!servlet.filter()).then_some(servlet.registration)
  }

  pub(super) fn provider(&self, name: &str) -> Option<(&'a str, &'a str)> {
    let &(_, registration, owner) = self.providers.iter().find(|&&(method, registration, _)| method == name || registration == name)
      .or(match self.providers.as_slice() { [single] if name.is_empty() => Some(single), _ => None })?;
    Some((registration, owner))
  }

  pub(super) fn emit(&self, source: &str, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
    for bean in self.registrations.iter().filter(|b| b.returned) {
      let (owner, supplied) = match bean.component {
        Value::Provided(owner) => (owner, Some("")),
        Value::FilterFactory(name) => {
          let Some((registration, owner)) = self.provider(name) else { continue };
          (owner, Some(registration))
        }
        Value::Class(owner) => (owner, None),
        Value::Handler(target) if bean.filter() => (target.class(), None),
        _ => continue,
      };
      // A supplied filter is excluded from Boot's auto-registration even when disabled.
      if let Some(registration) = supplied.filter(|_| bean.filter()) {
        emit(Route { source, owner, registration, kind: "spring-wrapped", ..Route::default() })?;
      }
      if bean.enabled == Some(false) { continue; }
      let mapping = format!("{}#{}", bean.api, bean.method);
      let mut route = Route {
        framework: "servlet", kind: "servlet", http_method: "ANY", mapping: &mapping, source, owner,
        registration: bean.registration, conditional: bean.conditional || bean.enabled.is_none(), ..Route::default()
      };
      let dispatchers;
      if bean.filter() {
        route.kind = "filter";
        if let Value::Handler(target) = bean.component {
          route.name = &target.elementname;
          route.descriptor = &target.descriptor;
        }
        route.match_after = bean.match_after;
        route.order_source = bean.order_source;
        route.spring_order = bean.order;
        if let Some(mask) = bean.dispatchers {
          if mask == 0 { continue; }
          dispatchers = dispatcher_names(mask);
          route.dispatchers = &dispatchers;
        }
      }
      if bean.paths.is_empty() && bean.names.is_empty() && bean.servlets.is_empty() && bean.always_map {
        emit(Route { path: "/*", ..route })?;
      }
      for path in bean.paths.iter().filter_map(|v| v.text()) {
        emit(Route { path, ..route })?;
      }
      for target_servlet in bean.names.iter().filter_map(|v| v.text())
        .chain(bean.servlets.iter().filter_map(|&v| self.servlet_name(v))) {
        emit(Route { target_servlet, ..route })?;
      }
    }
    Ok(())
  }
}
