use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use clap::Parser;
use tokio::sync::mpsc;

use crate::config::Config;
use crate::goal::GoalOutcome;
use crate::llm::{
    ChatCompletionResponse, Choice, CompletionTokensDetails, FunctionCall, LlmClient, Message,
    ToolCall, ToolDefinition, Usage,
};
use crate::model_limits::ContextWindowSource;

use super::compaction::{is_context_length_error, truncate_utf8_head_tail};
use super::{Agent, AgentEvent, ExecutionMode, SharedExecutionMode};

struct MockLlmClient {
    responses: Mutex<VecDeque<Result<ChatCompletionResponse>>>,
    seen_requests: Mutex<Vec<Vec<Message>>>,
}

impl MockLlmClient {
    fn new(responses: Vec<Result<ChatCompletionResponse>>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            seen_requests: Mutex::new(Vec::new()),
        }
    }

    fn seen_requests(&self) -> Vec<Vec<Message>> {
        self.seen_requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmClient for MockLlmClient {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<ChatCompletionResponse> {
        self.seen_requests.lock().unwrap().push(messages.to_vec());
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(anyhow!("MockLlmClient ran out of scripted responses")))
    }
}

fn text_response(content: &str, total_tokens: u64) -> Result<ChatCompletionResponse> {
    Ok(ChatCompletionResponse {
        choices: vec![Choice {
            message: Message {
                role: "assistant".to_string(),
                content: Some(content.to_string()),
                tool_calls: None,
                tool_call_id: None,
            },
        }],
        usage: Some(Usage {
            prompt_tokens: total_tokens.saturating_sub(10),
            completion_tokens: 10.min(total_tokens),
            total_tokens,
            completion_tokens_details: None,
        }),
    })
}

fn bash_tool_response(
    call_id: &str,
    command: &str,
    total_tokens: u64,
) -> Result<ChatCompletionResponse> {
    Ok(ChatCompletionResponse {
        choices: vec![Choice {
            message: Message {
                role: "assistant".to_string(),
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: call_id.to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: "bash".to_string(),
                        arguments: serde_json::json!({ "command": command }).to_string(),
                    },
                }]),
                tool_call_id: None,
            },
        }],
        usage: Some(Usage {
            prompt_tokens: total_tokens.saturating_sub(20),
            completion_tokens: 20.min(total_tokens),
            total_tokens,
            completion_tokens_details: None,
        }),
    })
}

fn test_config() -> Config {
    let mut cfg = Config::parse_from(["harness", "--no-stream"]);
    cfg.compact_tokens = Some(1_000);
    cfg.compact_message_count = 0;
    cfg.max_turns = 8;
    cfg
}

fn drain_events(rx: &mut mpsc::UnboundedReceiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

#[tokio::test]
async fn mid_turn_proactive_compaction_resumes_work() {
    let client = Arc::new(MockLlmClient::new(vec![
        bash_tool_response("call_1", "echo step1", 1_200),
        text_response("Completed step 1 (echoed step1). Next: finish task.", 150),
        text_response("All done after compaction!", 300),
    ]));

    let cfg = test_config();
    let mode = SharedExecutionMode::new(ExecutionMode::Auto);
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    agent.run_turn("Do multi-step work", tx).await;
    let events = drain_events(&mut rx);

    let compacted_count = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::ContextCompacted { .. }))
        .count();
    assert_eq!(
        compacted_count, 1,
        "expected exactly one mid-turn compaction"
    );

    let final_msg = events.iter().find_map(|e| match e {
        AgentEvent::AssistantMessage(s) => Some(s.as_str()),
        _ => None,
    });
    assert_eq!(final_msg, Some("All done after compaction!"));
    assert!(
        !events.iter().any(|e| matches!(e, AgentEvent::Error(_))),
        "should not emit an error"
    );

    let seen = client.seen_requests();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[2].len(), 2);
    assert_eq!(seen[2][0].role, "system");
    let resume_prompt = seen[2][1].content.as_deref().unwrap_or("");
    assert!(resume_prompt.contains("Do multi-step work"));
    assert!(resume_prompt.contains("Completed step 1"));
    assert_eq!(agent.context_tokens, 300);
    assert_eq!(agent.cumulative_tokens, 1_650);
}

