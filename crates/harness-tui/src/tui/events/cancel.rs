//! Ctrl+C / Esc-Esc cancel: abort the active turn and repair tool-call pairings.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex};

use harness_core::agent::{Agent, AgentEvent};
use harness_core::llm::LlmClient;

use super::super::state::{AgentStatus, App, ToastLevel};
use super::ActiveTask;

pub const ESC_DOUBLE_PRESS_WINDOW: Duration = Duration::from_millis(800);

pub(super) async fn handle_cancel_key<C: LlmClient + 'static>(
    app: &mut App,
    key: KeyEvent,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) {
    let is_ctrl_c = key.modifiers == KeyModifiers::CONTROL
        && key.code == KeyCode::Char('c')
        && !app.has_blocking_modal()
        && app.session_sidebar.is_none()
        && app.rename_mode.is_none();
    let is_esc_cancel = key.modifiers == KeyModifiers::NONE
        && key.code == KeyCode::Esc
        && !app.has_blocking_modal()
        && app.session_sidebar.is_none()
        && app.rename_mode.is_none()
        && !matches!(app.vim_mode, Some(crate::tui::state::VimMode::Normal));
    if !is_ctrl_c && !is_esc_cancel {
        return;
    }

    if is_esc_cancel {
        let is_double = matches!(
            app.last_esc_at,
            Some(at) if at.elapsed() < ESC_DOUBLE_PRESS_WINDOW
        );
        if !is_double {
            app.last_esc_at = Some(Instant::now());
            if active_task.is_some()
                || matches!(
                    app.status,
                    AgentStatus::Thinking | AgentStatus::Streaming | AgentStatus::Executing(_, _)
                )
            {
                app.show_toast("Press Esc again to cancel", ToastLevel::Info);
            }
            return;
        }
        app.last_esc_at = None;
        if active_task.is_none() {
            return;
        }
    }

    if let Some(task) = active_task.take() {
        task.abort();
        app.set_status(AgentStatus::Idle);
        app.tool_started_at = None;
        app.reasoning_started_at = None;
        app.stream_started_at = None;
        if matches!(task, ActiveTask::Turn { .. }) {
            let agent_clone = Arc::clone(agent);
            let tx_clone = event_tx.clone();
            *active_task = Some(ActiveTask::Turn {
                handle: tokio::spawn(async move {
                    let mut guard = agent_clone.lock().await;
                    guard.repair_dangling_tool_calls();
                    let _ = tx_clone.send(AgentEvent::AssistantMessageDone);
                    let _ = tx_clone.send(AgentEvent::TurnFinished);
                }),
            });
        }
    } else if !app.input.is_empty() {
        app.input.clear();
        app.cursor = 0;
        app.history_idx = None;
        app.history_draft = None;
        app.slash_selected = 0;
        app.mention_selected = 0;
        app.mention_cache = None;
        app.show_toast("Cleared input (Ctrl+D to quit)", ToastLevel::Info);
    } else {
        app.show_toast("Press Ctrl+D to quit", ToastLevel::Info);
    }
}
