//! Main input-area key handling: chords, editing keys, history navigation.

use super::ActiveTask;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;

use harness_agent::agent::{AgentEvent, AgentHandle};

use super::super::clipboard::CopyTarget;
use super::modals::latest_collapsible_item;
use super::{attach_from_clipboard, dispatch_user_prompt, dispatch_user_shell, refresh_mention};
use crate::state::{AgentStatus, App, InputState, QueuedPrompt, ScrollState, ToastLevel, VimMode};
use harness_agent::session::TranscriptItem;

fn reduce_plain_edit(app: &mut App, key: KeyEvent) -> bool {
    let mut state = InputState::new(app.input.clone());
    state.cursor = app.cursor;
    match key.code {
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            state.insert(c);
        }
        KeyCode::Backspace if !app.input.is_empty() => state.backspace(),
        KeyCode::Delete => state.delete(),
        KeyCode::Left => state.move_left(),
        KeyCode::Right => state.move_right(),
        _ => return false,
    }
    app.input = state.text;
    app.cursor = state.cursor;
    app.slash_selected = 0;
    app.mention_selected = 0;
    app.mention_dismissed = false;
    true
}

pub(super) async fn handle_main_key(
    app: &mut App,
    key: KeyEvent,
    agent: &AgentHandle,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) {
    match key.code {
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
            app.insert_char('\n');
        }
        KeyCode::Enter => {
            let input = std::mem::take(&mut app.input);
            let images = std::mem::take(&mut app.pending_images);
            app.history_draft = None;
            if input.trim().is_empty() && images.is_empty() {
                app.cursor = 0;
                return;
            }
            app.cursor = 0;
            app.slash_selected = 0;
            if let Some(rest) = input.trim().strip_prefix('!') {
                if !images.is_empty() {
                    app.pending_images = images;
                    app.show_toast(
                        "Images cannot be attached to !shell commands",
                        ToastLevel::Warning,
                    );
                    app.input = input;
                    app.cursor = app.input.chars().count();
                    return;
                }
                let command = rest.trim().to_string();
                if command.is_empty() {
                    return;
                }
                if app.mode == harness_agent::agent::ExecutionMode::Plan {
                    app.show_toast(
                        "Shell commands are blocked in Plan Mode",
                        ToastLevel::Warning,
                    );
                    app.push_transcript(TranscriptItem::System(
                        "Shell command blocked in Plan Mode".to_string(),
                    ));
                    return;
                }
                if active_task.is_some() || !matches!(app.status, AgentStatus::Idle) {
                    app.show_toast("Wait for the current task to finish", ToastLevel::Warning);
                    return;
                }
                dispatch_user_shell(app, command, agent, event_tx, active_task).await;
                return;
            }
            if active_task.is_some() || !matches!(app.status, AgentStatus::Idle) {
                app.queued_messages.push_back(QueuedPrompt {
                    text: input,
                    images,
                });
                return;
            }
            dispatch_user_prompt(app, input, images, agent, event_tx, active_task);
        }
        KeyCode::Esc if app.vim_mode == Some(VimMode::Insert) => {
            app.vim_mode = Some(VimMode::Normal);
        }
        KeyCode::Esc => {
            app.last_esc_at = None;
            if app.input.is_empty() {
                if let Some(queued) = app.queued_messages.pop_back() {
                    app.cursor = queued.text.chars().count();
                    app.input = queued.text;
                    app.pending_images = queued.images;
                }
            }
        }
        KeyCode::BackTab => {
            app.toggle_plan_mode();
        }
        KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
            app.toggle_auto_approve();
        }
        KeyCode::Char('d') if key.modifiers == KeyModifiers::CONTROL => {
            app.should_quit = true;
        }
        KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => {
            app.expand_details = !app.expand_details;
            app.expanded_items.clear();
            let label = if app.expand_details {
                "Expanded all thoughts & tool outputs"
            } else {
                "Collapsed thoughts & long tool outputs"
            };
            app.show_toast(label, ToastLevel::Info);
        }
        KeyCode::Char('o') if key.modifiers == KeyModifiers::CONTROL => {
            if let Some(idx) = latest_collapsible_item(&app.transcript) {
                app.toggle_item_expanded(idx);
            } else {
                app.show_toast("No collapsible block in transcript", ToastLevel::Info);
            }
        }
        KeyCode::Char('f') if key.modifiers == KeyModifiers::CONTROL => {
            app.selection = None;
            app.search.active = true;
        }
        KeyCode::Char('p') if key.modifiers == KeyModifiers::CONTROL => {
            app.show_system_prompt_modal = !app.show_system_prompt_modal;
            app.system_prompt_scroll = 0;
        }
        KeyCode::Char('?')
            if (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
                && app.input.is_empty() =>
        {
            app.show_help_modal = true;
            app.help_scroll = 0;
        }

        KeyCode::Char('s') if key.modifiers == KeyModifiers::CONTROL => {
            app.toggle_session_sidebar();
        }
        KeyCode::Char('t') if key.modifiers == KeyModifiers::CONTROL => {
            if !app.tasks_enabled {
                app.show_toast("Task tracking is disabled (/tasks on)", ToastLevel::Info);
            } else if app.tasks.is_empty() {
                app.show_toast("No tasks in this session yet", ToastLevel::Info);
            } else {
                app.show_tasks_drawer = !app.show_tasks_drawer;
            }
        }
        KeyCode::Char('y') if key.modifiers == KeyModifiers::CONTROL => {
            if let Some(sel) = app.selection.filter(|s| s.anchor != s.focus) {
                let text = app.extract_selection_text(sel);
                app.selection = None;
                app.copy_text_with_label("selection", text);
            } else {
                app.copy_output(CopyTarget::All);
            }
        }
        KeyCode::Char('v') if key.modifiers == KeyModifiers::CONTROL => {
            attach_from_clipboard(app);
        }
        KeyCode::Char('w') if key.modifiers == KeyModifiers::CONTROL => {
            app.delete_word_back();
        }
        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
            app.kill_to_start();
        }
        KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL => {
            app.kill_to_end();
        }
        KeyCode::Char('b') if key.modifiers == KeyModifiers::ALT => {
            app.move_word_left();
        }
        KeyCode::Char('f') if key.modifiers == KeyModifiers::ALT => {
            app.move_word_right();
        }
        KeyCode::Char(c) if key.modifiers == KeyModifiers::CONTROL && c == 'j' => {
            app.insert_char('\n');
        }
        KeyCode::Char(_) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            reduce_plain_edit(app, key);
        }
        KeyCode::Backspace => {
            if app.input.is_empty() && !app.pending_images.is_empty() {
                if let Some(removed) = app.pending_images.pop() {
                    app.show_toast(format!("Removed {}", removed.label), ToastLevel::Info);
                }
            } else {
                reduce_plain_edit(app, key);
            }
        }
        KeyCode::Delete => {
            reduce_plain_edit(app, key);
        }
        KeyCode::Left if key.modifiers.contains(KeyModifiers::ALT) => {
            app.move_word_left();
        }
        KeyCode::Right if key.modifiers.contains(KeyModifiers::ALT) => {
            app.move_word_right();
        }
        KeyCode::Left => {
            reduce_plain_edit(app, key);
        }
        KeyCode::Right => {
            reduce_plain_edit(app, key);
        }
        KeyCode::Home if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.scroll_to_top();
        }
        KeyCode::End if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.scroll_to_bottom();
        }
        KeyCode::Home => {
            if app.input.is_empty() && app.max_scroll > 0 {
                app.scroll_to_top();
            } else {
                app.cursor = 0;
            }
        }
        KeyCode::End => {
            if app.input.is_empty() && matches!(app.scroll_state, ScrollState::Manual(_)) {
                app.scroll_to_bottom();
            } else {
                app.cursor = app.input.chars().count();
            }
        }
        KeyCode::PageUp => {
            let step = app.half_page_lines();
            app.scroll_up(step);
        }
        KeyCode::PageDown => {
            let step = app.half_page_lines();
            app.scroll_down(step);
        }
        KeyCode::Up => {
            if app.move_cursor_vertical(-1) {
                return;
            }
            if let Some(idx) = app.history_idx {
                if idx > 0 {
                    app.history_idx = Some(idx - 1);
                    app.input = app.history[idx - 1].clone();
                    app.cursor = app.input.chars().count();
                }
            } else if !app.history.is_empty() {
                app.history_draft = Some(app.input.clone());
                let last = app.history.len() - 1;
                app.history_idx = Some(last);
                app.input = app.history[last].clone();
                app.cursor = app.input.chars().count();
            }
        }
        KeyCode::Down => {
            if app.move_cursor_vertical(1) {
                return;
            }
            if let Some(idx) = app.history_idx {
                if idx + 1 < app.history.len() {
                    app.history_idx = Some(idx + 1);
                    app.input = app.history[idx + 1].clone();
                    app.cursor = app.input.chars().count();
                } else {
                    app.history_idx = None;
                    app.input = app.history_draft.take().unwrap_or_default();
                    app.cursor = app.input.chars().count();
                }
            }
        }
        _ => {}
    }
    refresh_mention(app);
}
