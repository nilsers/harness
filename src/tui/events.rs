use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;

use crate::agent::{Agent, AgentEvent, ApprovalDecision, ExecutionMode};
use crate::llm::LlmClient;
use crate::session::TranscriptItem;
use crate::tool::ToolKind;

use super::clipboard::CopyTarget;
use super::commands::{apply_model_switch_to_app, handle_slash_command, matching_slash_commands};
use super::state::{
    ActiveGoal, AgentStatus, App, MouseSelection, PendingApproval, ScrollState, ToastLevel,
    UpgradeSelection, UpgradeSelectionState,
};
use super::state::{SkillModalView, SkillSelection};

#[derive(Debug, Clone, PartialEq, Eq)]
enum SkillPickerAction {
    None,
    Reload,
    Select(String),
}

pub(super) fn dispatch_user_prompt<C: LlmClient + 'static>(
    app: &mut App,
    input: String,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<JoinHandle<()>>,
) {
    app.history.push(input.clone());
    app.history_idx = None;
    app.push_transcript(TranscriptItem::User(input.clone()));
    app.session.set_title_from_prompt_if_default(&input);
    app.session_dirty = true;
    app.scroll_to_bottom();
    app.set_status(AgentStatus::Thinking);

    let agent_clone = Arc::clone(agent);
    let tx_clone = event_tx.clone();
    let handle = tokio::spawn(async move {
        let mut guard = agent_clone.lock().await;
        guard.run_turn(&input, tx_clone).await;
    });
    *active_task = Some(handle);
}

pub(super) fn is_complete_slash_command(input: &str) -> bool {
    let mut parts = input.splitn(2, ' ');
    let name = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("");
    matching_slash_commands(name).iter().any(|spec| {
        if spec.takes_args {
            true
        } else {
            rest.is_empty()
        }
    })
}

