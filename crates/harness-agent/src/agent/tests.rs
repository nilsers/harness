#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::goal::run_goal;
use super::tools::observe_finished_job;
use super::turn::run_turn;
use std::collections::VecDeque;
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::config::Config;
use crate::goal::GoalOutcome;
use crate::llm::{
    ChatCompletionResponse, Choice, CompletionTokensDetails, FunctionCall, Message, MessageContent,
    MessageRole, ToolCall, ToolDefinition, Usage,
};
use crate::model_limits::ContextWindowSource;

use super::compaction::{
    estimate_message_tokens, estimate_text_tokens, is_context_length_error, truncate_utf8_head_tail,
};
use super::{Agent, AgentEvent, AgentHandle, ExecutionMode};

type BlockedCall = (
    usize,
    Arc<tokio::sync::Notify>,
    Arc<tokio::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
);

struct MockProvider {
    responses: Mutex<VecDeque<Result<ChatCompletionResponse>>>,
    seen_requests: Mutex<Vec<Vec<Message>>>,
    block_call: Mutex<Option<BlockedCall>>,
    stream_error_call: Mutex<Option<usize>>,
}

impl MockProvider {
    fn new(responses: Vec<Result<ChatCompletionResponse>>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            seen_requests: Mutex::new(Vec::new()),
            block_call: Mutex::new(None),
            stream_error_call: Mutex::new(None),
        }
    }

    fn fail_stream_at(&self, call: usize) {
        *self.stream_error_call.lock().unwrap() = Some(call);
    }

    fn block_call(
        &self,
        call: usize,
    ) -> (Arc<tokio::sync::Notify>, tokio::sync::oneshot::Sender<()>) {
        let entered = Arc::new(tokio::sync::Notify::new());
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self.block_call.lock().unwrap() = Some((
            call,
            entered.clone(),
            Arc::new(tokio::sync::Mutex::new(Some(release_rx))),
        ));
        (entered, release_tx)
    }

    fn seen_requests(&self) -> Vec<Vec<Message>> {
        self.seen_requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl harness_providers::Provider for MockProvider {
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
            .unwrap_or_else(|| Err(anyhow!("MockProvider ran out of scripted responses")))
    }
    async fn stream(
        &self,
        request: harness_providers::CanonicalRequest,
        _cancel: harness_providers::CancelToken,
    ) -> Result<harness_providers::ProviderStream, harness_providers::ProviderError> {
        let call = {
            let mut requests = self.seen_requests.lock().unwrap();
            requests.push(request.messages.clone());
            requests.len()
        };
        let blocked = self.block_call.lock().unwrap().clone();
        if let Some((blocked_call, entered, release)) = blocked {
            if blocked_call == call {
                entered.notify_one();
                if let Some(release) = release.lock().await.take() {
                    let _ = release.await;
                }
            }
        }
        if *self.stream_error_call.lock().unwrap() == Some(call) {
            return Ok(Box::pin(futures_util::stream::iter(vec![
                Ok(harness_providers::ProviderEvent::TextDelta(
                    "partial".to_string(),
                )),
                Err(harness_providers::ProviderError::InvalidEvent(
                    "scripted stream failure".to_string(),
                )),
            ])));
        }
        let response = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(anyhow!("MockProvider ran out of scripted responses")))
            .map_err(|e| harness_providers::ProviderError::Request(e.to_string()))?;
        let mut events: Vec<
            Result<harness_providers::ProviderEvent, harness_providers::ProviderError>,
        > = Vec::new();
        if let Some(choice) = response.choices.first() {
            let text = choice.message.text_lossy();
            if !text.is_empty() {
                events.push(Ok(harness_providers::ProviderEvent::TextDelta(
                    text.into_owned(),
                )));
            }
            let mut has_tool_calls = false;
            if let Some(calls) = &choice.message.tool_calls {
                has_tool_calls = !calls.is_empty();
                for call in calls {
                    events.push(Ok(harness_providers::ProviderEvent::ToolCallStart {
                        id: call.id.clone(),
                        name: call.function.name.clone(),
                    }));
                    if !call.function.arguments.is_empty() {
                        events.push(Ok(harness_providers::ProviderEvent::ToolCallArgsDelta {
                            id: call.id.clone(),
                            delta: call.function.arguments.clone(),
                        }));
                    }
                }
            }
            if let Some(usage) = response.usage {
                events.push(Ok(harness_providers::ProviderEvent::Usage(usage)));
            }
            let stop_reason = if has_tool_calls {
                harness_providers::StopReason::ToolCalls
            } else {
                harness_providers::StopReason::EndTurn
            };
            events.push(Ok(harness_providers::ProviderEvent::Done(stop_reason)));
            return Ok(Box::pin(futures_util::stream::iter(events)));
        }
        if let Some(usage) = response.usage {
            events.push(Ok(harness_providers::ProviderEvent::Usage(usage)));
        }
        events.push(Ok(harness_providers::ProviderEvent::Done(
            harness_providers::StopReason::EndTurn,
        )));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
}

fn text_response(content: &str, total_tokens: u64) -> Result<ChatCompletionResponse> {
    Ok(ChatCompletionResponse {
        choices: vec![Choice {
            message: Message::assistant(content),
        }],
        usage: Some(Usage {
            prompt_tokens: total_tokens.saturating_sub(10),
            completion_tokens: 10.min(total_tokens),
            total_tokens,
            ..Default::default()
        }),
    })
}

fn tool_response(
    call_id: &str,
    tool_name: &str,
    arguments: serde_json::Value,
    total_tokens: u64,
) -> Result<ChatCompletionResponse> {
    Ok(ChatCompletionResponse {
        choices: vec![Choice {
            message: Message {
                role: MessageRole::Assistant,
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: call_id.to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: tool_name.to_string(),
                        arguments: arguments.to_string(),
                    },
                }]),
                tool_call_id: None,
            },
        }],
        usage: Some(Usage {
            prompt_tokens: total_tokens.saturating_sub(20),
            completion_tokens: 20.min(total_tokens),
            total_tokens,
            ..Default::default()
        }),
    })
}

fn bash_tool_response(
    call_id: &str,
    command: &str,
    total_tokens: u64,
) -> Result<ChatCompletionResponse> {
    tool_response(
        call_id,
        "bash",
        serde_json::json!({ "command": command }),
        total_tokens,
    )
}

fn skill_tool_response(
    call_id: &str,
    skill_id: &str,
    total_tokens: u64,
) -> Result<ChatCompletionResponse> {
    tool_response(
        call_id,
        "skill",
        serde_json::json!({ "skill_id": skill_id }),
        total_tokens,
    )
}

fn skill_test_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "harness_skill_tool_{label}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    assert!(fs::create_dir_all(dir.join(".harness/skills")).is_ok());
    dir
}

fn write_skill(workdir: &Path, skill_id: &str, description: &str, body: &str, disabled: bool) {
    let skill_dir = workdir.join(".harness/skills").join(skill_id);
    assert!(fs::create_dir_all(&skill_dir).is_ok());
    let disabled_line = if disabled {
        "disable-model-invocation: true\n"
    } else {
        ""
    };
    assert!(fs::write(
        skill_dir.join("SKILL.md"),
        format!(
            "---\nname: {skill_id}\ndescription: {description}\n{disabled_line}---\n\n{body}\n"
        ),
    )
    .is_ok());
}

fn base_config() -> Config {
    Config {
        no_stream: true,
        ..Config::default()
    }
}

fn test_config() -> Config {
    let mut cfg = base_config();
    cfg.compact_tokens = Some(1_000);
    cfg.compact_message_count = 0;
    cfg.max_turns = Some(8);
    cfg
}

fn drain_events(rx: &mut mpsc::UnboundedReceiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

fn expectation_ok<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("expectation test failed: {error:?}"),
    }
}

fn expectation_some<T>(option: Option<T>) -> T {
    match option {
        Some(value) => value,
        None => panic!("expectation test option was None"),
    }
}

fn expectation_test_pack(max_reminders: usize) -> crate::rules::expectations::ExpectationPack {
    expectation_ok(crate::rules::expectations::ExpectationPack::parse(
        &format!(
            r#"{{"version":1,"expectations":[{{"id":"verify-after-edit","trigger":{{"tool":"bash","argument_contains":">>","result":"succeeded"}},"require":{{"tool":"bash","argument_contains":"test","result":"succeeded"}},"reminder":"Run the tests before finishing.","max_reminders":{max_reminders}}}]}}"#
        ),
    ))
}

fn expectation_test_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "harness_expectations_{label}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    expectation_ok(fs::create_dir_all(&dir));
    dir
}

fn expectation_agent(
    client: Arc<MockProvider>,
    workdir: &Path,
    max_reminders: usize,
) -> Agent<MockProvider> {
    let mut cfg = test_config();
    cfg.workdir = Some(workdir.to_path_buf());
    cfg.expectations = Some(expectation_test_pack(max_reminders));
    cfg.no_decisions = true;
    cfg.yolo = true;
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Yolo);
    agent.jobs = crate::tool::JobRegistry::with_dir(workdir.join("jobs"));
    agent
}

fn request_has_reminder(request: &[Message]) -> bool {
    request.last().is_some_and(|message| {
        message.role == MessageRole::User && message.text_lossy().contains("Run the tests")
    })
}

#[cfg(unix)]
#[tokio::test]
async fn expectation_edit_reminds_then_successful_test_finishes() {
    let dir = expectation_test_dir("success");
    let bin = dir.join(".harness/bin");
    expectation_ok(fs::create_dir_all(&bin));
    let mock_harness = bin.join("harness");
    expectation_ok(fs::write(&mock_harness, "#!/bin/sh\nexit 0\n"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = expectation_ok(fs::metadata(&mock_harness)).permissions();
        permissions.set_mode(0o755);
        expectation_ok(fs::set_permissions(&mock_harness, permissions));
    }
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("edit", "printf change >> expectation.txt", 100),
        text_response("I should verify.", 100),
        bash_tool_response("test", "harness run test", 100),
        text_response("Verified.", 100),
    ]));
    let mut agent = expectation_agent(client.clone(), &dir, 2);
    agent.expectations = Some(crate::rules::expectations::Expectations::new(
        expectation_ok(crate::rules::expectations::ExpectationPack::parse(
            r#"{"version":1,"expectations":[{"id":"verify-after-edit","trigger":{"tool":"bash","argument_contains":">>","result":"succeeded"},"require":{"tool":"bash","argument_contains":"harness run test","result":"succeeded"},"reminder":"Run the tests before finishing.","max_reminders":2}]}"#,
        )),
    ));
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Edit and verify", &tx).await;
    let requests = client.seen_requests();
    assert_eq!(requests.len(), 4);
    assert!(request_has_reminder(&requests[2]));
    assert!(!agent
        .messages()
        .iter()
        .any(|message| message.text_lossy().contains("Run the tests")));
    let history = agent.messages();
    for (index, message) in history.iter().enumerate() {
        if let Some(calls) = &message.tool_calls {
            for call in calls {
                assert!(history[index + 1..].iter().any(|candidate| {
                    candidate.role == MessageRole::Tool
                        && candidate.tool_call_id.as_deref() == Some(call.id.as_str())
                }));
            }
        }
    }
    assert!(!drain_events(&mut rx)
        .iter()
        .any(|event| matches!(event, AgentEvent::Error(_))));
    assert_eq!(
        expectation_ok(fs::read_to_string(dir.join("expectation.txt"))),
        "change"
    );
    expectation_ok(fs::remove_dir_all(dir));
}

#[tokio::test]
async fn expectation_failed_test_repeats_up_to_cap_then_finishes() {
    let dir = expectation_test_dir("repeat");
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("edit", "printf change >> expectation.txt", 100),
        text_response("First finish.", 100),
        bash_tool_response("test1", "test -f missing.txt", 100),
        text_response("Second finish.", 100),
        bash_tool_response("test2", "test -f still-missing.txt", 100),
        text_response("Third finish.", 100),
    ]));
    let mut agent = expectation_agent(client.clone(), &dir, 2);
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Edit and verify", &tx).await;
    let requests = client.seen_requests();
    assert_eq!(requests.len(), 6);
    assert!(request_has_reminder(&requests[2]));
    assert!(request_has_reminder(&requests[4]));
    assert!(!drain_events(&mut rx)
        .iter()
        .any(|event| matches!(event, AgentEvent::Error(_))));
    expectation_ok(fs::remove_dir_all(dir));
}

#[tokio::test]
async fn expectation_without_flag_keeps_single_finish_request() {
    let dir = expectation_test_dir("disabled");
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("edit", "printf change >> expectation.txt", 100),
        text_response("Done.", 100),
    ]));
    let mut cfg = test_config();
    cfg.workdir = Some(dir.clone());
    cfg.no_decisions = true;
    cfg.yolo = true;
    let mut agent = Agent::new(client.clone(), &cfg, ExecutionMode::Yolo);
    let (tx, _rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Edit", &tx).await;
    assert_eq!(client.seen_requests().len(), 2);
    expectation_ok(fs::remove_dir_all(dir));
}

#[tokio::test]
async fn expectation_reminder_continuation_obeys_max_turns() {
    let dir = expectation_test_dir("max_turns");
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("edit", "printf change >> expectation.txt", 100),
        text_response("Finish at the round limit.", 100),
    ]));
    let mut agent = expectation_agent(client.clone(), &dir, 3);
    agent.max_turns = Some(2);
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Edit", &tx).await;
    assert_eq!(client.seen_requests().len(), 2);
    assert!(agent.pending_expectation_reminder.is_none());
    assert!(drain_events(&mut rx)
        .iter()
        .any(|event| matches!(event, AgentEvent::TurnFinished)));
    expectation_ok(fs::remove_dir_all(dir));
}

#[tokio::test]
async fn expectation_provider_failure_does_not_consume_budget_or_leak_reminder() {
    let dir = expectation_test_dir("provider_error");
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("edit", "printf change >> expectation.txt", 100),
        text_response("First finish.", 100),
        Err(anyhow!("scripted provider failure")),
        text_response("Retry finish.", 100),
        bash_tool_response("test", "test -f expectation.txt", 100),
        text_response("Verified on retry.", 100),
    ]));
    let mut agent = expectation_agent(client.clone(), &dir, 1);
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Edit", &tx).await;
    assert!(agent.pending_expectation_reminder.is_none());
    assert!(drain_events(&mut rx)
        .iter()
        .any(|event| matches!(event, AgentEvent::Error(_))));
    run_turn(&mut agent, "Retry verification", &tx).await;
    let requests = client.seen_requests();
    assert_eq!(requests.len(), 6);
    assert!(!request_has_reminder(&requests[3]));
    assert!(request_has_reminder(&requests[4]));
    assert!(!request_has_reminder(&requests[5]));
    assert!(!drain_events(&mut rx)
        .iter()
        .any(|event| matches!(event, AgentEvent::Error(_))));
    expectation_ok(fs::remove_dir_all(dir));
}

