//! Single-owner actor wrapping one live `AgentHandle`, its transcript/persistence,
//! event ring buffer for gapless WebSocket reconnect, and pending approval/elicitation replies.

use std::collections::{HashMap, VecDeque};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use tokio::sync::{broadcast, mpsc, oneshot};

use harness_agent::agent::{AgentEvent, AgentHandle, ApprovalDecision, CancelToken, ExecutionMode};
use harness_agent::config::ReasoningEffort;
use harness_agent::image::ImageAttachment;
use harness_agent::mcp::types::ElicitReply;
use harness_agent::mcp::McpManager;
use harness_agent::session::{Session, SessionStore, TranscriptItem};
use harness_agent::tasks::TaskStore;

use crate::notify::{NotificationPayload, NotifierHandle};
use crate::protocol::{
    ModelInfoDto, PendingApprovalDto, PendingElicitationDto, ServerEnvelope, ServerEvent,
    SessionDetailDto, SessionStatus, SessionSummaryDto, UpdateSessionRequest,
};
use crate::sleep_guard::{SleepGuard, SleepLease};

const EVENT_HISTORY_CAP: usize = 512;
const BROADCAST_CAP: usize = 256;

pub struct SessionActorInit {
    pub handle: AgentHandle,
    pub events_rx: mpsc::UnboundedReceiver<AgentEvent>,
    pub session: Session,
    pub provider_name: Option<String>,
    pub base_url: String,
    pub mode: ExecutionMode,
    pub session_store: Option<SessionStore>,
    pub mcp: Arc<McpManager>,
    pub compact_message_count: usize,
    pub notifier: NotifierHandle,
    pub sleep_guard: SleepGuard,
}

struct PendingApprovalEntry {
    dto: PendingApprovalDto,
    reply: oneshot::Sender<ApprovalDecision>,
}

struct PendingElicitationEntry {
    dto: PendingElicitationDto,
    reply: oneshot::Sender<ElicitReply>,
}

pub enum SubscriptionReplay {
    Events {
        backlog: Vec<ServerEnvelope>,
        rx: broadcast::Receiver<ServerEnvelope>,
    },
    ResyncRequired {
        latest_seq: u64,
        rx: broadcast::Receiver<ServerEnvelope>,
    },
}

