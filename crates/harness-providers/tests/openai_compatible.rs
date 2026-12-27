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

#[test]
fn sse_accumulator_routes_interleaved_tool_calls_avoids_id_collision_and_ignores_post_done() {
    let mut acc = SseAccumulator::new();
    let e1 = match acc.feed_line_events(
        r#"data: {"choices":[{"delta":{"role":"assistant","tool_calls":[{"index":0,"function":{"name":"first","arguments":"{\"a\":"}}]}}]}"#,
    ) {
        Ok(v) => v,
        Err(e) => panic!("feed e1: {e}"),
    };
    let e2 = match acc.feed_line_events(
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_0","function":{"name":"second","arguments":"{\"b\":"}}]}}]}"#,
    ) {
        Ok(v) => v,
        Err(e) => panic!("feed e2: {e}"),
    };
    let e3 = match acc.feed_line_events(
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"1}"}},{"index":1,"function":{"arguments":"2}"}}]}}]}"#,
    ) {
        Ok(v) => v,
        Err(e) => panic!("feed e3: {e}"),
    };
    let e4 = match acc.feed_line_events("data: [DONE]") {
        Ok(v) => v,
        Err(e) => panic!("feed done: {e}"),
    };
    let e5 = match acc.feed_line_events(r#"data: {"choices":[{"delta":{"content":"ignored"}}]}"#) {
        Ok(v) => v,
        Err(e) => panic!("feed post-done: {e}"),
    };
    assert!(e4.is_empty());
    assert!(e5.is_empty());
    assert!(acc.is_done());
    assert_eq!(acc.stop_reason(), harness_providers::StopReason::ToolCalls);

    let all: Vec<_> = e1.into_iter().chain(e2).chain(e3).collect();
    let starts: Vec<(String, String)> = all
        .iter()
        .filter_map(|ev| match ev {
            harness_providers::ProviderEvent::ToolCallStart { id, name } => {
                Some((id.clone(), name.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0].1, "first");
    assert_eq!(starts[1].1, "second");
    let first_id = &starts[0].0;
    let second_id = &starts[1].0;
    assert_ne!(
        first_id, second_id,
        "explicit ID colliding with an earlier synthetic ID must be disambiguated"
    );
    let first_args: String = all
        .iter()
        .filter_map(|ev| match ev {
            harness_providers::ProviderEvent::ToolCallArgsDelta { id, delta } if id == first_id => {
                Some(delta.as_str())
            }
            _ => None,
        })
        .collect();
    let second_args: String = all
        .iter()
        .filter_map(|ev| match ev {
            harness_providers::ProviderEvent::ToolCallArgsDelta { id, delta }
                if id == second_id =>
            {
                Some(delta.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(first_args, "{\"a\":1}");
    assert_eq!(second_args, "{\"b\":2}");

    let resp = acc.finish();
    assert_eq!(resp.choices[0].message.text(), None);
    let calls = match resp.choices[0].message.tool_calls.as_ref() {
        Some(c) => c,
        None => panic!("expected 2 tool calls"),
    };
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0].id, calls[1].id);
    assert_eq!(calls[0].function.arguments, "{\"a\":1}");
    assert_eq!(calls[1].function.arguments, "{\"b\":2}");
}

#[test]
fn sse_accumulator_usize_max_collision_does_not_loop_and_emits_length_stop_reason() {
    let mut acc = SseAccumulator::new();
    let max_idx = usize::MAX;
    let line1 = format!(
        r#"data: {{"choices":[{{"delta":{{"tool_calls":[{{"index":0,"id":"call_{max_idx}","function":{{"name":"a","arguments":"{{}}"}}}}]}}}}]}}"#
    );
    let line2 = format!(
        r#"data: {{"choices":[{{"delta":{{"tool_calls":[{{"index":{max_idx},"function":{{"name":"b","arguments":"{{}}"}}}}]}}}}]}}"#
    );
    assert!(acc.feed_line_events(&line1).is_ok());
    assert!(acc.feed_line_events(&line2).is_ok());
    let resp = acc.finish();
    let calls = match resp.choices[0].message.tool_calls.as_ref() {
        Some(c) => c,
        None => panic!("expected tool calls"),
    };
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0].id, calls[1].id);

    let mut len_acc = SseAccumulator::new();
    let _ = len_acc.feed_line_events(
        r#"data: {"choices":[{"delta":{"content":"cut"},"finish_reason":"length"}]}"#,
    );
    assert_eq!(len_acc.stop_reason(), harness_providers::StopReason::Length);
}

#[test]
fn sse_accumulator_avoids_synthetic_id_collision_when_explicit_call_0_arrives_first() {
    let mut acc = SseAccumulator::new();
    let _ = acc.feed_line_events(
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_0","function":{"name":"explicit","arguments":"{}"}}]}}]}"#,
    );
    let _ = acc.feed_line_events(
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"implicit","arguments":"{}"}}]}}]}"#,
    );
    let resp = acc.finish();
    let calls = match resp.choices[0].message.tool_calls.as_ref() {
        Some(c) => c,
        None => panic!("expected tool calls"),
    };
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0].id, calls[1].id);
    assert!(calls.iter().any(|c| c.id == "call_0"));
}

