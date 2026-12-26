//! Slash commands for session management and input history.

use super::super::events::{load_selected_session, ActiveTask};

use harness_agent::agent::AgentHandle;
use harness_agent::session::{Session, TranscriptItem};
use harness_agent::tasks::{TaskList, TaskStore};

use super::super::clipboard::CopyTarget;
use crate::state::{SessionSelection, ToastLevel, UiState};

pub(super) fn sessions_cmd(app: &mut UiState) {
    app.toggle_session_sidebar();
}
pub(super) fn copy_cmd(app: &mut UiState, rest: &str) {
    let target = match rest.trim().to_ascii_lowercase().as_str() {
        "all" => CopyTarget::All,
        "tool" => CopyTarget::LastTool,
        "code" => CopyTarget::LastCodeBlock,
        _ => CopyTarget::LastAssistant,
    };
    app.copy_output(target);
}

pub(super) async fn resume_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    let rest = rest.trim();
    let Some(ref store) = app.session_store else {
        app.push_transcript(TranscriptItem::Error(
            "Session storage is unavailable.".to_string(),
        ));
        app.scroll_to_bottom();
        return;
    };
    if rest.is_empty() {
        match store.list() {
            Ok(list) => {
                if list.is_empty() {
                    app.push_transcript(TranscriptItem::Error(
                        "No saved sessions found.".to_string(),
                    ));
                } else {
                    app.session_selection =
                        Some(SessionSelection::new(list, app.session.id.clone()));
                }
            }
            Err(err) => {
                app.push_transcript(TranscriptItem::Error(format!("{err:#}")));
            }
        }
        app.scroll_to_bottom();
        return;
    }
    if active_task.is_some() {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }
    load_selected_session(app, rest, agent).await;
}

pub(super) async fn new_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    active_task: &mut Option<ActiveTask>,
) {
    if active_task.is_some() {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }
    app.session = Session::new(app.model.clone(), app.workdir.clone());
    agent.clear_history().await;
    agent
        .bind_task_session(app.session.id.clone(), TaskStore::global().ok())
        .await;
    app.tasks = TaskList::default();
    app.show_tasks_drawer = false;
    app.tasks_bar_area = None;
    app.session_dirty = false;
    app.session_persisted = false;
    app.transcript.clear();
    app.transcript_timestamps.clear();
    app.expanded_items.clear();
    app.reset_transient_session_state();
    app.snapshots = harness_agent::snapshots::SnapshotStore::for_workdir(&app.workdir);
    app.scroll_to_bottom();
    app.prompt_tokens = 0;
    app.completion_tokens = 0;
    app.total_tokens = 0;
    app.context_tokens = 0;
    app.session_cost = 0.0;
    app.turn_count = 0;
    app.refresh_recent_sessions();
    app.push_transcript(TranscriptItem::System(format!(
        "Started new session {}.",
        app.session.id
    )));
}

pub(super) async fn rename_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    active_task: &mut Option<ActiveTask>,
    rest: &str,
) {
    if rest.is_empty() {
        app.push_transcript(TranscriptItem::Error(
            "Usage: /rename <new title>".to_string(),
        ));
        app.scroll_to_bottom();
        return;
    }
    app.session.set_manual_title(rest.to_string());
    app.session_dirty = true;
    if active_task.is_none() {
        let snapshot = agent.snapshot();
        app.persist_session(snapshot.log);
    }
    app.push_transcript(TranscriptItem::System(format!(
        "Renamed session {} to \"{}\".",
        app.session.id, app.session.title
    )));
    app.scroll_to_bottom();
}

pub(super) async fn clear_cmd(
    app: &mut UiState,
    agent: &AgentHandle,
    active_task: &mut Option<ActiveTask>,
) {
    if active_task.is_some() {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }
    agent.clear_tasks().await;
    agent.clear_history().await;
    app.tasks = TaskList::default();
    app.show_tasks_drawer = false;
    app.tasks_bar_area = None;
    app.transcript.clear();
    app.transcript_timestamps.clear();
    app.expanded_items.clear();
    app.selection = None;
    app.search = Default::default();
    app.prompt_tokens = 0;
    app.completion_tokens = 0;
    app.total_tokens = 0;
    app.context_tokens = 0;
    app.session_cost = 0.0;
    app.session_dirty = true;
    app.scroll_to_bottom();
    app.push_transcript(TranscriptItem::System("Conversation cleared.".to_string()));
}
pub(super) fn history_cmd(app: &mut UiState, rest: &str) {
    let count = rest
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|&n| n > 0)
        .unwrap_or(20);
    let history_len = app.history.len();
    let start = history_len.saturating_sub(count);
    let entries = &app.history[start..];
    if entries.is_empty() {
        app.push_transcript(TranscriptItem::System("No input history yet.".to_string()));
    } else {
        let mut lines = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            let num = start + i + 1;
            let display = if entry.chars().count() > 120 {
                format!("{}...", entry.chars().take(120).collect::<String>())
            } else {
                entry.clone()
            };
            lines.push(format!("  {num:>4}. {display}"));
        }
        let shown = entries.len();
        let total = app.history.len();
        let msg = format!(
            "Input history (showing {shown} of {total}):\n{}",
            lines.join("\n")
        );
        app.push_transcript(TranscriptItem::System(msg));
    }
    app.scroll_to_bottom();
}

