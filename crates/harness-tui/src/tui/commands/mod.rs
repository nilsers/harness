use super::events::ActiveTask;
use tokio::sync::mpsc;

use crate::ui::format_compact_tokens;
use harness_agent::agent::{AgentEvent, AgentHandle, ModelSwitchOutcome};
use harness_agent::model_limits::{MAX_PLAUSIBLE_CONTEXT_WINDOW, MIN_CONTEXT_WINDOW};
use harness_agent::session::TranscriptItem;

use crate::state::{ToastLevel, UiState};

mod agent_cmds;
pub(crate) mod misc_cmds;
mod session_cmds;

use agent_cmds::*;
pub(super) use agent_cmds::{fetch_models_for_provider, open_provider_picker};
use misc_cmds::*;
use session_cmds::*;

pub use crate::slash_commands::{matching_slash_commands, SLASH_COMMANDS};

pub(super) async fn handle_slash_command(
    app: &mut UiState,
    rest: &str,
    agent: &AgentHandle,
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
            undo_cmd(app, active_task, rest).await;
        }
        "/diff" => {
            diff_cmd(app, rest);
        }
        "/tasks" => {
            tasks_cmd(app, agent, active_task, rest).await;
        }
        "/decisions" => {
            decisions_cmd(app, agent, active_task, rest).await;
        }
        "/image" | "/attach" => {
            image_cmd(app, rest);
        }
        "/paste" => {
            image_cmd(app, "paste");
        }
        "/mouse" => {
            mouse_cmd(app, rest);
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

pub(super) fn apply_model_switch_to_app(
    app: &mut UiState,
    model: &str,
    outcome: ModelSwitchOutcome,
) {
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
    app: &mut UiState,
    agent: &AgentHandle,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    agent_cmds::skills_cmd(app, agent, event_tx, active_task, rest).await;
}
