//! Key handling while renaming a session title in the input box.

use super::ActiveTask;
use super::{reduce_cursor_edit, reduce_plain_edit};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;

use harness_agent::agent::{AgentEvent, AgentHandle};

use harness_agent::session::TranscriptItem;

use crate::state::{ToastLevel, UiState};

pub(super) async fn handle_rename_keys(
    app: &mut UiState,
    key: KeyEvent,
    agent: &AgentHandle,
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
                                app.session.set_manual_title(new_title.clone());
                                app.session_dirty = true;
                            }
                            if active_task.is_none() {
                                let snapshot = agent.snapshot();
                                app.persist_session(snapshot.log);
                            }
                            app.refresh_recent_sessions();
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
            KeyCode::Backspace => {
                reduce_plain_edit(app, key);
            }
            KeyCode::Delete => {
                reduce_plain_edit(app, key);
            }
            KeyCode::Left => {
                reduce_cursor_edit(app, key);
            }
            KeyCode::Right => {
                reduce_cursor_edit(app, key);
            }
            KeyCode::Home => {
                reduce_cursor_edit(app, key);
            }
            KeyCode::End => {
                reduce_cursor_edit(app, key);
            }
            KeyCode::Char(_)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                reduce_plain_edit(app, key);
            }
            _ => {}
        }
        return true;
    }
    false
}
