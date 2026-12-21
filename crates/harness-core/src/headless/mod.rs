//! Headless mode: `--goal` loop and CLI subcommands.

pub mod cli;
mod events;
mod goal;
mod jobs;

pub use cli::{run_code_subcommand, run_mcp_subcommand};
pub use goal::{run_headless_goal, HeadlessGoalConfig};
pub use jobs::{build_jobs_command, try_build_jobs_command};
