//! Versioned `/v1` wire protocol types shared between `harness-server` and mobile clients.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use harness_agent::agent::{ApprovalDecision, ExecutionMode};
use harness_agent::config::ReasoningEffort;
use harness_agent::decisions::DecisionEntry;
use harness_agent::image::ImageAttachment;
use harness_agent::llm::Usage;
use harness_agent::mcp::types::{ElicitReply, ElicitRequest};
use harness_agent::model_limits::ModelBudgets;
use harness_agent::session::TranscriptItem;
use harness_agent::tasks::TaskList;
use harness_agent::tool::{ToolOutput, ToolRoute};

pub const PROTOCOL_VERSION: &str = "v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Idle,
    Thinking,
    Streaming,
    Executing,
    AwaitingApproval,
    GoalRunning,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerEnvelope {
    pub seq: u64,
    pub ts_ms: u64,
    pub event: ServerEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    Thinking,
    AssistantDelta {
        delta: String,
    },
    ReasoningDelta {
        delta: String,
    },
    AssistantMessageDone,
    AssistantMessage {
        text: String,
    },
    ApprovalRequested {
        request_id: String,
        kind: ToolRoute,
        command: String,
        timeout_secs: u64,
        warning: Option<String>,
        background: Option<u64>,
    },
    ApprovalResolved {
        request_id: String,
        decision: ApprovalDecision,
    },
    ElicitationRequested {
        request_id: String,
        server: String,
        tool: String,
        request: ElicitRequest,
    },
    ElicitationResolved {
        request_id: String,
    },
    Executing {
        kind: ToolRoute,
        command: String,
        call_id: String,
    },
    ToolOutputChunk {
        call_id: String,
        chunk: String,
    },
    ToolResult {
        kind: ToolRoute,
        command: String,
        call_id: String,
        output: ToolOutput,
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachment>,
    },
    ToolDeclined {
        kind: ToolRoute,
        command: String,
    },
    ToolBlockedInPlanMode {
        kind: ToolRoute,
        command: String,
        reason: String,
    },
    ToolBlockedByHook {
        tool_name: String,
        reason: String,
    },
    UsageUpdated {
        usage: Usage,
    },
    ContextUpdated {
        context_tokens: u64,
        context_window: u64,
        compact_tokens: u64,
    },
    AutoApproveChanged {
        enabled: bool,
    },
    ModeChanged {
        mode: ExecutionMode,
    },
    TasksUpdated {
        tasks: TaskList,
    },
    DecisionsUpdated {
        entries: Vec<DecisionEntry>,
    },
    GoalStarted {
        objective: String,
        max_iterations: Option<usize>,
    },
    GoalIteration {
        iteration: usize,
        max_iterations: Option<usize>,
    },
    GoalCompacting,
    ContextCompacted {
        before: usize,
        after: usize,
    },
    GoalVerifying,
    GoalCompleted {
        summary: String,
    },
    GoalBlocked {
        reason: String,
    },
    Checkpoint {
        turn_idx: usize,
        context_tokens: u64,
    },
    TurnFinished,
    JobFinished {
        id: u64,
        exit_code: Option<i32>,
        command: String,
    },
    StatusChanged {
        status: SessionStatus,
    },
    Message {
        text: String,
    },
    Error {
        error: String,
    },
    ResyncRequired {
        latest_seq: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApprovalDto {
    pub request_id: String,
    pub kind: ToolRoute,
    pub command: String,
    pub timeout_secs: u64,
    pub warning: Option<String>,
    pub background: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingElicitationDto {
    pub request_id: String,
    pub server: String,
    pub tool: String,
    pub request: ElicitRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub protocol: String,
    pub hostname: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_git_repo: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspacesResponse {
    pub roots: Vec<PathBuf>,
    pub workspaces: Vec<WorkspaceEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummaryDto {
    pub id: String,
    pub title: String,
    pub updated_at: u64,
    pub model: String,
    pub workdir: PathBuf,
    pub message_count: usize,
    pub total_tokens: u64,
    pub is_live: bool,
    pub status: SessionStatus,
    pub pending_approvals: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionsListResponse {
    pub sessions: Vec<SessionSummaryDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionDetailDto {
    pub id: String,
    pub title: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub provider: Option<String>,
    pub base_url: String,
    pub model: String,
    pub workdir: PathBuf,
    pub mode: ExecutionMode,
    pub status: SessionStatus,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub supported_reasoning_efforts: Vec<Option<ReasoningEffort>>,
    pub context_tokens: u64,
    pub context_window: u64,
    pub compact_tokens: u64,
    pub session_cost: f64,
    pub usage: Usage,
    pub transcript: Vec<TranscriptItem>,
    pub transcript_timestamps: Vec<u64>,
    pub tasks: TaskList,
    pub decisions: Vec<DecisionEntry>,
    pub pending_approvals: Vec<PendingApprovalDto>,
    pub pending_elicitations: Vec<PendingElicitationDto>,
    pub latest_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSessionRequest {
    pub workdir: Option<PathBuf>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub mode: Option<ExecutionMode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateSessionRequest {
    pub title: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub mode: Option<ExecutionMode>,
    pub reasoning_effort: Option<Option<ReasoningEffort>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitTurnRequest {
    pub input: String,
    #[serde(default)]
    pub images: Vec<ImageAttachment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartGoalRequest {
    pub objective: String,
    #[serde(default)]
    pub images: Vec<ImageAttachment>,
    pub verify_code: Option<String>,
    pub max_iterations: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalReplyRequest {
    pub decision: ApprovalDecision,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElicitationReplyRequest {
    pub reply: ElicitReply,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfoDto {
    pub id: String,
    pub context_window: u64,
    pub compact_tokens: u64,
    pub max_output_bytes: usize,
}

impl ModelInfoDto {
    pub fn from_budget(id: String, budgets: ModelBudgets) -> Self {
        Self {
            id,
            context_window: budgets.context_window,
            compact_tokens: budgets.compact_tokens,
            max_output_bytes: budgets.max_output_bytes,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelsListResponse {
    pub models: Vec<ModelInfoDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderDto {
    pub name: String,
    pub base_url: String,
    pub source: String,
    pub is_mlx: bool,
    pub is_default: bool,
    pub default_model: Option<String>,
    pub has_credentials: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvidersListResponse {
    pub providers: Vec<ProviderDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterDeviceRequest {
    pub device_token: String,
    #[serde(default)]
    pub sandbox: bool,
    pub device_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionAckResponse {
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub error: String,
}
