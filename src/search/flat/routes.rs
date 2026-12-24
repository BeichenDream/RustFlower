mod mvc;
mod security;

use std::path::Path;

use foldhash::{HashMap, HashSet};
use smallvec::SmallVec;
use zerocopy::byteorder::little_endian::U32;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::super::routes::{join_path, ListRoutes, MvcRegistration, Patterns, Route, RouteHit, RouteWarning, SecurityRegistration};
use super::super::scope::application_entry;
use super::{invalid_id, text, Builder, FlatCollection, Result, NO_NAME};

const MAX_BINDINGS: usize = 65_536;

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(super) struct InterceptorRow {
  include: U32,
  exclude: U32,
  registration_order: U32,
  // The Java configurer's signed order, or the XML registration root's name ID.
  origin: U32,
}

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(super) struct SecurityRow {
  matcher: U32,
  patterns: U32,
  anchor: U32,
  registration_order: U32,
  slot: U32,
  default_web_security: u8,
}

/// Strings point into the same UTF-8 pool used for class and method lookups.
#[derive(Clone, Copy, Eq, PartialEq, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub(super) struct RouteRow {
  path: U32,
  http_method: U32,
  framework: U32,
  kind: U32,
  owner: U32,
  name: U32,
  descriptor: U32,
  source: U32,
  mapping: U32,
  registration: U32,
  target_servlet: U32,
  dispatchers: U32,
  // Descriptor positions and Spring order values are mutually exclusive.
  order: U32,
  order_source: U32,
  // Index into the table for this mapping kind, or NO_NAME.
  details: U32,
  match_after: u8,
  conditional: u8,
}

impl Builder {
  pub(super) fn index_routes(
    &mut self, entry: &str, read: impl FnOnce(&mut dyn FnMut(Route<'_>) -> Result<()>) -> Result<()>,
  ) -> Result<()> {
    let start = self.routes.len();
    let mut emit = |route: Route<'_>| -> Result<()> {
      // An array of class paths and an array of method paths form a Cartesian product.
      if self.routes.len() - start >= MAX_BINDINGS {
        return Err(crate::DecompError::index("route expansion exceeds 65536 declarations in one entry").into());
      }
      let details = if let Some(mvc) = route.interceptor {
        let id = U32::new(u32::try_from(self.interceptors.len())?);
        let include = self.name(mvc.include_patterns.0)?;
        let exclude = self.name(mvc.exclude_patterns.0)?;
        let origin = match mvc.configurer_order {
          Some(order) => U32::new(order.cast_unsigned()),
          None => self.name(mvc.xml_root)?,
        };
        self.interceptors.push(InterceptorRow {
          include, exclude, registration_order: U32::new(mvc.registration_order), origin,
        });
        id
      } else if let Some(s) = route.security {
        let id = U32::new(u32::try_from(self.security.len())?);
        let matcher = self.name(s.matcher)?;
        let patterns = self.name(s.matcher_patterns.0)?;
        let anchor = self.name(s.anchor)?;
        self.security.push(SecurityRow {
          matcher, patterns, anchor,
          registration_order: U32::new(s.registration_order.unwrap_or_default()),
          slot: U32::new(s.slot.unwrap_or(i32::MAX).cast_unsigned()),
          default_web_security: u8::from(s.default_web_security),
        });
        id
      } else { NO_NAME };
      let row = RouteRow {
        details,
        path: self.optional_name(route.target_servlet.is_empty().then_some(route.path))?,
        http_method: self.name(route.http_method)?,
        framework: self.name(route.framework)?,
        kind: self.name(route.kind)?,
        owner: self.name(route.owner)?,
        name: self.name(route.name)?,
        descriptor: self.name(route.descriptor)?,
        source: self.name(route.source)?,
        mapping: self.name(route.mapping)?,
        registration: self.name(route.registration)?,
        target_servlet: self.name(route.target_servlet)?,
        dispatchers: self.name(route.dispatchers)?,
        order: U32::new(route.spring_order.map_or_else(|| route.mapping_order.unwrap_or_default(), i32::cast_unsigned)),
        order_source: self.name(route.order_source)?,
        match_after: match route.match_after { None => 0, Some(false) => 1, Some(true) => 2 },
        conditional: u8::from(route.conditional),
      };
      self.routes.push(row);
      Ok(())
    };
    if let Err(error) = read(&mut emit) {
      // An optional deployment descriptor must not prevent ordinary class searches.
      let source = self.name(entry)?;
      let message = self.name(&error.to_string())?;
      self.route_warnings.push([source, message]);
    }
    Ok(())
  }
}

impl RouteRow {
  fn fields(&self) -> [U32; 12] {
    [
      self.path, self.http_method, self.framework, self.kind, self.owner, self.name,
      self.descriptor, self.source, self.mapping, self.registration, self.target_servlet, self.dispatchers,
    ]
  }
}

impl Builder {
  fn route_text(&self, id: U32) -> Result<&str> {
    Ok(self.names.entries.get(id.get() as usize).ok_or_else(invalid_id)?.as_str())
  }

