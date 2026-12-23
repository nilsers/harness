use std::collections::BTreeSet;

use crate::debug_log;
use crate::llm::Message;
use harness_providers::MessageRole;

impl<C: crate::llm::LlmClient> super::Agent<C> {
    pub(crate) fn recount_context_tokens(&mut self) {
        self.context_tokens =
            super::compaction::estimate_messages_tokens(&self.projected_messages())
                + super::compaction::estimate_tools_tokens(&self.current_tool_definitions);
        self.context_tokens_anchored = false;
    }
}

#[cfg(test)]
pub(super) use crate::llm::sanitize::json_depth;
pub(super) use crate::llm::sanitize::reframe_deep_tool_json;

/// Replace orphaned `tool` messages (no matching `tool_call`) and append
/// placeholder responses for `tool_call`s that never got one, keeping the
/// history valid for OpenAI-compatible APIs.
pub(super) fn repair_tool_pairing(messages: &mut Vec<Message>) -> bool {
    let mut changed = reframe_deep_tool_json(messages);
    let mut referenced: BTreeSet<String> = BTreeSet::new();
    for msg in messages.iter() {
        if msg.role == MessageRole::Assistant {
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
            if msg.role != MessageRole::Tool {
                return true;
            }
            match msg.tool_call_id.as_deref() {
                Some(id) if !referenced.contains(id) => {
                    changed = true;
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
        if msg.role == MessageRole::Tool {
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
        return changed;
    }
    missing.sort();

    let mut insert_pos = 1usize;
    for (idx, msg) in kept.iter().enumerate().skip(1) {
        let is_tool_round = msg.role == MessageRole::Tool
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
    true
}

#[cfg(test)]
mod pairing_tests {
    use super::*;
    use crate::llm::MessageContent;

    pub(super) fn tool_call(id: &str) -> crate::llm::ToolCall {
        crate::llm::ToolCall {
            id: id.to_string(),
            kind: "function".to_string(),
            function: crate::llm::FunctionCall {
                name: "bash".to_string(),
                arguments: "{}".to_string(),
            },
        }
    }

    pub(super) fn assistant_with_calls(calls: Vec<crate::llm::ToolCall>) -> Message {
        Message {
            role: MessageRole::Assistant,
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
        assert_eq!(msgs[0].role, MessageRole::User);
    }

    #[test]
    fn inserts_placeholder_for_missing_response() {
        let mut msgs = vec![
            Message::user("hi"),
            super::pairing_tests::assistant_with_calls(vec![super::pairing_tests::tool_call(
                "call_1",
            )]),
        ];
        repair_tool_pairing(&mut msgs);
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[2].role, MessageRole::Tool);
        assert_eq!(msgs[2].tool_call_id.as_deref(), Some("call_1"));
    }

    #[test]
    fn keeps_paired_history_untouched() {
        let mut msgs = vec![
            Message::user("hi"),
            super::pairing_tests::assistant_with_calls(vec![super::pairing_tests::tool_call(
                "call_1",
            )]),
            Message::tool("call_1", "done"),
            Message {
                role: MessageRole::Assistant,
                content: Some(MessageContent::Text("final".to_string())),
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

#[cfg(test)]
mod deep_json_tests {
    use super::*;

    fn nested_json(levels: usize) -> String {
        let mut s = String::new();
        for _ in 0..levels {
            s.push('{');
            s.push('"');
            s.push('a');
            s.push('"');
            s.push(':');
        }
        s.push('1');
        for _ in 0..levels {
            s.push('}');
        }
        s
    }

    #[test]
    fn depth_counts_nesting() {
        assert_eq!(json_depth("plain text"), None);
        assert_eq!(json_depth("[broken"), Some(1));
        assert_eq!(json_depth(&nested_json(3)), Some(3));
        assert_eq!(json_depth(&nested_json(36)), Some(36));
    }

    fn envelope_output(text: &str) -> String {
        let marker = "Envelope to keep provider payloads safe:\n";
        let idx = match text.find(marker) {
            Some(i) => i,
            None => panic!("no envelope marker"),
        };
        let value: serde_json::Value = match serde_json::from_str(&text[idx + marker.len()..]) {
            Ok(v) => v,
            Err(e) => panic!("envelope is not valid JSON: {e}"),
        };
        match value.get("output").and_then(|v| v.as_str()) {
            Some(s) => s.to_string(),
            None => panic!("envelope has no output string"),
        }
    }

    fn content_of(msg: &Message) -> String {
        match msg.text() {
            Some(s) => s.to_string(),
            None => panic!("message has no text content"),
        }
    }

    #[test]
    fn reframes_only_deep_json() {
        let mut msgs = vec![
            Message::user("hi"),
            Message::tool("shallow", nested_json(10)),
            Message::tool("deep", nested_json(36)),
            Message::tool("text", "just output"),
        ];
        reframe_deep_tool_json(msgs.as_mut_slice());
        assert_eq!(msgs[1].text(), Some(&nested_json(10)[..]));
        let deep = msgs[2].text().map(str::to_owned);
        assert_eq!(deep.map(|d| envelope_output(&d)), Some(nested_json(36)));
        assert_eq!(msgs[3].text(), Some("just output"));
    }

    #[test]
    fn reframe_is_idempotent() {
        let mut msgs = vec![Message::tool("c1", nested_json(40))];
        reframe_deep_tool_json(msgs.as_mut_slice());
        let once = content_of(&msgs[0]);
        reframe_deep_tool_json(msgs.as_mut_slice());
        assert_eq!(content_of(&msgs[0]), once);
        assert_eq!(envelope_output(&once), nested_json(40));
    }

    #[test]
    fn repair_reframes_deep_json_and_keeps_pairing() {
        let mut msgs = vec![
            Message::user("hi"),
            super::pairing_tests::assistant_with_calls(vec![super::pairing_tests::tool_call(
                "call_1",
            )]),
            Message::tool("call_1", nested_json(40)),
        ];
        repair_tool_pairing(&mut msgs);
        assert_eq!(msgs.len(), 3);
        assert_eq!(envelope_output(&content_of(&msgs[2])), nested_json(40));
    }
}