pub(super) async fn handle_key_event<C: LlmClient + 'static>(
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
            let agent_clone = Arc::clone(agent);
            let tx_clone = event_tx.clone();
            *active_task = Some(tokio::spawn(async move {
                let mut guard = agent_clone.lock().await;
                guard.repair_dangling_tool_calls();
                let _ = tx_clone.send(AgentEvent::AssistantMessageDone);
                let _ = tx_clone.send(AgentEvent::TurnFinished);
            }));
        }
        return;
    }

    if app.pending_approval.is_some() {
        handle_approval_key(app, key);
        return;
    }

    if app.show_system_prompt_modal {
        handle_system_prompt_modal_key(app, key);
        return;
    }

    if app.upgrade_selection.is_some() {
        if handle_upgrade_selection_key(&mut app.upgrade_selection, key) {
            if app.upgrade_rx.is_some() || app.upgrade_pending {
                app.show_toast("Upgrade already in progress", ToastLevel::Warning);
            } else {
                app.push_transcript(TranscriptItem::System(
                    "Downloading and installing update…".to_string(),
                ));
                app.scroll_to_bottom();
                let (tx, rx) = tokio::sync::oneshot::channel();
                tokio::spawn(async move {
                    let result = crate::upgrade::run_upgrade(false, None, false).await;
                    let _ = tx.send(result);
                });
                app.upgrade_rx = Some(rx);
            }
        }
        return;
    }

    if app.effort_selection.is_some() {
        if let Some(chosen_effort) = handle_effort_picker_key(&mut app.effort_selection, key) {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return;
            }
            agent.lock().await.set_reasoning_effort(chosen_effort);
            app.reasoning_effort = chosen_effort;
            app.persist_effort_pref(chosen_effort);
            let label = chosen_effort.map(|e| e.as_str()).unwrap_or("default");
            app.show_toast(format!("Reasoning effort: {label}"), ToastLevel::Success);
        }
        return;
    }

    if app.model_selection.is_some() {
        if let Some(chosen_model) = handle_model_picker_key(&mut app.model_selection, key) {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return;
            }
            let outcome = agent.lock().await.set_model(chosen_model.clone());
            apply_model_switch_to_app(app, &chosen_model, outcome);
        }
        return;
    }

    if app.session_selection.is_some() {
        match handle_session_picker_key(&mut app.session_selection, key) {
            SessionPickerAction::Resume(id) => {
                if active_task.is_some() {
                    app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                } else {
                    load_selected_session(app, &id, agent).await;
                }
            }
            SessionPickerAction::Rename { id, current_title } => {
                app.rename_mode = Some(id);
                app.input = if current_title == "Untitled session" {
                    String::new()
                } else {
                    current_title
                };
                app.cursor = app.input.chars().count();
            }
            SessionPickerAction::Delete(id) => {
                delete_selected_session(app, &id, false);
                app.refresh_recent_sessions();
            }
            SessionPickerAction::None => {}
        }
        return;
    }

    if app.session_sidebar.is_some() {
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('s') {
            app.session_sidebar = None;
            return;
        }
        match handle_session_picker_key(&mut app.session_sidebar, key) {
            SessionPickerAction::Resume(id) => {
                if active_task.is_some() {
                    app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                } else {
                    load_selected_session(app, &id, agent).await;
                }
            }
            SessionPickerAction::Rename { id, current_title } => {
                app.rename_mode = Some(id);
                app.input = if current_title == "Untitled session" {
                    String::new()
                } else {
                    current_title
                };
                app.cursor = app.input.chars().count();
            }
            SessionPickerAction::Delete(id) => {
                delete_selected_session(app, &id, true);
                app.refresh_recent_sessions();
            }
            SessionPickerAction::None => {}
        }
        return;
    }

    if app.skill_selection.is_some() {
        let chosen = handle_skill_picker_key(&mut app.skill_selection, key);
        match chosen {
            SkillPickerAction::Reload => {
                let registry = crate::skills::SkillRegistry::load(&app.workdir);
                if let Some(ref mut sel) = app.skill_selection {
                    sel.skills = registry.into_vec();
                    sel.clamp_selection();
                }
                let count = app
                    .skill_selection
                    .as_ref()
                    .map(|s| s.skills.len())
                    .unwrap_or(0);
                app.show_toast(format!("Reloaded {count} skill(s)"), ToastLevel::Info);
            }
            SkillPickerAction::Select(name) => {
                app.skill_selection = None;
                app.input = format!("/skills {name} ");
                app.cursor = app.input.chars().count();
                app.slash_selected = 0;
                app.show_toast(
                    format!("Skill '{name}' — add instructions or press Enter to run"),
                    ToastLevel::Info,
                );
            }
            SkillPickerAction::None => {}
        }
        return;
    }

    if app.search.active {
        handle_search_key(app, key);
        return;
    }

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
        return;
    }

    let slash_matches = if app.rename_mode.is_none() {
        matching_slash_commands(&app.input)
    } else {
        Vec::new()
    };
    if !slash_matches.is_empty() {
        let clamped_idx = app.slash_selected.min(slash_matches.len() - 1);
        app.slash_selected = clamped_idx;
        match key.code {
            KeyCode::Tab => {
                let spec = slash_matches[clamped_idx];
                app.input = if spec.takes_args {
                    format!("{} ", spec.name)
                } else {
                    spec.name.to_string()
                };
                app.cursor = app.input.chars().count();
                app.slash_selected = 0;
                return;
            }
            KeyCode::Up => {
                app.slash_selected = if clamped_idx == 0 {
                    slash_matches.len() - 1
                } else {
                    clamped_idx - 1
                };
                return;
            }
            KeyCode::Down => {
                app.slash_selected = (clamped_idx + 1) % slash_matches.len();
                return;
            }
            KeyCode::Enter => {
                let spec = slash_matches[clamped_idx];
                if app.input != spec.name {
                    if spec.takes_args {
                        app.input = format!("{} ", spec.name);
                        app.cursor = app.input.chars().count();
                        app.slash_selected = 0;
                        return;
                    }
                    app.input = spec.name.to_string();
                }
            }
            _ => {}
        }
    }

    if key.code == KeyCode::Enter
        && app.input.starts_with('/')
        && is_complete_slash_command(&app.input)
    {
        let cmd_line = std::mem::take(&mut app.input);
        app.cursor = 0;
        app.slash_selected = 0;
        handle_slash_command(app, &cmd_line, agent, event_tx, active_task).await;
        return;
    }

    match key.code {
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
            app.insert_char('\n');
        }
        KeyCode::Enter => {
            let input = std::mem::take(&mut app.input);
            if input.trim().is_empty() {
                app.cursor = 0;
                return;
            }
            app.cursor = 0;
            app.slash_selected = 0;
            if active_task.is_some() || !matches!(app.status, AgentStatus::Idle) {
                app.queued_messages.push_back(input);
                return;
            }
            dispatch_user_prompt(app, input, agent, event_tx, active_task);
        }
        KeyCode::Esc => {
            if app.input.is_empty() {
                if let Some(queued) = app.queued_messages.pop_back() {
                    app.cursor = queued.chars().count();
                    app.input = queued;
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

        KeyCode::Char('s') if key.modifiers == KeyModifiers::CONTROL => {
            app.toggle_session_sidebar();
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
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.insert_char(c);
        }
        KeyCode::Backspace => {
            app.backspace();
        }
        KeyCode::Delete => {
            app.delete_char();
        }
        KeyCode::Left if key.modifiers.contains(KeyModifiers::ALT) => {
            app.move_word_left();
        }
        KeyCode::Right if key.modifiers.contains(KeyModifiers::ALT) => {
            app.move_word_right();
        }
        KeyCode::Left => {
            if app.cursor > 0 {
                app.cursor -= 1;
            }
        }
        KeyCode::Right => {
            if app.cursor < app.input.chars().count() {
                app.cursor += 1;
            }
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
                    app.input.clear();
                    app.cursor = 0;
                }
            }
        }
        _ => {}
    }
}

