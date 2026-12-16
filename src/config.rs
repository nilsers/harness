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

pub mod prompt;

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
        prompt::build_default_prompt(
            &self.resolved_workdir(),
            self.agents_md,
            self.global_agents_md.as_deref(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let cfg = Config::parse_from(["harness", "--mlx"]);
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
            command: None,
            mlx: false,
            mcp_config: None,
            mcp_servers: None,
            api_key: None,
            base_url: Some("http://localhost:8080/v1".to_string()),
            model: Some("test-model".to_string()),
            reasoning_effort: None,
            workdir: Some(tmpdir.clone()),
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
            theme: crate::theme::Theme::Ansi,
            icons: None,
            rename: None,
            debug: false,
            debug_log: None,
            no_update_check: false,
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
        assert_eq!(high_cfg.reasoning_effort, Some(ReasoningEffort::High));

        let none_cfg = Config::parse_from(["harness", "--reasoning-effort", "none"]);
        assert_eq!(none_cfg.reasoning_effort, Some(ReasoningEffort::None));
    }

    #[test]
    fn parses_theme_flag() {
        let default_cfg = Config::parse_from(["harness"]);
        assert_eq!(default_cfg.theme, crate::theme::Theme::Ansi);

        let dark_cfg = Config::parse_from(["harness", "--theme", "dark"]);
        assert_eq!(dark_cfg.theme, crate::theme::Theme::Dark);

        let light_cfg = Config::parse_from(["harness", "--theme", "light"]);
        assert_eq!(light_cfg.theme, crate::theme::Theme::Light);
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
}
