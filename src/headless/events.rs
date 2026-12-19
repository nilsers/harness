//! JSON event emission for headless mode.

use crate::agent::AgentEvent;

#[allow(clippy::print_stdout)]
pub(super) fn emit_json_event(ev: &AgentEvent) {
    let payload = match ev {
        AgentEvent::GoalStarted {
            objective,
            max_iterations,
        } => serde_json::json!({
            "type": "goal_started",
            "objective": objective,
            "max_iterations": max_iterations.map(|m| m.get()),
        }),
        AgentEvent::GoalIteration {
            iteration,
            max_iterations,
        } => serde_json::json!({
            "type": "goal_iteration",
            "iteration": iteration,
            "max_iterations": max_iterations.map(|m| m.get()),
        }),
        AgentEvent::GoalCompacting => serde_json::json!({ "type": "goal_compacting" }),
        AgentEvent::ContextCompacted { before, after } => serde_json::json!({
            "type": "context_compacted",
            "before": before,
            "after": after,
        }),
        AgentEvent::GoalVerifying => serde_json::json!({ "type": "goal_verifying" }),
        AgentEvent::AssistantDelta(delta) => serde_json::json!({
            "type": "assistant_delta",
            "delta": delta,
        }),
        AgentEvent::AssistantMessage(text) => serde_json::json!({
            "type": "assistant_message",
            "text": text,
        }),
        AgentEvent::AssistantMessageDone => serde_json::json!({ "type": "assistant_message_done" }),
        AgentEvent::Executing { kind, command } => serde_json::json!({
            "type": "executing",
            "tool": kind.display_name(),
            "command": command,
        }),
        AgentEvent::ToolResult {
            kind,
            output,
            summary,
            ..
        } => serde_json::json!({
            "type": "tool_result",
            "tool": kind.display_name(),
            "exit_code": output.exit_code,
            "timed_out": output.timed_out,
            "stdout": output.stdout,
            "stderr": output.stderr,
            "summary": summary,
        }),
        AgentEvent::ToolDeclined { kind, .. } => serde_json::json!({
            "type": "tool_declined",
            "tool": kind.display_name(),
        }),
        AgentEvent::ToolBlockedInPlanMode {
            kind,
            command,
            reason,
        } => serde_json::json!({
            "type": "tool_blocked_plan",
            "tool": kind.display_name(),
            "command": command,
            "reason": reason,
        }),
        AgentEvent::ToolBlockedByHook { tool_name, reason } => serde_json::json!({
            "type": "tool_blocked_hook",
            "tool": tool_name,
            "reason": reason,
        }),
        AgentEvent::GoalCompleted(summary) => serde_json::json!({
            "type": "goal_completed",
            "summary": crate::goal::display_summary(summary),
        }),
        AgentEvent::GoalBlocked(reason) => serde_json::json!({
            "type": "goal_blocked",
            "reason": reason,
        }),
        AgentEvent::Error(err) => serde_json::json!({
            "type": "error",
            "error": err,
        }),
        AgentEvent::Checkpoint {
            turn_idx,
            context_tokens,
        } => serde_json::json!({
            "type": "checkpoint",
            "turn_idx": turn_idx,
            "context_tokens": context_tokens,
        }),
        AgentEvent::JobFinished {
            id,
            exit_code,
            command,
        } => serde_json::json!({
            "type": "job_finished",
            "id": id,
            "exit_code": exit_code,
            "command": command,
        }),
        AgentEvent::CodeIndexFinished { result } => match result {
            Ok(summary) => serde_json::json!({
                "type": "code_index_finished",
                "ok": true,
                "summary": summary,
            }),
            Err(error) => serde_json::json!({
                "type": "code_index_finished",
                "ok": false,
                "error": error,
            }),
        },
        AgentEvent::TurnFinished => serde_json::json!({ "type": "turn_finished" }),
        _ => return,
    };
    println!("{payload}");
}
