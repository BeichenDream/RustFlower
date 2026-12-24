use std::io::{self, Write};

use super::super::call_chain::{CallChains, CallMethod};
use super::super::model::{Hit, ReferencedTarget};
use super::super::modifiers;
use super::super::refresh::RefreshOutcome;
use super::super::routes::{Route, RouteHit, SecurityChain};
use super::super::session::{AddedJar, DirectoryJarResult, Reply};
use super::style::{Theme, ACCENT, DETAIL, ERROR, SUCCESS, SUMMARY, TITLE, WARNING};

fn write_registration(output: &mut dyn Write, route: &Route<'_>) -> io::Result<()> {
  if route.conditional {
    write!(output, " conditional=true")?;
  }
  if let Some(mvc) = route.interceptor.filter(|m| !m.xml_root.is_empty()) {
    write!(output, " xml_order={} ({})", mvc.registration_order, route.mapping)?;
  } else if let Some(order) = route.spring_order {
    write!(output, " spring_order={order} ({})", route.order_source)?;
  } else if !route.order_source.is_empty() {
    write!(output, " spring_order=?")?;
  }
  if route.match_after == Some(true) {
    write!(output, " match_after=true")?;
  }
  if let Some(s) = route.security {
    if s.registration_order.is_some() {
      write!(output, " {}", route.mapping)?;
      if !s.anchor.is_empty() { write!(output, " {}", s.anchor)?; }
    } else {
      write!(output, " matcher={}", s.matcher)?;
    }
    if s.matcher_patterns.iter().nth(1).is_some() {
      write!(output, " patterns={:?}", s.matcher_patterns)?;
    }
  }
  if let Some(mvc) = route.interceptor {
    if mvc.include_patterns.iter().nth(1).is_some() {
      write!(output, " include={:?}", mvc.include_patterns)?;
    }
    if !mvc.exclude_patterns.0.is_empty() {
      write!(output, " exclude={:?}", mvc.exclude_patterns)?;
    }
  }
  if route.registration.is_empty() {
    return Ok(());
  }
  if let Some((site, pc)) = route.registration.rsplit_once('@').filter(|_| route.mapping.contains('#')) {
    let method = site.split_once('(').map_or(site, |(name, _)| name);
    return write!(output, " registered={method}@{pc}");
  }
  write!(output, " name={}", route.registration)
}

fn write_security_chain(output: &mut dyn Write, chain: &SecurityChain<'_>, nested: bool) -> io::Result<()> {
  let indent = if nested { "    " } else { "  " };
  let candidate = if chain.declaration.route.conditional { "Conditional " } else { "" };
  write!(output, "{indent}{candidate}SecurityFilterChain (explicit filters) ")?;
  write_mapping(output, &chain.declaration)?;
  if !chain.filter_order_known {
    writeln!(output, "{indent}  ? = shared or unresolved filter position")?;
  }
  for filter in &chain.filters {
    let route = filter.hit.route;
    write!(output, "{indent}  SecurityFilter ")?;
    if let Some(order) = filter.order { write!(output, "{order}")?; } else { write!(output, "?")?; }
    let owner = if route.owner.is_empty() { "(unresolved)" } else { route.owner };
    write!(output, "  {owner} {}", route.mapping)?;
    if let Some(info) = route.security.filter(|s| !s.anchor.is_empty()) { write!(output, " {}", info.anchor)?; }
    writeln!(output)?;
  }
  Ok(())
}

fn write_mapping(output: &mut dyn Write, hit: &RouteHit<'_>) -> io::Result<()> {
  let route = hit.route;
  let path = if route.path.is_empty() { "(context root)" } else { route.path };
  write!(output, "[{}] {} {} {}", hit.jar, route.http_method, path, route.owner)?;
  if !route.name.is_empty() {
    write!(output, ".{}{}", route.name, route.descriptor)?;
  }
  write_registration(output, &route)?;
  if !route.target_servlet.is_empty() {
    write!(output, " servlet={}", route.target_servlet)?;
  }
  writeln!(output, " ({})", route.source)
}

