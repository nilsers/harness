//! Configuration: CLI parsing, defaults, and prompt building.
//!
//! - `cli`: argument definitions and resolution helpers.
//! - `prompt`: default system prompt construction.

pub mod cli;
pub mod prompt;
pub mod runtime;

pub use cli::{
    is_local_base_url, CodeArgs, CodeCommands, JobsArgs, McpArgs, McpCommands, ReasoningEffort,
    RunArgs, SessionsArgs, SessionsCommands, SubCommand, UpgradeArgs, DEFAULT_MAX_TURNS,
    DEFAULT_MLX_BASE_URL, DEFAULT_OPENAI_BASE_URL, DEFAULT_OPENAI_MODEL, GOAL_MAX_TURNS,
};

pub use runtime::Config;
