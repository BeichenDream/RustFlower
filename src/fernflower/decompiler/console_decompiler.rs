//! Port of `ConsoleDecompiler` and `ConsoleHelp`: the command line front end.

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::Result;
use crate::fernflower::decompiler::savers::{ConsoleFileSaver, DirectoryResultSaver, LegacyConsoleSaver, SingleFileSaver};
use crate::fernflower::decompiler::{option_parser, packaged_app};
use crate::fernflower::extern_::logger::{Logger, PrintStreamLogger, Severity};
use crate::fernflower::extern_::preferences as prefs;
use crate::fernflower::extern_::result_saver::ResultSaver;
use crate::fernflower::fernflower::Fernflower;

/// `ConsoleDecompiler.SaveType`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveType {
  LegacyConsoleDecompiler,
  Folder,
  File,
  Console,
}

/// Stack for the thread running a complete archive decompilation.
pub const DECOMPILER_STACK_SIZE: usize = 512 * 1024 * 1024;

/// `ConsoleHelp.DEFAULT_HELP` (after the title line)
const DEFAULT_HELP: &[&str] = &[
  "",
  "--- Command-line options ---",
  "-h, --help: Print this help screen",
  "-V, --version: Print the RustFlower version",
  "-s, --silent: Only print to the console if an error is raised",
  "--list-plugins: Displays loaded plugin information",
  #[cfg(feature = "search-cli")]
  "rustflower cli [--workspace NAME]: Open the interactive archive search shell",
  #[cfg(feature = "search-mcp")]
  "rustflower --mcp [--workspace NAME] [input.jar ...]: Start the MCP server over stdio",
  #[cfg(feature = "search-mcp")]
  "rustflower --mcp http [--host IP] [--port PORT] [--workspace NAME]: Start MCP over HTTP (default: http://127.0.0.1:8765/mcp)",
  "",
  "--- Decompiler usage ---",
  "Usage: rustflower --<option>=<value>... <source>... <destination>",
  "At least one source file or directory must be specified.",
  "",
  "--- Saving options ---",
  "A maximum of one of the options can be specified:",
  "--file          - Write the decompiled source to a file",
  "--folder        - Write the decompiled source to a folder",
  "--legacy-saving - Use the legacy console-specific method of saving",
  "If unspecified, the decompiled source will be automatically detected based on destination name.",
  "",
  "--- General options ---",
  "These options can be specified multiple times. Multiple values can be passed in with commas.",
  "-e=<path>, --add-external=<path> - Add the specified path to the list of external libraries",
  "-only=<pattern>, --only=<pattern>    - Only decompile classes starting with the given pattern",
  "",
  "--- Additional options ---",
  "These options take the last specified value.",
  "They are mostly specified with a name followed by an equals sign, followed by the value.",
  "Boolean options can also be specified without a value, in which case they are treated as `true`.",
  "They can also be specified with a `no-` prefix, in which case they are treated as `false`.",
  "For example, `--decompile-generics` is equivalent to `--decompile-generics=true`.",
  "",
  "====== Options from the core decompiler ======",
];

/// `DecompilerOption`: a documented option and its default value.
struct DecompilerOption {
  id: &'static str,
  name: &'static str,
  description: &'static str,
  type_: prefs::OptionType,
  default_value: Option<String>,
}

/// `DecompilerOption.addOptions`: the options with a name, description and type, sorted by id.
fn decompiler_options(options: Vec<prefs::OptionInfo>, defaults: &HashMap<String, String>) -> Vec<DecompilerOption> {
  let mut res: Vec<DecompilerOption> = options
    .into_iter()
    .filter_map(|o| {
      o.type_.map(|type_| DecompilerOption {
        id: o.key,
        name: o.name,
        description: o.description,
        type_,
        default_value: defaults.get(o.key).cloned(),
      })
    })
    .collect();
  res.sort_by(|a, b| crate::util::java_chars::java_compare(a.id, b.id));
  res
}

/// `DecompilerOption.Type.toString()`
fn type_name(t: prefs::OptionType) -> &'static str {
  match t {
    prefs::OptionType::Boolean => "bool",
    prefs::OptionType::String => "string",
    prefs::OptionType::Integer => "int",
  }
}

