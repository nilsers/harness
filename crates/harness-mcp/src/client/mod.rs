//! MCP server client.
//!
//! - `lifecycle`: creation, trust, connection, OAuth sign-in, shutdown.
//! - `calls`: tool invocation and result parsing.

pub mod calls;
pub mod lifecycle;
pub(crate) mod metadata;
mod protocol;
pub mod rmcp_client;

pub use lifecycle::McpServer;
