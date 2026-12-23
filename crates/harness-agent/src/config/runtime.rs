use std::num::NonZeroUsize;
use std::path::PathBuf;

use harness_providers::ReasoningEffort;

use super::{DEFAULT_MLX_BASE_URL, DEFAULT_OPENAI_BASE_URL};

#[derive(Debug, Clone)]
pub struct Config {
    pub mlx: bool,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub images: Vec<PathBuf>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub workdir: Option<PathBuf>,
    pub no_code_intel: bool,
    pub no_tasks: bool,
    pub timeout: u64,
    pub scip_auto: bool,
    pub scip_auto_interval: u64,
    pub max_turns: Option<usize>,
    pub max_goal_iterations: usize,
    pub max_output_bytes: Option<usize>,
    pub confirm: bool,
    pub yolo: bool,
    pub no_stream: bool,
    pub system_prompt: Option<String>,
    pub agents_md: bool,
    pub global_agents_md: Option<std::path::PathBuf>,
    pub goal: Option<String>,
    pub verify: Option<String>,
    pub json: bool,
    pub context_window: Option<u64>,
    pub compact_tokens: Option<u64>,
    pub compact_message_count: usize,
    pub compact_tokens_models: Vec<String>,
    pub progress_updates: bool,
    pub max_tokens: Option<u64>,
    pub continue_session: bool,
    pub resume: Option<String>,
    pub sessions: bool,
    pub theme: crate::theme::Theme,
    pub icons: Option<crate::icons::IconMode>,
    pub rename: Option<String>,
    pub debug: bool,
    pub debug_log: Option<PathBuf>,
    pub no_update_check: bool,
    pub no_mouse: bool,
    pub mcp_config: Option<PathBuf>,
    pub mcp_servers: Option<String>,
    pub eager_mcp: bool,
    pub consolidate_tools: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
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
        crate::config::prompt::build_default_prompt(
            &self.resolved_workdir(),
            self.agents_md,
            self.global_agents_md.as_deref(),
            self.no_code_intel,
            None,
        )
    }
}
