use std::collections::BTreeSet;

use crate::debug_log;
use crate::llm::{Message, MessageContent};

impl<C: crate::llm::LlmClient> super::Agent<C> {
    pub fn repair_dangling_tool_calls(&mut self) {
        repair_tool_pairing(&mut self.messages);
        self.recount_context_tokens();
    }

    pub(crate) fn recount_context_tokens(&mut self) {
        self.context_tokens = super::compaction::estimate_messages_tokens(&self.messages);
    }
}

/// Maximum JSON nesting depth this crate is willing to send in a tool result.
/// Some providers (Google via LiteLLM) expand tool-message JSON into protobuf
/// `Struct`s, where each JSON level costs several protobuf levels; deep
/// nesting trips their recursion limit and fails the whole session with a
/// permanent `400 INVALID_ARGUMENT`.
pub(super) const MAX_TOOL_JSON_DEPTH: usize = 32;

/// Maximum `{`/`[` nesting in `text`, counting every opener regardless of
/// later closers, so unbalanced output (e.g. text around a JSON blob) still
/// measures the JSON depth. Returns `None` when the text has no brackets.
pub(super) fn json_depth(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut max = 0usize;
    for ch in text.chars() {
        match ch {
            '{' | '[' => {
                depth += 1;
                max = max.max(depth);
            }
            '}' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    (max > 0).then_some(max)
}

/// Replace orphaned `tool` messages (no matching `tool_call`) and append
/// placeholder responses for `tool_call`s that never got one, keeping the
/// history valid for OpenAI-compatible APIs.
pub(super) fn repair_tool_pairing(messages: &mut Vec<Message>) {
    reframe_deep_tool_json(messages);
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

const REFRAME_PREFIX: &str = "Tool output was valid JSON nested deeper than ";

/// Reframe tool results whose JSON nesting is deep enough to break providers
/// that expand tool-message JSON into protobuf `Struct`s (see
/// `MAX_TOOL_JSON_DEPTH`). Wrapping in an envelope string keeps the text
/// byte-identical; only the framing changes. Already-reframed messages are
/// unwrapped first, so the pass is idempotent.
pub(super) fn reframe_deep_tool_json(messages: &mut [Message]) {
    for msg in messages.iter_mut() {
        if msg.role != "tool" {
            continue;
        }
        let content = match msg.content.as_ref() {
            Some(MessageContent::Text(s)) => s.clone(),
            Some(MessageContent::Parts(_)) | None => continue,
        };
        let raw = unwrap_reframed_envelope(&content).unwrap_or(content.clone());
        if json_depth(&raw).is_none_or(|d| d <= MAX_TOOL_JSON_DEPTH) {
            msg.content = Some(MessageContent::Text(raw));
            continue;
        }
        debug_log::log(
            "agent.repair",
            &format!(
                "reframed deep tool json id={:?} depth>{} bytes={}",
                msg.tool_call_id,
                MAX_TOOL_JSON_DEPTH,
                raw.len()
            ),
        );
        let reframed = format!(
            "{REFRAME_PREFIX}{MAX_TOOL_JSON_DEPTH} levels.\nEnvelope to keep provider payloads safe:\n{}",
            serde_json::json!({"output": raw})
        );
        msg.content = Some(MessageContent::Text(reframed));
    }
}

/// If `text` carries the reframe envelope, return the original tool output.
fn unwrap_reframed_envelope(text: &str) -> Option<String> {
    let idx = text.find(REFRAME_PREFIX)?;
    let envelope = text[idx + REFRAME_PREFIX.len()..]
        .rsplit_once("\nEnvelope to keep provider payloads safe:\n")
        .map(|(_, tail)| tail)?;
    let value: serde_json::Value = serde_json::from_str(envelope).ok()?;
    value
        .get("output")
        .and_then(|v| v.as_str())
        .map(String::from)
}

#[cfg(test)]
mod pairing_tests {
    use super::*;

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
            super::pairing_tests::assistant_with_calls(vec![super::pairing_tests::tool_call(
                "call_1",
            )]),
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
            super::pairing_tests::assistant_with_calls(vec![super::pairing_tests::tool_call(
                "call_1",
            )]),
            Message::tool("call_1", "done"),
            Message {
                role: "assistant".to_string(),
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
