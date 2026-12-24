mod completion;
mod output;
mod style;

use std::io::{self, BufRead, IsTerminal, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::Instant;

use anstream::AutoStream;
use clap::{error::ErrorKind, CommandFactory, Parser, Subcommand};
use rustyline::error::ReadlineError;
use rustyline::history::MemHistory;
use rustyline::{ColorMode, CompletionType, Config, Editor};

use super::call_chain::{default_depth, default_expansions, FindCallChains};
use super::inspection::{CallsFrom, FindTypeUses, InspectClass, InspectMethod, TypeUseKind};
use super::method_query::MethodSearch;
use super::model::{normalize_owner, Query, Result};
use super::refresh::Refresh;
use super::scope::Scope;
use super::session::{AddJar, Command, GetClass, ListClasses, ListMethods, RemoveJar, Search, Session};
use super::routes::{ListRoutes, MatchUrl};
use super::workspace::{ListWorkspaces, Workspace, WorkspaceName, DEFAULT_WORKSPACE_LIMIT};
use crate::DecompError;
use style::{Theme, ACCENT, DETAIL, ERROR, TITLE};

#[derive(Parser)]
#[command(name = "rustflower cli", no_binary_name = true, about = "Open the archive search shell")]
struct Startup {
  /// Select a named workspace and rebuild its indexes from saved input paths.
  #[arg(long, value_name = "NAME")]
  workspace: Option<String>,
  /// Disable colors in the interactive shell.
  #[arg(long)]
  no_color: bool,
}

#[derive(Parser)]
#[command(
  name = "rustflower cli",
  about = "Interactive search and decompilation of Java archives",
  after_help = "Methods accept java.lang.String.length(), java.lang.String.length, or java/lang/String.length()I.",
  no_binary_name = true
)]
struct Line {
  #[command(subcommand)]
  action: Action,
}

