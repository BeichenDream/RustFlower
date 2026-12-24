use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use rmcp::model::{
  CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities,
  ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use crate::fernflower::decompiler::console_decompiler::DECOMPILER_STACK_SIZE;
use crate::DecompError;

use super::call_chain::FindCallChains;
use super::class_source::{self, DecompileClass};
use super::decompile_jars::{self, DecompileJars};
use super::input::check_cancelled;
use super::inspection::{CallsFrom, FindTypeUses, InspectClass, InspectMethod};
use super::model::{Query, Result};
use super::refresh::Refresh;
use super::routes::{ListRoutes, MatchUrl};
use super::scope::Scope;
use super::session::{AddJar, Command, GetClass, ListClasses, ListMethods, RemoveJar, Reply, Search, Session};
use super::workspace::{ListWorkspaces, WorkspaceName};

const WORKSPACE_REQUIRED: &str = "No workspace is selected. First call create_workspace with a name, for example {\"name\":\"backend\"}. To reopen a saved workspace, use list_workspaces and switch_workspace.";

pub fn run_stdio(jars: &[PathBuf]) -> Result<()> {
  run_stdio_with_workspace(jars, None)
}

pub fn run_stdio_with_workspace(jars: &[PathBuf], workspace: Option<&str>) -> Result<()> {
  if !jars.is_empty() && workspace.is_none() {
    return Err(DecompError::illegal_argument("specify --workspace NAME to load JARs at startup").into());
  }
  let server = Server::new(Session::open_workspace(jars, workspace)?);
  let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build()?;
  runtime.block_on(async {
    let service = server.serve((tokio::io::stdin(), tokio::io::stdout())).await?;
    service.waiting().await?;
    Ok(())
  })
}

/// The default TCP listener for the MCP HTTP transport.
pub const DEFAULT_HTTP_MCP_ADDRESS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8765);

pub fn run_http() -> Result<()> {
  run_http_with_workspace(None)
}

pub fn run_http_with_workspace(workspace: Option<&str>) -> Result<()> {
  run_http_at(DEFAULT_HTTP_MCP_ADDRESS, workspace)
}

/// Serve MCP over HTTP at the specified address, optionally restoring a workspace.
pub fn run_http_at(address: SocketAddr, workspace: Option<&str>) -> Result<()> {
  let server = Server::new(Session::open_workspace(&[], workspace)?);
  let runtime = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build()?;
  runtime.block_on(async {
    let listener = tokio::net::TcpListener::bind(address)
      .await
      .map_err(|error| DecompError::io(format!("cannot listen on {address}: {error}")))?;
    let address = listener.local_addr()?;
    let config = StreamableHttpServerConfig::default()
      .with_allowed_origins([format!("http://{address}"), format!("http://localhost:{}", address.port())])
      .with_json_response(true);
    // Keep the same workspace for both session-based and stateless MCP requests.
    let service = StreamableHttpService::new(move || Ok(server.clone()), Arc::new(LocalSessionManager::default()), config);
    let router = axum::Router::new().route_service("/mcp", service);
    writeln!(io::stderr().lock(), "MCP HTTP listening at http://{address}/mcp")?;
    axum::serve(listener, router).await?;
    Ok(())
  })
}

#[derive(Clone)]
struct Server {
  workspace: Arc<Mutex<Session>>,
  workspace_writes: Arc<tokio::sync::Mutex<()>>,
  decompile_lock: Arc<tokio::sync::Mutex<()>>,
  tools: Arc<[Tool]>,
}

enum DecompileRequest {
  Class(DecompileClass),
  Jars(DecompileJars),
}

impl Server {
  fn new(workspace: Session) -> Self {
    Self {
      workspace: Arc::new(Mutex::new(workspace)),
      workspace_writes: Arc::new(tokio::sync::Mutex::new(())),
      decompile_lock: Arc::new(tokio::sync::Mutex::new(())),
      tools: tools().into(),
    }
  }

  async fn decompile(&self, name: &str, args: Value, context: RequestContext<RoleServer>) -> std::result::Result<Value, String> {
    let request = match name {
      "decompile_class" => serde_json::from_value(args).map(DecompileRequest::Class),
      "decompile_jars" => serde_json::from_value(args).map(DecompileRequest::Jars),
      _ => return Err(format!("unknown decompilation tool: {name}")),
    }
    .map_err(|error| format!("invalid arguments: {error}"))?;
    let permit = self.decompile_lock.clone().lock_owned().await;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let cancelled = context.ct;
    std::thread::Builder::new()
      .name("rustflower-mcp-decompiler".to_owned())
      .stack_size(DECOMPILER_STACK_SIZE)
      .spawn(move || {
        let _permit = permit;
        let is_cancelled = || cancelled.is_cancelled();
        let result = match request {
          DecompileRequest::Class(request) => class_source::decompile(request, is_cancelled)
            .map_err(|error| error.to_string())
            .and_then(|reply| serde_json::to_value(reply).map_err(|error| error.to_string())),
          DecompileRequest::Jars(request) => decompile_jars::run(request, is_cancelled)
            .map_err(|error| error.to_string())
            .and_then(|reply| serde_json::to_value(reply).map_err(|error| error.to_string())),
        };
        let _ = sender.send(result);
      })
      .map_err(|error| format!("failed to start decompiler: {error}"))?;
    receiver.await.map_err(|error| format!("decompiler did not return a result: {error}"))?
  }

