//! Key handling for picker modals (effort, model, session, skill, upgrade)
//! and session actions (resume, rename, delete).

use super::ActiveTask;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use harness_agent::agent::AgentHandle;
use harness_agent::session::Session;

use crate::state::{
    McpModalView, McpSelection, SkillModalView, SkillSelection, ToastLevel, UiState,
    UpgradeSelection,
};

use super::agent::load_selected_session;

pub(super) enum SkillPickerAction {
    None,
    Reload,
    Select(String),
}

pub(super) enum McpPickerAction {
    None,
    Refresh,
    LoginToggle(String),
    TrustToggle(String),
    Reconnect(String),
}

pub(super) enum SessionPickerAction {
    None,
    Resume(String),
    Rename { id: String, current_title: String },
    Delete(String),
}

pub(super) fn handle_filter_keys(
    sel: &mut crate::state::FilterState,
    selected_index: &mut usize,
    scroll_offset: &mut usize,
    key: &KeyEvent,
    filtered_len: usize,
) {
    match key.code {
        KeyCode::Esc => {
            sel.active = false;
            sel.clear();
        }
        KeyCode::Enter => {
            sel.active = false;
        }
        KeyCode::Backspace => {
            sel.pop();
        }
        KeyCode::Up => {
            *selected_index = selected_index.saturating_sub(1);
        }
        KeyCode::Down => {
            if *selected_index + 1 < filtered_len {
                *selected_index += 1;
            }
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            sel.push_char(c);
            *selected_index = 0;
            *scroll_offset = 0;
        }
        _ => {}
    }
}

