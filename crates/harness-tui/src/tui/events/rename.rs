//! Key handling while renaming a session title in the input box.

use super::ActiveTask;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

use harness_core::agent::{Agent, AgentEvent};
use harness_core::llm::LlmClient;

use harness_core::session::TranscriptItem;

use super::super::state::{App, ToastLevel};

pub(super) async fn handle_rename_keys<C: LlmClient + 'static>(
    app: &mut App,
    key: KeyEvent,
    agent: &Arc<Mutex<Agent<C>>>,
    _event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) -> bool {
    if let Some(session_id) = app.rename_mode.clone() {
        match key.code {
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.insert_char('\n');
            }
            KeyCode::Enter => {
                let new_title = app.input.trim().to_string();
                if new_title.is_empty() {
                    app.push_transcript(TranscriptItem::Error(
                        "Title cannot be empty.".to_string(),
                    ));
                } else if let Some(ref store) = app.session_store {
                    match store.rename(&session_id, &new_title) {
                        Ok(()) => {
                            if app.session.id == session_id {
                                app.session.title = new_title.clone();
                            }
                            if active_task.is_none() {
                                let snapshot = agent.lock().await.messages().to_vec();
                                app.persist_session(snapshot);
                            } else {
                                app.refresh_recent_sessions();
                            }
                            app.show_toast(
                                format!("Renamed session to \"{new_title}\""),
                                ToastLevel::Success,
                            );
                        }
                        Err(err) => {
                            app.push_transcript(TranscriptItem::Error(err.to_string()));
                        }
                    }
                } else {
                    app.push_transcript(TranscriptItem::Error(
                        "Session storage is unavailable.".to_string(),
                    ));
                }
                app.rename_mode = None;
                app.input.clear();
                app.cursor = 0;
                app.scroll_to_bottom();
            }
            KeyCode::Esc => {
                app.rename_mode = None;
                app.input.clear();
                app.cursor = 0;
            }
            KeyCode::Backspace => app.backspace(),
            KeyCode::Delete => app.delete_char(),
            KeyCode::Left => app.cursor = app.cursor.saturating_sub(1),
            KeyCode::Right => app.cursor = (app.cursor + 1).min(app.input.chars().count()),
            KeyCode::Home => app.cursor = 0,
            KeyCode::End => app.cursor = app.input.chars().count(),
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                app.insert_char(c);
            }
            _ => {}
        }
        return true;
    }
    false
}
