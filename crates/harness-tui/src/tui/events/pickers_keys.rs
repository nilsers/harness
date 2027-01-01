//! Key handling for open picker modals: effort, model, session, sidebar, skill, upgrade.

use super::ActiveTask;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;

use harness_agent::agent::{AgentEvent, AgentHandle};

use super::super::commands::{
    apply_model_switch_to_app, fetch_models_for_provider, open_provider_picker,
};
use super::pickers::{
    apply_session_picker_action, handle_effort_picker_key, handle_mcp_picker_key,
    handle_model_picker_key, handle_provider_picker_key, handle_session_picker_key,
    handle_skill_picker_key, McpPickerAction, ModelPickerAction, SkillPickerAction,
};
use crate::state::{ToastLevel, UiState};

pub(super) async fn handle_picker_keys(
    app: &mut UiState,
    key: KeyEvent,
    agent: &AgentHandle,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) -> bool {
    if app.effort_selection.is_some() {
        if let Some(chosen_effort) = handle_effort_picker_key(&mut app.effort_selection, key) {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return true;
            }
            agent.set_reasoning_effort(chosen_effort).await;
            app.reasoning_effort = chosen_effort;
            app.persist_effort_pref(&app.model, chosen_effort);
            let label = chosen_effort.map(|e| e.as_str()).unwrap_or("default");
            app.show_toast(format!("Reasoning effort: {label}"), ToastLevel::Success);
        }
        return true;
    }

    if app.provider_selection.is_some() {
        if let Some(chosen_provider) = handle_provider_picker_key(&mut app.provider_selection, key)
        {
            if active_task.is_some() {
                app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                return true;
            }
            fetch_models_for_provider(app, agent, chosen_provider);
        }
        return true;
    }

    if app.model_selection.is_some() {
        match handle_model_picker_key(&mut app.model_selection, key) {
            ModelPickerAction::Select { model, provider } => {
                if active_task.is_some() {
                    app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
                    return true;
                }
                let outcome = match provider {
                    Some(ref p) if p.source_label != "current" => {
                        let out = agent
                            .set_provider_model(
                                p.base_url.clone(),
                                p.api_key.clone(),
                                p.is_mlx,
                                model.clone(),
                            )
                            .await;
                        if out.is_some() {
                            app.base_url = p.base_url.trim().trim_end_matches('/').to_string();
                            app.is_mlx = p.is_mlx;
                        }
                        out
                    }
                    _ => agent.set_model(model.clone()).await,
                };
                if let Some(outcome) = outcome {
                    app.reasoning_effort = agent.snapshot().reasoning_effort;
                    apply_model_switch_to_app(app, &model, outcome);
                }
            }
            ModelPickerAction::BackToProviders => {
                open_provider_picker(app);
            }
            ModelPickerAction::None => {}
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
                let registry = harness_agent::skills::SkillRegistry::load(&app.workdir);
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

    if app.mcp_selection.is_some() {
        let action = handle_mcp_picker_key(&mut app.mcp_selection, key);
        apply_mcp_picker_action(app, action, event_tx).await;
        return true;
    }
    false
}

async fn apply_mcp_picker_action(
    app: &mut UiState,
    action: McpPickerAction,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
) {
    match action {
        McpPickerAction::None => {}
        McpPickerAction::Refresh => {
            refresh_mcp_modal(app).await;
            let count = app
                .mcp_selection
                .as_ref()
                .map(|s| s.inventory.servers.len())
                .unwrap_or(0);
            app.show_toast(format!("Refreshed {count} MCP server(s)"), ToastLevel::Info);
        }
        McpPickerAction::LoginToggle(name) => {
            let server_info = app
                .mcp_selection
                .as_ref()
                .and_then(|s| s.inventory.find_server(&name))
                .map(|d| (d.state, d.transport.clone()));
            let Some((state, transport)) = server_info else {
                return;
            };
            let is_oauth = matches!(
                transport,
                harness_agent::mcp::McpTransportInfo::Http {
                    auth: harness_agent::mcp::McpHttpAuthKind::OAuth,
                    ..
                }
            );
            if !is_oauth {
                app.show_toast(
                    format!("MCP '{name}' does not use OAuth"),
                    ToastLevel::Warning,
                );
                return;
            }
            if state == harness_agent::mcp::McpServerStateKind::Up {
                let Some(mgr) = app.mcp.clone() else {
                    return;
                };
                match mgr.logout_server(&name).await {
                    Ok(true) => app.show_toast(format!("Signed out of '{name}'"), ToastLevel::Info),
                    Ok(false) => app.show_toast(
                        format!("No stored OAuth credentials for '{name}'"),
                        ToastLevel::Info,
                    ),
                    Err(err) => app.show_toast(format!("{err:#}"), ToastLevel::Warning),
                }
                refresh_mcp_modal(app).await;
            } else {
                app.mcp_selection = None;
                crate::mcp_commands::start_mcp_login(app, &name, true, event_tx);
            }
        }
        McpPickerAction::TrustToggle(name) => {
            let Some(mgr) = app.mcp.clone() else {
                return;
            };
            let server_info = app
                .mcp_selection
                .as_ref()
                .and_then(|s| s.inventory.find_server(&name))
                .map(|d| (d.state, d.source));
            let Some((state, source)) = server_info else {
                return;
            };
            if source.trusted_by_default() {
                app.show_toast(
                    format!("'{name}' is in global config and already trusted"),
                    ToastLevel::Info,
                );
                return;
            }
            if state == harness_agent::mcp::McpServerStateKind::AwaitingTrust {
                match mgr.trust_server(&name).await {
                    Ok(tools) => app.show_toast(
                        format!("Trusted '{name}' ({tools} tools)"),
                        ToastLevel::Success,
                    ),
                    Err(err) => app.show_toast(format!("{err:#}"), ToastLevel::Warning),
                }
            } else {
                match mgr.untrust_server(&name).await {
                    Ok(true) => {
                        app.show_toast(format!("Removed trust for '{name}'"), ToastLevel::Info)
                    }
                    Ok(false) => app.show_toast(
                        format!("No trust record stored for '{name}'"),
                        ToastLevel::Info,
                    ),
                    Err(err) => app.show_toast(format!("{err:#}"), ToastLevel::Warning),
                }
            }
            refresh_mcp_modal(app).await;
        }
        McpPickerAction::Reconnect(name) => {
            let Some(mgr) = app.mcp.clone() else {
                return;
            };
            match mgr.reconnect_server(&name).await {
                Ok(tools) => app.show_toast(
                    format!("Reconnected '{name}' ({tools} tools)"),
                    ToastLevel::Success,
                ),
                Err(err) => app.show_toast(format!("{err:#}"), ToastLevel::Warning),
            }
            refresh_mcp_modal(app).await;
        }
    }
}

async fn refresh_mcp_modal(app: &mut UiState) {
    let inv = app.mcp_inventory().await;
    let active_sign_in = app.pending_mcp_auth.as_ref().map(|p| p.server_name.clone());
    if let Some(ref mut sel) = app.mcp_selection {
        sel.inventory = inv;
        sel.active_sign_in = active_sign_in;
        sel.clamp_selection();
    }
}
