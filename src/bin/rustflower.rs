//! Command line entry point of the RustFlower decompiler.

use std::ffi::OsString;
use std::process::ExitCode;

use rustflower::DecompError;

fn run_mcp(args: impl Iterator<Item = OsString>) -> Result<(), Box<dyn std::error::Error>> {
  #[cfg(feature = "search-mcp")]
  {
    let mut args = args.peekable();
    let http = args.next_if(|arg| arg == "http").is_some();
    let mut address = rustflower::search::DEFAULT_HTTP_MCP_ADDRESS;
    let mut workspace = None;
    let mut jars = Vec::new();
    while let Some(arg) = args.next() {
      let mut option_parts = arg.to_str().into_iter().flat_map(|arg| arg.splitn(2, '='));
      if arg == "--workspace" {
        let value = args.next().filter(|value| !value.is_empty())
          .ok_or_else(|| DecompError::illegal_argument("--workspace requires a name"))?
          .into_string().map_err(|_| DecompError::illegal_argument("workspace name must be valid Unicode"))?;
        if workspace.replace(value).is_some() {
          return Err(DecompError::illegal_argument("--workspace may only be set once").into());
        }
      } else if arg == "--help" || arg == "-h" {
        println!(
          "Usage: rustflower --mcp [--workspace NAME] [JAR]...\n       rustflower --mcp http [--host IP] [--port PORT] [--workspace NAME]\n\n\
           Without --workspace NAME, call create_workspace before searching a new workspace. Use switch_workspace to reopen a saved workspace.\n\n\
           --host IP    Listen on this IPv4 or IPv6 address (default: {})\n\
           --port PORT  Listen on this port (default: {}, use 0 for an available port)",
          rustflower::search::DEFAULT_HTTP_MCP_ADDRESS.ip(),
          rustflower::search::DEFAULT_HTTP_MCP_ADDRESS.port(),
        );
        return Ok(());
      } else if let Some(option @ ("--host" | "--port")) = option_parts.next() {
        if !http {
          return Err(DecompError::illegal_argument(format!("{option} is only available with --mcp http")).into());
        }
        let value = option_parts.next().map(OsString::from).or_else(|| args.next())
          .filter(|value| !value.is_empty())
          .ok_or_else(|| DecompError::illegal_argument(format!("{option} requires a value")))?;
        let text = value.to_str().ok_or_else(|| DecompError::illegal_argument(format!("{option} must be valid Unicode")))?;
        if option == "--host" {
          address.set_ip(text.parse().map_err(|_| DecompError::illegal_argument(format!("invalid --host {text:?}: expected an IPv4 or IPv6 address")))?);
        } else {
          address.set_port(text.parse().map_err(|_| DecompError::illegal_argument(format!("invalid --port {text:?}: expected a number from 0 to 65535")))?);
        }
      } else if http {
        return Err(DecompError::illegal_argument("--mcp http takes no JAR arguments; use add_jar after connecting").into());
      } else {
        jars.push(std::path::PathBuf::from(arg));
      }
    }
    if http {
      rustflower::search::run_http_mcp_at(address, workspace.as_deref())
    } else {
      rustflower::search::run_stdio_mcp_with_workspace(&jars, workspace.as_deref())
    }
  }
  #[cfg(not(feature = "search-mcp"))]
  {
    let _ = args;
    Err(DecompError::unsupported("build with the search-mcp feature for --mcp").into())
  }
}

fn main() -> ExitCode {
  let mut args = std::env::args_os().skip(1);
  let command = args.next();
  if command.as_deref().is_some_and(|arg| arg == "--mcp") {
    return match run_mcp(args) {
      Ok(()) => ExitCode::SUCCESS,
      Err(error) => {
        eprintln!("{error}");
        ExitCode::FAILURE
      }
    };
  }
  let args = match command.into_iter().chain(args).map(OsString::into_string).collect::<Result<Vec<_>, _>>() {
    Ok(args) => args,
    Err(arg) => {
      eprintln!("{}", DecompError::illegal_argument(format!("argument is not valid Unicode: {arg:?}")));
      return ExitCode::FAILURE;
    }
  };
  // Deeply nested code needs a large stack; run the decompiler on a dedicated thread.
  let worker = std::thread::Builder::new()
    .name("rustflower-main".to_string())
    .stack_size(rustflower::fernflower::decompiler::console_decompiler::DECOMPILER_STACK_SIZE)
    .spawn(move || {
      if let Some((command, cli_args)) = args.split_first() {
        if command == "cli" {
          #[cfg(feature = "search-cli")]
          return match rustflower::search::run_cli(cli_args) {
            Ok(()) => 0,
            Err(error) => {
              eprintln!("error: {error}");
              1
            }
          };
          #[cfg(not(feature = "search-cli"))]
          {
            let _ = cli_args;
            eprintln!("error: build with the search-cli feature to use rustflower cli");
            return 1;
          }
        }
      }
      rustflower::fernflower::decompiler::console_decompiler::main(args)
    });
  let code = match worker {
    Ok(handle) => handle.join().unwrap_or(1),
    Err(e) => {
      eprintln!("error: failed to start the decompiler thread: {}", e);
      1
    }
  };
  // returned, not `std::process::exit`: the C runtime's exit handlers run (the profile of a
  // profile-guided build is written by one)
  ExitCode::from(u8::try_from(code).unwrap_or(1))
}
