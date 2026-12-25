#![allow(clippy::unwrap_used, clippy::expect_used)]

use harness_providers::sse::SseAccumulator;
use harness_providers::{effort_supported_by_model_id, supported_reasoning_efforts};
use harness_providers::{
    ChatCompletionRequest, ChatCompletionResponse, FunctionDefinition, ImageAttachment,
    ImageFormat, Message, ModelEntry, ModelsResponse, OpenAiClient, Provider, ReasoningEffort,
    StreamChunk, ToolDefinition,
};

#[test]
fn serializes_request_with_single_tool_and_tool_message() {
    let messages = vec![
        Message::system("sys"),
        Message::user("hi"),
        Message::tool("call_1", "exit_code: 0\nhello\n"),
    ];
    let tools = vec![ToolDefinition {
        kind: "function".to_string(),
        function: FunctionDefinition {
            name: "execute_code".to_string(),
            description: "Execute Python 3 code".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];
    let req = ChatCompletionRequest {
        model: "gpt-4o".to_string(),
        messages: &messages,
        tools: &tools,
        stream: None,
        stream_options: None,
        reasoning_effort: None,
    };
    let v = serde_json::to_value(&req).unwrap();
    assert_eq!(v["model"], "gpt-4o");
    assert_eq!(v["tools"].as_array().unwrap().len(), 1);
    assert_eq!(v["tools"][0]["function"]["name"], "execute_code");
    assert_eq!(v["messages"][2]["role"], "tool");
    assert_eq!(v["messages"][2]["tool_call_id"], "call_1");
    assert!(v.get("reasoning_effort").is_none());
}

#[test]
fn serializes_reasoning_effort_when_set_and_updates_dynamically() {
    let client = OpenAiClient::new(
        "http://localhost:8000/v1".to_string(),
        None,
        "qwen".to_string(),
        Some(ReasoningEffort::Medium),
    );
    assert_eq!(client.reasoning_effort(), Some(ReasoningEffort::Medium));
    client.set_reasoning_effort(Some(ReasoningEffort::High));
    assert_eq!(client.reasoning_effort(), Some(ReasoningEffort::High));

    client.set_reasoning_effort(Some(ReasoningEffort::XHigh));
    assert_eq!(client.reasoning_effort(), Some(ReasoningEffort::XHigh));

    let messages = vec![Message::user("hi")];
    let req = ChatCompletionRequest {
        model: "qwen".to_string(),
        messages: &messages,
        tools: &[],
        stream: Some(true),
        stream_options: None,
        reasoning_effort: client.reasoning_effort(),
    };
    let v = serde_json::to_value(&req).unwrap();
    assert_eq!(v["reasoning_effort"], "xhigh");

    client.set_reasoning_effort(None);
    assert_eq!(client.reasoning_effort(), None);
}

#[test]
fn reasoning_effort_follows_the_active_model() {
    let client = OpenAiClient::new(
        "http://localhost:8000/v1".to_string(),
        None,
        "qwen".to_string(),
        Some(ReasoningEffort::Medium),
    );
    client.set_reasoning_effort(Some(ReasoningEffort::High));
    client.set_model("gpt-5".to_string());
    assert_eq!(client.reasoning_effort(), None);

    client.set_reasoning_effort(Some(ReasoningEffort::Low));
    client.set_model("qwen".to_string());
    assert_eq!(client.reasoning_effort(), Some(ReasoningEffort::High));
    client.set_model("gpt-5".to_string());
    assert_eq!(client.reasoning_effort(), Some(ReasoningEffort::Low));

    client.set_reasoning_effort(None);
    assert_eq!(client.reasoning_effort(), None);
    client.set_model("gpt-5".to_string());
    assert_eq!(client.reasoning_effort(), None);
    client.set_model("qwen".to_string());
    assert_eq!(client.reasoning_effort(), Some(ReasoningEffort::High));

    client.set_model("other".to_string());
    client.set_reasoning_effort(Some(ReasoningEffort::Minimal));
    client.set_model("qwen".to_string());
    assert_eq!(client.reasoning_effort(), Some(ReasoningEffort::High));
    client.set_model("other".to_string());
    assert_eq!(client.reasoning_effort(), Some(ReasoningEffort::Minimal));
}

#[test]
fn seeds_reasoning_effort_preferences_by_model() {
    let client = OpenAiClient::new(
        "http://localhost:8000/v1".to_string(),
        None,
        "qwen".to_string(),
        None,
    );
    let prefs = std::collections::BTreeMap::from([
        ("qwen".to_string(), Some(ReasoningEffort::Minimal)),
        ("gpt-5".to_string(), Some(ReasoningEffort::High)),
        ("default-model".to_string(), None),
    ]);
    client.seed_reasoning_effort_prefs(prefs);
    assert_eq!(client.reasoning_effort(), Some(ReasoningEffort::Minimal));
    client.set_model("gpt-5".to_string());
    assert_eq!(client.reasoning_effort(), Some(ReasoningEffort::High));
    client.set_model("unknown".to_string());
    assert_eq!(client.reasoning_effort(), None);
    client.set_model("default-model".to_string());
    assert_eq!(client.reasoning_effort(), None);
}

#[test]
fn deserializes_text_and_tool_call_responses() {
    let raw_tool = r#"{
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_abc",
                    "type": "function",
                    "function": {
                        "name": "execute_code",
                        "arguments": "{\"command\":\"echo hi\"}"
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
    }"#;

    let parsed: ChatCompletionResponse = serde_json::from_str(raw_tool).unwrap();
    assert_eq!(parsed.choices.len(), 1);
    let calls = parsed.choices[0].message.tool_calls.as_ref().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "call_abc");
    assert_eq!(calls[0].function.name, "execute_code");
    assert_eq!(parsed.usage.unwrap().total_tokens, 15);

    let raw_text = r#"{
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "Done!"
            },
            "finish_reason": "stop"
        }]
    }"#;
    let parsed_text: ChatCompletionResponse = serde_json::from_str(raw_text).unwrap();
    assert_eq!(parsed_text.choices[0].message.text(), Some("Done!"));
    assert!(parsed_text.choices[0].message.tool_calls.is_none());
}

