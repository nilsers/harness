use super::events::ActiveTask;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

use crate::ui::format_compact_tokens;
use harness_core::agent::{Agent, AgentEvent, ModelSwitchOutcome};
use harness_core::llm::LlmClient;
use harness_core::model_limits::{MAX_PLAUSIBLE_CONTEXT_WINDOW, MIN_CONTEXT_WINDOW};
use harness_core::session::TranscriptItem;

use super::state::{App, ToastLevel};

mod agent_cmds;
pub(crate) mod code_cmds;
pub(crate) mod misc_cmds;
mod session_cmds;

use agent_cmds::*;
use code_cmds::*;
use misc_cmds::*;
use session_cmds::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommandSpec {
    pub name: &'static str,
    pub args: &'static str,
    pub description: &'static str,
    pub takes_args: bool,
}

pub const SLASH_COMMANDS: &[SlashCommandSpec] = &[
    SlashCommandSpec {
        name: "/plan",
        args: "[on|off|<task>]",
        description: "Enter/exit Plan Mode (read-only research)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/execute",
        args: "[notes]",
        description: "Exit Plan Mode and implement the plan",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/goal",
        args: "<objective>",
        description: "Run autonomous goal mode",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/model",
        args: "[name]",
        description: "Select or switch the active LLM model",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/context",
        args: "[<tokens>|auto]",
        description: "Inspect or override the active model's context window",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/effort",
        args: "[default|none|minimal|low|medium|high]",
        description: "Select or set reasoning effort level",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/resume",
        args: "[id]",
        description: "List and resume saved sessions",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/sessions",
        args: "",
        description: "Toggle recent sessions sidebar (Ctrl+S)",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/new",
        args: "",
        description: "Start a new session (preserves prior session tasks)",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/rename",
        args: "<title>",
        description: "Rename current session",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/clear",
        args: "",
        description: "Clear conversation history and delete current session tasks",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/compact",
        args: "",
        description: "Compact conversation history",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/copy",
        args: "[code|tool|all]",
        description: "Copy output or code block to clipboard",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/auto",
        args: "",
        description: "Toggle auto-approve (Ctrl+A)",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/yolo",
        args: "[on|off]",
        description: "Enable or disable YOLO mode (no guardrails)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/jobs",
        args: "[list|log <id>|kill <id>]",
        description: "List, inspect logs, or kill background jobs",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/debug",
        args: "[on|off|status|<path>]",
        description: "Toggle verbose debug logging (~/.harness/logs/)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/stats",
        args: "",
        description: "Show message count and token usage",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/upgrade",
        args: "[--install]",
        description: "Check for newer versions (--install to auto-apply)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/mcp",
        args: "[list | login|logout|trust|untrust <name> | callback <url> | cancel]",
        description: "List MCP servers, sign in/out, or manage trust",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/help",
        args: "",
        description: "Show available commands",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/history",
        args: "[count]",
        description: "Show recent input history",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/skills",
        args: "[<name> [prompt]]",
        description: "Browse, inspect, or invoke user & project skills",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/vim",
        args: "[on|off]",
        description: "Toggle vim-style editing and navigation",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/icons",
        args: "[nerd|unicode]",
        description: "Inspect or switch Markdown icon set (nerd or unicode)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/theme",
        args: "[auto|ansi|dark|light]",
        description: "Inspect or switch color theme (auto, ansi, dark, or light)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/notify",
        args: "[bell|system|off]",
        description: "Set turn-completion notification mode",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/undo",
        args: "[turns]",
        description: "Restore files changed by the last N turns",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/diff",
        args: "[turns] [path]",
        description: "Show changes since the last checkpoint (or N turns ago)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/code",
        args: "[status|map|outline|show|search|def|refs|impls|check|index|auto on|off]",
        description: "Code intelligence: outlines, search, refs, index, auto-index",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/tasks",
        args: "[on|off|show|hide|clear|path]",
        description: "Inspect, toggle, clear, or locate session task tracking",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/image",
        args: "[paste|<path>|list|rm <n>|clear]",
        description: "Attach, inspect, or remove pending image attachments",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/paste",
        args: "",
        description: "Attach an image from the system clipboard (Ctrl+V)",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/quit",
        args: "",
        description: "Quit harness",
        takes_args: false,
    },
];

pub fn matching_slash_commands(input: &str) -> Vec<&'static SlashCommandSpec> {
    if !input.starts_with('/') || input.contains(' ') || input.contains('\n') {
        return Vec::new();
    }
    let needle = input.to_ascii_lowercase();
    SLASH_COMMANDS
        .iter()
        .filter(|spec| spec.name.starts_with(&needle))
        .collect()
}