/// `" ".repeat(Math.max(width - text.length(), min))`
fn padding(text: &str, width: usize, min: usize) -> String {
  " ".repeat(width.saturating_sub(crate::util::java_chars::utf16_len(text)).max(min))
}

/// `ConsoleHelp.writeOptions(options)`
fn write_options(options: &[DecompilerOption]) {
  for option in options {
    let type_ = type_name(option.type_);
    let mut sb = format!("--{}{}[{}]{}{}{}: ", option.id, padding(option.id, 40, 0), type_, padding(type_, 8, 0), option.name, padding(option.name, 50, 0));

    if let Some(value) = &option.default_value {
      let mut sb2 = String::from("(default: ");
      match option.type_ {
        prefs::OptionType::Boolean => sb2.push_str(if value == "1" { "true" } else { "false" }),
        prefs::OptionType::String => {
          sb2.push('"');
          sb2.push_str(value);
          sb2.push('"');
        }
        prefs::OptionType::Integer => sb2.push_str(value),
      }
      sb2.push(')');
      let pad = padding(&sb2, 18, 1);
      sb2.push_str(&pad);
      sb.push_str(&sb2);
    }

    sb.push_str(option.description);

    println!("{}", sb);
  }
}

/// `ConsoleHelp.printHelp()`
fn print_help() {
  println!("=== RustFlower Decompiler {} ===", crate::VERSION);
  for line in DEFAULT_HELP {
    println!("{}", line);
  }

  write_options(&decompiler_options(prefs::all_options(), &prefs::defaults()));

  for plugin in crate::plugins::builtin_plugins() {
    let opts = match plugin.get_plugin_options() {
      Some(o) => o,
      None => continue,
    };
    let defaults: HashMap<String, String> = opts.defaults.into_iter().collect();
    let options = decompiler_options(opts.options, &defaults);
    if options.is_empty() {
      continue;
    }

    println!();
    println!("====== Options from {} ======", plugin.id());
    write_options(&options);
  }
}

/// `ConsoleHelp.printPlugins()`
fn print_plugins() {
  println!("=== RustFlower Decompiler {} ===", crate::VERSION);
  println!();

  let plugins = crate::plugins::builtin_plugins();
  println!("Loaded {} plugins:", plugins.len());
  for plugin in plugins {
    // the built-in plugins are the plugin jars of the distribution
    println!("{} (loaded from JarPluginSource)", plugin.id());
    println!(" - {}", plugin.description());
    println!();
  }
}

