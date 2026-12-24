pub(super) mod security;

use std::path::Path;

use foldhash::HashSet;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;

use super::super::class_source::ArchiveSource;
use super::super::flat::FlatCollection;
use super::super::input::is_application_classes;
use super::super::model::Result;
use super::pattern::{self, Specificity};
use super::{Route, RouteHit, RouteWarning};
use crate::DecompError;

#[derive(Deserialize)]
#[cfg_attr(feature = "search-mcp", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "search-cli", derive(clap::Args))]
#[serde(deny_unknown_fields)]
pub struct MatchUrl {
  /// Concrete path or HTTP(S) URL. Only the path is matched, locally and case-sensitively.
  pub url: String,
  /// Restrict controllers to an HTTP method such as GET or POST. Omit to show candidates for every verb.
  #[cfg_attr(feature = "search-cli", arg(long))]
  pub method: Option<String>,
  /// Filter dispatcher type. Defaults to REQUEST. Also accepts FORWARD, INCLUDE, ERROR and ASYNC.
  #[cfg_attr(feature = "search-cli", arg(long))]
  pub dispatcher: Option<String>,
  /// Remove the application's deployment prefix, e.g. /catalog. Omit for root deployment.
  #[cfg_attr(feature = "search-cli", arg(long))]
  pub context_path: Option<String>,
  /// Restrict to this application's JAR ID. An exploded WAR includes its loaded classes and sibling libraries.
  #[cfg_attr(feature = "search-cli", arg(long))]
  pub jar: Option<usize>,
}

#[derive(Serialize)]
pub struct UrlMatches<'a> {
  pub path: String,
  pub method: String,
  pub dispatcher: String,
  pub hits: usize,
  pub results: Vec<Application<'a>>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub warnings: Vec<RouteWarning<'a>>,
}

#[derive(Serialize)]
pub struct Application<'a> {
  pub jar: usize,
  pub filter_order_known: bool,
  pub filters: Vec<OrderedRoute<'a>>,
  #[serde(flatten)]
  pub security: security::Selection<'a>,
  pub servlets: Vec<RouteHit<'a>>,
  pub interceptor_order_known: bool,
  pub interceptors: Vec<OrderedRoute<'a>>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub conditional_interceptors: Vec<RouteHit<'a>>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub conditional_filters: Vec<RouteHit<'a>>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub conditional_servlets: Vec<RouteHit<'a>>,
  pub controllers: Vec<RouteHit<'a>>,
}

#[derive(Serialize)]
pub struct OrderedRoute<'a> {
  /// One-based position for a statically ordered phase. Null if its order depends on deployment.
  pub order: Option<usize>,
  #[serde(flatten)]
  pub hit: RouteHit<'a>,
}

fn deployment(path: &Path) -> &Path {
  if is_application_classes(path) {
    return path.parent().unwrap_or(path);
  }
  for dir in path.ancestors().skip(1) {
    if dir.file_name().is_some_and(|part| part.eq_ignore_ascii_case("lib") || part.eq_ignore_ascii_case("lib-provided")) {
      if let Some(root) = dir.parent().filter(|p| p.file_name().is_some_and(|n| {
        n.eq_ignore_ascii_case("WEB-INF") || n.eq_ignore_ascii_case("BOOT-INF")
      })) {
        return root;
      }
    }
  }
  path
}

type Input<'a> = (usize, &'a FlatCollection);

