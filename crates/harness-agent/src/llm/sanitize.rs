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
