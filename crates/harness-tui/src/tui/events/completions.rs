//! Slash-command and @-mention completion key handling.

use super::ActiveTask;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

use harness_core::agent::{Agent, AgentEvent};
use harness_core::llm::LlmClient;

use super::super::commands::{handle_slash_command, matching_slash_commands};
use super::super::mention::find_mention;
use super::super::state::App;
use super::{apply_mention_completion, is_complete_slash_command, refresh_mention};

pub(super) async fn handle_completion_keys<C: LlmClient + 'static>(
    app: &mut App,
    key: KeyEvent,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<ActiveTask>,
) -> bool {
    let slash_matches = if app.rename_mode.is_none() {
        matching_slash_commands(&app.input)
    } else {
        Vec::new()
    };
    let mention_active = slash_matches.is_empty()
        && app.rename_mode.is_none()
        && !app.mention_dismissed
        && find_mention(&app.input, app.cursor).is_some();
    if mention_active {
        match key.code {
            KeyCode::Up | KeyCode::Down => {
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
                    return true;
                }
            }
            KeyCode::Tab | KeyCode::Char(' ') => {
                if let Some(mention) = refresh_mention(app) {
                    let clamped = app.mention_selected.min(mention.candidates.len() - 1);
                    let candidate = mention.candidates[clamped].clone();
                    apply_mention_completion(app, &mention, &candidate);
                    return true;
                }
            }
            KeyCode::Enter if !key.modifiers.contains(KeyModifiers::SHIFT) => {
                if let Some(mention) = refresh_mention(app) {
                    let clamped = app.mention_selected.min(mention.candidates.len() - 1);
                    let candidate = mention.candidates[clamped].clone();
                    apply_mention_completion(app, &mention, &candidate);
                    return true;
                }
            }
            KeyCode::Esc => {
                if refresh_mention(app).is_some() {
                    app.mention_dismissed = true;
                    app.mention_cache = None;
                    app.mention_selected = 0;
                    return true;
                }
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
                return true;
            }
            KeyCode::Up => {
                app.slash_selected = if clamped_idx == 0 {
                    slash_matches.len() - 1
                } else {
                    clamped_idx - 1
                };
                return true;
            }
            KeyCode::Down => {
                app.slash_selected = (clamped_idx + 1) % slash_matches.len();
                return true;
            }
            KeyCode::Enter => {
                let spec = slash_matches[clamped_idx];
                if app.input != spec.name {
                    if spec.takes_args {
                        app.input = format!("{} ", spec.name);
                        app.cursor = app.input.chars().count();
                        app.slash_selected = 0;
                        return true;
                    }
                    app.input = spec.name.to_string();
                }
            }
            _ => {}
        }
    }

    if key.code == KeyCode::Enter
        && !key.modifiers.contains(KeyModifiers::SHIFT)
        && app.input.starts_with('/')
        && is_complete_slash_command(&app.input)
    {
        let cmd_line = std::mem::take(&mut app.input);
        app.cursor = 0;
        app.slash_selected = 0;
        handle_slash_command(app, &cmd_line, agent, event_tx, active_task).await;
        return true;
    }
    false
}
