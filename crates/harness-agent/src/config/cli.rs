#![allow(clippy::unwrap_used, clippy::expect_used)]

use clap::{Args, Parser, Subcommand};
use std::num::NonZeroUsize;
use std::path::PathBuf;

pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-4o";
pub const DEFAULT_MLX_BASE_URL: &str = "http://localhost:8000/v1";

/// Default cap on tool rounds per turn for interactive turns.
pub const DEFAULT_MAX_TURNS: usize = 1000;

/// Default cap on tool rounds per turn while a goal is active.
pub const GOAL_MAX_TURNS: usize = 1_000;

pub use harness_providers::ReasoningEffort;

#[derive(Debug, Clone, Subcommand)]
pub enum SubCommand {
    /// Run a configured component or script from .harness/components.json or .harness/bin/
    Run(RunArgs),
    /// Inspect and control background jobs started with bash `background: true`
    Jobs(JobsArgs),
    /// Manage saved sessions (`list`, `rename`, `delete`)
    Sessions(SessionsArgs),
    /// Check for and install the latest harness release from GitHub
    #[command(visible_alias = "update")]
    Upgrade(UpgradeArgs),
    /// Manage MCP servers, trust, and OAuth credentials (`list`, `login`, `logout`, `trust`, `untrust`)
    Mcp(McpArgs),
    /// Code intelligence: outlines, symbol slices, search, refs, impls, and syntax checks
    Code(CodeArgs),
}

#[derive(Debug, Clone, Args)]
pub struct CodeArgs {
    /// Emit JSON instead of text
    #[arg(long, default_value_t = false)]
    pub json: bool,

    /// Backend selection: auto (SCIP when indexed), scip (required), or treesitter (never SCIP)
    #[arg(long, value_enum, default_value = "auto")]
    pub backend: CodeBackendArg,

    /// Explicit SCIP index file (overrides discovery)
    #[arg(long, env = "HARNESS_SCIP_INDEX", value_name = "PATH")]
    pub scip_index: Option<PathBuf>,

    /// Code intelligence action
    #[command(subcommand)]
    pub command: CodeCommands,
}

/// CLI mirror of `crate::code::model::CodeBackend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum CodeBackendArg {
    Auto,
    Scip,
    Treesitter,
}

impl From<CodeBackendArg> for crate::code::model::CodeBackend {
    fn from(value: CodeBackendArg) -> Self {
        match value {
            CodeBackendArg::Auto => Self::Auto,
            CodeBackendArg::Scip => Self::Scip,
            CodeBackendArg::Treesitter => Self::TreeSitter,
        }
    }
}

/// CLI mirror of `crate::code::model::RefRoleFilter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Default)]
pub enum CodeRoleArg {
    Def,
    #[default]
    Read,
    Write,
    Import,
}

impl From<CodeRoleArg> for crate::code::model::RefRoleFilter {
    fn from(value: CodeRoleArg) -> Self {
        match value {
            CodeRoleArg::Def => Self::Def,
            CodeRoleArg::Read => Self::Read,
            CodeRoleArg::Write => Self::Write,
            CodeRoleArg::Import => Self::Import,
        }
    }
}