/// `ConsoleDecompiler.main(args)`; returns the process exit code.
pub fn main(args: Vec<String>) -> i32 {
  let mut params: Vec<String> = Vec::new();
  let mut x = 0;
  while x < args.len() {
    let arg = match args.get(x) {
      Some(a) => a.clone(),
      None => break,
    };
    if arg.starts_with("-cfg") {
      let path = if let Some(p) = arg.strip_prefix("-cfg=") {
        p.to_string()
      } else if x + 1 < args.len() {
        x += 1;
        args.get(x).cloned().unwrap_or_default()
      } else {
        println!("Must specify a file when using -cfg argument.");
        return 0;
      };
      let file = Path::new(&path);
      if !file.exists() {
        println!("error: missing config '{}'", path);
        return 0;
      }
      match std::fs::read_to_string(file) {
        Ok(content) => params.extend(content.lines().map(|l| l.to_string())),
        Err(_) => {
          println!("error: Failed to read config file '{}'", path);
          return 1;
        }
      }
    } else {
      params.push(arg);
    }
    x += 1;
  }
  let args = params;

  if matches!(args.as_slice(), [arg] if matches!(arg.as_str(), "-V" | "--version")) {
    println!("RustFlower {}", crate::VERSION);
    return 0;
  }

  if args.iter().any(|a| a == "-h" || a == "--help" || a == "-help") {
    print_help();
    return 0;
  }

  if args.iter().any(|a| a == "--list-plugins") {
    print_plugins();
    return 0;
  }

  if args.is_empty() {
    println!(
      "=== RustFlower Decompiler {} ===\n\nUsage: rustflower --<option>=<value>... <source>... <destination>\nExample: rustflower --decompile-generics ./MyJar.jar ./out_files\n\nUse -h or --help for more information.",
      crate::VERSION
    );
    return 0;
  }

  let mut map_options: HashMap<String, String> = HashMap::new();
  map_options.insert(prefs::INCLUDE_JAVA_RUNTIME.to_string(), crate::util::jrt_finder::CURRENT.to_string());
  let mut sources: Vec<PathBuf> = Vec::new();
  let mut libraries: Vec<PathBuf> = Vec::new();
  let mut whitelist: HashSet<String> = HashSet::new();

  let mut user_save_type: Option<SaveType> = None;
  let mut is_option = true;
  let mut last_path: Option<String> = None;
  for arg in &args {
    let st = match arg.as_str() {
      "--file" => Some(SaveType::File),
      "--folder" => Some(SaveType::Folder),
      "--legacy-saving" => Some(SaveType::LegacyConsoleDecompiler),
      _ => None,
    };
    if let Some(st) = st {
      if user_save_type.is_some() {
        eprintln!("error: Multiple save types specified");
        return 1;
      }
      user_save_type = Some(st);
      continue;
    }

    let mut parsed = false;
    if is_option && arg.chars().count() > 5 && arg.starts_with('-') {
      parsed = option_parser::parse(arg, &mut map_options);
    }

    if !parsed {
      is_option = false;

      if arg == "-s" || arg == "--silent" {
        map_options.insert(prefs::LOG_LEVEL.to_string(), "error".to_string());
      } else if arg.starts_with("-e=") || arg.starts_with("--add-external=") {
        let list = arg.get(arg.find('=').map(|i| i + 1).unwrap_or(0)..).unwrap_or("");
        for path in list.split(',') {
          add_path(&mut libraries, path);
        }
      } else if arg.starts_with("-only=") || arg.starts_with("--only=") {
        let list = arg.get(arg.find('=').map(|i| i + 1).unwrap_or(0)..).unwrap_or("");
        whitelist.extend(list.split(',').map(|s| s.to_string()));
      } else {
        if let Some(lp) = &last_path {
          add_path(&mut sources, lp);
        }
        last_path = Some(arg.clone());
      }
    }
  }

  if sources.is_empty() {
    if let Some(lp) = last_path.take() {
      // Only one path given; must be the source
      add_path(&mut sources, &lp);
    }
  }
  // Otherwise, the last path given is the destination

  if sources.is_empty() {
    println!("error: no sources given");
    return 0;
  }

  let mut save_type = SaveType::Console;

  let mut destination = PathBuf::from("."); // Dummy value, when '.' we will be printing to console
  if let Some(lp) = &last_path {
    save_type = SaveType::Folder;
    destination = PathBuf::from(lp);

    match user_save_type {
      None => {
        let name = destination.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if name.contains(".zip") || name.contains(".jar") {
          save_type = SaveType::File;

          if let Some(parent) = destination.parent() {
            let _ = std::fs::create_dir_all(parent);
          }
        } else {
          let _ = std::fs::create_dir_all(&destination);
        }
      }
      Some(u) => save_type = u,
    }
  }

  let logger: Arc<dyn Logger> = Arc::new(PrintStreamLogger::stdout());

  if let Some(code) = decompile_packaged_app(&sources, &libraries, &whitelist, &map_options, &destination, save_type, &logger) {
    return code;
  }

  let mut decompiler = match ConsoleDecompiler::new(&destination, &map_options, logger, save_type) {
    Ok(d) => d,
    Err(e) => {
      eprintln!("error: {}", e.summary());
      return 1;
    }
  };

  for library in &libraries {
    if let Err(e) = decompiler.add_library(library) {
      eprintln!("error: {}", e.summary());
    }
  }
  for source in &sources {
    if let Err(e) = decompiler.add_source(source) {
      eprintln!("error: {}", e.summary());
    }
  }
  for prefix in &whitelist {
    decompiler.add_whitelist(prefix);
  }

  // the program ends after the decompilation
  match decompiler.decompile_context_at_exit() {
    Ok(()) => 0,
    Err(e) if e.is_cancelled() => {
      println!("Decompilation canceled");
      0
    }
    Err(e) => {
      eprintln!("error: {}", e.summary());
      1
    }
  }
}