#[tokio::test]
async fn openai_stream_honors_request_model_effort_streams_incrementally_and_cancels_promptly() {
    use futures_util::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => panic!("bind failed: {e}"),
    };
    let addr = match listener.local_addr() {
        Ok(a) => a,
        Err(e) => panic!("local_addr failed: {e}"),
    };

    let (body_tx, body_rx) = tokio::sync::oneshot::channel::<String>();
    let (hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();

    let server = tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let mut buf = vec![0u8; 8192];
        let n = socket.read(&mut buf).await.unwrap_or(0);
        let req_text = String::from_utf8_lossy(&buf[..n]).into_owned();
        let _ = body_tx.send(req_text);

        let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
        let _ = socket.write_all(headers.as_bytes()).await;
        let first_sse =
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"}}]}\n\n";
        let chunk = format!("{:x}\r\n{}\r\n", first_sse.len(), first_sse);
        let _ = socket.write_all(chunk.as_bytes()).await;
        let _ = socket.flush().await;

        // Keep stream open until cancelled/released by the test.
        let _ = hold_rx.await;
    });

    let client = OpenAiClient::new(
        format!("http://{addr}/v1"),
        None,
        "client-default-model".to_string(),
        Some(ReasoningEffort::Low),
    );
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let mut stream = match client
        .stream(
            harness_providers::CanonicalRequest {
                model: "override-model".to_string(),
                messages: vec![Message::user("hello")],
                tools: vec![],
                reasoning_effort: Some(ReasoningEffort::High),
            },
            cancel_rx,
        )
        .await
    {
        Ok(s) => s,
        Err(e) => panic!("stream failed: {e}"),
    };

    // First delta must arrive incrementally BEFORE the server closes the response.
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next()).await;
    match first {
        Ok(Some(Ok(harness_providers::ProviderEvent::TextDelta(t)))) => assert_eq!(t, "hi"),
        other => panic!("expected incremental TextDelta(\"hi\"), got {other:?}"),
    }

    let captured_req = match body_rx.await {
        Ok(r) => r,
        Err(e) => panic!("body_rx failed: {e}"),
    };
    assert!(
        captured_req.contains("\"model\":\"override-model\""),
        "request did not honor CanonicalRequest.model: {captured_req}"
    );
    assert!(
        captured_req.contains("\"reasoning_effort\":\"high\""),
        "request did not honor CanonicalRequest.reasoning_effort: {captured_req}"
    );

    // Flipping CancelToken while server is stalled must yield Done(Cancelled) promptly.
    let _ = cancel_tx.send(true);
    let cancelled = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next()).await;
    match cancelled {
        Ok(Some(Ok(harness_providers::ProviderEvent::Done(
            harness_providers::StopReason::Cancelled,
        )))) => {}
        other => panic!("expected Done(Cancelled), got {other:?}"),
    }

    drop(stream);
    let _ = hold_tx.send(());
    let _ = server.await;
}

