//! Key handling for open picker modals: effort, model, session, sidebar, skill, upgrade.

use super::ActiveTask;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

use harness_core::agent::{Agent, AgentEvent};
use harness_core::llm::LlmClient;

use super::super::commands::apply_model_switch_to_app;
use super::super::state::{App, ToastLevel};
use super::pickers::{
    apply_session_picker_action, handle_effort_picker_key, handle_model_picker_key,
    handle_session_picker_key, handle_skill_picker_key, SkillPickerAction,
};

pub(super) async fn handle_picker_keys<C: LlmClient + 'static>(
    app: &mut App,
    key: KeyEvent,
    agent: &Arc<Mutex<Agent<C>>>,
    _event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) -> bool {
    if app.effort_selection.is_some() {
        if let Some(chosen_effort) = handle_effort_picker_key(&mut app.effort_selection, key) {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return true;
            }
            agent.lock().await.set_reasoning_effort(chosen_effort);
            app.reasoning_effort = chosen_effort;
            app.persist_effort_pref(&app.model, chosen_effort);
            let label = chosen_effort.map(|e| e.as_str()).unwrap_or("default");
            app.show_toast(format!("Reasoning effort: {label}"), ToastLevel::Success);
        }
        return true;
    }

    if app.model_selection.is_some() {
        if let Some(chosen_model) = handle_model_picker_key(&mut app.model_selection, key) {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return true;
            }
            let mut agent = agent.lock().await;
            let outcome = agent.set_model(chosen_model.clone());
            app.reasoning_effort = agent.reasoning_effort();
            apply_model_switch_to_app(app, &chosen_model, outcome);
        }
        return true;
    }

    if app.session_selection.is_some() {
        let action = handle_session_picker_key(&mut app.session_selection, key);
        apply_session_picker_action(app, action, agent, active_task, false).await;
        return true;
    }

    if app.session_sidebar.is_some() {
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('s') {
            app.session_sidebar = None;
            return true;
        }
        let action = handle_session_picker_key(&mut app.session_sidebar, key);
        apply_session_picker_action(app, action, agent, active_task, true).await;
        return true;
    }

    if app.skill_selection.is_some() {
        let chosen = handle_skill_picker_key(&mut app.skill_selection, key);
        match chosen {
            SkillPickerAction::Reload => {
                let registry = harness_core::skills::SkillRegistry::load(&app.workdir);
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
        return true;
    }
    false
}
