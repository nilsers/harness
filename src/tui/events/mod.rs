//! Key/mouse event dispatch and user-prompt launching.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;

use crate::agent::{Agent, AgentEvent};
use crate::llm::LlmClient;
use crate::session::{build_session_title_prompt, TranscriptItem};

use super::clipboard::CopyTarget;
use super::commands::{apply_model_switch_to_app, handle_slash_command, matching_slash_commands};
use super::mention::{candidates_for, find_mention, MentionMatches};
use super::state::{
    AgentStatus, App, MouseClick, MouseSelection, ScrollState, SkillModalView, ToastLevel, VimMode,
};

mod agent;
mod modals;
mod pickers;

pub(crate) use agent::handle_agent_event;
use agent::load_selected_session;
use modals::{
    handle_approval_key, handle_search_key, handle_system_prompt_modal_key, latest_collapsible_item,
};
use pickers::{
    apply_session_picker_action, handle_effort_picker_key, handle_model_picker_key,
    handle_session_picker_key, handle_skill_picker_key, handle_upgrade_selection_key,
    SkillPickerAction,
};

pub(super) fn dispatch_user_prompt<C: LlmClient + 'static>(
    app: &mut App,
    input: String,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<JoinHandle<()>>,
) {
    if let Some(ref mut pending) = app.pending_mcp_auth {
        let trimmed = input.trim();
        if looks_like_oauth_callback_paste(trimmed) {
            if let Some(tx) = pending.paste_tx.take() {
                let name = pending.server_name.clone();
                let _ = tx.send(trimmed.to_string());
                app.push_transcript(TranscriptItem::System(format!(
                    "Submitted pasted OAuth redirect URL for '{name}'…"
                )));
                app.scroll_to_bottom();
                return;
            }
        }
    }

    app.history.push(input.clone());
    app.history_idx = None;
    app.turn_count += 1;
    app.turn_started_at = Some(std::time::Instant::now());
    app.push_transcript(TranscriptItem::User(input.clone()));
    let needs_title = app.session.title_source == crate::session::TitleSource::None;
    app.session.set_title_from_prompt_if_default(&input);
    if let Some(store) = app.snapshots.as_ref() {
        let label = input
            .trim()
            .lines()
            .next()
            .unwrap_or("turn")
            .chars()
            .take(200)
            .collect::<String>();
        store.checkpoint_turn(&label);
    }
    if needs_title {
        app.request_title_generation();
    }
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

fn looks_like_oauth_callback_paste(trimmed: &str) -> bool {
    if trimmed.contains(char::is_whitespace) {
        return false;
    }
    let is_loopback_http = trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("http://localhost")
        || trimmed.starts_with("http://[::1]");
    let has_oauth_params =
        trimmed.contains("code=") || trimmed.contains("error=") || trimmed.contains("/callback?");
    is_loopback_http && has_oauth_params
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
#[cfg(test)]
pub(super) fn refresh_mention_for_test(app: &mut App) -> Option<MentionMatches> {
    refresh_mention(app)
}

#[cfg(test)]
pub(super) async fn handle_key_event_for_test(
    app: &mut App,
    key: crossterm::event::KeyEvent,
    agent: &Arc<Mutex<crate::agent::Agent<crate::tui::tests::MockLlmClient>>>,
    tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<JoinHandle<()>>,
) {
    handle_key_event(app, key, agent, tx, active_task).await;
}

pub(super) fn refresh_mention(app: &mut App) -> Option<MentionMatches> {
    let mention = find_mention(&app.input, app.cursor);
    let mention = mention?;
    let matches = app
        .mention_cache
        .as_ref()
        .filter(|(cached, _)| *cached == mention.query)
        .map(|(_, candidates)| MentionMatches {
            token_start: mention.token_start,
            query: mention.query.clone(),
            candidates: candidates.clone(),
        });
    if let Some(matches) = matches {
        app.mention_selected = 0;
        return Some(matches);
    }
    let candidates = candidates_for(&app.workdir, &mention.query);
    app.mention_cache = Some((mention.query.clone(), candidates.clone()));
    app.mention_selected = 0;
    if candidates.is_empty() {
        return None;
    }
    Some(MentionMatches {
        token_start: mention.token_start,
        query: mention.query,
        candidates,
    })
}

fn apply_mention_completion(app: &mut App, mention: &MentionMatches, candidate: &std::path::Path) {
    let rel = candidate
        .strip_prefix(&app.workdir)
        .unwrap_or(candidate)
        .to_string_lossy()
        .replace('\\', "/");
    let is_dir = std::fs::metadata(candidate)
        .map(|m| m.is_dir())
        .unwrap_or(false);
    let mut inserted = rel;
    if is_dir {
        inserted.push('/');
    } else {
        inserted.push(' ');
    }
    let token_end = mention.token_start + 1 + mention.query.chars().count();
    let chars: Vec<char> = app.input.chars().collect();
    let start_byte = char_byte_index(&chars, mention.token_start);
    let end_byte = char_byte_index(&chars, token_end);
    app.input.replace_range(start_byte..end_byte, &inserted);
    app.cursor = mention.token_start + inserted.chars().count();
    app.mention_selected = 0;
    app.mention_cache = None;
}

fn char_byte_index(chars: &[char], idx: usize) -> usize {
    chars[..idx].iter().map(|c| c.len_utf8()).sum()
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
        let action = handle_session_picker_key(&mut app.session_selection, key);
        apply_session_picker_action(app, action, agent, active_task, false).await;
        return;
    }

    if app.session_sidebar.is_some() {
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('s') {
            app.session_sidebar = None;
            return;
        }
        let action = handle_session_picker_key(&mut app.session_sidebar, key);
        apply_session_picker_action(app, action, agent, active_task, true).await;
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

    if app.vim_mode == Some(VimMode::Normal)
        && !app.input.starts_with('/')
        && handle_vim_normal_key(app, key)
    {
        return;
    }

    let slash_matches = if app.rename_mode.is_none() {
        matching_slash_commands(&app.input)
    } else {
        Vec::new()
    };
    let mention_active = slash_matches.is_empty()
        && app.rename_mode.is_none()
        && find_mention(&app.input, app.cursor).is_some();
    if mention_active {
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                app.mention_cache = None;
                if let Some(mention) = refresh_mention(app) {
                    let count = mention.candidates.len();
                    if key.code == KeyCode::Up {
                        app.mention_selected = if app.mention_selected == 0 {
                            count - 1
                        } else {
                            app.mention_selected - 1
                        };
                    } else {
                        app.mention_selected = (app.mention_selected + 1) % count;
                    }
                }
                return;
            }
            KeyCode::Tab | KeyCode::Char(' ') => {
                if let Some(mention) = refresh_mention(app) {
                    let clamped = app.mention_selected.min(mention.candidates.len() - 1);
                    let candidate = mention.candidates[clamped].clone();
                    apply_mention_completion(app, &mention, &candidate);
                }
                return;
            }
            KeyCode::Enter if !key.modifiers.contains(KeyModifiers::SHIFT) => {
                if let Some(mention) = refresh_mention(app) {
                    let clamped = app.mention_selected.min(mention.candidates.len() - 1);
                    let candidate = mention.candidates[clamped].clone();
                    apply_mention_completion(app, &mention, &candidate);
                }
                return;
            }
            _ => {}
        }
    }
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
        KeyCode::Esc if app.vim_mode == Some(VimMode::Insert) => {
            app.vim_mode = Some(VimMode::Normal);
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
    refresh_mention(app);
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
                app.last_click_at = None;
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
                app.last_click_at = None;
                app.scroll_down(1);
            }
            true
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if app.has_blocking_modal() {
                return false;
            }
            let click = classify_click(app, mouse.column, mouse.row);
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
                    if click == MouseClick::Double {
                        app.copy_path_at(item_idx);
                        return true;
                    }
                    app.toggle_item_expanded(item_idx);
                    return true;
                }
            }
            if click == MouseClick::Double {
                if let Some((item_idx, _)) = app.transcript_item_at(mouse.column, mouse.row) {
                    if app.copy_path_at(item_idx) {
                        return true;
                    }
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

fn classify_click(app: &mut App, col: u16, row: u16) -> MouseClick {
    let now = std::time::Instant::now();
    let is_double = app
        .last_click_at
        .is_some_and(|t| now.duration_since(t) < DOUBLE_CLICK_WINDOW)
        && app.last_mouse_down == Some((col, row));
    app.last_mouse_down = Some((col, row));
    app.last_click_at = Some(now);
    if is_double {
        app.last_mouse_down = None;
        MouseClick::Double
    } else {
        MouseClick::Single
    }
}

const DOUBLE_CLICK_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

/// After a turn finishes, ask the model for a short session title when the
/// session is still unset or prompt-derived. The call is fire-and-forget;
/// failures are silent and the fallback title stays in place.
pub(crate) fn maybe_generate_session_title<C: LlmClient + 'static>(
    app: &mut App,
    agent: &Arc<Mutex<Agent<C>>>,
) {
    if !app.title_generating {
        return;
    }
    app.title_generating = false;
    let seed = app
        .history
        .first()
        .cloned()
        .unwrap_or_else(|| app.session.title.clone());
    let prompt = build_session_title_prompt(&seed);
    let agent_clone = Arc::clone(agent);
    let store = app.session_store.clone();
    let session_id = app.session.id.clone();
    tokio::spawn(async move {
        let Some(raw) = ({
            let guard = agent_clone.lock().await;
            guard.side_channel_completion(&prompt).await
        }) else {
            return;
        };
        let Some(store) = store else {
            return;
        };
        if let Ok(mut session) = store.load(&session_id) {
            if let Some(title) = session.set_generated_title(&raw) {
                let title = title.to_string();
                if let Err(err) = store.save(&mut session) {
                    crate::debug_log::log(
                        "session.title",
                        &format!("failed to save generated title: {err:#}"),
                    );
                } else {
                    crate::debug_log::log(
                        "session.title",
                        &format!("generated title '{title}' for session {session_id}"),
                    );
                }
            }
        }
    });
}

fn handle_vim_normal_key(app: &mut App, key: KeyEvent) -> bool {
    let doubled = |c: char| key.code == KeyCode::Char(c) && key.modifiers.is_empty();
    match key.code {
        KeyCode::Char('h') => app.cursor = app.cursor.saturating_sub(1),
        KeyCode::Char('l') => app.cursor = (app.cursor + 1).min(app.input.chars().count()),
        KeyCode::Char('0') => app.cursor = 0,
        KeyCode::Char('$') => app.cursor = app.input.chars().count(),
        KeyCode::Char('w') => app.move_word_right(),
        KeyCode::Char('b') => app.move_word_left(),
        KeyCode::Char('e') => app.move_word_end(),
        KeyCode::Char('i') => app.vim_mode = Some(VimMode::Insert),
        KeyCode::Char('a') => {
            if app.cursor < app.input.chars().count() {
                app.cursor += 1;
            }
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('I') => {
            app.cursor = 0;
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('A') => {
            app.cursor = app.input.chars().count();
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('o') => {
            app.insert_str("\n");
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('O') => {
            app.insert_str("\n");
            app.cursor = 0;
            app.vim_mode = Some(VimMode::Insert);
        }
        KeyCode::Char('x') => {
            if app.cursor < app.input.chars().count() {
                app.delete_char();
            } else if app.cursor > 0 {
                app.cursor -= 1;
                app.backspace();
            }
        }
        KeyCode::Char('d') if doubled('d') => app.delete_line(),
        KeyCode::Char('j') => {
            if !app.move_cursor_vertical(1) {
                app.scroll_up(1);
            }
        }
        KeyCode::Char('k') => {
            if !app.move_cursor_vertical(-1) {
                app.scroll_down(1);
            }
        }
        KeyCode::Char('G') => app.scroll_to_bottom(),
        KeyCode::Char('g') if doubled('g') => app.scroll_to_top(),
        KeyCode::Up => {
            if !app.move_cursor_vertical(-1) {
                app.scroll_up(1);
            }
        }
        KeyCode::Down => {
            if !app.move_cursor_vertical(1) {
                app.scroll_down(1);
            }
        }
        KeyCode::Left => app.cursor = app.cursor.saturating_sub(1),
        KeyCode::Right => app.cursor = (app.cursor + 1).min(app.input.chars().count()),
        KeyCode::Esc => {
            if app.input.is_empty() {
                if let Some(queued) = app.queued_messages.pop_back() {
                    app.cursor = queued.chars().count();
                    app.input = queued;
                }
            }
        }
        _ => return false,
    }
    true
}
