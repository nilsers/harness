//! Ctrl+C cancel: abort the active turn and repair tool-call pairings.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;

use crate::agent::{Agent, AgentEvent};
use crate::llm::LlmClient;

use super::super::state::{AgentStatus, App, ToastLevel};

pub(super) async fn handle_cancel_key<C: LlmClient + 'static>(
    app: &mut App,
    key: KeyEvent,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<JoinHandle<()>>,
) {
    if key.modifiers == KeyModifiers::CONTROL
        && key.code == KeyCode::Char('c')
        && !app.has_blocking_modal()
        && app.session_sidebar.is_none()
        && app.rename_mode.is_none()
    {
        if let Some(handle) = active_task.take() {
            handle.abort();
            app.set_status(AgentStatus::Idle);
            app.tool_started_at = None;
            app.reasoning_started_at = None;
            app.stream_started_at = None;
            let agent_clone = Arc::clone(agent);
            let tx_clone = event_tx.clone();
            *active_task = Some(tokio::spawn(async move {
                let mut guard = agent_clone.lock().await;
                guard.repair_dangling_tool_calls();
                let _ = tx_clone.send(AgentEvent::AssistantMessageDone);
                let _ = tx_clone.send(AgentEvent::TurnFinished);
            }));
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
}
