//! MCP server client.
//!
//! - `lifecycle`: creation, trust, connection, OAuth sign-in, shutdown.
//! - `calls`: tool invocation and result parsing.

pub mod calls;
pub mod lifecycle;

pub use lifecycle::McpServer;