/// Decompiles the source as a packaged application if it is one (see [`packaged_app`]): the exit
/// code, `None` if it is none (or the output or the options do not let it be decompiled as one: a
/// single source, saved into a directory or an archive).
fn decompile_packaged_app(
  sources: &[PathBuf],
  libraries: &[PathBuf],
  whitelist: &HashSet<String>,
  options: &HashMap<String, String>,
  destination: &Path,
  save_type: SaveType,
  logger: &Arc<dyn Logger>,
) -> Option<i32> {
  let [source] = sources else {
    return None;
  };
  if !matches!(save_type, SaveType::Folder | SaveType::File) {
    return None;
  }
  let whitelist: Vec<String> = whitelist.iter().cloned().collect();
  let settings = packaged_app::Settings { options, logger: logger.clone(), libraries, whitelist: &whitelist };
  if !settings.enabled(prefs::PACKAGED_APPS) {
    return None;
  }
  // (the messages before the decompilation have the level of the options already)
  if let Some(level) = options.get(prefs::LOG_LEVEL).and_then(|l| Severity::parse(l)) {
    logger.set_severity(level);
  }
  let app = match packaged_app::open(source, logger.as_ref()) {
    Ok(Some(app)) => app,
    Ok(None) => return None,
    Err(e) => {
      eprintln!("error: {}", e.summary());
      return Some(1);
    }
  };
  let saver: Arc<dyn ResultSaver> = if save_type == SaveType::File {
    match SingleFileSaver::new(destination) {
      Ok(s) => Arc::new(s),
      Err(e) => {
        eprintln!("error: {}", e.summary());
        return Some(1);
      }
    }
  } else {
    Arc::new(DirectoryResultSaver::new(destination))
  };
  match app.decompile(saver, &settings) {
    Ok(()) => Some(0),
    Err(e) if e.is_cancelled() => {
      println!("Decompilation canceled");
      Some(0)
    }
    Err(e) => {
      eprintln!("error: {}", e.summary());
      Some(1)
    }
  }
}

fn add_path(list: &mut Vec<PathBuf>, path: &str) {
  let file = PathBuf::from(path);
  if file.exists() {
    list.push(file);
  } else {
    println!("warn: missing '{}', ignored", path);
  }
}

/// `ConsoleDecompiler`: the decompiler engine with a file based result saver.
pub struct ConsoleDecompiler {
  engine: Fernflower,
}

impl ConsoleDecompiler {
  pub fn new<S: std::hash::BuildHasher>(destination: &Path, options: &std::collections::HashMap<String, String, S>, logger: Arc<dyn Logger>, save_type: SaveType) -> Result<Self> {
    let saver: Arc<dyn ResultSaver> = match save_type {
      SaveType::LegacyConsoleDecompiler => Arc::new(LegacyConsoleSaver::new(destination)),
      SaveType::Folder => Arc::new(DirectoryResultSaver::new(destination)),
      SaveType::File => Arc::new(SingleFileSaver::new(destination)?),
      SaveType::Console => Arc::new(ConsoleFileSaver),
    };
    Ok(ConsoleDecompiler { engine: Fernflower::new(saver, options, logger)? })
  }

  /// Legacy constructor: directories get the console saving, files a single archive.
  pub fn new_legacy<S: std::hash::BuildHasher>(destination: &Path, options: &std::collections::HashMap<String, String, S>, logger: Arc<dyn Logger>) -> Result<Self> {
    let st = if destination.is_dir() { SaveType::LegacyConsoleDecompiler } else { SaveType::File };
    Self::new(destination, options, logger, st)
  }

  pub fn add_source(&self, source: &Path) -> Result<()> {
    self.engine.add_source_file(source)
  }

  pub fn add_library(&self, library: &Path) -> Result<()> {
    self.engine.add_library_file(library)
  }

  pub fn add_whitelist(&mut self, prefix: &str) {
    self.engine.add_whitelist(prefix);
  }

  pub fn engine(&mut self) -> &mut Fernflower {
    &mut self.engine
  }

  /// `decompileContext()`
  pub fn decompile_context(&mut self) -> Result<()> {
    let res = self.engine.decompile_context();
    self.engine.clear_context();
    res
  }

  /// `decompileContext()` as the last thing the program does (the decompiler state is left to
  /// the end of the process instead of being freed piece by piece).
  pub fn decompile_context_at_exit(&mut self) -> Result<()> {
    let res = self.engine.decompile_context();
    self.engine.clear_context_at_exit();
    res
  }
}