pub(super) async fn undo_cmd(app: &mut UiState, active_task: &Option<ActiveTask>, rest: &str) {
    if active_task.is_some() {
        app.show_toast("Wait for current turn to finish", ToastLevel::Warning);
        return;
    }
    if let Some(pending) = app.pending_snapshot_finish.take() {
        let _ = pending.await;
    }
    let Some(store) = app.snapshots.clone() else {
        app.push_transcript(TranscriptItem::Error(
            "Snapshot store is unavailable for this folder.".to_string(),
        ));
        app.scroll_to_bottom();
        return;
    };
    let n: usize = rest.trim().parse().ok().filter(|&n| n > 0).unwrap_or(1);
    let outcome = tokio::task::spawn_blocking(move || store.undo_last_turns(n)).await;
    let outcome = match outcome {
        Ok(res) => res,
        Err(err) => Err(harness_agent::snapshots::RestoreError::GitFailed(format!(
            "undo task failed: {err}"
        ))),
    };
    match outcome {
        Ok(outcome) => {
            if outcome.changes.is_empty() {
                app.push_transcript(TranscriptItem::System(
                    "Undo completed; no files were changed.".to_string(),
                ));
            } else {
                let mut lines = Vec::new();
                for change in &outcome.changes {
                    lines.push(format!("  {} {}", change.status.label(), change.path));
                }
                let word = if outcome.changes.len() == 1 {
                    "file"
                } else {
                    "files"
                };
                let mut msg = format!(
                    "Restored {} {} to the state before the last {} turn(s):\n{}",
                    outcome.changes.len(),
                    word,
                    n,
                    lines.join("\n")
                );
                if !outcome.overwritten.is_empty() {
                    msg.push_str(&format!(
                        "\nKept your newer edits in: {}",
                        outcome.overwritten.join(", ")
                    ));
                }
                app.push_transcript(TranscriptItem::System(msg));
            }
        }
        Err(err) => {
            app.push_transcript(TranscriptItem::Error(format!("Undo failed: {err}")));
        }
    }
    app.scroll_to_bottom();
}

pub(super) fn diff_cmd(app: &mut UiState, rest: &str) {
    let Some(store) = app.snapshots.as_ref() else {
        app.push_transcript(TranscriptItem::Error(
            "Snapshot store is unavailable for this folder.".to_string(),
        ));
        app.scroll_to_bottom();
        return;
    };
    let checkpoints = store.checkpoints();
    if checkpoints.is_empty() {
        app.push_transcript(TranscriptItem::Error(
            "No checkpoints recorded yet.".to_string(),
        ));
        app.scroll_to_bottom();
        return;
    }
    let trimmed = rest.trim();
    let (turns_back, path_arg) = if trimmed.is_empty() {
        (1usize, None)
    } else {
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let first = parts.next().unwrap_or("");
        if let Ok(n) = first.parse::<usize>() {
            let p = parts.next().map(str::trim).filter(|s| !s.is_empty());
            (n.max(1), p)
        } else {
            (1usize, Some(trimmed))
        }
    };
    let idx = checkpoints.len().saturating_sub(turns_back);
    let target_cp = &checkpoints[idx];
    match store.diff_since(&target_cp.commit, path_arg) {
        Ok(diff) => {
            let mut msg = format!("Changes since checkpoint \"{}\":\n", target_cp.label);
            if diff.changes.is_empty() {
                msg.push_str("  (no changes)");
            } else {
                for change in &diff.changes {
                    msg.push_str(&format!("  {} {}\n", change.status.label(), change.path));
                }
            }
            if diff.truncated {
                msg.push_str("\n  (diff truncated)");
            }
            if !diff.patch.is_empty() {
                msg.push('\n');
                msg.push_str(&diff.patch);
            }
            app.push_transcript(TranscriptItem::System(msg));
        }
        Err(err) => {
            app.push_transcript(TranscriptItem::Error(format!("Diff failed: {err}")));
        }
    }
    app.scroll_to_bottom();
}