pub(super) fn handle_session_picker_key(
    picker: &mut Option<crate::state::SessionSelection>,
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

    if sel.filter.active {
        let len = sel.filtered_sessions().len();
        handle_filter_keys(
            &mut sel.filter,
            &mut sel.selected_index,
            &mut sel.scroll_offset,
            &key,
            len,
        );
        sel.clamp_selection();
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
            sel.filter.active = true;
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
            if !sel.filter.text.is_empty() {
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
pub(super) async fn apply_session_picker_action(
    app: &mut UiState,
    action: SessionPickerAction,
    agent: &AgentHandle,
    active_task: &Option<ActiveTask>,
    is_sidebar: bool,
) {
    match action {
        SessionPickerAction::Resume(id) => {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
            } else {
                load_selected_session(app, &id, agent).await;
            }
        }
        SessionPickerAction::Rename { id, current_title } => {
            app.rename_mode = Some(id);
            app.input = if current_title == Session::DEFAULT_TITLE {
                String::new()
            } else {
                current_title
            };
            app.cursor = app.input.chars().count();
        }
        SessionPickerAction::Delete(id) => {
            delete_selected_session(app, &id, is_sidebar);
            app.refresh_recent_sessions();
        }
        SessionPickerAction::None => {}
    }
}
fn delete_selected_session(app: &mut UiState, session_id: &str, is_sidebar: bool) {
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
pub(super) fn handle_effort_picker_key(
    picker: &mut Option<crate::state::EffortSelection>,
    key: KeyEvent,
) -> Option<Option<harness_agent::config::ReasoningEffort>> {
    let sel = picker.as_mut()?;
    let total = sel.options.len();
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
            let chosen = sel
                .options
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::tui) enum ModelPickerAction {
    None,
    Select {
        model: String,
        provider: Option<crate::state::ProviderOption>,
    },
    BackToProviders,
}

pub(in crate::tui) fn handle_provider_picker_key(
    picker: &mut Option<crate::state::ProviderSelection>,
    key: KeyEvent,
) -> Option<crate::state::ProviderOption> {
    let sel = picker.as_mut()?;

    if sel.filter.active {
        let len = sel.filtered_providers().len();
        handle_filter_keys(
            &mut sel.filter,
            &mut sel.selected_index,
            &mut sel.scroll_offset,
            &key,
            len,
        );
        sel.clamp_selection();
        return None;
    }

    let filtered_len = sel.filtered_providers().len();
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
            sel.filter.active = true;
            None
        }
        KeyCode::Enter => {
            let chosen = sel
                .filtered_providers()
                .get(sel.selected_index)
                .map(|p| (*p).clone());
            *picker = None;
            chosen
        }
        KeyCode::Esc => {
            if !sel.filter.text.is_empty() {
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

pub(in crate::tui) fn handle_model_picker_key(
    picker: &mut Option<crate::state::ModelSelection>,
    key: KeyEvent,
) -> ModelPickerAction {
    let Some(sel) = picker.as_mut() else {
        return ModelPickerAction::None;
    };

    if sel.filter.active {
        let len = sel.filtered_models().len();
        handle_filter_keys(
            &mut sel.filter,
            &mut sel.selected_index,
            &mut sel.scroll_offset,
            &key,
            len,
        );
        sel.clamp_selection();
        return ModelPickerAction::None;
    }

    let filtered_len = sel.filtered_models().len();
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            sel.selected_index = sel.selected_index.saturating_sub(1);
            ModelPickerAction::None
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if sel.selected_index + 1 < filtered_len {
                sel.selected_index += 1;
            }
            ModelPickerAction::None
        }
        KeyCode::Char('/') => {
            sel.filter.active = true;
            ModelPickerAction::None
        }
        KeyCode::Enter => {
            let chosen = sel
                .filtered_models()
                .get(sel.selected_index)
                .map(|m| (*m).to_string());
            let provider = sel.provider.clone();
            *picker = None;
            match chosen {
                Some(model) => ModelPickerAction::Select { model, provider },
                None => ModelPickerAction::None,
            }
        }
        KeyCode::Backspace if sel.provider.is_some() => {
            *picker = None;
            ModelPickerAction::BackToProviders
        }
        KeyCode::Esc => {
            if !sel.filter.text.is_empty() {
                sel.filter.clear();
                sel.clamp_selection();
                ModelPickerAction::None
            } else if sel.provider.is_some() {
                *picker = None;
                ModelPickerAction::BackToProviders
            } else {
                *picker = None;
                ModelPickerAction::None
            }
        }
        _ => ModelPickerAction::None,
    }
}
pub(super) fn handle_skill_picker_key(
    picker: &mut Option<SkillSelection>,
    key: KeyEvent,
) -> SkillPickerAction {
    let sel = match picker.as_mut() {
        Some(s) => s,
        None => return SkillPickerAction::None,
    };

    if sel.filter.active {
        let len = sel.filtered_skills().len();
        handle_filter_keys(
            &mut sel.filter,
            &mut sel.selected_index,
            &mut sel.scroll_offset,
            &key,
            len,
        );
        sel.clamp_selection();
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
                    sel.filter.active = true;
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
                    if !sel.filter.text.is_empty() {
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
pub(super) fn handle_mcp_picker_key(
    picker: &mut Option<McpSelection>,
    key: KeyEvent,
) -> McpPickerAction {
    let Some(sel) = picker.as_mut() else {
        return McpPickerAction::None;
    };

    if sel.filter.active {
        let len = sel.filtered_servers().len();
        handle_filter_keys(
            &mut sel.filter,
            &mut sel.selected_index,
            &mut sel.scroll_offset,
            &key,
            len,
        );
        sel.clamp_selection();
        return McpPickerAction::None;
    }

    let selected_name = sel
        .filtered_servers()
        .get(sel.selected_index)
        .map(|s| s.name.clone());

    match sel.view {
        McpModalView::List => {
            let filtered_len = sel.filtered_servers().len();
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    sel.selected_index = sel.selected_index.saturating_sub(1);
                    McpPickerAction::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if sel.selected_index + 1 < filtered_len {
                        sel.selected_index += 1;
                    }
                    McpPickerAction::None
                }
                KeyCode::Char('/') => {
                    sel.filter.active = true;
                    McpPickerAction::None
                }
                KeyCode::Char('R') => McpPickerAction::Refresh,
                KeyCode::Char('r') => selected_name
                    .map(McpPickerAction::Reconnect)
                    .unwrap_or(McpPickerAction::None),
                KeyCode::Char('l') => selected_name
                    .map(McpPickerAction::LoginToggle)
                    .unwrap_or(McpPickerAction::None),
                KeyCode::Char('t') => selected_name
                    .map(McpPickerAction::TrustToggle)
                    .unwrap_or(McpPickerAction::None),
                KeyCode::Enter | KeyCode::Char('v') | KeyCode::Char(' ') => {
                    if filtered_len > 0 {
                        sel.view = McpModalView::Detail { scroll: 0 };
                    }
                    McpPickerAction::None
                }
                KeyCode::Esc => {
                    if !sel.filter.text.is_empty() {
                        sel.filter.clear();
                        sel.clamp_selection();
                    } else {
                        *picker = None;
                    }
                    McpPickerAction::None
                }
                _ => McpPickerAction::None,
            }
        }
        McpModalView::Detail { ref mut scroll } => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *scroll = scroll.saturating_sub(1);
                McpPickerAction::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *scroll = scroll.saturating_add(1);
                McpPickerAction::None
            }
            KeyCode::PageUp => {
                *scroll = scroll.saturating_sub(5);
                McpPickerAction::None
            }
            KeyCode::PageDown => {
                *scroll = scroll.saturating_add(5);
                McpPickerAction::None
            }
            KeyCode::Char('R') => McpPickerAction::Refresh,
            KeyCode::Char('r') => selected_name
                .map(McpPickerAction::Reconnect)
                .unwrap_or(McpPickerAction::None),
            KeyCode::Char('l') => selected_name
                .map(McpPickerAction::LoginToggle)
                .unwrap_or(McpPickerAction::None),
            KeyCode::Char('t') => selected_name
                .map(McpPickerAction::TrustToggle)
                .unwrap_or(McpPickerAction::None),
            KeyCode::Esc | KeyCode::Char('q') => {
                sel.view = McpModalView::List;
                McpPickerAction::None
            }
            _ => McpPickerAction::None,
        },
    }
}

pub(super) fn handle_upgrade_selection_key(
    picker: &mut Option<UpgradeSelection>,
    key: KeyEvent,
) -> bool {
    if picker.is_none() {
        return false;
    }

    match key.code {
        KeyCode::Enter | KeyCode::Char('u') => {
            *picker = None;
            true
        }
        KeyCode::Esc => {
            *picker = None;
            false
        }
        _ => false,
    }
}