pub(in crate::search) fn match_url<'a>(
  request: MatchUrl, archives: impl Iterator<Item = (usize, &'a ArchiveSource)>,
) -> Result<UrlMatches<'a>> {
  let path = pattern::request_path(&request.url, request.context_path.as_deref())?;
  let mut dispatcher = request.dispatcher.unwrap_or_else(|| "REQUEST".into());
  dispatcher.make_ascii_uppercase();
  if !matches!(dispatcher.as_str(), "REQUEST" | "FORWARD" | "INCLUDE" | "ERROR" | "ASYNC") {
    return Err(DecompError::illegal_argument("dispatcher must be REQUEST, FORWARD, INCLUDE, ERROR or ASYNC").into());
  }
  let mut method = request.method.unwrap_or_else(|| "ANY".into());
  method.make_ascii_uppercase();
  if method.is_empty() || !method.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
    return Err(DecompError::illegal_argument("expected an HTTP method such as GET or POST").into());
  }
  let mut groups: IndexMap<&Path, SmallVec<[Input<'a>; 1]>> = IndexMap::new();
  let mut selected = None;
  for (jar, archive) in archives {
    let root = deployment(&archive.path);
    if request.jar == Some(jar) {
      selected = Some(root);
    }
    let inputs = groups.entry(root).or_default();
    if archive.path == root || is_application_classes(&archive.path) {
      inputs.insert(0, (jar, &archive.index));
    } else {
      inputs.push((jar, &archive.index));
    }
  }
  if let Some(jar) = request.jar.filter(|_| selected.is_none()) {
    return Err(DecompError::illegal_argument(format!("unknown JAR ID: {jar}")).into());
  }
  let mut warnings = Vec::new();
  let mut results = Vec::new();
  for (root, inputs) in groups {
    if selected.is_some_and(|target| target != root) {
      continue;
    }
    if let Some(app) = application(&inputs, &path, &method, &dispatcher, &mut warnings)? {
      results.push(app);
    }
  }
  Ok(UrlMatches { path, method, dispatcher, hits: results.len(), results, warnings })
}

