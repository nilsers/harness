#![allow(clippy::unwrap_used, clippy::expect_used)]

use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::str::FromStr;

pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-4o";
pub const DEFAULT_MLX_BASE_URL: &str = "http://localhost:8000/v1";

/// Default cap on tool rounds per turn for interactive turns.
pub const DEFAULT_MAX_TURNS: usize = 1000;

/// Default cap on tool rounds per turn while a goal is active.
pub const GOAL_MAX_TURNS: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
}

impl ReasoningEffort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

impl fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReasoningEffort {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "minimal" => Ok(Self::Minimal),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            other => Err(format!(
                "Invalid reasoning effort '{other}'. Expected one of: none, minimal, low, medium, high."
            )),
        }
    }
}

#[derive(Debug, Clone, Subcommand)]
pub enum SubCommand {
    Run(RunArgs),
    /// Inspect and control background jobs started with bash `background: true`
    Jobs(JobsArgs),
    /// Check for and install the latest harness release from GitHub
    #[command(visible_alias = "update")]
    Upgrade(UpgradeArgs),
    /// Manage MCP servers and OAuth credentials (`list`, `login`, `logout`)
    Mcp(McpArgs),
}

#[derive(Debug, Clone, Args)]
pub struct JobsArgs {
    /// Action: `list`, `log <id>`, `wait <id>`, or `kill <id>`
    pub action: String,

    /// Optional job id (for example `harness jobs log 3`)
    pub id: Option<u64>,

    /// Show at most this many trailing bytes for `log`
    #[arg(long, default_value_t = 4096)]
    pub tail: usize,

    /// Maximum seconds to block for `wait` (default 3600)
    #[arg(long)]
    pub timeout: Option<u64>,
}

#[derive(Debug, Clone, Args)]
pub struct UpgradeArgs {
    /// Only check whether a newer version is available without installing
    #[arg(long, default_value_t = false)]
    pub check: bool,

    /// Install a specific version (e.g. 0.2.0) instead of latest
    #[arg(long)]
    pub version: Option<String>,

    /// Reinstall even if already on the target version
    #[arg(long, default_value_t = false)]
    pub force: bool,
}

#[derive(Debug, Clone, Args)]
pub struct RunArgs {
    #[arg(long, default_value_t = false)]
    pub list: bool,

    #[arg(long, default_value_t = false)]
    pub raw: bool,

    pub name: Option<String>,

    #[arg(last = true)]
    pub extra_args: Vec<String>,
}

#[derive(Debug, Clone, Args)]
pub struct McpArgs {
    #[command(subcommand)]
    pub command: Option<McpCommands>,
}

#[derive(Debug, Clone, Subcommand)]
pub enum McpCommands {
    /// List configured MCP servers and their status
    List,
    /// Sign in to an HTTP OAuth MCP server
    Login {
        /// Server name defined in mcp.json
        name: String,
        /// Print authorization URL without launching a browser automatically
        #[arg(long, default_value_t = false)]
        no_browser: bool,
        /// Maximum seconds to wait for the OAuth callback
        #[arg(long, default_value_t = 120)]
        timeout: u64,
    },
    /// Remove stored OAuth credentials for an MCP server
    Logout {
        /// Server name defined in mcp.json
        name: String,
    },
    /// Trust a project-scope or override MCP server so its process may launch
    Trust {
        /// Server name defined in mcp.json
        name: String,
    },
    /// Remove the stored trust record for an MCP server
    Untrust {
        /// Server name defined in mcp.json
        name: String,
    },
}

#[derive(Debug, Clone, Parser)]
#[command(name = "harness", version, about)]
pub struct Config {
    #[command(subcommand)]
    pub command: Option<SubCommand>,
    #[arg(long, default_value_t = false)]
    pub mlx: bool,

    #[arg(long, env = "OPENAI_API_KEY")]
    pub api_key: Option<String>,

    #[arg(long, env = "OPENAI_BASE_URL")]
    pub base_url: Option<String>,

    #[arg(long, env = "OPENAI_MODEL")]
    pub model: Option<String>,

    #[arg(long, env = "OPENAI_REASONING_EFFORT", value_enum)]
    pub reasoning_effort: Option<ReasoningEffort>,

    #[arg(long)]
    pub workdir: Option<PathBuf>,

    #[arg(long, default_value_t = 30)]
    pub timeout: u64,

    /// Maximum tool rounds per turn; 0 means unlimited.
    /// Defaults to 1000.
    #[arg(long)]
    pub max_turns: Option<usize>,

    /// Maximum goal iterations; 0 means unlimited
    #[arg(long, default_value_t = 30)]
    pub max_goal_iterations: usize,