  /// Boot adapts Spring-managed Filter instances after processing explicit
  /// registrations. Only a filter instance's class hierarchy supplies @Order.
  /// RegistrationBean implements Ordered itself and defaults to i32::MAX.
  fn resolve_spring_filters(&mut self) -> Result<()> {
    let mut orders = HashMap::default();
    let mut wrapped = HashSet::default();
    let mut active = false;
    self.routes.retain(|row| {
      let kind = self.names.entries.get(row.kind.get() as usize).map(|s| s.as_str());
      match kind {
        Some("spring-order") => { orders.insert(row.owner, row.order); }
        Some("spring-wrapped") => { wrapped.insert((row.owner, row.registration)); }
        _ => {
          active |= kind == Some("spring-auto") || kind == Some("filter") &&
            self.names.entries.get(row.order_source.get() as usize).is_some_and(|s| !s.is_empty());
          return true;
        }
      }
      false
    });
    if !active { return Ok(()); }
    let auto = self.name("spring-auto")?;
    let filter = self.name("filter")?;
    let empty = self.name("")?;
    let request = self.name("REQUEST")?;
    let all = self.name("REQUEST,FORWARD,INCLUDE,ERROR,ASYNC")?;
    let annotation = self.name("@Order")?;
    let default = self.name("default")?;
    let unknown = self.name("unknown")?;
    let object = self.name("java/lang/Object")?;
    let types: HashMap<_, _> = self.metadata.iter()
      .filter(|m| m.interfaces_start != m.interfaces_end || m.parent != object && m.parent != NO_NAME)
      .map(|m| (m.name, m)).collect();
    self.routes.retain_mut(|row| {
      let automatic = row.kind == auto;
      if !automatic && (row.kind != filter || row.order_source == empty || row.dispatchers != empty) {
        return true;
      }
      if automatic && (wrapped.contains(&(row.owner, empty)) || wrapped.contains(&(row.owner, row.registration))) {
        return false;
      }
      let mut pending = SmallVec::<[U32; 8]>::new();
      pending.push(row.owner);
      let mut order = None;
      let mut ordered = false;
      let mut is_filter = false;
      let mut once = false;
      let mut index = 0;
      while let Some(&id) = pending.get(index) {
        index += 1;
        order = order.or_else(|| orders.get(&id).copied());
        match self.names.entries.get(id.get() as usize).map(|s| s.as_str()) {
          Some("javax/servlet/Filter" | "jakarta/servlet/Filter" | "javax/servlet/GenericFilter"
            | "jakarta/servlet/GenericFilter" | "org/springframework/web/filter/GenericFilterBean") => is_filter = true,
          Some("org/springframework/web/filter/OncePerRequestFilter") => { is_filter = true; once = true; }
          Some("org/springframework/core/Ordered" | "org/springframework/core/PriorityOrdered") => ordered = true,
          _ => {}
        }
        if let Some(m) = types.get(&id) {
          let interfaces = self.interfaces.get(m.interfaces_start.get() as usize..m.interfaces_end.get() as usize).unwrap_or_default();
          for parent in std::iter::once(m.parent).chain(interfaces.iter().copied()) {
            if parent != NO_NAME && parent != object && !pending.contains(&parent) {
              pending.push(parent);
            }
          }
        }
      }
      if automatic {
        if !is_filter { return false; }
        row.kind = filter;
        row.match_after = 1;
        row.order_source = if ordered { unknown } else if order.is_some() { annotation } else { default };
        row.order = order.unwrap_or(U32::new(i32::MAX.cast_unsigned()));
      }
      row.dispatchers = if once { all } else { request };
      true
    });
    Ok(())
  }