#[derive(Debug, Clone, Subcommand)]
pub enum CodeCommands {
    /// Show backend availability status
    Status,
    /// Ranked repo map of the workspace
    Map {
        /// Restrict to a subdirectory
        path: Option<String>,
        /// Maximum outline items to emit
        #[arg(long, default_value_t = 80)]
        limit: usize,
    },
    /// Outline one file's definitions
    Outline {
        /// Workspace-relative file path
        file: String,
        /// Maximum outline items to emit
        #[arg(long, default_value_t = 200)]
        limit: usize,
    },
    /// Show a symbol or line as an exact AST slice
    Show {
        /// `file:symbol` or `file:line`
        target: String,
        /// Maximum lines to emit
        #[arg(long, default_value_t = 120)]
        max_lines: usize,
    },
    /// Ranked definition search across the workspace
    Search {
        /// Symbol name or substring
        query: String,
        /// Maximum hits to emit
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Resolve a `file:line[:col]` cursor or symbol name to definitions
    Def {
        /// `file:line[:col]` or symbol name
        target: String,
    },
    /// Find references to a symbol across the workspace
    Refs {
        /// Symbol name
        target: String,
        /// Role filter: def, read (all, default), write, or import
        #[arg(long, value_enum, default_value = "read")]
        role: CodeRoleArg,
        /// Maximum references to emit
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Bidirectional structural impl/inheritance lookup
    Impls {
        /// Trait/interface/superclass name
        target: String,
        /// Maximum entries to emit
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Syntax check files for ERROR/MISSING nodes
    Check {
        /// Workspace-relative file paths
        files: Vec<String>,
    },
    /// Run detected SCIP indexers and cache the produced index
    Index {
        /// Only run this indexer (language or binary name)
        #[arg(long)]
        indexer: Option<String>,
        /// Per-indexer timeout in seconds
        #[arg(long, default_value_t = crate::code::scip::DEFAULT_INDEX_TIMEOUT_SECS)]
        timeout: u64,
        /// Explicit output file (default: cache dir)
        #[arg(long)]
        out: Option<PathBuf>,
        /// List detected indexers without running them
        #[arg(long, default_value_t = false)]
        list_indexers: bool,
        /// Skip indexers whose sources are unchanged per the source manifest
        #[arg(long, default_value_t = false)]
        incremental: bool,
    },
}

#[derive(Debug, Clone, Args)]
pub struct SessionsArgs {
    #[command(subcommand)]
    pub command: Option<SessionsCommands>,
}

#[derive(Debug, Clone, Subcommand)]
pub enum SessionsCommands {
    /// List saved sessions
    List,
    /// Rename a saved session by ID or unique prefix
    Rename {
        /// Session ID or unique prefix
        id: String,
        /// New title for the session
        title: String,
    },
    /// Delete a saved session by ID or unique prefix
    Delete {
        /// Session ID or unique prefix
        id: String,
    },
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
    /// List available components and exit
    #[arg(long, default_value_t = false)]
    pub list: bool,

    /// Disable output filtering and print raw command output
    #[arg(long, default_value_t = false)]
    pub raw: bool,

    /// Name of the component to execute
    pub name: Option<String>,

    /// Extra arguments passed through to the component (after `--`)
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
    List {
        /// Optional server name to inspect in detail
        server: Option<String>,
        /// Show tools, resources, prompts, and recent stderr for all servers
        #[arg(long, default_value_t = false)]
        tools: bool,
        /// Emit machine-readable JSON inventory
        #[arg(long, default_value_t = false)]
        json: bool,
    },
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
    /// Connect to a local MLX server (http://127.0.0.1:8080/v1) instead of OpenAI
    #[arg(long, default_value_t = false, help_heading = "Model & Provider")]
    pub mlx: bool,

    /// API key for the OpenAI-compatible endpoint
    #[arg(
        long,
        env = "OPENAI_API_KEY",
        hide_env_values = true,
        help_heading = "Model & Provider"
    )]
    pub api_key: Option<String>,

    /// Base URL for an OpenAI-compatible API endpoint
    #[arg(
        long,
        env = "OPENAI_BASE_URL",
        hide_env_values = true,
        help_heading = "Model & Provider"
    )]
    pub base_url: Option<String>,

    /// Model name to use (overrides saved preference and default)
    #[arg(
        long,
        env = "OPENAI_MODEL",
        hide_env_values = true,
        help_heading = "Model & Provider"
    )]
    pub model: Option<String>,

    /// Attach one or more image files (PNG, JPEG, WebP, GIF, BMP) to the initial prompt or goal
    #[arg(
        short = 'i',
        long = "image",
        value_name = "PATH",
        help_heading = "Model & Provider"
    )]
    pub images: Vec<PathBuf>,

    /// Reasoning effort level for supported reasoning models
    #[arg(
        long,
        env = "OPENAI_REASONING_EFFORT",
        hide_env_values = true,
        value_enum,
        help_heading = "Model & Provider"
    )]
    pub reasoning_effort: Option<ReasoningEffort>,

    /// Working directory for tools and project configuration (defaults to current directory)
    #[arg(long, global = true, help_heading = "Execution & Safety")]
    pub workdir: Option<PathBuf>,

    /// Disable code intelligence prompt guidance (`# Code Navigation`)
    #[arg(
        long,
        global = true,
        env = "HARNESS_NO_CODE_INTEL",
        default_value_t = false,
        help_heading = "Execution & Safety"
    )]
    pub no_code_intel: bool,

    /// Disable the durable Markdown-backed `tasks` tool and TUI task bar/drawer
    #[arg(
        long,
        global = true,
        env = "HARNESS_NO_TASKS",
        default_value_t = false,
        help_heading = "Execution & Safety"
    )]
    pub no_tasks: bool,

    /// Default per-tool execution timeout in seconds
    #[arg(long, default_value_t = 30, help_heading = "Execution & Safety")]
    pub timeout: u64,

    /// Enable opt-in background SCIP auto-indexing in the TUI
    #[arg(
        long,
        global = true,
        env = "HARNESS_SCIP_AUTO",
        default_value_t = false,
        help_heading = "Execution & Safety"
    )]
    pub scip_auto: bool,

    /// Re-check SCIP index freshness every N seconds in the TUI; 0 disables periodic checks
    #[arg(
        long,
        global = true,
        env = "HARNESS_SCIP_AUTO_INTERVAL",
        default_value_t = 0,
        help_heading = "Execution & Safety"
    )]
    pub scip_auto_interval: u64,

    /// Maximum tool rounds per turn; 0 means unlimited (defaults to 1000)
    #[arg(long, help_heading = "Execution & Safety")]
    pub max_turns: Option<usize>,

    /// Maximum goal iterations; 0 means unlimited
    #[arg(long, default_value_t = 30, help_heading = "Goal Mode")]
    pub max_goal_iterations: usize,

    /// Per-stream tool output limit in bytes (defaults to scaling with the model's context window, up to 32768)
    #[arg(long, help_heading = "Context & Compaction")]
    pub max_output_bytes: Option<usize>,

    /// Prompt for approval before executing every tool command (default is auto-approve with high-risk guardrails)
    #[arg(long, default_value_t = false, help_heading = "Execution & Safety")]
    pub confirm: bool,

    /// Run without approval prompts or risk guardrails (overrides --confirm)
    #[arg(
        long,
        default_value_t = false,
        env = "HARNESS_YOLO",
        hide_env_values = true,
        help_heading = "Execution & Safety"
    )]
    pub yolo: bool,

    /// Disable streaming responses from the LLM
    #[arg(long, default_value_t = false, help_heading = "Model & Provider")]
    pub no_stream: bool,

    /// Custom system prompt (replaces the built-in system prompt)
    #[arg(long, help_heading = "Model & Provider")]
    pub system_prompt: Option<String>,

    /// Skip loading ~/.harness/AGENTS.md and project AGENTS.md into the system prompt
    #[arg(
        long = "no-agents-md",
        action = clap::ArgAction::SetFalse,
        help_heading = "Execution & Safety"
    )]
    pub agents_md: bool,

    #[arg(long, hide = true)]
    pub global_agents_md: Option<std::path::PathBuf>,

    /// Run headlessly in autonomous goal mode toward the given objective
    #[arg(long, help_heading = "Goal Mode")]
    pub goal: Option<String>,

    /// Shell command executed via bash to verify completion after <GOAL_COMPLETE>
    #[arg(long, help_heading = "Goal Mode")]
    pub verify: Option<String>,

    /// Emit newline-delimited JSON (NDJSON) events in headless `--goal` mode
    #[arg(long, default_value_t = false, help_heading = "Goal Mode")]
    pub json: bool,

    /// Override the active model's context window size in tokens
    #[arg(
        long,
        env = "HARNESS_CONTEXT_WINDOW",
        hide_env_values = true,
        help_heading = "Context & Compaction"
    )]
    pub context_window: Option<u64>,

    /// Token threshold for proactive compaction (defaults to 80% of the model's context window; 0 disables token trigger)
    #[arg(long, help_heading = "Context & Compaction")]
    pub compact_tokens: Option<u64>,

    /// Message count threshold for proactive history compaction
    #[arg(long, default_value_t = 24, help_heading = "Context & Compaction")]
    pub compact_message_count: usize,

    /// Per-model compaction token thresholds in `model=tokens` form (repeatable; 0 disables token trigger)
    #[arg(
        long = "compact-tokens-model",
        value_name = "MODEL=TOKENS",
        help_heading = "Context & Compaction"
    )]
    pub compact_tokens_models: Vec<String>,

    /// Append progress-update guidance to the system prompt and send bounded silence reminders
    #[arg(
        long,
        default_value_t = true,
        env = "HARNESS_PROGRESS_UPDATES",
        hide_env_values = true,
        value_name = "BOOL",
        action = clap::ArgAction::Set,
        help_heading = "Execution & Safety"
    )]
    pub progress_updates: bool,

    /// Maximum completion tokens per LLM response
    #[arg(long, help_heading = "Model & Provider")]
    pub max_tokens: Option<u64>,

    /// Resume the most recent session for the current working directory
    #[arg(
        short = 'c',
        long = "continue",
        default_value_t = false,
        help_heading = "Sessions"
    )]
    pub continue_session: bool,

    /// Resume a saved session by ID or unique prefix
    #[arg(long, help_heading = "Sessions")]
    pub resume: Option<String>,

    /// List saved sessions and exit (alias for `harness sessions list`)
    #[arg(long, default_value_t = false, help_heading = "Sessions")]
    pub sessions: bool,

    /// Color theme for the TUI (ansi, dark, or light; auto-detects dark/light when omitted)
    #[arg(
        long,
        env = "HARNESS_THEME",
        hide_env_values = true,
        value_enum,
        default_value = "ansi",
        help_heading = "Appearance & Logging"
    )]
    pub theme: crate::theme::Theme,

    /// Icon set for Markdown rendering (nerd or unicode)
    #[arg(
        long,
        env = "HARNESS_ICONS",
        hide_env_values = true,
        value_enum,
        help_heading = "Appearance & Logging"
    )]
    pub icons: Option<crate::icons::IconMode>,

    /// Rename a saved session ('<id_or_prefix> <new title>') and exit
    #[arg(long, help_heading = "Sessions")]
    pub rename: Option<String>,

    /// Enable verbose debug logging to ~/.harness/logs/
    #[arg(
        long,
        global = true,
        env = "HARNESS_DEBUG",
        hide_env_values = true,
        default_value_t = false,
        help_heading = "Appearance & Logging"
    )]
    pub debug: bool,

    /// Write verbose debug logs to a specific file path
    #[arg(
        long,
        global = true,
        env = "HARNESS_DEBUG_LOG",
        hide_env_values = true,
        help_heading = "Appearance & Logging"
    )]
    pub debug_log: Option<PathBuf>,

    /// Disable the background startup check for newer releases
    #[arg(
        long,
        env = "HARNESS_NO_UPDATE_CHECK",
        hide_env_values = true,
        default_value_t = false,
        help_heading = "Appearance & Logging"
    )]
    pub no_update_check: bool,

    /// Disable terminal mouse capture so the terminal handles selection and copy natively
    #[arg(
        long,
        env = "HARNESS_NO_MOUSE",
        hide_env_values = true,
        default_value_t = false,
        help_heading = "Appearance & Logging"
    )]
    pub no_mouse: bool,

    /// Path to an additional MCP server config file (merged on top of ~/.harness/mcp.json and .harness/mcp.json)
    #[arg(
        long,
        env = "HARNESS_MCP_CONFIG",
        hide_env_values = true,
        help_heading = "MCP"
    )]
    pub mcp_config: Option<PathBuf>,

    /// Comma-separated list of MCP server names to enable (default: all configured)
    #[arg(
        long,
        env = "HARNESS_MCP",
        hide_env_values = true,
        help_heading = "MCP"
    )]
    pub mcp_servers: Option<String>,

    /// Send all MCP tool JSON schemas on every turn instead of lazy discovery via `h.mcp`
    #[arg(
        long,
        env = "HARNESS_EAGER_MCP",
        default_value_t = false,
        help_heading = "MCP"
    )]
    pub eager_mcp: bool,

    /// Fold `tasks` and `skill` tool schemas into `execute_code` (`h.tasks`/`h.skills`)
    #[arg(
        long,
        env = "HARNESS_CONSOLIDATE_TOOLS",
        default_value_t = false,
        help_heading = "Execution & Safety"
    )]
    pub consolidate_tools: bool,
}

