use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-4o";
pub const DEFAULT_MLX_BASE_URL: &str = "http://localhost:8000/v1";

/// Reasoning effort level sent to OpenAI-compatible `/chat/completions` endpoints.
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

/// Optional CLI subcommands (e.g., `harness run <component>`).
#[derive(Debug, Clone, Subcommand)]
pub enum SubCommand {
    /// Run a project or global software-building component defined in `.harness/components.json` or `.harness/bin/`.
    Run(RunArgs),
}

/// Arguments for `harness run`.
#[derive(Debug, Clone, Args)]
pub struct RunArgs {
    /// List all discovered components and exit.
    #[arg(long, default_value_t = false)]
    pub list: bool,

    /// Bypass output filtering and print raw stdout/stderr.
    #[arg(long, default_value_t = false)]
    pub raw: bool,

    /// Name of the component to run (e.g., `test`, `lint`, `check`).
    pub name: Option<String>,

    /// Extra arguments forwarded to the component command (after `--`).
    #[arg(last = true)]
    pub extra_args: Vec<String>,
}

/// Interactive TUI AI agent harness equipped with `bash` and `execute_code` tools.
#[derive(Debug, Clone, Parser)]
#[command(name = "harness", version, about)]
pub struct Config {
    #[command(subcommand)]
    pub command: Option<SubCommand>,
    /// Use a local MLX/oMLX inference server (defaults to http://localhost:8000/v1 and auto-detects the loaded model from /v1/models).
    #[arg(long, default_value_t = false)]
    pub mlx: bool,

    /// API key for the OpenAI-compatible endpoint (not required for local MLX/Ollama servers).
    #[arg(long, env = "OPENAI_API_KEY")]
    pub api_key: Option<String>,

    /// Base URL for the OpenAI-compatible API (defaults to https://api.openai.com/v1, or http://localhost:8000/v1 with --mlx).
    #[arg(long, env = "OPENAI_BASE_URL")]
    pub base_url: Option<String>,

    /// Model name to use for chat completions (auto-detected from /v1/models when --mlx is set).
    #[arg(long, env = "OPENAI_MODEL")]
    pub model: Option<String>,

    /// Reasoning effort level for reasoning-capable models (none, minimal, low, medium, high).
    #[arg(long, env = "OPENAI_REASONING_EFFORT", value_enum)]
    pub reasoning_effort: Option<ReasoningEffort>,

    /// Working directory where `execute_code` commands run. Defaults to the current directory.
    #[arg(long)]
    pub workdir: Option<PathBuf>,

    /// Default command execution timeout in seconds.
    #[arg(long, default_value_t = 30)]
    pub timeout: u64,

    /// Maximum consecutive tool-call rounds per user turn.
    #[arg(long, default_value_t = 100)]
    pub max_turns: usize,

    /// Maximum bytes captured per stdout/stderr stream before head+tail truncation.
    #[arg(long, default_value_t = 32_768)]
    pub max_output_bytes: usize,

    /// Prompt for interactive confirmation before executing Python code.
    /// By default, code execution is auto-approved.
    #[arg(long, default_value_t = false)]
    pub confirm: bool,

    /// Disable SSE token streaming and wait for complete responses instead.
    #[arg(long, default_value_t = false)]
    pub no_stream: bool,

    /// Optional override for the agent's system prompt.
    #[arg(long)]
    pub system_prompt: Option<String>,

    /// Read `AGENTS.md` from the working directory and append it to the system prompt.
    /// Enabled by default; use `--no-agents-md` to disable.
    #[arg(long, default_value_t = true)]
    pub agents_md: bool,

    /// Run a long-running autonomous goal headlessly (exits when complete, blocked, or max iterations reached).
    #[arg(long)]
    pub goal: Option<String>,

    /// Optional Python 3 verification snippet run via `execute_code` before accepting `<GOAL_COMPLETE>`.
    #[arg(long)]
    pub verify: Option<String>,

    /// Maximum outer iterations in Goal Mode (both CLI `--goal` and TUI `/goal`).
    #[arg(long, default_value_t = 30)]
    pub max_goal_iterations: usize,

    /// Compact conversation history once the context window nears this token budget (0 to disable).
    #[arg(long, default_value_t = 96_000)]
    pub compact_tokens: u64,

    /// Fallback: compact when message count reaches this threshold (0 to disable).
    /// Used when `--compact-tokens` is not set or when the context window is unknown.
    #[arg(long, default_value_t = 24)]
    pub compact_message_count: usize,