enum SessionCommand {
    GetSummary {
        reply: oneshot::Sender<SessionSummaryDto>,
    },
    GetDetail {
        reply: oneshot::Sender<SessionDetailDto>,
    },
    Subscribe {
        since_seq: Option<u64>,
        reply: oneshot::Sender<SubscriptionReplay>,
    },
    SubmitTurn {
        input: String,
        images: Vec<ImageAttachment>,
        reply: oneshot::Sender<Result<()>>,
    },
    StartGoal {
        objective: String,
        images: Vec<ImageAttachment>,
        verify_code: Option<String>,
        max_iterations: Option<usize>,
        reply: oneshot::Sender<Result<()>>,
    },
    Cancel {
        reply: oneshot::Sender<bool>,
    },
    Compact {
        reply: oneshot::Sender<bool>,
    },
    Update {
        req: UpdateSessionRequest,
        reply: oneshot::Sender<Result<SessionDetailDto>>,
    },
    ReplyApproval {
        request_id: String,
        decision: ApprovalDecision,
        reply: oneshot::Sender<Result<()>>,
    },
    ReplyElicitation {
        request_id: String,
        elicit_reply: ElicitReply,
        reply: oneshot::Sender<Result<()>>,
    },
    ListModels {
        reply: oneshot::Sender<Result<Vec<ModelInfoDto>>>,
    },
    ListModelsForEndpoint {
        base_url: String,
        api_key: Option<String>,
        reply: oneshot::Sender<Result<Vec<ModelInfoDto>>>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

#[derive(Clone)]
pub struct SessionActorHandle {
    id: String,
    cmd_tx: mpsc::UnboundedSender<SessionCommand>,
}

impl SessionActorHandle {
    pub fn spawn(init: SessionActorInit) -> Self {
        let id = init.session.id.clone();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        tokio::spawn(run_session_actor(init, cmd_rx));
        Self { id, cmd_tx }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub async fn summary(&self) -> Result<SessionSummaryDto> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SessionCommand::GetSummary { reply })
            .map_err(|_| anyhow!("session actor closed"))?;
        rx.await.map_err(|_| anyhow!("session actor dropped reply"))
    }

    pub async fn detail(&self) -> Result<SessionDetailDto> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SessionCommand::GetDetail { reply })
            .map_err(|_| anyhow!("session actor closed"))?;
        rx.await.map_err(|_| anyhow!("session actor dropped reply"))
    }

    pub async fn subscribe(&self, since_seq: Option<u64>) -> Result<SubscriptionReplay> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SessionCommand::Subscribe { since_seq, reply })
            .map_err(|_| anyhow!("session actor closed"))?;
        rx.await.map_err(|_| anyhow!("session actor dropped reply"))
    }

    pub async fn submit_turn(&self, input: String, images: Vec<ImageAttachment>) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SessionCommand::SubmitTurn {
                input,
                images,
                reply,
            })
            .map_err(|_| anyhow!("session actor closed"))?;
        rx.await
            .map_err(|_| anyhow!("session actor dropped reply"))?
    }

    pub async fn start_goal(
        &self,
        objective: String,
        images: Vec<ImageAttachment>,
        verify_code: Option<String>,
        max_iterations: Option<usize>,
    ) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SessionCommand::StartGoal {
                objective,
                images,
                verify_code,
                max_iterations,
                reply,
            })
            .map_err(|_| anyhow!("session actor closed"))?;
        rx.await
            .map_err(|_| anyhow!("session actor dropped reply"))?
    }

    pub async fn cancel(&self) -> Result<bool> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SessionCommand::Cancel { reply })
            .map_err(|_| anyhow!("session actor closed"))?;
        rx.await.map_err(|_| anyhow!("session actor dropped reply"))
    }

    pub async fn compact(&self) -> Result<bool> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SessionCommand::Compact { reply })
            .map_err(|_| anyhow!("session actor closed"))?;
        rx.await.map_err(|_| anyhow!("session actor dropped reply"))
    }

    pub async fn update(&self, req: UpdateSessionRequest) -> Result<SessionDetailDto> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SessionCommand::Update { req, reply })
            .map_err(|_| anyhow!("session actor closed"))?;
        rx.await
            .map_err(|_| anyhow!("session actor dropped reply"))?
    }

    pub async fn reply_approval(
        &self,
        request_id: String,
        decision: ApprovalDecision,
    ) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SessionCommand::ReplyApproval {
                request_id,
                decision,
                reply,
            })
            .map_err(|_| anyhow!("session actor closed"))?;
        rx.await
            .map_err(|_| anyhow!("session actor dropped reply"))?
    }

    pub async fn reply_elicitation(
        &self,
        request_id: String,
        elicit_reply: ElicitReply,
    ) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SessionCommand::ReplyElicitation {
                request_id,
                elicit_reply,
                reply,
            })
            .map_err(|_| anyhow!("session actor closed"))?;
        rx.await
            .map_err(|_| anyhow!("session actor dropped reply"))?
    }

    pub async fn list_models(&self) -> Result<Vec<ModelInfoDto>> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SessionCommand::ListModels { reply })
            .map_err(|_| anyhow!("session actor closed"))?;
        rx.await
            .map_err(|_| anyhow!("session actor dropped reply"))?
    }

    pub async fn list_models_for_endpoint(
        &self,
        base_url: String,
        api_key: Option<String>,
    ) -> Result<Vec<ModelInfoDto>> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SessionCommand::ListModelsForEndpoint {
                base_url,
                api_key,
                reply,
            })
            .map_err(|_| anyhow!("session actor closed"))?;
        rx.await
            .map_err(|_| anyhow!("session actor dropped reply"))?
    }

    pub async fn shutdown(&self) {
        let (reply, rx) = oneshot::channel();
        if self.cmd_tx.send(SessionCommand::Shutdown { reply }).is_ok() {
            let _ = rx.await;
        }
    }
}

