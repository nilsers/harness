//! Axum HTTP + WebSocket router for the `/v1` Harness mobile daemon API.

use axum::body::Bytes;
use axum::extract::ws::{Message as WsMessage, WebSocket};
use axum::extract::{Multipart, Path, Query, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tower_http::limit::RequestBodyLimitLayer;

use harness_agent::image::{ImageFormat, MAX_RAW_IMAGE_READ_BYTES};

use crate::auth::{require_bearer_auth, AuthToken};
use crate::launchd::local_hostname;
use crate::protocol::{
    ActionAckResponse, ApprovalReplyRequest, CreateSessionRequest, ElicitationReplyRequest,
    ErrorResponse, HealthResponse, ModelsListResponse, ProvidersListResponse,
    RegisterDeviceRequest, ServerEnvelope, ServerEvent, SessionDetailDto, SessionsListResponse,
    StartGoalRequest, SubmitTurnRequest, UpdateSessionRequest, WorkspacesResponse,
    PROTOCOL_VERSION,
};
use crate::session_actor::SubscriptionReplay;
use crate::supervisor::DaemonHandle;

#[derive(Clone)]
struct AppState {
    daemon: DaemonHandle,
}

pub fn build_router(daemon: DaemonHandle, token: AuthToken) -> Router {
    let state = AppState { daemon };

    let authed = Router::new()
        .route("/v1/workspaces", get(list_workspaces))
        .route("/v1/providers", get(list_providers))
        .route("/v1/models", get(list_models))
        .route("/v1/sessions", get(list_sessions).post(create_session))
        .route(
            "/v1/sessions/{id}",
            get(get_session)
                .patch(update_session)
                .delete(delete_session),
        )
        .route("/v1/sessions/{id}/turns", post(submit_turn))
        .route("/v1/sessions/{id}/goal", post(start_goal))
        .route("/v1/sessions/{id}/cancel", post(cancel_session))
        .route("/v1/sessions/{id}/compact", post(compact_session))
        .route(
            "/v1/sessions/{id}/approvals/{request_id}",
            post(reply_approval),
        )
        .route(
            "/v1/sessions/{id}/elicitations/{request_id}",
            post(reply_elicitation),
        )
        .route("/v1/sessions/{id}/ws", get(ws_session))
        .route("/v1/attachments", post(upload_attachment))
        .route("/v1/attachments/{id}", get(get_attachment))
        .route("/v1/devices", post(register_device))
        .layer(middleware::from_fn_with_state(token, require_bearer_auth))
        .layer(RequestBodyLimitLayer::new(
            (MAX_RAW_IMAGE_READ_BYTES as usize).saturating_add(1024 * 1024),
        ))
        .with_state(state.clone());

    Router::new()
        .route("/v1/health", get(health))
        .merge(authed)
        .with_state(state)
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol: PROTOCOL_VERSION.to_string(),
        hostname: local_hostname(),
    })
}

async fn list_workspaces(
    State(state): State<AppState>,
) -> Result<Json<WorkspacesResponse>, ApiError> {
    let res = state.daemon.list_workspaces().await?;
    Ok(Json(res))
}

#[derive(Debug, Deserialize)]
struct ModelsQuery {
    provider: Option<String>,
}

async fn list_providers(
    State(state): State<AppState>,
) -> Result<Json<ProvidersListResponse>, ApiError> {
    let providers = state.daemon.list_providers().await?;
    Ok(Json(ProvidersListResponse { providers }))
}

async fn list_models(
    State(state): State<AppState>,
    Query(query): Query<ModelsQuery>,
) -> Result<Json<ModelsListResponse>, ApiError> {
    let models = state.daemon.list_models(query.provider).await?;
    Ok(Json(ModelsListResponse { models }))
}

async fn list_sessions(
    State(state): State<AppState>,
) -> Result<Json<SessionsListResponse>, ApiError> {
    let sessions = state.daemon.list_sessions().await?;
    Ok(Json(SessionsListResponse { sessions }))
}