pub(super) fn write_reply(output: &mut dyn Write, reply: Reply<'_>, theme: Theme) -> io::Result<()> {
  match reply {
    Reply::Workspaces { current, total, workspaces } => {
      writeln!(output, "{}", theme.paint(SUMMARY, format_args!("{} of {total} workspaces", workspaces.len())))?;
      for workspace in workspaces {
        let selected = if Some(workspace.name.as_str()) == current { " (current)" } else { "" };
        writeln!(output, "{}{}", theme.paint(ACCENT, workspace.name), theme.paint(DETAIL, selected))?;
      }
    }
    Reply::CurrentWorkspace { current: None, .. } => writeln!(output, "{}", theme.paint(WARNING, "No workspace selected"))?,
    Reply::CurrentWorkspace { current: Some(name), loaded, unavailable }
    | Reply::WorkspaceSelected { name, loaded, unavailable } => {
      writeln!(output, "Workspace {}: {loaded} loaded, {unavailable} unavailable", theme.paint(SUMMARY, name))?;
    }
    Reply::Added(jar) => write_added(output, &jar, theme)?,
    Reply::AddedDirectory(report) => {
      for result in report.results {
        match result {
          DirectoryJarResult::Added(jar) => write_added(output, &jar, theme)?,
          DirectoryJarResult::Failed { path, error } => writeln!(output, "{} {}: {error}", theme.paint(ERROR, "Failed"), path.display())?,
        }
      }
      for error in report.scan_errors {
        let path = error.path.as_deref().unwrap_or(&report.path);
        writeln!(output, "{} {}: {}", theme.paint(WARNING, "Could not scan"), path.display(), error.error)?;
      }
      writeln!(output, "{}, {}, {}",
        theme.paint(SUCCESS, format_args!("{} added", report.added)),
        theme.paint(DETAIL, format_args!("{} already loaded", report.already_loaded)),
        theme.paint(if report.failed == 0 { DETAIL } else { ERROR }, format_args!("{} failed", report.failed)),
      )?;
    }
    Reply::Refreshed(report) => {
      for item in report.results {
        let (action, style, error) = match &item.outcome {
          RefreshOutcome::Added => ("Added", SUCCESS, None),
          RefreshOutcome::Updated => ("Updated", SUCCESS, None),
          RefreshOutcome::Removed => ("Removed", WARNING, None),
          RefreshOutcome::Unchanged => continue,
          RefreshOutcome::Failed { error } => ("Failed", ERROR, Some(error)),
        };
        write!(output, "{} ", theme.paint(style, action))?;
        if let Some(jar) = item.jar {
          write!(output, "[{jar}] ")?;
        }
        write!(output, "{}", item.path.display())?;
        if let Some(error) = error {
          write!(output, ": {error}")?;
        }
        writeln!(output)?;
      }
      for error in report.scan_errors {
        writeln!(output, "{} {}: {}", theme.paint(WARNING, "Could not scan"), error.path.as_deref().map(std::path::Path::display).map_or_else(|| "directory".to_owned(), |path| path.to_string()), error.error)?;
      }
      writeln!(output, "{} added, {} updated, {} removed, {} unchanged, {} failed",
        report.added, report.updated, report.removed, report.unchanged, report.failed)?;
    }
    Reply::Removed { jar, path } => writeln!(output, "{} [{jar}] {}", theme.paint(WARNING, "Unloaded"), path.display())?,
    Reply::Jars { jars } => {
      if jars.is_empty() {
        writeln!(output, "{}", theme.paint(DETAIL, "No JARs loaded"))?;
      }
      for info in jars {
        writeln!(output, "{} {}", theme.paint(ACCENT, format_args!("[{}]", info.jar)), info.path.display())?;
      }
    }
    Reply::Classes { hits, results } => {
      for entry in results {
        write!(output, "[{}] ", entry.jar)?;
        write_modifiers(output, modifiers::class_names(entry.access_flags))?;
        writeln!(output, "{}  {}", theme.paint(ACCENT, entry.name), theme.paint(DETAIL, entry.entry))?;
      }
      write_page(output, hits, "classes", None, theme)?;
    }
    Reply::Methods { hits, results } => {
      for method in results {
        write!(output, "[{}] ", method.jar)?;
        write_modifiers(output, modifiers::method_names(method.access_flags))?;
        writeln!(output, "{}  {}",
          theme.paint(ACCENT, format_args!("{}.{}{}", method.owner, method.name, method.descriptor)),
          theme.paint(DETAIL, method.entry),
        )?;
      }
      write_page(output, hits, "methods", None, theme)?;
    }
    Reply::Results { hits, next_offset, results } => {
      for hit in results {
        match hit {
          Hit::String { jar, entry, constant, value } => writeln!(output, "[{jar}] {entry} #{constant} {}", theme.paint(WARNING, format_args!("{value:?}")))?,
          Hit::Subtype { jar, entry, name, interface, abstract_ } => {
            let kind = if interface {
              "interface"
            } else if abstract_ {
              "abstract class"
            } else {
              "class"
            };
            writeln!(output, "[{jar}] {kind} {}  {}", theme.paint(ACCENT, name), theme.paint(DETAIL, entry))?;
          }
          Hit::Reference { jar, entry, name, descriptor, pc, opcode, via_hierarchy, target, .. } => {
            write!(output, "[{jar}] {entry}::{name}{descriptor} @{pc} (opcode {opcode}) -> ")?;
            write_target(output, &target, theme)?;
            let mark = if via_hierarchy { " [dispatch]" } else { "" };
            writeln!(output, "{mark}")?;
          }
        }
      }
      write_page(output, hits, "matches", next_offset, theme)?;
    }
    Reply::ClassInfo { hits, results } => {
      for class in results {
        let active = if class.active { " [active]" } else { "" };
        write!(output, "[{}] ", class.jar)?;
        write_modifiers(output, modifiers::class_names(class.access_flags))?;
        writeln!(output, "{} {}{active}", theme.paint(ACCENT, class.name), class.entry)?;
        writeln!(output, "  input {}", class.path.display())?;
        if let Some(parent) = class.parent {
          writeln!(output, "  extends {parent}")?;
        }
        if !class.interfaces.is_empty() {
          writeln!(output, "  interfaces {}", class.interfaces.join(", "))?;
        }
        for field in class.fields {
          write!(output, "  field ")?;
          write_modifiers(output, modifiers::field_names(field.access_flags))?;
          writeln!(output, "{}:{}", field.name, field.descriptor)?;
        }
        for method in class.methods {
          write!(output, "  method ")?;
          write_modifiers(output, modifiers::method_names(method.access_flags))?;
          writeln!(output, "{}{}", method.name, method.descriptor)?;
        }
      }
      write_page(output, hits, "definitions", None, theme)?;
    }
    Reply::OutgoingCalls { hits, next_offset, results } => {
      for call in results {
        write!(output, "[{}] {}::{}{} @{} (opcode {}) -> ", call.jar, call.entry, call.method, call.descriptor, call.pc, call.opcode)?;
        if call.dynamic {
          write!(output, "{}", theme.paint(ACCENT, format_args!("invokedynamic {}{}", call.target_method, call.target_descriptor)))?;
        } else {
          write!(output, "{}", theme.paint(ACCENT, format_args!("{}.{}{}", call.target_owner, call.target_method, call.target_descriptor)))?;
        }
        if let Some(resolved) = call.resolved {
          write!(output, " [{}] {}", resolved.jar, resolved.entry)?;
        }
        writeln!(output)?;
      }
      write_page(output, hits, "calls", next_offset, theme)?;
    }
    Reply::UrlMatches(reply) => {
      writeln!(output, "{} {}  dispatcher={}", theme.paint(ACCENT, reply.method), reply.path, reply.dispatcher)?;
      for app in reply.results {
        writeln!(output, "{}", theme.paint(TITLE, format_args!("Application [{}]", app.jar)))?;
        if !app.filter_order_known {
          writeln!(output, "{}", theme.paint(WARNING, "  ? = order unknown (tied or dynamic order, annotations or merged descriptors)"))?;
        }
        let chains = || app.security.security_chain.as_deref().into_iter()
          .chain(&app.security.conditional_security_chains);
        for filter in app.filters {
          if let Some(order) = filter.order {
            write!(output, "  Filter {order}  ")?;
          } else {
            write!(output, "  Filter ?  ")?;
          }
          write_mapping(output, &filter.hit)?;
          if let Some(order) = filter.order {
            for chain in chains().filter(|chain| chain.proxy_order == Some(order)) {
              write_security_chain(output, chain, true)?;
            }
          }
        }
        for chain in chains().filter(|chain| chain.proxy_order.is_none()) {
          write_security_chain(output, chain, false)?;
        }
        for servlet in app.servlets {
          write!(output, "  Servlet   ")?;
          write_mapping(output, &servlet)?;
        }
        if !app.interceptor_order_known && !app.interceptors.is_empty() {
          writeln!(output, "{}", theme.paint(WARNING, "  ? = interceptor order depends on XML loading, runtime values or configurer order"))?;
        }
        for interceptor in app.interceptors {
          if let Some(order) = interceptor.order {
            write!(output, "  Interceptor {order}  ")?;
          } else {
            write!(output, "  Interceptor ?  ")?;
          }
          write_mapping(output, &interceptor.hit)?;
        }
        for handler in app.controllers {
          let kind = match handler.route.kind {
            "handler" => "Controller",
            "action" => "Action",
            other => other,
          };
          write!(output, "  {kind} [{}] ", handler.route.framework)?;
          write_mapping(output, &handler)?;
        }
        for hit in app.conditional_filters.into_iter().chain(app.conditional_servlets).chain(app.conditional_interceptors) {
          let label = match hit.route.kind {
            "filter" => "Conditional Filter",
            "interceptor" => "Conditional Interceptor",
            _ => "Conditional Servlet",
          };
          write!(output, "  {}  ", theme.paint(WARNING, label))?;
          write_mapping(output, &hit)?;
        }
      }
      for warning in reply.warnings {
        writeln!(output, "warning: [{}] {} {}", warning.jar, warning.source, warning.message)?;
      }
      let noun = if reply.hits == 1 { "application" } else { "applications" };
      writeln!(output, "{}", theme.paint(SUMMARY, format_args!("{} matching {noun}", reply.hits)))?;
    }
    Reply::Routes { hits, next_offset, results, warnings } => {
      for hit in results {
        let r = hit.route;
        let path = if r.target_resolved == Some(false) { "(unresolved servlet)" }
          else if r.path.is_empty() { "(context root)" } else { r.path };
        write!(output, "[{}] {} {} [{} {}]", hit.jar, theme.paint(ACCENT, r.http_method), path, r.framework, r.kind)?;
        if !r.owner.is_empty() {
          write!(output, " {}", r.owner)?;
        }
        if !r.name.is_empty() {
          write!(output, ".{}{}", r.name, r.descriptor)?;
        }
        write_registration(output, &r)?;
        if !r.target_servlet.is_empty() {
          write!(output, " servlet={}", r.target_servlet)?;
        }
        if !r.dispatchers.is_empty() {
          write!(output, " dispatcher={}", r.dispatchers)?;
        }
        writeln!(output, " ({})", r.source)?;
      }
      for warning in warnings {
        writeln!(output, "warning: [{}] {} {}", warning.jar, warning.source, warning.message)?;
      }
      write_page(output, hits, "routes", next_offset, theme)?;
    }
    Reply::TypeUses { hits, next_offset, results } => {
      for location in results {
        write!(output, "[{}] {} {}", location.jar, location.entry, theme.paint(ACCENT, format_args!("[{}]", location.kind.label())))?;
        if let Some(name) = location.member {
          write!(output, " {name} {}", location.descriptor.unwrap_or(""))?;
        }
        if let Some(pc) = location.pc {
          write!(output, " @{pc}")?;
        }
        writeln!(output)?;
      }
      write_page(output, hits, "uses", next_offset, theme)?;
    }
    Reply::Class { class, .. } | Reply::MethodSource { class, .. } => {
      output.write_all(class.source.as_bytes())?;
      if !class.source.ends_with('\n') {
        writeln!(output)?;
      }
    }
    Reply::MethodBytecode { jar, entry, method, descriptor, has_code, instructions } => {
      writeln!(output, "{}", theme.paint(ACCENT, format_args!("[{jar}] {entry}::{method}{descriptor}")))?;
      if has_code {
        for line in instructions {
          writeln!(output, "{line}")?;
        }
      } else {
        writeln!(output, "No Code attribute")?;
      }
    }
    Reply::CallChains { chains } => write_chains(output, chains, theme)?,
    Reply::Error { error } => writeln!(output, "{} {error}", theme.paint(ERROR, "error:"))?,
  }
  output.flush()
}