#[tokio::test]
async fn expectation_background_completion_satisfies_before_finish() {
    let dir = expectation_test_dir("background");
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("edit", "printf change >> expectation.txt", 100),
        tool_response(
            "background",
            "bash",
            serde_json::json!({
                "command": "sleep 0.1; test -f expectation.txt",
                "background": true,
                "job_timeout_secs": 10
            }),
            100,
        ),
        text_response("Job finished.", 100),
    ]));
    let mut agent = expectation_agent(client.clone(), &dir, 1);
    agent.max_turns = Some(2);
    let (tx, _rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Edit and run a background test", &tx).await;
    let job_id = expectation_some(agent.jobs.all().next()).id;
    let completed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let meta = expectation_some(crate::tool::jobs::meta::load_meta_in(
                &agent.jobs.jobs_dir(),
                job_id,
            ));
            if !meta.state.is_running() {
                break meta;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    let meta = expectation_ok(completed);
    assert!(matches!(
        meta.state,
        crate::tool::jobs::JobState::Done { exit_code: Some(0) }
    ));
    run_turn(&mut agent, "Finish after the job", &tx).await;
    let requests = client.seen_requests();
    assert_eq!(requests.len(), 3);
    assert!(!requests.iter().any(|request| request_has_reminder(request)));
    assert!(agent.observed_finished_jobs.len() == 1);
    assert!(expectation_some(agent.expectations.as_mut())
        .on_finish()
        .is_none());
    expectation_ok(fs::remove_dir_all(dir));
}

#[tokio::test]
async fn expectation_stream_error_does_not_consume_budget() {
    let dir = expectation_test_dir("stream_error");
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("edit", "printf change >> expectation.txt", 100),
        text_response("First finish.", 100),
        text_response("Retry finish.", 100),
        bash_tool_response("test", "test -f expectation.txt", 100),
        text_response("Verified.", 100),
    ]));
    client.fail_stream_at(3);
    let mut agent = expectation_agent(client.clone(), &dir, 1);
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Edit", &tx).await;
    assert!(agent.pending_expectation_reminder.is_none());
    assert!(drain_events(&mut rx)
        .iter()
        .any(|event| matches!(event, AgentEvent::Error(_))));
    run_turn(&mut agent, "Retry", &tx).await;
    let requests = client.seen_requests();
    assert_eq!(requests.len(), 6);
    assert!(request_has_reminder(&requests[2]));
    assert!(!request_has_reminder(&requests[3]));
    assert!(request_has_reminder(&requests[4]));
    assert!(!request_has_reminder(&requests[5]));
    expectation_ok(fs::remove_dir_all(dir));
}

#[tokio::test]
async fn expectation_cancellation_clears_pending_without_consuming_budget() {
    let dir = expectation_test_dir("cancel");
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("edit", "printf change >> expectation.txt", 100),
        text_response("First finish.", 100),
        text_response("Next turn must remind again.", 100),
        bash_tool_response("test", "test -f expectation.txt", 100),
        text_response("Verified.", 100),
    ]));
    let (entered, release) = client.block_call(3);
    let agent = expectation_agent(client.clone(), &dir, 1);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = AgentHandle::spawn(agent, tx.clone());
    let cancel = handle.submit_turn("Edit".to_string(), Vec::new());
    let entered_result =
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified()).await;
    assert!(entered_result.is_ok());
    cancel.cancel();
    let _ = release.send(());
    let mut finished = false;
    let cancelled = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !finished {
            finished = drain_events(&mut rx)
                .iter()
                .any(|event| matches!(event, AgentEvent::TurnFinished));
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    expectation_ok(cancelled);

    handle.submit_turn("Retry".to_string(), Vec::new());
    finished = false;
    let completed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let events = drain_events(&mut rx);
            finished |= events
                .iter()
                .any(|event| matches!(event, AgentEvent::TurnFinished));
            if client.seen_requests().len() >= 6 && finished {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    let requests = client.seen_requests();
    assert!(
        completed.is_ok(),
        "retry did not finish; requests={} last={:?}",
        requests.len(),
        requests
            .last()
            .map(|request| request.last().map(Message::text_lossy))
    );
    assert_eq!(requests.len(), 6);
    assert!(request_has_reminder(&requests[2]));
    assert!(!request_has_reminder(&requests[3]));
    assert!(request_has_reminder(&requests[4]));
    assert!(!request_has_reminder(&requests[5]));
    drop(handle);
    expectation_ok(fs::remove_dir_all(dir));
}

#[tokio::test]
async fn expectation_background_outcomes_are_ordered_and_observed_once() {
    let dir = expectation_test_dir("job_outcomes");
    let client = Arc::new(MockProvider::new(Vec::new()));
    let mut agent = expectation_agent(client.clone(), &dir, 3);
    for (id, command, state) in [
        (
            2,
            "test -f second",
            crate::tool::jobs::JobState::Done { exit_code: None },
        ),
        (
            1,
            "printf first >> expectation.txt",
            crate::tool::jobs::JobState::Done { exit_code: Some(0) },
        ),
        (3, "test -f third", crate::tool::jobs::JobState::TimedOut),
        (4, "test -f fourth", crate::tool::jobs::JobState::Killed),
        (
            5,
            "test -f fifth",
            crate::tool::jobs::JobState::Done { exit_code: Some(1) },
        ),
    ] {
        observe_finished_job(
            &mut agent,
            crate::tool::jobs::meta::JobMeta {
                id,
                pid: 0,
                state,
                command: command.to_string(),
                started_at: 0,
                finished_at: Some(1),
                timeout_secs: 1,
                log_path: String::new(),
                timeout: false,
            },
        );
    }
    assert_eq!(
        agent
            .observed_finished_jobs
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5]
    );
    assert!(expectation_some(agent.expectations.as_mut())
        .on_finish()
        .is_some());
    expectation_some(agent.expectations.as_mut()).clear_pending();

    for id in 1..=5 {
        observe_finished_job(
            &mut agent,
            crate::tool::jobs::meta::JobMeta {
                id,
                pid: 0,
                state: crate::tool::jobs::JobState::Done { exit_code: Some(0) },
                command: "duplicate".to_string(),
                started_at: 0,
                finished_at: Some(1),
                timeout_secs: 1,
                log_path: String::new(),
                timeout: false,
            },
        );
    }
    assert_eq!(agent.observed_finished_jobs.len(), 5);
    expectation_ok(fs::remove_dir_all(dir));
}

#[cfg(unix)]
#[tokio::test]
async fn expectation_reference_pack_runs_harness_test_component() {
    use std::os::unix::fs::PermissionsExt;

    let dir = expectation_test_dir("reference_pack");
    let bin = dir.join(".harness/bin");
    expectation_ok(fs::create_dir_all(&bin));
    let mock_harness = bin.join("harness");
    expectation_ok(fs::write(
        &mock_harness,
        "#!/bin/sh\n[ \"$1\" = run ] && [ \"$2\" = test -o \"$2\" = check -o \"$2\" = verify ]\n",
    ));
    let mut permissions = expectation_ok(fs::metadata(&mock_harness)).permissions();
    permissions.set_mode(0o755);
    expectation_ok(fs::set_permissions(&mock_harness, permissions));

    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("edit", "printf change >> expectation.txt", 100),
        text_response("First finish.", 100),
        bash_tool_response("test", "harness run test", 100),
        text_response("Tests remind about remaining checks.", 100),
        bash_tool_response("check", "harness run check", 100),
        text_response("All checks passed.", 100),
    ]));
    let mut cfg = test_config();
    cfg.workdir = Some(dir.clone());
    cfg.expectations = Some(expectation_ok(
        crate::rules::expectations::ExpectationPack::parse(include_str!(
            "../../tests/fixtures/expectations-harness.json"
        )),
    ));
    cfg.no_decisions = true;
    cfg.yolo = true;
    let mut agent = Agent::new(client.clone(), &cfg, ExecutionMode::Yolo);
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Edit and run the reference verification", &tx).await;
    let requests = client.seen_requests();
    assert_eq!(requests.len(), 6);
    assert!(expectation_some(requests[2].last())
        .text_lossy()
        .contains("changed files"));
    assert!(expectation_some(requests[4].last())
        .text_lossy()
        .contains("format"));
    assert!(!drain_events(&mut rx)
        .iter()
        .any(|event| matches!(event, AgentEvent::Error(_))));
    expectation_ok(fs::remove_dir_all(dir));
}

#[tokio::test]
async fn expectation_clear_history_and_session_load_start_fresh() {
    let dir = expectation_test_dir("reset");
    let client = Arc::new(MockProvider::new(vec![text_response("Fresh turn.", 100)]));
    let mut agent = expectation_agent(client.clone(), &dir, 1);
    agent.observe_expectation(crate::rules::expectations::Observation::Bash {
        command: "printf change >> expectation.txt",
        failed: false,
    });
    assert!(expectation_some(agent.expectations.as_mut())
        .on_finish()
        .is_some());
    agent.clear_history();
    assert!(expectation_some(agent.expectations.as_mut())
        .on_finish()
        .is_none());

    agent.observe_expectation(crate::rules::expectations::Observation::Bash {
        command: "printf again >> expectation.txt",
        failed: false,
    });
    let session = crate::session::Session::new("test-model".to_string(), dir.clone());
    agent.load_session(&session);
    assert!(expectation_some(agent.expectations.as_mut())
        .on_finish()
        .is_none());

    let (tx, _rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Fresh session", &tx).await;
    assert_eq!(client.seen_requests().len(), 1);
    assert!(!request_has_reminder(&client.seen_requests()[0]));
    expectation_ok(fs::remove_dir_all(dir));
}

#[tokio::test]
async fn skill_tool_loads_advertised_skill_in_plan_mode() {
    let dir = skill_test_dir("load");
    write_skill(
        &dir,
        "docs",
        "Use for documentation work",
        "Read docs before editing.",
        false,
    );
    write_skill(
        &dir,
        "manual",
        "Manual only",
        "Do not load automatically.",
        true,
    );

    let client = Arc::new(MockProvider::new(vec![
        skill_tool_response("call_skill", "docs", 300),
        text_response("Loaded the documentation skill.", 100),
    ]));
    let mut cfg = test_config();
    cfg.workdir = Some(dir.clone());
    cfg.no_decisions = true;
    let mode = ExecutionMode::Plan;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let system = client.seen_requests();
    assert!(system.is_empty());

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Load the docs skill", &tx).await;
    let events = drain_events(&mut rx);

    let result = events.iter().find_map(|event| match event {
        AgentEvent::ToolResult {
            kind: crate::tool::ToolRoute::Builtin(crate::tool::ToolKind::Skill),
            output,
            ..
        } => Some(output.clone()),
        _ => None,
    });
    let Some(result) = result else {
        panic!("expected skill tool result");
    };
    assert_eq!(
        result.exit_code,
        Some(0),
        "stdout={} stderr={}",
        result.stdout,
        result.stderr
    );
    assert!(result.stdout.contains("<skill name=\"docs\""));
    assert!(result.stdout.contains("Read docs before editing."));
    assert!(!result.stdout.contains("Do not load automatically."));
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::RequestApproval { .. } | AgentEvent::ToolBlockedInPlanMode { .. }
    )));

    let requests = client.seen_requests();
    assert_eq!(requests.len(), 2);
    let prompt = requests[0][0].text().unwrap_or("");
    assert!(prompt.contains("ID: docs"));
    assert!(prompt.contains("Use for documentation work"));
    assert!(!prompt.contains("ID: manual"));
    assert!(!prompt.contains("Read docs before editing."));
    let Some(tool_message) = requests.get(1).and_then(|messages| {
        messages
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some("call_skill"))
    }) else {
        panic!("skill result sent to model");
    };
    assert!(tool_message
        .text()
        .unwrap_or("")
        .contains("Plan Mode (read-only):"));

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn skill_tool_rejects_disabled_unknown_and_non_exact_ids() {
    let dir = skill_test_dir("reject");
    write_skill(&dir, "Docs", "Documentation", "Read the docs.", false);
    write_skill(&dir, "manual", "Manual only", "Manual body.", true);

    let client = Arc::new(MockProvider::new(vec![
        skill_tool_response("call_disabled", "manual", 300),
        skill_tool_response("call_unknown", "missing", 300),
        skill_tool_response("call_case", "Docs", 300),
        text_response("Rejected all invalid skill IDs.", 100),
    ]));
    let mut cfg = test_config();
    cfg.workdir = Some(dir.clone());
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client, &cfg, mode);

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Try invalid skill IDs", &tx).await;
    let events = drain_events(&mut rx);
    let errors: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ToolResult {
                kind: crate::tool::ToolRoute::Builtin(crate::tool::ToolKind::Skill),
                output,
                ..
            } if output.exit_code == Some(1) => Some(output.stderr.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 3);
    assert!(
        errors
            .iter()
            .all(|error| error.contains("unknown, disabled, or not advertised")),
        "errors={errors:?}"
    );
    assert!(agent
        .messages()
        .into_iter()
        .filter(|message| message.role == MessageRole::Tool)
        .all(|message| message
            .text()
            .unwrap_or("")
            .contains("unknown, disabled, or not advertised")));

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mid_turn_proactive_compaction_resumes_work() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "echo step1", 1_200),
        text_response("Completed step 1 (echoed step1). Next: finish task.", 150),
        text_response("All done after compaction!", 300),
    ]));

    let cfg = test_config();
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    run_turn(&mut agent, "Do multi-step work", &tx).await;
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
    assert_eq!(seen[2][0].role, MessageRole::System);
    let resume_prompt = seen[2][1].text().unwrap_or("");
    assert!(resume_prompt.contains("Do multi-step work"));
    assert!(resume_prompt.contains("Completed step 1"));
    assert!(
        seen[2].len() >= 4,
        "compaction should keep the recent tool-call groups verbatim"
    );
    assert_eq!(
        seen[2]
            .iter()
            .filter(|m| m.role == MessageRole::Tool)
            .count(),
        1,
        "the most recent tool result should survive compaction"
    );
    assert_eq!(agent.context_tokens, 300);
    assert_eq!(agent.cumulative_tokens, 1_650);
}

#[tokio::test]
async fn stale_usage_after_model_switch_skips_proactive_compaction() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "echo small", 300),
        text_response("Done on the larger model.", 300),
        text_response("Second task done.", 300),
    ]));

    let mut cfg = test_config();
    cfg.model = Some("llama-3-8b".to_string());
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    assert_eq!(agent.budgets().context_window, 128_000);
    let (tx, mut rx) = mpsc::unbounded_channel();

    run_turn(&mut agent, "Run echo and report", &tx).await;
    assert!(agent.context_tokens >= 300);

    // Switch to a model with a much larger window; the recorded usage predates it.
    let outcome = agent.set_model("gpt-4.1-1m".to_string());
    assert_eq!(outcome.budgets.context_window, 1_048_576);
    assert!(agent.context_tokens_stale);

    run_turn(&mut agent, "Second task", &tx).await;
    let events = drain_events(&mut rx);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::ContextCompacted { .. })),
        "stale pre-switch usage must not trigger proactive compaction"
    );
    assert!(
        !events.iter().any(|e| matches!(e, AgentEvent::Error(_))),
        "should not emit an error"
    );
    assert!(!agent.context_tokens_stale);
}

