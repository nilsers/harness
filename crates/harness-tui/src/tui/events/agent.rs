//! Agent event handling and session loading.

use super::ActiveTask;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;

use harness_core::agent::{Agent, AgentEvent};
use harness_core::llm::LlmClient;
use harness_core::prefs::NotifyMode;
use harness_core::session::TranscriptItem;
use harness_core::tool::ToolKind;
use harness_core::tool::ToolRoute;

use super::super::state::{
    ActiveGoal, AgentStatus, App, PendingApproval, PendingElicitation, ToastLevel,
};
use harness_core::agent::ExecutionMode;

pub(crate) fn handle_agent_event(
    app: &mut App,
    ev: AgentEvent,
    active_task: &mut Option<ActiveTask>,
) -> bool {
    match ev {
        AgentEvent::Thinking => {
            app.set_status(AgentStatus::Thinking);
        }
        AgentEvent::AssistantDelta(delta) => {
            if app.stream_started_at.is_none() {
                app.stream_started_at = Some(Instant::now());
                app.stream_start_tokens = app.completion_tokens;
            }
            app.set_status(AgentStatus::Streaming);
            app.streaming_content.push_str(&delta);
            app.mark_unread_if_manual();
        }
        AgentEvent::ReasoningDelta(delta) => {
            if app.stream_started_at.is_none() {
                app.stream_started_at = Some(Instant::now());
                app.stream_start_tokens = app.completion_tokens;
            }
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
        AgentEvent::RequestElicitation {
            server,
            tool,
            request,
            reply,
        } => {
            app.set_status(AgentStatus::AwaitingApproval);
            app.pending_elicitation = Some(PendingElicitation {
                server,
                tool,
                request,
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
            images,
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
                images,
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
        AgentEvent::ToolBlockedByHook { tool_name, reason } => {
            app.tool_started_at = None;
            app.set_status(AgentStatus::Idle);
            app.push_transcript(TranscriptItem::ToolBlockedByHook { tool_name, reason });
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
        AgentEvent::TasksUpdated(tasks) => {
            app.tasks = tasks;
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
        AgentEvent::ProgressNudge { reminder, sent } => {
            let label = match reminder {
                harness_core::agent::progress::Reminder::SilentResponseBurst => {
                    "silent for several rounds"
                }
                harness_core::agent::progress::Reminder::SilentDuration => {
                    "silent for over a minute"
                }
            };
            app.push_transcript(TranscriptItem::System(format!(
                "Progress nudge sent ({label}; {sent}/{}).",
                harness_core::agent::progress::MAX_REMINDERS_PER_TURN
            )));
            app.mark_unread_if_manual();
        }
        AgentEvent::GoalVerifying => {
            app.set_status(AgentStatus::Executing(
                ToolRoute::Builtin(ToolKind::ExecuteCode),
                "[verification]".to_string(),
            ));
        }
        AgentEvent::GoalCompleted(summary) => {
            app.set_status(AgentStatus::Idle);
            app.active_goal = None;
            app.push_transcript(TranscriptItem::System(format!(
                "Goal completed: {}",
                harness_core::goal::display_summary(&summary)
            )));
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
        AgentEvent::JobFinished { .. } => {
            app.active_jobs = app.active_jobs.saturating_sub(1);
        }
        AgentEvent::McpAuthFinished { name, result } => {
            if app
                .pending_mcp_auth
                .as_ref()
                .is_some_and(|p| p.server_name == name)
            {
                app.pending_mcp_auth = None;
            }
            match result {
                Ok(tool_count) => {
                    let tool_word = if tool_count == 1 { "tool" } else { "tools" };
                    let msg = format!(
                        "Signed in to MCP server '{name}' ({tool_count} {tool_word} available)."
                    );
                    app.push_transcript(TranscriptItem::System(msg));
                    app.show_toast(
                        format!("MCP '{name}': signed in ({tool_count} {tool_word})"),
                        ToastLevel::Success,
                    );
                }
                Err(err) => {
                    app.push_transcript(TranscriptItem::Error(format!(
                        "MCP sign-in failed for '{name}': {err}"
                    )));
                    app.show_toast(format!("MCP '{name}' sign-in failed"), ToastLevel::Warning);
                }
            }
            app.mark_unread_if_manual();
        }
        AgentEvent::CodeIndexFinished { result } => {
            app.code_indexing = false;
            match result {
                Ok(summary) => {
                    app.push_transcript(TranscriptItem::System(summary));
                    app.show_toast("SCIP index updated", ToastLevel::Success);
                }
                Err(err) => {
                    app.push_transcript(TranscriptItem::Error(format!(
                        "SCIP index run failed: {err}"
                    )));
                    app.show_toast("SCIP index run failed", ToastLevel::Warning);
                }
            }
            app.mark_unread_if_manual();
        }
        AgentEvent::TurnFinished => {
            if let Some(store) = app.snapshots.clone() {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn_blocking(move || {
                        store.finish_turn();
                    });
                }
            }
            notify_turn_finished(app);
            app.set_status(AgentStatus::Idle);
            app.tool_started_at = None;
            app.reasoning_started_at = None;
            app.stream_started_at = None;
            app.clear_live_tool_output();
            active_task.take();
            return true;
        }
        AgentEvent::UserShellDone {
            command,
            output,
            success: _,
            duration_ms,
        } => {
            // Fallback for callers without agent access (tests): transcript only.
            // The main loop intercepts UserShellDone and injects on success.
            active_task.take();
            app.set_status(AgentStatus::Idle);
            app.tool_started_at = None;
            app.clear_live_tool_output();
            app.push_transcript(TranscriptItem::ToolResult {
                kind: ToolRoute::Builtin(ToolKind::Bash),
                command,
                output,
                summary: None,
                duration_ms: Some(duration_ms),
                images: Vec::new(),
            });
            app.session_dirty = true;
            app.mark_unread_if_manual();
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
pub(crate) async fn load_selected_session<C: LlmClient + 'static>(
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
            if loaded.id == app.session.id {
                return;
            }
            let id = loaded.id.clone();
            let msgs = loaded.messages.clone();
            let total_tokens = loaded.usage.total_tokens;
            app.apply_loaded_session(loaded);
            let mut guard = agent.lock().await;
            guard.load_messages(msgs);
            guard.set_cumulative_tokens(total_tokens);
            guard.bind_task_session(id, harness_core::tasks::TaskStore::global().ok());
            app.tasks = guard.tasks().clone();
            app.show_tasks_drawer = false;
            app.context_tokens = guard.context_tokens();
        }
        Err(err) => {
            app.push_transcript(TranscriptItem::Error(format!("{err:#}")));
            app.scroll_to_bottom();
        }
    }
}

fn notify_turn_finished(app: &mut App) {
    let Some(started) = app.turn_started_at.take() else {
        return;
    };
    let elapsed = started.elapsed();
    if elapsed.as_secs() < 30 || app.notify_mode == NotifyMode::Off {
        return;
    }
    match app.notify_mode {
        NotifyMode::System if cfg!(target_os = "macos") => {
            let _ = std::process::Command::new("osascript")
                .arg("-e")
                .arg("display notification \"Turn finished\" with title \"Harness\"")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
        _ => {
            use std::io::Write;
            let _ = std::io::stdout().write_all(b"\x07");
            let _ = std::io::stdout().flush();
        }
    }
}

pub(crate) async fn handle_user_shell_done<C: LlmClient + 'static>(
    app: &mut App,
    command: String,
    output: harness_core::tool::ToolOutput,
    success: bool,
    duration_ms: u64,
    agent: &Arc<Mutex<Agent<C>>>,
    active_task: &mut Option<ActiveTask>,
) -> bool {
    active_task.take();
    app.set_status(AgentStatus::Idle);
    app.tool_started_at = None;
    app.clear_live_tool_output();
    if success {
        let content = format!("$ {command}\n{}", output.format_for_llm());
        let mut guard = agent.lock().await;
        guard.inject_user_context(content);
    }
    app.push_transcript(TranscriptItem::ToolResult {
        kind: ToolRoute::Builtin(ToolKind::Bash),
        command,
        output,
        summary: None,
        duration_ms: Some(duration_ms),
        images: Vec::new(),
    });
    app.session_dirty = true;
    app.mark_unread_if_manual();
    true
}