fn application<'a>(
  inputs: &[Input<'a>], path: &str, method: &str, dispatcher: &str, warnings: &mut Vec<RouteWarning<'a>>,
) -> Result<Option<Application<'a>>> {
  let Some(&(jar, _)) = inputs.first() else { return Ok(None) };
  let mut servlets = Vec::new();
  let mut conditional_servlets = Vec::new();
  let mut best = None;
  let mut spring_dispatcher = false;
  for &(id, index) in inputs {
    index.route_warnings(id, false, warnings)?;
    index.visit_routes(Some(true), |route| {
      spring_dispatcher |= !route.conditional && is_spring(route.owner);
      if let Some(rank) = pattern::servlet(route.path, path, false) {
        if route.conditional {
          conditional_servlets.push(index.route_hit(id, route)?);
          return Ok(());
        }
        if best < Some(rank) {
          best = Some(rank);
          servlets.clear();
        }
        if best == Some(rank) {
          servlets.push(index.route_hit(id, route)?);
        }
      }
      Ok(())
    })?;
  }

  let mut filters = Vec::new();
  let mut conditional_filters = Vec::new();
  let mut interceptors = Vec::new();
  let mut conditional_interceptors = Vec::new();
  let mut chains = security::Candidates::default();
  let mvc_path = handler_path(path, "spring", &servlets, spring_dispatcher)
    .filter(|_| servlets.is_empty() || servlets.iter().any(|s| is_spring(s.route.owner)));
  let mut candidates = Vec::new();
  for &(id, index) in inputs {
    index.visit_routes(Some(false), |route| {
      if route.security.is_some() {
        return chains.collect((id, index), route, path, mvc_path, method);
      }
      if route.kind == "filter" {
        chains.observe_proxy(route);
        if let Some(bound) = filter_binding(route, path, dispatcher, &servlets) {
          let hit = index.route_hit(id, bound)?;
          if bound.conditional {
            conditional_filters.push(hit);
          } else {
            filters.push(OrderedRoute { order: None, hit });
          }
        } else if !route.target_servlet.is_empty() {
          if let Some(bound) = filter_binding(route, path, dispatcher, &conditional_servlets) {
            conditional_filters.push(index.route_hit(id, Route { conditional: true, ..bound })?);
          }
        }
        return Ok(());
      }
      if let Some(mvc) = route.interceptor {
        let Some(relative) = mvc_path else { return Ok(()) };
        match interceptor_path(mvc, relative) {
          Ok(Some(pattern)) => {
            let hit = index.route_hit(id, Route { path: pattern, ..route })?;
            if route.conditional {
              conditional_interceptors.push(hit);
            } else {
              interceptors.push(OrderedRoute { order: None, hit });
            }
          }
          Ok(None) => {}
          Err(_) => warnings.push(RouteWarning { jar: id, source: route.source, message: "unsupported interceptor path pattern" }),
        }
        return Ok(());
      }
      let Some(verb) = method_score(route.http_method, method) else { return Ok(()) };
      let Some(relative) = handler_path(path, route.framework, &servlets, spring_dispatcher) else { return Ok(()) };
      let score = match pattern::handler(route.path, relative, route.framework) {
        Ok(Some(score)) => score,
        Ok(None) => return Ok(()),
        Err(_) => {
          warnings.push(RouteWarning { jar: id, source: route.source, message: "unsupported URL template or regex constraint" });
          return Ok(());
        }
      };
      candidates.push(Candidate { score, verb, hit: index.route_hit(id, route)? });
      Ok(())
    })?;
  }
  let controllers = select_handlers(candidates, method);
  let has_mvc_handler = controllers.iter().any(|h| h.route.framework == "spring"
    && !h.route.mapping.starts_with("org/springframework/web/reactive/"));
  let interceptor_order_known = order_interceptors(&mut interceptors);
  if !has_mvc_handler {
    // HandlerMapping builds a chain only after finding a handler. If only
    // a configurer was indexed, keep path matches visible as candidates.
    if controllers.is_empty() {
      for mut entry in interceptors.drain(..) {
        entry.hit.route.conditional = true;
        conditional_interceptors.push(entry.hit);
      }
    } else {
      interceptors.clear();
      conditional_interceptors.clear();
    }
  }
  let filter_order_known = order_filters(&mut filters);
  let security = chains.select(&filters)?;
  if security.is_empty() && servlets.is_empty() && filters.is_empty() && controllers.is_empty() && conditional_filters.is_empty()
    && conditional_servlets.is_empty() && conditional_interceptors.is_empty() {
    return Ok(None);
  }

  Ok(Some(Application { jar, filter_order_known, filters, security, servlets, conditional_filters, conditional_servlets,
    interceptor_order_known, interceptors, conditional_interceptors, controllers }))
}

fn is_spring(owner: &str) -> bool {
  owner.ends_with("/DispatcherServlet") || owner == "DispatcherServlet"
}

/// Servlet containers match on the full application path. A front controller
/// mapped to /api/* sees the path inside /api. An unrelated, more specific
/// servlet takes precedence over a configured DispatcherServlet.
fn handler_path<'a>(path: &'a str, framework: &str, servlets: &[RouteHit<'_>], spring_dispatcher: bool) -> Option<&'a str> {
  let front = servlets.iter().map(|hit| hit.route).find(|route| match framework {
    "spring" => is_spring(route.owner),
    "jaxrs" => route.owner.ends_with("/ServletContainer") || route.owner.ends_with("/HttpServletDispatcher") || route.owner.ends_with("/CXFServlet"),
    "cxf" => route.owner.ends_with("/CXFServlet"),
    "struts1" => route.owner.ends_with("/ActionServlet"),
    _ => false,
  });
  if framework == "spring" && spring_dispatcher && front.is_none() {
    return None;
  }
  if let Some(prefix) = front.and_then(|route| route.path.strip_suffix("/*")) {
    return pattern::strip_prefix(path, prefix);
  }
  if framework == "struts1" && front.is_some_and(|route| route.path.starts_with("*.")) {
    return path.rsplit_once('.').map(|(base, _)| base);
  }
  if framework == "struts2" {
    // The default Struts mapper accepts the conventional .action extension.
    // Do not remove arbitrary suffixes that might be part of an action name.
    return Some(path.strip_suffix(".action").unwrap_or(path));
  }
  Some(path)
}

fn method_score(declared: &str, requested: &str) -> Option<u8> {
  match (requested, declared) {
    ("ANY", _) => Some(0),
    (a, b) if a == b => Some(0),
    ("HEAD", "GET") => Some(1),
    (_, "ANY") => Some(2),
    _ => None,
  }
}

struct Candidate<'a> {
  score: Specificity,
  verb: u8,
  hit: RouteHit<'a>,
}