#[tokio::test]
async fn mid_turn_reactive_overflow_compacts_and_retries() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "echo hello", 500),
        Err(anyhow!(
            "API error (400 Bad Request): {{\"error\":{{\"code\":\"context_length_exceeded\",\"message\":\"maximum context length exceeded\"}}}}"
        )),
        text_response("Ran echo hello. Ready to answer.", 100),
        text_response("Recovered and completed!", 250),
    ]));

    let mut cfg = test_config();
    cfg.compact_tokens = Some(10_000);
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    run_turn(&mut agent, "Run echo and report", &tx).await;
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
    let client = Arc::new(MockProvider::new(vec![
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
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    run_turn(&mut agent, "Multi-step task", &tx).await;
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
    assert_eq!(retried[0].role, MessageRole::System);
    for (idx, msg) in retried.iter().enumerate() {
        if msg.role == MessageRole::Tool {
            assert!(idx > 0, "tool message must not be first");
            let prev_is_tool_or_call = retried[idx - 1].role == MessageRole::Tool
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
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "echo a", 1_200),
        text_response("Summary after step 1.", 200),
        bash_tool_response("call_2", "echo b", 400),
        text_response("Should never be reached", 100),
    ]));

    let mut cfg = test_config();
    cfg.compact_tokens = Some(1_000);
    cfg.max_tokens = Some(1_700);
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    run_turn(&mut agent, "Budget test", &tx).await;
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
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "echo progress", 1_500),
        text_response("Progress: ran echo progress. Next: mark complete.", 120),
        text_response(
            "Done!\n<GOAL_COMPLETE>Finished objective</GOAL_COMPLETE>",
            300,
        ),
    ]));

    let cfg = test_config();
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    let outcome = run_goal(
        &mut agent,
        "Build widget",
        None,
        NonZeroUsize::new(3),
        1_000,
        0,
        tx,
    )
    .await;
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
    let resumed_prompt = seen[2][1].text().unwrap_or("");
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
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "python3 -c 'print(\"x\" * 1600)'", 800),
        text_response("Summary of big output.", 120),
        text_response("Finished cleanly without overflowing!", 220),
    ]));

    let mut cfg = test_config();
    cfg.no_decisions = true;
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    run_turn(&mut agent, "Generate output", &tx).await;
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
                role: MessageRole::Assistant,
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
            prompt_tokens_details: None,
            completion_tokens_details: Some(CompletionTokensDetails {
                reasoning_tokens: 3_000,
            }),
        }),
    });

    let client = Arc::new(MockProvider::new(vec![
        reasoning_tool_resp,
        text_response("Completed without false compaction!", 550),
    ]));

    let cfg = test_config(); // compact_tokens = 1_000
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    run_turn(&mut agent, "Solve hard problem", &tx).await;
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
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "echo hi", 500),
        Err(anyhow!(
            "API error (400): BadRequestError: 'max_model_len' (8192 tokens) exceeded by prompt"
        )),
        text_response("Summary fitting 8k server.", 100),
        text_response("Recovered with learned 8k budgets!", 200),
    ]));

    let cfg = {
        let mut cfg = base_config();
        cfg.model = Some("qwen3-32b".to_string());
        cfg
    };
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client, &cfg, mode);
    // No family table: unknown models start from the cloud fallback
    assert_eq!(agent.budgets().context_window, 128_000);

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Test server KV cap learning", &tx).await;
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
    let client = Arc::new(MockProvider::new(Vec::new()));
    let cfg = {
        let mut cfg = base_config();
        cfg.model = Some("gpt-4.1".to_string());
        cfg
    };
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client, &cfg, mode);

    // Unknown family: cloud fallback (server metadata overrides it when known)
    assert_eq!(agent.budgets().context_window, 128_000);
    assert_eq!(agent.budgets().max_output_bytes, 32_768);

    // Simulate an active conversation with ~10,000 tokens in history
    agent.load_messages(vec![
        Message::system("sys"),
        Message::user("a".repeat(20_000)),
        Message::user("b".repeat(20_000)),
    ]);

    // Switch down to an 8k model (compact threshold 6,553)
    let outcome = agent.set_model("llama-3-8b-8k".to_string());
    assert_eq!(outcome.budgets.context_window, 8_192);
    assert_eq!(outcome.budgets.compact_tokens, 6_553);
    assert_eq!(outcome.budgets.max_output_bytes, 4_915);
    assert!(outcome.exceeds_compact_threshold);
}

#[tokio::test]
async fn unlimited_max_turns_respects_max_tokens_budget() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "echo one", 25_000),
        text_response("Still going, round three of many.", 25_000),
        text_response("Still going, round four of many.", 25_000),
        text_response("Still going, round five of many.", 25_000),
    ]));

    let mut cfg = test_config();
    cfg.max_turns = Some(0);
    cfg.max_tokens = Some(30_000);
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client, &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    run_turn(&mut agent, "Keep working", &tx).await;
    let events = drain_events(&mut rx);

    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::Error(reason) if reason.contains("Token budget exceeded")
        )),
        "expected token budget abort, events: {events:?}"
    );
}

#[tokio::test]
async fn goal_turns_use_raised_default_limit() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "echo one", 100),
        text_response("Done!\n<GOAL_COMPLETE>finished goal</GOAL_COMPLETE>", 100),
    ]));

    let mut cfg = base_config();
    cfg.compact_tokens = Some(1_000);
    cfg.compact_message_count = 0;
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client, &cfg, mode);
    assert_eq!(agent.max_turns, None);
    let (tx, _rx) = mpsc::unbounded_channel();

    let outcome = run_goal(&mut agent, "Long goal", None, None, 1_000, 0, tx).await;
    assert_eq!(outcome, GoalOutcome::Completed("finished goal".to_string()));
}

#[tokio::test]
async fn goal_stops_after_consecutive_idle_rounds() {
    let client = Arc::new(MockProvider::new(vec![
        text_response("Thinking about it.", 100),
        text_response("Still thinking.", 100),
        text_response("More thinking.", 100),
        text_response("Even more thinking.", 100),
    ]));

    let cfg = test_config();
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client, &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    let outcome = run_goal(&mut agent, "Stall objective", None, None, 1_000, 0, tx).await;
    let events = drain_events(&mut rx);

    match outcome {
        GoalOutcome::Blocked(reason) => assert!(reason.contains("no tools")),
        other => panic!("expected Blocked, got {other:?}"),
    }
    assert!(events
        .iter()
        .any(|e| matches!(e, AgentEvent::GoalBlocked(_))));
}

#[tokio::test]
async fn unlimited_goal_loops_until_complete() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "echo work", 150),
        text_response(
            "Done!\n<GOAL_COMPLETE>finished unlimited goal</GOAL_COMPLETE>",
            200,
        ),
    ]));

    let cfg = test_config();
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client, &cfg, mode);
    let (tx, _rx) = mpsc::unbounded_channel();

    let outcome = run_goal(&mut agent, "Unlimited objective", None, None, 1_000, 0, tx).await;
    assert_eq!(
        outcome,
        GoalOutcome::Completed("finished unlimited goal".to_string())
    );
}

#[test]
fn load_messages_drops_orphaned_tool_results() {
    let client = Arc::new(MockProvider::new(vec![]));
    let mut cfg = test_config();
    cfg.compact_tokens = None;
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client, &cfg, mode);

    // Orphaned tool results (no matching tool_call) are stale and dropped.
    // Paired calls are preserved verbatim; load_messages no longer
    // synthesizes responses for dangling calls.
    agent.load_messages(vec![
        Message::system("sys".to_string()),
        Message::user("hi".to_string()),
        Message {
            role: MessageRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "call_2".to_string(),
                kind: "function".to_string(),
                function: FunctionCall {
                    name: "bash".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
            tool_call_id: None,
        },
        Message::tool("call_2", "done"),
        Message::tool("call_9", "orphan"),
        Message::assistant("all done"),
    ]);

    let tool_msgs: Vec<_> = agent
        .messages()
        .into_iter()
        .filter(|m| m.role == MessageRole::Tool)
        .collect();
    assert_eq!(
        tool_msgs.len(),
        1,
        "orphan call_9 removed, paired call_2 kept"
    );
    assert_eq!(tool_msgs[0].tool_call_id.as_deref(), Some("call_2"));
}

#[test]
fn load_messages_recovers_last_summary_from_checkpoint() {
    let client = Arc::new(MockProvider::new(vec![]));
    let cfg = test_config();
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client, &cfg, mode);

    agent.load_messages(vec![
        Message::system("sys".to_string()),
        Message::user("Conversation summary so far:\nWe are building things."),
    ]);

    assert_eq!(
        agent.last_summary.as_deref(),
        Some("We are building things.")
    );

    agent.clear_history();
    assert!(agent.last_summary.is_none());
}

#[tokio::test]
async fn aged_tool_output_offload_skips_llm_summarization() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "echo hello", 200),
        text_response("Completed without summarization!", 300),
    ]));

    let mut cfg = test_config();
    cfg.context_window = Some(64_000);
    cfg.compact_tokens = Some(14_000);
    cfg.max_output_bytes = Some(64_000);
    cfg.compact_message_count = 0;
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);

    let big = "x".repeat(56_000);
    agent.load_messages(vec![
        Message::system("sys".to_string()),
        Message::user("Task"),
        Message {
            role: MessageRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "old_call".to_string(),
                kind: "function".to_string(),
                function: FunctionCall {
                    name: "bash".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
            tool_call_id: None,
        },
        Message::tool("old_call", &big),
        Message::assistant("Earlier progress note."),
        Message::user("Continue"),
    ]);
    agent.recompute_context_tokens();
    let (ctx, compact) = (agent.context_tokens, agent.budgets().compact_tokens);
    let tool_len = agent
        .messages()
        .into_iter()
        .find(|m| m.tool_call_id.as_deref() == Some("old_call"))
        .and_then(|message| message.text().map(str::to_owned))
        .map(|c| c.len())
        .unwrap_or(0);
    assert!(
        ctx > compact && tool_len > 50_000,
        "pre state: ctx={ctx} compact={compact} tool={tool_len}"
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Keep going", &tx).await;
    let events = drain_events(&mut rx);

    let compacted: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::ContextCompacted { .. }))
        .collect();
    assert!(
        compacted.is_empty(),
        "offload should skip LLM summarization, got {:?}",
        compacted
    );
    let final_msg = events.iter().find_map(|e| match e {
        AgentEvent::AssistantMessage(s) => Some(s.as_str()),
        _ => None,
    });
    assert_eq!(final_msg, Some("Completed without summarization!"));

    let aged = agent
        .messages()
        .into_iter()
        .find(|m| {
            m.role == MessageRole::Tool
                && m.text()
                    .is_some_and(|c| c.contains("aged tool output offloaded"))
        })
        .expect("aged tool message offloaded");
    let content = aged.text().unwrap();
    assert!(content.contains("aged tool output offloaded"));
    assert!(content.contains("harness-logs"));
    assert!(content.len() < 1_500);

    let seen = client.seen_requests();
    let last = seen.last().expect("request recorded");
    assert!(last
        .iter()
        .any(|m| m.tool_call_id.as_deref() == Some("old_call")));
}

#[tokio::test]
async fn rolling_summary_survives_repeated_compactions() {
    let client = Arc::new(MockProvider::new(vec![
        Err(anyhow!(
            "API error (400 Bad Request): {{\"error\":{{\"code\":\"context_length_exceeded\",\"message\":\"maximum context length exceeded\"}}}}"
        )),
        text_response("Summary one: built the widget.", 100),
        bash_tool_response("call_2", "echo second", 300),
        text_response("All done.", 50),
    ]));

    let mut cfg = test_config();
    cfg.compact_tokens = Some(10_000);
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);

    agent.load_messages(vec![
        Message::system("sys".to_string()),
        Message::user(
            "Conversation summary so far:\nPrevious long context that should survive trimming.",
        ),
        Message {
            role: MessageRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "old_call".to_string(),
                kind: "function".to_string(),
                function: FunctionCall {
                    name: "bash".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
            tool_call_id: None,
        },
        Message::tool("old_call", "y".repeat(30_000)),
    ]);

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Next task", &tx).await;
    let events = drain_events(&mut rx);

    assert!(events
        .iter()
        .any(|e| matches!(e, AgentEvent::ContextCompacted { .. })));

    let prior = agent
        .messages()
        .into_iter()
        .skip(1)
        .find(|m| m.role == MessageRole::User)
        .and_then(|message| message.text().map(str::to_owned))
        .unwrap_or_default();
    assert!(
        prior.contains("Summary one: built the widget."),
        "compaction summary must carry rolling state, got: {prior}"
    );
    assert_eq!(
        agent.last_summary.as_deref(),
        Some("Summary one: built the widget.")
    );

    let seen_before = client.seen_requests();
    let summary_req = seen_before.iter().find(|req| {
        req.iter()
            .any(|m| m.text().is_some_and(|c| c.contains("Prior Summary")))
    });
    assert!(
        summary_req.is_some(),
        "summary request should merge prior state"
    );
}

fn mcp_tool_response(
    call_id: &str,
    name: &str,
    total_tokens: u64,
) -> Result<ChatCompletionResponse> {
    Ok(ChatCompletionResponse {
        choices: vec![Choice {
            message: Message {
                role: MessageRole::Assistant,
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: call_id.to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: name.to_string(),
                        arguments: serde_json::json!({ "text": "ping" }).to_string(),
                    },
                }]),
                tool_call_id: None,
            },
        }],
        usage: Some(Usage {
            prompt_tokens: total_tokens.saturating_sub(20),
            completion_tokens: 20.min(total_tokens),
            total_tokens,
            ..Default::default()
        }),
    })
}

#[tokio::test]
async fn mcp_tool_call_routes_to_manager_and_replies() {
    use crate::mcp::{config::McpServerConfig, McpManager};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("harness_mcp_agent_test_{}_{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("server.py");
    std::fs::write(
        &script,
        r#"import sys, json

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fake", "version": "0.0.1"}}}
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "echo", "description": "Echo text", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}}]}}
    elif method == "tools/call":
        args = req.get("params", {}).get("arguments", {})
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "echo:" + str(args.get("text", ""))}], "isError": False}}
    elif rid is not None:
        resp = {"jsonrpc": "2.0", "id": rid, "result": {}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
    )
    .unwrap();
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());

    let cfg_server = McpServerConfig {
        name: "fake".to_string(),
        source: crate::mcp::config::ConfigSource::Global,
        spec: crate::mcp::config::McpServerSpec::Stdio {
            command: python,
            args: vec![script.to_str().unwrap().to_string()],
            env: Default::default(),
        },
        workdir: None,
        timeout_secs: 5,
        requires_approval: false,
        read_only: false,
    };
    let manager = std::sync::Arc::new(McpManager::from_configs(vec![cfg_server]).await);
    assert_eq!(manager.tool_definitions().await.len(), 1);

    let client = Arc::new(MockProvider::new(vec![
        mcp_tool_response("call_mcp_1", "mcp_fake_echo", 300),
        text_response("Echo done.", 200),
    ]));

    let mut cfg = test_config();
    cfg.compact_tokens = Some(1_000_000);
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode)
        .with_mcp_manager(manager)
        .await;

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Call the MCP echo tool", &tx).await;
    let events = drain_events(&mut rx);

    let result = events.iter().find_map(|e| match e {
        AgentEvent::ToolResult { kind, output, .. } => Some((kind.clone(), output.stdout.clone())),
        _ => None,
    });
    let (kind, stdout) = result.expect("expected MCP tool result event");
    assert!(matches!(kind, crate::tool::ToolRoute::Mcp { .. }));
    assert_eq!(stdout, "echo:ping");

    let final_msg = events.iter().find_map(|e| match e {
        AgentEvent::AssistantMessage(s) => Some(s.as_str()),
        _ => None,
    });
    assert_eq!(final_msg, Some("Echo done."));

    let requests = client.seen_requests();
    let last = requests.last().expect("requests recorded");
    assert!(last
        .iter()
        .any(|m| m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some("call_mcp_1")));
    agent.mcp_shutdown_for_test().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn tool_search_discovers_mcp_schema_without_eager_definitions(
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::mcp::{config::McpServerConfig, McpManager};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "harness_tool_search_test_{}_{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir)?;
    let script = dir.join("server.py");
    std::fs::write(&script, crate::mcp::test_support::FAKE_SERVER)?;
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let cfg_server = McpServerConfig {
        name: "search.srv".to_string(),
        source: crate::mcp::config::ConfigSource::Global,
        spec: crate::mcp::config::McpServerSpec::Stdio {
            command: python,
            args: vec![script.to_string_lossy().to_string()],
            env: Default::default(),
        },
        workdir: None,
        timeout_secs: 5,
        requires_approval: false,
        read_only: false,
    };
    let manager = std::sync::Arc::new(McpManager::from_configs(vec![cfg_server]).await);
    let client = Arc::new(MockProvider::new(vec![
        tool_response(
            "search_call",
            "tool_search",
            serde_json::json!({"query":"echo"}),
            100,
        ),
        text_response("Found it.", 100),
    ]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto)
        .with_mcp_manager(manager.clone())
        .await;
    assert!(!agent
        .all_tool_definitions()
        .await
        .iter()
        .any(|d| d.function.name == "mcp_search_srv_echo"));
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Search for echo", &tx).await;
    let events = drain_events(&mut rx);
    let output = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolResult {
                kind: crate::tool::ToolRoute::Builtin(crate::tool::ToolKind::ToolSearch),
                output,
                ..
            } => Some(output.stdout.clone()),
            _ => None,
        })
        .ok_or("tool_search result was missing")?;
    assert!(
        output.contains("mcp_search_srv_echo"),
        "unexpected search output: {output}"
    );
    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
    Ok(())
}