fn write_page(output: &mut dyn Write, hits: usize, label: &str, next_offset: Option<usize>, theme: Theme) -> io::Result<()> {
  writeln!(output, "{}", theme.paint(SUMMARY, format_args!("{hits} {label}")))?;
  if let Some(offset) = next_offset {
    writeln!(output, "{}", theme.paint(DETAIL, format_args!("Next page: --offset {offset}")))?;
  }
  Ok(())
}

fn write_added(output: &mut dyn Write, jar: &AddedJar, theme: Theme) -> io::Result<()> {
  let action = if jar.changed { theme.paint(SUCCESS, "Loaded") } else { theme.paint(DETAIL, "Already loaded") };
  writeln!(output, "{action} [{}] {}", jar.jar, jar.path.display())
}

fn write_target(output: &mut dyn Write, target: &ReferencedTarget, theme: Theme) -> io::Result<()> {
  match target {
    ReferencedTarget::String { value } => write!(output, "{}", theme.paint(WARNING, format_args!("{value:?}"))),
    ReferencedTarget::Method { owner, name, descriptor } => write!(output, "{}", theme.paint(ACCENT, format_args!("{owner}.{name}{descriptor}"))),
    ReferencedTarget::Field { owner, name, descriptor } => write!(output, "{}", theme.paint(ACCENT, format_args!("{owner}.{name}:{descriptor}"))),
    ReferencedTarget::Type { owner } => write!(output, "{}", theme.paint(ACCENT, owner)),
  }
}