fn select_handlers<'a>(mut candidates: Vec<Candidate<'a>>, method: &str) -> Vec<RouteHit<'a>> {
  // When no verb was specified, GET and POST can legitimately have
  // different most-specific paths. Do not let one hide the other.
  let mut best = foldhash::HashMap::default();
  for candidate in &candidates {
    let route = candidate.hit.route;
    let verb = if method == "ANY" { route.http_method } else { method };
    let rank = (candidate.score, candidate.verb);
    let entry = best.entry((route.framework, verb)).or_insert(rank);
    *entry = (*entry).min(rank);
  }
  candidates.retain(|candidate| {
    let route = candidate.hit.route;
    let verb = if method == "ANY" { route.http_method } else { method };
    best.get(&(route.framework, verb)) == Some(&(candidate.score, candidate.verb))
  });
  candidates.sort_by_key(|candidate| (candidate.score, candidate.verb));
  candidates.into_iter().map(|candidate| candidate.hit).collect()
}

fn filter_binding<'a>(
  route: Route<'a>, path: &str, dispatcher: &str, servlets: &[RouteHit<'a>],
) -> Option<Route<'a>> {
  if !route.dispatchers.split(',').any(|value| value == dispatcher) {
    return None;
  }
  if route.target_servlet.is_empty() {
    return pattern::servlet(route.path, path, true).map(|_| route);
  }
  // URL expansion for list_routes may include a losing servlet pattern.
  // Only bind to the selected registration, even across exploded WAR inputs.
  let servlet = servlets.iter().find(|hit| {
    (route.target_servlet == "*" || route.target_servlet == hit.route.registration)
      && (route.target_resolved != Some(true) || route.path == hit.route.path)
  })?;
  Some(Route { path: servlet.route.path, target_resolved: Some(true), ..route })
}

fn interceptor_path<'a>(mvc: super::MvcRegistration<'a>, path: &str) -> Result<Option<&'a str>> {
  for pattern in mvc.exclude_patterns.iter() {
    if pattern::handler(pattern, path, "spring")?.is_some() {
      return Ok(None);
    }
  }
  for pattern in mvc.include_patterns.iter() {
    if pattern::handler(pattern, path, "spring")?.is_some() {
      return Ok(Some(pattern));
    }
  }
  Ok(None)
}

fn order_interceptors(entries: &mut [OrderedRoute<'_>]) -> bool {
  // AbstractHandlerMapping detects MappedInterceptor beans before adapting
  // the interceptors configured by WebMvcConfigurer. Java order values only
  // affect the latter phase, even for Integer.MIN_VALUE.
  if !entries.iter().any(|e| e.hit.route.order_source == "xml") {
    return order_java_interceptors(entries, 0);
  }
  entries.sort_unstable_by_key(|entry| entry.hit.route.order_source != "xml");
  let boundary = entries.partition_point(|entry| entry.hit.route.order_source == "xml");
  let (xml, java) = entries.split_at_mut(boundary);
  fn origin<'a>(e: &OrderedRoute<'a>) -> (usize, Option<&'a str>) {
    (e.hit.jar, e.hit.route.interceptor.map(|m| m.xml_root))
  }
  xml.sort_unstable_by_key(|e| (origin(e), e.hit.route.interceptor.map(|m| m.registration_order)));
  let xml_known = xml.first().is_none_or(|first| xml.iter().all(|e| origin(e) == origin(first)));
  if xml_known {
    for (i, entry) in xml.iter_mut().enumerate() {
      entry.order = Some(i + 1);
    }
  }
  let java_known = order_java_interceptors(java, boundary);
  xml_known && java_known
}