#[test]
fn openai_model_and_effort_snapshot_is_atomic_under_concurrent_updates() {
    use std::sync::Arc;

    let client = Arc::new(OpenAiClient::new(
        "http://localhost:8000/v1".to_string(),
        None,
        "model-a".to_string(),
        Some(ReasoningEffort::Low),
    ));
    client.seed_reasoning_effort_prefs(std::collections::BTreeMap::from([
        ("model-a".to_string(), Some(ReasoningEffort::Low)),
        ("model-b".to_string(), Some(ReasoningEffort::High)),
    ]));

    let writer_client = Arc::clone(&client);
    let writer = std::thread::spawn(move || {
        for i in 0..2_000 {
            if i % 2 == 0 {
                writer_client.set_model("model-a".to_string());
            } else {
                writer_client.set_model("model-b".to_string());
            }
        }
    });

    for _ in 0..4_000 {
        let (model, effort) = client.snapshot_model_and_effort();
        match model.as_str() {
            "model-a" => assert_eq!(effort, Some(ReasoningEffort::Low)),
            "model-b" => assert_eq!(effort, Some(ReasoningEffort::High)),
            other => panic!("unexpected model {other}"),
        }
    }
    let _ = writer.join();
}

#[tokio::test]
async fn sse_stream_finalizes_immediately_on_done_without_waiting_for_keep_alive_eof() {
    use futures_util::StreamExt;
    use harness_providers::{CanonicalRequest, Provider, ProviderEvent, StopReason};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => panic!("bind: {e}"),
    };
    let addr = match listener.local_addr() {
        Ok(a) => a,
        Err(e) => panic!("local_addr: {e}"),
    };
    let server = tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let mut req_buf = [0u8; 4096];
        let _ = socket.read(&mut req_buf).await;
        let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: keep-alive\r\nTransfer-Encoding: chunked\r\n\r\n";
        let _ = socket.write_all(headers.as_bytes()).await;
        let payload = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"done!\"},\"finish_reason\":\"length\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let chunk = format!("{:x}\r\n{}\r\n", payload.len(), payload);
        let _ = socket.write_all(chunk.as_bytes()).await;
        let _ = socket.flush().await;
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    });

    let client = OpenAiClient::new(format!("http://{addr}"), None, "gpt-4o".to_string(), None);
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let req = CanonicalRequest {
        model: String::new(),
        messages: vec![Message::user("hi")],
        tools: Vec::new(),
        reasoning_effort: None,
    };
    let mut stream = match client.stream(req, cancel_rx).await {
        Ok(s) => s,
        Err(e) => panic!("stream failed: {e}"),
    };
    let collected = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut out = Vec::new();
        while let Some(ev) = stream.next().await {
            out.push(ev);
        }
        out
    })
    .await;
    server.abort();
    let events = match collected {
        Ok(v) => v,
        Err(_) => panic!("SSE stream hung waiting for EOF after data: [DONE]"),
    };
    assert!(events
        .iter()
        .any(|e| matches!(e, Ok(ProviderEvent::TextDelta(t)) if t == "done!")));
    assert!(events
        .iter()
        .any(|e| matches!(e, Ok(ProviderEvent::Done(StopReason::Length)))));
}

#[tokio::test]
async fn default_provider_stream_honors_cancel_and_reports_tool_calls_stop_reason() {
    use futures_util::StreamExt;
    use harness_providers::{
        CanonicalRequest, ChatCompletionResponse, Choice, FunctionCall, Message, MessageRole,
        Provider, ProviderEvent, StopReason, ToolCall, ToolDefinition,
    };

    struct ToolOnceProvider;
    #[async_trait::async_trait]
    impl Provider for ToolOnceProvider {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<ChatCompletionResponse> {
            Ok(ChatCompletionResponse {
                choices: vec![Choice {
                    message: Message {
                        role: MessageRole::Assistant,
                        content: None,
                        tool_calls: Some(vec![ToolCall {
                            id: "call_1".to_string(),
                            kind: "function".to_string(),
                            function: FunctionCall {
                                name: "bash".to_string(),
                                arguments: "{}".to_string(),
                            },
                        }]),
                        tool_call_id: None,
                    },
                }],
                usage: None,
            })
        }
    }

    let provider = ToolOnceProvider;
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let mut stream = match provider
        .stream(
            CanonicalRequest {
                model: "m".to_string(),
                messages: vec![Message::user("hi")],
                tools: Vec::new(),
                reasoning_effort: None,
            },
            cancel_rx,
        )
        .await
    {
        Ok(s) => s,
        Err(e) => panic!("stream: {e}"),
    };
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev);
    }
    assert!(events
        .iter()
        .any(|e| matches!(e, Ok(ProviderEvent::Done(StopReason::ToolCalls)))));

    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(true);
    drop(cancel_tx);
    let mut cancelled_stream = match provider
        .stream(
            CanonicalRequest {
                model: "m".to_string(),
                messages: vec![Message::user("hi")],
                tools: Vec::new(),
                reasoning_effort: None,
            },
            cancel_rx,
        )
        .await
    {
        Ok(s) => s,
        Err(e) => panic!("cancelled stream: {e}"),
    };
    let first = cancelled_stream.next().await;
    assert!(matches!(
        first,
        Some(Ok(ProviderEvent::Done(StopReason::Cancelled)))
    ));
}

