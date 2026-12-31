//! Agent event handling and session loading.

use super::ActiveTask;
use std::time::Instant;

use harness_agent::agent::{AgentEvent, AgentHandle};
use harness_agent::prefs::NotifyMode;
use harness_agent::session::TranscriptItem;
use harness_agent::tool::ToolKind;
use harness_agent::tool::ToolRoute;

use crate::state::{
    ActiveGoal, AgentStatus, PendingApproval, PendingElicitation, ToastLevel, UiState,
};
use harness_agent::agent::ExecutionMode;

pub(crate) fn handle_agent_event(
    app: &mut UiState,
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
            app.session_dirty = true;
        }
        AgentEvent::AssistantMessage(text) => {
            app.push_transcript(TranscriptItem::Assistant(text));
            app.session_dirty = true;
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
            app.show_help_modal = false;
            app.show_system_prompt_modal = false;
            app.show_decisions_modal = false;
            app.set_status(AgentStatus::AwaitingApproval);
            let pending = PendingApproval {
                kind,
                command,
                timeout_secs,
                warning,
                background,
                reply,
            };
            if app.pending_approval.is_some() {
                app.approval_queue.push_back(pending);
            } else {
                app.approval_scroll = 0;
                app.pending_approval = Some(pending);
            }
        }
        AgentEvent::RequestElicitation {
            server,
            tool,
            request,
            reply,
        } => {
            app.show_help_modal = false;
            app.show_system_prompt_modal = false;
            app.show_decisions_modal = false;
            app.set_status(AgentStatus::AwaitingApproval);
            let pending = PendingElicitation {
                server,
                tool,
                request,
                reply,
            };
            if app.pending_elicitation.is_some() {
                app.elicitation_queue.push_back(pending);
            } else {
                app.approval_scroll = 0;
                app.pending_elicitation = Some(pending);
            }
        }
        AgentEvent::Executing {
            kind,
            command,
            call_id,
        } => {
            app.tool_started_at = Some(Instant::now());
            app.live_tool_call_id = Some(call_id);
            app.clear_live_tool_output();
            if command.starts_with("[background] ") {
                app.active_jobs += 1;
            }
            app.set_status(AgentStatus::Executing(kind, command));
        }
        AgentEvent::ToolOutputChunk { call_id, chunk } => {
            // Concurrent batches interleave chunks; only the live call's
            // output feeds the live buffer. Other results still land in
            // the transcript via ToolResult.
            if app.live_tool_call_id.as_deref() == Some(call_id.as_str()) {
                app.push_live_tool_chunk(&chunk);
            }
            app.mark_unread_if_manual();
        }
        AgentEvent::ToolResult {
            kind,
            command,
            call_id,
            output,
            summary,
            images,
        } => {
            let is_live = app.live_tool_call_id.as_deref() == Some(call_id.as_str());
            let duration_ms = if is_live {
                app.tool_started_at
                    .take()
                    .map(|t| t.elapsed().as_millis() as u64)
            } else {
                None
            };
            if is_live {
                app.live_tool_call_id = None;
                app.clear_live_tool_output();
                app.set_status(AgentStatus::Idle);
            }
            app.push_transcript(TranscriptItem::ToolResult {
                kind,
                command,
                output,
                summary,
                duration_ms,
                images,
            });
            app.session_dirty = true;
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
            let stale_approve_all = app
                .pending_approve_all_epoch
                .take()
                .is_some_and(|ep| ep != app.mode_epoch);
            if matches!(app.mode, ExecutionMode::Plan | ExecutionMode::Yolo) || stale_approve_all {
                // Keep authoritative user mode and re-sync the agent in case an
                // in-flight ApproveAll raced with a user mode switch.
                app.sync_mode();
            } else {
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
        AgentEvent::DecisionsUpdated(decisions) => {
            let prev_len = app.decisions.entries().len();
            if decisions.entries().len() > prev_len {
                if let Some(latest) = decisions.entries().last() {
                    let (msg, level) = if latest.needs_human_approval() {
                        (
                            format!("Decision logged: {} (pending HITL · Ctrl+L)", latest.id),
                            ToastLevel::Warning,
                        )
                    } else {
                        (
                            format!("Decision logged: {} (Ctrl+L)", latest.id),
                            ToastLevel::Info,
                        )
                    };
                    app.show_toast(msg, level);
                }
            }
            app.decisions = decisions;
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
            app.session_dirty = true;
            app.mark_unread_if_manual();
        }
        AgentEvent::ProgressNudge { reminder, sent } => {
            let label = match reminder {
                harness_agent::agent::progress::Reminder::SilentResponseBurst => {
                    "silent for several rounds"
                }
                harness_agent::agent::progress::Reminder::SilentDuration => {
                    "silent for over a minute"
                }
            };
            app.push_transcript(TranscriptItem::System(format!(
                "Progress nudge sent ({label}; {sent}/{}).",
                harness_agent::agent::progress::MAX_REMINDERS_PER_TURN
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
                harness_agent::goal::display_summary(&summary)
            )));
            app.session_dirty = true;
            app.mark_unread_if_manual();
        }
        AgentEvent::GoalBlocked(reason) => {
            app.set_status(AgentStatus::Idle);
            app.active_goal = None;
            app.push_transcript(TranscriptItem::Error(format!("Goal blocked: {reason}")));
            app.session_dirty = true;
            app.mark_unread_if_manual();
        }
        AgentEvent::UpgradeAvailable { current, latest } => {
            app.upgrade_selection = Some(crate::state::UpgradeSelection::new_available(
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
            if let Some(ref handle) = app.agent {
                let snapshot = handle.snapshot();
                app.persist_session(snapshot.log);
            }
        }
        AgentEvent::JobFinished { .. } => {
            app.active_jobs = app.active_jobs.saturating_sub(1);
        }
        AgentEvent::McpAuthFinished {
            attempt_id,
            name,
            result,
        } => {
            let matches_active = app
                .pending_mcp_auth
                .as_ref()
                .is_some_and(|p| p.attempt_id == attempt_id);
            let superseded_by_newer = app
                .pending_mcp_auth
                .as_ref()
                .is_some_and(|p| p.attempt_id != attempt_id);
            if matches_active {
                app.pending_mcp_auth = None;
                if let Some(ref mut sel) = app.mcp_selection {
                    if sel.active_sign_in.as_deref() == Some(name.as_str()) {
                        sel.active_sign_in = None;
                    }
                }
            } else if superseded_by_newer {
                return false;
            } else if let Some(ref mut sel) = app.mcp_selection {
                if sel.active_sign_in.as_deref() == Some(name.as_str()) {
                    sel.active_sign_in = None;
                }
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
        AgentEvent::TurnFinished => {
            let track_snapshot = matches!(
                active_task,
                Some(ActiveTask::Turn {
                    track_snapshot: true,
                    ..
                })
            );
            if track_snapshot {
                if let Some(store) = app.snapshots.clone() {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        app.pending_snapshot_finish = Some(handle.spawn_blocking(move || {
                            store.finish_turn();
                        }));
                    }
                }
            }
            // Clear any stranded approval/elicitation modals so the UI never
            // stays trapped in a zombie modal once the turn is idle.
            app.approval_scroll = 0;
            if let Some(pending) = app.pending_approval.take() {
                let _ = pending
                    .reply
                    .send(harness_agent::agent::ApprovalDecision::Decline);
            }
            while let Some(pending) = app.approval_queue.pop_front() {
                let _ = pending
                    .reply
                    .send(harness_agent::agent::ApprovalDecision::Decline);
            }
            if let Some(pending) = app.pending_elicitation.take() {
                let _ = pending.reply.send(harness_agent::mcp::ElicitReply::Decline(
                    "turn finished".to_string(),
                ));
            }
            while let Some(pending) = app.elicitation_queue.pop_front() {
                let _ = pending.reply.send(harness_agent::mcp::ElicitReply::Decline(
                    "turn finished".to_string(),
                ));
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
        AgentEvent::BackgroundTaskFinished { task_gen } => {
            let matches_bg = matches!(
                active_task,
                Some(ActiveTask::Background { task_gen: g, .. }) if *g == task_gen
            );
            if !matches_bg {
                return false;
            }
            app.set_status(AgentStatus::Idle);
            app.tool_started_at = None;
            app.clear_live_tool_output();
            active_task.take();
            return true;
        }
        AgentEvent::UserShellDone {
            task_gen,
            command,
            output,
            success: _,
            duration_ms,
        } => {
            // Ignore stale completions from previously cancelled background shells.
            if task_gen != 0
                && !matches!(
                    active_task,
                    Some(ActiveTask::Background { task_gen: g, .. }) if *g == task_gen
                )
            {
                return false;
            }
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
pub(crate) async fn load_selected_session(
    app: &mut UiState,
    session_id: &str,
    agent: &AgentHandle,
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
            let total_tokens = loaded.usage.total_tokens;
            let loaded_for_agent = loaded.clone();
            app.apply_loaded_session(loaded);
            if let Some((tasks, context_tokens)) =
                agent.load_session(loaded_for_agent, total_tokens).await
            {
                app.tasks = tasks;
                app.show_tasks_drawer = false;
                app.context_tokens = context_tokens;
            }
        }
        Err(err) => {
            app.push_transcript(TranscriptItem::Error(format!("{err:#}")));
            app.scroll_to_bottom();
        }
    }
}

fn notify_turn_finished(app: &mut UiState) {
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

pub(crate) struct UserShellResult {
    pub(crate) task_gen: u64,
    pub(crate) command: String,
    pub(crate) output: harness_agent::tool::ToolOutput,
    pub(crate) success: bool,
    pub(crate) duration_ms: u64,
}

pub(crate) async fn handle_user_shell_done(
    app: &mut UiState,
    result: UserShellResult,
    agent: &AgentHandle,
    active_task: &mut Option<ActiveTask>,
) -> bool {
    let UserShellResult {
        task_gen,
        command,
        output,
        success,
        duration_ms,
    } = result;
    if task_gen != 0
        && !matches!(
            active_task,
            Some(ActiveTask::Background { task_gen: g, .. }) if *g == task_gen
        )
    {
        return false;
    }
    active_task.take();
    app.set_status(AgentStatus::Idle);
    app.tool_started_at = None;
    app.clear_live_tool_output();
    if success {
        let content = format!("$ {command}\n{}", output.format_for_llm());
        agent.inject_user_context(content).await;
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