struct SessionState {
    handle: AgentHandle,
    session: Session,
    provider_name: Option<String>,
    base_url: String,
    mode: ExecutionMode,
    status: SessionStatus,
    session_store: Option<SessionStore>,
    mcp: Arc<McpManager>,
    compact_message_count: usize,
    active_cancel: Option<CancelToken>,
    sleep_lease: Option<SleepLease>,
    sleep_guard: SleepGuard,
    notifier: NotifierHandle,
    streaming_content: String,
    streaming_reasoning: String,
    pending_approvals: HashMap<String, PendingApprovalEntry>,
    pending_elicitations: HashMap<String, PendingElicitationEntry>,
    next_req_id: u64,
    next_seq: u64,
    history: VecDeque<ServerEnvelope>,
    broadcast_tx: broadcast::Sender<ServerEnvelope>,
}

impl SessionState {
    fn emit(&mut self, event: ServerEvent) {
        self.next_seq = self.next_seq.saturating_add(1);
        let env = ServerEnvelope {
            seq: self.next_seq,
            ts_ms: unix_now_ms(),
            event,
        };
        if self.history.len() >= EVENT_HISTORY_CAP {
            self.history.pop_front();
        }
        self.history.push_back(env.clone());
        let _ = self.broadcast_tx.send(env);
    }

    fn set_status(&mut self, status: SessionStatus) {
        if self.status != status {
            self.status = status;
            if status == SessionStatus::Idle {
                self.sleep_lease = None;
            } else if self.sleep_lease.is_none() {
                self.sleep_lease = Some(self.sleep_guard.acquire());
            }
            self.emit(ServerEvent::StatusChanged { status });
        }
    }

    fn push_transcript(&mut self, item: TranscriptItem) {
        self.session.transcript.push(item);
        self.session.transcript_timestamps.push(unix_now());
        self.session.updated_at = unix_now();
    }

    fn flush_streaming(&mut self) {
        if !self.streaming_reasoning.is_empty() {
            let text = std::mem::take(&mut self.streaming_reasoning);
            self.push_transcript(TranscriptItem::Reasoning {
                text,
                duration_ms: None,
            });
        }
        if !self.streaming_content.is_empty() {
            let text = std::mem::take(&mut self.streaming_content);
            self.push_transcript(TranscriptItem::Assistant(text));
        }
    }

    fn persist(&mut self) {
        let snap = self.handle.snapshot();
        self.session.model = snap.model;
        self.session.sync_from_log(&snap.log);
        self.session.session_cost = snap.session_cost;
        self.session.updated_at = unix_now();
        if let Some(store) = &self.session_store {
            let _ = store.save(&mut self.session);
        }
    }

    fn next_request_id(&mut self, prefix: &str) -> String {
        self.next_req_id = self.next_req_id.saturating_add(1);
        format!("{prefix}-{}", self.next_req_id)
    }

    fn summary(&self) -> SessionSummaryDto {
        SessionSummaryDto {
            id: self.session.id.clone(),
            title: self.session.title.clone(),
            updated_at: self.session.updated_at,
            model: self.session.model.clone(),
            workdir: self.session.workdir.clone(),
            message_count: self.session.transcript.len(),
            total_tokens: self.session.usage.total_tokens,
            is_live: true,
            status: self.status,
            pending_approvals: self.pending_approvals.len() + self.pending_elicitations.len(),
        }
    }