fn handle_approval_key(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            app.approval_scroll = app.approval_scroll.saturating_sub(1);
            return;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.approval_scroll = app.approval_scroll.saturating_add(1);
            return;
        }
        KeyCode::PageUp => {
            app.approval_scroll = app.approval_scroll.saturating_sub(8);
            return;
        }
        KeyCode::PageDown => {
            app.approval_scroll = app.approval_scroll.saturating_add(8);
            return;
        }
        _ => {}
    }
    let decision = match key.code {
        KeyCode::Enter | KeyCode::Char('y') => ApprovalDecision::Approve,
        KeyCode::Char('a') => ApprovalDecision::ApproveAll,
        KeyCode::Char('n') | KeyCode::Esc => ApprovalDecision::Decline,
        _ => return,
    };
    if let Some(approval) = app.pending_approval.take() {
        app.approval_scroll = 0;
        let _ = approval.reply.send(decision);
        app.set_status(AgentStatus::Idle);
    }
}

fn handle_system_prompt_modal_key(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.show_system_prompt_modal = false;
            app.system_prompt_scroll = 0;
        }
        KeyCode::Char('p') if key.modifiers == KeyModifiers::CONTROL => {
            app.show_system_prompt_modal = false;
            app.system_prompt_scroll = 0;
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.system_prompt_scroll = app.system_prompt_scroll.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.system_prompt_scroll = app.system_prompt_scroll.saturating_add(1);
        }
        KeyCode::PageUp => {
            app.system_prompt_scroll = app.system_prompt_scroll.saturating_sub(10);
        }
        KeyCode::PageDown => {
            app.system_prompt_scroll = app.system_prompt_scroll.saturating_add(10);
        }
        KeyCode::Home | KeyCode::Char('g') => {
            app.system_prompt_scroll = 0;
        }
        _ => {}
    }
}

fn handle_search_key(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            app.search.active = false;
            app.search.query.clear();
            app.search.match_rows.clear();
            app.search.current_match = 0;
        }
        KeyCode::Char('f') if key.modifiers == KeyModifiers::CONTROL => {
            app.search.active = false;
        }
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
            jump_search_match(app, -1);
        }
        KeyCode::Enter | KeyCode::Down => {
            jump_search_match(app, 1);
        }
        KeyCode::Up => {
            jump_search_match(app, -1);
        }
        KeyCode::Backspace => {
            app.search.query.pop();
            app.search.current_match = 0;
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.search.query.push(c);
            app.search.current_match = 0;
        }
        _ => {}
    }
}

fn jump_search_match(app: &mut App, delta: isize) {
    let count = app.search.match_rows.len();
    if count == 0 {
        return;
    }
    let next = (app.search.current_match as isize + delta).rem_euclid(count as isize) as usize;
    app.search.current_match = next;
    let row = app.search.match_rows[next];
    let target = row.saturating_sub(2).min(app.max_scroll);
    app.scroll_state = ScrollState::Manual(target);
}

fn latest_collapsible_item(transcript: &[TranscriptItem]) -> Option<usize> {
    transcript
        .iter()
        .enumerate()
        .rev()
        .find_map(|(idx, item)| match item {
            TranscriptItem::Reasoning { .. } => Some(idx),
            TranscriptItem::ToolResult {
                kind,
                command,
                output,
                summary,
                ..
            } => {
                let line_count = output.stdout.lines().count() + output.stderr.lines().count();
                let is_read_ok = !output.timed_out
                    && output.exit_code == Some(0)
                    && crate::ui::is_read_tool_command(*kind, command);
                (((summary.is_some() || is_read_ok) && line_count > 0) || line_count > 12)
                    .then_some(idx)
            }
            _ => None,
        })
}

