//! Link XML configuration only after all entries of this input have arrived.
//! Import paths are names in the index, never filesystem or network lookups.
use super::{invalid_id, Builder, HashMap, HashSet, Result, U32};

#[derive(Clone, Copy, PartialEq)]
struct Binding {
  target: U32,
  alias: bool,
  conditional: u8,
}

#[derive(Default)]
struct Beans {
  local: HashMap<(U32, U32), Binding>,
  unique: HashMap<U32, Option<Binding>>,
}

impl Beans {
  fn insert(&mut self, source: U32, name: U32, bean: Binding) {
    self.local.insert((source, name), bean);
    self.unique.entry(name).and_modify(|old| {
      if *old != Some(bean) { *old = None; }
    }).or_insert(Some(bean));
  }

  fn resolve(&self, source: U32, mut name: U32) -> Option<Binding> {
    let mut conditional = 0;
    // Limit alias expansion even for a cyclic descriptor.
    for _ in 0..=self.unique.len().min(64) {
      let bean = self.local.get(&(source, name)).copied().or_else(|| self.unique.get(&name).copied().flatten())?;
      conditional |= bean.conditional;
      if !bean.alias { return Some(Binding { conditional, ..bean }); }
      name = bean.target;
    }
    None
  }
}

#[derive(Clone, Copy)]
enum Event {
  Import(U32),
  Registration(U32),
}

fn resource(files: &HashMap<&str, U32>, source: &str, target: &str) -> Option<U32> {
  if let Some(path) = target.strip_prefix("classpath:") {
    let path = path.trim_start_matches('/');
    return files.get(path).or_else(|| files.get(format!("WEB-INF/classes/{path}").as_str()))
      .or_else(|| files.get(format!("BOOT-INF/classes/{path}").as_str())).copied();
  }
  if target.contains(':') || target.starts_with('/') {
    return files.get(target.trim_start_matches('/')).copied();
  }
  let mut directory = source.rsplit_once('/').map_or("", |(dir, _)| dir);
  let mut path = target.trim_start_matches("./");
  while let Some(suffix) = path.strip_prefix("../") {
    directory = directory.rsplit_once('/').map_or("", |(dir, _)| dir);
    path = suffix;
  }
  if directory.is_empty() { files.get(path).copied() } else { files.get(format!("{directory}/{path}").as_str()).copied() }
}

impl Builder {
  pub(super) fn resolve_xml_interceptors(&mut self) -> Result<()> {
    let text = |id: U32| self.names.entries.get(id.get() as usize).map(|s| s.as_str()).unwrap_or_default();
    if !self.routes.iter().any(|r| text(r.order_source) == "xml") {
      self.routes.retain(|r| !matches!(text(r.kind), "mvc-import" | "mvc-bean" | "mvc-alias"));
      return Ok(());
    }
    let interceptor = self.name("interceptor")?;
    let text = |id: U32| self.names.entries.get(id.get() as usize).map(|s| s.as_str()).unwrap_or_default();
    let files: HashMap<_, _> = self.routes.iter()
      .filter(|r| text(r.order_source) == "xml" || text(r.kind) == "mvc-import")
      .map(|r| (text(r.source), r.source)).collect();
    let mut beans = Beans::default();
    let mut events: HashMap<U32, Vec<Event>> = HashMap::default();
    let mut parents: HashMap<U32, usize> = HashMap::default();
    self.routes.retain(|row| {
      let kind = text(row.kind);
      if matches!(kind, "mvc-bean" | "mvc-alias" | "spring-auto") {
        beans.insert(row.source, row.registration, Binding {
          target: row.owner, alias: kind == "mvc-alias", conditional: row.conditional,
        });
        return kind == "spring-auto";
      }
      if kind == "mvc-import" {
        if let Some(target) = resource(&files, text(row.source), text(row.registration)) {
          events.entry(row.source).or_default().push(Event::Import(target));
          *parents.entry(target).or_default() += 1;
        }
        return false;
      }
      if text(row.order_source) == "xml" {
        events.entry(row.source).or_default().push(Event::Registration(row.details));
      }
      true
    });
    for row in self.routes.iter_mut().filter(|row| text(row.kind) == "mvc-ref") {
      row.kind = interceptor;
      if let Some(bean) = beans.resolve(row.source, row.registration) {
        row.owner = bean.target;
        row.conditional |= bean.conditional;
      } else {
        row.conditional = 1;
      }
    }

    // Spring loads a static import at its declaration site. Do not use ZIP
    // entry order to break ties between independent roots or shared imports.
    let mut visited = HashSet::default();
    for &root in events.keys().filter(|root| !parents.contains_key(*root)) {
      let mut stack = vec![Event::Import(root)];
      let mut position = 0;
      while let Some(event) = stack.pop() {
        match event {
          Event::Import(id) => {
            if parents.get(&id).is_some_and(|&count| count > 1) || !visited.insert(id) { continue; }
            if let Some(children) = events.get(&id) {
              stack.extend(children.iter().rev().copied());
            }
          }
          Event::Registration(id) => {
            let mvc = self.interceptors.get_mut(id.get() as usize).ok_or_else(invalid_id)?;
            position += 1;
            mvc.origin = root;
            mvc.registration_order = U32::new(position);
          }
        }
      }
    }
    Ok(())
  }
}