#[test]
fn deserializes_mlx_models_response() {
    let raw = r#"{
        "object": "list",
        "data": [
            {"id": "mlx-community/Qwen2.5-Coder-32B-Instruct-4bit", "object": "model"},
            {"id": "vllm-qwen", "object": "model", "max_model_len": 16384},
            {"id": "openrouter/claude", "object": "model", "top_provider": {"context_length": 200000}},
            {"id": "llamacpp-local", "object": "model", "n_ctx": 8192}
        ]
    }"#;
    let parsed: ModelsResponse = serde_json::from_str(raw).unwrap();
    assert_eq!(parsed.data.len(), 4);
    assert_eq!(
        parsed.data[0].id,
        "mlx-community/Qwen2.5-Coder-32B-Instruct-4bit"
    );
    assert_eq!(parsed.data[0].reported_context_window(), None);
    assert_eq!(parsed.data[1].reported_context_window(), Some(16_384));
    assert_eq!(parsed.data[2].reported_context_window(), Some(200_000));
    assert_eq!(parsed.data[3].reported_context_window(), Some(8_192));

    let client = OpenAiClient::new(
        "http://localhost:8000/v1".to_string(),
        None,
        "vllm-qwen".to_string(),
        None,
    );
    client.seed_reported_context_windows(&parsed.data);
    assert_eq!(client.reported_context_window("vllm-qwen"), Some(16_384));
    assert_eq!(
        client.reported_context_window("openrouter/claude"),
        Some(200_000)
    );
    assert_eq!(client.reported_context_window("unknown"), None);
}