    fn detail(&self) -> SessionDetailDto {
        let snap = self.handle.snapshot();
        SessionDetailDto {
            id: self.session.id.clone(),
            title: self.session.title.clone(),
            created_at: self.session.created_at,
            updated_at: self.session.updated_at,
            provider: self.provider_name.clone(),
            base_url: self.base_url.clone(),
            model: snap.model,
            workdir: snap.workdir,
            mode: self.mode,
            status: self.status,
            reasoning_effort: snap.reasoning_effort,
            supported_reasoning_efforts: snap.supported_reasoning_efforts,
            context_tokens: snap.context_tokens,
            context_window: snap.budgets.context_window,
            compact_tokens: snap.budgets.compact_tokens,
            session_cost: snap.session_cost,
            usage: self.session.usage.clone(),
            transcript: self.session.transcript.clone(),
            transcript_timestamps: self.session.transcript_timestamps.clone(),
            tasks: snap.tasks,
            decisions: snap.decisions.entries().to_vec(),
            pending_approvals: self
                .pending_approvals
                .values()
                .map(|p| p.dto.clone())
                .collect(),
            pending_elicitations: self
                .pending_elicitations
                .values()
                .map(|p| p.dto.clone())
                .collect(),
            latest_seq: self.next_seq,
        }
    }

