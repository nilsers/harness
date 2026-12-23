//! Headless mode: `--goal` loop and CLI subcommands.

mod events;
mod goal;

pub use goal::{run_headless_goal, HeadlessGoalConfig};