#[test]
fn sse_accumulator_assembles_text_reasoning_and_usage() {
    let mut acc = SseAccumulator::new();
    let c1 = acc
        .feed_line(
            r#"data: {"choices":[{"delta":{"role":"assistant","reasoning_content":"think..."}}]}"#,
        )
        .unwrap();
    assert_eq!(
        c1,
        vec![StreamChunk::ReasoningDelta("think...".to_string())]
    );

    let c2 = acc
        .feed_line(r#"data: {"choices":[{"delta":{"content":"Hello "}}]}"#)
        .unwrap();
    assert_eq!(c2, vec![StreamChunk::TextDelta("Hello ".to_string())]);

    let c3 = acc
        .feed_line(r#"data: {"choices":[{"delta":{"content":"MLX!"},"finish_reason":"stop"}]}"#)
        .unwrap();
    assert_eq!(c3, vec![StreamChunk::TextDelta("MLX!".to_string())]);

    acc.feed_line(
        r#"data: {"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":4,"total_tokens":16}}"#,
    )
    .unwrap();
    acc.feed_line("data: [DONE]").unwrap();

    let resp = acc.finish();
    assert_eq!(resp.choices[0].message.text(), Some("Hello MLX!"));
    assert_eq!(resp.usage.unwrap().total_tokens, 16);
}

#[test]
fn sse_accumulator_assembles_incremental_tool_calls() {
    let mut acc = SseAccumulator::new();
    acc.feed_line(
        r#"data: {"choices":[{"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_mlx_1","type":"function","function":{"name":"execute_code","arguments":"{\"comm"}}]}}]}"#,
    )
    .unwrap();
    acc.feed_line(
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"and\":\"echo ok\"}"}}]}}]}"#,
    )
    .unwrap();
    acc.feed_line("data: [DONE]").unwrap();

    let resp = acc.finish();
    let calls = resp.choices[0].message.tool_calls.as_ref().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "call_mlx_1");
    assert_eq!(calls[0].function.name, "execute_code");
    assert_eq!(calls[0].function.arguments, r#"{"command":"echo ok"}"#);
}

#[test]
fn multimodal_message_serializes_parts_without_empty_text_and_redacts_debug_log() {
    use harness_providers::openai_compatible::redact_request_json_for_debug;
    use harness_providers::{ContentPart, ImageUrl, MessageContent, MessageRole};

    let att = ImageAttachment {
        id: "abcdef0123456789".to_string(),
        format: ImageFormat::Png,
        width: Some(100),
        height: Some(100),
        byte_len: 42,
        label: "shot.png".to_string(),
        resize_note: None,
    };

    // Image-only user message must NOT emit empty {type: "text", text: ""} part.
    let img_only = Message::user_with_images("   ", std::slice::from_ref(&att));
    let v = serde_json::to_value(&img_only).unwrap_or_else(|e| panic!("serialize img_only: {e}"));
    let parts = match v["content"].as_array() {
        Some(p) => p,
        None => panic!("expected content array"),
    };
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["type"], "image_url");
    assert_eq!(
        parts[0]["image_url"]["url"],
        "harness-attachment://abcdef0123456789.png?w=100&h=100"
    );

    // Text-only user message still serializes as a bare JSON string.
    let text_only = Message::user("hello");
    let text_val =
        serde_json::to_value(&text_only).unwrap_or_else(|e| panic!("serialize text_only: {e}"));
    assert_eq!(text_val["content"], "hello");

    // Legacy string-content JSON still deserializes cleanly.
    let legacy: Message = serde_json::from_str(r#"{"role":"user","content":"legacy"}"#)
        .unwrap_or_else(|e| panic!("deserialize legacy: {e}"));
    assert_eq!(legacy.text(), Some("legacy"));

    // Debug redaction shrinks data:image/...;base64,... payloads.
    let hydrated = vec![Message {
        role: MessageRole::User,
        content: Some(MessageContent::Parts(vec![
            ContentPart::Text {
                text: "look".to_string(),
            },
            ContentPart::ImageUrl {
                image_url: ImageUrl {
                    url: "data:image/png;base64,AAAAABBBBBCCCCCDDDDD".to_string(),
                    detail: None,
                },
            },
        ])),
        tool_calls: None,
        tool_call_id: None,
    }];
    let req = ChatCompletionRequest {
        model: "gpt-4o".to_string(),
        messages: &hydrated,
        tools: &[],
        stream: None,
        stream_options: None,
        reasoning_effort: None,
    };
    let logged = redact_request_json_for_debug(&req);
    assert!(logged.contains("<redacted 20 chars>"));
    assert!(!logged.contains("AAAAABBBBBCCCCCDDDDD"));
}

fn entry_from(json: &str) -> ModelEntry {
    serde_json::from_str(json).unwrap()
}

