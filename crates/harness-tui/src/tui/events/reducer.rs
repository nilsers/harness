use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::state::{AgentStatus, UiState, VimMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyEffect {
    CopySelection,
    Cancel,
    Approval,
    Elicitation,
    Help,
    SystemPrompt,
    Decisions,
    Upgrade,
    Picker,
    Search,
    Rename,
    Vim,
    Completion,
    Main,
}

pub(super) fn reduce_key(app: &UiState, key: KeyEvent, busy: bool) -> KeyEffect {
    if key.modifiers == KeyModifiers::SUPER
        && key.code == KeyCode::Char('c')
        && !app.has_blocking_modal()
    {
        return KeyEffect::CopySelection;
    }

    if key.modifiers == KeyModifiers::CONTROL
        && key.code == KeyCode::Char('c')
        && !app.has_blocking_modal()
        && app.session_sidebar.is_none()
        && app.rename_mode.is_none()
    {
        return KeyEffect::Cancel;
    }

    let esc_may_cancel_turn = key.modifiers == KeyModifiers::NONE
        && key.code == KeyCode::Esc
        && !app.has_blocking_modal()
        && app.session_sidebar.is_none()
        && app.rename_mode.is_none()
        && !matches!(app.vim_mode, Some(VimMode::Normal))
        && (busy
            || matches!(
                app.status,
                AgentStatus::Thinking | AgentStatus::Streaming | AgentStatus::Executing(_, _)
            ));
    if esc_may_cancel_turn {
        return KeyEffect::Cancel;
    }

    if app.pending_approval.is_some() {
        return KeyEffect::Approval;
    }
    if app.pending_elicitation.is_some() {
        return KeyEffect::Elicitation;
    }
    if app.show_help_modal {
        return KeyEffect::Help;
    }
    if app.show_decisions_modal {
        return KeyEffect::Decisions;
    }
    if app.show_system_prompt_modal {
        return KeyEffect::SystemPrompt;
    }
    if app.upgrade_selection.is_some() {
        return KeyEffect::Upgrade;
    }
    if app.effort_selection.is_some()
        || app.provider_selection.is_some()
        || app.model_selection.is_some()
        || app.session_selection.is_some()
        || app.session_sidebar.is_some()
        || app.skill_selection.is_some()
        || app.mcp_selection.is_some()
    {
        return KeyEffect::Picker;
    }
    if app.search.active {
        return KeyEffect::Search;
    }
    if app.rename_mode.is_some() {
        return KeyEffect::Rename;
    }
    if app.vim_mode == Some(VimMode::Normal) && !app.input.starts_with('/') {
        return KeyEffect::Vim;
    }
    if key.code == KeyCode::Enter
        && !key.modifiers.contains(KeyModifiers::SHIFT)
        && super::is_complete_slash_command(&app.input)
    {
        return KeyEffect::Completion;
    }
    if has_completion(app) {
        return KeyEffect::Completion;
    }
    KeyEffect::Main
}

fn has_completion(app: &UiState) -> bool {
    if app.rename_mode.is_some() {
        return false;
    }
    if !crate::slash_commands::matching_slash_commands(&app.input).is_empty() {
        return true;
    }
    !app.mention_dismissed && crate::mention::find_mention(&app.input, app.cursor).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use harness_agent::agent::ExecutionMode;

    fn state() -> UiState {
        UiState::new(
            "model".into(),
            "/tmp".into(),
            false,
            ExecutionMode::Auto,
            Theme::Ansi,
        )
    }

    #[test]
    fn modal_keys_take_precedence_over_input() {
        let mut app = state();
        app.input = "/help".into();
        app.show_help_modal = true;
        let key = KeyEvent::from(KeyCode::Char('x'));
        assert_eq!(reduce_key(&app, key, false), KeyEffect::Help);
    }

    #[test]
    fn busy_escape_is_a_cancel_effect() {
        let mut app = state();
        app.status = AgentStatus::Thinking;
        let key = KeyEvent::from(KeyCode::Esc);
        assert_eq!(reduce_key(&app, key, true), KeyEffect::Cancel);
    }

    #[test]
    fn ordinary_input_is_the_main_effect() {
        let app = state();
        let key = KeyEvent::from(KeyCode::Char('x'));
        assert_eq!(reduce_key(&app, key, false), KeyEffect::Main);
    }
}