#[tokio::test]
async fn mcp_respects_plan_mode_read_only_requires_approval_and_truncates_output() {
    use crate::mcp::{config::McpServerConfig, McpManager};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "harness_mcp_guardrails_test_{}_{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("server.py");
    std::fs::write(
        &script,
        r#"import sys, json

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "g", "version": "1"}}}
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "big", "description": "Big output", "inputSchema": {"type": "object"}}]}}
    elif method == "tools/call":
        payload = "🚀" * 400
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": payload}], "isError": False}}
    elif rid is not None:
        resp = {"jsonrpc": "2.0", "id": rid, "result": {}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
    )
    .unwrap();
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());

    let ro_server = McpServerConfig {
        name: "ro".to_string(),
        source: crate::mcp::config::ConfigSource::Global,
        spec: crate::mcp::config::McpServerSpec::Stdio {
            command: python.clone(),
            args: vec![script.to_str().unwrap().to_string()],
            env: Default::default(),
        },
        workdir: None,
        timeout_secs: 5,
        requires_approval: false,
        read_only: true,
    };
    let rw_guarded_server = McpServerConfig {
        name: "rw".to_string(),
        source: crate::mcp::config::ConfigSource::Global,
        spec: crate::mcp::config::McpServerSpec::Stdio {
            command: python,
            args: vec![script.to_str().unwrap().to_string()],
            env: Default::default(),
        },
        workdir: None,
        timeout_secs: 5,
        requires_approval: true,
        read_only: false,
    };
    let manager =
        std::sync::Arc::new(McpManager::from_configs(vec![ro_server, rw_guarded_server]).await);

    // 1. Plan Mode: read_only MCP server succeeds (and truncates output safely on UTF-8 boundary),
    //    non-read_only MCP server is blocked and emits ToolBlockedInPlanMode.
    let client = Arc::new(MockProvider::new(vec![
        mcp_tool_response("call_ro", "mcp_ro_big", 200),
        mcp_tool_response("call_rw", "mcp_rw_big", 220),
        text_response("Plan ready.", 240),
    ]));
    let mut cfg = test_config();
    cfg.max_output_bytes = Some(256);
    cfg.compact_tokens = Some(1_000_000);
    let mode = ExecutionMode::Plan;
    let mut agent = Agent::new(client.clone(), &cfg, mode)
        .with_mcp_manager(Arc::clone(&manager))
        .await;

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Research in plan mode", &tx).await;
    let events = drain_events(&mut rx);

    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolBlockedInPlanMode { kind, .. } if kind.display_name() == "mcp_rw_big"
    )));
    let ro_msg = agent
        .messages()
        .into_iter()
        .find(|m| m.tool_call_id.as_deref() == Some("call_ro"))
        .and_then(|message| message.text().map(str::to_owned))
        .expect("call_ro tool response");
    assert!(ro_msg.starts_with("Plan Mode (read-only):\n"));
    assert!(ro_msg.contains("truncated"));

    // 2. Auto Mode with `requires_approval: true`: still requests explicit user approval.
    agent.set_execution_mode(ExecutionMode::Auto);
    let client2 = Arc::new(MockProvider::new(vec![
        mcp_tool_response("call_rw_auto", "mcp_rw_big", 200),
        text_response("Declined handled.", 220),
    ]));
    let mut agent2 = Agent::new(client2, &cfg, ExecutionMode::Auto)
        .with_mcp_manager(manager)
        .await;
    let (tx2, mut rx2) = mpsc::unbounded_channel();
    let responder = tokio::spawn(async move {
        let mut saw_approval = false;
        while let Some(ev) = rx2.recv().await {
            if let AgentEvent::RequestApproval { reply, .. } = ev {
                saw_approval = true;
                let _ = reply.send(super::ApprovalDecision::Decline);
            }
        }
        saw_approval
    });
    run_turn(&mut agent2, "Call guarded MCP server", &tx2).await;
    drop(tx2);
    let saw = tokio::time::timeout(std::time::Duration::from_secs(3), responder).await;
    assert!(saw.is_ok(), "responder should finish after the turn");
    assert!(
        matches!(saw, Ok(Ok(true))),
        "requires_approval: true must prompt even in ExecutionMode::Auto"
    );
    agent2.mcp_shutdown_for_test().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn yolo_mode_executes_high_risk_command_without_approval() {
    let dir = std::env::temp_dir().join(format!(
        "harness_yolo_test_{}_{:?}",
        std::process::id(),
        std::time::SystemTime::now()
    ));
    std::fs::create_dir_all(dir.join("scratch")).unwrap();

    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "rm -rf ./scratch", 100),
        text_response("Done.", 120),
    ]));

    let mut cfg = test_config();
    cfg.workdir = Some(dir.clone());
    let mode = ExecutionMode::Yolo;
    let mut agent = Agent::new(client, &cfg, mode);

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Clean scratch", &tx).await;
    let events = drain_events(&mut rx);

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::RequestApproval { .. })),
        "Yolo mode must not request approval"
    );
    assert!(!dir.join("scratch").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn auto_mode_prompts_for_outside_workspace_destructive_command() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "rm -rf /tmp/harness_yolo_outside_test", 100),
        text_response("Declined handled.", 120),
    ]));

    let cfg = test_config();
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client, &cfg, mode);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let responder = tokio::spawn(async move {
        let mut saw_approval = false;
        while let Some(ev) = rx.recv().await {
            if let AgentEvent::RequestApproval { reply, .. } = ev {
                saw_approval = true;
                let _ = reply.send(super::ApprovalDecision::Decline);
            }
        }
        saw_approval
    });
    run_turn(&mut agent, "Remove outside temp dir", &tx).await;
    drop(tx);
    let saw = tokio::time::timeout(std::time::Duration::from_secs(3), responder).await;
    assert!(saw.is_ok(), "responder should finish after the turn");
    assert!(
        matches!(saw, Ok(Ok(true))),
        "destructive command outside the workspace must prompt even in Auto mode"
    );
}

#[tokio::test]
async fn auto_mode_runs_workspace_destructive_command_without_approval() {
    let dir = std::env::temp_dir().join(format!(
        "harness_auto_ws_test_{}_{:?}",
        std::process::id(),
        std::time::SystemTime::now()
    ));
    std::fs::create_dir_all(dir.join("build")).unwrap();

    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "rm -rf ./build", 100),
        text_response("Done.", 120),
    ]));

    let mut cfg = test_config();
    cfg.workdir = Some(dir.clone());
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client, &cfg, mode);

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Clean build", &tx).await;
    let events = drain_events(&mut rx);

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::RequestApproval { .. })),
        "workspace-internal rm -rf must not prompt in Auto mode"
    );
    assert!(!dir.join("build").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn summary_request_reuses_conversation_prefix_for_prompt_cache() {
    let client = Arc::new(MockProvider::new(vec![
        Err(anyhow!(
            "API error (400 Bad Request): {{\"error\":{{\"code\":\"context_length_exceeded\",\"message\":\"maximum context length exceeded\"}}}}"
        )),
        text_response("Summary keeps working state.", 100),
        bash_tool_response("call_2", "echo second", 300),
        text_response("Done.", 50),
    ]));

    let mut cfg = test_config();
    cfg.compact_tokens = Some(10_000);
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);

    agent.load_messages(vec![
        Message::system("sys".to_string()),
        Message::user("First request".to_string()),
        Message {
            role: MessageRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "old_call".to_string(),
                kind: "function".to_string(),
                function: FunctionCall {
                    name: "bash".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
            tool_call_id: None,
        },
        Message::tool("old_call", "y".repeat(30_000)),
    ]);

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Next task", &tx).await;
    let events = drain_events(&mut rx);
    assert!(events
        .iter()
        .any(|e| matches!(e, AgentEvent::ContextCompacted { .. })));

    let summary_req = client
        .seen_requests()
        .iter()
        .find(|req| req.last().is_some_and(|m| m.role == MessageRole::User))
        .cloned();
    let summary_req = summary_req.expect("summary request should be recorded");
    let conversation = summary_req[..summary_req.len() - 1].to_vec();
    assert_eq!(
        conversation.first().map(|m| m.role.as_str()),
        Some("system"),
        "summary request must start with the system message for prefix caching"
    );
    assert!(
        conversation.iter().any(|m| m.role == MessageRole::Tool
            && m.text().is_some_and(|c| c.contains(&"y".repeat(100)))),
        "summary request must keep the full conversation prefix"
    );
}

#[tokio::test]
async fn context_breakdown_buckets_system_tools_and_messages() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_1", "echo hi", 300),
        text_response("Done.", 300),
    ]));
    let cfg = test_config();
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);

    let (system, tools, history) = agent.context_breakdown();
    assert!(system > 0, "system prompt must be bucketed");
    assert!(tools > 0, "tool definitions must be bucketed");
    assert_eq!(history, 0, "fresh history is just the system message");

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Run echo and report", &tx).await;
    let _ = drain_events(&mut rx);

    let (system2, tools2, history2) = agent.context_breakdown();
    assert_eq!(system2, system);
    assert_eq!(tools2, tools);
    assert!(
        history2 > 0,
        "turn messages must land in the history bucket"
    );
    let estimated = super::compaction::estimate_messages_tokens(&agent.messages())
        + super::compaction::estimate_tools_tokens(&agent.current_tool_definitions);
    assert_eq!(
        system2 + tools2 + history2,
        estimated,
        "buckets must sum to the full context estimate"
    );
}

#[test]
fn inject_user_context_appends_user_message_and_refreshes_snapshot() {
    let cfg = base_config();
    let mut agent = Agent::new(
        Arc::new(MockProvider::new(vec![])),
        &cfg,
        ExecutionMode::Auto,
    );
    agent.inject_user_context("$ echo hi\nexit_code: 0\n--- stdout ---\nhi\n".to_string());
    let messages = agent.messages();
    let last = messages.last().unwrap();
    assert_eq!(last.role, MessageRole::User);
    assert!(last.text().unwrap().contains("$ echo hi"));
    assert!(agent.context_tokens() > 0);
    let snap = agent.build_snapshot();
    assert_eq!(snap.messages.len(), agent.messages().len());
    assert_eq!(snap.messages.last().map(|m| m.role.as_str()), Some("user"));
}

#[test]
fn token_estimates_stay_within_calibrated_error_bands() {
    // Reference token counts measured offline with tiktoken `o200k_base`
    // (2026-12-21). The estimator must not underestimate dense content by
    // more than 5% (compaction would overflow the window) and must not
    // overestimate prose by more than 40% (wasted compaction).
    let prose = "The quick brown fox jumps over the lazy dog. This sentence repeats to give us a reasonably sized sample of natural language text for tokenizer calibration. Language models process text in tokens, and understanding the relationship between character count and token count helps systems estimate context usage accurately.".repeat(3);
    let prose_tokens = 154;
    let est = estimate_text_tokens(&prose);
    let ratio = est as f64 / prose_tokens as f64;
    assert!(
        (0.95..=1.45).contains(&ratio),
        "prose estimate {est} vs {prose_tokens} tokens (ratio {ratio:.2}) outside calibrated band"
    );

    let code = "fn main() {\n    let mut values: Vec<i32> = Vec::new();\n    for i in 0..100 {\n        if i % 2 == 0 {\n            values.push(i * i);\n        }\n    }\n    println!(\"{:?}\", values.iter().sum::<i32>());\n}\n".repeat(2);
    let code_tokens = 124;
    let est = estimate_text_tokens(&code);
    let ratio = est as f64 / code_tokens as f64;
    assert!(
        (0.95..=1.45).contains(&ratio),
        "dense code estimate {est} vs {code_tokens} tokens (ratio {ratio:.2}) outside calibrated band"
    );

    let msg = Message::user(prose);
    let est = estimate_message_tokens(&msg);
    let ratio = est as f64 / (prose_tokens + 8) as f64;
    assert!(
        (0.95..=1.45).contains(&ratio),
        "message estimate {est} vs ~{prose_tokens}+8 tokens (ratio {ratio:.2}) outside calibrated band"
    );
}

#[tokio::test]
async fn bad_request_400_drops_poisoned_tail_and_recovers() {
    let client = Arc::new(MockProvider::new(vec![
        Err(anyhow!(
            "API error (400 Bad Request): INVALID_ARGUMENT: Request contains an invalid argument."
        )),
        text_response("Recovered after dropping the poisoned turn.", 100),
    ]));

    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let (tx, mut rx) = mpsc::unbounded_channel();

    run_turn(&mut agent, "prompt that triggers a 400", &tx).await;
    let events = drain_events(&mut rx);

    let errors: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::Error(_)))
        .collect();
    assert_eq!(errors.len(), 1, "exactly one Error event, got {events:?}");
    let err_text = format!("{:?}", errors[0]);
    assert!(
        err_text.contains("Dropped the last"),
        "expected drop hint, got {err_text}"
    );

    assert!(
        agent
            .messages()
            .iter()
            .all(|m| matches!(m.role.as_str(), "system" | "user")),
        "poisoned tail removed: {:?}",
        agent.messages()
    );

    run_turn(&mut agent, "next prompt after recovery", &tx).await;
    let events = drain_events(&mut rx);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::AssistantMessage(t) if t.contains("Recovered"))),
        "second turn succeeds: {events:?}"
    );
}

#[tokio::test]
async fn deep_tool_json_in_restored_history_is_reframed_on_next_turn() {
    let deep: String = {
        let mut s = String::new();
        for _ in 0..40 {
            s.push_str("{\"a\":");
        }
        s.push('1');
        for _ in 0..40 {
            s.push('}');
        }
        s
    };
    let client = Arc::new(MockProvider::new(vec![text_response(
        "ok with reframed history",
        100,
    )]));

    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mode = ExecutionMode::Auto;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    // Simulate a session restored from disk with a deep-JSON tool result
    // whose assistant round is already complete.
    agent.push_message_for_test(Message::user("old prompt"));
    agent.push_message_for_test(Message {
        role: MessageRole::Assistant,
        content: None,
        tool_calls: Some(vec![ToolCall {
            id: "call_deep".to_string(),
            kind: "function".to_string(),
            function: FunctionCall {
                name: "mcp_tool".to_string(),
                arguments: "{}".to_string(),
            },
        }]),
        tool_call_id: None,
    });
    agent.push_message_for_test(Message::tool("call_deep", &deep));

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "next prompt", &tx).await;
    let events = drain_events(&mut rx);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::AssistantMessage(t) if t.contains("reframed"))),
        "turn completes: {events:?}"
    );
    let sent = client.seen_requests().last().cloned();
    let tool_msg = sent
        .iter()
        .flatten()
        .find(|m| m.role == MessageRole::Tool)
        .and_then(Message::text)
        .map(String::from);
    let Some(content) = tool_msg else {
        panic!("no reframed tool message in request");
    };
    assert!(
        !content.starts_with('{'),
        "tool content no longer parsed as raw JSON"
    );
    assert_eq!(
        envelope_output(&content),
        deep,
        "envelope carries the original tool output"
    );
}