fn handle_effort_picker_key(
    picker: &mut Option<super::state::EffortSelection>,
    key: KeyEvent,
) -> Option<Option<crate::config::ReasoningEffort>> {
    let sel = picker.as_mut()?;
    let total = super::state::EFFORT_OPTIONS.len();
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            sel.selected_index = sel.selected_index.saturating_sub(1);
            None
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if sel.selected_index + 1 < total {
                sel.selected_index += 1;
            }
            None
        }
        KeyCode::Enter => {
            let chosen = super::state::EFFORT_OPTIONS
                .get(sel.selected_index)
                .map(|(effort, _, _)| *effort);
            *picker = None;
            chosen
        }
        KeyCode::Esc => {
            *picker = None;
            None
        }
        _ => None,
    }
}

fn handle_model_picker_key(
    picker: &mut Option<super::state::ModelSelection>,
    key: KeyEvent,
) -> Option<String> {
    let sel = picker.as_mut()?;

    if sel.filter_active {
        match key.code {
            KeyCode::Esc => {
                sel.filter_active = false;
                sel.filter.clear();
                sel.clamp_selection();
            }
            KeyCode::Enter => {
                sel.filter_active = false;
            }
            KeyCode::Backspace => {
                sel.filter.pop();
                sel.clamp_selection();
            }
            KeyCode::Up => {
                sel.selected_index = sel.selected_index.saturating_sub(1);
            }
            KeyCode::Down => {
                let len = sel.filtered_models().len();
                if sel.selected_index + 1 < len {
                    sel.selected_index += 1;
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                sel.filter.push(c);
                sel.selected_index = 0;
                sel.scroll_offset = 0;
            }
            _ => {}
        }
        return None;
    }

    let filtered_len = sel.filtered_models().len();
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            sel.selected_index = sel.selected_index.saturating_sub(1);
            None
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if sel.selected_index + 1 < filtered_len {
                sel.selected_index += 1;
            }
            None
        }
        KeyCode::Char('/') => {
            sel.filter_active = true;
            None
        }
        KeyCode::Enter => {
            let chosen = sel
                .filtered_models()
                .get(sel.selected_index)
                .map(|m| (*m).to_string());
            *picker = None;
            chosen
        }
        KeyCode::Esc => {
            if !sel.filter.is_empty() {
                sel.filter.clear();
                sel.clamp_selection();
            } else {
                *picker = None;
            }
            None
        }
        _ => None,
    }
}

enum SessionPickerAction {
    None,
    Resume(String),
    Rename { id: String, current_title: String },
    Delete(String),
}

fn handle_session_picker_key(
    picker: &mut Option<super::state::SessionSelection>,
    key: KeyEvent,
) -> SessionPickerAction {
    let Some(sel) = picker.as_mut() else {
        return SessionPickerAction::None;
    };

    if let Some(pending_id) = sel.confirm_delete.clone() {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('d') | KeyCode::Enter => {
                sel.confirm_delete = None;
                return SessionPickerAction::Delete(pending_id);
            }
            _ => {
                sel.confirm_delete = None;
                return SessionPickerAction::None;
            }
        }
    }

    if sel.filter_active {
        match key.code {
            KeyCode::Esc => {
                sel.filter_active = false;
                sel.filter.clear();
                sel.clamp_selection();
            }
            KeyCode::Enter => {
                sel.filter_active = false;
            }
            KeyCode::Backspace => {
                sel.filter.pop();
                sel.clamp_selection();
            }
            KeyCode::Up => {
                sel.selected_index = sel.selected_index.saturating_sub(1);
            }
            KeyCode::Down => {
                let len = sel.filtered_sessions().len();
                if sel.selected_index + 1 < len {
                    sel.selected_index += 1;
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                sel.filter.push(c);
                sel.selected_index = 0;
                sel.scroll_offset = 0;
            }
            _ => {}
        }
        return SessionPickerAction::None;
    }

    let filtered_len = sel.filtered_sessions().len();
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if sel.selected_index > 0 {
                sel.selected_index -= 1;
            }
            SessionPickerAction::None
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if sel.selected_index + 1 < filtered_len {
                sel.selected_index += 1;
            }
            SessionPickerAction::None
        }
        KeyCode::Char('/') => {
            sel.filter_active = true;
            SessionPickerAction::None
        }
        KeyCode::Char('r') => {
            let chosen = sel
                .filtered_sessions()
                .get(sel.selected_index)
                .map(|s| (s.id.clone(), s.title.clone()));
            if let Some((id, current_title)) = chosen {
                *picker = None;
                SessionPickerAction::Rename { id, current_title }
            } else {
                SessionPickerAction::None
            }
        }
        KeyCode::Char('d') => {
            let chosen = sel
                .filtered_sessions()
                .get(sel.selected_index)
                .map(|s| s.id.clone());
            if let Some(id) = chosen {
                sel.confirm_delete = Some(id);
            }
            SessionPickerAction::None
        }
        KeyCode::Enter => {
            let chosen = sel
                .filtered_sessions()
                .get(sel.selected_index)
                .map(|s| s.id.clone());
            *picker = None;
            chosen
                .map(SessionPickerAction::Resume)
                .unwrap_or(SessionPickerAction::None)
        }
        KeyCode::Esc => {
            if !sel.filter.is_empty() {
                sel.filter.clear();
                sel.clamp_selection();
            } else {
                *picker = None;
            }
            SessionPickerAction::None
        }
        _ => SessionPickerAction::None,
    }
}

