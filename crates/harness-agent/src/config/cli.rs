use clap::{Args, Subcommand};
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