    /// Per-stream tool output limit in bytes (defaults to scaling with the model's context window, up to 32768)
    #[arg(long)]
    pub max_output_bytes: Option<usize>,

    #[arg(long, default_value_t = false)]
    pub confirm: bool,

    /// Run without approval prompts or risk guardrails (overrides --confirm)
    #[arg(long, default_value_t = false, env = "HARNESS_YOLO")]
    pub yolo: bool,

    #[arg(long, default_value_t = false)]
    pub no_stream: bool,

    #[arg(long)]
    pub system_prompt: Option<String>,

    #[arg(long, default_value_t = true)]
    pub agents_md: bool,

    #[arg(long, hide = true)]
    pub global_agents_md: Option<std::path::PathBuf>,

    #[arg(long)]
    pub goal: Option<String>,

    #[arg(long)]
    pub verify: Option<String>,

    /// Override the active model's context window size in tokens
    #[arg(long, env = "HARNESS_CONTEXT_WINDOW")]
    pub context_window: Option<u64>,

    /// Token threshold for proactive compaction (defaults to 80% of the model's context window; 0 disables token trigger)
    #[arg(long)]
    pub compact_tokens: Option<u64>,

    #[arg(long, default_value_t = 24)]
    pub compact_message_count: usize,

    /// Per-model compaction token thresholds in `model=tokens` form (repeatable; 0 disables token trigger)
    #[arg(long = "compact-tokens-model", value_name = "MODEL=TOKENS")]
    pub compact_tokens_models: Vec<String>,

    /// Append progress-update guidance to the system prompt and send bounded silence reminders (default: enabled)
    #[arg(long, default_value_t = true, env = "HARNESS_PROGRESS_UPDATES", action = clap::ArgAction::Set)]
    pub progress_updates: bool,

    #[arg(long)]
    pub max_tokens: Option<u64>,

    #[arg(short = 'c', long = "continue", default_value_t = false)]
    pub continue_session: bool,

    #[arg(long)]
    pub resume: Option<String>,

    #[arg(long, default_value_t = false)]
    pub sessions: bool,

    #[arg(long, env = "HARNESS_THEME", value_enum, default_value = "ansi")]
    pub theme: crate::theme::Theme,

    #[arg(long, env = "HARNESS_ICONS", value_enum)]
    pub icons: Option<crate::markdown::IconMode>,

    #[arg(long)]
    pub rename: Option<String>,

    #[arg(long, env = "HARNESS_DEBUG", default_value_t = false)]
    pub debug: bool,

    #[arg(long, env = "HARNESS_DEBUG_LOG")]
    pub debug_log: Option<PathBuf>,

    /// Disable the background startup check for newer releases
    #[arg(long, env = "HARNESS_NO_UPDATE_CHECK", default_value_t = false)]
    pub no_update_check: bool,

    /// Path to an additional MCP server config file (merged on top of ~/.harness/mcp.json and .harness/mcp.json)
    #[arg(long, env = "HARNESS_MCP_CONFIG")]
    pub mcp_config: Option<PathBuf>,

    /// Comma-separated list of MCP server names to enable (default: all configured)
    #[arg(long, env = "HARNESS_MCP")]
    pub mcp_servers: Option<String>,
}

impl Config {
    pub fn resolved_base_url(&self) -> String {
        if let Some(ref url) = self.base_url {
            if !url.trim().is_empty() {
                return url.trim().to_string();
            }
        }
        if self.mlx {
            DEFAULT_MLX_BASE_URL.to_string()
        } else {
            DEFAULT_OPENAI_BASE_URL.to_string()
        }
    }

    pub fn explicit_model(&self) -> Option<String> {
        self.model
            .as_ref()
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
    }

    pub fn resolved_workdir(&self) -> PathBuf {
        self.workdir
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub fn max_goal_iterations_limit(&self) -> Option<NonZeroUsize> {
        NonZeroUsize::new(self.max_goal_iterations)
    }

    pub fn auto_approve(&self) -> bool {
        self.yolo || !self.confirm
    }

    pub fn yolo_mode(&self) -> bool {
        self.yolo
    }

    pub fn streaming_enabled(&self) -> bool {
        !self.no_stream
    }

    pub fn resolved_debug_log_path(&self) -> Option<PathBuf> {
        if let Some(ref custom) = self.debug_log {
            return Some(custom.clone());
        }
        if self.debug {
            return Some(crate::debug_log::default_log_path());
        }
        None
    }

    pub fn resolved_system_prompt(&self) -> String {
        if let Some(ref custom) = self.system_prompt {
            return custom.clone();
        }
        super::prompt::build_default_prompt(
            &self.resolved_workdir(),
            self.agents_md,
            self.global_agents_md.as_deref(),
        )
    }
}
