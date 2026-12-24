//! Outbound provider wire sanitization: confines provider-specific quirks
//! (e.g., deep JSON nesting limits in protobuf-backed providers) to the `llm` boundary.

use std::borrow::Cow;

use crate::debug_log;
use crate::llm::{Message, MessageContent, MessageRole};

/// Maximum JSON nesting depth sent raw in a tool result before wrapping in a
/// string envelope (protects Google/LiteLLM protobuf `Struct` expansion).
pub(crate) const MAX_TOOL_JSON_DEPTH: usize = 32;

const REFRAME_PREFIX: &str = "Tool output was valid JSON nested deeper than ";

/// Maximum `{`/`[` nesting in `text`, returning `None` when no brackets exist.
pub(crate) fn json_depth(text: &str) -> Option<usize> {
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

/// Reframe tool messages whose JSON nesting exceeds `MAX_TOOL_JSON_DEPTH`.
pub(crate) fn reframe_deep_tool_json(messages: &mut [Message]) -> bool {
    let mut changed = false;
    for msg in messages.iter_mut() {
        if msg.role != MessageRole::Tool {
            continue;
        }
        let content = match msg.content.as_ref() {
            Some(MessageContent::Text(s)) => s.clone(),
            Some(MessageContent::Parts(_)) | None => continue,
        };
        let raw = unwrap_reframed_envelope(&content).unwrap_or(content.clone());
        if json_depth(&raw).is_none_or(|d| d <= MAX_TOOL_JSON_DEPTH) {
            if content != raw {
                msg.content = Some(MessageContent::Text(raw));
                changed = true;
            }
            continue;
        }
        debug_log::log(
            "llm.sanitize",
            &format!(
                "reframed deep tool json id={:?} depth>{} bytes={}",
                msg.tool_call_id,
                MAX_TOOL_JSON_DEPTH,
                raw.len()
            ),
        );
        let reframed = format!(
            "{REFRAME_PREFIX}{MAX_TOOL_JSON_DEPTH} levels.\nEnvelope to keep provider payloads safe:\n{}",
            serde_json::json!({ "output": raw })
        );
        if content != reframed {
            changed = true;
        }
        msg.content = Some(MessageContent::Text(reframed));
    }
    changed
}

/// Prepare outbound wire messages at the provider adapter boundary without
/// mutating caller history unless a wire transform is required.
pub(crate) fn prepare_outbound_messages(messages: &[Message]) -> Cow<'_, [Message]> {
    let needs_reframe = messages.iter().any(|m| {
        m.role == MessageRole::Tool
            && m.text()
                .and_then(json_depth)
                .is_some_and(|d| d > MAX_TOOL_JSON_DEPTH)
    });
    if !needs_reframe {
        return Cow::Borrowed(messages);
    }
    let mut cloned = messages.to_vec();
    reframe_deep_tool_json(&mut cloned);
    Cow::Owned(cloned)
}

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
mod sanitize_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn nested_json(levels: usize) -> String {
        let mut inner = "x".to_string();
        for _ in 0..levels {
            inner = format!("{{\"level\": {inner}}}");
        }
        inner
    }

    fn envelope_output(text: &str) -> String {
        let idx = text.find(REFRAME_PREFIX).unwrap();
        let envelope = text[idx + REFRAME_PREFIX.len()..]
            .rsplit_once("\nEnvelope to keep provider payloads safe:\n")
            .unwrap()
            .1;
        let value: serde_json::Value =
            serde_json::from_str(envelope).expect("envelope is not valid JSON");
        value
            .get("output")
            .and_then(|v| v.as_str())
            .expect("envelope has no output string")
            .to_string()
    }

    fn content_of(msg: &Message) -> String {
        msg.text().expect("message has no text content").to_string()
    }

    #[test]
    fn depth_counts_nesting() {
        assert_eq!(json_depth("plain text"), None);
        assert_eq!(json_depth("[broken"), Some(1));
        assert_eq!(json_depth(&nested_json(3)), Some(3));
        assert_eq!(json_depth(&nested_json(36)), Some(36));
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
        assert_eq!(envelope_output(&content_of(&msgs[2])), nested_json(36));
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
    fn prepare_outbound_messages_reframes_without_touching_caller_history() {
        let msgs = vec![Message::tool("c1", nested_json(40))];
        let prepared = prepare_outbound_messages(&msgs);
        assert_eq!(
            envelope_output(prepared[0].text().unwrap()),
            nested_json(40)
        );
        assert_eq!(msgs[0].text(), Some(&nested_json(40)[..]));
    }
}