async fn create_session(
    State(state): State<AppState>,
    Json(req): Json<CreateSessionRequest>,
) -> Result<(StatusCode, Json<SessionDetailDto>), ApiError> {
    let detail = state.daemon.create_session(req).await?;
    Ok((StatusCode::CREATED, Json(detail)))
}

async fn get_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SessionDetailDto>, ApiError> {
    let actor = state
        .daemon
        .session(id)
        .await
        .map_err(ApiError::not_found)?;
    let detail = actor.detail().await?;
    Ok(Json(detail))
}

async fn update_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateSessionRequest>,
) -> Result<Json<SessionDetailDto>, ApiError> {
    let actor = state
        .daemon
        .session(id)
        .await
        .map_err(ApiError::not_found)?;
    let detail = actor.update(req).await?;
    Ok(Json(detail))
}

async fn delete_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ActionAckResponse>, ApiError> {
    state.daemon.delete_session(id).await?;
    Ok(Json(ActionAckResponse { ok: true }))
}

async fn submit_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SubmitTurnRequest>,
) -> Result<(StatusCode, Json<ActionAckResponse>), ApiError> {
    let actor = state
        .daemon
        .session(id)
        .await
        .map_err(ApiError::not_found)?;
    actor
        .submit_turn(req.input, req.images)
        .await
        .map_err(ApiError::conflict)?;
    Ok((StatusCode::ACCEPTED, Json(ActionAckResponse { ok: true })))
}

async fn start_goal(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<StartGoalRequest>,
) -> Result<(StatusCode, Json<ActionAckResponse>), ApiError> {
    let actor = state
        .daemon
        .session(id)
        .await
        .map_err(ApiError::not_found)?;
    actor
        .start_goal(
            req.objective,
            req.images,
            req.verify_code,
            req.max_iterations,
        )
        .await
        .map_err(ApiError::conflict)?;
    Ok((StatusCode::ACCEPTED, Json(ActionAckResponse { ok: true })))
}

async fn cancel_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ActionAckResponse>, ApiError> {
    let actor = state
        .daemon
        .session(id)
        .await
        .map_err(ApiError::not_found)?;
    let ok = actor.cancel().await?;
    Ok(Json(ActionAckResponse { ok }))
}

async fn compact_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ActionAckResponse>, ApiError> {
    let actor = state
        .daemon
        .session(id)
        .await
        .map_err(ApiError::not_found)?;
    let ok = actor.compact().await?;
    Ok(Json(ActionAckResponse { ok }))
}

async fn reply_approval(
    State(state): State<AppState>,
    Path((id, request_id)): Path<(String, String)>,
    Json(req): Json<ApprovalReplyRequest>,
) -> Result<Json<ActionAckResponse>, ApiError> {
    let actor = state
        .daemon
        .session(id)
        .await
        .map_err(ApiError::not_found)?;
    actor
        .reply_approval(request_id, req.decision)
        .await
        .map_err(ApiError::not_found)?;
    Ok(Json(ActionAckResponse { ok: true }))
}

async fn reply_elicitation(
    State(state): State<AppState>,
    Path((id, request_id)): Path<(String, String)>,
    Json(req): Json<ElicitationReplyRequest>,
) -> Result<Json<ActionAckResponse>, ApiError> {
    let actor = state
        .daemon
        .session(id)
        .await
        .map_err(ApiError::not_found)?;
    actor
        .reply_elicitation(request_id, req.reply)
        .await
        .map_err(ApiError::not_found)?;
    Ok(Json(ActionAckResponse { ok: true }))
}

#[derive(Debug, Deserialize)]
struct WsQuery {
    since_seq: Option<u64>,
}

async fn ws_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let actor = state
        .daemon
        .session(id)
        .await
        .map_err(ApiError::not_found)?;
    let replay = actor.subscribe(query.since_seq).await?;
    Ok(ws.on_upgrade(move |socket| handle_ws_connection(socket, replay)))
}

