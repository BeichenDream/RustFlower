//! A registration is mutable and may be configured through several local
//! variables. Keep one record per addInterceptor call until the method ends.
use smallvec::SmallVec;

use super::super::annotations::{class_order, conditional};
use super::super::{MvcRegistration, Patterns};
use super::{LinkConstant, Result, Route, Site, Value};

const REGISTRY: &str = "org/springframework/web/servlet/config/annotation/InterceptorRegistry";
const REGISTRATION: &str = "org/springframework/web/servlet/config/annotation/InterceptorRegistration";

pub(super) fn is_add(owner: &str, name: &str) -> bool {
  name == "addInterceptor" && owner == REGISTRY
}

pub(super) fn factory(descriptor: &str) -> bool {
  descriptor.ends_with(")Lorg/springframework/web/servlet/HandlerInterceptor;")
}

type Paths<'a> = SmallVec<[&'a str; 2]>;

struct Registration<'a> {
  pc: i32,
  owner: &'a str,
  include: Paths<'a>,
  exclude: Paths<'a>,
  order: Option<i32>,
  order_source: &'static str,
  conditional: bool,
}

#[derive(Default)]
pub(super) struct Registrations<'a> {
  calls: Vec<Registration<'a>>,
  factories: Vec<(&'a str, Option<&'a str>)>,
}

impl<'a> Registrations<'a> {
  pub(super) fn record_factory(&mut self, site: &Site<'a>, value: Value<'a>) {
    let owner = match value {
      Value::Class(owner) | Value::Provided(owner) => Some(owner),
      _ => None,
    };
    if let Some((_, current)) = self.factories.iter_mut().find(|(name, _)| *name == site.method) {
      if *current != owner { *current = None; }
    } else {
      self.factories.push((site.method, owner));
    }
  }

  pub(super) fn factory_result(&self, name: &str) -> Value<'a> {
    self.factories.iter().find(|(method, _)| *method == name).and_then(|(_, value)| *value)
      .map_or(Value::Unknown, Value::Provided)
  }

  pub(super) fn add(&mut self, site: &Site<'a>, pc: i32, args: &[Value<'a>]) -> Value<'a> {
    if site.method != "addInterceptors" {
      return Value::Unknown;
    }
    let owner = match args.first() {
      // An interface-typed field or a loop over an injected collection
      // does not identify an implementation or even a fixed number of calls.
      Some(Value::Provided("org/springframework/web/servlet/HandlerInterceptor"
        | "org/springframework/web/servlet/AsyncHandlerInterceptor")) => "",
      Some(Value::Class(owner) | Value::Provided(owner)) => *owner,
      Some(Value::Null) => return Value::Unknown,
      _ => "",
    };
    let id = self.calls.len();
    self.calls.push(Registration {
      pc, owner, include: Paths::new(), exclude: Paths::new(), order: Some(0),
      order_source: "default", conditional: owner.is_empty(),
    });
    Value::Interceptor(id)
  }

  pub(super) fn configure(&mut self, id: usize, link: &LinkConstant, args: &[Value<'a>]) -> Value<'a> {
    if link.class() != REGISTRATION { return Value::Unknown; }
    let Some(reg) = self.calls.get_mut(id) else { return Value::Unknown };
    match link.elementname.as_str() {
      name @ ("addPathPatterns" | "excludePathPatterns") => {
        let target = if name == "addPathPatterns" { &mut reg.include } else { &mut reg.exclude };
        for arg in args {
          match arg.text() {
            Some(path) if !path.is_empty() && !path.contains('\0') => target.push(path),
            _ => reg.conditional = true,
          }
        }
      }
      "order" => {
        reg.order = match args.first() { Some(Value::Index(n)) => Some(*n), _ => None };
        reg.order_source = if reg.order.is_some() { "order" } else { "unknown" };
      }
      "pathMatcher" => reg.conditional = true,
      _ => return Value::Unknown,
    }
    Value::Interceptor(id)
  }

  pub(super) fn emit(&mut self, site: &Site<'a>, emit: &mut impl FnMut(Route<'_>) -> Result<()>) -> Result<()> {
    if self.calls.is_empty() { return Ok(()); }
    let configurer_order = class_order(site.class);
    let conditional = conditional(site.class, Some(site.attributes));
    for (i, reg) in self.calls.drain(..).enumerate() {
      let registration = format!("{}.{}{}@{}", site.class.qualified_name, site.method, site.descriptor, reg.pc);
      let include = if reg.include.is_empty() { &["/**"][..] } else { reg.include.as_slice() };
      let included = Patterns::pack(include);
      let excluded = Patterns::pack(&reg.exclude);
      emit(Route {
        path: include.first().copied().unwrap_or("/**"), http_method: "ANY", framework: "spring", kind: "interceptor",
        source: site.source, owner: reg.owner, registration: &registration,
        mapping: "org/springframework/web/servlet/config/annotation/InterceptorRegistry#addInterceptor",
        spring_order: reg.order, order_source: reg.order_source, conditional: conditional || reg.conditional,
        interceptor: Some(MvcRegistration {
          include_patterns: Patterns(&included), exclude_patterns: Patterns(&excluded),
          registration_order: u32::try_from(i + 1)?, configurer_order: Some(configurer_order), xml_root: "",
        }),
        ..Route::default()
      })?;
    }
    Ok(())
  }
}