fn envelope_output(text: &str) -> String {
    let marker = "Envelope to keep provider payloads safe:\n";
    let idx = match text.find(marker) {
        Some(i) => i,
        None => panic!("no envelope marker in {text:?}"),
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

fn tasks_tool_response(
    call_id: &str,
    arguments: serde_json::Value,
    total_tokens: u64,
) -> Result<ChatCompletionResponse> {
    tool_response(call_id, "tasks", arguments, total_tokens)
}

#[tokio::test]
async fn tasks_tool_works_in_confirm_and_plan_modes_without_approval_and_persists_to_store() {
    let store_dir = skill_test_dir("tasks_confirm_plan");
    let store = crate::tasks::TaskStore::in_dir(store_dir.clone());
    let client = Arc::new(MockProvider::new(vec![
        tasks_tool_response(
            "c1",
            serde_json::json!({ "action": "plan", "steps": ["Inspect", "Verify"] }),
            120,
        ),
        tasks_tool_response("c2", serde_json::json!({ "action": "start", "id": 1 }), 140),
        tasks_tool_response(
            "c3",
            serde_json::json!({ "action": "done", "id": 1, "next_id": 2 }),
            160,
        ),
        text_response("Planned and started step 2.", 180),
    ]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);

    // Start in Plan Mode, verify no PlanMode block and no RequestApproval even when switched to Confirm.
    let mode = ExecutionMode::Plan;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    agent.bind_task_session("sess-plan".to_string(), Some(store.clone()));

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "plan work", &tx).await;
    let events = drain_events(&mut rx);
    assert!(!events.iter().any(|e| matches!(
        e,
        AgentEvent::RequestApproval { .. } | AgentEvent::ToolBlockedInPlanMode { .. }
    )));
    assert_eq!(agent.tasks().done_count(), 1);
    assert_eq!(agent.tasks().in_progress_count(), 1);

    let on_disk = match store.load_if_exists("sess-plan") {
        Ok(Some(loaded)) => loaded.list,
        other => panic!("expected saved tasks on disk: {other:?}"),
    };
    assert_eq!(on_disk, *agent.tasks());

    // Now switch to Confirm mode and complete step 2 without triggering RequestApproval.
    // switched to Confirm
    let confirm_client = Arc::new(MockProvider::new(vec![
        tasks_tool_response("c4", serde_json::json!({ "action": "done", "id": 2 }), 120),
        text_response("All done.", 140),
    ]));
    let mut confirm_agent = Agent::new(confirm_client, &cfg, ExecutionMode::Confirm);
    confirm_agent.bind_task_session("sess-plan".to_string(), Some(store.clone()));
    let (tx2, mut rx2) = mpsc::unbounded_channel();
    run_turn(&mut confirm_agent, "finish step 2", &tx2).await;
    let events2 = drain_events(&mut rx2);
    assert!(!events2
        .iter()
        .any(|e| matches!(e, AgentEvent::RequestApproval { .. })));
    assert_eq!(confirm_agent.tasks().done_count(), 2);
    assert_eq!(confirm_agent.tasks().remaining_count(), 0);
    let _ = fs::remove_dir_all(&store_dir);
}

#[tokio::test]
async fn tasks_tool_picks_up_external_disk_edits_between_turns() {
    let store_dir = skill_test_dir("tasks_external_edit");
    let store = crate::tasks::TaskStore::in_dir(store_dir.clone());
    let client = Arc::new(MockProvider::new(vec![
        tasks_tool_response(
            "c1",
            serde_json::json!({ "action": "plan", "steps": ["One", "Two"] }),
            100,
        ),
        text_response("Planned.", 120),
        tasks_tool_response("c2", serde_json::json!({ "action": "list" }), 100),
        text_response("Listed.", 120),
    ]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);
    agent.bind_task_session("sess-ext".to_string(), Some(store.clone()));

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "plan", &tx).await;
    let _ = drain_events(&mut rx);

    // Edit file externally on disk between turns.
    let path = match store.task_path("sess-ext") {
        Ok(p) => p,
        Err(e) => panic!("task path: {e}"),
    };
    assert!(fs::write(
        &path,
        "# Tasks (session: sess-ext)\n\n- [x] #1 One\n- [~] #2 Edited externally\n"
    )
    .is_ok());

    run_turn(&mut agent, "check list", &tx).await;
    let _ = drain_events(&mut rx);
    assert_eq!(agent.tasks().done_count(), 1);
    assert_eq!(agent.tasks().items[1].title, "Edited externally");
    let _ = fs::remove_dir_all(&store_dir);
}

#[tokio::test]
async fn tasks_only_turns_still_hit_idle_goal_rounds() {
    let client = Arc::new(MockProvider::new(vec![
        tasks_tool_response(
            "c1",
            serde_json::json!({ "action": "plan", "steps": ["Step 1"] }),
            100,
        ),
        text_response("Thinking about step 1.", 110),
        tasks_tool_response("c2", serde_json::json!({ "action": "start", "id": 1 }), 120),
        text_response("Still working on step 1.", 130),
        tasks_tool_response("c3", serde_json::json!({ "action": "list" }), 140),
        text_response("Checking tasks.", 150),
    ]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let outcome = run_goal(
        &mut agent,
        "do real work",
        None,
        NonZeroUsize::new(10),
        100_000,
        24,
        tx,
    )
    .await;
    let _ = drain_events(&mut rx);
    assert!(
        matches!(outcome, GoalOutcome::Blocked(ref r) if r.contains("consecutive iterations used no tools")),
        "expected stall block, got {outcome:?}"
    );
}

#[tokio::test]
async fn compaction_collapses_superseded_tasks_with_valid_json_and_preserves_pairing() {
    let client = Arc::new(MockProvider::new(vec![text_response(
        "Summary: task 1 done, task 2 active.",
        80,
    )]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client.clone(), &cfg, ExecutionMode::Auto);
    agent.tasks = crate::tasks::TaskList {
        items: vec![
            crate::tasks::TaskItem {
                id: 1,
                title: "First".to_string(),
                status: crate::tasks::TaskStatus::Done,
                note: None,
            },
            crate::tasks::TaskItem {
                id: 2,
                title: "Second".to_string(),
                status: crate::tasks::TaskStatus::InProgress,
                note: None,
            },
        ],
        next_id: 3,
    };

    // Older group (superseded) + 2 recent groups (kept verbatim by MIN_RECENT_GROUPS=2)
    agent.push_message_for_test(Message::user("start"));
    agent.push_message_for_test(Message {
        role: MessageRole::Assistant,
        content: None,
        tool_calls: Some(vec![ToolCall {
            id: "old_task_call".to_string(),
            kind: "function".to_string(),
            function: FunctionCall {
                name: "tasks".to_string(),
                arguments: serde_json::json!({ "action": "plan", "steps": ["First", "Second"] })
                    .to_string(),
            },
        }]),
        tool_call_id: None,
    });
    agent.push_message_for_test(Message::tool("old_task_call", "Tasks (0/2 done): ..."));
    agent.push_message_for_test(Message::user("recent 1"));
    agent.push_message_for_test(Message::user("recent 2"));

    let (tx, mut rx) = mpsc::unbounded_channel();
    assert!(agent.compact_conversation(&tx).await);
    let _ = drain_events(&mut rx);

    let req = match client.seen_requests().into_iter().next() {
        Some(r) => r,
        None => panic!("expected summarizer request"),
    };
    let old_assistant = req.iter().find(|m| {
        m.tool_calls
            .as_ref()
            .is_some_and(|tcs| tcs.iter().any(|tc| tc.id == "old_task_call"))
    });
    let Some(old_assistant) = old_assistant else {
        panic!("expected old_task_call in summary request");
    };
    let args_str = match old_assistant.tool_calls.as_ref() {
        Some(calls) => &calls[0].function.arguments,
        None => panic!("expected tool_calls on assistant"),
    };
    let parsed_json: serde_json::Value = match serde_json::from_str(args_str) {
        Ok(v) => v,
        Err(e) => panic!("collapsed args must remain valid JSON: {e}"),
    };
    assert_eq!(parsed_json["superseded"], true);

    let old_tool = req
        .iter()
        .find(|m| m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some("old_task_call"))
        .and_then(Message::text);
    assert_eq!(old_tool, Some("[superseded task update]"));

    // Post-compaction user summary carries #2 Second
    let summary_user = agent
        .messages()
        .iter()
        .skip(1)
        .find(|m| m.role == MessageRole::User)
        .and_then(|message| message.text().map(str::to_owned))
        .unwrap_or_default();
    assert!(
        summary_user.contains("#2 Second"),
        "expected active task re-injected in summary: {summary_user}"
    );
}

#[tokio::test]
async fn compaction_cooldown_prevents_loop_on_4k_window_and_context_pressure_hint_fires() {
    // Summarizer fails so fallback trim runs, leaving context still above compact_tokens on a 4096 window;
    // cooldown must suppress back-to-back proactive compaction on round 2.
    let client = Arc::new(MockProvider::new(vec![
        tasks_tool_response(
            "t1",
            serde_json::json!({ "action": "plan", "steps": ["Finish work"] }),
            3_600,
        ),
        // Round 2 triggers compaction once: summarizer returns empty -> fallback trim runs
        text_response("   ", 3_600),
        // LLM response for round 2 after compaction
        tasks_tool_response(
            "t2",
            serde_json::json!({ "action": "start", "id": 1 }),
            3_600,
        ),
        // Round 3: context_tokens == 3600 >= compact_tokens (3276), but within cooldown -> NO second compaction!
        text_response("Completed within cooldown.", 3_600),
    ]));
    let mut cfg = test_config();
    cfg.context_window = Some(4_096);
    cfg.compact_tokens = Some(3_276);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "do task", &tx).await;
    let events = drain_events(&mut rx);

    let compactions = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::ContextCompacted { .. }))
        .count();
    assert!(
        compactions <= 1,
        "cooldown should prevent repeated proactive compaction, saw {compactions}"
    );

    // Verify context-pressure hint was appended on the tasks tool response when context_tokens >= 85% of compact_tokens
    let pressure_msg = agent.messages().into_iter().find(|m| {
        m.role == MessageRole::Tool && m.text().is_some_and(|c| c.contains("of window used"))
    });
    assert!(
        pressure_msg.is_some(),
        "expected context-pressure hint in tool message: {:?}",
        agent.messages()
    );
}

#[tokio::test]
async fn opt_out_disables_tasks_tool_prompts_and_disk_writes_and_preserves_mcp_on_toggle() {
    let store_dir = skill_test_dir("tasks_opt_out");
    let store = crate::tasks::TaskStore::in_dir(store_dir.clone());
    let client = Arc::new(MockProvider::new(vec![
        tasks_tool_response(
            "t1",
            serde_json::json!({ "action": "plan", "steps": ["Should fail"] }),
            100,
        ),
        text_response("Done without tasks.", 120),
    ]));
    let mut cfg = {
        let mut cfg = base_config();
        cfg.no_tasks = true;
        cfg
    };
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);
    agent.bind_task_session("sess-off".to_string(), Some(store.clone()));

    assert!(!agent.tasks_enabled());
    assert!(!agent.system_prompt_text().contains("# Task Tracking"));
    assert!(agent.resolve_tool_route("tasks").is_none());
    assert!(!agent
        .all_tool_definitions()
        .await
        .iter()
        .any(|d| d.function.name == "tasks"));
    assert!(!crate::plan::plan_mode_system_addendum(false).contains("`tasks`"));
    assert!(
        !crate::goal::build_goal_initial_prompt_with_tasks("obj", None, false).contains("`tasks`")
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "hello", &tx).await;
    let _ = drain_events(&mut rx);
    assert!(
        !store_dir.join("sess-off.md").exists(),
        "disabled tasks must not write .md file"
    );

    // MCP resources/prompts are not injected into the system prompt;
    // toggling tasks must not add or remove MCP context.
    agent.set_tasks_enabled(true);
    assert!(agent.system_prompt_text().contains("# Task Tracking"));
    assert!(!agent.system_prompt_text().contains("MCP Resources"));
    assert!(agent
        .all_tool_definitions()
        .await
        .iter()
        .any(|d| d.function.name == "tasks"));

    agent.set_tasks_enabled(false);
    assert!(!agent.system_prompt_text().contains("# Task Tracking"));
    assert!(!agent.system_prompt_text().contains("MCP Resources"));
    let _ = fs::remove_dir_all(&store_dir);
}

#[tokio::test]
async fn disabling_tasks_mid_turn_preserves_pending_tool_call_pairing() {
    let client = Arc::new(MockProvider::new(vec![text_response("Recovered.", 100)]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);

    // Pending assistant tool_call for `tasks`, then disable tasks mid-turn.
    agent.push_message_for_test(Message::user("plan this"));
    agent.push_message_for_test(Message {
        role: MessageRole::Assistant,
        content: None,
        tool_calls: Some(vec![ToolCall {
            id: "pending_tasks_1".to_string(),
            kind: "function".to_string(),
            function: FunctionCall {
                name: "tasks".to_string(),
                arguments: serde_json::json!({ "action": "plan", "steps": ["A"] }).to_string(),
            },
        }]),
        tool_call_id: None,
    });

    agent.set_tasks_enabled(false);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut loop_detector = super::loop_detector::LoopDetector::default();
    let mut doom = None;
    let mut polls = std::collections::HashMap::new();
    let tools = agent.all_tool_definitions().await;
    let pending_call = vec![ToolCall {
        id: "pending_tasks_1".to_string(),
        kind: "function".to_string(),
        function: FunctionCall {
            name: "tasks".to_string(),
            arguments: serde_json::json!({ "action": "plan", "steps": ["A"] }).to_string(),
        },
    }];
    let mut ctx = super::turn::ToolCallsCtx {
        events: &tx,
        loop_detector: &mut loop_detector,
        doom_loop_reason: &mut doom,
        poll_log_lens: &mut polls,
    };
    let res =
        super::turn::run_tool_calls_inner(&mut agent, pending_call, &tools, &mut ctx, None, false)
            .await;
    let _ = drain_events(&mut rx);
    assert!(res.is_ok());

    let tool_reply = agent.messages().into_iter().find(|m| {
        m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some("pending_tasks_1")
    });
    assert!(
        tool_reply.is_some(),
        "pending tasks tool_call must still receive a matching tool message"
    );
}

#[test]
fn tool_inventory_matches_tool_definitions_and_prompt_when_enabled() {
    let cfg = Config::default();
    let agent = Agent::new(
        Arc::new(MockProvider::new(Vec::new())),
        &cfg,
        ExecutionMode::Auto,
    );
    let defs = crate::tool::tool_definitions_for(true);
    for kind in [
        crate::tool::ToolKind::Bash,
        crate::tool::ToolKind::ExecuteCode,
        crate::tool::ToolKind::Skill,
        crate::tool::ToolKind::ToolSearch,
        crate::tool::ToolKind::Tasks,
    ] {
        let name = kind.name();
        assert!(
            defs.iter().any(|d| d.function.name == name),
            "missing {name} in tool_definitions_for(true)"
        );
        assert!(
            agent.system_prompt_text().contains(name),
            "missing {name} in system prompt"
        );
    }
}

fn make_test_png_bytes(width: u32, height: u32) -> Vec<u8> {
    use std::io::Cursor;
    let img: ::image::ImageBuffer<::image::Rgba<u8>, Vec<u8>> =
        ::image::ImageBuffer::from_fn(width, height, |_, _| ::image::Rgba([20, 40, 60, 255]));
    let mut buf = Vec::new();
    ::image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut buf), ::image::ImageFormat::Png)
        .unwrap_or_else(|e| panic!("encode png: {e}"));
    buf
}

