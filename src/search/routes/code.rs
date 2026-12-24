//! Statically known arguments to server-side route registrations. Only methods
//! containing a supported call are visited here. Never execute application code.
mod boot;
mod mvc;
mod security;

use smallvec::SmallVec;

use super::super::model::Result;
use super::{join_path, Route};
use crate::code::bytecode::{self, DecodedInstruction};
use crate::code::code_constants::*;
use crate::structs::attr::CodeLocation;
use crate::structs::consts::{ConstValue, LinkConstant, PooledConstant};
use crate::structs::gen::descriptor::MethodDescriptor;
use crate::structs::struct_class::StructClass;
use crate::util::data_input::DataInput;
use crate::DecompError;

fn verb(name: &str) -> Option<&'static str> {
  match name {
    "get" | "GET" => Some("GET"),
    "post" | "POST" => Some("POST"),
    "put" | "PUT" => Some("PUT"),
    "patch" | "PATCH" => Some("PATCH"),
    "delete" | "DELETE" => Some("DELETE"),
    "options" | "OPTIONS" => Some("OPTIONS"),
    "head" | "HEAD" => Some("HEAD"),
    "trace" | "TRACE" => Some("TRACE"),
    "connect" | "CONNECT" => Some("CONNECT"),
    "all" | "any" => Some("ANY"),
    _ => None,
  }
}

pub(in crate::search) fn registration_api(owner: &str, name: &str) -> Option<&'static str> {
  if mvc::is_add(owner, name) {
    return Some("spring");
  }
  if name == "<init>" && boot::is_registration(owner) {
    return Some("servlet");
  }
  if owner.starts_with("java/") || (verb(name).is_none() && !matches!(name,
    "route" | "andRoute" | "handler" | "blockingHandler" | "path" | "prefix" | "nest" | "method" | "service" | "serviceUnder"
    | "addPrefixPath" | "addExactPath" | "handle" | "routeWithRegex" | "getWithRegex" | "postWithRegex"
    | "putWithRegex" | "deleteWithRegex" | "patchWithRegex" | "createContext" | "addServlet" | "addFilter"
    | "addMapping" | "addMappingForUrlPatterns" | "addMappingForServletNames"))
  {
    return None;
  }
  match owner {
    "com/sun/net/httpserver/HttpServer" | "com/sun/net/httpserver/HttpsServer" => Some("httpserver"),
    "jakarta/servlet/ServletContext" | "javax/servlet/ServletContext" | "jakarta/servlet/ServletRegistration"
    | "jakarta/servlet/ServletRegistration$Dynamic" | "javax/servlet/ServletRegistration" | "javax/servlet/ServletRegistration$Dynamic"
    | "jakarta/servlet/FilterRegistration" | "jakarta/servlet/FilterRegistration$Dynamic" | "javax/servlet/FilterRegistration"
    | "javax/servlet/FilterRegistration$Dynamic" => Some("servlet"),
    "io/javalin/Javalin" | "io/javalin/apibuilder/ApiBuilder" | "io/javalin/router/JavalinDefaultRoutingApi"
    | "io/javalin/router/JavalinRoutingApi" | "io/javalin/config/RoutesConfig" => Some("javalin"),
    "spark/Spark" | "spark/Service" | "spark/RouteGroup" | "spark/Routable" => Some("spark"),
    "io/vertx/ext/web/Router" | "io/vertx/ext/web/Route" | "io/vertx/mutiny/ext/web/Router"
    | "io/vertx/mutiny/ext/web/Route" => Some("vertx"),
    "io/jooby/Jooby" | "io/jooby/Router" | "org/jooby/Jooby" | "org/jooby/Router" => Some("jooby"),
    "io/undertow/server/RoutingHandler" | "io/undertow/server/handlers/PathHandler" => Some("undertow"),
    "io/helidon/webserver/Routing$Builder" | "io/helidon/webserver/http/HttpRouting$Builder"
    | "io/helidon/webserver/http/HttpRules" | "io/helidon/webserver/Service$Rules" => Some("helidon"),
    "com/linecorp/armeria/server/ServerBuilder" | "com/linecorp/armeria/server/VirtualHostBuilder" => Some("armeria"),
    "ratpack/handling/Chain" => Some("ratpack"),
    "org/noear/solon/SolonApp" | "org/noear/solon/core/route/Router" | "org/noear/solon/core/route/RouterSlots" => Some("solon"),
    _ => {
      let short = owner.strip_prefix("org/springframework/web/servlet/function/")
        .or_else(|| owner.strip_prefix("org/springframework/web/reactive/function/server/"))?;
      matches!(short, "RouterFunctions" | "RouterFunctions$Builder" | "RouterFunction" | "RequestPredicates").then_some("spring")
    }
  }
}