pub(super) async fn handle_slash_command<C: LlmClient + 'static>(
    app: &mut App,
    rest: &str,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) {
    let (cmd, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    let cmd = cmd.to_lowercase();

    match cmd.as_str() {
        "/sessions" => {
            sessions_cmd(app);
        }
        "/copy" => {
            copy_cmd(app, rest);
        }
        "/resume" => {
            resume_cmd(app, agent, active_task, rest).await;
        }
        "/new" => {
            new_cmd(app, agent, active_task).await;
        }
        "/rename" => {
            rename_cmd(app, agent, active_task, rest).await;
        }
        "/clear" => {
            clear_cmd(app, agent, active_task).await;
        }
        "/history" => {
            history_cmd(app, rest);
        }
        "/plan" => {
            plan_cmd(app, agent, event_tx, active_task, rest).await;
        }
        "/execute" | "/exec" => {
            execute_cmd(app, agent, event_tx, active_task, rest).await;
        }
        "/goal" => {
            goal_cmd(app, agent, event_tx, active_task, rest).await;
        }
        "/model" => {
            model_cmd(app, agent, active_task, rest).await;
        }
        "/context" => {
            context_cmd(app, agent, active_task, rest).await;
        }
        "/effort" => {
            effort_cmd(app, agent, active_task, rest).await;
        }
        "/compact" => {
            compact_cmd(app, agent, event_tx, active_task).await;
        }
        "/stats" => {
            stats_cmd(app, agent, active_task).await;
        }
        "/upgrade" => {
            upgrade_cmd(app, event_tx, active_task, rest).await;
        }
        "/skills" | "/skill" => {
            skills_cmd(app, agent, event_tx, active_task, rest).await;
        }
        "/mcp" => {
            mcp_cmd(app, rest, event_tx).await;
        }
        "/help" => {
            help_cmd(app);
        }
        "/debug" => {
            debug_cmd(app, rest);
        }
        "/vim" => {
            vim_cmd(app, rest);
        }
        "/icons" => {
            icons_cmd(app, rest);
        }
        "/theme" => {
            theme_cmd(app, rest);
        }
        "/auto" => {
            auto_cmd(app);
        }
        "/yolo" => {
            yolo_cmd(app, rest);
        }
        "/jobs" => {
            jobs_cmd(app, rest).await;
        }
        "/notify" => {
            notify_cmd(app, rest);
        }
        "/undo" => {
            undo_cmd(app, rest);
        }
        "/diff" => {
            diff_cmd(app, rest);
        }
        "/code" => {
            code_cmd(app, rest, event_tx).await;
        }
        "/tasks" => {
            tasks_cmd(app, agent, active_task, rest).await;
        }
        "/image" | "/attach" => {
            image_cmd(app, rest);
        }
        "/paste" => {
            image_cmd(app, "paste");
        }
        "/quit" | "/exit" => {
            quit_cmd(app);
        }
        other => {
            app.push_transcript(TranscriptItem::Error(format!(
                "Unknown command '{other}'. Type /help for available commands."
            )));
            app.scroll_to_bottom();
        }
    }
}

pub(super) fn apply_model_switch_to_app(app: &mut App, model: &str, outcome: ModelSwitchOutcome) {
    app.model = model.to_string();
    app.session.model = model.to_string();
    app.session_dirty = true;
    app.apply_budgets(outcome.budgets);
    app.context_tokens = outcome.context_tokens;
    app.persist_model_pref(model);

    let win = format_compact_tokens(outcome.budgets.context_window);
    if outcome.exceeds_compact_threshold {
        let cur = format_compact_tokens(outcome.context_tokens);
        let cmp = format_compact_tokens(outcome.budgets.compact_tokens);
        app.show_toast(
            format!("Model: {model} ({win} ctx) — history ({cur}) > {cmp}, will compact next turn"),
            ToastLevel::Warning,
        );
    } else {
        app.show_toast(format!("Model: {model} ({win} ctx)"), ToastLevel::Success);
    }
}

pub(super) fn parse_context_tokens_arg(raw: &str) -> Result<u64, String> {
    let cleaned = raw.trim().replace(['_', ','], "").to_ascii_lowercase();
    let parsed = if let Some(num) = cleaned.strip_suffix('k') {
        num.parse::<u64>().ok().and_then(|n| n.checked_mul(1_024))
    } else if let Some(num) = cleaned.strip_suffix('m') {
        num.parse::<u64>()
            .ok()
            .and_then(|n| n.checked_mul(1_048_576))
    } else {
        cleaned.parse::<u64>().ok()
    };

    match parsed {
        Some(n) if (MIN_CONTEXT_WINDOW..=MAX_PLAUSIBLE_CONTEXT_WINDOW).contains(&n) => Ok(n),
        Some(n) => Err(format!(
            "Context window {n} is out of range (expected {MIN_CONTEXT_WINDOW}..={MAX_PLAUSIBLE_CONTEXT_WINDOW} tokens)."
        )),
        None => Err(format!(
            "Invalid context window '{raw}'. Expected a token count (e.g. 32768, 32k, 128k, 1m) or 'auto'."
        )),
    }
}

#[cfg(test)]
pub(super) async fn skills_cmd_for_test(
    app: &mut App,
    agent: &Arc<Mutex<Agent<crate::tui::tests::MockLlmClient>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    agent_cmds::skills_cmd(app, agent, event_tx, active_task, rest).await;
}