#[derive(Subcommand)]
enum Action {
  /// Show the selected workspace and its input counts.
  CurrentWorkspace,
  /// List recently opened workspaces.
  Workspaces {
    /// Maximum number of results.
    #[arg(long, default_value_t = DEFAULT_WORKSPACE_LIMIT)]
    limit: usize,
  },
  /// Create and select an empty workspace with a new name.
  CreateWorkspace { name: String },
  /// Select or create a named workspace and load its inputs.
  Workspace { name: String },
  /// Index a JAR, fat JAR, WAR, or recursively index archives and application classes in a directory.
  Add {
    path: PathBuf,
    /// Maximum indexing workers. Defaults to the number of available logical CPUs and is capped at that number. Use 1 for serial indexing.
    #[arg(long)]
    jobs: Option<NonZeroUsize>,
  },
  /// Unload a JAR by ID.
  Remove { jar: usize },
  /// Refresh loaded indexes, or synchronize the inputs under a directory.
  Refresh {
    #[arg(conflicts_with = "jar")]
    path: Option<PathBuf>,
    #[arg(long)]
    jar: Option<usize>,
  },
  /// List loaded JARs and their IDs.
  Jars,
  /// Find classes by name or qualified name prefix.
  Classes {
    /// Dotted names use a case-sensitive prefix. Other names, or names used with --prefix, use a case-insensitive substring.
    #[arg(value_name = "NAME", conflicts_with = "name")]
    term: Option<String>,
    /// Case-sensitive prefix of the qualified class name.
    #[arg(long)]
    prefix: Option<String>,
    /// Force a case-insensitive substring of the qualified class name.
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    jar: Option<usize>,
  },
  /// List method declarations, including their JVM descriptors.
  Methods {
    class: Option<String>,
    #[arg(long)]
    jar: Option<usize>,
    #[arg(long)]
    entry: Option<String>,
    #[arg(long)]
    filter: Option<String>,
  },
  /// Show routes, servlet filters, Spring Security chains and Spring MVC interceptors from XML and Java.
  #[command(visible_alias = "urls")]
  Routes(ListRoutes),
  /// Match a URL to servlet filters, a Spring Security chain, MVC interceptors and controllers.
  #[command(visible_alias = "url")]
  MatchUrl(MatchUrl),
  /// Show class definitions, inheritance and declared fields and methods.
  ClassInfo {
    class: String,
    #[arg(long)]
    jar: Option<usize>,
  },
  /// Decompile a class from the loaded JARs.
  Source {
    /// Exact dotted or slash-separated class name, or a .class entry.
    class: String,
    /// Class entry in the legacy form `source <JAR> <ENTRY>`.
    #[arg(value_name = "ENTRY", conflicts_with = "jar")]
    legacy_entry: Option<String>,
    /// Select a JAR by ID when multiple archives contain the class.
    #[arg(long)]
    jar: Option<usize>,
  },
  /// Decompile the matching method or overloads in one Java source unit.
  MethodSource {
    method: String,
    #[arg(long)]
    jar: Option<usize>,
    #[arg(long)]
    entry: Option<String>,
  },
  /// Display the selected method's instructions and exception handlers.
  MethodBytecode {
    method: String,
    #[arg(long)]
    jar: Option<usize>,
    #[arg(long)]
    entry: Option<String>,
  },
  /// Find string constants containing the given text.
  Strings { value: String, #[command(flatten)] scope: Scope },
  /// Find bytecode instructions that reference an exact string.
  StringRefs { value: String, #[command(flatten)] scope: Scope },
  /// Find direct calls to a method or an overload family.
  MethodRefs { method: String, #[command(flatten)] scope: Scope },
  /// Find field reads and writes.
  FieldRefs { owner: String, name: String, descriptor: String, #[command(flatten)] scope: Scope },
  /// Find bytecode instructions that reference a type.
  TypeRefs { owner: String, #[command(flatten)] scope: Scope },
  /// Find uses of a type in bytecode, declarations and annotations.
  TypeUses {
    owner: String,
    #[arg(long, value_enum)]
    kind: Option<TypeUseKind>,
    #[command(flatten)]
    scope: Scope,
  },
  /// List methods called directly by the specified method and their bytecode offsets.
  CallsFrom { method: String, #[command(flatten)] scope: Scope },
  /// Find subclasses or interface implementations.
  Subtypes {
    owner: String,
    #[arg(long)]
    direct: bool,
    #[arg(long)]
    include_interfaces: bool,
    #[command(flatten)]
    scope: Scope,
  },
  /// Find calls that may dispatch to a method implementation.
  DispatchRefs { method: String, #[command(flatten)] scope: Scope },
  /// Find caller chains to one method, or paths between two specified methods.
  Chain {
    /// Target method when used alone, or entry method when followed by TO.
    from_or_target: String,
    /// Target method for a search with a specified entry method.
    to: Option<String>,
    #[arg(long)]
    polymorphic: bool,
    #[arg(long, default_value_t = default_depth())]
    max_depth: usize,
    /// Maximum number of paths to return. Omit for no result count limit.
    #[arg(long)]
    max_paths: Option<NonZeroUsize>,
    #[arg(long, default_value_t = default_expansions())]
    max_expansions: usize,
  },
  /// End the current session.
  Exit,
}

impl Action {
  fn into_command(self) -> Result<Option<Command>> {
    let search = |query, scope| Command::Query(Search { query, scope });
    Ok(Some(match self {
      Self::CurrentWorkspace => Command::CurrentWorkspace,
      Self::Workspaces { limit } => Command::ListWorkspaces(ListWorkspaces { limit }),
      Self::CreateWorkspace { name } => Command::CreateWorkspace(WorkspaceName { name }),
      Self::Workspace { name } => Command::SwitchWorkspace(WorkspaceName { name }),
      Self::Add { path, jobs } => Command::Add(AddJar { path, jobs }),
      Self::Remove { jar } => Command::Remove(RemoveJar { jar }),
      Self::Refresh { path, jar } => Command::Refresh(Refresh { path, jar }),
      Self::Jars => Command::List,
      Self::Classes { term, prefix, name, jar } => Command::ListClasses(ListClasses { prefix, name, jar }.with_term(term)),
      Self::Methods { class, jar, entry, filter } => Command::ListMethods(ListMethods { jar, class_name: class, entry, filter }),
      Self::Routes(request) => Command::ListRoutes(request),
      Self::MatchUrl(request) => Command::MatchUrl(request),
      Self::ClassInfo { class, jar } => Command::ClassInfo(InspectClass { class, jar }),
      Self::Source { class, legacy_entry, jar } => {
        let (jar, entry) = match legacy_entry {
          Some(entry) => {
            let id = class.parse().map_err(|error| DecompError::illegal_argument(format!("invalid JAR ID {class:?}: {error}")))?;
            (Some(id), entry)
          }
          None => (jar, class),
        };
        Command::GetClass(GetClass { jar, entry })
      }
      Self::MethodSource { method, jar, entry } => Command::MethodSource(InspectMethod { method: MethodSearch::parse(&method)?, jar, entry }),
      Self::MethodBytecode { method, jar, entry } => Command::MethodBytecode(InspectMethod { method: MethodSearch::parse(&method)?, jar, entry }),
      Self::Strings { value, scope } => search(Query::Strings { value }, scope),
      Self::StringRefs { value, scope } => search(Query::StringReferences { value }, scope),
      Self::MethodRefs { method, scope } => search(Query::MethodReferences(MethodSearch::parse(&method)?), scope),
      Self::FieldRefs { owner, name, descriptor, scope } => search(Query::FieldReferences { owner: normalize_owner(owner), name, descriptor }, scope),
      Self::TypeRefs { owner, scope } => search(Query::TypeReferences { owner: normalize_owner(owner) }, scope),
      Self::TypeUses { owner, kind, scope } => Command::TypeUses(FindTypeUses { owner, kind, scope }),
      Self::CallsFrom { method, scope } => Command::CallsFrom(CallsFrom { from: MethodSearch::parse(&method)?, scope }),
      Self::Subtypes { owner, direct, include_interfaces, scope } => search(Query::Subtypes { owner: normalize_owner(owner), direct, include_interfaces }, scope),
      Self::DispatchRefs { method, scope } => search(Query::DispatchReferences(MethodSearch::parse(&method)?), scope),
      Self::Chain { from_or_target, to, polymorphic, max_depth, max_paths, max_expansions } => {
        let first = MethodSearch::parse(&from_or_target)?;
        let (from, to) = match to {
          Some(to) => (Some(first), MethodSearch::parse(&to)?),
          None => (None, first),
        };
        Command::FindCallChains(FindCallChains {
          from,
          to,
          polymorphic,
          max_depth,
          max_paths,
          max_expansions,
        })
      }
      Self::Exit => return Ok(None),
    }))
  }
}

fn execute(session: &mut Session, line: &str, output: &mut dyn Write, theme: Theme) -> Result<bool> {
  #[cfg(windows)]
  let words = winsplit::split(line);
  #[cfg(not(windows))]
  let words = shell_words::split(line)?;
  let parsed = match Line::try_parse_from(words) {
    Ok(parsed) => parsed,
    Err(error) if error.kind() == ErrorKind::DisplayHelp => {
      write!(output, "{}", error.render())?;
      return Ok(true);
    }
    Err(error) => return Err(error.into()),
  };
  let Some(command) = parsed.action.into_command()? else { return Ok(false) };
  output::write_reply(output, session.command(command)?, theme)?;
  Ok(true)
}

fn handle_line(session: &mut Session, line: &str, theme: Theme) -> Result<bool> {
  if line.trim().is_empty() {
    return Ok(true);
  }
  let start = Instant::now();
  let mut plain;
  let mut styled;
  let output: &mut dyn Write = if theme.enabled {
    styled = AutoStream::always(io::stdout().lock());
    &mut styled
  } else {
    plain = io::stdout().lock();
    &mut plain
  };
  let keep_running = match execute(session, line, output, theme) {
    Ok(keep_running) => keep_running,
    Err(error) => {
      let mut stderr = io::stderr().lock();
      if theme.enabled && stderr.is_terminal() {
        writeln!(AutoStream::always(stderr), "{}", theme.paint(ERROR, error))?;
      } else {
        writeln!(stderr, "{error}")?;
      }
      true
    }
  };
  let milliseconds = start.elapsed().as_secs_f64() * 1_000.0;
  writeln!(output, "{}", theme.paint(DETAIL, format_args!("Elapsed: {milliseconds:.3} ms")))?;
  output.flush()?;
  Ok(keep_running)
}

pub fn run(args: &[String]) -> Result<()> {
  let startup = match Startup::try_parse_from(args) {
    Ok(startup) => startup,
    Err(error) if error.kind() == ErrorKind::DisplayHelp => {
      error.print()?;
      writeln!(io::stdout().lock())?;
      Line::command().print_help()?;
      return Ok(());
    }
    Err(error) => return Err(error.into()),
  };

  let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
  let theme = Theme::detect(terminal, startup.no_color);
  if !terminal {
    let workspace = startup.workspace.as_deref()
      .ok_or_else(|| DecompError::illegal_argument("specify --workspace NAME when running the search shell non-interactively"))?;
    let mut session = Session::open_workspace(&[], Some(workspace))?;
    for line in io::stdin().lock().lines() {
      if !handle_line(&mut session, &line?, theme)? {
        break;
      }
    }
    return Ok(());
  }

  let color_mode = if theme.enabled { ColorMode::Enabled } else { ColorMode::Disabled };
  let config = Config::builder().completion_type(CompletionType::List).color_mode(color_mode).build();
  let history = MemHistory::with_config(&config);
  let mut editor = Editor::with_history(config, history)?;
  let session = if let Some(workspace) = startup.workspace.as_deref() {
    Session::open_workspace(&[], Some(workspace))?
  } else {
    let Some(session) = prompt_workspace(&mut editor, theme)? else {
      return Ok(());
    };
    session
  };
  editor.set_helper(Some(completion::Shell::new(session, theme)));
  writeln!(
    AutoStream::new(io::stdout().lock(), theme.choice()),
    "{} {}",
    theme.paint(TITLE, "RustFlower search shell."),
    theme.paint(DETAIL, "Type help for commands. Tab completes, Up/Down and Ctrl+R browse this session's history.")
  )?;
  loop {
    let workspace = editor.helper().and_then(|shell| shell.session.workspace_name())
      .ok_or_else(|| DecompError::illegal_state("missing shell workspace"))?;
    let prompt = format!("RustFlower [{workspace}]> ");
    match editor.readline(&prompt) {
      Ok(line) => {
        if line.trim().is_empty() {
          continue;
        }
        editor.add_history_entry(line.as_str())?;
        let shell = editor.helper_mut().ok_or_else(|| DecompError::illegal_state("missing shell session"))?;
        if !handle_line(&mut shell.session, &line, theme)? {
          return Ok(());
        }
      }
      Err(ReadlineError::Interrupted) => continue,
      Err(ReadlineError::Eof) => return Ok(()),
      Err(error) => return Err(error.into()),
    }
  }
}

fn prompt_workspace(editor: &mut Editor<completion::Shell, MemHistory>, theme: Theme) -> Result<Option<Session>> {
  let (_, recent) = Workspace::recent(DEFAULT_WORKSPACE_LIMIT)?;
  if recent.is_empty() {
    writeln!(AutoStream::new(io::stdout().lock(), theme.choice()), "{}", theme.paint(DETAIL, "Type a name to create a workspace, then press Enter."))?;
  } else {
    let mut stdout = AutoStream::new(io::stdout().lock(), theme.choice());
    writeln!(stdout, "{}", theme.paint(TITLE, "Recently opened workspaces:"))?;
    for workspace in &recent {
      writeln!(stdout, "  {}", theme.paint(ACCENT, &workspace.name))?;
    }
    writeln!(stdout, "{}", theme.paint(DETAIL, "Press ↑ to start browsing. Use ↑/↓ to select, or type a name. Press Enter to open."))?;
  }
  // Readline starts after the newest history entry, so seed the oldest one first.
  for workspace in recent.into_iter().rev() {
    editor.add_history_entry(workspace.name)?;
  }

  let prompt = ("Workspace name: ", theme.paint(ACCENT, "Workspace name: ").to_string());
  loop {
    match editor.readline(&prompt) {
      Ok(name) => match Session::open_workspace(&[], Some(&name)) {
        Ok(session) => {
          editor.clear_history()?;
          return Ok(Some(session));
        }
        Err(error) => writeln!(AutoStream::new(io::stdout().lock(), theme.choice()), "{}", theme.paint(ERROR, error))?,
      },
      Err(ReadlineError::Interrupted | ReadlineError::Eof) => return Ok(None),
      Err(error) => return Err(error.into()),
    }
  }
}