  async fn run_workspace_command(&self, command: Command, context: RequestContext<RoleServer>) -> std::result::Result<Value, String> {
    let cancelled = context.ct;
    let permit = if matches!(command, Command::Add(_) | Command::Remove(_) | Command::Refresh(_) | Command::CreateWorkspace(_) | Command::SwitchWorkspace(_)) {
      Some(tokio::select! {
        permit = self.workspace_writes.clone().lock_owned() => permit,
        () = cancelled.cancelled() => return Err(DecompError::cancelled().to_string()),
      })
    } else {
      None
    };

    let workspace = self.workspace.clone();
    tokio::task::spawn_blocking(move || {
      // A disconnected client must not release the write permit while the worker is still running.
      let _permit = permit;
      let mut session = workspace.lock().map_err(|error| error.to_string())?;
      let is_cancelled = || cancelled.is_cancelled();
      check_cancelled(&is_cancelled).map_err(|error| error.to_string())?;
      let workspace_command = matches!(
        command,
        Command::CurrentWorkspace | Command::ListWorkspaces(_) | Command::CreateWorkspace(_) | Command::SwitchWorkspace(_)
      );
      if !workspace_command && session.workspace_name().is_none() {
        return Err(WORKSPACE_REQUIRED.to_owned());
      }
      let reply = match command {
        Command::Add(request) => add_to_workspace(&workspace, session, request, &is_cancelled)?,
        command => session.command_with_cancel(command, is_cancelled).map_err(|error| error.to_string())?,
      };
      serde_json::to_value(reply).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
  }
}

fn add_to_workspace(
  workspace: &Mutex<Session>, session: MutexGuard<'_, Session>, request: AddJar, cancelled: &(impl Fn() -> bool + Sync),
) -> std::result::Result<Reply<'static>, String> {
  let archives = session.archive_snapshot();
  drop(session);
  let pending = Session::prepare_addition(&archives, request, cancelled).map_err(|error| error.to_string())?;
  // The write permit kept the registry stable. Drop the snapshot so the commit can update it in place.
  drop(archives);
  workspace.lock().map_err(|error| error.to_string())?.apply_addition(pending, cancelled).map_err(|error| error.to_string())
}

impl ServerHandler for Server {
  fn get_info(&self) -> ServerConfig {
    let first_instruction = if self.workspace.try_lock().is_ok_and(|session| session.workspace_name().is_none()) {
      WORKSPACE_REQUIRED
    } else {
      "Use create_workspace to create and select a named workspace, or switch_workspace to reopen a saved workspace."
    };
    ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
      .with_server_info(Implementation::new(env!("CARGO_PKG_NAME"), crate::VERSION).with_title("RustFlower"))
      .with_instructions(format!("{first_instruction}\n{}", concat!(
        "Call current_workspaces with {} to see the active workspace and input counts. Call list_workspaces with {} to see the five most recently opened names, or pass limit for more. A server started with --workspace NAME selects that workspace before accepting requests.\n",
        "Load local inputs with add_jar and use list_jars to inspect the active workspace. Each workspace saves input paths and stable IDs. Flat indexes rebuild from the source files when you open or switch to a workspace. Paths refer to the server filesystem.\n",
        "Start with list_classes using name for a case-insensitive substring, then use class_info or list_methods to inspect exact declarations and JVM descriptors. Pass jar and entry from a hit to get_class or the method inspection tools. Preserve archive prefixes and the !/ separator in entries for nested JARs.\n",
        "Use list_routes for URL declarations. Filter with path, method or kind. Inspect source for the declaring file and use jar and entry to open the associated class when available.\n",
        "For a concrete URL, call match_url with url and, if known, method and context_path. Read each application separately. Check filter_order_known, interceptor_order_known and null order values before reporting each sequence.\n",
        "Use search with method_references for exact bytecode operands. For an inherited, overridden, or interface method, load the relevant dependencies and use dispatch_references to find possible callers. A zero-hit exact query only describes the requested bytecode symbol. For an incoming chain use find_call_chains, and for outgoing calls use calls_from.\n",
        "Read the result location and target separately. A reference hit identifies the containing method and bytecode offset, while target identifies the operand. Incoming chains are ordered from caller to callee. Each hop's sites belong to that hop. Dispatch and chain results describe static possibilities in the loaded classpath.\n",
        "Use scope.limit for large result lists. Read hits as the total after filters, then submit next_offset as scope.offset with the same query and filters. Use type_uses when you need declarations and annotations as well as bytecode type operands.\n",
        "Re-add an input to check its SHA-256 and reuse the JAR ID. Changed archive content rebuilds the index. Identical content reuses it. Use list_jars to read the indexed sha256 and compare it with a local file, or refresh_workspace to check several inputs in bulk.\n",
        "For get_class, decompile_class, and method_source, check isError, then read structuredContent.source directly. If rendering fails, source includes the reason and available bytecode as comments. For an instruction-only view use method_bytecode and read structuredContent.instructions. Use decompile_jars to export a batch to disk."
      )))
  }

