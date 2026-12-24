//! A FilterChainProxy chooses one chain for a request. The order of these
//! beans is independent of both the servlet filters and the filters inside it.
use foldhash::HashMap;
use serde::Serialize;

use super::{pattern, Input, OrderedRoute, Result, Route, RouteHit};

#[derive(Default, Serialize)]
pub struct Selection<'a> {
  #[serde(skip_serializing_if = "Option::is_none")]
  pub security_chain: Option<Box<SecurityChain<'a>>>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub conditional_security_chains: Vec<SecurityChain<'a>>,
}

impl Selection<'_> {
  pub(super) fn is_empty(&self) -> bool {
    self.security_chain.is_none() && self.conditional_security_chains.is_empty()
  }
}

#[derive(Serialize)]
pub struct SecurityChain<'a> {
  #[serde(flatten)]
  pub declaration: RouteHit<'a>,
  /// Position of a confirmed springSecurityFilterChain proxy in the outer servlet filters.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub proxy_order: Option<usize>,
  pub filter_scope: &'static str,
  pub filter_order_known: bool,
  pub filters: Vec<OrderedRoute<'a>>,
}

fn proxy(route: Route<'_>) -> bool {
  route.owner == "org/springframework/security/web/FilterChainProxy"
    || route.registration == "springSecurityFilterChain"
}

type Key<'a> = (usize, &'a str, &'a str);

#[derive(Default)]
pub(super) struct Candidates<'a> {
  chains: Vec<(Input<'a>, Route<'a>)>,
  filters: HashMap<Key<'a>, Vec<Route<'a>>>,
  has_proxy: bool,
  has_application_chain: bool,
}

impl<'a> Candidates<'a> {
  pub(super) fn observe_proxy(&mut self, route: Route<'_>) {
    self.has_proxy |= proxy(route);
  }

  pub(super) fn collect(
    &mut self, input: Input<'a>, mut route: Route<'a>, path: &str, mvc_path: Option<&str>, method: &str,
  ) -> Result<()> {
    let Some(info) = route.security else { return Ok(()) };
    // Boot checks for a bean, independent of whether it matches this request.
    self.has_application_chain |= route.kind == "security_chain" && !route.conditional;
    if route.http_method != "ANY" {
      if method != "ANY" && !method.eq_ignore_ascii_case(route.http_method) { return Ok(()); }
      route.conditional |= method == "ANY";
    }
    if route.kind == "security_filter" {
      self.filters.entry((input.0, route.source, route.registration)).or_default().push(route);
      return Ok(());
    }
    let relative = match info.matcher {
      "mvcMatcher" | "securityMatcher" => mvc_path.unwrap_or(path),
      _ => path,
    };
    if info.matcher != "dynamic" {
      let mut matched = None;
      let mut unknown = false;
      for p in info.matcher_patterns.iter() {
        match pattern::handler(p, relative, "spring") {
          Ok(Some(_)) => { matched = Some(p); break; }
          Ok(None) => {}
          Err(_) => unknown = true,
        }
      }
      if let Some(pattern) = matched {
        route.path = pattern;
      } else if unknown {
        route.conditional = true;
      } else {
        return Ok(());
      }
    }
    self.chains.push((input, route));
    Ok(())
  }

  pub(super) fn select(mut self, outer: &[OrderedRoute<'_>]) -> Result<Selection<'a>> {
    let mut selection = Selection::default();
    if self.has_application_chain {
      self.chains.retain(|(_, r)| !r.security.is_some_and(|s| s.default_web_security));
    }
    if self.chains.is_empty() { return Ok(selection); }
    let position = outer.iter().find(|f| proxy(f.hit.route));
    let proxy_uncertain = self.has_proxy && position.is_none();
    // Keep only alternatives up to the first guaranteed match. A lower-priority
    // conditional declaration cannot make an earlier, certain winner ambiguous.
    let priority = |r: &Route<'_>| r.spring_order.unwrap_or(i32::MAX);
    if let Some(limit) = self.chains.iter().filter(|(_, r)| !r.conditional).map(|(_, r)| priority(r)).min() {
      self.chains.retain(|(_, r)| priority(r) <= limit);
    }
    self.chains.sort_unstable_by_key(|((id, _), r)| (priority(r), *id, r.source, r.registration, r.name));
    let ambiguous = proxy_uncertain || self.chains.len() > 1;
    for ((jar, index), mut route) in self.chains {
      let mut filters = Vec::new();
      if let Some(registrations) = self.filters.remove(&(jar, route.source, route.registration)) {
        for filter in registrations {
          let hit = index.route_hit(jar, Route { path: route.path, ..filter })?;
          filters.push(OrderedRoute { order: None, hit });
        }
      }
      route.conditional |= ambiguous;
      let chain = SecurityChain {
        declaration: index.route_hit(jar, route)?, proxy_order: position.and_then(|f| f.order),
        filter_scope: "explicit", filter_order_known: order_filters(&mut filters), filters,
      };
      if route.conditional {
        selection.conditional_security_chains.push(chain);
      } else {
        selection.security_chain = Some(Box::new(chain));
      }
    }
    Ok(selection)
  }
}

fn order_filters(filters: &mut [OrderedRoute<'_>]) -> bool {
  let slot = |f: &OrderedRoute<'_>| f.hit.route.security.and_then(|s| s.slot);
  filters.sort_unstable_by_key(|f| (slot(f).is_none(), slot(f), f.hit.route.security.and_then(|s| s.registration_order)));
  if filters.iter().any(|f| slot(f).is_none()) { return false; }
  let mut known = true;
  let mut offset = 0;
  for group in filters.chunk_by_mut(|a, b| slot(a) == slot(b)) {
    if let [entry] = group {
      entry.order = Some(offset + 1);
    } else {
      // Spring does not guarantee relative order at a shared position.
      known = false;
    }
    offset += group.len();
  }
  known
}