fn delete_selected_session(app: &mut App, session_id: &str, is_sidebar: bool) {
    if session_id == app.session.id {
        app.show_toast("Cannot delete the active session", ToastLevel::Warning);
        return;
    }
    let Some(ref store) = app.session_store else {
        app.show_toast("Session storage is unavailable", ToastLevel::Warning);
        return;
    };
    match store.delete(session_id) {
        Ok(()) => {
            let picker = if is_sidebar {
                &mut app.session_sidebar
            } else {
                &mut app.session_selection
            };
            if let Some(sel) = picker.as_mut() {
                sel.sessions.retain(|s| s.id != session_id);
                sel.clamp_selection();
            }
            let short = session_id.rsplit('-').next().unwrap_or(session_id);
            app.show_toast(format!("Deleted session #{short}"), ToastLevel::Success);
        }
        Err(err) => {
            app.show_toast(err, ToastLevel::Warning);
        }
    }
}

async fn load_selected_session<C: LlmClient + 'static>(
    app: &mut App,
    session_id: &str,
    agent: &Arc<Mutex<Agent<C>>>,
) {
    if session_id == app.session.id {
        return;
    }
    let Some(ref store) = app.session_store else {
        app.push_transcript(TranscriptItem::Error(
            "Session storage is unavailable.".to_string(),
        ));
        return;
    };
    match store.load(session_id) {
        Ok(loaded) => {
            let mut guard = agent.lock().await;
            guard.load_messages(loaded.messages.clone());
            guard.set_cumulative_tokens(loaded.usage.total_tokens);
            let ctx_tok = guard.context_tokens();
            drop(guard);
            app.apply_loaded_session(loaded);
            app.context_tokens = ctx_tok;
        }
        Err(err) => {
            app.push_transcript(TranscriptItem::Error(format!("{err:#}")));
            app.scroll_to_bottom();
        }
    }
}