#[tokio::test]
async fn mid_turn_reactive_overflow_compacts_and_retries() {
    let client = Arc::new(MockLlmClient::new(vec![
        bash_tool_response("call_1", "echo hello", 500),
        Err(anyhow!(
            "API error (400 Bad Request): {{\"error\":{{\"code\":\"context_length_exceeded\",\"message\":\"maximum context length exceeded\"}}}}"
        )),
        text_response("Ran echo hello. Ready to answer.", 100),
        text_response("Recovered and completed!", 250),
    ]));

    let mut cfg = test_config();
    cfg.compact_tokens = Some(10_000);
    let mode = SharedExecutionMode::new(ExecutionMode::Auto);
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    agent.run_turn("Run echo and report", tx).await;
    let events = drain_events(&mut rx);

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ContextCompacted { .. })),
        "expected reactive compaction event"
    );
    assert!(
        !events.iter().any(|e| matches!(e, AgentEvent::Error(_))),
        "reactive recovery should avoid emitting a fatal error"
    );
    let final_msg = events.iter().find_map(|e| match e {
        AgentEvent::AssistantMessage(s) => Some(s.as_str()),
        _ => None,
    });
    assert_eq!(final_msg, Some("Recovered and completed!"));
}

#[tokio::test]
async fn reactive_overflow_falls_back_to_trim_when_summarizer_also_overflows() {
    let client = Arc::new(MockLlmClient::new(vec![
        bash_tool_response("call_1", "echo one", 200),
        bash_tool_response("call_2", "echo two", 300),
        bash_tool_response("call_3", "echo three", 400),
        Err(anyhow!(
            "API error (400): prompt is too long for context window"
        )),
        Err(anyhow!(
            "API error (400): prompt is too long for context window"
        )),
        Err(anyhow!(
            "API error (400): prompt is too long for context window"
        )),
        text_response("Completed after fallback trim!", 350),
    ]));

    let mut cfg = test_config();
    cfg.compact_tokens = Some(50_000);
    let mode = SharedExecutionMode::new(ExecutionMode::Auto);
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    agent.run_turn("Multi-step task", tx).await;
    let events = drain_events(&mut rx);

    assert!(events
        .iter()
        .any(|e| matches!(e, AgentEvent::ContextCompacted { .. })));
    assert!(!events.iter().any(|e| matches!(e, AgentEvent::Error(_))));
    let final_msg = events.iter().find_map(|e| match e {
        AgentEvent::AssistantMessage(s) => Some(s.as_str()),
        _ => None,
    });
    assert_eq!(final_msg, Some("Completed after fallback trim!"));

    let seen = client.seen_requests();
    let retried = seen.last().expect("retried request recorded");
    assert_eq!(retried[0].role, "system");
    for (idx, msg) in retried.iter().enumerate() {
        if msg.role == "tool" {
            assert!(idx > 0, "tool message must not be first");
            let prev_is_tool_or_call = retried[idx - 1].role == "tool"
                || retried[idx - 1]
                    .tool_calls
                    .as_ref()
                    .is_some_and(|c| !c.is_empty());
            assert!(
                prev_is_tool_or_call,
                "orphaned tool message after fallback trim"
            );
        }
    }
}

