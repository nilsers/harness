use clap::{Args, Parser, Subcommand};
use std::num::NonZeroUsize;
use std::path::PathBuf;

use harness_agent::config::{DEFAULT_MLX_BASE_URL, DEFAULT_OPENAI_BASE_URL};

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

/// CLI mirror of `harness_agent::code::model::CodeBackend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum CodeBackendArg {
    Auto,
    Scip,
    Treesitter,
}

impl From<CodeBackendArg> for harness_agent::code::model::CodeBackend {
    fn from(value: CodeBackendArg) -> Self {
        match value {
            CodeBackendArg::Auto => Self::Auto,
            CodeBackendArg::Scip => Self::Scip,
            CodeBackendArg::Treesitter => Self::TreeSitter,
        }
    }
}

/// CLI mirror of `harness_agent::code::model::RefRoleFilter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Default)]
pub enum CodeRoleArg {
    Def,
    #[default]
    Read,
    Write,
    Import,
}

impl From<CodeRoleArg> for harness_agent::code::model::RefRoleFilter {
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
        #[arg(long, default_value_t = harness_agent::code::scip::DEFAULT_INDEX_TIMEOUT_SECS)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ReasoningEffortArg {
    None,
    Minimal,
    Low,
    Medium,
    High,
}

impl From<ReasoningEffortArg> for harness_agent::config::ReasoningEffort {
    fn from(value: ReasoningEffortArg) -> Self {
        match value {
            ReasoningEffortArg::None => Self::None,
            ReasoningEffortArg::Minimal => Self::Minimal,
            ReasoningEffortArg::Low => Self::Low,
            ReasoningEffortArg::Medium => Self::Medium,
            ReasoningEffortArg::High => Self::High,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ThemeArg {
    Ansi,
    Dark,
    Light,
}

impl From<ThemeArg> for harness_agent::theme::Theme {
    fn from(value: ThemeArg) -> Self {
        match value {
            ThemeArg::Ansi => Self::Ansi,
            ThemeArg::Dark => Self::Dark,
            ThemeArg::Light => Self::Light,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum IconModeArg {
    Nerd,
    Unicode,
}

impl From<IconModeArg> for harness_agent::icons::IconMode {
    fn from(value: IconModeArg) -> Self {
        match value {
            IconModeArg::Nerd => Self::Nerd,
            IconModeArg::Unicode => Self::Unicode,
        }
    }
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
    pub reasoning_effort: Option<ReasoningEffortArg>,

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
    pub theme: ThemeArg,

    /// Icon set for Markdown rendering (nerd or unicode)
    #[arg(
        long,
        env = "HARNESS_ICONS",
        hide_env_values = true,
        value_enum,
        help_heading = "Appearance & Logging"
    )]
    pub icons: Option<IconModeArg>,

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
            theme: ThemeArg::Ansi,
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
            return Some(harness_agent::debug_log::default_log_path());
        }
        None
    }

    pub fn resolved_system_prompt(&self) -> String {
        if let Some(ref custom) = self.system_prompt {
            return custom.clone();
        }
        harness_agent::config::prompt::build_default_prompt(
            &self.resolved_workdir(),
            self.agents_md,
            self.global_agents_md.as_deref(),
            self.no_code_intel,
            None,
        )
    }
}

impl From<Config> for harness_agent::config::Config {
    fn from(config: Config) -> Self {
        Self {
            mlx: config.mlx,
            api_key: config.api_key,
            base_url: config.base_url,
            model: config.model,
            images: config.images,
            reasoning_effort: config.reasoning_effort.map(Into::into),
            workdir: config.workdir,
            no_code_intel: config.no_code_intel,
            no_tasks: config.no_tasks,
            timeout: config.timeout,
            scip_auto: config.scip_auto,
            scip_auto_interval: config.scip_auto_interval,
            max_turns: config.max_turns,
            max_goal_iterations: config.max_goal_iterations,
            max_output_bytes: config.max_output_bytes,
            confirm: config.confirm,
            yolo: config.yolo,
            no_stream: config.no_stream,
            system_prompt: config.system_prompt,
            agents_md: config.agents_md,
            global_agents_md: config.global_agents_md,
            goal: config.goal,
            verify: config.verify,
            json: config.json,
            context_window: config.context_window,
            compact_tokens: config.compact_tokens,
            compact_message_count: config.compact_message_count,
            compact_tokens_models: config.compact_tokens_models,
            progress_updates: config.progress_updates,
            max_tokens: config.max_tokens,
            continue_session: config.continue_session,
            resume: config.resume,
            sessions: config.sessions,
            theme: config.theme.into(),
            icons: config.icons.map(Into::into),
            rename: config.rename,
            debug: config.debug,
            debug_log: config.debug_log,
            no_update_check: config.no_update_check,
            no_mouse: config.no_mouse,
            mcp_config: config.mcp_config,
            mcp_servers: config.mcp_servers,
            eager_mcp: config.eager_mcp,
            consolidate_tools: config.consolidate_tools,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use clap::Parser;
    use harness_agent::code::targets::{
        parse_locate_target, parse_show_target, CodeLocateTarget, CodeShowTarget,
    };
    use harness_agent::config::is_local_base_url;
    use std::path::PathBuf;

    fn unique_tmp(name: &str) -> std::path::PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("harness_test_{name}_{}_{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn yolo_flag_enables_auto_approve_and_yolo_mode() {
        let cfg = Config::parse_from(["harness", "--yolo"]);
        assert!(cfg.yolo_mode());
        assert!(cfg.auto_approve());
    }

    #[test]
    fn yolo_overrides_confirm() {
        let cfg = Config::parse_from(["harness", "--yolo", "--confirm"]);
        assert!(cfg.yolo_mode());
        assert!(cfg.auto_approve());
    }

    #[test]
    fn mlx_flag_sets_local_defaults_and_allows_auto_detect() {
        let previous_base_url = std::env::var_os("OPENAI_BASE_URL");
        let previous_model = std::env::var_os("OPENAI_MODEL");
        std::env::remove_var("OPENAI_BASE_URL");
        std::env::remove_var("OPENAI_MODEL");
        let cfg = Config::parse_from(["harness", "--mlx"]);
        if let Some(value) = previous_base_url {
            std::env::set_var("OPENAI_BASE_URL", value);
        }
        if let Some(value) = previous_model {
            std::env::set_var("OPENAI_MODEL", value);
        }
        assert!(cfg.mlx);
        assert_eq!(cfg.resolved_base_url(), DEFAULT_MLX_BASE_URL);
        assert_eq!(cfg.explicit_model(), None);
        assert!(cfg.streaming_enabled());
        assert!(cfg.auto_approve());
    }

    #[test]
    fn explicit_overrides_win_over_mlx_defaults() {
        let cfg = Config::parse_from([
            "harness",
            "--mlx",
            "--base-url",
            "http://127.0.0.1:9090/v1",
            "--model",
            "mlx-community/Qwen2.5-Coder-7B-Instruct-4bit",
            "--no-stream",
            "--confirm",
        ]);
        assert_eq!(cfg.resolved_base_url(), "http://127.0.0.1:9090/v1");
        assert_eq!(
            cfg.explicit_model().as_deref(),
            Some("mlx-community/Qwen2.5-Coder-7B-Instruct-4bit")
        );
        assert!(!cfg.streaming_enabled());
        assert!(!cfg.auto_approve());
    }

    #[test]
    fn agents_md_is_appended_to_system_prompt() {
        let tmpdir = unique_tmp("agents_md");
        std::fs::create_dir_all(&tmpdir).unwrap();
        std::fs::write(
            tmpdir.join("AGENTS.md"),
            "# Rules
- Be concise.",
        )
        .unwrap();
        let cfg = Config::parse_from(["harness", "--workdir", tmpdir.to_str().unwrap()]);
        let prompt = cfg.resolved_system_prompt();
        assert!(prompt.contains("# Rules"));
        assert!(prompt.contains("Be concise"));
        std::fs::remove_dir_all(&tmpdir).unwrap();
    }

    #[test]
    fn no_agents_md_flag_disables_reading() {
        let tmpdir = unique_tmp("no_agents_md");
        std::fs::create_dir_all(&tmpdir).unwrap();
        std::fs::write(
            tmpdir.join("AGENTS.md"),
            "# Rules
- Be concise.",
        )
        .unwrap();
        let cfg = Config {
            scip_auto: false,
            command: None,
            mlx: false,
            mcp_config: None,
            mcp_servers: None,
            eager_mcp: false,
            consolidate_tools: false,
            api_key: None,
            base_url: Some("http://localhost:8080/v1".to_string()),
            model: Some("test-model".to_string()),
            images: Vec::new(),
            reasoning_effort: None,
            workdir: Some(tmpdir.clone()),
            no_code_intel: false,
            no_tasks: false,
            timeout: 30,
            max_turns: None,
            max_output_bytes: None,
            confirm: false,
            yolo: false,
            no_stream: false,
            system_prompt: None,
            agents_md: false,
            global_agents_md: None,
            goal: None,
            verify: None,
            json: false,
            max_goal_iterations: 30,
            context_window: None,
            compact_tokens: None,
            compact_message_count: 24,
            compact_tokens_models: Vec::new(),
            progress_updates: true,
            max_tokens: None,
            continue_session: false,
            resume: None,
            sessions: false,
            theme: ThemeArg::Ansi,
            icons: None,
            rename: None,
            debug: false,
            debug_log: None,
            no_update_check: false,
            no_mouse: false,
            scip_auto_interval: 0,
        };
        let prompt = cfg.resolved_system_prompt();
        assert!(!prompt.contains("# Rules"));
        assert!(!prompt.contains("Be concise"));
        std::fs::remove_dir_all(&tmpdir).unwrap();
    }

    #[test]
    fn global_harness_agents_md_is_appended() {
        let fake_home = unique_tmp("global_agents_md_home");
        let tmpdir = unique_tmp("global_agents_md_workdir");
        std::fs::create_dir_all(fake_home.join(".harness")).unwrap();
        std::fs::create_dir_all(&tmpdir).unwrap();
        std::fs::write(
            fake_home.join(".harness").join("AGENTS.md"),
            "Global rule G-42.",
        )
        .unwrap();
        let mut cfg = Config::parse_from(["harness", "--workdir", tmpdir.to_str().unwrap()]);
        cfg.global_agents_md = Some(fake_home.join(".harness").join("AGENTS.md"));
        let prompt = cfg.resolved_system_prompt();
        assert!(prompt.contains("Global AGENTS.md (~/.harness/AGENTS.md)"));
        assert!(prompt.contains("Global rule G-42."));
        std::fs::remove_dir_all(&fake_home).unwrap();
        std::fs::remove_dir_all(&tmpdir).unwrap();
    }

    #[test]
    fn missing_agents_md_does_not_error() {
        let tmpdir = unique_tmp("missing_agents_md");
        std::fs::create_dir_all(&tmpdir).unwrap();
        let cfg = Config::parse_from(["harness", "--workdir", tmpdir.to_str().unwrap()]);
        let _prompt = cfg.resolved_system_prompt(); // should not panic
        std::fs::remove_dir_all(&tmpdir).unwrap();
    }

    #[test]
    fn parses_reasoning_effort_flag() {
        let default_cfg = Config::parse_from(["harness"]);
        assert_eq!(default_cfg.reasoning_effort, None);

        let high_cfg = Config::parse_from(["harness", "--reasoning-effort", "high"]);
        assert_eq!(high_cfg.reasoning_effort, Some(ReasoningEffortArg::High));

        let none_cfg = Config::parse_from(["harness", "--reasoning-effort", "none"]);
        assert_eq!(none_cfg.reasoning_effort, Some(ReasoningEffortArg::None));
    }

    #[test]
    fn parses_theme_flag() {
        let default_cfg = Config::parse_from(["harness"]);
        assert_eq!(default_cfg.theme, ThemeArg::Ansi);

        let dark_cfg = Config::parse_from(["harness", "--theme", "dark"]);
        assert_eq!(dark_cfg.theme, ThemeArg::Dark);

        let light_cfg = Config::parse_from(["harness", "--theme", "light"]);
        assert_eq!(light_cfg.theme, ThemeArg::Light);
    }

    #[test]
    fn default_system_prompt_includes_safety_and_comment_rules() {
        let cfg = Config::parse_from(["harness"]);
        let prompt = cfg.resolved_system_prompt();
        assert!(prompt
            .contains("Never remove or override uncommitted work; stop and ask the user first."));
        assert!(prompt.contains("Do not add comments to code unless the user requests them."));
        assert!(
            prompt.contains("Always use `rg` (ripgrep); use `grep` only when `rg` is unavailable.")
        );
    }

    #[test]
    fn parses_debug_flags() {
        let default_cfg = Config::parse_from(["harness"]);
        assert!(!default_cfg.debug);
        assert_eq!(default_cfg.resolved_debug_log_path(), None);

        let dbg_cfg = Config::parse_from(["harness", "--debug"]);
        assert!(dbg_cfg.debug);
        assert!(dbg_cfg.resolved_debug_log_path().is_some());

        let custom_cfg = Config::parse_from(["harness", "--debug-log", "/tmp/my-harness.log"]);
        assert_eq!(
            custom_cfg.resolved_debug_log_path(),
            Some(PathBuf::from("/tmp/my-harness.log"))
        );
    }

    #[test]
    fn parses_upgrade_subcommand_and_no_update_check_flag() {
        let default_cfg = Config::parse_from(["harness"]);
        assert!(!default_cfg.no_update_check);

        let no_check_cfg = Config::parse_from(["harness", "--no-update-check"]);
        assert!(no_check_cfg.no_update_check);

        let upgrade_cfg = Config::parse_from([
            "harness",
            "update",
            "--check",
            "--version",
            "0.2.0",
            "--force",
        ]);
        match upgrade_cfg.command {
            Some(SubCommand::Upgrade(args)) => {
                assert!(args.check);
                assert_eq!(args.version.as_deref(), Some("0.2.0"));
                assert!(args.force);
            }
            other => panic!("Expected Upgrade subcommand, got {other:?}"),
        }
    }

    #[test]
    fn parses_mcp_login_and_logout_subcommands() {
        let login_cfg = Config::parse_from([
            "harness",
            "mcp",
            "login",
            "github",
            "--no-browser",
            "--timeout",
            "45",
        ]);
        match login_cfg.command {
            Some(SubCommand::Mcp(McpArgs {
                command:
                    Some(McpCommands::Login {
                        name,
                        no_browser,
                        timeout,
                    }),
            })) => {
                assert_eq!(name, "github");
                assert!(no_browser);
                assert_eq!(timeout, 45);
            }
            other => panic!("Expected Mcp Login subcommand, got {other:?}"),
        }

        let logout_cfg = Config::parse_from(["harness", "mcp", "logout", "github"]);
        match logout_cfg.command {
            Some(SubCommand::Mcp(McpArgs {
                command: Some(McpCommands::Logout { name }),
            })) => {
                assert_eq!(name, "github");
            }
            other => panic!("Expected Mcp Logout subcommand, got {other:?}"),
        }
    }

    #[test]
    fn parses_mcp_trust_and_untrust_subcommands() {
        let trust_cfg = Config::parse_from(["harness", "mcp", "trust", "github"]);
        match trust_cfg.command {
            Some(SubCommand::Mcp(McpArgs {
                command: Some(McpCommands::Trust { name }),
            })) => {
                assert_eq!(name, "github");
            }
            other => panic!("Expected Mcp Trust subcommand, got {other:?}"),
        }

        let untrust_cfg = Config::parse_from(["harness", "mcp", "untrust", "github"]);
        match untrust_cfg.command {
            Some(SubCommand::Mcp(McpArgs {
                command: Some(McpCommands::Untrust { name }),
            })) => {
                assert_eq!(name, "github");
            }
            other => panic!("Expected Mcp Untrust subcommand, got {other:?}"),
        }
    }

    #[test]
    fn parses_mcp_list_flags_and_server_filter() {
        let list_cfg =
            Config::parse_from(["harness", "mcp", "list", "playwright", "--tools", "--json"]);
        match list_cfg.command {
            Some(SubCommand::Mcp(McpArgs {
                command:
                    Some(McpCommands::List {
                        server,
                        tools,
                        json,
                    }),
            })) => {
                assert_eq!(server.as_deref(), Some("playwright"));
                assert!(tools);
                assert!(json);
            }
            other => panic!("Expected Mcp List subcommand, got {other:?}"),
        }
    }

    #[test]
    fn parses_no_agents_md_cli_flag() {
        let default_cfg = Config::parse_from(["harness"]);
        assert!(default_cfg.agents_md);

        let disabled_cfg = Config::parse_from(["harness", "--no-agents-md"]);
        assert!(!disabled_cfg.agents_md);
    }

    #[test]
    fn parses_no_mouse_cli_flag() {
        let default_cfg = Config::parse_from(["harness"]);
        assert!(!default_cfg.no_mouse);

        let disabled_cfg = Config::parse_from(["harness", "--no-mouse"]);
        assert!(disabled_cfg.no_mouse);
    }

    #[test]
    fn detects_local_base_urls() {
        assert!(is_local_base_url("http://127.0.0.1:8080/v1"));
        assert!(is_local_base_url("http://localhost:11434/v1"));
        assert!(is_local_base_url("http://[::1]:8000/v1"));
        assert!(is_local_base_url("http://mybox.local:8080/v1"));
        assert!(!is_local_base_url("https://api.openai.com/v1"));
    }

    #[test]
    fn validates_jobs_subcommand_actions_and_missing_id() {
        let list_cfg = Config::parse_from(["harness", "jobs", "list"]);
        let Some(SubCommand::Jobs(args)) = list_cfg.command else {
            panic!("expected jobs subcommand");
        };
        assert!(crate::jobs::try_build_jobs_command(&args).is_ok());

        let bad_action = Config::parse_from(["harness", "jobs", "bogus"]);
        let Some(SubCommand::Jobs(args)) = bad_action.command else {
            panic!("expected jobs subcommand");
        };
        assert!(crate::jobs::try_build_jobs_command(&args).is_err());

        let missing_id = Config::parse_from(["harness", "jobs", "log"]);
        let Some(SubCommand::Jobs(args)) = missing_id.command else {
            panic!("expected jobs subcommand");
        };
        assert!(crate::jobs::try_build_jobs_command(&args).is_err());
    }

    #[test]
    fn parses_sessions_subcommand_global_workdir_and_json_flag() {
        let list_cfg = Config::parse_from(["harness", "sessions", "list"]);
        assert!(matches!(
            list_cfg.command,
            Some(SubCommand::Sessions(SessionsArgs {
                command: Some(SessionsCommands::List)
            }))
        ));

        let rename_cfg =
            Config::parse_from(["harness", "sessions", "rename", "abc123", "My Title"]);
        match rename_cfg.command {
            Some(SubCommand::Sessions(SessionsArgs {
                command: Some(SessionsCommands::Rename { id, title }),
            })) => {
                assert_eq!(id, "abc123");
                assert_eq!(title, "My Title");
            }
            other => panic!("expected sessions rename, got {other:?}"),
        }

        let global_wd = Config::parse_from(["harness", "mcp", "list", "--workdir", "/tmp/work"]);
        assert_eq!(global_wd.workdir, Some(PathBuf::from("/tmp/work")));

        let json_cfg = Config::parse_from(["harness", "--goal", "test", "--json"]);
        assert!(json_cfg.json);
    }

    fn parse_code(argv: &[&str]) -> Config {
        match Config::try_parse_from(argv) {
            Ok(cfg) => cfg,
            Err(err) => panic!("expected parse success, got error: {err}"),
        }
    }

    fn code_args(cfg: &Config) -> &CodeArgs {
        match &cfg.command {
            Some(SubCommand::Code(args)) => args,
            other => panic!("expected code subcommand, got {other:?}"),
        }
    }

    #[test]
    fn parses_code_subcommands() {
        let cfg = parse_code(&["harness", "code", "status"]);
        assert!(!code_args(&cfg).json);
        assert!(matches!(code_args(&cfg).command, CodeCommands::Status));

        let cfg = parse_code(&["harness", "code", "--json", "status"]);
        assert!(code_args(&cfg).json);
        assert!(matches!(code_args(&cfg).command, CodeCommands::Status));

        let cfg = parse_code(&["harness", "code", "map", "src", "--limit", "10"]);
        match &code_args(&cfg).command {
            CodeCommands::Map { path, limit } => {
                assert_eq!(path.as_deref(), Some("src"));
                assert_eq!(*limit, 10);
            }
            other => panic!("expected map, got {other:?}"),
        }

        let cfg = parse_code(&["harness", "code", "map"]);
        match &code_args(&cfg).command {
            CodeCommands::Map { path, limit } => {
                assert!(path.is_none());
                assert_eq!(*limit, 80);
            }
            other => panic!("expected map, got {other:?}"),
        }

        let cfg = parse_code(&["harness", "code", "outline", "src/lib.rs", "--limit", "5"]);
        match &code_args(&cfg).command {
            CodeCommands::Outline { file, limit } => {
                assert_eq!(file, "src/lib.rs");
                assert_eq!(*limit, 5);
            }
            other => panic!("expected outline, got {other:?}"),
        }

        let cfg = parse_code(&[
            "harness",
            "code",
            "show",
            "src/lib.rs:42",
            "--max-lines",
            "9",
        ]);
        match &code_args(&cfg).command {
            CodeCommands::Show { target, max_lines } => {
                assert_eq!(target, "src/lib.rs:42");
                assert_eq!(*max_lines, 9);
            }
            other => panic!("expected show, got {other:?}"),
        }

        let cfg = parse_code(&["harness", "code", "search", "outline", "--limit", "7"]);
        match &code_args(&cfg).command {
            CodeCommands::Search { query, limit } => {
                assert_eq!(query, "outline");
                assert_eq!(*limit, 7);
            }
            other => panic!("expected search, got {other:?}"),
        }

        let cfg = parse_code(&["harness", "code", "def", "MyStruct"]);
        match &code_args(&cfg).command {
            CodeCommands::Def { target } => assert_eq!(target, "MyStruct"),
            other => panic!("expected def, got {other:?}"),
        }

        let cfg = parse_code(&["harness", "code", "refs", "src/lib.rs:10:5", "--limit", "3"]);
        match &code_args(&cfg).command {
            CodeCommands::Refs {
                target,
                role,
                limit,
            } => {
                assert_eq!(target, "src/lib.rs:10:5");
                assert_eq!(*role, CodeRoleArg::Read);
                assert_eq!(*limit, 3);
            }
            other => panic!("expected refs, got {other:?}"),
        }

        let cfg = parse_code(&[
            "harness",
            "code",
            "--backend",
            "scip",
            "--scip-index",
            "idx.scip",
            "refs",
            "helper",
            "--role",
            "write",
        ]);
        assert_eq!(code_args(&cfg).backend, CodeBackendArg::Scip);
        assert_eq!(
            code_args(&cfg).scip_index.as_deref(),
            Some(std::path::Path::new("idx.scip"))
        );
        match &code_args(&cfg).command {
            CodeCommands::Refs { role, .. } => {
                assert_eq!(*role, CodeRoleArg::Write);
            }
            other => panic!("expected refs, got {other:?}"),
        }

        let cfg = parse_code(&["harness", "code", "--backend=treesitter", "status"]);
        assert_eq!(code_args(&cfg).backend, CodeBackendArg::Treesitter);

        let cfg = parse_code(&["harness", "code", "impls", "MyTrait", "--limit", "4"]);
        match &code_args(&cfg).command {
            CodeCommands::Impls { target, limit } => {
                assert_eq!(target, "MyTrait");
                assert_eq!(*limit, 4);
            }
            other => panic!("expected impls, got {other:?}"),
        }

        let cfg = parse_code(&["harness", "code", "check", "src/lib.rs", "src/main.rs"]);
        match &code_args(&cfg).command {
            CodeCommands::Check { files } => assert_eq!(
                files,
                &vec!["src/lib.rs".to_string(), "src/main.rs".to_string()]
            ),
            other => panic!("expected check, got {other:?}"),
        }
    }

    #[test]
    fn code_subcommand_requires_action() {
        assert!(Config::try_parse_from(["harness", "code"]).is_err());
        assert!(Config::try_parse_from(["harness", "code", "bogus"]).is_err());
        assert!(Config::try_parse_from(["harness", "code", "show"]).is_err());
    }

    #[test]
    fn parses_code_target_helpers() {
        assert_eq!(
            parse_show_target("src/lib.rs:42"),
            Some(("src/lib.rs".to_string(), CodeShowTarget::Line(42)))
        );
        assert_eq!(
            parse_show_target("src/lib.rs:extract_outline"),
            Some((
                "src/lib.rs".to_string(),
                CodeShowTarget::Symbol("extract_outline".to_string())
            ))
        );
        assert_eq!(
            parse_show_target("src/lib.rs:0"),
            Some((
                "src/lib.rs".to_string(),
                CodeShowTarget::Symbol("0".to_string())
            ))
        );
        assert_eq!(parse_show_target("nocolon"), None);
        assert_eq!(parse_show_target(":42"), None);

        assert_eq!(
            parse_locate_target("src/lib.rs:10"),
            Some(CodeLocateTarget::Location {
                path: "src/lib.rs".to_string(),
                line: 10,
                col: 1,
            })
        );
        assert_eq!(
            parse_locate_target("src/lib.rs:10:5"),
            Some(CodeLocateTarget::Location {
                path: "src/lib.rs".to_string(),
                line: 10,
                col: 5,
            })
        );
        assert_eq!(parse_locate_target("MyStruct"), None);
        assert_eq!(parse_locate_target("src/lib.rs:0"), None);
        assert_eq!(parse_locate_target("src/lib.rs:x"), None);
    }

    #[test]
    fn build_default_prompt_omits_code_navigation_in_minimal_mode() {
        let dir = unique_tmp("code_nav_prompt");
        std::fs::write(dir.join("a.rs"), "fn alpha() {}\n").unwrap();

        let prompt =
            harness_agent::config::prompt::build_default_prompt(&dir, false, None, false, None);
        assert!(prompt.contains("# Code Navigation"));
        let minimal =
            harness_agent::config::prompt::build_default_prompt(&dir, false, None, true, None);
        assert!(!minimal.contains("# Code Navigation"));

        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn parses_run_subcommand() {
        let cfg = Config::parse_from(["harness", "run", "--raw", "test", "--", "foo::bar"]);
        match cfg.command {
            Some(SubCommand::Run(args)) => {
                assert!(args.raw);
                assert!(!args.list);
                assert_eq!(args.name.as_deref(), Some("test"));
                assert_eq!(args.extra_args, vec!["foo::bar"]);
            }
            other => panic!("expected Run subcommand, got {other:?}"),
        }
    }

    #[test]
    fn parser_config_converts_to_runtime_config() {
        let parsed = Config::parse_from([
            "harness",
            "--mlx",
            "--model",
            "qwen-coder",
            "--workdir",
            "/tmp/project",
            "--no-stream",
            "jobs",
            "list",
        ]);
        let command = parsed.command.clone();
        let runtime = harness_agent::config::Config::from(parsed);
        assert!(command.is_some());
        assert!(runtime.mlx);
        assert_eq!(runtime.model.as_deref(), Some("qwen-coder"));
        assert_eq!(runtime.workdir, Some(PathBuf::from("/tmp/project")));
        assert!(runtime.no_stream);
    }
}
