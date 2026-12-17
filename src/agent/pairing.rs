use std::collections::BTreeSet;

use crate::debug_log;
use crate::llm::Message;

impl<C: crate::llm::LlmClient> super::Agent<C> {
    pub fn repair_dangling_tool_calls(&mut self) {
        repair_tool_pairing(&mut self.messages);
    }
}

/// Replace orphaned `tool` messages (no matching `tool_call`) and append
/// placeholder responses for `tool_call`s that never got one, keeping the
/// history valid for OpenAI-compatible APIs.
pub(super) fn repair_tool_pairing(messages: &mut Vec<Message>) {
    let mut referenced: BTreeSet<String> = BTreeSet::new();
    for msg in messages.iter() {
        if msg.role == "assistant" {
            if let Some(calls) = msg.tool_calls.as_ref() {
                for call in calls {
                    referenced.insert(call.id.clone());
                }
            }
        }
    }

    let kept: Vec<Message> = messages
        .iter()
        .filter(|msg| {
            if msg.role != "tool" {
                return true;
            }
            match msg.tool_call_id.as_deref() {
                Some(id) if !referenced.contains(id) => {
                    debug_log::log(
                        "agent.repair",
                        &format!("removed orphaned tool message id={id}"),
                    );
                    false
                }
                _ => true,
            }
        })
        .cloned()
        .collect();

    let mut kept = kept;
    let mut responded: BTreeSet<String> = BTreeSet::new();
    for msg in &kept {
        if msg.role == "tool" {
            if let Some(id) = msg.tool_call_id.as_deref() {
                responded.insert(id.to_string());
            }
        }
    }

    let mut missing: Vec<String> = referenced
        .iter()
        .filter(|id| !responded.contains(*id))
        .cloned()
        .collect();
    if missing.is_empty() {
        *messages = kept;
        return;
    }
    missing.sort();

    let mut insert_pos = 1usize;
    for (idx, msg) in kept.iter().enumerate().skip(1) {
        let is_tool_round = msg.role == "tool"
            || msg
                .tool_calls
                .as_ref()
                .is_some_and(|calls| !calls.is_empty());
        if is_tool_round {
            insert_pos = idx + 1;
        }
    }
    insert_pos = insert_pos.min(kept.len());

    let mut inserts: Vec<Message> = missing
        .iter()
        .map(|id| Message::tool(id, "Execution cancelled by user."))
        .collect();
    inserts.extend(kept[insert_pos..].iter().cloned());
    kept.truncate(insert_pos);
    kept.append(&mut inserts);
    *messages = kept;
}

#[cfg(test)]
mod pairing_tests {
    use super::*;

    fn tool_call(id: &str) -> crate::llm::ToolCall {
        crate::llm::ToolCall {
            id: id.to_string(),
            kind: "function".to_string(),
            function: crate::llm::FunctionCall {
                name: "bash".to_string(),
                arguments: "{}".to_string(),
            },
        }
    }

    fn assistant_with_calls(calls: Vec<crate::llm::ToolCall>) -> Message {
        Message {
            role: "assistant".to_string(),
            content: None,
            tool_calls: Some(calls),
            tool_call_id: None,
        }
    }

    #[test]
    fn drops_orphaned_tool_kept() {
        let mut msgs = vec![Message::user("hi"), Message::tool("ghost", "stale result")];
        repair_tool_pairing(&mut msgs);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].role, "user");
    }

    #[test]
    fn inserts_placeholder_for_missing_response() {
        let mut msgs = vec![
            Message::user("hi"),
            assistant_with_calls(vec![tool_call("call_1")]),
        ];
        repair_tool_pairing(&mut msgs);
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[2].role, "tool");
        assert_eq!(msgs[2].tool_call_id.as_deref(), Some("call_1"));
    }

    #[test]
    fn keeps_paired_history_untouched() {
        let mut msgs = vec![
            Message::user("hi"),
            assistant_with_calls(vec![tool_call("call_1")]),
            Message::tool("call_1", "done"),
            Message {
                role: "assistant".to_string(),
                content: Some("final".to_string()),
                tool_calls: None,
                tool_call_id: None,
            },
        ];
        let before = msgs.clone();
        repair_tool_pairing(&mut msgs);
        assert_eq!(msgs.len(), before.len());
        for (a, b) in msgs.iter().zip(before.iter()) {
            assert_eq!(a.role, b.role);
            assert_eq!(a.content, b.content);
        }
    }
}