#[derive(Clone, Copy, Default)]
enum Value<'a> {
  #[default]
  Unknown,
  Null,
  Text(&'a str),
  Class(&'a str),
  Provided(&'a str),
  Bean(usize),
  Interceptor(usize),
  Matcher(usize),
  ServletFactory(&'a str),
  FilterFactory(&'a str),
  Index(i32),
  Array(usize),
  Dispatchers(u8),
  Component { kind: &'static str, registration: &'a str, owner: &'a str },
  Handler(&'a LinkConstant),
  Verb(&'a str),
  Endpoint { method: &'a str, path: &'a str, regex: bool },
}

impl<'a> Value<'a> {
  fn text(self) -> Option<&'a str> {
    if let Self::Text(text) = self { Some(text) } else { None }
  }

  fn boolean(self) -> Option<bool> {
    if let Self::Index(n) = self { Some(n != 0) } else { None }
  }
}

fn callback<'a>(class: &'a StructClass, link: &LinkConstant) -> Option<Value<'a>> {
  let methods = class.attributes.bootstrap_methods()?;
  let i = usize::from(link.index1);
  if methods.method_refs.get(i)?.class() != "java/lang/invoke/LambdaMetafactory" {
    return None;
  }
  match methods.method_arguments.get(i)?.get(1)?.as_ref()? {
    PooledConstant::Link(target) if target.type_ == CONSTANT_METHOD_HANDLE => Some(Value::Handler(target)),
    _ => None,
  }
}

type Stack<'a> = SmallVec<[Value<'a>; 8]>;

const DISPATCHERS: [&str; 5] = ["REQUEST", "FORWARD", "INCLUDE", "ERROR", "ASYNC"];

fn dispatcher_names(mask: u8) -> String {
  DISPATCHERS.iter().enumerate().filter_map(|(i, &name)| (mask & (1 << i) != 0).then_some(name))
    .collect::<Vec<_>>().join(",")
}

type Method<'a> = (&'a str, &'a str);

struct Mount<'a> {
  parent: Method<'a>,
  child: Method<'a>,
  framework: &'static str,
  path: Option<&'a str>,
}

/// Walk outwards from a group callback. Reusing the same callback at two
/// mount points creates two distinct declarations. An unknown group prefix
/// cannot safely be interpreted as the root of the application.
fn emit_grouped(
  mounts: &[Mount<'_>], method: Method<'_>, route: Route<'_>, emit: &mut impl FnMut(Route<'_>) -> Result<()>,
) -> Result<()> {
  if mounts.is_empty() || !mounts.iter().any(|m| m.child == method && m.framework == route.framework) {
    return emit(route);
  }
  let mut pending = vec![(method, route.path.to_owned(), 0usize)];
  let mut expanded = 0;
  while let Some((child, path, depth)) = pending.pop() {
    let mut root = true;
    for mount in mounts.iter().filter(|m| m.child == child && m.framework == route.framework) {
      root = false;
      let Some(prefix) = mount.path else { continue };
      expanded += 1;
      if depth >= mounts.len() || expanded > 65_536 {
        return Err(DecompError::index("recursive or excessively nested route groups").into());
      }
      pending.push((mount.parent, join_path(prefix, &path), depth + 1));
    }
    if root {
      emit(Route { path: &path, ..route })?;
    }
  }
  Ok(())
}

struct Site<'a> {
  class: &'a StructClass,
  source: &'a str,
  method: &'a str,
  descriptor: &'a str,
  attributes: &'a crate::structs::attr::Attributes,
  bean_name: Option<&'a str>,
  is_static: bool,
}

impl<'a> Site<'a> {
  fn call(
    &self, inst: &DecodedInstruction, link: &'a LinkConstant, receiver: Value<'a>, args: &[Value<'a>],
    emit: &mut impl FnMut(Route<'_>) -> Result<()>,
  ) -> Result<Value<'a>> {
    let owner = link.class();
    let name = link.elementname.as_str();
    if owner == "java/util/EnumSet" && matches!(name, "allOf" | "noneOf")
      && matches!(args, [Value::Class("jakarta/servlet/DispatcherType" | "javax/servlet/DispatcherType")])
    {
      return Ok(Value::Dispatchers(if name == "allOf" { (1 << DISPATCHERS.len()) - 1 } else { 0 }));
    }
    if owner == "java/util/EnumSet" && name == "of" {
      let mut mask = 0;
      for &arg in args {
        let Value::Dispatchers(flags) = arg else { return Ok(Value::Unknown) };
        mask |= flags;
      }
      return Ok(Value::Dispatchers(mask));
    }
    let Some(framework) = registration_api(owner, name) else {
      if matches!(receiver, Value::Endpoint { .. }) && owner.ends_with("/web/Route") && link.descriptor.ends_with("/web/Route;") {
        return Ok(receiver);
      }
      return Ok(boot::returned(link));
    };
    let first = args.first().copied().unwrap_or_default();
    if framework == "servlet" {
      return self.servlet(link, receiver, args, emit);
    }
    let regex = name.ends_with("WithRegex");
    let http = verb(name.strip_suffix("WithRegex").unwrap_or(name));
    if framework == "vertx" {
      if name == "method" {
        if let (Value::Endpoint { path, regex, .. }, Value::Verb(method)) = (receiver, first) {
          return Ok(Value::Endpoint { method, path, regex });
        }
      } else if name == "path" {
        if let Some(path) = first.text() {
          let method = match receiver { Value::Endpoint { method, .. } => method, _ => "ANY" };
          return Ok(Value::Endpoint { method, path, regex: false });
        }
      } else if !matches!(name, "handler" | "blockingHandler") {
        let (method, path) = match first {
          Value::Verb(verb) => (verb, args.get(1).copied().and_then(Value::text)),
          _ => (http.unwrap_or("ANY"), first.text()),
        };
        return Ok(path.map_or(Value::Unknown, |path| Value::Endpoint { method, path, regex }));
      }
    }
    if framework == "spring" && owner.ends_with("/RequestPredicates") {
      return Ok(match (http, first) {
        (Some(method), Value::Text(path)) => Value::Endpoint { method, path, regex: false },
        (None, Value::Text(path)) if name == "path" => Value::Endpoint { method: "ANY", path, regex: false },
        _ => Value::Unknown,
      });
    }
    let endpoint = match (framework, name, first) {
      ("vertx", "handler" | "blockingHandler", _) => receiver,
      ("spring", "route" | "andRoute", _) => first,
      (_, _, Value::Text(path)) if args.len() >= 2 => {
        let method = match name {
          "addPrefixPath" | "addExactPath" | "handle" | "service" | "serviceUnder" | "createContext" => "ANY",
          _ => match http { Some(value) => value, None => return Ok(Value::Unknown) },
        };
        Value::Endpoint { method, path, regex: false }
      }
      _ => return Ok(Value::Unknown),
    };
    let Value::Endpoint { method, path, regex } = endpoint else { return Ok(Value::Unknown) };
    let path = if regex {
      format!("regex:{path}")
    } else if matches!(name, "addPrefixPath" | "serviceUnder") {
      join_path(path.trim_end_matches('/'), "**")
    } else if framework == "armeria" && path.starts_with("regex:") {
      path.to_owned()
    } else {
      join_path("", path)
    };
    let target = args.iter().rev().find_map(|value| match value {
      Value::Handler(target) => Some(*target),
      _ => None,
    });
    let (kind, class, handler, descriptor) = match target {
      Some(target) => ("handler", target.class(), target.elementname.as_str(), target.descriptor.as_str()),
      None => ("registration", self.class.qualified_name.as_str(), self.method, self.descriptor),
    };
    let registration = format!("{}.{}{}@{}", self.class.qualified_name, self.method, self.descriptor, inst.offset);
    emit(Route {
      path: &path, http_method: method, framework, kind, owner: class, name: handler, descriptor,
      source: self.source, mapping: &format!("{owner}#{name}"), registration: &registration, ..Route::default()
    })?;
    Ok(if framework == "vertx" { endpoint } else { Value::Unknown })
  }

  fn servlet(
    &self, link: &LinkConstant, receiver: Value<'a>, args: &[Value<'a>], emit: &mut impl FnMut(Route<'_>) -> Result<()>,
  ) -> Result<Value<'a>> {
    let name = link.elementname.as_str();
    if matches!(name, "addServlet" | "addFilter") {
      let Some(Value::Text(registration)) = args.first().copied() else { return Ok(Value::Unknown) };
      let owner = match args.get(1).copied() {
        Some(Value::Class(owner) | Value::Text(owner)) => owner,
        _ => "",
      };
      let kind = if name == "addServlet" { "servlet" } else { "filter" };
      return Ok(Value::Component { kind, registration, owner });
    }
    let Value::Component { kind, registration, owner } = receiver else { return Ok(Value::Unknown) };
    let (patterns, dispatchers) = match name {
      "addMapping" if kind == "servlet" => (args, String::new()),
      "addMappingForUrlPatterns" | "addMappingForServletNames" if kind == "filter" => {
        let mask = match args.first() {
          Some(Value::Dispatchers(mask)) => *mask,
          Some(Value::Null) => 1,
          _ => return Ok(Value::Unknown),
        };
        let dispatchers = dispatcher_names(mask);
        (args.get(2..).unwrap_or_default(), dispatchers)
      }
      _ => return Ok(Value::Unknown),
    };
    let mapping = format!("{}#{name}", link.class());
    let owner = owner.replace('.', "/");
    for pattern in patterns.iter().filter_map(|v| v.text()) {
      let named = name == "addMappingForServletNames";
      emit(Route {
        framework: "servlet", kind, http_method: "ANY", mapping: &mapping, source: self.source,
        path: if named { "" } else { pattern }, target_servlet: if named { pattern } else { "" },
        owner: &owner, registration, dispatchers: &dispatchers,
        match_after: if kind == "filter" { args.get(1).and_then(|v| v.boolean()) } else { None },
        ..Route::default()
      })?;
    }
    Ok(Value::Unknown)
  }

  fn read(
    &self, bytes: &[u8], code: &CodeLocation, mut mounts: Option<&mut Vec<Mount<'a>>>, beans: &mut boot::Beans<'a>,
    interceptors: &mut mvc::Registrations<'a>, emit: &mut impl FnMut(Route<'_>) -> Result<()>,
  ) -> Result<()> {
    let mut stack = Stack::new();
    let mut locals = foldhash::HashMap::<i32, Value<'a>>::default();
    boot::parameters(self, &mut locals)?;
    let mut arrays: Vec<SmallVec<[Value<'a>; 2]>> = Vec::new();
    let mut chain = security::Chain::for_site(self);
    let class = self.class;
    let pool = class.pool();
    let code_bytes = bytes.get(code.bytes.clone()).ok_or_else(|| DecompError::io("invalid route method span"))?;
    let mut input = DataInput::new(code_bytes);
    bytecode::walk::<false, Box<dyn std::error::Error>>(&mut input, code.length, class.get_version(), |inst| {
      let operand = inst.operands.first().copied().unwrap_or_default();
      match inst.opcode {
        OPC_LDC | OPC_LDC_W => {
          let value = match pool.get_constant_opt(operand) {
            Some(PooledConstant::Primitive(p)) if p.type_ == CONSTANT_STRING => p.value.as_str().map(Value::Text),
            Some(PooledConstant::Primitive(p)) if p.type_ == CONSTANT_CLASS => p.value.as_str().map(Value::Class),
            Some(PooledConstant::Primitive(p)) => match p.value { ConstValue::Int(n) => Some(Value::Index(n)), _ => None },
            _ => None,
          };
          stack.push(value.unwrap_or_default());
        }
        OPC_GETSTATIC | OPC_GETFIELD => {
          if inst.opcode == OPC_GETFIELD {
            stack.pop();
          }
          let method = match pool.get_constant_opt(operand) {
            Some(PooledConstant::Link(field)) if field.class().ends_with("/HttpMethod") => verb(&field.elementname).map(Value::Verb),
            Some(PooledConstant::Link(field)) if field.class().ends_with("/servlet/DispatcherType") => {
              DISPATCHERS.iter().position(|&name| name == field.elementname.as_str()).map(|i| Value::Dispatchers(1 << i))
            }
            Some(PooledConstant::Link(field)) => boot::object_type(&field.descriptor).map(Value::Provided),
            _ => None,
          };
          stack.push(method.unwrap_or_default());
        }
        OPC_ALOAD if !self.is_static && operand == 0 => stack.push(Value::Provided(&class.qualified_name)),
        OPC_ALOAD | OPC_ILOAD => stack.push(locals.get(&operand).copied().unwrap_or_default()),
        OPC_ASTORE | OPC_ISTORE => {
          locals.insert(operand, stack.pop().unwrap_or_default());
        }
        OPC_FLOAD | OPC_DLOAD | OPC_LLOAD => stack.push(Value::Unknown),
        OPC_BIPUSH | OPC_SIPUSH => stack.push(Value::Index(operand)),
        OPC_ACONST_NULL => stack.push(Value::Null),
        OPC_NEW => stack.push(match pool.get_constant_opt(operand) {
          Some(PooledConstant::Primitive(p)) => p.value.as_str().map_or(Value::Unknown, |owner| {
            chain.as_mut().and_then(|c| c.allocate(owner)).unwrap_or_else(|| beans.allocate(owner, self))
          }),
          _ => Value::Unknown,
        }),
        OPC_ANEWARRAY => {
          stack.pop();
          stack.push(Value::Array(arrays.len()));
          arrays.push(SmallVec::new());
        }
        OPC_AASTORE => {
          let value = stack.pop().unwrap_or_default();
          if let (Some(Value::Index(i)), Some(Value::Array(id))) = (stack.pop(), stack.pop()) {
            if let Some(array) = arrays.get_mut(id) {
              if usize::try_from(i).ok() == Some(array.len()) {
                array.push(value);
              }
            }
          }
        }
        OPC_DUP => stack.push(stack.last().copied().unwrap_or_default()),
        OPC_ARETURN => {
          let value = stack.pop().unwrap_or_default();
          if let Some(chain) = &mut chain {
            chain.finish();
          } else if mvc::factory(self.descriptor) {
            interceptors.record_factory(self, value);
          } else {
            beans.finish(self, value, emit)?;
          }
          stack.clear();
          locals.clear();
        }
        OPC_POP => { stack.pop(); }
        OPC_CHECKCAST | OPC_NOP => {}
        OPC_INVOKEVIRTUAL | OPC_INVOKESPECIAL | OPC_INVOKEINTERFACE | OPC_INVOKESTATIC | OPC_INVOKEDYNAMIC => {
          let Some(PooledConstant::Link(link)) = pool.get_constant_opt(operand) else {
            stack.clear();
            return Ok(());
          };
          let descriptor = MethodDescriptor::parse(&link.descriptor)?;
          let start = stack.len().checked_sub(descriptor.params.len());
          let value = if inst.opcode == OPC_INVOKEDYNAMIC {
            callback(class, link).unwrap_or_default()
          } else if let Some(start) = start {
            let receiver = if inst.opcode == OPC_INVOKESTATIC { Value::Unknown } else {
              start.checked_sub(1).and_then(|i| stack.get(i)).copied().unwrap_or_default()
            };
            let args = stack.get(start..).ok_or_else(|| DecompError::index("invalid registration arguments"))?;
            if let Some(groups) = mounts.as_deref_mut() {
              let name = link.elementname.as_str();
              if matches!(name, "path" | "prefix" | "nest") && args.len() >= 2 {
                if let (Some(framework), Some(Value::Handler(target))) = (registration_api(link.class(), name), args.last()) {
                  if target.class() == class.qualified_name && matches!(framework, "spring" | "spark" | "javalin" | "jooby" | "ratpack") {
                    let path = match args.first() {
                      Some(Value::Text(path) | Value::Endpoint { path, .. }) => Some(*path),
                      _ => None,
                    };
                    groups.push(Mount {
                      framework, path, parent: (self.method, self.descriptor), child: (&target.elementname, &target.descriptor),
                    });
                  }
                }
              }
            }
            // javac materializes varargs with anewarray/dup/aastore even for a
            // single handler. Only expand known, contiguous array literals.
            let mut flat;
            let args = if let Some((Value::Array(id), fixed)) = args.split_last() {
              flat = Stack::from_slice(fixed);
              if let Some(array) = arrays.get(*id) {
                flat.extend_from_slice(array);
              }
              flat.as_slice()
            } else { args };
            if let Some(result) = chain.as_mut().and_then(|c| c.call(link, receiver, args, beans)) {
              result
            } else if mvc::is_add(link.class(), &link.elementname) {
              interceptors.add(self, inst.offset, args)
            } else if let Value::Interceptor(id) = receiver {
              interceptors.configure(id, link, args)
            } else if link.class() == class.qualified_name && mvc::factory(&link.descriptor) {
              interceptors.factory_result(&link.elementname)
            } else if let Value::Bean(id) = receiver {
              beans.configure(id, link, args);
              Value::Unknown
            } else if boot::collection(link) {
              let id = arrays.len();
              arrays.push(SmallVec::from_slice(args));
              Value::Array(id)
            } else {
              self.call(&inst, link, receiver, args, emit)?
            }
          } else {
            Value::Unknown
          };
          stack.truncate(start.unwrap_or_default());
          if !matches!(inst.opcode, OPC_INVOKESTATIC | OPC_INVOKEDYNAMIC) {
            stack.pop();
          }
          if !link.descriptor.ends_with(")V") {
            stack.push(value);
          }
        }
        _ => {
          // Discard uncertain values. A nearby string is not enough evidence.
          stack.clear();
          if matches!(inst.group, GROUP_JUMP | GROUP_SWITCH | GROUP_RETURN) {
            if let Some(chain) = &mut chain { chain.branch(); }
            locals.clear();
          }
        }
      }
      Ok(())
    })?;
    if let Some(chain) = chain { chain.emit(self, emit)?; }
    interceptors.emit(self, emit)
  }
}

pub(in crate::search) fn code_routes(
  class: &StructClass, entry: &str, bytes: &[u8], locations: &[Option<CodeLocation>], ordinals: &[(usize, bool)],
  bean_methods: &[usize], mut emit: impl FnMut(Route<'_>) -> Result<()>,
) -> Result<()> {
  let site = |ordinal: usize| {
    let method = class.get_methods().get(ordinal)?;
    let bean_name = super::annotations::bean_name(&method.attributes, &method.name);
    Some(Site { class, source: entry, method: &method.name, descriptor: &method.descriptor,
      attributes: &method.attributes, is_static: method.access_flags & ACC_STATIC != 0, bean_name })
  };
  let mut mounts = Vec::new();
  for &(ordinal, group) in ordinals {
    if group {
      if let (Some(site), Some(Some(code))) = (site(ordinal), locations.get(ordinal)) {
        site.read(bytes, code, Some(&mut mounts), &mut boot::Beans::default(), &mut mvc::Registrations::default(), &mut |_| Ok(()))?;
      }
    }
  }
  let mut beans = boot::Beans::default();
  let mut interceptors = mvc::Registrations::default();
  // Resolve factories whose declared return type hides the actual class,
  // including when addInterceptors occurs first in the class file.
  let has_registry = ordinals.iter().any(|&(id, _)| class.get_methods().get(id).is_some_and(|m| m.name == "addInterceptors"));
  if has_registry || bean_methods.iter().any(|&id| class.get_methods().get(id).is_some_and(|m| mvc::factory(&m.descriptor))) {
    for (id, _) in class.get_methods().iter().enumerate().filter(|(_, m)| mvc::factory(&m.descriptor)) {
      if let (Some(site), Some(Some(code))) = (site(id), locations.get(id)) {
        if !has_registry && site.bean_name.is_none() { continue; }
        site.read(bytes, code, None, &mut beans, &mut interceptors, &mut |_| Ok(()))?;
        if let (Some(registration), Value::Provided(owner)) = (site.bean_name, interceptors.factory_result(site.method)) {
          emit(Route { kind: "mvc-bean", source: entry, registration, owner,
            conditional: super::annotations::conditional(class, Some(site.attributes)), ..Route::default() })?;
        }
      }
    }
  }
  let factories = bean_methods.iter().filter(|&&i| ordinals.binary_search_by_key(&i, |&(id, _)| id).is_err());
  for (ordinal, factory) in ordinals.iter().map(|&(id, _)| (id, false)).chain(factories.map(|&id| (id, true))) {
    let Some(site) = site(ordinal) else { continue };
    if security::factory(&site) { continue; }
    if factory {
      // Most @Bean methods have a concrete return type. Only inspect bytecode
      // for the interface case, where the actual filter class is hidden.
      let Some(name) = site.bean_name else { continue };
      let Some(owner) = boot::return_type(site.descriptor) else { continue };
      if !boot::filter_interface(owner) {
        if !boot::is_registration(owner) && !mvc::factory(site.descriptor) {
          beans.auto_filter(&site, name, owner, &mut emit)?;
        }
        continue;
      }
    }
    if let Some(Some(code)) = locations.get(ordinal) {
      site.read(bytes, code, None, &mut beans, &mut interceptors, &mut |route| {
        emit_grouped(&mounts, (site.method, site.descriptor), route, &mut emit)
      })?;
    }
  }
  // Resolve filter providers before reading a chain, even when its @Bean
  // method is declared earlier. Untouched classes need no additional walk.
  for &ordinal in bean_methods {
    let Some(method) = class.get_methods().get(ordinal) else { continue };
    if !security::chain_type(&method.descriptor) { continue; }
    if let (Some(site), Some(Some(code))) = (site(ordinal), locations.get(ordinal)) {
      site.read(bytes, code, None, &mut beans, &mut interceptors, &mut emit)?;
    }
  }
  beans.emit(entry, &mut emit)
}