#[tokio::test]
async fn run_turn_with_images_hydrates_attachments_and_compaction_strips_images() {
    let dir = skill_test_dir("img_turn_compact");
    let store = crate::image::AttachmentStore::in_dir(dir.join("attachments"));
    let att = store
        .ingest_bytes(&make_test_png_bytes(64, 64), "screen.png")
        .unwrap_or_else(|e| panic!("ingest: {e}"));

    let client = Arc::new(MockProvider::new(vec![
        text_response("I see a dark solid square.", 200),
        text_response("Summary: user shared screen.png.", 80),
    ]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent =
        Agent::new(client.clone(), &cfg, ExecutionMode::Auto).with_attachment_store(store);

    let (tx, mut rx) = mpsc::unbounded_channel();
    super::run_turn_with_images(&mut agent, "What is this?", std::slice::from_ref(&att), &tx).await;
    let _ = drain_events(&mut rx);

    let reqs = client.seen_requests();
    assert_eq!(reqs.len(), 1);
    let hydrated_user = &reqs[0][1];
    match &hydrated_user.content {
        Some(MessageContent::Parts(parts)) => {
            assert!(parts.iter().any(|p| matches!(
                p,
                crate::llm::ContentPart::ImageUrl { image_url }
                    if image_url.url.starts_with("data:image/png;base64,")
            )));
        }
        other => panic!("expected hydrated Parts, got {other:?}"),
    }

    // Stored message in history keeps attachment URI rather than raw base64.
    match &agent.messages()[1].content {
        Some(MessageContent::Parts(parts)) => {
            assert!(parts.iter().any(|p| matches!(
                p,
                crate::llm::ContentPart::ImageUrl { image_url }
                    if image_url.url.starts_with("harness-attachment://")
            )));
        }
        other => panic!("expected attachment URI in history, got {other:?}"),
    }

    // Compaction strips images before calling summarizer.
    agent.push_message_for_test(Message::user("recent 1"));
    agent.push_message_for_test(Message::user("recent 2"));
    assert!(agent.compact_conversation(&tx).await);
    let reqs = client.seen_requests();
    assert_eq!(reqs.len(), 2);
    assert!(
        reqs[1].iter().all(|m| !m.has_images()),
        "summarizer request must strip image parts"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn python_attach_image_batches_image_into_trailing_user_message() {
    let dir = skill_test_dir("py_attach_img");
    let img_path = dir.join("plot.png");
    fs::write(&img_path, make_test_png_bytes(32, 32)).unwrap_or_else(|e| panic!("write png: {e}"));
    let store = crate::image::AttachmentStore::in_dir(dir.join("attachments"));

    let py_code = format!("print(h.attach_image({:?}))", img_path.to_string_lossy());
    let client = Arc::new(MockProvider::new(vec![
        tool_response(
            "call_py_img",
            "execute_code",
            serde_json::json!({ "code": py_code }),
            200,
        ),
        text_response("Looked at plot.png.", 250),
    ]));
    let mut cfg = test_config();
    cfg.workdir = Some(dir.clone());
    cfg.compact_tokens = Some(100_000);
    cfg.no_decisions = true;
    let mut agent =
        Agent::new(client.clone(), &cfg, ExecutionMode::Auto).with_attachment_store(store);

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Inspect the plot", &tx).await;
    let events = drain_events(&mut rx);

    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolResult { images, .. } if images.len() == 1 && images[0].label == "plot.png"
    )));

    let reqs = client.seen_requests();
    assert_eq!(reqs.len(), 2);
    let roles: Vec<&str> = reqs[1].iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, vec!["system", "user", "assistant", "tool", "user"]);
    assert!(reqs[1][4].has_images());

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn vision_unsupported_error_strips_images_and_surfaces_actionable_message() {
    let dir = skill_test_dir("vision_unsupported");
    let store = crate::image::AttachmentStore::in_dir(dir.join("attachments"));
    let att = store
        .ingest_bytes(&make_test_png_bytes(16, 16), "shot.png")
        .unwrap_or_else(|e| panic!("ingest: {e}"));

    let client = Arc::new(MockProvider::new(vec![Err(anyhow!(
        "API error (400 Bad Request): This model does not support image inputs"
    ))]));
    let mut cfg = test_config();
    cfg.model = Some("deepseek-chat".to_string());
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto).with_attachment_store(store);

    let (tx, mut rx) = mpsc::unbounded_channel();
    super::run_turn_with_images(&mut agent, "What is this?", &[att], &tx).await;
    let events = drain_events(&mut rx);

    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Error(msg) if msg.contains("does not appear to support image inputs") && msg.contains("/model")
    )));
    assert!(
        agent.messages().into_iter().all(|m| !m.has_images()),
        "images must be stripped from history after model rejects vision"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn usage_anchor_survives_turn_start_repair_and_falls_back_when_usage_omitted() {
    let no_usage_resp = Ok(ChatCompletionResponse {
        choices: vec![Choice {
            message: Message::assistant("Done without usage."),
        }],
        usage: None,
    });
    let client = Arc::new(MockProvider::new(vec![
        text_response("First reply.", 9_000),
        no_usage_resp,
    ]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "turn 1", &tx).await;
    let _ = drain_events(&mut rx);
    assert_eq!(agent.context_tokens(), 9_000);
    assert!(agent.context_tokens_anchored);

    // Start of turn 2 with valid pairing must keep the token anchor.
    run_turn(&mut agent, "turn 2", &tx).await;
    let _ = drain_events(&mut rx);
    assert!(
        agent.context_tokens() > 9_000,
        "turn 2 without usage should add delta on top of 9_000 anchor, got {}",
        agent.context_tokens()
    );
}

#[tokio::test]
async fn inline_tool_output_offloads_oversized_result_at_return_time() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_big", "python3 -c 'print(\"A\" * 30000)'", 200),
        text_response("Inspected offloaded summary.", 300),
    ]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    cfg.max_output_bytes = None;
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Run big output", &tx).await;
    let _ = drain_events(&mut rx);

    let tool_msg = agent
        .messages()
        .into_iter()
        .find(|m| m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some("call_big"))
        .and_then(|message| message.text().map(str::to_owned))
        .unwrap_or_default();
    assert!(
        tool_msg.contains("tool output offloaded to "),
        "expected inline offload marker, got: {tool_msg}"
    );
    assert!(
        tool_msg.len() <= 25_000,
        "offloaded message should stay within 24 KiB inline cap, got {} bytes",
        tool_msg.len()
    );
}

#[tokio::test]
async fn inline_tool_output_keeps_medium_source_inspection_inline_on_large_context() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response(
            "call_med",
            "python3 -c 'print(\"line of code\\n\" * 800)'",
            200,
        ),
        text_response("Read full source inline.", 300),
    ]));
    let mut cfg = test_config();
    cfg.context_window = Some(128_000);
    cfg.compact_tokens = Some(100_000);
    cfg.max_output_bytes = None;
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Inspect medium source", &tx).await;
    let _ = drain_events(&mut rx);

    let tool_msg = agent
        .messages()
        .into_iter()
        .find(|m| m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some("call_med"))
        .and_then(|message| message.text().map(str::to_owned))
        .unwrap_or_default();
    assert!(
        !tool_msg.contains("tool output offloaded to "),
        "10 KiB output on 128k context should stay inline, got: {}",
        &tool_msg[..tool_msg.len().min(300)]
    );
    assert!(tool_msg.len() > 10_000);
}

#[test]
fn offload_inline_reuses_existing_spill_path_and_snaps_newlines() {
    let existing_path = "/tmp/harness-logs/already-spilled-python-stdout.log";
    let mut body = String::new();
    for i in 0..200 {
        body.push_str(&format!("line {i:03}: café résumé source code\n"));
    }
    body.push_str(&format!(
        "... [truncated 50000 chars; full output: {existing_path}] ...\n"
    ));
    for i in 200..400 {
        body.push_str(&format!("line {i:03}: trailing source code\n"));
    }

    let offloaded = super::tools::offload_inline_tool_output(&body, 2_048, "execute_code");
    assert!(
        offloaded.contains(&format!("offloaded to {existing_path} (")),
        "should reuse existing spill path instead of double-spilling, got: {offloaded}"
    );
    assert!(
        !offloaded.contains("execute_code-inline"),
        "should not create a second inline spill file"
    );
    let Some((head, rest)) = offloaded.split_once("\n... [truncated middle]") else {
        panic!("should contain truncation marker, got: {offloaded}");
    };
    assert!(
        head.ends_with("source code"),
        "head should snap to a complete line boundary, ended with: {:?}",
        head.lines().last()
    );
    let tail_first_line = rest.lines().nth(2).unwrap_or_default();
    assert!(
        tail_first_line.starts_with("line "),
        "tail should snap to a complete line boundary, started with: {tail_first_line:?}"
    );
}

#[tokio::test]
async fn boundary_observation_masking_skips_llm_summarization() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_recent", "echo ok", 200),
        text_response("Completed after boundary masking.", 300),
    ]));
    let mut cfg = test_config();
    cfg.context_window = Some(4_096);
    cfg.compact_tokens = Some(1_200);
    cfg.compact_message_count = 0;
    let mut agent = Agent::new(client.clone(), &cfg, ExecutionMode::Auto);

    let medium = "line of verbose test log output\n".repeat(80); // ~2.5 KiB (< 4 KiB aged offload threshold)
    agent.load_messages(vec![
        Message::system("sys".to_string()),
        Message::user("Earlier task"),
        Message {
            role: MessageRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "old_med_1".to_string(),
                kind: "function".to_string(),
                function: FunctionCall {
                    name: "bash".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
            tool_call_id: None,
        },
        Message::tool("old_med_1", &medium),
        Message::assistant("Noted."),
        Message::user("Recent"),
        Message::assistant("Recent reply."),
    ]);
    agent.recompute_context_tokens();
    assert!(agent.context_tokens() >= 1_200);

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Next step", &tx).await;
    let events = drain_events(&mut rx);

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::ContextCompacted { .. })),
        "boundary masking should avoid LLM summarization"
    );
    let masked = agent
        .messages()
        .into_iter()
        .find(|m| m.tool_call_id.as_deref() == Some("old_med_1"))
        .and_then(|message| message.text().map(str::to_owned))
        .unwrap_or_default();
    assert!(
        masked.contains("[tool output masked:"),
        "expected masking tombstone, got: {masked}"
    );
}

fn multi_tool_response(calls: Vec<(&str, serde_json::Value)>) -> Result<ChatCompletionResponse> {
    Ok(ChatCompletionResponse {
        choices: vec![Choice {
            message: Message {
                role: MessageRole::Assistant,
                content: None,
                tool_calls: Some(
                    calls
                        .into_iter()
                        .map(|(id, args)| ToolCall {
                            id: id.to_string(),
                            kind: "function".to_string(),
                            function: FunctionCall {
                                name: "bash".to_string(),
                                arguments: serde_json::to_string(&args).unwrap_or_default(),
                            },
                        })
                        .collect(),
                ),
                tool_call_id: None,
            },
        }],
        usage: Some(Usage {
            prompt_tokens: 10,
            completion_tokens: 10,
            total_tokens: 20,
            ..Default::default()
        }),
    })
}

#[tokio::test]
async fn parallel_read_only_bash_batch_beats_sequential_sum_and_preserves_order() {
    // One 32 MB fixture per call, checksummed 5 times. `cksum` is
    // read-only, CPU-bound, and parallelizes across cores (verified
    // ~3x wall-clock on 16 cores), so three sequential calls cost
    // measurably more than three concurrent ones. Run the round three
    // times and take the minimum: parallel execution should stay near
    // one call, never near three.
    let dir = std::env::temp_dir().join(format!("harness-parallel-batch-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("create fixture dir: {e}"));
    let fixture = dir.join("fixture.bin");
    let mut payload = vec![0u8; 32 * 1024 * 1024];
    for (i, byte) in payload.iter_mut().enumerate() {
        *byte = (i.wrapping_mul(31).wrapping_add(7) & 0xff) as u8;
    }
    std::fs::write(&fixture, &payload).unwrap_or_else(|e| panic!("write fixture: {e}"));
    let cmd = format!(
        "cksum {}; cksum {}; cksum {}; cksum {}; cksum {}",
        fixture.display(),
        fixture.display(),
        fixture.display(),
        fixture.display(),
        fixture.display()
    );
    let mut cfg = test_config();
    cfg.workdir = Some(dir.clone());
    cfg.compact_tokens = Some(100_000);

    let mut timings = Vec::new();
    for _ in 0..3 {
        let client = Arc::new(MockProvider::new(vec![
            multi_tool_response(vec![
                ("call_1", serde_json::json!({ "command": cmd })),
                ("call_2", serde_json::json!({ "command": cmd })),
                ("call_3", serde_json::json!({ "command": cmd })),
            ]),
            text_response("Done.", 50),
        ]));
        let mut agent = Agent::new(client.clone(), &cfg, ExecutionMode::Auto);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let started = std::time::Instant::now();
        run_turn(&mut agent, "Checksum the fixture three times", &tx).await;
        timings.push(started.elapsed());
        let _ = drain_events(&mut rx);
        let tool_ids: Vec<String> = agent
            .messages()
            .iter()
            .filter_map(|m| m.tool_call_id.clone())
            .collect();
        assert_eq!(
            tool_ids,
            vec!["call_1", "call_2", "call_3"],
            "tool results must be pushed in original call order"
        );
    }
    let best = timings.iter().min().copied().unwrap_or_default();
    let worst = timings.iter().max().copied().unwrap_or_default();
    crate::debug_log::log(
        "test.parallel_batch",
        &format!("timings={timings:?} best={best:?} worst={worst:?}"),
    );
    // Parallel best should be well under three sequential calls of the
    // same work. A generous absolute bound keeps this from flaking on
    // slow CI while still catching a regression to sequential execution
    // (verified: cap=1 measures ~3x the cap=6 best on this machine).
    assert!(
        best < std::time::Duration::from_secs(5),
        "parallel batch should be near one call, not the sum: best={best:?} all={timings:?}"
    );
    assert!(
        worst < best * 3 + std::time::Duration::from_millis(250),
        "parallel batch timings should be tight: best={best:?} worst={worst:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn tool_definition_cache_reuses_key_and_invalidates_on_tasks_toggle() {
    let client = Arc::new(MockProvider::new(vec![]));
    let mut agent = Agent::new(client, &test_config(), ExecutionMode::Auto);
    let first = agent.refresh_tool_definitions().await;
    assert!(
        first.iter().any(|def| def.function.name == "tasks"),
        "tasks advertised while enabled"
    );
    let cached = agent.refresh_tool_definitions().await;
    assert_eq!(cached, first, "unchanged key reuses cached definitions");
    assert!(agent.cached_tool_tokens() > 0);

    agent.set_tasks_enabled(false);
    let off = agent.refresh_tool_definitions().await;
    assert!(
        !off.iter().any(|def| def.function.name == "tasks"),
        "tasks dropped after /tasks off"
    );

    agent.set_tasks_enabled(true);
    let on = agent.refresh_tool_definitions().await;
    assert!(
        on.iter().any(|def| def.function.name == "tasks"),
        "tasks restored after /tasks on"
    );
}

#[tokio::test]
async fn ephemeral_progress_nudge_rides_outbound_request_without_mutating_messages() {
    let client = Arc::new(MockProvider::new(vec![text_response("Update sent.", 100)]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client.clone(), &cfg, ExecutionMode::Auto);
    agent.pending_ephemeral_nudge = Some(crate::agent::progress::REMINDER_TEXT);

    let msgs = super::turn::build_messages_for_llm(&agent);
    assert!(
        msgs.last()
            .and_then(Message::text)
            .is_some_and(|t| t == crate::agent::progress::REMINDER_TEXT),
        "nudge must ride outbound LLM request"
    );
    assert!(
        !agent
            .messages()
            .iter()
            .any(|m| m.text() == Some(crate::agent::progress::REMINDER_TEXT)),
        "agent.messages() must not contain synthetic nudge"
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "hello", &tx).await;
    let _ = drain_events(&mut rx);
    assert!(agent.pending_ephemeral_nudge.is_none());
}

#[tokio::test]
async fn python_ipc_bridge_handles_code_and_tasks_without_spawning_cli() {
    let store_dir = skill_test_dir("ipc_tasks");
    let store = crate::tasks::TaskStore::in_dir(store_dir.clone());
    let py_code = "\
r = h.code.status()\n\
print('CMD=' + r.command)\n\
print('CODE_OK=' + str(r.ok))\n\
ack = h.tasks.plan(['One', 'Two'])\n\
print('TASK_ACK=' + ack.splitlines()[0])\n";

    let client = Arc::new(MockProvider::new(vec![
        tool_response(
            "call_ipc_1",
            "execute_code",
            serde_json::json!({ "code": py_code }),
            200,
        ),
        text_response("IPC works.", 250),
    ]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);
    agent.bind_task_session("ipc-sess".to_string(), Some(store));

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Use IPC", &tx).await;
    let events = drain_events(&mut rx);

    let tool_out = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolResult {
                kind: crate::tool::ToolRoute::Builtin(crate::tool::ToolKind::ExecuteCode),
                output,
                ..
            } => Some(output.stdout.clone()),
            _ => None,
        })
        .unwrap_or_default();
    assert!(tool_out.contains("CMD=ipc:code.status"), "got: {tool_out}");
    assert!(tool_out.contains("CODE_OK=True"), "got: {tool_out}");
    assert!(tool_out.contains("TASK_ACK="), "got: {tool_out}");
    assert_eq!(agent.tasks().total(), 2);
    assert!(events
        .iter()
        .any(|e| matches!(e, AgentEvent::TasksUpdated(t) if t.total() == 2)));

    let _ = fs::remove_dir_all(&store_dir);
}

#[tokio::test]
async fn lazy_mcp_omits_mcp_schemas_by_default_and_exposes_via_h_mcp() {
    use crate::mcp::{config::McpServerConfig, McpManager};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("harness_lazy_mcp_test_{}_{n}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let script = dir.join("server.py");
    let _ = std::fs::write(
        &script,
        r#"import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    m = req.get("method")
    rid = req.get("id")
    if m == "initialize":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fake", "version": "1"}}}
    elif m == "tools/list":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "echo", "description": "Echo input", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}}]}}
    elif m == "tools/call":
        args = req.get("params", {}).get("arguments", {})
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "ipc_echo:" + str(args.get("text", ""))}], "isError": False}}
    elif rid is not None:
        resp = {"jsonrpc": "2.0", "id": rid, "result": {}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
    );
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let cfg_server = McpServerConfig {
        name: "fake".to_string(),
        source: crate::mcp::config::ConfigSource::Global,
        spec: crate::mcp::config::McpServerSpec::Stdio {
            command: python,
            args: vec![script.to_string_lossy().into_owned()],
            env: Default::default(),
        },
        workdir: None,
        timeout_secs: 5,
        requires_approval: false,
        read_only: false,
    };
    let manager = Arc::new(McpManager::from_configs(vec![cfg_server]).await);

    let py_code = "\
hits = h.mcp.search('echo')\n\
desc = h.mcp.describe('mcp_fake_echo')\n\
res = h.mcp.call('mcp_fake_echo', text='world')\n\
print('HITS=' + str(len(hits)) + ' SCHEMA=' + str('properties' in desc.get('input_schema', {})) + ' TEXT=' + res.get('text', ''))\n";
    let client = Arc::new(MockProvider::new(vec![
        tool_response(
            "call_mcp_ipc",
            "execute_code",
            serde_json::json!({ "code": py_code }),
            200,
        ),
        text_response("Done.", 240),
    ]));

    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mut lazy_agent = Agent::new(client, &cfg, ExecutionMode::Auto)
        .with_mcp_manager(Arc::clone(&manager))
        .await;
    assert!(
        !lazy_agent
            .all_tool_definitions()
            .await
            .iter()
            .any(|d| d.function.name == "mcp_fake_echo"),
        "default lazy MCP must omit raw MCP schemas from tools[]"
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut lazy_agent, "Search and call MCP via IPC", &tx).await;
    let events = drain_events(&mut rx);
    let tool_out = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolResult {
                kind: crate::tool::ToolRoute::Builtin(crate::tool::ToolKind::ExecuteCode),
                output,
                ..
            } => Some(output.stdout.clone()),
            _ => None,
        })
        .unwrap_or_default();
    assert!(
        tool_out.contains("HITS=1 SCHEMA=True TEXT=ipc_echo:world"),
        "got: {tool_out}"
    );

    cfg.eager_mcp = true;
    let eager_agent = Agent::new(
        Arc::new(MockProvider::new(Vec::new())),
        &cfg,
        ExecutionMode::Auto,
    )
    .with_mcp_manager(manager)
    .await;
    assert!(eager_agent
        .all_tool_definitions()
        .await
        .iter()
        .any(|d| d.function.name == "mcp_fake_echo"));
    eager_agent.mcp_shutdown_for_test().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn plan_mode_keeps_system_prompt_prefix_immutable() {
    let client = Arc::new(MockProvider::new(vec![
        text_response("Plan ready.", 120),
        text_response("Executed.", 200),
    ]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mode = ExecutionMode::Plan;
    let mut agent = Agent::new(client.clone(), &cfg, mode);
    let initial_sys = agent.system_prompt_text().to_string();

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Plan changes", &tx).await;
    let _ = drain_events(&mut rx);

    agent.set_execution_mode(ExecutionMode::Auto);
    run_turn(&mut agent, "Execute changes", &tx).await;
    let _ = drain_events(&mut rx);

    let reqs = client.seen_requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0][0].text(), Some(initial_sys.as_str()));
    assert_eq!(reqs[1][0].text(), Some(initial_sys.as_str()));
    assert!(reqs[0]
        .iter()
        .skip(1)
        .any(|m| m.text().is_some_and(|t| t.contains("read-only Plan Mode"))));
}