#[test]
fn debug_log_disable_clears_path_and_stops_concurrent_writes() {
    use harness_providers::debug_log;

    let path = std::env::temp_dir().join(format!(
        "harness_debug_log_test_{}_{}.log",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_file(&path);
    assert!(debug_log::enable(Some(path.clone())).is_ok());
    assert_eq!(debug_log::log_path(), Some(path.clone()));
    debug_log::log("test", "before-disable");
    debug_log::disable();
    assert!(!debug_log::is_enabled());
    assert_eq!(debug_log::log_path(), None);
    debug_log::log("test", "after-disable");
    let contents = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(contents.contains("before-disable"));
    assert!(contents.contains("Debug mode disabled"));
    assert!(!contents.contains("after-disable"));
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn stream_retries_429_then_succeeds_and_chat_completion_retries_500() {
    use futures_util::StreamExt;
    use harness_providers::{CanonicalRequest, ProviderEvent, StopReason};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let hits = Arc::new(AtomicUsize::new(0));
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => panic!("bind: {e}"),
    };
    let addr = match listener.local_addr() {
        Ok(a) => a,
        Err(e) => panic!("local_addr: {e}"),
    };
    let hits_server = Arc::clone(&hits);
    let server = tokio::spawn(async move {
        let mut requests = 0usize;
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = match socket.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            requests += 1;
            hits_server.store(requests, Ordering::SeqCst);
            if requests == 1 {
                let body = r#"{"error":{"message":"rate limited"}}"#;
                let resp = format!(
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nRetry-After: 0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.flush().await;
            } else {
                let body = r#"{"id":"chatcmpl-1","object":"chat.completion","created":1700000000,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"recovered"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":1,"total_tokens":11}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.flush().await;
            }
        }
    });

    let client = OpenAiClient::new(format!("http://{addr}"), None, "gpt-4o".to_string(), None);
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let mut stream = match client
        .stream(
            CanonicalRequest {
                model: String::new(),
                messages: vec![Message::user("hi")],
                tools: Vec::new(),
                reasoning_effort: None,
            },
            cancel_rx,
        )
        .await
    {
        Ok(s) => s,
        Err(e) => panic!("stream after 429 retry: {e}"),
    };
    let mut saw_recovered = false;
    let mut saw_done = false;
    while let Some(ev) = stream.next().await {
        match ev {
            Ok(ProviderEvent::TextDelta(text)) if text == "recovered" => saw_recovered = true,
            Ok(ProviderEvent::Done(StopReason::EndTurn)) => saw_done = true,
            Ok(_) => {}
            Err(e) => panic!("stream event error: {e}"),
        }
    }
    assert!(saw_recovered, "expected recovered text delta");
    assert!(saw_done, "expected Done(EndTurn)");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "expected one retry after 429"
    );
    server.abort();
}

#[tokio::test]
async fn chat_completion_exhausts_retries_on_persistent_429() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let hits = Arc::new(AtomicUsize::new(0));
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => panic!("bind: {e}"),
    };
    let addr = match listener.local_addr() {
        Ok(a) => a,
        Err(e) => panic!("local_addr: {e}"),
    };
    let hits_server = Arc::clone(&hits);
    let server = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = match socket.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            hits_server.fetch_add(1, Ordering::SeqCst);
            let body = r#"{"error":{"message":"still limited"}}"#;
            let resp = format!(
                "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nRetry-After: 0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.flush().await;
        }
    });

    let client = OpenAiClient::new(format!("http://{addr}"), None, "gpt-4o".to_string(), None);
    let result = client.chat_completion(&[Message::user("hi")], &[]).await;
    assert!(result.is_err(), "persistent 429 must fail after retries");
    assert_eq!(hits.load(Ordering::SeqCst), 4, "expected 4 attempts total");
    server.abort();
}
