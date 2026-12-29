use std::ffi::OsString;
use std::path::PathBuf;

use crate::agent::ExecutionMode;
use crate::config::{
    Config, ReasoningEffort, DEFAULT_MLX_BASE_URL, DEFAULT_OPENAI_BASE_URL, DEFAULT_TIMEOUT_SECS,
};
use crate::debug_log;
use crate::theme::Theme;
use crate::tool::ToolRoute;

const HERDR_COMMAND_NAME: &str = "harness";
pub(crate) const MAX_RESUME_ARGS: usize = 64;
pub(crate) const MAX_RESUME_BYTES: usize = 8 * 1024;
pub(crate) const MAX_MESSAGE_CHARS: usize = 160;

pub struct HerdrEnv {
    pub pane_id: String,
    pub bin_path: PathBuf,
}

impl HerdrEnv {
    pub fn from_env() -> Option<Self> {
        Self::from_lookup(|key| std::env::var_os(key))
    }

    pub fn from_lookup<F>(mut get: F) -> Option<Self>
    where
        F: FnMut(&str) -> Option<OsString>,
    {
        if get("HERDR_ENV")?.to_str()? != "1" {
            return None;
        }
        let pane_id = get("HERDR_PANE_ID")?.into_string().ok()?;
        let bin_path = get("HERDR_BIN_PATH")?;
        let socket_path = get("HERDR_SOCKET_PATH")?;
        if pane_id.trim().is_empty() || bin_path.is_empty() || socket_path.is_empty() {
            return None;
        }
        Some(Self {
            pane_id,
            bin_path: PathBuf::from(bin_path),
        })
    }

    #[cfg(test)]
    pub fn from_parts(pane_id: String, bin_path: PathBuf) -> Self {
        Self { pane_id, bin_path }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HerdrState {
    Idle,
    Working,
    Blocked { message: Option<String> },
}

impl HerdrState {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked { .. } => "blocked",
        }
    }

    pub(crate) fn message(&self) -> Option<&str> {
        match self {
            Self::Blocked { message } => message.as_deref().filter(|m| !m.is_empty()),
            Self::Idle | Self::Working => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HerdrSessionInfo {
    pub session_id: Option<String>,
    pub resume_argv: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HerdrSnapshot {
    pub state: HerdrState,
    pub session: HerdrSessionInfo,
}

impl HerdrSnapshot {
    pub fn state_only(state: HerdrState) -> Self {
        Self {
            state,
            session: HerdrSessionInfo::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HerdrResumeDefaults {
    pub static_args: Vec<String>,
}

impl HerdrResumeDefaults {
    pub fn from_config(config: &Config) -> Self {
        let mut args = Vec::new();
        if let Some(ref workdir) = config.workdir {
            if let Some(s) = workdir.to_str() {
                if !s.is_empty() {
                    args.push("--workdir".to_string());
                    args.push(s.to_string());
                }
            }
        }
        if config.timeout != DEFAULT_TIMEOUT_SECS {
            args.push("--timeout".to_string());
            args.push(config.timeout.to_string());
        }
        if let Some(limit) = config
            .max_turns
            .filter(|v| *v != crate::config::DEFAULT_MAX_TURNS)
        {
            args.push("--max-turns".to_string());
            args.push(limit.to_string());
        }
        if let Some(bytes) = config.max_output_bytes {
            args.push("--max-output-bytes".to_string());
            args.push(bytes.to_string());
        }
        if config.no_stream {
            args.push("--no-stream".to_string());
        }
        if let Some(limit) = config.max_goal_iterations_limit() {
            if limit.get() != 30 {
                args.push("--max-goal-iterations".to_string());
                args.push(limit.to_string());
            }
        }
        if let Some(cw) = config.context_window {
            args.push("--context-window".to_string());
            args.push(cw.to_string());
        }
        if let Some(ct) = config.compact_tokens {
            args.push("--compact-tokens".to_string());
            args.push(ct.to_string());
        }
        if config.compact_message_count != 24 {
            args.push("--compact-message-count".to_string());
            args.push(config.compact_message_count.to_string());
        }
        if let Some(mt) = config.max_tokens {
            args.push("--max-tokens".to_string());
            args.push(mt.to_string());
        }
        if config.theme != Theme::Ansi {
            args.push("--theme".to_string());
            args.push(config.theme.as_str().to_string());
        }
        if config.no_update_check {
            args.push("--no-update-check".to_string());
        }
        if config.no_tasks {
            args.push("--no-tasks".to_string());
        }
        if config.no_decisions {
            args.push("--no-decisions".to_string());
        }
        Self { static_args: args }
    }
}

pub struct ResumeContext<'a> {
    pub session_id: Option<&'a str>,
    pub model: &'a str,
    pub is_mlx: bool,
    pub base_url: &'a str,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub effective_mode: ExecutionMode,
    pub defaults: &'a HerdrResumeDefaults,
}

pub fn build_resume_argv(ctx: &ResumeContext<'_>) -> Vec<String> {
    let mut argv = vec![HERDR_COMMAND_NAME.to_string()];
    if let Some(id) = ctx.session_id.filter(|id| !id.is_empty()) {
        argv.push("--resume".to_string());
        argv.push(id.to_string());
    }
    if ctx.is_mlx {
        argv.push("--mlx".to_string());
    }
    let default_url = if ctx.is_mlx {
        DEFAULT_MLX_BASE_URL
    } else {
        DEFAULT_OPENAI_BASE_URL
    };
    if !ctx.base_url.is_empty() && ctx.base_url != default_url {
        argv.push("--base-url".to_string());
        argv.push(ctx.base_url.to_string());
    }
    if !ctx.model.is_empty() {
        argv.push("--model".to_string());
        argv.push(ctx.model.to_string());
    }
    if let Some(effort) = ctx.reasoning_effort {
        argv.push("--reasoning-effort".to_string());
        argv.push(effort.as_str().to_string());
    }
    if ctx.effective_mode == ExecutionMode::Confirm {
        argv.push("--confirm".to_string());
    }
    argv.extend(ctx.defaults.static_args.iter().cloned());
    if is_valid_resume_argv(&argv) {
        argv
    } else {
        debug_log::log(
            "herdr",
            "Skipping resume_argv that failed Herdr validation rules",
        );
        Vec::new()
    }
}

pub fn is_valid_resume_argv(argv: &[String]) -> bool {
    let Some(first) = argv.first() else {
        return false;
    };
    if first.is_empty() || first.contains('/') || first.contains('\\') {
        return false;
    }
    if argv.len() > MAX_RESUME_ARGS {
        return false;
    }
    let mut total_bytes = 0usize;
    for arg in argv {
        total_bytes = total_bytes.saturating_add(arg.len());
        if total_bytes > MAX_RESUME_BYTES {
            return false;
        }
        if arg.chars().any(|c| c == '\'' || c.is_control()) {
            return false;
        }
    }
    true
}

pub fn format_approval_message(kind: ToolRoute, command: &str) -> String {
    let first_line = command
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let cleaned: String = first_line
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return format!("Approval required for {}", kind.display_name());
    }
    let prefix = format!("Approval required for {}: ", kind.display_name());
    let budget = MAX_MESSAGE_CHARS.saturating_sub(prefix.chars().count());
    let snippet = if trimmed.chars().count() > budget {
        let mut s: String = trimmed.chars().take(budget.saturating_sub(1)).collect();
        s.push('…');
        s
    } else {
        trimmed.to_string()
    };
    format!("{prefix}{snippet}")
}