    /// Optional cumulative token budget; stops execution once total tokens reach this limit.
    #[arg(long)]
    pub max_tokens: Option<u64>,

    /// Resume the most recent saved session (preferring the current working directory).
    #[arg(short = 'c', long = "continue", default_value_t = false)]
    pub continue_session: bool,

    /// Resume a specific saved session by ID (or unambiguous ID prefix).
    #[arg(long)]
    pub resume: Option<String>,

    /// List saved sessions from ~/.harness/sessions and exit.
    #[arg(long, default_value_t = false)]
    pub sessions: bool,

    /// TUI theme. All themes use 16-color ANSI — no true-color/256-color.
    #[arg(long, env = "HARNESS_THEME", value_enum, default_value = "ansi")]
    pub theme: crate::theme::Theme,

    /// Rename a session to a new title (headless).
    /// Expects the form `<id_or_prefix> <new_title>`.
    #[arg(long)]
    pub rename: Option<String>,

    /// Enable verbose debug logging to a file (defaults to ~/.harness/logs/debug-<ts>-<pid>.log).
    #[arg(long, env = "HARNESS_DEBUG", default_value_t = false)]
    pub debug: bool,

    /// Custom path for the debug log file (implies --debug).
    #[arg(long, env = "HARNESS_DEBUG_LOG")]
    pub debug_log: Option<PathBuf>,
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

    pub fn auto_approve(&self) -> bool {
        !self.confirm
    }

    pub fn streaming_enabled(&self) -> bool {
        !self.no_stream
    }

    /// Returns the debug log path if `--debug` or `--debug-log` was set.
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
        let workdir = self.resolved_workdir();
        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;
        let mut prompt = format!(
            "You are a capable, concise AI coding assistant running inside a terminal harness.\n\
             Environment: OS={os}, ARCH={arch}, working_directory={workdir}.\n\
             You have TWO tools:\n\
             1. `bash` — for files, git, searching, builds, tests, and managing processes.\n\
             2. `execute_code` — a persistent stateful Python 3 REPL (variables and imports survive across calls) for computation, data processing, structured transforms, and everything else.\n\
             Prefer `bash` for shell/filesystem/process tasks and `execute_code` for Python logic and data work. Chain and batch related commands together (e.g., using `&&`, `;`, or pipes) within a single `bash` tool call whenever possible, rather than issuing separate tool calls for each step. Never remove or override uncommitted work; stop and ask the user first. Do not add comments to code unless the user requests them. Summarize results clearly for the user. All output using ASD-STE100. Prefer glanceable lists instead of long sentences.",
            workdir = workdir.display()
        );

        // Append AGENTS.md contents if available and not disabled
        if self.agents_md {
            let agents_md_path = workdir.join("AGENTS.md");
            if let Ok(agents_md) = std::fs::read_to_string(&agents_md_path) {
                let trimmed = agents_md.trim();
                if !trimmed.is_empty() {
                    prompt.push_str(&format!("\n\n# AGENTS.md\n{trimmed}"));
                }
            }
        }

        // Append discovered project/global components summary if any are configured
        let components = crate::components::ComponentRegistry::load(&workdir);
        if let Some(section) = components.format_prompt_section() {
            prompt.push_str(&format!("\n\n{section}"));
        }

        prompt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let tmpdir = std::env::temp_dir().join("harness_test_agents_md");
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
        let tmpdir = std::env::temp_dir().join("harness_test_no_agents_md");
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
            api_key: None,
            base_url: Some("http://localhost:8080/v1".to_string()),
            model: Some("test-model".to_string()),
            reasoning_effort: None,
            workdir: Some(tmpdir.clone()),
            timeout: 30,
            max_turns: 100,
            max_output_bytes: 32_768,
            confirm: false,
            no_stream: false,
            system_prompt: None,
            agents_md: false,
            goal: None,
            verify: None,
            max_goal_iterations: 30,
            compact_tokens: 96_000,
            compact_message_count: 24,
            max_tokens: None,
            continue_session: false,
            resume: None,
            sessions: false,
            theme: crate::theme::Theme::Ansi,
            rename: None,
            debug: false,
            debug_log: None,
        };
        let prompt = cfg.resolved_system_prompt();
        assert!(!prompt.contains("# Rules"));
        assert!(!prompt.contains("Be concise"));
        std::fs::remove_dir_all(&tmpdir).unwrap();
    }

    #[test]
    fn missing_agents_md_does_not_error() {
        let tmpdir = std::env::temp_dir().join("harness_test_missing_agents_md");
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
}
