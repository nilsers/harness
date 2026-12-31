//! Key handling for modal overlays: approval, search, and the system-prompt viewer.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use harness_agent::agent::ApprovalDecision;
use harness_agent::mcp::types::{ElicitKind, ElicitReply};
use harness_agent::session::TranscriptItem;

use super::{reduce_cursor_edit, reduce_plain_edit};
use crate::state::{AgentStatus, ScrollState, ToastLevel, UiState};

fn advance_approval_modal(app: &mut UiState) {
    app.approval_scroll = 0;
    if let Some(next) = app.approval_queue.pop_front() {
        app.pending_approval = Some(next);
        app.set_status(AgentStatus::AwaitingApproval);
    } else if app.pending_elicitation.is_some() {
        app.set_status(AgentStatus::AwaitingApproval);
    } else {
        app.set_status(AgentStatus::Idle);
    }
}

fn advance_elicitation_modal(app: &mut UiState) {
    app.approval_scroll = 0;
    if let Some(next) = app.elicitation_queue.pop_front() {
        app.pending_elicitation = Some(next);
        app.set_status(AgentStatus::AwaitingApproval);
    } else if app.pending_approval.is_some() {
        app.set_status(AgentStatus::AwaitingApproval);
    } else {
        app.set_status(AgentStatus::Idle);
    }
}

pub(super) fn handle_approval_key(app: &mut UiState, key: KeyEvent) {
    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('c') {
        if let Some(approval) = app.pending_approval.take() {
            let _ = approval.reply.send(ApprovalDecision::Decline);
            advance_approval_modal(app);
        }
        return;
    }
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            app.approval_scroll = app.approval_scroll.saturating_sub(1);
            return;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.approval_scroll = app.approval_scroll.saturating_add(1);
            return;
        }
        KeyCode::PageUp => {
            app.approval_scroll = app.approval_scroll.saturating_sub(8);
            return;
        }
        KeyCode::PageDown => {
            app.approval_scroll = app.approval_scroll.saturating_add(8);
            return;
        }
        _ => {}
    }
    let is_high_risk = app
        .pending_approval
        .as_ref()
        .is_some_and(|p| p.warning.is_some());
    let decision = match key.code {
        KeyCode::Enter if is_high_risk => {
            app.show_toast(
                "High-risk command — press 'y' to approve or 'n'/Esc to decline",
                ToastLevel::Warning,
            );
            return;
        }
        KeyCode::Enter | KeyCode::Char('y' | 'Y') => ApprovalDecision::Approve,
        KeyCode::Char('a' | 'A') => ApprovalDecision::ApproveAll,
        KeyCode::Char('n' | 'N') | KeyCode::Esc => ApprovalDecision::Decline,
        _ => return,
    };
    if let Some(approval) = app.pending_approval.take() {
        if matches!(decision, ApprovalDecision::ApproveAll) {
            app.pending_approve_all_epoch = Some(app.mode_epoch);
        }
        let _ = approval.reply.send(decision);
        advance_approval_modal(app);
    }
}
pub(super) fn handle_elicitation_key(app: &mut UiState, key: KeyEvent) {
    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('c') {
        if let Some(elicitation) = app.pending_elicitation.take() {
            let _ = elicitation
                .reply
                .send(ElicitReply::Decline("cancelled".into()));
            advance_elicitation_modal(app);
        }
        return;
    }
    let is_form = app
        .pending_elicitation
        .as_ref()
        .is_some_and(|e| e.request.kind == ElicitKind::Form);
    match key.code {
        KeyCode::Up => {
            app.approval_scroll = app.approval_scroll.saturating_sub(1);
            return;
        }
        KeyCode::Down => {
            app.approval_scroll = app.approval_scroll.saturating_add(1);
            return;
        }
        KeyCode::Char('k') if !is_form => {
            app.approval_scroll = app.approval_scroll.saturating_sub(1);
            return;
        }
        KeyCode::Char('j') if !is_form => {
            app.approval_scroll = app.approval_scroll.saturating_add(1);
            return;
        }
        KeyCode::PageUp => {
            app.approval_scroll = app.approval_scroll.saturating_sub(8);
            return;
        }
        KeyCode::PageDown => {
            app.approval_scroll = app.approval_scroll.saturating_add(8);
            return;
        }
        _ => {}
    }
    let Some(kind) = app.pending_elicitation.as_ref().map(|e| e.request.kind) else {
        return;
    };
    let is_cancel =
        matches!(key.code, KeyCode::Char('n') | KeyCode::Char('N')) || key.code == KeyCode::Esc;
    let reply = match kind {
        ElicitKind::Url
            if key.code == KeyCode::Enter
                || matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y')) =>
        {
            ElicitReply::Accept(serde_json::Value::Null)
        }
        ElicitKind::Url => {
            if is_cancel {
                ElicitReply::Cancel
            } else {
                return;
            }
        }
        ElicitKind::Form if key.code == KeyCode::Esc => {
            ElicitReply::Decline("user declined".into())
        }
        ElicitKind::Form if key.code == KeyCode::Enter => {
            let input = app.input.trim();
            match serde_json::from_str::<serde_json::Value>(input) {
                Ok(value) => ElicitReply::Accept(value),
                Err(err) => {
                    app.show_toast(
                        format!("Input must be valid JSON: {err}"),
                        ToastLevel::Warning,
                    );
                    return;
                }
            }
        }
        ElicitKind::Form => {
            match key.code {
                KeyCode::Backspace | KeyCode::Delete => {
                    reduce_plain_edit(app, key);
                }
                KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End => {
                    reduce_cursor_edit(app, key);
                }
                KeyCode::Char(_)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    reduce_plain_edit(app, key);
                }
                _ => {}
            }
            return;
        }
        ElicitKind::Deprecated if key.code == KeyCode::Enter || key.code == KeyCode::Esc => {
            ElicitReply::Decline("unsupported request type".into())
        }
        ElicitKind::Deprecated => return,
    };
    if let Some(elicitation) = app.pending_elicitation.take() {
        app.input.clear();
        app.cursor = 0;
        let _ = elicitation.reply.send(reply);
        advance_elicitation_modal(app);
    }
}