#[test]
fn model_entry_reports_supported_reasoning_effort_field() {
    let entry =
        entry_from(r#"{"id":"gpt-5.5","supported_reasoning_effort":["low","high","xhigh"]}"#);
    assert_eq!(
        entry.reported_reasoning_efforts(),
        Some(vec![
            ReasoningEffort::Low,
            ReasoningEffort::High,
            ReasoningEffort::XHigh
        ])
    );
}

#[test]
fn model_entry_reports_supported_reasoning_levels_field() {
    let entry = entry_from(
        r#"{"id":"gpt-5.5","supported_reasoning_levels":["none","minimal","low","medium","high","xhigh"]}"#,
    );
    assert_eq!(
        entry.reported_reasoning_efforts(),
        Some(vec![
            ReasoningEffort::None,
            ReasoningEffort::Minimal,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::XHigh,
        ])
    );
}

#[test]
fn model_entry_reports_reasoning_effort_capability() {
    let entry = entry_from(
        r#"{"id":"claude-opus-4-8","reasoning":{"supported":true,"effort":["low","medium","high","xhigh","max","default",null]}}"#,
    );
    assert_eq!(
        entry.reported_reasoning_efforts(),
        Some(vec![
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::XHigh,
        ])
    );
}

#[test]
fn model_entry_without_reasoning_metadata_reports_none() {
    assert_eq!(
        entry_from(r#"{"id":"gpt-4o"}"#).reported_reasoning_efforts(),
        None
    );
    assert_eq!(
        entry_from(r#"{"id":"x","supported_reasoning_effort":[]}"#).reported_reasoning_efforts(),
        None
    );
}

#[test]
fn static_table_covers_xhigh_families() {
    assert_eq!(
        effort_supported_by_model_id("gpt-5.5"),
        Some(
            &[
                ReasoningEffort::None,
                ReasoningEffort::Minimal,
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
                ReasoningEffort::XHigh,
            ][..]
        )
    );
    assert_eq!(
        effort_supported_by_model_id("claude-opus-4-8"),
        Some(
            &[
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
                ReasoningEffort::XHigh
            ][..]
        )
    );
    assert_eq!(
        effort_supported_by_model_id("anthropic/claude-sonnet-4-6"),
        Some(
            &[
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High
            ][..]
        )
    );
    assert_eq!(
        effort_supported_by_model_id("gpt-5"),
        Some(
            &[
                ReasoningEffort::None,
                ReasoningEffort::Minimal,
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
            ][..]
        )
    );
    assert!(effort_supported_by_model_id("qwen3-coder").is_some());
    assert_eq!(effort_supported_by_model_id("gpt-4o"), None);
    assert_eq!(effort_supported_by_model_id("llama-3.2"), None);
}

#[test]
fn supported_reasoning_efforts_prefers_server_report_over_static_table() {
    assert_eq!(
        supported_reasoning_efforts("gpt-5.5", Some(&[ReasoningEffort::High])),
        vec![None, Some(ReasoningEffort::High)]
    );
    assert_eq!(
        supported_reasoning_efforts("gpt-5.5", None),
        vec![
            None,
            Some(ReasoningEffort::None),
            Some(ReasoningEffort::Minimal),
            Some(ReasoningEffort::Low),
            Some(ReasoningEffort::Medium),
            Some(ReasoningEffort::High),
            Some(ReasoningEffort::XHigh),
        ]
    );
    assert_eq!(
        supported_reasoning_efforts("gpt-4o", None),
        vec![
            None,
            Some(ReasoningEffort::None),
            Some(ReasoningEffort::Minimal),
            Some(ReasoningEffort::Low),
            Some(ReasoningEffort::Medium),
            Some(ReasoningEffort::High),
            Some(ReasoningEffort::XHigh),
        ]
    );
}

#[test]
fn client_seeds_reported_reasoning_efforts_and_supports_queries() {
    let client = OpenAiClient::new(
        "http://localhost:8000/v1".to_string(),
        None,
        "gpt-5.5".to_string(),
        None,
    );
    client.seed_reported_reasoning_efforts(&[entry_from(
        r#"{"id":"gpt-5.5","supported_reasoning_effort":["low","xhigh"]}"#,
    )]);
    assert_eq!(
        client.supported_reasoning_efforts("gpt-5.5"),
        vec![
            None,
            Some(ReasoningEffort::Low),
            Some(ReasoningEffort::XHigh)
        ]
    );
    assert!(!client
        .supported_reasoning_efforts("gpt-5.5")
        .contains(&Some(ReasoningEffort::High)));
}