    fn handle_agent_event(&mut self, ev: AgentEvent) {
        match ev {
            AgentEvent::Thinking => {
                self.set_status(SessionStatus::Thinking);
                self.emit(ServerEvent::Thinking);
            }
            AgentEvent::AssistantDelta(delta) => {
                self.set_status(SessionStatus::Streaming);
                self.streaming_content.push_str(&delta);
                self.emit(ServerEvent::AssistantDelta { delta });
            }
            AgentEvent::ReasoningDelta(delta) => {
                self.set_status(SessionStatus::Streaming);
                self.streaming_reasoning.push_str(&delta);
                self.emit(ServerEvent::ReasoningDelta { delta });
            }
            AgentEvent::AssistantMessageDone => {
                self.flush_streaming();
                self.emit(ServerEvent::AssistantMessageDone);
            }
            AgentEvent::AssistantMessage(text) => {
                self.push_transcript(TranscriptItem::Assistant(text.clone()));
                self.emit(ServerEvent::AssistantMessage { text });
            }
            AgentEvent::RequestApproval {
                kind,
                command,
                timeout_secs,
                warning,
                background,
                reply,
            } => {
                self.flush_streaming();
                let request_id = self.next_request_id("apr");
                let dto = PendingApprovalDto {
                    request_id: request_id.clone(),
                    kind: kind.clone(),
                    command: command.clone(),
                    timeout_secs,
                    warning: warning.clone(),
                    background,
                };
                self.pending_approvals
                    .insert(request_id.clone(), PendingApprovalEntry { dto, reply });
                self.set_status(SessionStatus::AwaitingApproval);
                self.emit(ServerEvent::ApprovalRequested {
                    request_id,
                    kind: kind.clone(),
                    command: command.clone(),
                    timeout_secs,
                    warning,
                    background,
                });
                self.notifier.send(NotificationPayload {
                    session_id: self.session.id.clone(),
                    category: "APPROVAL_REQUIRED".to_string(),
                    title: format!("Approval needed: {}", kind.display_name()),
                    body: truncate_chars(&command, 140),
                });
            }
            AgentEvent::RequestElicitation {
                server,
                tool,
                request,
                reply,
            } => {
                self.flush_streaming();
                let request_id = self.next_request_id("elicit");
                let dto = PendingElicitationDto {
                    request_id: request_id.clone(),
                    server: server.clone(),
                    tool: tool.clone(),
                    request: request.clone(),
                };
                self.pending_elicitations
                    .insert(request_id.clone(), PendingElicitationEntry { dto, reply });
                self.set_status(SessionStatus::AwaitingApproval);
                self.emit(ServerEvent::ElicitationRequested {
                    request_id,
                    server: server.clone(),
                    tool: tool.clone(),
                    request,
                });
                self.notifier.send(NotificationPayload {
                    session_id: self.session.id.clone(),
                    category: "ELICITATION_REQUIRED".to_string(),
                    title: format!("Input needed: {server}/{tool}"),
                    body: self.session.title.clone(),
                });
            }
            AgentEvent::Executing {
                kind,
                command,
                call_id,
            } => {
                self.flush_streaming();
                self.set_status(SessionStatus::Executing);
                self.emit(ServerEvent::Executing {
                    kind,
                    command,
                    call_id,
                });
            }
            AgentEvent::ToolOutputChunk { call_id, chunk } => {
                self.emit(ServerEvent::ToolOutputChunk { call_id, chunk });
            }
            AgentEvent::ToolResult {
                kind,
                command,
                call_id,
                output,
                summary,
                images,
            } => {
                self.push_transcript(TranscriptItem::ToolResult {
                    kind: kind.clone(),
                    command: command.clone(),
                    output: output.clone(),
                    summary: summary.clone(),
                    duration_ms: None,
                    images: images.clone(),
                });
                self.emit(ServerEvent::ToolResult {
                    kind,
                    command,
                    call_id,
                    output,
                    summary,
                    images,
                });
            }
            AgentEvent::ToolDeclined { kind, command } => {
                self.push_transcript(TranscriptItem::ToolDeclined {
                    kind: kind.clone(),
                    command: command.clone(),
                });
                self.emit(ServerEvent::ToolDeclined { kind, command });
            }
            AgentEvent::ToolBlockedInPlanMode {
                kind,
                command,
                reason,
            } => {
                self.push_transcript(TranscriptItem::ToolBlocked {
                    kind: kind.clone(),
                    command: command.clone(),
                    reason: reason.clone(),
                });
                self.emit(ServerEvent::ToolBlockedInPlanMode {
                    kind,
                    command,
                    reason,
                });
            }
            AgentEvent::ToolBlockedByHook { tool_name, reason } => {
                self.push_transcript(TranscriptItem::ToolBlockedByHook {
                    tool_name: tool_name.clone(),
                    reason: reason.clone(),
                });
                self.emit(ServerEvent::ToolBlockedByHook { tool_name, reason });
            }
            AgentEvent::UsageUpdated(usage) => {
                self.session.usage.prompt_tokens = self
                    .session
                    .usage
                    .prompt_tokens
                    .saturating_add(usage.prompt_tokens);
                self.session.usage.completion_tokens = self
                    .session
                    .usage
                    .completion_tokens
                    .saturating_add(usage.completion_tokens);
                self.session.usage.total_tokens = self
                    .session
                    .usage
                    .total_tokens
                    .saturating_add(usage.total_tokens);
                self.emit(ServerEvent::UsageUpdated { usage });
            }
            AgentEvent::ContextUpdated {
                budgets,
                context_tokens,
            } => {
                self.emit(ServerEvent::ContextUpdated {
                    context_tokens,
                    context_window: budgets.context_window,
                    compact_tokens: budgets.compact_tokens,
                });
            }
            AgentEvent::AutoApproveChanged(enabled) => {
                if enabled {
                    self.mode = ExecutionMode::Auto;
                }
                self.emit(ServerEvent::AutoApproveChanged { enabled });
            }
            AgentEvent::TasksUpdated(tasks) => {
                self.emit(ServerEvent::TasksUpdated { tasks });
            }
            AgentEvent::DecisionsUpdated(decisions) => {
                self.emit(ServerEvent::DecisionsUpdated {
                    entries: decisions.entries().to_vec(),
                });
            }
            AgentEvent::GoalStarted {
                objective,
                max_iterations,
            } => {
                self.set_status(SessionStatus::GoalRunning);
                self.emit(ServerEvent::GoalStarted {
                    objective,
                    max_iterations: max_iterations.map(NonZeroUsize::get),
                });
            }
            AgentEvent::GoalIteration {
                iteration,
                max_iterations,
            } => {
                self.emit(ServerEvent::GoalIteration {
                    iteration,
                    max_iterations: max_iterations.map(NonZeroUsize::get),
                });
            }
            AgentEvent::GoalCompacting => {
                self.emit(ServerEvent::GoalCompacting);
            }
            AgentEvent::ContextCompacted { before, after } => {
                self.push_transcript(TranscriptItem::Compacted { before, after });
                self.emit(ServerEvent::ContextCompacted { before, after });
            }
            AgentEvent::GoalVerifying => {
                self.emit(ServerEvent::GoalVerifying);
            }
            AgentEvent::GoalCompleted(summary) => {
                let display = harness_agent::goal::display_summary(&summary).to_string();
                self.flush_streaming();
                self.active_cancel = None;
                self.set_status(SessionStatus::Idle);
                self.persist();
                self.emit(ServerEvent::GoalCompleted {
                    summary: display.clone(),
                });
                self.notifier.send(NotificationPayload {
                    session_id: self.session.id.clone(),
                    category: "GOAL_COMPLETED".to_string(),
                    title: format!("Goal completed: {}", self.session.title),
                    body: truncate_chars(&display, 140),
                });
            }
            AgentEvent::GoalBlocked(reason) => {
                self.flush_streaming();
                self.active_cancel = None;
                self.set_status(SessionStatus::Idle);
                self.persist();
                self.emit(ServerEvent::GoalBlocked {
                    reason: reason.clone(),
                });
                self.notifier.send(NotificationPayload {
                    session_id: self.session.id.clone(),
                    category: "GOAL_BLOCKED".to_string(),
                    title: format!("Goal blocked: {}", self.session.title),
                    body: truncate_chars(&reason, 140),
                });
            }
            AgentEvent::Checkpoint {
                turn_idx,
                context_tokens,
            } => {
                self.persist();
                self.emit(ServerEvent::Checkpoint {
                    turn_idx,
                    context_tokens,
                });
            }
            AgentEvent::TurnFinished => {
                self.flush_streaming();
                self.active_cancel = None;
                self.set_status(SessionStatus::Idle);
                self.persist();
                self.emit(ServerEvent::TurnFinished);
            }
            AgentEvent::JobFinished {
                id,
                exit_code,
                command,
            } => {
                self.emit(ServerEvent::JobFinished {
                    id,
                    exit_code,
                    command,
                });
            }
            AgentEvent::Message(text) => {
                self.push_transcript(TranscriptItem::System(text.clone()));
                self.emit(ServerEvent::Message { text });
            }
            AgentEvent::Error(error) => {
                self.push_transcript(TranscriptItem::Error(error.clone()));
                self.emit(ServerEvent::Error { error });
            }
            AgentEvent::ProgressNudge { .. }
            | AgentEvent::UpgradeAvailable { .. }
            | AgentEvent::McpAuthFinished { .. }
            | AgentEvent::BackgroundTaskFinished { .. }
            | AgentEvent::UserShellDone { .. } => {}
        }
    }
}