pub(super) fn handle_help_modal_key(app: &mut UiState, key: KeyEvent) {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') => {
            app.show_help_modal = false;
            app.help_scroll = 0;
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.help_scroll = app.help_scroll.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.help_scroll = app.help_scroll.saturating_add(1);
        }
        KeyCode::PageUp => {
            app.help_scroll = app.help_scroll.saturating_sub(10);
        }
        KeyCode::PageDown => {
            app.help_scroll = app.help_scroll.saturating_add(10);
        }
        KeyCode::Home => {
            app.help_scroll = 0;
        }
        KeyCode::End => {
            app.help_scroll = u16::MAX;
        }
        _ => {}
    }
}

pub(super) fn handle_system_prompt_modal_key(app: &mut UiState, key: KeyEvent) {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.show_system_prompt_modal = false;
            app.system_prompt_scroll = 0;
        }
        KeyCode::Char('p') if key.modifiers == KeyModifiers::CONTROL => {
            app.show_system_prompt_modal = false;
            app.system_prompt_scroll = 0;
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.system_prompt_scroll = app.system_prompt_scroll.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.system_prompt_scroll = app.system_prompt_scroll.saturating_add(1);
        }
        KeyCode::PageUp => {
            app.system_prompt_scroll = app.system_prompt_scroll.saturating_sub(10);
        }
        KeyCode::PageDown => {
            app.system_prompt_scroll = app.system_prompt_scroll.saturating_add(10);
        }
        KeyCode::Home | KeyCode::Char('g') => {
            app.system_prompt_scroll = 0;
        }
        _ => {}
    }
}

pub(super) fn handle_decisions_modal_key(app: &mut UiState, key: KeyEvent) {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.show_decisions_modal = false;
            app.decisions_scroll = 0;
        }
        KeyCode::Char('l') if key.modifiers == KeyModifiers::CONTROL => {
            app.show_decisions_modal = false;
            app.decisions_scroll = 0;
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.decisions_scroll = app.decisions_scroll.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.decisions_scroll = app.decisions_scroll.saturating_add(1);
        }
        KeyCode::PageUp => {
            app.decisions_scroll = app.decisions_scroll.saturating_sub(10);
        }
        KeyCode::PageDown => {
            app.decisions_scroll = app.decisions_scroll.saturating_add(10);
        }
        KeyCode::Home | KeyCode::Char('g') => {
            app.decisions_scroll = 0;
        }
        KeyCode::End | KeyCode::Char('G') => {
            app.decisions_scroll = u16::MAX;
        }
        _ => {}
    }
}
pub(super) fn handle_search_key(app: &mut UiState, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            app.search.active = false;
            app.search.query.clear();
            app.search.match_rows.clear();
            app.search.current_match = 0;
        }
        KeyCode::Char('f') if key.modifiers == KeyModifiers::CONTROL => {
            app.search.active = false;
        }
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
            jump_search_match(app, -1);
        }
        KeyCode::Enter | KeyCode::Down => {
            jump_search_match(app, 1);
        }
        KeyCode::Up => {
            jump_search_match(app, -1);
        }
        KeyCode::Backspace => {
            app.search.query.pop();
            app.search.current_match = 0;
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.search.query.push(c);
            app.search.current_match = 0;
        }
        _ => {}
    }
}
fn jump_search_match(app: &mut UiState, delta: isize) {
    let count = app.search.match_rows.len();
    if count == 0 {
        return;
    }
    let next = (app.search.current_match as isize + delta).rem_euclid(count as isize) as usize;
    app.search.current_match = next;
    let row = app.search.match_rows[next];
    let target = row.saturating_sub(2).min(app.max_scroll);
    app.scroll_state = ScrollState::Manual(target);
}
pub(super) fn latest_collapsible_item(transcript: &[TranscriptItem]) -> Option<usize> {
    transcript
        .iter()
        .enumerate()
        .rev()
        .find_map(|(idx, item)| match item {
            TranscriptItem::Reasoning { .. } => Some(idx),
            TranscriptItem::ToolResult {
                kind,
                command,
                output,
                summary,
                ..
            } => {
                let line_count = output.stdout.lines().count() + output.stderr.lines().count();
                let is_ok = !output.timed_out && output.exit_code == Some(0);
                let is_read_ok = is_ok && crate::ui::is_read_tool_command(kind, command);
                (((summary.is_some() || is_read_ok) && line_count > 0)
                    || (is_ok && line_count > 4)
                    || line_count > 12)
                    .then_some(idx)
            }
            _ => None,
        })
}
