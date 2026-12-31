//! JSON event emission for headless mode.

use harness_agent::agent::AgentEvent;

pub fn emit_json_event(ev: &AgentEvent) {
    if let Some(payload) = json_event_payload(ev) {
        println!("{payload}");
    }
}

pub fn json_event_payload(ev: &AgentEvent) -> Option<serde_json::Value> {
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
        AgentEvent::Executing {
            kind,
            command,
            call_id,
        } => serde_json::json!({
            "type": "executing",
            "tool": kind.display_name(),
            "command": command,
            "call_id": call_id,
        }),
        AgentEvent::ToolResult {
            kind,
            output,
            summary,
            images,
            ..
        } => {
            let mut payload = serde_json::json!({
                "type": "tool_result",
                "tool": kind.display_name(),
                "exit_code": output.exit_code,
                "timed_out": output.timed_out,
                "stdout": output.stdout,
                "stderr": output.stderr,
                "summary": summary,
            });
            if !images.is_empty() {
                payload["images"] = serde_json::json!(images);
            }
            payload
        }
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
            "summary": harness_agent::goal::display_summary(summary),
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
        AgentEvent::AutoApproveChanged(_) => return None,
        AgentEvent::UsageUpdated(usage) => serde_json::json!({
            "type": "usage_updated",
            "prompt_tokens": usage.prompt_tokens,
            "completion_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens,
            "cached_tokens": usage.cached_tokens(),
            "reasoning_tokens": usage.reasoning_tokens(),
        }),
        AgentEvent::ContextUpdated {
            budgets,
            context_tokens,
        } => serde_json::json!({
            "type": "context_updated",
            "context_tokens": context_tokens,
            "context_window": budgets.context_window,
            "compact_tokens": budgets.compact_tokens,
        }),
        AgentEvent::TasksUpdated(tasks) => serde_json::json!({
            "type": "tasks_updated",
            "total": tasks.total(),
            "done": tasks.done_count(),
            "in_progress": tasks.in_progress_count(),
            "pending": tasks.pending_count(),
            "remaining": tasks.remaining_count(),
            "current": tasks.current_item().map(|i| i.title.as_str()),
            "items": tasks.items,
        }),
        AgentEvent::DecisionsUpdated(decisions) => serde_json::json!({
            "type": "decisions_updated",
            "total": decisions.entries().len(),
            "pending_approval": decisions.pending_approvals().len(),
            "entries": decisions.entries(),
        }),
        AgentEvent::TurnFinished => serde_json::json!({ "type": "turn_finished" }),
        _ => return None,
    };
    Some(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_agent::tasks::{TaskItem, TaskList, TaskStatus};

    #[test]
    fn tasks_updated_json_payload_has_expected_schema() {
        let list = TaskList {
            items: vec![
                TaskItem {
                    id: 1,
                    title: "Done step".to_string(),
                    status: TaskStatus::Done,
                    note: None,
                },
                TaskItem {
                    id: 2,
                    title: "Active step".to_string(),
                    status: TaskStatus::InProgress,
                    note: None,
                },
                TaskItem {
                    id: 3,
                    title: "Next step".to_string(),
                    status: TaskStatus::Pending,
                    note: None,
                },
            ],
            next_id: 4,
        };
        let payload = match json_event_payload(&AgentEvent::TasksUpdated(list)) {
            Some(v) => v,
            None => panic!("expected json payload"),
        };
        assert_eq!(payload["type"], "tasks_updated");
        assert_eq!(payload["total"], 3);
        assert_eq!(payload["done"], 1);
        assert_eq!(payload["in_progress"], 1);
        assert_eq!(payload["pending"], 1);
        assert_eq!(payload["remaining"], 2);
        assert_eq!(payload["current"], "Active step");
        assert_eq!(payload["items"].as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn usage_updated_json_payload_reports_cache_and_reasoning_tokens() {
        let usage = harness_agent::llm::Usage {
            prompt_tokens: 1200,
            completion_tokens: 300,
            total_tokens: 1500,
            prompt_tokens_details: Some(harness_agent::llm::PromptTokensDetails {
                cached_tokens: 800,
            }),
            completion_tokens_details: Some(harness_agent::llm::CompletionTokensDetails {
                reasoning_tokens: 100,
            }),
        };
        let payload = match json_event_payload(&AgentEvent::UsageUpdated(usage)) {
            Some(v) => v,
            None => panic!("expected usage_updated payload"),
        };
        assert_eq!(payload["type"], "usage_updated");
        assert_eq!(payload["prompt_tokens"], 1200);
        assert_eq!(payload["cached_tokens"], 800);
        assert_eq!(payload["reasoning_tokens"], 100);
    }

    #[test]
    fn decisions_updated_json_payload_has_expected_schema() -> anyhow::Result<()> {
        let entry = harness_agent::decisions::DecisionEntry::new(
            "D-1",
            "Need storage format",
            "Use JSONL",
        )?;
        let tmp =
            std::env::temp_dir().join(format!("harness-events-dec-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut log = harness_agent::decisions::DecisionLog::open(&tmp)?;
        log.append(&entry)?;
        let _ = std::fs::remove_file(&tmp);

        let payload = match json_event_payload(&AgentEvent::DecisionsUpdated(log)) {
            Some(v) => v,
            None => panic!("expected decisions_updated payload"),
        };
        assert_eq!(payload["type"], "decisions_updated");
        assert_eq!(payload["total"], 1);
        assert_eq!(payload["pending_approval"], 1);
        assert_eq!(payload["entries"].as_array().map(Vec::len), Some(1));
        Ok(())
    }
}