/// Returns true if `url` points to a loopback/local address that typically does not require an API key.
pub fn is_local_base_url(url: &str) -> bool {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let authority = without_scheme.split('/').next().unwrap_or("");
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1" | "0.0.0.0"
    ) || host.ends_with(".local")
}

impl Default for Config {
    fn default() -> Self {
        Self {
            command: None,
            mlx: false,
            api_key: None,
            base_url: None,
            model: None,
            images: Vec::new(),
            reasoning_effort: None,
            workdir: None,
            no_code_intel: false,
            no_tasks: false,
            timeout: 30,
            scip_auto: false,
            scip_auto_interval: 0,
            max_turns: None,
            max_goal_iterations: 30,
            max_output_bytes: None,
            confirm: false,
            yolo: false,
            no_stream: false,
            system_prompt: None,
            agents_md: true,
            global_agents_md: None,
            goal: None,
            verify: None,
            json: false,
            context_window: None,
            compact_tokens: None,
            compact_message_count: 24,
            compact_tokens_models: Vec::new(),
            progress_updates: true,
            max_tokens: None,
            continue_session: false,
            resume: None,
            sessions: false,
            theme: crate::theme::Theme::Ansi,
            icons: None,
            rename: None,
            debug: false,
            debug_log: None,
            no_update_check: false,
            no_mouse: false,
            mcp_config: None,
            mcp_servers: None,
            eager_mcp: false,
            consolidate_tools: false,
        }
    }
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
            self.no_code_intel,
            None,
        )
    }
}