pub(super) fn handle_agent_event(
    app: &mut App,
    ev: AgentEvent,
    active_task: &mut Option<JoinHandle<()>>,
) -> bool {
    match ev {
        AgentEvent::Thinking => {
            app.set_status(AgentStatus::Thinking);
        }
        AgentEvent::AssistantDelta(delta) => {
            app.set_status(AgentStatus::Streaming);
            app.streaming_content.push_str(&delta);
            app.mark_unread_if_manual();
        }
        AgentEvent::ReasoningDelta(delta) => {
            app.set_status(AgentStatus::Streaming);
            if app.reasoning_started_at.is_none() {
                app.reasoning_started_at = Some(Instant::now());
            }
            app.streaming_reasoning.push_str(&delta);
            app.mark_unread_if_manual();
        }
        AgentEvent::AssistantMessageDone => {
            app.flush_streaming();
        }
        AgentEvent::AssistantMessage(text) => {
            app.push_transcript(TranscriptItem::Assistant(text));
            app.mark_unread_if_manual();
        }
        AgentEvent::RequestApproval {
            kind,
            command,
            timeout_secs,
            warning,
            background,
            reply,
        } => {
            app.set_status(AgentStatus::AwaitingApproval);
            app.approval_scroll = 0;
            app.pending_approval = Some(PendingApproval {
                kind,
                command,
                timeout_secs,
                warning,
                background,
                reply,
            });
        }
        AgentEvent::Executing { kind, command } => {
            app.tool_started_at = Some(Instant::now());
            app.clear_live_tool_output();
            if command.starts_with("[background] ") {
                app.active_jobs += 1;
            }
            app.set_status(AgentStatus::Executing(kind, command));
        }
        AgentEvent::ToolOutputChunk(chunk) => {
            app.push_live_tool_chunk(&chunk);
            app.mark_unread_if_manual();
        }
        AgentEvent::ToolResult {
            kind,
            command,
            output,
            summary,
        } => {
            let duration_ms = app
                .tool_started_at
                .take()
                .map(|t| t.elapsed().as_millis() as u64);
            app.clear_live_tool_output();
            app.set_status(AgentStatus::Idle);
            app.push_transcript(TranscriptItem::ToolResult {
                kind,
                command,
                output,
                summary,
                duration_ms,
            });
            app.mark_unread_if_manual();
        }
        AgentEvent::ToolDeclined { kind, command } => {
            app.tool_started_at = None;
            app.set_status(AgentStatus::Idle);
            app.push_transcript(TranscriptItem::ToolDeclined { kind, command });
            app.mark_unread_if_manual();
        }
        AgentEvent::ToolBlockedInPlanMode {
            kind,
            command,
            reason,
        } => {
            app.tool_started_at = None;
            app.set_status(AgentStatus::Idle);
            app.push_transcript(TranscriptItem::ToolBlocked {
                kind,
                command,
                reason,
            });
            app.mark_unread_if_manual();
        }
        AgentEvent::UsageUpdated(usage) => {
            app.prompt_tokens = usage.prompt_tokens;
            app.completion_tokens = usage.completion_tokens;
            app.total_tokens = usage.total_tokens;
        }
        AgentEvent::ContextUpdated {
            budgets,
            context_tokens,
        } => {
            app.apply_budgets(budgets);
            app.context_tokens = context_tokens;
        }
        AgentEvent::AutoApproveChanged(is_auto) => {
            if app.mode != ExecutionMode::Plan {
                app.mode = if is_auto {
                    ExecutionMode::Auto
                } else {
                    ExecutionMode::Confirm
                };
            }
        }
        AgentEvent::GoalStarted {
            objective,
            max_iterations,
        } => {
            app.active_goal = Some(ActiveGoal {
                objective,
                iteration: 0,
                max_iterations,
            });
        }
        AgentEvent::GoalIteration {
            iteration,
            max_iterations,
        } => {
            if let Some(ref mut goal) = app.active_goal {
                goal.iteration = iteration;
                goal.max_iterations = max_iterations;
            }
        }
        AgentEvent::GoalCompacting => {
            app.set_status(AgentStatus::Thinking);
        }
        AgentEvent::ContextCompacted { before, after } => {
            app.push_transcript(TranscriptItem::Compacted { before, after });
            app.mark_unread_if_manual();
        }
        AgentEvent::GoalVerifying => {
            app.set_status(AgentStatus::Executing(
                ToolKind::ExecuteCode,
                "[verification]".to_string(),
            ));
        }
        AgentEvent::GoalCompleted(summary) => {
            app.set_status(AgentStatus::Idle);
            app.active_goal = None;
            app.push_transcript(TranscriptItem::System(format!("Goal completed: {summary}")));
            app.mark_unread_if_manual();
        }
        AgentEvent::GoalBlocked(reason) => {
            app.set_status(AgentStatus::Idle);
            app.active_goal = None;
            app.push_transcript(TranscriptItem::Error(format!("Goal blocked: {reason}")));
            app.mark_unread_if_manual();
        }
        AgentEvent::UpgradeAvailable { current, latest } => {
            app.upgrade_selection = Some(crate::tui::UpgradeSelection::new_available(
                &current, &latest,
            ));
            app.push_transcript(TranscriptItem::System(format!(
                "Update available: v{latest} (current v{current}).
Press Enter or 'u' in the popup to upgrade.",
            )));
            app.mark_unread_if_manual();
        }
        AgentEvent::Message(text) => {
            app.push_transcript(TranscriptItem::System(text));
            app.mark_unread_if_manual();
        }
        AgentEvent::Checkpoint { .. } => {
            let snapshot = app.agent_snapshot.clone();
            if let Some(snapshot) = snapshot {
                if let Ok(guard) = snapshot.read() {
                    let messages = guard.iter().cloned().collect();
                    app.persist_session(messages);
                }
            }
        }
        AgentEvent::JobFinished {
            id,
            exit_code,
            command,
        } => {
            app.active_jobs = app.active_jobs.saturating_sub(1);
            let code = exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".to_string());
            app.push_transcript(TranscriptItem::System(format!(
                "[job {id}] finished (exit {code}): {}",
                command.lines().next().unwrap_or("")
            )));
            app.mark_unread_if_manual();
        }
        AgentEvent::TurnFinished => {
            app.set_status(AgentStatus::Idle);
            app.tool_started_at = None;
            app.reasoning_started_at = None;
            app.clear_live_tool_output();
            active_task.take();
            return true;
        }
        AgentEvent::Error(err) => {
            app.set_status(AgentStatus::Idle);
            app.tool_started_at = None;
            app.reasoning_started_at = None;
            app.clear_live_tool_output();
            app.push_transcript(TranscriptItem::Error(err));
            app.mark_unread_if_manual();
        }
    }
    false
}