  /// Resolve Spring composed mappings, JAX-RS HTTP method annotations and
  /// the application base after the last class in this input has been read.
  fn resolve_annotations(&mut self) -> Result<()> {
    let mut aliases: HashMap<(U32, U32), Vec<RouteRow>> = HashMap::default();
    let mut pending = Vec::new();
    let mut applications = Vec::new();
    let mut explicit_servlet = false;
    self.routes.retain(|row| {
      let name = |id: U32| self.names.entries.get(id.get() as usize).map(|s| s.as_str());
      match name(row.kind) {
        Some("annotation") => aliases.entry((row.framework, row.owner)).or_default().push(*row),
        Some("annotation-use") => pending.push(*row),
        Some("application") => applications.push((row.path, row.source)),
        Some("servlet") => {
          explicit_servlet |= name(row.owner).is_some_and(|owner| owner.ends_with("/ServletContainer")
            || owner.ends_with("/HttpServletDispatcher") || owner.ends_with("/CXFServlet"));
          return true;
        }
        _ => return true,
      }
      false
    });
    if !aliases.is_empty() && !pending.is_empty() {
      let handler = self.name("handler")?;
      let empty = self.name("")?;
      let start = self.routes.len();
      'usages: for row in pending {
        let Some(definitions) = aliases.get(&(row.framework, row.mapping)) else { continue };
        for def in definitions {
          if self.routes.len() - start >= MAX_BINDINGS {
            let message = self.name("too many composed route declarations in one input")?;
            self.route_warnings.push([row.source, message]);
            break 'usages;
          }
          let suffix = if row.path == empty { def.path } else { row.path };
          let path = join_path(self.route_text(row.registration)?, self.route_text(suffix)?);
          let path = self.name(&path)?;
          self.routes.push(RouteRow { kind: handler, registration: empty, path, http_method: def.http_method, ..row });
        }
      }
    }
    if explicit_servlet || applications.is_empty() {
      return Ok(());
    }
    applications.sort_unstable_by_key(|(path, _)| path.get());
    applications.dedup_by_key(|(path, _)| path.get());
    let Some(&(prefix, source)) = applications.first() else { return Ok(()) };
    if applications.len() > 1 {
      let warning = self.name("multiple JAX-RS application paths, showing resource-relative declarations")?;
      self.route_warnings.push([source, warning]);
      return Ok(());
    }
    let framework = self.name("jaxrs")?;
    for i in 0..self.routes.len() {
      let row = self.routes.get(i).ok_or_else(invalid_id)?;
      if row.framework == framework {
        let path = join_path(self.route_text(prefix)?, self.route_text(row.path)?);
        let path = self.name(&path)?;
        self.routes.get_mut(i).ok_or_else(invalid_id)?.path = path;
      }
    }
    Ok(())
  }

  /// Bind filters after reading all fragments, including servlet declarations
  /// that occur later in the archive. Only the path ID varies between bindings.
  pub(super) fn finish_routes(&mut self) -> Result<()> {
    if self.routes.is_empty() {
      return Ok(());
    }
    self.resolve_xml_interceptors()?;
    self.resolve_security_slots()?;
    self.resolve_spring_filters()?;
    self.resolve_annotations()?;
    if self.routes.iter().any(|row| row.path == NO_NAME) {
      let mut servlets: HashMap<U32, Vec<U32>> = HashMap::default();
      let wildcard = self.name("*")?;
      let servlet = self.name("servlet")?;
      let include_all = self.routes.iter().any(|row| row.target_servlet == wildcard);
      for row in self.routes.iter().filter(|row| row.kind == servlet) {
        servlets.entry(row.registration).or_default().push(row.path);
        if include_all {
          servlets.entry(wildcard).or_default().push(row.path);
        }
      }
      for paths in servlets.values_mut() {
        paths.sort_unstable_by_key(|path| path.get());
        paths.dedup();
      }
      let original = self.routes.len();
      let mut remaining = MAX_BINDINGS;
      for index in 0..original {
        let row = self.routes.get_mut(index).ok_or_else(invalid_id)?;
        if row.path != NO_NAME {
          continue;
        }
        let Some((first, others)) = servlets.get(&row.target_servlet).and_then(|paths| paths.split_first()) else {
          continue;
        };
        if others.len() > remaining {
          let source = row.source;
          let message = self.name("too many servlet URL bindings in one input")?;
          self.route_warnings.push([source, message]);
          break;
        }
        remaining -= others.len();
        row.path = *first;
        let template = *row;
        self.routes.extend(others.iter().map(|&path| RouteRow { path, ..template }));
      }
    }

    // The session visits inputs by stable ID, so a page can be streamed in
    // display order without allocating or sorting all the matching routes.
    let name = |id: U32| self.names.entries.get(id.get() as usize).map(|value| value.as_str());
    self.routes.sort_unstable_by(|a, b| {
      a.fields().into_iter().map(name).cmp(b.fields().into_iter().map(name))
        .then_with(|| a.details.get().cmp(&b.details.get()))
        .then_with(|| a.order.get().cmp(&b.order.get()))
    });
    // Identical mappings invoke the same filter once, at its earliest position.
    self.routes.dedup_by_key(|row| (row.fields(), row.details));
    Ok(())
  }
}