#[tokio::test]
async fn compaction_resets_context_tokens_but_preserves_cumulative_max_tokens_budget() {
    let client = Arc::new(MockLlmClient::new(vec![
        bash_tool_response("call_1", "echo a", 1_200),
        text_response("Summary after step 1.", 200),
        bash_tool_response("call_2", "echo b", 400),
        text_response("Should never be reached", 100),
    ]));

    let mut cfg = test_config();
    cfg.compact_tokens = Some(1_000);
    cfg.max_tokens = Some(1_700);
    let mode = SharedExecutionMode::new(ExecutionMode::Auto);
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    agent.run_turn("Budget test", tx).await;
    let events = drain_events(&mut rx);

    let compacted_count = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::ContextCompacted { .. }))
        .count();
    assert_eq!(
        compacted_count, 1,
        "should compact once and not loop on step 2"
    );

    let budget_err = events.iter().any(|e| match e {
        AgentEvent::Error(msg) => msg.contains("Token budget exceeded"),
        _ => false,
    });
    assert!(
        budget_err,
        "cumulative --max-tokens budget should still stop execution"
    );
}

#[tokio::test]
async fn goal_mode_mid_turn_compaction_preserves_objective_and_completes() {
    let client = Arc::new(MockLlmClient::new(vec![
        bash_tool_response("call_1", "echo progress", 1_500),
        text_response("Progress: ran echo progress. Next: mark complete.", 120),
        text_response(
            "Done!\n<GOAL_COMPLETE>Finished objective</GOAL_COMPLETE>",
            300,
        ),
    ]));

    let cfg = test_config();
    let mode = SharedExecutionMode::new(ExecutionMode::Auto);
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    let outcome = agent.run_goal("Build widget", None, 3, 1_000, 0, tx).await;
    let events = drain_events(&mut rx);

    assert_eq!(
        outcome,
        GoalOutcome::Completed("Finished objective".to_string())
    );
    assert!(events
        .iter()
        .any(|e| matches!(e, AgentEvent::ContextCompacted { .. })));

    let seen = client.seen_requests();
    assert_eq!(seen.len(), 3);
    let resumed_prompt = seen[2][1].content.as_deref().unwrap_or("");
    assert!(resumed_prompt.contains("Build widget"));
    assert!(resumed_prompt.contains("Progress Checkpoint"));
}

#[test]
fn context_length_error_detection_matches_common_providers() {
    assert!(is_context_length_error(&anyhow!(
        "API error (400): This model's maximum context length is 32768 tokens"
    )));
    assert!(is_context_length_error(&anyhow!(
        "API error (400): context_length_exceeded"
    )));
    assert!(is_context_length_error(&anyhow!(
        "API error (400): prompt is too long: 40000 tokens > 32768"
    )));
    assert!(!is_context_length_error(&anyhow!(
        "API error (500): Internal server error"
    )));
    assert!(!is_context_length_error(&anyhow!(
        "API error (429): Rate limit reached"
    )));
}

#[test]
fn utf8_safe_truncation_handles_multibyte_chars() {
    let text = "🔥日本語テスト—".repeat(500);
    let truncated = truncate_utf8_head_tail(&text, 128);
    assert!(truncated.len() <= 128);
    assert!(truncated.contains("[truncated for compaction]"));
    let tiny = truncate_utf8_head_tail(&text, 10);
    assert!(tiny.len() <= 10);
}

#[tokio::test]
async fn preflight_tool_output_tokens_trigger_compaction_before_next_llm_call() {
    // Round 0 response uses 800 tokens (below 1_000 compact threshold),
    // but the bash command prints ~1_600 chars (~400 tokens), pushing pre-flight
    // context_tokens above 1_000 so round 1 compacts BEFORE calling the LLM.
    let client = Arc::new(MockLlmClient::new(vec![
        bash_tool_response("call_1", "python3 -c 'print(\"x\" * 1600)'", 800),
        text_response("Summary of big output.", 120),
        text_response("Finished cleanly without overflowing!", 220),
    ]));

    let cfg = test_config();
    let mode = SharedExecutionMode::new(ExecutionMode::Auto);
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    agent.run_turn("Generate output", tx).await;
    let events = drain_events(&mut rx);

    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::ContextCompacted { .. }))
            .count(),
        1,
        "large tool output should trigger pre-flight compaction before round 2"
    );
    assert_eq!(client.seen_requests().len(), 3);
}

