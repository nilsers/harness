//! Integration tests for `harness-server` REST + WebSocket API, auth, approvals, and replay.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use harness_agent::agent::{ApprovalDecision, ExecutionMode};
use harness_agent::config::Config;
use harness_agent::image::AttachmentStore;
use harness_agent::session::SessionStore;
use harness_providers::{
    CancelToken as ProviderCancelToken, CanonicalRequest, ChatCompletionResponse, Message,
    Provider, ProviderError, ProviderEvent, ProviderStream, StopReason, ToolDefinition,
};
use harness_server::auth::{AuthToken, PairingPayload};
use harness_server::launchd::render_launchd_plist;
use harness_server::notify::{DeviceRegistry, NotifierHandle};
use harness_server::protocol::{
    ApprovalReplyRequest, CreateSessionRequest, HealthResponse, RegisterDeviceRequest,
    ServerEnvelope, ServerEvent, SessionDetailDto, SessionStatus, SessionsListResponse,
    SubmitTurnRequest,
};
use harness_server::router::build_router;
use harness_server::sleep_guard::SleepGuard;
use harness_server::supervisor::{DaemonHandle, ProviderAgentFactory, SupervisorConfig};
use tower::ServiceExt;

#[derive(Clone)]
struct ScriptedProvider {
    responses: Arc<Mutex<VecDeque<Vec<ProviderEvent>>>>,
}

impl ScriptedProvider {
    fn new(responses: Vec<Vec<ProviderEvent>>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(VecDeque::from(responses))),
        }
    }
}

#[async_trait]
impl Provider for ScriptedProvider {
    fn name(&self) -> &'static str {
        "scripted-mock"
    }

    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<ChatCompletionResponse> {
        Ok(ChatCompletionResponse {
            choices: Vec::new(),
            usage: None,
        })
    }

    async fn stream(
        &self,
        _request: CanonicalRequest,
        _cancel: ProviderCancelToken,
    ) -> Result<ProviderStream, ProviderError> {
        let events = self
            .responses
            .lock()
            .ok()
            .and_then(|mut q| q.pop_front())
            .unwrap_or_else(|| {
                vec![
                    ProviderEvent::TextDelta("done".to_string()),
                    ProviderEvent::Done(StopReason::EndTurn),
                ]
            });
        Ok(Box::pin(futures_util::stream::iter(
            events.into_iter().map(Ok),
        )))
    }
}

