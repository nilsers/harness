//! Ctrl+C / Esc-Esc cancel: signal cooperative cancellation for the active turn.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use harness_agent::agent::AgentEvent;

use super::ActiveTask;
use crate::state::{AgentStatus, App, ToastLevel};

pub const ESC_DOUBLE_PRESS_WINDOW: Duration = Duration::from_millis(800);

pub(super) fn handle_cancel_key(
    app: &mut App,
    key: KeyEvent,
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
        && !matches!(app.vim_mode, Some(crate::state::VimMode::Normal));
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
        match task {
            ActiveTask::Turn { .. } => {
                app.flush_streaming();
                let _ = event_tx.send(AgentEvent::AssistantMessageDone);
                // Keep Turn slot occupied until the actor finishes unwinding and emits TurnFinished.
                *active_task = Some(task);
            }
            ActiveTask::Background { .. } => {
                app.clear_live_tool_output();
            }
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
