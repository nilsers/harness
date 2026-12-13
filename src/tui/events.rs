use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;

use crate::agent::{Agent, AgentEvent, ApprovalDecision, ExecutionMode};
use crate::llm::LlmClient;
use crate::session::TranscriptItem;
use crate::tool::ToolKind;

use super::clipboard::CopyTarget;
use super::commands::{handle_slash_command, matching_slash_commands};
use super::state::{ActiveGoal, AgentStatus, App, MouseSelection, PendingApproval, ScrollState};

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

    // Handle modals first.
    if app.pending_approval.is_some() {
        handle_approval_key(app, key);
        return;
    }

    if app.session_selection.is_some() {
        if let Some(chosen_id) = handle_session_picker_key(&mut app.session_selection, key) {
            load_selected_session(app, &chosen_id, agent).await;
        }
        return;
    }

    if app.session_sidebar.is_some() {
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('s') {
            app.session_sidebar = None;
            return;
        }
        if let Some(chosen_id) = handle_session_picker_key(&mut app.session_sidebar, key) {
            load_selected_session(app, &chosen_id, agent).await;
        }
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

    // Multi-line newline insertion (Shift+Enter, Alt+Enter, or Ctrl+J).
    if ((key.code == KeyCode::Enter
        && (key.modifiers.contains(KeyModifiers::SHIFT)
            || key.modifiers.contains(KeyModifiers::ALT)))
        || (key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('j')))
        && app.rename_mode.is_none()
    {
        app.insert_char('\n');
        return;
    }

    // Slash command autocomplete navigation & Tab completion.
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

    // Slash command mode.
    if key.code == KeyCode::Enter && app.input.starts_with('/') {
        let cmd_line = std::mem::take(&mut app.input);
        app.cursor = 0;
        app.slash_selected = 0;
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
            if app.pending_approval.take().is_some() {
                app.set_status(AgentStatus::Idle);
            }
            if app.session_selection.take().is_some() {
                app.scroll_to_bottom();
            }
            if app.rename_mode.take().is_some() {
                app.input.clear();
                app.cursor = 0;
            } else if app.input.is_empty() {
                if let Some(queued) = app.queued_messages.pop_back() {
                    app.cursor = queued.chars().count();
                    app.input = queued;
                }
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
        KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => {
            app.expand_details = !app.expand_details;
        }
        KeyCode::Char('p') if key.modifiers == KeyModifiers::CONTROL => {
            app.show_system_prompt_modal = !app.show_system_prompt_modal;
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
        app.set_status(AgentStatus::Idle);
    }
}

fn handle_session_picker_key(
    picker: &mut Option<super::state::SessionSelection>,
    key: KeyEvent,
) -> Option<String> {
    let sel = picker.as_mut()?;
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if sel.selected_index > 0 {
                sel.selected_index -= 1;
            }
            None
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if sel.selected_index + 1 < sel.sessions.len() {
                sel.selected_index += 1;
            }
            None
        }
        KeyCode::Enter => {
            let chosen = sel.sessions.get(sel.selected_index).map(|s| s.id.clone());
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
            drop(guard);
            app.apply_loaded_session(loaded);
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
            reply,
        } => {
            app.set_status(AgentStatus::AwaitingApproval);
            app.pending_approval = Some(PendingApproval {
                kind,
                command,
                timeout_secs,
                warning,
                reply,
            });
        }
        AgentEvent::Executing { kind, command } => {
            app.tool_started_at = Some(Instant::now());
            app.set_status(AgentStatus::Executing(kind, command));
        }
        AgentEvent::ToolResult {
            kind,
            command,
            output,
        } => {
            let duration_ms = app
                .tool_started_at
                .take()
                .map(|t| t.elapsed().as_millis() as u64);
            app.set_status(AgentStatus::Idle);
            app.push_transcript(TranscriptItem::ToolResult {
                kind,
                command,
                output,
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
        AgentEvent::TurnFinished => {
            app.set_status(AgentStatus::Idle);
            app.tool_started_at = None;
            app.reasoning_started_at = None;
            active_task.take();
            return true;
        }
        AgentEvent::Error(err) => {
            app.set_status(AgentStatus::Idle);
            app.tool_started_at = None;
            app.reasoning_started_at = None;
            app.push_transcript(TranscriptItem::Error(err));
            app.mark_unread_if_manual();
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