async fn run_session_actor(
    mut init: SessionActorInit,
    mut cmd_rx: mpsc::UnboundedReceiver<SessionCommand>,
) {
    let _ = init
        .handle
        .bind_task_session(init.session.id.clone(), TaskStore::global().ok())
        .await;

    let (broadcast_tx, _) = broadcast::channel(BROADCAST_CAP);
    let mut state = SessionState {
        handle: init.handle,
        session: init.session,
        provider_name: init.provider_name,
        base_url: init.base_url,
        mode: init.mode,
        status: SessionStatus::Idle,
        session_store: init.session_store,
        mcp: init.mcp,
        compact_message_count: init.compact_message_count,
        active_cancel: None,
        sleep_lease: None,
        sleep_guard: init.sleep_guard,
        notifier: init.notifier,
        streaming_content: String::new(),
        streaming_reasoning: String::new(),
        pending_approvals: HashMap::new(),
        pending_elicitations: HashMap::new(),
        next_req_id: 0,
        next_seq: 0,
        history: VecDeque::with_capacity(EVENT_HISTORY_CAP),
        broadcast_tx,
    };

    loop {
        tokio::select! {
            maybe_ev = init.events_rx.recv() => {
                match maybe_ev {
                    Some(ev) => state.handle_agent_event(ev),
                    None => break,
                }
            }
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };
                match cmd {
                    SessionCommand::GetSummary { reply } => {
                        let _ = reply.send(state.summary());
                    }
                    SessionCommand::GetDetail { reply } => {
                        let _ = reply.send(state.detail());
                    }
                    SessionCommand::Subscribe { since_seq, reply } => {
                        let rx = state.broadcast_tx.subscribe();
                        let replay = match since_seq {
                            None => SubscriptionReplay::Events {
                                backlog: Vec::new(),
                                rx,
                            },
                            Some(seq) if seq >= state.next_seq => SubscriptionReplay::Events {
                                backlog: Vec::new(),
                                rx,
                            },
                            Some(seq) => {
                                let oldest = state.history.front().map(|e| e.seq).unwrap_or(state.next_seq);
                                if seq.saturating_add(1) < oldest {
                                    SubscriptionReplay::ResyncRequired {
                                        latest_seq: state.next_seq,
                                        rx,
                                    }
                                } else {
                                    let backlog = state
                                        .history
                                        .iter()
                                        .filter(|e| e.seq > seq)
                                        .cloned()
                                        .collect();
                                    SubscriptionReplay::Events { backlog, rx }
                                }
                            }
                        };
                        let _ = reply.send(replay);
                    }
                    SessionCommand::SubmitTurn { input, images, reply } => {
                        if state.active_cancel.is_some() {
                            let _ = reply.send(Err(anyhow!("Session already has an active turn")));
                            continue;
                        }
                        state.session.set_title_from_prompt_or_images_if_default(&input, &images);
                        if images.is_empty() {
                            state.push_transcript(TranscriptItem::User(input.clone()));
                        } else {
                            state.push_transcript(TranscriptItem::UserWithImages {
                                text: input.clone(),
                                images: images.clone(),
                            });
                        }
                        state.persist();
                        let cancel = state.handle.submit_turn(input, images);
                        state.active_cancel = Some(cancel);
                        state.set_status(SessionStatus::Thinking);
                        let _ = reply.send(Ok(()));
                    }
                    SessionCommand::StartGoal {
                        objective,
                        images,
                        verify_code,
                        max_iterations,
                        reply,
                    } => {
                        if state.active_cancel.is_some() {
                            let _ = reply.send(Err(anyhow!("Session already has an active turn or goal")));
                            continue;
                        }
                        state.session.set_title_from_prompt_or_images_if_default(&objective, &images);
                        state.push_transcript(TranscriptItem::User(format!("[Goal] {objective}")));
                        state.persist();
                        let compact_tokens = state.handle.snapshot().budgets.compact_tokens;
                        let max_iter = max_iterations.and_then(NonZeroUsize::new);
                        let (cancel, _outcome_rx) = state.handle.submit_goal(
                            objective,
                            images,
                            verify_code,
                            max_iter,
                            compact_tokens,
                            state.compact_message_count,
                        );
                        state.active_cancel = Some(cancel);
                        state.set_status(SessionStatus::GoalRunning);
                        let _ = reply.send(Ok(()));
                    }
                    SessionCommand::Cancel { reply } => {
                        let cancelled = if let Some(cancel) = state.active_cancel.as_ref() {
                            cancel.cancel();
                            true
                        } else {
                            false
                        };
                        for (_, pending) in state.pending_approvals.drain() {
                            let _ = pending.reply.send(ApprovalDecision::Decline);
                        }
                        for (_, pending) in state.pending_elicitations.drain() {
                            let _ = pending.reply.send(ElicitReply::Cancel);
                        }
                        let _ = reply.send(cancelled);
                    }
                    SessionCommand::Compact { reply } => {
                        let cancel = CancelToken::new();
                        state.active_cancel = Some(cancel.clone());
                        let ok = state.handle.compact_with_cancel(cancel).await;
                        state.active_cancel = None;
                        state.persist();
                        let _ = reply.send(ok);
                    }
                    SessionCommand::Update { req, reply } => {
                        if let Some(title) = req.title {
                            let trimmed = title.trim();
                            if !trimmed.is_empty() {
                                state.session.set_manual_title(trimmed.to_string());
                            }
                        }
                        if let Some(mode) = req.mode {
                            state.mode = mode;
                            state.handle.set_mode(mode);
                            state.emit(ServerEvent::ModeChanged { mode });
                        }
                        if let Some(provider_name) = req.provider {
                            let cfg = harness_agent::providers::ProviderStore::load_global()
                                .unwrap_or_default();
                            match cfg.resolve(&provider_name) {
                                Ok(resolved) => {
                                    let api_key = harness_agent::providers::resolve_runtime_api_key(
                                        &resolved.profile,
                                    )
                                    .ok()
                                    .flatten();
                                    let target_model = req
                                        .model
                                        .clone()
                                        .or_else(|| resolved.profile.model.clone())
                                        .unwrap_or_else(|| state.handle.snapshot().model);
                                    let base_url = resolved.profile.normalized_base_url();
                                    let _ = state
                                        .handle
                                        .set_provider_model(
                                            base_url.clone(),
                                            api_key,
                                            resolved.profile.is_mlx(),
                                            target_model,
                                        )
                                        .await;
                                    state.provider_name = Some(resolved.name);
                                    state.base_url = base_url;
                                }
                                Err(err) => {
                                    let _ = reply.send(Err(err));
                                    continue;
                                }
                            }
                        } else if let Some(model) = req.model {
                            let _ = state.handle.set_model(model).await;
                        }
                        if let Some(effort) = req.reasoning_effort {
                            let eff: Option<ReasoningEffort> = effort;
                            state.handle.set_reasoning_effort(eff).await;
                        }
                        state.persist();
                        let _ = reply.send(Ok(state.detail()));
                    }
                    SessionCommand::ReplyApproval {
                        request_id,
                        decision,
                        reply,
                    } => {
                        let Some(entry) = state.pending_approvals.remove(&request_id) else {
                            let _ = reply.send(Err(anyhow!("Approval request '{request_id}' not found")));
                            continue;
                        };
                        let _ = entry.reply.send(decision);
                        if decision == ApprovalDecision::ApproveAll {
                            state.mode = ExecutionMode::Auto;
                            state.handle.set_mode(ExecutionMode::Auto);
                        }
                        state.emit(ServerEvent::ApprovalResolved {
                            request_id,
                            decision,
                        });
                        if state.pending_approvals.is_empty() && state.pending_elicitations.is_empty() {
                            state.set_status(SessionStatus::Executing);
                        }
                        let _ = reply.send(Ok(()));
                    }
                    SessionCommand::ReplyElicitation {
                        request_id,
                        elicit_reply,
                        reply,
                    } => {
                        let Some(entry) = state.pending_elicitations.remove(&request_id) else {
                            let _ = reply.send(Err(anyhow!("Elicitation request '{request_id}' not found")));
                            continue;
                        };
                        let _ = entry.reply.send(elicit_reply);
                        state.emit(ServerEvent::ElicitationResolved { request_id });
                        if state.pending_approvals.is_empty() && state.pending_elicitations.is_empty() {
                            state.set_status(SessionStatus::Executing);
                        }
                        let _ = reply.send(Ok(()));
                    }
                    SessionCommand::ListModels { reply } => {
                        let res = state.handle.list_models().await.map(|(list, _)| {
                            list.into_iter()
                                .map(|(id, budgets)| ModelInfoDto::from_budget(id, budgets))
                                .collect()
                        });
                        let _ = reply.send(res);
                    }
                    SessionCommand::ListModelsForEndpoint {
                        base_url,
                        api_key,
                        reply,
                    } => {
                        let res = state
                            .handle
                            .list_models_for_endpoint(base_url, api_key)
                            .await
                            .map(|(list, _)| {
                                list.into_iter()
                                    .map(|(id, budgets)| ModelInfoDto::from_budget(id, budgets))
                                    .collect()
                            });
                        let _ = reply.send(res);
                    }
                    SessionCommand::Shutdown { reply } => {
                        if let Some(cancel) = state.active_cancel.take() {
                            cancel.cancel();
                        }
                        state.persist();
                        state.sleep_lease = None;
                        state.mcp.shutdown().await;
                        let _ = reply.send(());
                        break;
                    }
                }
            }
        }
    }
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let single_line: String = input
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if single_line.chars().count() <= max_chars {
        return single_line;
    }
    let mut out: String = single_line
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