#[tokio::test]
async fn reasoning_tokens_do_not_trigger_false_compaction() {
    // total_tokens is 3_500 (well above compact_tokens = 1_000),
    // but 3_000 of those are discarded reasoning tokens, so actual context is 500.
    let reasoning_tool_resp = Ok(ChatCompletionResponse {
        choices: vec![Choice {
            message: Message {
                role: "assistant".to_string(),
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call_r1".to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: "bash".to_string(),
                        arguments: serde_json::json!({ "command": "echo ok" }).to_string(),
                    },
                }]),
                tool_call_id: None,
            },
        }],
        usage: Some(Usage {
            prompt_tokens: 480,
            completion_tokens: 3_020,
            total_tokens: 3_500,
            completion_tokens_details: Some(CompletionTokensDetails {
                reasoning_tokens: 3_000,
            }),
        }),
    });

    let client = Arc::new(MockLlmClient::new(vec![
        reasoning_tool_resp,
        text_response("Completed without false compaction!", 550),
    ]));

    let cfg = test_config(); // compact_tokens = 1_000
    let mode = SharedExecutionMode::new(ExecutionMode::Auto);
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    agent.run_turn("Solve hard problem", tx).await;
    let events = drain_events(&mut rx);

    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::ContextCompacted { .. }))
            .count(),
        0,
        "discarded reasoning tokens should not trigger compaction"
    );
    assert_eq!(agent.cumulative_tokens, 4_050);
}

#[tokio::test]
async fn runtime_error_learns_smaller_server_context_window_and_recalibrates_budgets() {
    let client = Arc::new(MockLlmClient::new(vec![
        bash_tool_response("call_1", "echo hi", 500),
        Err(anyhow!(
            "API error (400): BadRequestError: 'max_model_len' (8192 tokens) exceeded by prompt"
        )),
        text_response("Summary fitting 8k server.", 100),
        text_response("Recovered with learned 8k budgets!", 200),
    ]));

    let cfg = Config::parse_from(["harness", "--no-stream", "--model", "qwen3-32b"]);
    let mode = SharedExecutionMode::new(ExecutionMode::Auto);
    let mut agent = Agent::new(client, &cfg, mode);
    // Initially assumes Qwen3 native 131k window
    assert_eq!(agent.budgets().context_window, 131_072);

    let (tx, mut rx) = mpsc::unbounded_channel();
    agent.run_turn("Test server KV cap learning", tx).await;
    let events = drain_events(&mut rx);

    assert_eq!(agent.budgets().context_window, 8_192);
    assert_eq!(agent.budgets().source, ContextWindowSource::RuntimeLearned);
    assert_eq!(agent.budgets().compact_tokens, 6_553);
    assert_eq!(agent.budgets().max_output_bytes, 4_915);
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ContextUpdated { budgets, .. } if budgets.context_window == 8_192
    )));
}

#[test]
fn switching_models_recomputes_budgets_and_flags_oversized_history() {
    let client = Arc::new(MockLlmClient::new(Vec::new()));
    let cfg = Config::parse_from(["harness", "--no-stream", "--model", "gpt-4.1"]);
    let mode = SharedExecutionMode::new(ExecutionMode::Auto);
    let mut agent = Agent::new(client, &cfg, mode);

    assert_eq!(agent.budgets().context_window, 1_047_576);
    assert_eq!(agent.budgets().max_output_bytes, 32_768);

    // Simulate an active conversation with ~10,000 tokens in history
    agent.load_messages(vec![
        Message::system("sys"),
        Message::user("a".repeat(20_000)),
        Message::user("b".repeat(20_000)),
    ]);

    // Switch down to an 8k model (compact threshold 6,553)
    let outcome = agent.set_model("llama-3-8b".to_string());
    assert_eq!(outcome.budgets.context_window, 8_192);
    assert_eq!(outcome.budgets.compact_tokens, 6_553);
    assert_eq!(outcome.budgets.max_output_bytes, 4_915);
    assert!(outcome.exceeds_compact_threshold);
}