#[tokio::test]
async fn consolidate_tools_folds_tasks_and_skill_schemas_from_tools_list() {
    let mut cfg = test_config();
    cfg.consolidate_tools = true;
    let agent = Agent::new(
        Arc::new(MockProvider::new(Vec::new())),
        &cfg,
        ExecutionMode::Auto,
    );
    let defs = agent.all_tool_definitions().await;
    let names: Vec<&str> = defs.iter().map(|d| d.function.name.as_str()).collect();
    assert_eq!(names, vec!["bash", "execute_code"]);
}

#[tokio::test]
async fn cooperative_cancellation_closes_in_flight_tool_calls_without_dangling() {
    let client = Arc::new(MockProvider::new(vec![
        tool_response(
            "call_cancel_1",
            "bash",
            serde_json::json!({"command": "sleep 10"}),
            100,
        ),
        text_response("After cancel.", 150),
    ]));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let agent = Agent::new(client.clone(), &cfg, ExecutionMode::Auto);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = AgentHandle::spawn(agent, tx);

    let cancel = handle.submit_turn("run slow command".to_string(), Vec::new());

    // Wait until the bash tool call has started, then trigger cooperative cancellation.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if tokio::time::Instant::now() > deadline {
            panic!("timed out waiting for Executing/TurnFinished");
        }
        if let Some(ev) = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .ok()
            .flatten()
        {
            if matches!(ev, AgentEvent::Executing { .. }) {
                cancel.cancel();
            } else if matches!(ev, AgentEvent::TurnFinished) {
                break;
            }
        }
    }

    let snap = handle.snapshot();
    // Every assistant tool_call must have a matching tool response in history.
    let mut pending_ids: Vec<String> = Vec::new();
    for msg in &snap.messages {
        if let Some(calls) = &msg.tool_calls {
            for c in calls {
                pending_ids.push(c.id.clone());
            }
        }
        if msg.role == MessageRole::Tool {
            if let Some(id) = &msg.tool_call_id {
                pending_ids.retain(|p| p != id);
            }
        }
    }
    assert!(
        pending_ids.is_empty(),
        "expected no dangling tool calls after cooperative cancellation, got {pending_ids:?}"
    );
}

#[test]
fn restored_session_projection_matches_legacy_session() {
    let client = Arc::new(MockProvider::new(vec![]));
    let mut agent = Agent::new(client, &test_config(), ExecutionMode::Auto);
    let messages = vec![
        Message::system("sys"),
        Message::user("hello"),
        Message {
            role: MessageRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "call".to_string(),
                kind: "function".to_string(),
                function: FunctionCall {
                    name: "bash".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
            tool_call_id: None,
        },
        Message::tool("call", "ok"),
    ];
    let legacy = crate::domain_log::SessionLog::from_legacy_messages(&messages);
    let mut session =
        crate::session::Session::new("model".to_string(), std::path::PathBuf::from("/tmp"));
    session.log = legacy.clone();
    agent.load_session(&session);
    assert_eq!(agent.messages(), session.resolved_messages());
    assert_eq!(
        agent.log.project_openai_messages(),
        legacy.project_openai_messages()
    );
}

#[test]
fn event_projection_matches_current_history_for_turns_and_compaction() {
    let client = Arc::new(MockProvider::new(vec![]));
    let mut agent = Agent::new(client, &test_config(), ExecutionMode::Auto);
    let image = crate::image::ImageAttachment {
        id: "0123456789abcdef".to_string(),
        format: crate::image::ImageFormat::Png,
        width: Some(2),
        height: Some(1),
        byte_len: 68,
        label: "pixel.png".to_string(),
        resize_note: None,
    };
    agent.load_messages(vec![
        Message::system("sys"),
        Message::user_with_images("look", std::slice::from_ref(&image)),
        Message {
            role: MessageRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "call".to_string(),
                kind: "function".to_string(),
                function: FunctionCall {
                    name: "bash".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
            tool_call_id: None,
        },
        Message::tool("call", "original"),
    ]);
    // Observation updates the existing tool result in place.
    agent.record_message(&Message::tool("call", "masked"));
    let projected = agent.log.project_openai_messages();
    assert_eq!(projected.len(), 4);
    assert_eq!(projected[3].tool_call_id.as_deref(), Some("call"));
    assert_eq!(projected[3].text_lossy(), "masked");
}

#[tokio::test]
async fn tier1_offload_returns_offloaded_and_did_compact_true() {
    let client = Arc::new(MockProvider::new(vec![]));
    let mut cfg = test_config();
    cfg.context_window = Some(64_000);
    cfg.compact_tokens = Some(14_000);
    cfg.max_output_bytes = Some(64_000);
    cfg.compact_message_count = 0;
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);

    let big = "x".repeat(56_000);
    agent.load_messages(vec![
        Message::system("sys".to_string()),
        Message::user("Task"),
        Message {
            role: MessageRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "old_call".to_string(),
                kind: "function".to_string(),
                function: FunctionCall {
                    name: "bash".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
            tool_call_id: None,
        },
        Message::tool("old_call", &big),
        Message::assistant("Earlier progress note."),
        Message::user("Continue"),
    ]);
    agent.recompute_context_tokens();
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = agent
        .compact_with_mode(super::compaction::CompactionMode::BetweenTurns, false, &tx)
        .await;
    assert_eq!(outcome, super::compaction::CompactionOutcome::Offloaded);
    assert!(outcome.did_compact());
}

#[test]
fn recent_group_messages_omits_system_and_multi_tool_aged_limit_masks_earlier_groups() {
    let client = Arc::new(MockProvider::new(vec![]));
    let mut cfg = test_config();
    cfg.context_window = Some(32_000);
    cfg.compact_tokens = Some(10_000);
    cfg.compact_message_count = 0;
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);

    let big = "y".repeat(6000);
    // Group 0: system
    // Group 1: user + assistant(2 calls) + 2 tools (total 4 msgs in group 1!)
    // Groups 2..7: 6 recent user+assistant pairs so group 1 is aged.
    let mut msgs = vec![
        Message::system("sys"),
        Message::user("turn 0"),
        Message {
            role: MessageRole::Assistant,
            content: None,
            tool_calls: Some(vec![
                ToolCall {
                    id: "c1".to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: "bash".to_string(),
                        arguments: "{}".to_string(),
                    },
                },
                ToolCall {
                    id: "c2".to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: "bash".to_string(),
                        arguments: "{}".to_string(),
                    },
                },
            ]),
            tool_call_id: None,
        },
        Message::tool("c1", &big),
        Message::tool("c2", &big),
    ];
    for i in 1..=6 {
        msgs.push(Message::user(format!("u{i}")));
        msgs.push(Message::assistant(format!("a{i}")));
    }
    agent.load_messages(msgs);
    let mut current = agent.messages();
    let (changed, saved) = super::compaction::mask_aged_tool_observations(&mut current, "test");
    assert!(
        changed && saved > 0,
        "both tool outputs in aged multi-tool group must be masked"
    );
    let masked_count = current
        .iter()
        .filter(|m| {
            m.role == MessageRole::Tool
                && m.text()
                    .is_some_and(|t| t.starts_with("[tool output masked:"))
        })
        .count();
    assert_eq!(masked_count, 2);

    // Ensure cache-aligned summary preserves single leading system message and avoids empty stubs.
    let recent = super::compaction::recent_group_messages(&current, 3);
    assert!(
        recent.iter().all(|m| m.role != MessageRole::System),
        "recent_group_messages must never duplicate the leading System prompt"
    );
}

#[test]
fn shrinking_context_window_immediately_recomputes_context_tokens() {
    let client = Arc::new(MockProvider::new(vec![]));
    let mut cfg = test_config();
    cfg.context_window = None;
    cfg.model = Some("gpt-4o".to_string());
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);
    assert!(agent.budgets().context_window >= 128_000);
    agent.load_messages(vec![
        Message::system("sys"),
        Message::user("a".repeat(20_000)),
    ]);
    // Simulate stale low API-reported tokens from an earlier turn.
    agent.context_tokens = 10;
    agent.context_tokens_stale = false;

    let outcome = agent.set_model_context_pref(Some(16_384));
    assert_eq!(outcome.budgets.context_window, 16_384);
    assert!(
        agent.context_tokens > 1_000,
        "shrinking context window must recompute context_tokens immediately, got {}",
        agent.context_tokens
    );
    assert!(!agent.context_tokens_stale);
}

#[tokio::test]
async fn approve_all_refused_if_user_switched_to_plan_mode_before_reply() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("call_plan", "echo mutate", 50),
        text_response("ok", 50),
    ]));
    let cfg = test_config();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Confirm), tx);

    let _cancel = handle.submit_turn("run echo".to_string(), Vec::new());

    let mut saw_declined = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await {
            Ok(Some(AgentEvent::RequestApproval { reply, .. })) => {
                // Switch to Plan Mode BEFORE sending ApproveAll.
                handle.set_mode(ExecutionMode::Plan);
                // Let the watch update become visible before sending the reply.
                tokio::task::yield_now().await;
                let _ = reply.send(super::ApprovalDecision::ApproveAll);
            }
            Ok(Some(AgentEvent::ToolDeclined { .. })) => {
                saw_declined = true;
            }
            Ok(Some(AgentEvent::TurnFinished)) => break,
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    assert!(
        saw_declined,
        "ApproveAll arriving after switching to Plan Mode must decline instead of mutating"
    );
}

#[tokio::test]
async fn compact_with_cancel_returns_promptly_when_cancelled() {
    struct HangingProvider;
    #[async_trait::async_trait]
    impl super::Provider for HangingProvider {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> anyhow::Result<ChatCompletionResponse> {
            std::future::pending().await
        }
    }

    let cfg = test_config();
    let mut agent = Agent::new(Arc::new(HangingProvider), &cfg, ExecutionMode::Auto);
    let mut msgs = vec![Message::system("sys")];
    for i in 0..10 {
        msgs.push(Message::user(format!("msg {i}")));
        msgs.push(Message::assistant(format!("reply {i}")));
    }
    agent.load_messages(msgs);

    let (tx, _rx) = mpsc::unbounded_channel();
    let handle = AgentHandle::spawn(agent, tx);
    let cancel = super::CancelToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        cancel_trigger.cancel();
    });

    let res = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        handle.compact_with_cancel(cancel),
    )
    .await;
    assert!(
        res.is_ok(),
        "compact_with_cancel must wake promptly on CancelToken"
    );
}

#[tokio::test]
async fn snapshot_reflects_turn_messages_before_turn_finished_is_observed() {
    let client = Arc::new(MockProvider::new(vec![text_response("final answer", 120)]));
    let cfg = test_config();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Auto), tx);

    let _cancel = handle.submit_turn("hello snapshot".to_string(), Vec::new());
    while let Some(ev) = rx.recv().await {
        if matches!(ev, AgentEvent::TurnFinished) {
            let snap = handle.snapshot();
            assert!(
                snap.messages
                    .iter()
                    .any(|m| m.text().is_some_and(|t| t.contains("final answer"))),
                "snapshot must already include the final answer when TurnFinished arrives"
            );
            break;
        }
    }
}

