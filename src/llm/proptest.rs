#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;

use super::{sse::SseAccumulator, types::StreamChunk};

fn json_text_delta(text: &str) -> String {
    let payload = serde_json::json!({
        "choices": [{ "delta": { "content": text } }]
    });
    format!("data: {payload}")
}

fn content_of(chunks: &[StreamChunk]) -> String {
    chunks
        .iter()
        .filter_map(|c| match c {
            StreamChunk::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

fn sse_line_payload() -> impl Strategy<Value = String> {
    prop_oneof![
        "\\PC*.{0,50}".prop_map(|s: String| json_text_delta(&s)),
        Just("data: [DONE]".to_string()),
        Just(":".to_string()),
        Just("data:".to_string()),
        Just("garbage".to_string()),
        Just("data: {invalid json".to_string()),
        "[a-zA-Z0-9]{0,30}".prop_map(|s: String| format!("data: {{\"unknown\":\"{s}\"}}")),
    ]
}

proptest! {
    #[test]
    fn split_stream_reassembles_exact_text(
        pieces in prop::collection::vec("\\PC*.{0,80}", 0..20)
    ) {
        let mut acc = SseAccumulator::new();
        let mut got = String::new();
        for piece in &pieces {
            let line = json_text_delta(piece);
            let chunks = acc.feed_line(&line).unwrap();
            got.push_str(&content_of(&chunks));
        }
        let done = acc.feed_line("data: [DONE]").unwrap();
        prop_assert!(done.is_empty());
        let expected: String = pieces.concat();
        prop_assert_eq!(got.clone(), expected.clone());
        let resp = acc.finish();
        let content = resp
            .choices
            .first()
            .and_then(|c| c.message.content.as_deref())
            .unwrap_or("");
        prop_assert_eq!(content, expected.as_str());
    }

    #[test]
    fn malformed_lines_never_panic(lines in prop::collection::vec(sse_line_payload(), 0..40)) {
        let mut acc = SseAccumulator::new();
        for line in &lines {
            let _ = acc.feed_line(line);
        }
        let _ = acc.finish();
    }

    #[test]
    fn unicode_boundaries_survive_streaming(pieces in prop::collection::vec("[\\u{1F600}-\\u{1F64F}a-z]{1,10}", 0..10)) {
        let mut acc = SseAccumulator::new();
        let mut got = String::new();
        for piece in &pieces {
            let chunks = acc.feed_line(&json_text_delta(piece)).unwrap();
            got.push_str(&content_of(&chunks));
        }
        let expected: String = pieces.concat();
        prop_assert_eq!(got.clone(), expected.clone());
        prop_assert!(std::str::from_utf8(got.as_bytes()).is_ok());
    }

    #[test]
    fn tool_call_argument_fragments_concatenate(
        fragments in prop::collection::vec("[a-z_]{1,20}", 1..8)
    ) {
        let mut acc = SseAccumulator::new();
        for frag in &fragments {
            let payload = serde_json::json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_x",
                            "function": { "arguments": frag }
                        }]
                    }
                }]
            });
            let line = format!("data: {payload}");
            let _ = acc.feed_line(&line);
        }
        let resp = acc.finish();
        let call = resp
            .choices
            .first()
            .and_then(|c| c.message.tool_calls.as_ref())
            .and_then(|c| c.first());
        let Some(call) = call else {
            return Ok(());
        };
        let expected: String = fragments.concat();
        prop_assert_eq!(call.function.arguments.clone(), expected);
    }
}