  async fn list_tools(&self, request: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> std::result::Result<ListToolsResult, ErrorData> {
    if request.is_some_and(|request| request.cursor.is_some()) {
      return Err(ErrorData::invalid_params("tool list has no continuation cursor", None));
    }
    Ok(ListToolsResult::with_all_items(self.tools.to_vec()))
  }

  fn get_tool(&self, name: &str) -> Option<Tool> {
    self.tools.iter().find(|tool| tool.name == name).cloned()
  }

  async fn call_tool(&self, request: CallToolRequestParams, context: RequestContext<RoleServer>) -> std::result::Result<CallToolResponse, ErrorData> {
    let args = Value::Object(request.arguments.unwrap_or_default());
    let result = if matches!(request.name.as_ref(), "decompile_class" | "decompile_jars") {
      self.decompile(&request.name, args, context).await
    } else {
      let command = match parse(&request.name, args) {
        Ok(command) => command,
        Err(error) => return Ok(tool_error(error).into()),
      };
      self.run_workspace_command(command, context).await
    };
    Ok(
      match result {
        Ok(value) => CallToolResult::structured(value),
        Err(error) => tool_error(error),
      }
      .into(),
    )
  }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
  /// Search by `kind` and supply the fields for that kind. Only method queries also allow omitting `kind`, which selects `method_references`.
  /// Use `dispatch_references` to include inherited, overridden, or interface call targets.
  query: SearchQuery,
  /// Optional result-origin filters and pagination. Example `{"jar":2,"package":"com.example","app_only":true,"limit":50}`.
  /// Class-name query aliases accept just `jar` as their scope. Use `list_classes` for explicit name or prefix matching.
  #[serde(default)]
  scope: Scope,
}

#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
enum SearchQuery {
  ClassNames(ClassNameQuery),
  Indexed(Query),
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ClassNameQuery {
  /// Find class declarations using `name`.
  Types {
    /// A value containing `.` is a case-sensitive qualified name prefix. Other values are case-insensitive substrings of class names.
    name: String,
    /// Restrict the class results to this loaded input ID.
    jar: Option<usize>,
  },
  /// Find class declarations using `value`, with the same matching rules as `types`.
  Class {
    /// A value containing `.` is a case-sensitive qualified name prefix. Other values are case-insensitive substrings of class names.
    value: String,
    /// Restrict the class results to this loaded input ID.
    jar: Option<usize>,
  },
}

fn tools() -> Vec<Tool> {
  vec![
    tool::<Empty>("current_workspaces", concat!(
      "Report the currently selected workspace for this server process. Call with {}. ",
      "Returns current (a single workspace name or null), loaded (the count of loaded inputs), and unavailable (saved inputs that could not be loaded). ",
      "Works before selecting a workspace. Use this after create_workspace or switch_workspace before reusing an input ID. Use list_workspaces to see saved names."
    ), true),
    tool::<ListWorkspaces>("list_workspaces", concat!(
      "List workspaces in ~/.rustflower/workspaces and compatible workspaces in ~/.vineflower/workspaces. Call with {} for the five most recently opened, or pass {\"limit\":20} for more. ",
      "Returns total, current (the selected name or null), and workspaces with name and last_opened_ms (Unix epoch milliseconds). ",
      "Works before selecting a workspace. Use a returned name with switch_workspace."
    ), true),
    tool::<WorkspaceName>("create_workspace", concat!(
      "Create and select an empty workspace with the required name. Example {\"name\":\"backend\"}. ",
      "When the server starts without --workspace, use this tool before adding JARs or running index searches for a new workspace. ",
      "An existing name returns an error. Use list_workspaces and switch_workspace to reopen an existing workspace. ",
      "Returns the selected name with loaded and unavailable both zero. Creation changes the selected workspace for this server process."
    ), false),
    tool::<WorkspaceName>("switch_workspace", concat!(
      "Select an existing workspace by name. Example {\"name\":\"backend\"}. Find workspace names with list_workspaces. ",
      "Restores saved paths and IDs and rebuilds Flat indexes in parallel using the available logical CPUs. Use create_workspace when starting a new workspace. ",
      "Returns name and counts of loaded and unavailable inputs. A switch affects all clients of this server process. IDs are scoped to the selected workspace."
    ), false),
    tool::<AddJar>("add_jar", concat!(
      "Load and index a JAR, Spring Boot fat JAR, WAR, or directory from the server filesystem. ",
      "Packaged archives index application classes and nested dependencies under one input ID. Directory scans detect JARs, WARs, and WEB-INF/classes or BOOT-INF/classes roots recursively and give each discovered input its own ID. ",
      "Use list_routes to inspect URL declarations, including WEB-INF/web.xml alongside classes or in an exploded WAR without a classes directory. ",
      "Directory inputs are indexed in parallel and reported in scan order. For a single input, archive reading and class indexing can overlap on separate threads. Set jobs to cap workers below the available logical CPU count, or set 1 for serial. The default uses the available logical CPUs. ",
      "Searches and listings can read the last committed workspace while indexing is in progress. New or updated indexes become visible when this call commits. Workspace changes from other calls are queued. ",
      "Pass the WEB-INF/classes path directly to load only that directory. Example `{\"path\":\"D:/apps/webapp\"}`. ",
      "A single archive returns jar, path, changed and sha256 (lowercase hex of the indexed archive bytes). Re-adding a path checks SHA-256. A different hash rebuilds its index under the same ID and returns changed=true. An identical hash reuses the index and returns changed=false. ",
      "Archives with the same SHA-256 can share one search index. Each path keeps its own input ID and remains separately searchable and removable. ",
      "A directory returns counts, per-input results and scan_errors. Archive entries include sha256. A loose class directory has no archive sha256. Use refresh_workspace to check several known inputs at once."
    ), false),
    tool::<RemoveJar>("remove_jar", concat!(
      "Remove a loaded input and release its temporary index. Example `{\"jar\":2}`. Find the ID with list_jars or the jar field of a search hit. ",
      "Removing a fat JAR or WAR also removes the classes and nested dependencies indexed under its ID. The ID is retired. Re-add the original path to load that input again."
    ), false),
    tool::<Refresh>("refresh_workspace", concat!(
      "Synchronize the workspace with files on disk. Use `{}` to check known inputs, `{\"jar\":2}` to check one ID, or `{\"path\":\"D:/apps/webapp\"}` to rescan a directory. ",
      "A directory rescan discovers newly available inputs below that path. Changed inputs are reindexed under their existing IDs and missing inputs are removed. ",
      "Read added, updated, removed, unchanged, failed, results and scan_errors to distinguish successful changes from input errors. Persisted workspaces save the resulting input list."
    ), false),
    tool::<Empty>("list_jars", concat!(
      "List the current workspace's loaded inputs. Call with `{}` and read structuredContent.jars. Each item contains a numeric jar ID, a server-side path, and sha256 for archive files. ",
      "sha256 describes the indexed archive bytes. Compare it with the SHA-256 of your local file. Call add_jar again if the file on disk has changed. ",
      "Use these IDs in get_class, list_methods, remove_jar and scope.jar. An input can be a class directory or a packaged archive containing several nested dependencies."
    ), true),
    tool::<ListClasses>("list_classes", concat!(
      "Find class declarations in the loaded inputs. Example `{\"name\":\"License\"}` performs a case-insensitive substring search on the qualified name. ",
      "Use `{\"prefix\":\"com.example.auth.\"}` for a case-sensitive prefix, or combine name and prefix to require both. Optionally restrict results by jar ID. ",
      "Each result includes its class name, modifiers array, jar ID and exact entry. A class kind such as interface or enum appears in modifiers. Reuse jar and entry when opening a definition. Use type_uses to find code that refers to that type."
    ), true),
    tool::<ListMethods>("list_methods", concat!(
      "List methods declared by loaded classes. Example `{\"class_name\":\"com.example.Child\",\"filter\":\"run\"}` uses an exact class name and a case-insensitive method-name substring. ",
      "Pass jar and entry to select a specific definition. Results include owner, name, JVM descriptor, entry and a modifiers array such as [\"public\",\"static\"] or [\"private\",\"native\"]. ",
      "Methods with no explicit modifiers have an empty array. JVM-specific flags such as bridge, varargs and synthetic appear by name. ",
      "For an inherited declaration, use class_info to follow parent and interfaces. To find callers of an inherited or overridden method, use search with dispatch_references."
    ), true),
    tool::<MatchUrl>("match_url", concat!(
      "Match a concrete URL or request path against the loaded declarations locally. No HTTP requests are made. ",
      "Examples: {\"url\":\"/v1/books/42\",\"method\":\"GET\"} or {\"url\":\"https://example.org/store/api/books/42\",\"context_path\":\"/store\",\"jar\":0}. ",
      "The host, query and fragment do not select an application. Pass jar for a specific deployment. Each WAR, Boot archive or standalone JAR is independent. ",
      "Loaded classes and libraries under the same exploded WEB-INF or BOOT-INF are grouped. Omit method for all verbs. Dispatcher defaults to REQUEST. ",
      "Read structuredContent.results by application. hits counts applications, including those matching filters alone. ",
      "filters contains URL mappings first, then bindings to the selected servlet. order is one-based. If filter_order_known is false, ",
      "null order means relative order is uncertain, for example tied or dynamic Spring orders, annotations or multiple fragments. mapping_order is local to the source descriptor. ",
      "For Spring Boot filters spring_order is the signed sorting key, NOT the chain position. Use the returned sequence and order. ",
      "Within each phase, registrations with match_after=false precede declarative mappings, followed by registrations with match_after=true. ",
      "Lower spring_order runs first within each group. order_source identifies setOrder, class @Order, default or unknown. ",
      "conditional_filters and conditional_servlets list potential matches that require a Spring condition, profile or deployment configuration. ",
      "They do not take a numbered position. filter_order_known describes only filters. Check runtime configuration before including these candidates. ",
      "For servlet Spring Security, pass method when known, e.g. {\"url\":\"/books/42\",\"method\":\"GET\"}. ",
      "Read security_chain for the first matching SecurityFilterChain bean in ascending @Order, default last. ",
      "The securityMatcher on HttpSecurity selects a chain. Path specificity and authorization rules do not choose the chain. ",
      "registration is its bean name, source its configuration class, name and descriptor identify the factory method. ",
      "proxy_order links the chain to a known outer servlet filter. If absent, its placement among servlet filters is unknown. ",
      "security_chain.filters lists explicit addFilter, addFilterBefore, addFilterAfter and addFilterAt registrations in chain order. ",
      "filter_scope=explicit excludes implicitly installed framework filters. An anchor denotes a position and need not be present. ",
      "order is one-based among explicit registrations. When filter_order_known is false, null entries have ambiguous positions, including ties at addFilterAt. ",
      "conditional_security_chains are mutually exclusive candidates for profiles, unresolved matchers, missing HTTP method or ties. Do not concatenate them. ",
      "Absence of a chain or filter in static results does not establish runtime behavior. ",
      "For Spring MVC read filters, the selected DispatcherServlet, interceptors in preHandle order, then controllers. ",
      "Interceptor order is one-based within its own chain. XML mvc:interceptors and MappedInterceptor beans run first in bean registration order. ",
      "Static imports are expanded at the import site. For XML order_source=xml and registration_order is the position within xml_root. ",
      "Independent XML roots can have unknown relative positions. Java registrations follow them even with negative spring_order values. ",
      "For Java spring_order is the signed order(int) value, default 0. Lower values run first within the Java group. ",
      "Ties retain registration order within addInterceptors. Configurer @Order can resolve ties across configurers. If interceptor_order_known is false, do not infer positions for null order entries. ",
      "Patterns use the MVC path inside the servlet mapping. A matching exclusion overrides all includes. ",
      "conditional_interceptors are candidates only, e.g. a conditional configurer, unresolved implementation, custom matcher or no indexed MVC handler. ",
      "preHandle can stop the chain. On normal completion postHandle and afterCompletion run in reverse order. ",
      "servlets contains the winning mapping (exact, longest prefix, extension, default). controllers contains matching handler candidates, including ",
      "Spring paths relative to a mapped DispatcherServlet and Struts 2 paths with the conventional .action suffix. Use jar and entry with get_class, or owner/name/descriptor with method_source. ",
      "Read kind before opening source. A proxy is a gateway predicate. A registration points to the method installing the route when the actual callback is unknown. Neither proves that the application has a controller for this path. ",
      "These are static candidates. Dynamic registrations, filter short-circuits, header and parameter conditions can change runtime behavior. ",
      "Check warnings for unsupported declarations. For raw mapping patterns or substring searches use list_routes."
    ), true),
    tool::<ListRoutes>("list_routes", concat!(
      "Find declared URL mappings in the loaded workspace without running the application. Use {} to list mappings or ",
      "{\"path\":\"books\",\"method\":\"GET\",\"scope\":{\"app_only\":true,\"limit\":30}} to narrow the results. ",
      "Use {\"kind\":\"filter\"} for filters, {\"kind\":\"servlet\"} for servlets, or {\"framework\":\"struts2\"} for Struts 2. ",
      "Use {\"framework\":\"spring-security\",\"kind\":\"security_chain\"} to list servlet SecurityFilterChain beans. ",
      "Use {\"kind\":\"security_filter\"} to list explicitly added filters. Both share registration (bean name) and source (configuration class). ",
      "matcher_patterns contains the active securityMatcher values, default /**. The last securityMatcher replaces prior values. ",
      "matcher=dynamic is a runtime selector. spring_order on a chain is the factory method's @Order or lowest precedence. ",
      "For security_filter, mapping names the addFilter operation, anchor is its relative reference class, and registration_order is declaration order. ",
      "Use match_url with a concrete URL and method to select the chain and order its explicit filters. ",
      "Use {\"kind\":\"interceptor\"} for Spring MVC HandlerInterceptor registrations in Java addInterceptors or XML mvc:interceptors and MappedInterceptor beans. ",
      "For XML, mapping identifies the element or bean class, registration may name the delegate bean, source is the declaring XML, and entry points to the implementation when resolved. ",
      "XML mapping and exclude-mapping paths or MappedInterceptor constructor arguments appear in include_patterns and exclude_patterns. ",
      "order_source=xml uses registration_order within xml_root, without a Java spring_order. Unresolved references and profiles are conditional. ",
      "One result per registration, including repeated references to the same bean. path is the first include in list_routes and the matched include in match_url. ",
      "For Java, include_patterns lists all addPathPatterns values (default /**). exclude_patterns lists excludePathPatterns. ",
      "Java registration identifies the configurer method and bytecode offset. spring_order comes from order(int), default 0. ",
      "registration_order counts registrations within the Java method. Use match_url for the actual URL order. ",
      "configurer_order is the WebMvcConfigurer class @Order, default 2147483647. For implementation source pass jar and entry to get_class. ",
      "Spring Boot FilterRegistrationBean and ServletRegistrationBean use framework=servlet. Use framework=spring-boot to select Boot registrations alone. ",
      "For these mappings source identifies the configuration class, mapping includes the factory method and entry points to the registered class when available. ",
      "setOrder on FilterRegistrationBean controls its spring_order (default 2147483647). Auto-registered Spring filters use the Filter class @Order. ",
      "@Order on a @Bean method does not set the filter order. Disabled registrations are skipped. ",
      "conditional=true marks conditional Spring registrations, including Boot auto-configuration found in libraries. ",
      "Covers Servlet annotations, web.xml, web-fragment.xml, Spring MVC and WebFlux, JAX-RS, Micronaut, Struts, WebSocket, Play, ",
      "Quarkus reactive routes, Armeria, Jooby, Solon, Nutz, JFinal, Vaadin, CXF and JAX-WS. ",
      "Includes static server registrations in Javalin, Vert.x, Spark Java, Undertow, Helidon, Ratpack, JDK HttpServer, ServletContext and supported Java routing builders. ",
      "Use kind=proxy for Spring Cloud Gateway and Zuul inbound paths from application YAML or properties. These can come from different configuration profiles. ",
      "For handler code registrations mapping identifies the framework API, registration records the enclosing method and bytecode offset. ",
      "A resolved callback uses kind=handler. When kind=registration, owner/name/descriptor locate the registering method only. ",
      "Unresolved dynamic paths are skipped. Client calls, API documentation and arbitrary string literals are not route declarations. ",
      "Each result has jar, path, http_method, framework, kind, source (declaration file) and mapping (annotation or config element). ",
      "When present, use jar and entry with get_class. Pass owner, name and descriptor as method to method_source for a Java handler. ",
      "Filter rows describe dispatch coverage. registration is the configured name and dispatchers lists dispatcher types. For servlet-name bindings target_servlet identifies the servlet. If target_resolved is false, the name has no mapped path in this input. Other empty servlet patterns mean the context root. ",
      "mapping_order is a local descriptor position. Use match_url to match an actual request and order the applicable filters. ",
      "ANY means no verb restriction in the declaration. Paths are static templates relative to the application or framework, without inferred deployment contexts, Struts extensions or runtime registration. ",
      "Check warnings for unreadable descriptors. hits is the filtered total. Reuse next_offset in scope.offset to continue."
    ), true),
    tool::<InspectClass>("class_info", concat!(
      "Inspect an exact class name or .class entry. Example `{\"class\":\"com.example.Child\"}`. Each definition includes its origin path and entry, parent, interfaces, declared fields and methods. ",
      "Classes, fields and methods each include a modifiers array. Fields and methods also include their JVM descriptors. Use active to identify the definition used by the workspace's class hierarchy when several inputs define the same class. Specify jar to restrict the displayed definitions. ",
      "Use list_classes to discover a class by substring and get_class to read the source."
    ), true),
    tool::<CallsFrom>("calls_from", concat!(
      "Find direct outgoing call sites in a method body. Example `{\"from\":{\"symbol\":\"com.example.App.run()V\"},\"scope\":{\"limit\":30}}`. ",
      "Each row gives the caller's jar and entry, the instruction pc and opcode, and the operand's target_owner, target_method and target_descriptor. ",
      "When a declaration is available in the loaded classpath, resolved gives its owner, path, jar and entry. An invokedynamic row has dynamic=true and describes the dynamic call site. ",
      "Use search with method_references or dispatch_references for incoming calls, or find_call_chains to trace multiple hops."
    ), true),
    tool::<FindTypeUses>("type_uses", concat!(
      "Find uses of an exact type in the loaded classpath. Example `{\"owner\":\"com.example.Token\",\"kind\":\"method_signature\"}`. ",
      "Kinds are bytecode, extends, implements, field_type, method_signature, annotation and class_signature. Omit kind to combine them. ",
      "A location gives its containing class, jar, entry and category. Member uses may include member and descriptor. Bytecode uses also include pc and opcode. ",
      "Use scope to restrict locations or paginate. Use search with kind=types to find declarations and kind=subtypes to find descendants."
    ), true),
    tool::<SearchArgs>(
      "search",
      concat!(
        "Search the loaded workspace by supplying a query object of one of the following kinds.\n",
        "- strings with value finds case-sensitive substrings of string constants. Results include the class entry, constant pool index and full value.\n",
        "- string_references with value finds the bytecode instructions using that complete string. Use strings first if you know only part of the value.\n",
        "- method_references finds call operands matching the requested owner, method and signature. A symbol example is `{\"query\":{\"kind\":\"method_references\",\"symbol\":\"java.lang.String.length()I\"}}`. ",
        "Alternatively supply owner, name and descriptor. A method name without parameters matches overloads. Java parameters in parentheses match by parameter types. A full JVM descriptor includes the return type. Omit kind for method_references.\n",
        "- dispatch_references uses the same input shapes and loaded hierarchy to find immediate possibilities for inherited, overridden and interface methods. Example `{\"query\":{\"kind\":\"dispatch_references\",\"symbol\":\"example.Child.run()V\"}}`. ",
        "Load the declaring class, its interfaces, and related dependencies for hierarchy resolution. via_hierarchy marks a hierarchy match and target retains the instruction's original operand.\n",
        "- field_references requires owner, name and a JVM field descriptor such as I or Ljava/lang/String;. It finds field reads and writes.\n",
        "- type_references takes owner and finds explicit class operands in instructions. Use type_uses to include declaration metadata.\n",
        "- subtypes takes owner and finds descendants. Set direct=true for one edge or include_interfaces=true to include interface definitions in the results.\n",
        "- types with name or class with value finds declarations. Terms with dots are case-sensitive qualified prefixes. Other terms are case-insensitive substrings. Use list_classes.name when you want a dotted substring.\n",
        "Dotted and JVM slash-separated owners are accepted. Reference hits identify the containing method via jar, entry, name and descriptor. pc is the bytecode offset. ",
        "For indexed queries use scope.jar, package, app_only, limit and offset. hits counts all matching rows after filters, and next_offset is present when another page is available. Class-name aliases accept jar scope."
      ),
      true,
    ),
    tool::<GetClass>("get_class", concat!(
      "Decompile a class from the loaded workspace and return source in the response. Pass `entry` as an exact dotted name, JVM name, or .class entry. ",
      "Example `{\"jar\":2,\"entry\":\"BOOT-INF/lib/lib.jar!/com/example/Outer$Inner.class\"}`. Prefer jar and entry from the same hit to select duplicate and multi-release definitions. ",
      "Check isError, then read structuredContent.source directly. On a decompilation failure this string includes the reason and available bytecode as comments. ",
      "The returned source unit can be the enclosing class of the requested type, as identified by source_class and file_name. Use list_classes for fuzzy lookup and method_source to focus on a method and its overloads."
    ), true),
    tool::<InspectMethod>("method_source", concat!(
      "Return a Java source unit focused on the matching methods of one loaded class definition. A name such as `{\"method\":{\"symbol\":\"com.example.App.run\"}}` returns all overloads in that definition together. ",
      "Specify Java parameters such as run(java.lang.String) to narrow the match. Use a full JVM descriptor such as run()V to select exactly one signature. If matches come from more than one definition, pass jar or the exact entry from the desired hit. ",
      "Check isError, then read structuredContent.source directly. Failed methods include the reason and available bytecode as comments. Read source_class and file_name for the containing unit. A single selection includes descriptor. Multiple selections include the descriptors array. ",
      "Use list_methods to obtain the declaring owner and descriptor, especially for inherited or bridge methods. Use method_bytecode to inspect instructions directly."
    ), true),
    tool::<InspectMethod>("method_bytecode", concat!(
      "Return a text disassembly of a specific declared method's instructions and exception handlers. Example `{\"method\":{\"owner\":\"com/example/App\",\"name\":\"run\",\"descriptor\":\"()V\"},\"jar\":2}`. ",
      "Read structuredContent.instructions for hexadecimal offsets, bytecode instructions and exception handlers. has_code=false with an empty instructions array describes a method without a Code attribute, such as an abstract or native method. ",
      "Use entry to select a particular class file within the identified input and method_source to read the rendered Java."
    ), true),
    tool::<DecompileClass>("decompile_class", concat!(
      "Decompile one class directly from a local input path, independently of the loaded search workspace. ",
      "Example `{\"input\":\"D:/apps/app.jar\",\"class\":\"com.example.Outer$Inner\"}`. The class selects an exact dotted name, slash-separated name or .class entry. ",
      "Check isError, then read structuredContent.source directly. On a decompilation failure this string includes the reason and available bytecode as comments. Read file_name for the returned source unit and sha256 for the archive that was read. Use get_class to select an indexed definition and resolve further dependencies from the loaded inputs."
    ), true),
    tool::<DecompileJars>("decompile_jars", concat!(
      "Export source for a local .jar file or all .jar files recursively under a directory. Example `{\"input\":\"D:/apps/lib\",\"output_dir\":\"D:/sources\",\"skip_public_libraries\":true}`. ",
      "Results go into a new subdirectory per JAR, retaining its relative path and .jar suffix, for example D:/sources/nested/util.jar. An existing per-JAR output directory is reported as a failure for that input. ",
      "skip_public_libraries uses SHA-1 cache matches to skip confirmed public artifacts. With public_library_lookup=true it also checks public repositories for unknown hashes. Both switches default to false. ",
      "Read succeeded, partial, failed, skipped and the per-JAR results. Partial outputs include errors encountered during decompilation. Use add_jar for building a search index."
    ), false),
    tool::<FindCallChains>(
      "find_call_chains",
      concat!(
        "Find shortest-first static call paths ending at to. Example `{\"to\":{\"symbol\":\"example.Child.run()V\"},\"polymorphic\":true,\"max_depth\":2,\"max_paths\":20}` walks backward one or two calls. ",
        "Supply from to restrict paths to those starting at a particular declaration. Use max_depth=1 for direct callers. Set polymorphic=true for inherited methods, overrides, or interface invocation. ",
        "hits counts returned paths. Each path orders hops from caller to callee. A hop's sites belong to that hop and include pc, opcode, operand target and via_hierarchy. ",
        "For abstract targets, callee can stand for the queried declaration. Only the final hop reaches to. truncated means the result count or expansion budget was reached. Increase max_paths or max_expansions to search further within max_depth."
      ),
      true,
    ),
  ]
}

fn tool<T: JsonSchema + 'static>(name: &'static str, description: &'static str, read_only: bool) -> Tool {
  Tool::new(name, description, serde_json::Map::new()).with_input_schema::<T>().with_annotations(
    ToolAnnotations::new()
      .read_only(read_only)
      .destructive(false)
      .idempotent(true)
      .open_world(false),
  )
}

fn parse(name: &str, args: Value) -> std::result::Result<Command, String> {
  let invalid = |error| format!("invalid arguments: {error}");
  Ok(match name {
    "current_workspaces" => {
      let _: Empty = serde_json::from_value(args).map_err(invalid)?;
      Command::CurrentWorkspace
    }
    "list_workspaces" => Command::ListWorkspaces(serde_json::from_value(args).map_err(invalid)?),
    "create_workspace" => Command::CreateWorkspace(serde_json::from_value(args).map_err(invalid)?),
    "switch_workspace" => Command::SwitchWorkspace(serde_json::from_value(args).map_err(invalid)?),
    "add_jar" => Command::Add(serde_json::from_value(args).map_err(invalid)?),
    "remove_jar" => Command::Remove(serde_json::from_value(args).map_err(invalid)?),
    "refresh_workspace" => Command::Refresh(serde_json::from_value(args).map_err(invalid)?),
    "class_info" => Command::ClassInfo(serde_json::from_value(args).map_err(invalid)?),
    "calls_from" => Command::CallsFrom(serde_json::from_value(args).map_err(invalid)?),
    "type_uses" => Command::TypeUses(serde_json::from_value(args).map_err(invalid)?),
    "method_source" => Command::MethodSource(serde_json::from_value(args).map_err(invalid)?),
    "method_bytecode" => Command::MethodBytecode(serde_json::from_value(args).map_err(invalid)?),
    "list_jars" => {
      let _: Empty = serde_json::from_value(args).map_err(invalid)?;
      Command::List
    }
    "list_classes" => Command::ListClasses(serde_json::from_value(args).map_err(invalid)?),
    "list_routes" => Command::ListRoutes(serde_json::from_value(args).map_err(invalid)?),
    "match_url" => Command::MatchUrl(serde_json::from_value(args).map_err(invalid)?),
    "list_methods" => Command::ListMethods(serde_json::from_value(args).map_err(invalid)?),
    "search" => {
      let SearchArgs { query, scope } = serde_json::from_value(args).map_err(invalid)?;
      match query {
        SearchQuery::ClassNames(ClassNameQuery::Types { name, jar } | ClassNameQuery::Class { value: name, jar }) => {
          if scope.package.is_some() || scope.app_only || scope.limit.is_some() || scope.offset != 0 || (jar.is_some() && scope.jar.is_some() && jar != scope.jar) {
            return Err("class-name searches accept only a single JAR ID as their scope".into());
          }
          Command::ListClasses(ListClasses { jar: jar.or(scope.jar), name: None, prefix: None }.with_term(Some(name)))
        }
        SearchQuery::Indexed(query) => Command::Query(Search { query, scope }),
      }
    }
    "get_class" => Command::GetClass(serde_json::from_value(args).map_err(invalid)?),
    "find_call_chains" => Command::FindCallChains(serde_json::from_value(args).map_err(invalid)?),
    _ => return Err(DecompError::illegal_argument(format!("unknown tool: {name}")).to_string()),
  })
}

fn tool_error(message: String) -> CallToolResult {
  CallToolResult::error(vec![ContentBlock::text(message)])
}

#[cfg(test)]
mod tests {
  use std::num::NonZeroUsize;
  use std::sync::{atomic::{AtomicBool, Ordering}, mpsc};
  use std::time::Duration;