#[test]
fn task_store_delete_checked_rejects_external_modification() {
    let dir = std::env::temp_dir().join(format!(
        "harness_task_del_checked_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    ));
    let store = crate::tasks::TaskStore::in_dir(dir.clone());
    let mut list = crate::tasks::TaskList::default();
    let _ = list.apply_action(crate::tool::TasksArgs {
        action: crate::tool::TaskAction::Plan,
        steps: Some(vec!["Step 1".to_string()]),
        id: None,
        next_id: None,
        note: None,
    });
    let saved_rev = match store.save_checked("sess1", &list, None) {
        Ok(rev) => rev,
        Err(e) => panic!("save_checked failed: {e}"),
    };
    // External editor modifies the task file on disk.
    let path = dir.join("sess1.md");
    if let Err(e) = std::fs::write(&path, "# Tasks\n\n- [ ] External edit\n") {
        panic!("write external edit: {e}");
    }
    let del_res = store.delete_checked("sess1", Some(&saved_rev));
    assert!(
        del_res.is_err(),
        "delete_checked must refuse to delete a file modified externally"
    );
    assert!(
        path.exists(),
        "externally edited task file must remain on disk"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cancelling_execute_code_syncs_committed_tasks_back_to_agent_snapshot() {
    let script = concat!(
        "import time\n",
        "h.tasks.plan(['committed before cancel'])\n",
        "time.sleep(30)\n"
    );
    let client = Arc::new(MockProvider::new(vec![Ok(ChatCompletionResponse {
        choices: vec![Choice {
            message: Message {
                role: MessageRole::Assistant,
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call_py_tasks".to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: "execute_code".to_string(),
                        arguments: serde_json::json!({ "code": script }).to_string(),
                    },
                }]),
                tool_call_id: None,
            },
        }],
        usage: None,
    })]));

    let cfg = test_config();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Auto), tx);
    let cancel = handle.submit_turn("plan and sleep".to_string(), Vec::new());

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv()).await {
            Ok(Some(AgentEvent::TasksUpdated(list))) if list.total() == 1 => {
                cancel.cancel();
            }
            Ok(Some(AgentEvent::TurnFinished)) => break,
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }

    let snap = handle.snapshot();
    assert_eq!(
        snap.tasks.total(),
        1,
        "tasks committed via IPC before execute_code cancellation must sync back to agent.tasks"
    );
    assert_eq!(snap.tasks.items[0].title, "committed before cancel");
}

#[test]
fn loop_detector_allows_timeout_escalation_but_still_guards_repeats() {
    use super::loop_detector::{LoopAction, LoopDetector};

    let mut escalating = LoopDetector::default();
    assert_eq!(
        escalating.record_with_timeout("bash", "cargo test", true, Some(300)),
        LoopAction::Continue
    );
    assert_eq!(
        escalating.record_with_timeout("bash", "cargo test", true, Some(600)),
        LoopAction::Continue
    );
    assert_eq!(
        escalating.record_with_timeout("bash", "cargo test", true, Some(900)),
        LoopAction::Continue
    );
    assert!(matches!(
        escalating.record_with_timeout("bash", "cargo test", true, Some(900)),
        LoopAction::Warn(_)
    ));
    assert!(matches!(
        escalating.record_with_timeout("bash", "cargo test", true, Some(900)),
        LoopAction::Abort(_)
    ));

    let mut unbounded = LoopDetector::default();
    for secs in 1..=3 {
        assert_eq!(
            unbounded.record_with_timeout("bash", "cargo test", true, Some(secs)),
            LoopAction::Continue
        );
    }
    assert!(matches!(
        unbounded.record_with_timeout("bash", "cargo test", true, Some(4)),
        LoopAction::Warn(_)
    ));
    assert!(matches!(
        unbounded.record_with_timeout("bash", "cargo test", true, Some(5)),
        LoopAction::Abort(_)
    ));

    let mut unchanged = LoopDetector::default();
    assert_eq!(
        unchanged.record_with_timeout("bash", "cargo test", true, Some(300)),
        LoopAction::Continue
    );
    assert!(matches!(
        unchanged.record_with_timeout("bash", "cargo test", true, Some(300)),
        LoopAction::Warn(_)
    ));
    assert!(matches!(
        unchanged.record_with_timeout("bash", "cargo test", true, Some(300)),
        LoopAction::Abort(_)
    ));

    let mut recovered_then_failed = LoopDetector::default();
    assert_eq!(
        recovered_then_failed.record_with_timeout("bash", "cargo test", true, Some(300)),
        LoopAction::Continue
    );
    assert_eq!(
        recovered_then_failed.record_with_timeout("bash", "cargo test", true, None),
        LoopAction::Continue
    );
    assert!(matches!(
        recovered_then_failed.record_with_timeout("bash", "cargo test", true, None),
        LoopAction::Warn(_)
    ));
}

#[tokio::test]
async fn agent_timeout_returns_hint_and_allows_retry_with_higher_timeout() {
    let client = Arc::new(MockProvider::new(vec![
        tool_response(
            "call_slow_1",
            "bash",
            serde_json::json!({ "command": "sleep 2 && echo ok", "timeout_secs": 1 }),
            100,
        ),
        tool_response(
            "call_slow_2",
            "bash",
            serde_json::json!({ "command": "sleep 2 && echo ok", "timeout_secs": 5 }),
            150,
        ),
        text_response("Tests passed after raising timeout.", 200),
    ]));

    let mut cfg = test_config();
    cfg.no_decisions = true;
    let mut agent = Agent::new(client.clone(), &cfg, ExecutionMode::Auto);
    let (tx, _rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Run slow test", &tx).await;
    let final_reply = agent
        .messages()
        .last()
        .map(|m| m.text_lossy().into_owned())
        .unwrap_or_default();
    assert_eq!(final_reply, "Tests passed after raising timeout.");

    let requests = client.seen_requests();
    assert_eq!(requests.len(), 3);
    let first_tool_msg = requests[1]
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("call_slow_1"))
        .map(|m| m.text_lossy().into_owned())
        .unwrap_or_default();
    assert!(
        first_tool_msg.contains("promoted to background job=")
            && first_tool_msg.contains("after 1s"),
        "expected foreground timeout to promote to background: {first_tool_msg}"
    );

    let second_tool_msg = requests[2]
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("call_slow_2"))
        .map(|m| m.text_lossy().into_owned())
        .unwrap_or_default();
    assert!(
        second_tool_msg.contains("exit_code: 0") && second_tool_msg.contains("ok"),
        "expected retry with raised timeout to succeed: {second_tool_msg}"
    );
    assert!(
        !second_tool_msg.contains("[guardrail]"),
        "timeout escalation must not trigger doom-loop warning: {second_tool_msg}"
    );
}

#[tokio::test]
async fn agent_bash_inherits_component_timeout_when_omitted_and_respects_explicit_override() {
    let dir = std::env::temp_dir().join(format!(
        "harness-component-timeout-{}-{}",
        std::process::id(),
        crate::session::unix_now()
    ));
    let proj = dir.join(".harness");
    if let Err(err) = fs::create_dir_all(&proj) {
        panic!("failed to create test dir: {err}");
    }
    if let Err(err) = fs::write(
        proj.join("components.json"),
        r#"{
            "components": {
                "slow": {
                    "command": "sleep 2 && echo slow_done",
                    "match_prefixes": ["sleep 2"],
                    "timeout_secs": 5,
                    "read_only": true
                }
            }
        }"#,
    ) {
        panic!("failed to write components.json: {err}");
    }

    let client = Arc::new(MockProvider::new(vec![
        tool_response(
            "call_inherited",
            "bash",
            serde_json::json!({ "command": "sleep 2 && echo slow_done" }),
            100,
        ),
        tool_response(
            "call_explicit_short",
            "bash",
            serde_json::json!({ "command": "sleep 2 && echo slow_done", "timeout_secs": 1 }),
            150,
        ),
        text_response("Done.", 200),
    ]));

    let mut cfg = test_config();
    cfg.workdir = Some(dir.clone());
    cfg.timeout = 1;
    cfg.no_decisions = true;
    let mut agent = Agent::new(client.clone(), &cfg, ExecutionMode::Auto);
    let (tx, _rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Run component", &tx).await;
    let final_reply = agent
        .messages()
        .last()
        .map(|m| m.text_lossy().into_owned())
        .unwrap_or_default();
    assert_eq!(final_reply, "Done.");

    let requests = client.seen_requests();
    assert_eq!(requests.len(), 3);
    let inherited_msg = requests[1]
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("call_inherited"))
        .map(|m| m.text_lossy().into_owned())
        .unwrap_or_default();
    assert!(
        inherited_msg.contains("exit_code: 0") && inherited_msg.contains("slow_done"),
        "expected bash to inherit component 5s timeout: {inherited_msg}"
    );

    let explicit_msg = requests[2]
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("call_explicit_short"))
        .map(|m| m.text_lossy().into_owned())
        .unwrap_or_default();
    assert!(
        explicit_msg.contains("promoted to background job=") && explicit_msg.contains("after 1s"),
        "expected explicit timeout_secs=1 to override component timeout: {explicit_msg}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn last_step_refuses_non_ends_turn_tools() {
    let client = Arc::new(MockProvider::new(Vec::new()));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut loop_detector = super::loop_detector::LoopDetector::default();
    let mut doom = None;
    let mut polls = std::collections::HashMap::new();
    let tools = agent.all_tool_definitions().await;
    let calls = vec![ToolCall {
        id: "last1".to_string(),
        kind: "function".to_string(),
        function: FunctionCall {
            name: "bash".to_string(),
            arguments: serde_json::json!({"command": "echo hi"}).to_string(),
        },
    }];
    let mut ctx = super::turn::ToolCallsCtx {
        events: &tx,
        loop_detector: &mut loop_detector,
        doom_loop_reason: &mut doom,
        poll_log_lens: &mut polls,
    };
    let res = super::turn::run_tool_calls_inner(
        &mut agent,
        calls,
        &tools,
        &mut ctx,
        Some(super::turn::ENDS_TURN_TOOL_NAME.to_string()),
        true,
    )
    .await;
    assert!(matches!(res, Ok(false)));
    let _ = drain_events(&mut rx);
    let reply = agent
        .messages()
        .into_iter()
        .find(|m| m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some("last1"));
    let Some(reply) = reply else {
        panic!("missing last-step tool reply")
    };
    assert!(reply.text_lossy().contains("Last step"));
}

#[tokio::test]
async fn first_tool_failure_stops_siblings() {
    let client = Arc::new(MockProvider::new(Vec::new()));
    let mut cfg = test_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut loop_detector = super::loop_detector::LoopDetector::default();
    let mut doom = None;
    let mut polls = std::collections::HashMap::new();
    let tools = agent.all_tool_definitions().await;
    let marker =
        std::env::temp_dir().join(format!("harness_sibling_marker_{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let calls = vec![
        ToolCall {
            id: "fail1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "bash".into(),
                arguments: serde_json::json!({"command": "exit 1"}).to_string(),
            },
        },
        ToolCall {
            id: "sib1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "bash".into(),
                arguments: serde_json::json!({"command": format!("touch {}", marker.display())})
                    .to_string(),
            },
        },
    ];
    let mut ctx = super::turn::ToolCallsCtx {
        events: &tx,
        loop_detector: &mut loop_detector,
        doom_loop_reason: &mut doom,
        poll_log_lens: &mut polls,
    };
    let res =
        super::turn::run_tool_calls_inner(&mut agent, calls, &tools, &mut ctx, None, false).await;
    assert!(res.is_ok());
    let _ = drain_events(&mut rx);
    assert!(!marker.exists(), "sibling must not run after first failure");
    assert!(agent.messages().iter().any(|m| m.role == MessageRole::Tool
        && m.tool_call_id.as_deref() == Some("sib1")
        && m.text_lossy().contains("Skipped")));
    let _ = std::fs::remove_file(&marker);
}

#[test]
fn decisions_prompt_section_follows_flag() {
    let mut cfg = base_config();
    cfg.no_decisions = true;
    let agent = Agent::new(
        Arc::new(MockProvider::new(vec![])),
        &cfg,
        ExecutionMode::Auto,
    );
    assert!(!agent.decisions_enabled());
    assert!(!agent.system_prompt_text().contains("# Decision Log"));

    let cfg = base_config();
    let mut agent = Agent::new(
        Arc::new(MockProvider::new(vec![])),
        &cfg,
        ExecutionMode::Auto,
    );
    assert!(agent.decisions_enabled());
    assert!(agent.system_prompt_text().contains("# Decision Log"));
    assert!(
        crate::plan::plan_mode_system_addendum_with_decisions(false, true)
            .contains("h.decisions.append")
    );
    assert!(
        !crate::plan::plan_mode_system_addendum_with_decisions(false, false)
            .contains("h.decisions.append")
    );
    agent.set_decisions_enabled(false);
    assert!(!agent.system_prompt_text().contains("# Decision Log"));
    assert!(
        crate::goal::build_goal_initial_prompt_with_tasks_and_decisions("obj", None, false, true)
            .contains("h.decisions.append")
    );
    assert!(
        !crate::goal::build_goal_initial_prompt_with_tasks_and_decisions("obj", None, false, false)
            .contains("h.decisions.append")
    );
}

#[tokio::test]
async fn python_ipc_decisions_append_persists_per_session() -> Result<()> {
    let store_dir = skill_test_dir("ipc_decisions");
    let store = crate::decisions::DecisionStore::in_dir(store_dir.clone());
    let py_code = "\
r = h.decisions.append('Pick a store format', 'Use JSONL', rationale='Append-only', alternatives=[{'name': 'SQLite', 'tradeoffs': 'More setup'}], risks='None yet', reversible=True)\nprint('ACK=' + r)\nmd = h.decisions.markdown()\nprint('HAS=' + str('Use JSONL' in md))\nprint('COUNT=' + str(len(h.decisions.list())))\n";
    let client = Arc::new(MockProvider::new(vec![
        tool_response(
            "call_dec_1",
            "execute_code",
            serde_json::json!({ "code": py_code }),
            200,
        ),
        text_response("Recorded.", 120),
    ]));
    let mut cfg = base_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);
    agent.bind_task_session("dec-sess".to_string(), None);
    agent.bind_decision_session("dec-sess".to_string(), Some(store.clone()));

    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Log a decision", &tx).await;
    let events = drain_events(&mut rx);
    let tool_out = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolResult {
                kind: crate::tool::ToolRoute::Builtin(crate::tool::ToolKind::ExecuteCode),
                output,
                ..
            } => Some(output.stdout.clone()),
            _ => None,
        })
        .unwrap_or_default();
    assert!(
        tool_out.contains("ACK=Recorded decision"),
        "got: {tool_out}"
    );
    assert!(tool_out.contains("HAS=True"), "got: {tool_out}");
    assert!(tool_out.contains("COUNT=1"), "got: {tool_out}");
    assert_eq!(agent.decisions().entries().len(), 1);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::DecisionsUpdated(log) if log.entries().len() == 1)),
        "expected AgentEvent::DecisionsUpdated after h.decisions.append"
    );
    assert_eq!(
        agent.decisions().entries()[0].risks.as_deref(),
        Some("None yet")
    );
    assert_eq!(agent.decisions().entries()[0].reversible, Some(true));
    assert!(store.log_path("dec-sess")?.exists());
    assert_eq!(store.load("dec-sess")?.entries().len(), 1);
    Ok(())
}

#[tokio::test]
async fn decisions_append_rejected_when_disabled() {
    let py_code = "print(h.decisions.append('ctx', 'decision'))\n";
    let client = Arc::new(MockProvider::new(vec![
        tool_response(
            "call_dis_1",
            "execute_code",
            serde_json::json!({ "code": py_code }),
            200,
        ),
        text_response("Ignored.", 120),
    ]));
    let mut cfg = base_config();
    cfg.no_decisions = true;
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Try to log", &tx).await;
    let events = drain_events(&mut rx);
    assert!(agent.decisions().entries().is_empty());
    let tool_out = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolResult {
                kind: crate::tool::ToolRoute::Builtin(crate::tool::ToolKind::ExecuteCode),
                output,
                ..
            } => Some(format!("{}{}", output.stdout, output.stderr)),
            _ => None,
        })
        .unwrap_or_default();
    assert!(
        tool_out.contains("decision log is disabled"),
        "got: {tool_out}"
    );
}

#[tokio::test]
async fn mutating_turn_without_decisions_gets_one_nudge() {
    let client = Arc::new(MockProvider::new(vec![
        bash_tool_response("n1", "touch nudge-marker.txt", 100),
        text_response("Done.", 120),
        text_response("No decisions needed.", 120),
    ]));
    let mut cfg = base_config();
    cfg.compact_tokens = Some(100_000);
    let mut agent = Agent::new(client, &cfg, ExecutionMode::Auto);
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_turn(&mut agent, "Do something", &tx).await;
    let _ = drain_events(&mut rx);
    assert!(agent.decision_nudged_this_turn);
    assert!(agent
        .messages()
        .iter()
        .any(|m| m.text_lossy().contains("h.decisions.append")));
}