impl FlatCollection {
  pub(crate) fn collect_routes<'a>(
    &'a self, jar: usize, path: &Path, request: &ListRoutes, hits: &mut usize,
    results: &mut Vec<RouteHit<'a>>, warnings: &mut Vec<RouteWarning<'a>>,
  ) -> Result<()> {
    self.route_warnings(jar, request.scope.app_only, warnings)?;
    let scope = &request.scope;
    self.visit_routes(None, |route| {
      if request.matches(&route) && scope.includes(jar, path, route.source, Some(route.owner)) {
        *hits += 1;
        if *hits > scope.offset && scope.limit.is_none_or(|limit| results.len() < limit.get()) {
          results.push(self.route_hit(jar, route)?);
        }
      }
      Ok(())
    })
  }

  pub(crate) fn route_warnings<'a>(&'a self, jar: usize, app_only: bool, warnings: &mut Vec<RouteWarning<'a>>) -> Result<()> {
    if self.tables.route_warnings.len() == 0 {
      return Ok(());
    }
    let names = self.tables.names.view(&self.map)?;
    let get = |id| text(&names, id).ok_or_else(invalid_id);
    for &[source, message] in self.tables.route_warnings.rows::<[U32; 2]>(&self.map)? {
      let source = get(source)?;
      if !app_only || application_entry(source) {
        warnings.push(RouteWarning { jar, source, message: get(message)? });
      }
    }
    Ok(())
  }

  /// URL dispatch selects the servlet before evaluating name-bound filters and controllers.
  /// Read the kind first so the other pass only borrows the strings it needs.
  pub(crate) fn visit_routes<'a>(
    &'a self, servlets: Option<bool>, mut visit: impl FnMut(Route<'a>) -> Result<()>,
  ) -> Result<()> {
    if self.tables.routes.len() == 0 {
      return Ok(());
    }
    let names = self.tables.names.view(&self.map)?;
    let get = |id| text(&names, id).ok_or_else(invalid_id);
    let interceptors = self.tables.interceptors.rows::<InterceptorRow>(&self.map)?;
    let security_rows = self.tables.security.rows::<SecurityRow>(&self.map)?;
    for row in self.tables.routes.rows::<RouteRow>(&self.map)? {
      let kind = get(row.kind)?;
      if servlets.is_some_and(|only| only != (kind == "servlet")) {
        continue;
      }
      let target_servlet = get(row.target_servlet)?;
      let order_source = get(row.order_source)?;
      let security = if matches!(kind, "security_chain" | "security_filter") {
        let s = security_rows.get(row.details.get() as usize).ok_or_else(invalid_id)?;
        let slot = s.slot.get().cast_signed();
        Some(SecurityRegistration {
          matcher: get(s.matcher)?, matcher_patterns: Patterns(get(s.patterns)?), anchor: get(s.anchor)?,
          default_web_security: s.default_web_security != 0,
          registration_order: (s.registration_order.get() != 0).then_some(s.registration_order.get()),
          slot: (slot != i32::MAX).then_some(slot),
        })
      } else { None };
      let interceptor = if row.details == NO_NAME || security.is_some() { None } else {
        let mvc = interceptors.get(row.details.get() as usize).ok_or_else(invalid_id)?;
        Some(MvcRegistration {
          include_patterns: Patterns(get(mvc.include)?), exclude_patterns: Patterns(get(mvc.exclude)?),
          registration_order: mvc.registration_order.get(),
          configurer_order: (order_source != "xml").then_some(mvc.origin.get().cast_signed()),
          xml_root: if order_source == "xml" { get(mvc.origin)? } else { "" },
        })
      };
      let route = Route {
        interceptor, security,
        path: if row.path == NO_NAME { "" } else { get(row.path)? },
        http_method: get(row.http_method)?, framework: get(row.framework)?,
        kind, owner: get(row.owner)?, name: get(row.name)?, descriptor: get(row.descriptor)?,
        source: get(row.source)?, mapping: get(row.mapping)?, registration: get(row.registration)?,
        target_servlet, target_resolved: (!target_servlet.is_empty()).then_some(row.path != NO_NAME),
        dispatchers: get(row.dispatchers)?,
        mapping_order: (order_source.is_empty() && row.order.get() != 0).then_some(row.order.get()),
        spring_order: (!matches!(order_source, "" | "unknown" | "xml")).then_some(row.order.get().cast_signed()),
        order_source,
        match_after: (row.match_after != 0).then_some(row.match_after == 2),
        conditional: row.conditional != 0,
      };
      visit(route)?;
    }
    Ok(())
  }

  pub(crate) fn route_hit<'a>(&'a self, jar: usize, route: Route<'a>) -> Result<RouteHit<'a>> {
    let entry = if route.source.ends_with(".class") && route.kind != "security_filter" && !route.mapping.contains('#') {
      Some(route.source)
    } else if route.owner.is_empty() {
      None
    } else if let Some((library, _)) = route.source.rsplit_once("!/") {
      self.catalog()?.definitions(route.owner).find(|class| class.entry.rsplit_once("!/").is_some_and(|(jar, _)| jar == library))
        .map(|class| class.entry)
    } else {
      self.catalog()?.library_entry(route.owner)
    };
    Ok(RouteHit { jar, route, entry })
  }
}
