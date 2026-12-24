mod call_chain;
mod class_source;
#[cfg(feature = "search-cli")]
mod cli;
#[cfg(feature = "search-mcp")]
mod decompile_jars;
mod flat;
mod flat_file;
mod hierarchy;
mod input;
mod inspection;
mod jar_directory;
#[cfg(feature = "search-mcp")]
mod mcp;
mod method_query;
mod model;
mod modifiers;
mod refresh;
mod routes;
mod session;
mod scope;
mod string_pool;
mod type_metadata;
mod workspace;

#[cfg(feature = "search-cli")]
pub use cli::run as run_cli;
pub use flat::{query_with_hierarchy, FlatCollection};
pub use hierarchy::Hierarchy;
#[cfg(feature = "search-mcp")]
pub use mcp::{run_http as run_http_mcp, run_http_at as run_http_mcp_at, run_stdio as run_stdio_mcp, DEFAULT_HTTP_MCP_ADDRESS};
#[cfg(feature = "search-mcp")]
pub use mcp::{run_http_with_workspace as run_http_mcp_with_workspace, run_stdio_with_workspace as run_stdio_mcp_with_workspace};
pub use model::{Hit, Query, Result};
pub use session::run as run_session;
pub use string_pool::PoolStats;