fn rect_contains(r: ratatui::layout::Rect, col: u16, row: u16) -> bool {
    col >= r.x
        && col < r.x.saturating_add(r.width)
        && row >= r.y
        && row < r.y.saturating_add(r.height)
}

pub(super) async fn handle_mouse_event<C: LlmClient + 'static>(
    app: &mut App,
    mouse: MouseEvent,
    agent: &Arc<Mutex<Agent<C>>>,
    active_task: &Option<JoinHandle<()>>,
) -> bool {
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            if let Some(ref mut sel) = app.skill_selection {
                match sel.view {
                    SkillModalView::Detail { ref mut scroll } => {
                        *scroll = scroll.saturating_sub(2);
                    }
                    SkillModalView::List => {
                        if sel.selected_index > 0 {
                            sel.selected_index -= 1;
                        }
                    }
                }
            } else if app.show_system_prompt_modal {
                app.system_prompt_scroll = app.system_prompt_scroll.saturating_sub(2);
            } else if app.pending_approval.is_some() {
                app.approval_scroll = app.approval_scroll.saturating_sub(2);
            } else if !app.has_blocking_modal() {
                app.scroll_up(1);
            }
            true
        }
        MouseEventKind::ScrollDown => {
            if let Some(ref mut sel) = app.skill_selection {
                match sel.view {
                    SkillModalView::Detail { ref mut scroll } => {
                        *scroll = scroll.saturating_add(2);
                    }
                    SkillModalView::List => {
                        let len = sel.filtered_skills().len();
                        if sel.selected_index + 1 < len {
                            sel.selected_index += 1;
                        }
                    }
                }
            } else if app.show_system_prompt_modal {
                app.system_prompt_scroll = app.system_prompt_scroll.saturating_add(2);
            } else if app.pending_approval.is_some() {
                app.approval_scroll = app.approval_scroll.saturating_add(2);
            } else if !app.has_blocking_modal() {
                app.scroll_down(1);
            }
            true
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if app.has_blocking_modal() {
                return false;
            }
            if let Some(pill) = app.jump_pill_area {
                if rect_contains(pill, mouse.column, mouse.row) {
                    app.scroll_to_bottom();
                    return true;
                }
            }
            if let Some(sb_area) = app.sidebar_area {
                if rect_contains(sb_area, mouse.column, mouse.row) {
                    if let Some((_, filtered_idx)) = app
                        .sidebar_item_rects
                        .iter()
                        .find(|(r, _)| rect_contains(*r, mouse.column, mouse.row))
                        .copied()
                    {
                        let chosen_id = app.session_sidebar.as_ref().and_then(|sel| {
                            sel.filtered_sessions()
                                .get(filtered_idx)
                                .map(|s| s.id.clone())
                        });
                        if let Some(id) = chosen_id {
                            if active_task.is_some() {
                                app.show_toast(
                                    "Wait for current turn to finish",
                                    ToastLevel::Warning,
                                );
                            } else {
                                app.session_sidebar = None;
                                load_selected_session(app, &id, agent).await;
                            }
                        }
                    }
                    return true;
                }
            }
            if rect_contains(app.transcript_area, mouse.column, mouse.row) {
                if let Some(&(_, item_idx)) = app
                    .collapsible_header_rows
                    .iter()
                    .find(|&&(y, _)| y == mouse.row)
                {
                    app.toggle_item_expanded(item_idx);
                    return true;
                }
            }
            app.selection = Some(MouseSelection {
                anchor: (mouse.column, mouse.row),
                focus: (mouse.column, mouse.row),
            });
            true
        }
        MouseEventKind::Drag(_) | MouseEventKind::Up(_) => {
            if let Some(ref mut sel) = app.selection {
                sel.focus = (mouse.column, mouse.row);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

fn handle_skill_picker_key(
    picker: &mut Option<SkillSelection>,
    key: KeyEvent,
) -> SkillPickerAction {
    let sel = match picker.as_mut() {
        Some(s) => s,
        None => return SkillPickerAction::None,
    };

    if sel.filter_active {
        match key.code {
            KeyCode::Esc => {
                sel.filter_active = false;
                sel.filter.clear();
                sel.clamp_selection();
            }
            KeyCode::Enter => {
                sel.filter_active = false;
            }
            KeyCode::Backspace => {
                sel.filter.pop();
                sel.clamp_selection();
            }
            KeyCode::Up => {
                sel.selected_index = sel.selected_index.saturating_sub(1);
            }
            KeyCode::Down => {
                let len = sel.filtered_skills().len();
                if sel.selected_index + 1 < len {
                    sel.selected_index += 1;
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                sel.filter.push(c);
                sel.selected_index = 0;
                sel.scroll_offset = 0;
            }
            _ => {}
        }
        return SkillPickerAction::None;
    }

    match sel.view {
        SkillModalView::List => {
            let filtered_len = sel.filtered_skills().len();
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    if sel.selected_index > 0 {
                        sel.selected_index -= 1;
                    }
                    SkillPickerAction::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if sel.selected_index + 1 < filtered_len {
                        sel.selected_index += 1;
                    }
                    SkillPickerAction::None
                }
                KeyCode::Char('/') => {
                    sel.filter_active = true;
                    SkillPickerAction::None
                }
                KeyCode::Char('r') => SkillPickerAction::Reload,
                KeyCode::Char('v') | KeyCode::PageDown => {
                    sel.view = SkillModalView::Detail { scroll: 0 };
                    SkillPickerAction::None
                }
                KeyCode::Enter => {
                    let chosen = sel
                        .filtered_skills()
                        .get(sel.selected_index)
                        .map(|s| s.name.clone());
                    *picker = None;
                    chosen
                        .map(SkillPickerAction::Select)
                        .unwrap_or(SkillPickerAction::None)
                }
                KeyCode::Esc => {
                    if !sel.filter.is_empty() {
                        sel.filter.clear();
                        sel.clamp_selection();
                    } else {
                        *picker = None;
                    }
                    SkillPickerAction::None
                }
                _ => SkillPickerAction::None,
            }
        }
        SkillModalView::Detail { ref mut scroll } => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *scroll = scroll.saturating_sub(1);
                SkillPickerAction::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *scroll = scroll.saturating_add(1);
                SkillPickerAction::None
            }
            KeyCode::PageUp => {
                *scroll = scroll.saturating_sub(5);
                SkillPickerAction::None
            }
            KeyCode::PageDown => {
                *scroll = scroll.saturating_add(5);
                SkillPickerAction::None
            }
            KeyCode::Enter => {
                let chosen = sel
                    .filtered_skills()
                    .get(sel.selected_index)
                    .map(|s| s.name.clone());
                *picker = None;
                chosen
                    .map(SkillPickerAction::Select)
                    .unwrap_or(SkillPickerAction::None)
            }
            KeyCode::Esc => {
                sel.view = SkillModalView::List;
                SkillPickerAction::None
            }
            _ => SkillPickerAction::None,
        },
    }
}

fn handle_upgrade_selection_key(picker: &mut Option<UpgradeSelection>, key: KeyEvent) -> bool {
    let sel = match picker.as_mut() {
        Some(s) => s,
        None => return false,
    };

    match sel.state {
        UpgradeSelectionState::Available { .. } => match key.code {
            KeyCode::Enter | KeyCode::Char('u') => {
                *picker = None;
                true
            }
            KeyCode::Esc => {
                *picker = None;
                false
            }
            _ => false,
        },
    }
}