fn make_temp_dir(tag: &str) -> Result<std::path::PathBuf> {
    let dir = std::env::temp_dir().join(format!(
        "harness_server_test_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn build_test_daemon(
    dir: &std::path::Path,
    provider: ScriptedProvider,
    default_mode: ExecutionMode,
) -> DaemonHandle {
    let factory = Arc::new(ProviderAgentFactory::new(Config::default(), move || {
        Arc::new(provider.clone())
    }));
    DaemonHandle::spawn(
        SupervisorConfig {
            workspace_roots: vec![dir.to_path_buf()],
            default_mode,
            compact_message_count: 20,
            session_store: Some(SessionStore::in_dir(dir.join("sessions"))),
            attachment_store: AttachmentStore::in_dir(dir.join("attachments")),
            device_registry: DeviceRegistry::at_path(dir.join("devices.json")),
            notifier: NotifierHandle::noop(),
            sleep_guard: SleepGuard::new(false),
        },
        factory,
    )
}

#[tokio::test]
async fn health_is_public_and_v1_requires_bearer_auth() -> Result<()> {
    let dir = make_temp_dir("auth")?;
    let daemon = build_test_daemon(&dir, ScriptedProvider::new(vec![]), ExecutionMode::Confirm);
    let token = AuthToken::new("test-secret-token".to_string());
    let app = build_router(daemon.clone(), token);

    let health_resp = app
        .clone()
        .oneshot(Request::builder().uri("/v1/health").body(Body::empty())?)
        .await?;
    assert_eq!(health_resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(health_resp.into_body(), 64 * 1024).await?;
    let health: HealthResponse = serde_json::from_slice(&bytes)?;
    assert_eq!(health.status, "ok");
    assert_eq!(health.protocol, "v1");

    let unauthed = app
        .clone()
        .oneshot(Request::builder().uri("/v1/sessions").body(Body::empty())?)
        .await?;
    assert_eq!(unauthed.status(), StatusCode::UNAUTHORIZED);

    let authed = app
        .oneshot(
            Request::builder()
                .uri("/v1/sessions")
                .header(header::AUTHORIZATION, "Bearer test-secret-token")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(authed.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(authed.into_body(), 64 * 1024).await?;
    let list: SessionsListResponse = serde_json::from_slice(&bytes)?;
    assert!(list.sessions.is_empty());

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn turn_streaming_approval_flow_and_replay_work_end_to_end() -> Result<()> {
    let dir = make_temp_dir("approval")?;
    let provider = ScriptedProvider::new(vec![
        vec![
            ProviderEvent::TextDelta("Running check… 🚀".to_string()),
            ProviderEvent::ToolCallStart {
                id: "call_1".to_string(),
                name: "bash".to_string(),
            },
            ProviderEvent::ToolCallArgsDelta {
                id: "call_1".to_string(),
                delta: r#"{"command":"echo mobile-ok"}"#.to_string(),
            },
            ProviderEvent::Done(StopReason::ToolCalls),
        ],
        vec![
            ProviderEvent::TextDelta("Command succeeded on laptop!".to_string()),
            ProviderEvent::Done(StopReason::EndTurn),
        ],
    ]);
    let daemon = build_test_daemon(&dir, provider, ExecutionMode::Confirm);
    let token = AuthToken::new("tok-approval".to_string());
    let app = build_router(daemon.clone(), token);

    let create_req = serde_json::to_vec(&CreateSessionRequest {
        workdir: Some(dir.clone()),
        provider: None,
        model: None,
        mode: Some(ExecutionMode::Confirm),
    })?;
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/sessions")
                .header(header::AUTHORIZATION, "Bearer tok-approval")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(create_req))?,
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let detail: SessionDetailDto =
        serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1024 * 1024).await?)?;
    let session_id = detail.id.clone();

    let turn_req = serde_json::to_vec(&SubmitTurnRequest {
        input: "run echo".to_string(),
        images: Vec::new(),
    })?;
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/v1/sessions/{session_id}/turns"))
                .header(header::AUTHORIZATION, "Bearer tok-approval")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(turn_req))?,
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    let mut approval_id = None;
    for _ in 0..100 {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/sessions/{session_id}"))
                    .header(header::AUTHORIZATION, "Bearer tok-approval")
                    .body(Body::empty())?,
            )
            .await?;
        let d: SessionDetailDto =
            serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1024 * 1024).await?)?;
        if let Some(apr) = d.pending_approvals.first() {
            assert_eq!(d.status, SessionStatus::AwaitingApproval);
            approval_id = Some(apr.request_id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let req_id = approval_id.ok_or_else(|| anyhow::anyhow!("timed out waiting for approval"))?;

    let reply_body = serde_json::to_vec(&ApprovalReplyRequest {
        decision: ApprovalDecision::Approve,
    })?;
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/v1/sessions/{session_id}/approvals/{req_id}"))
                .header(header::AUTHORIZATION, "Bearer tok-approval")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(reply_body))?,
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);

    let mut final_detail = None;
    for _ in 0..100 {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/sessions/{session_id}"))
                    .header(header::AUTHORIZATION, "Bearer tok-approval")
                    .body(Body::empty())?,
            )
            .await?;
        let d: SessionDetailDto =
            serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1024 * 1024).await?)?;
        if d.status == SessionStatus::Idle && d.transcript.len() >= 4 {
            final_detail = Some(d);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let d = final_detail.ok_or_else(|| anyhow::anyhow!("timed out waiting for turn completion"))?;
    assert!(d.pending_approvals.is_empty());
    assert!(d.latest_seq >= 5);

    let actor = daemon.session(session_id).await?;
    let replay = actor.subscribe(Some(0)).await?;
    let backlog: Vec<ServerEnvelope> = match replay {
        harness_server::session_actor::SubscriptionReplay::Events { backlog, .. } => backlog,
        harness_server::session_actor::SubscriptionReplay::ResyncRequired { .. } => {
            anyhow::bail!("unexpected resync_required")
        }
    };
    assert!(backlog.iter().any(|e| matches!(
        &e.event,
        ServerEvent::AssistantDelta { delta } if delta.contains("🚀")
    )));
    assert!(backlog
        .iter()
        .any(|e| matches!(&e.event, ServerEvent::ApprovalRequested { .. })));
    assert!(backlog
        .iter()
        .any(|e| matches!(&e.event, ServerEvent::TurnFinished)));

    let dev_body = serde_json::to_vec(&RegisterDeviceRequest {
        device_token: "deadbeef0123456789abcdef".to_string(),
        sandbox: true,
        device_name: Some("Test iPhone".to_string()),
    })?;
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/devices")
                .header(header::AUTHORIZATION, "Bearer tok-approval")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(dev_body))?,
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(daemon.device_registry().list().len(), 1);

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn pairing_qr_and_launchd_plist_render_cleanly() -> Result<()> {
    let payload = PairingPayload::new(
        "https://mac.tailnet.ts.net".to_string(),
        "secret-token-123".to_string(),
        "dev-mac".to_string(),
    );
    let qr = payload.render_terminal_qr()?;
    assert!(!qr.is_empty());

    let plist = render_launchd_plist(
        std::path::Path::new("/usr/local/bin/harness"),
        "127.0.0.1:7842",
        &[std::path::PathBuf::from("/Users/dev/workspace")],
        std::path::Path::new("/Users/dev/.harness/logs"),
    );
    assert!(plist.contains("dev.harness.serve"));
    assert!(plist.contains("/usr/local/bin/harness"));
    assert!(plist.contains("127.0.0.1:7842"));
    assert!(plist.contains("/Users/dev/workspace"));
    Ok(())
}