  use super::*;
  use crate::search::session::AddedJar;

  #[test]
  fn add_keeps_committed_indexes_readable_until_it_publishes() -> Result<()> {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/search/dispatch.jar");
    let folder = tempfile::tempdir()?;
    let new_jar = folder.path().join("new.jar");
    std::fs::copy(&fixture, &new_jar)?;
    let workspace = Mutex::new(Session::open(&[fixture])?);

    let (entered, waiting) = mpsc::channel();
    let (resume, resumed) = mpsc::channel();
    let resumed = Mutex::new(resumed);
    let signaled = AtomicBool::new(false);
    std::thread::scope(|scope| -> Result<()> {
      let worker = std::thread::Builder::new().spawn_scoped(scope, || {
        let session = workspace.lock().map_err(|error| error.to_string())?;
        add_to_workspace(&workspace, session, AddJar { path: new_jar, jobs: NonZeroUsize::new(1) }, &|| {
          if signaled.swap(true, Ordering::Relaxed) {
            return false;
          }
          entered.send(()).is_err() || resumed.lock().map_or(true, |receiver| receiver.recv().is_err())
        })
      })?;
      let ready = waiting.recv_timeout(Duration::from_secs(5));
      let visible = workspace.try_lock().map(|session| session.archive_snapshot().len())
        .map_err(|error| DecompError::illegal_state(error.to_string()));
      let _ = resume.send(());
      let reply = worker.join().map_err(|_| DecompError::illegal_state("test index worker failed"))?
        .map_err(DecompError::illegal_state)?;
      ready?;
      assert_eq!(visible?, 1);
      assert!(matches!(reply, Reply::Added(AddedJar { jar: 1, changed: true, .. })));
      Ok(())
    })?;
    assert_eq!(workspace.lock().map_err(|error| DecompError::illegal_state(error.to_string()))?.archive_snapshot().len(), 2);
    Ok(())
  }
}