fn write_modifiers(output: &mut dyn Write, names: impl Iterator<Item = &'static str>) -> io::Result<()> {
  for modifier in names {
    write!(output, "{modifier} ")?;
  }
  Ok(())
}

fn write_method(output: &mut dyn Write, method: &CallMethod, theme: Theme) -> io::Result<()> {
  write!(output, "{}", theme.paint(ACCENT, format_args!("{}.{}{}", method.owner, method.name, method.descriptor)))?;
  if let Some(location) = &method.location {
    write!(output, "  [{}] {}", location.jar, location.entry)?;
  }
  writeln!(output)
}

fn write_chains(output: &mut dyn Write, chains: CallChains, theme: Theme) -> io::Result<()> {
  for (index, chain) in chains.results.into_iter().enumerate() {
    if let Some(step) = chain.first() {
      writeln!(output, "{}", theme.paint(TITLE, format_args!("Path {} ({} calls)", index + 1, chain.len())))?;
      write!(output, "  ")?;
      write_method(output, &step.caller, theme)?;
      for step in chain {
        write!(output, "  -> ")?;
        write_method(output, &step.callee, theme)?;
        for site in &step.sites {
          write!(output, "     @{pc} (opcode {opcode})", pc = site.pc, opcode = site.opcode)?;
          if site.via_hierarchy {
            write!(output, " [dispatch via ")?;
            write_target(output, &site.target, theme)?;
            write!(output, "]")?;
          }
          writeln!(output)?;
        }
      }
    }
  }
  let mark = if chains.truncated { " (search limit reached)" } else { "" };
  writeln!(output, "{}", theme.paint(SUMMARY, format_args!("{} paths{mark}", chains.hits)))?;
  Ok(())
}