/// Parsed `show` target: `file:symbol` or `file:line`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeShowTarget {
    Line(usize),
    Symbol(String),
}

/// Parse `<file>:<symbol_or_line>` into a file and selector.
pub fn parse_show_target(target: &str) -> Option<(String, CodeShowTarget)> {
    let (path, rest) = target.rsplit_once(':')?;
    if path.is_empty() || rest.is_empty() {
        return None;
    }
    if let Ok(line) = rest.parse::<usize>() {
        if line > 0 {
            return Some((path.to_string(), CodeShowTarget::Line(line)));
        }
    }
    Some((path.to_string(), CodeShowTarget::Symbol(rest.to_string())))
}

/// Parsed `def` target: a `file:line[:col]` cursor or a bare symbol name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeLocateTarget {
    Location {
        path: String,
        line: usize,
        col: usize,
    },
    Symbol(String),
}

/// Parse `<file>:<line>[:<col>]` or a bare symbol name.
pub fn parse_locate_target(target: &str) -> Option<CodeLocateTarget> {
    let mut parts = target.split(':');
    let path = parts.next()?;
    if path.is_empty() {
        return None;
    }
    let line = parts.next()?.parse::<usize>().ok()?;
    if line == 0 {
        return None;
    }
    let col = match parts.next() {
        Some(col) => col.parse::<usize>().ok()?,
        None => 1,
    };
    Some(CodeLocateTarget::Location {
        path: path.to_string(),
        line,
        col: col.max(1),
    })
}
