use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;

use crate::agent::{Agent, AgentEvent, ApprovalDecision, ExecutionMode};
use crate::llm::LlmClient;
use crate::session::TranscriptItem;
use crate::tool::ToolKind;

use super::clipboard::CopyTarget;
use super::commands::handle_slash_command;
use super::state::{ActiveGoal, AgentStatus, App, MouseSelection, PendingApproval};

pub(super) async fn handle_key_event<C: LlmClient + 'static>(
    app: &mut App,
    key: KeyEvent,
    agent: &Arc<Mutex<Agent<C>>>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    active_task: &mut Option<JoinHandle<()>>,
) {
    // Cancel active task on Ctrl+C (unless in a modal).
    if key.modifiers == KeyModifiers::CONTROL
        && key.code == KeyCode::Char('c')
        && app.pending_approval.is_none()
        && app.session_selection.is_none()
        && app.rename_mode.is_none()
    {
        if let Some(handle) = active_task.take() {
            handle.abort();
            app.status = AgentStatus::Idle;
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

    // Handle modals first.
    if app.pending_approval.is_some() {
        handle_approval_key(app, key);
        return;
    }

    if app.session_selection.is_some() {
        handle_session_selection_key(app, key);
        return;
    }

    if let Some(session_id) = app.rename_mode.clone() {
        if key.code == KeyCode::Enter {
            let new_title = app.input.trim().to_string();
            if new_title.is_empty() {
                app.transcript
                    .push(TranscriptItem::Error("Title cannot be empty.".to_string()));
            } else if let Some(ref store) = app.session_store {
                match store.rename(&session_id, &new_title) {
                    Ok(()) => {
                        let snapshot = agent.lock().await.messages().to_vec();
                        app.persist_session(snapshot);
                        app.transcript.push(TranscriptItem::System(format!(
                            "Session {} renamed to \"{}\".",
                            session_id, new_title
                        )));
                    }
                    Err(err) => {
                        app.transcript.push(TranscriptItem::Error(err.to_string()));
                    }
                }
            } else {
                app.transcript.push(TranscriptItem::Error(
                    "Session storage is unavailable.".to_string(),
                ));
            }
            app.rename_mode = None;
            app.input.clear();
            app.cursor = 0;
            app.scroll_to_bottom();
            return;
        }
        if key.code == KeyCode::Esc {
            app.rename_mode = None;
            app.input.clear();
            app.cursor = 0;
            return;
        }
    }

    // Slash command mode.
    if key.code == KeyCode::Enter && app.input.starts_with('/') {
        let cmd_line = std::mem::take(&mut app.input);
        app.cursor = 0;
        handle_slash_command(app, &cmd_line, agent, event_tx, active_task).await;
        return;
    }

    // Normal input handling.
    match key.code {
        KeyCode::Enter => {
            if app.pending_approval.is_some() || app.session_selection.is_some() {
                return;
            }
            let input = std::mem::take(&mut app.input);
            if input.is_empty() {
                return;
            }
            app.history.push(input.clone());
            app.history_idx = None;
            app.transcript.push(TranscriptItem::User(input.clone()));
            app.session.set_title_from_prompt_if_default(&input);
            app.session_dirty = true;
            app.input.clear();
            app.cursor = 0;
            app.status = AgentStatus::Thinking;

            let agent_clone = Arc::clone(agent);
            let tx_clone = event_tx.clone();
            let handle = tokio::spawn(async move {
                let mut guard = agent_clone.lock().await;
                guard.run_turn(&input, tx_clone).await;
            });
            *active_task = Some(handle);
        }
        KeyCode::Esc => {
            if app.pending_approval.take().is_some() {
                app.status = AgentStatus::Idle;
            }
            if app.session_selection.take().is_some() {
                app.scroll_to_bottom();
            }
            if app.rename_mode.take().is_some() {
                app.input.clear();
                app.cursor = 0;
            }
        }
        KeyCode::BackTab => {
            if app.pending_approval.is_none() && app.session_selection.is_none() {
                app.toggle_plan_mode();
                let mut guard = agent.lock().await;
                if app.mode == ExecutionMode::Plan {
                    guard.enter_plan_mode();
                } else {
                    guard.exit_plan_mode();
                }
            }
        }
        KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
            app.toggle_auto_approve();
        }
        KeyCode::Char('d') if key.modifiers == KeyModifiers::CONTROL => {
            app.should_quit = true;
        }
        KeyCode::Char('y') if key.modifiers == KeyModifiers::CONTROL => {
            app.copy_output(CopyTarget::All);
        }
        KeyCode::Char(c) => {
            app.insert_char(c);
        }
        KeyCode::Backspace => {
            app.backspace();
        }
        KeyCode::Delete => {
            app.delete_char();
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
        KeyCode::Home => {
            app.cursor = 0;
        }
        KeyCode::End => {
            app.cursor = app.input.chars().count();
        }
        KeyCode::PageUp => {
            app.scroll_up(5);
        }
        KeyCode::PageDown => {
            app.scroll_down(5);
        }
        KeyCode::Up => {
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
    let decision = match key.code {
        KeyCode::Enter | KeyCode::Char('y') => ApprovalDecision::Approve,
        KeyCode::Char('a') => ApprovalDecision::ApproveAll,
        KeyCode::Char('n') | KeyCode::Esc => ApprovalDecision::Decline,
        _ => return,
    };
    if let Some(approval) = app.pending_approval.take() {
        let _ = approval.reply.send(decision);
        app.status = AgentStatus::Idle;
    }
}

fn handle_session_selection_key(app: &mut App, key: KeyEvent) {
    let Some(ref mut sel) = app.session_selection else {
        return;
    };
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if sel.selected_index > 0 {
                sel.selected_index -= 1;
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if sel.selected_index + 1 < sel.sessions.len() {
                sel.selected_index += 1;
            }
        }
        KeyCode::Enter => {
            if sel.selected_index < sel.sessions.len() {
                app.session_selection = None;
            }
        }
        KeyCode::Esc => {
            app.session_selection = None;
        }
        _ => {}
    }
}

pub(super) fn handle_agent_event(
    app: &mut App,
    ev: AgentEvent,
    active_task: &mut Option<JoinHandle<()>>,
) -> bool {
    match ev {
        AgentEvent::Thinking => {
            app.status = AgentStatus::Thinking;
        }
        AgentEvent::AssistantDelta(delta) => {
            app.status = AgentStatus::Streaming;
            app.streaming_content.push_str(&delta);
        }
        AgentEvent::ReasoningDelta(delta) => {
            app.status = AgentStatus::Streaming;
            app.streaming_reasoning.push_str(&delta);
        }
        AgentEvent::AssistantMessageDone => {
            app.flush_streaming();
        }
        AgentEvent::AssistantMessage(text) => {
            app.transcript.push(TranscriptItem::Assistant(text));
        }
        AgentEvent::RequestApproval {
            kind,
            command,
            timeout_secs,
            warning,
            reply,
        } => {
            app.status = AgentStatus::AwaitingApproval;
            app.pending_approval = Some(PendingApproval {
                kind,
                command,
                timeout_secs,
                warning,
                reply,
            });
        }
        AgentEvent::Executing { kind, command } => {
            app.status = AgentStatus::Executing(kind, command);
        }
        AgentEvent::ToolResult {
            kind,
            command,
            output,
        } => {
            app.status = AgentStatus::Idle;
            app.transcript.push(TranscriptItem::ToolResult {
                kind,
                command,
                output,
            });
        }
        AgentEvent::ToolDeclined { kind, command } => {
            app.status = AgentStatus::Idle;
            app.transcript
                .push(TranscriptItem::ToolDeclined { kind, command });
        }
        AgentEvent::ToolBlockedInPlanMode {
            kind,
            command,
            reason,
        } => {
            app.status = AgentStatus::Idle;
            app.transcript.push(TranscriptItem::ToolBlocked {
                kind,
                command,
                reason,
            });
        }
        AgentEvent::UsageUpdated(usage) => {
            app.prompt_tokens = usage.prompt_tokens;
            app.completion_tokens = usage.completion_tokens;
            app.total_tokens = usage.total_tokens;
        }
        AgentEvent::AutoApproveChanged(is_auto) => {
            if is_auto {
                app.mode = ExecutionMode::Auto;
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
            app.status = AgentStatus::Thinking;
        }
        AgentEvent::ContextCompacted {
            before: _,
            after: _,
        } => {}
        AgentEvent::GoalVerifying => {
            app.status =
                AgentStatus::Executing(ToolKind::ExecuteCode, "[verification]".to_string());
        }
        AgentEvent::GoalCompleted(summary) => {
            app.status = AgentStatus::Idle;
            app.active_goal = None;
            app.transcript
                .push(TranscriptItem::System(format!("Goal completed: {summary}")));
        }
        AgentEvent::GoalBlocked(reason) => {
            app.status = AgentStatus::Idle;
            app.active_goal = None;
            app.transcript
                .push(TranscriptItem::Error(format!("Goal blocked: {reason}")));
        }
        AgentEvent::TurnFinished => {
            app.status = AgentStatus::Idle;
            active_task.take();
            return true;
        }
        AgentEvent::Error(err) => {
            app.status = AgentStatus::Idle;
            app.transcript.push(TranscriptItem::Error(err));
        }
    }
    false
}

pub(super) fn handle_mouse_event(app: &mut App, mouse: MouseEvent) {
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            app.scroll_up(1);
        }
        MouseEventKind::ScrollDown => {
            app.scroll_down(1);
        }
        MouseEventKind::Down(_) => {
            app.selection = Some(MouseSelection {
                anchor: (mouse.column, mouse.row),
                focus: (mouse.column, mouse.row),
            });
        }
        MouseEventKind::Drag(_) | MouseEventKind::Up(_) => {
            if let Some(ref mut sel) = app.selection {
                sel.focus = (mouse.column, mouse.row);
            }
        }
        _ => {}
    }
}