fn order_java_interceptors(entries: &mut [OrderedRoute<'_>], mut offset: usize) -> bool {
  // InterceptorRegistry's stable sort preserves registration order on ties.
  // Configurer order matters only when two registrations share the same order.
  let key = |entry: &OrderedRoute<'_>| {
    let route = entry.hit.route;
    (route.spring_order.is_none(), route.spring_order, route.interceptor.and_then(|m| m.configurer_order))
  };
  entries.sort_unstable_by_key(|entry| {
    let r = entry.hit.route;
    (key(entry), entry.hit.jar, r.source, r.interceptor.map(|m| m.registration_order))
  });
  if entries.len() > 1 && entries.iter().any(|entry| entry.hit.route.spring_order.is_none()) {
    return false;
  }
  let mut known = true;
  for group in entries.chunk_by_mut(|a, b| key(a) == key(b)) {
    let Some(first) = group.first() else { continue };
    if group.iter().any(|e| e.hit.jar != first.hit.jar || e.hit.route.source != first.hit.route.source) {
      known = false;
    } else {
      for (i, entry) in group.iter_mut().enumerate() {
        entry.order = Some(offset + i + 1);
      }
    }
    offset += group.len();
  }
  known
}

fn order_filters(filters: &mut Vec<OrderedRoute<'_>>) -> bool {
  // Servlet §6.2.4 applies the URL phase first, even for a lower-order named filter.
  // Dynamic mappings are inserted on either side of the declarative mappings.
  let group = |filter: &OrderedRoute<'_>| {
    let r = filter.hit.route;
    (!r.target_servlet.is_empty(), match r.match_after { Some(false) => 0, None => 1, Some(true) => 2 })
  };
  filters.sort_unstable_by_key(|filter| {
    let r = filter.hit.route;
    (group(filter), r.spring_order.is_none(), r.spring_order, r.mapping_order.is_none(),
      filter.hit.jar, r.source, r.mapping_order, r.registration, r.path)
  });
  let mut seen = HashSet::default();
  filters.retain(|filter| {
    let r = filter.hit.route;
    seen.insert(if r.registration.is_empty() { r.owner } else { r.registration })
  });

  let mut ordered = true;
  let mut offset = 0;
  for phase in filters.chunk_by_mut(|a, b| group(a).0 == group(b).0) {
    if phase.len() > 1 && phase.iter().any(|f| {
      let r = f.hit.route;
      r.match_after.is_none() && (!r.order_source.is_empty() || r.mapping.contains('#'))
    }) {
      // A dynamic mapping whose insertion point is unknown can move the entire phase.
      ordered = false;
      offset += phase.len();
      continue;
    }
    for part in phase.chunk_by_mut(|a, b| group(a) == group(b)) {
      let Some(first) = part.first() else { continue };
      let spring = first.hit.route.match_after.is_some();
      let uncertain = part.len() > 1 && part.iter().any(|f| {
        if spring {
          f.hit.route.spring_order.is_none()
        } else {
          f.hit.jar != first.hit.jar || f.hit.route.source != first.hit.route.source || f.hit.route.mapping_order.is_none()
        }
      });
      if uncertain {
        ordered = false;
        offset += part.len();
        continue;
      }
      // Tied beans can depend on discovery order. Preserve the known positions
      // on both sides of a tie, without inventing an order within it.
      for peers in part.chunk_by_mut(|a, b| spring && a.hit.route.spring_order == b.hit.route.spring_order) {
        if let [single] = peers {
          single.order = Some(offset + 1);
        } else {
          ordered = false;
        }
        offset += peers.len();
      }
    }
  }
  ordered
}