async fn handle_ws_connection(socket: WebSocket, replay: SubscriptionReplay) {
    let (mut sink, mut stream) = socket.split();

    let mut rx = match replay {
        SubscriptionReplay::Events { backlog, rx } => {
            for env in backlog {
                if send_envelope(&mut sink, &env).await.is_err() {
                    return;
                }
            }
            rx
        }
        SubscriptionReplay::ResyncRequired { latest_seq, rx } => {
            let env = ServerEnvelope {
                seq: latest_seq,
                ts_ms: 0,
                event: ServerEvent::ResyncRequired { latest_seq },
            };
            if send_envelope(&mut sink, &env).await.is_err() {
                return;
            }
            rx
        }
    };

    loop {
        tokio::select! {
            recv = rx.recv() => {
                match recv {
                    Ok(env) => {
                        if send_envelope(&mut sink, &env).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let env = ServerEnvelope {
                            seq: 0,
                            ts_ms: 0,
                            event: ServerEvent::ResyncRequired { latest_seq: 0 },
                        };
                        if send_envelope(&mut sink, &env).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(WsMessage::Ping(payload))) => {
                        if sink.send(WsMessage::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

async fn send_envelope(
    sink: &mut futures_util::stream::SplitSink<WebSocket, WsMessage>,
    env: &ServerEnvelope,
) -> Result<(), ()> {
    let text = serde_json::to_string(env).map_err(|_| ())?;
    sink.send(WsMessage::Text(text.into()))
        .await
        .map_err(|_| ())
}

async fn upload_attachment(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<harness_agent::image::ImageAttachment>), ApiError> {
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?
    {
        let label = field
            .file_name()
            .map(str::to_string)
            .unwrap_or_else(|| "photo.jpg".to_string());
        let data = field
            .bytes()
            .await
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        if !data.is_empty() {
            let att = state
                .daemon
                .attachment_store()
                .ingest_bytes(&data, &label)
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
            return Ok((StatusCode::CREATED, Json(att)));
        }
    }
    Err(ApiError::bad_request(
        "Multipart upload missing non-empty image field".to_string(),
    ))
}

#[derive(Debug, Deserialize)]
struct AttachmentQuery {
    format: Option<String>,
}

async fn get_attachment(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AttachmentQuery>,
) -> Result<(HeaderMap, Bytes), ApiError> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ApiError::bad_request("Invalid attachment id".to_string()));
    }
    let formats = if let Some(ext) = query.format.as_deref() {
        ImageFormat::from_extension(ext)
            .map(|f| vec![f])
            .ok_or_else(|| ApiError::bad_request("Unsupported image format".to_string()))?
    } else {
        vec![
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Webp,
            ImageFormat::Gif,
        ]
    };
    for fmt in formats {
        if let Ok(bytes) = state.daemon.attachment_store().read_bytes(&id, fmt) {
            let mut headers = HeaderMap::new();
            if let Ok(val) = fmt.mime_type().parse() {
                headers.insert(header::CONTENT_TYPE, val);
            }
            return Ok((headers, Bytes::from(bytes)));
        }
    }
    Err(ApiError::not_found(anyhow::anyhow!(
        "Attachment '{id}' not found"
    )))
}

async fn register_device(
    State(state): State<AppState>,
    Json(req): Json<RegisterDeviceRequest>,
) -> Result<Json<ActionAckResponse>, ApiError> {
    state
        .daemon
        .device_registry()
        .register(req.device_token, req.sandbox, req.device_name)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(ActionAckResponse { ok: true }))
}

struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(message: String) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message,
        }
    }

    fn not_found(err: anyhow::Error) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: err.to_string(),
        }
    }

    fn conflict(err: anyhow::Error) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: err.to_string(),
        }
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: err.to_string(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorResponse {
                error: self.message,
            }),
        )
            .into_response()
    }
}
