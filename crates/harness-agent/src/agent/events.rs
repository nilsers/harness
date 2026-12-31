use std::num::NonZeroUsize;

use tokio::sync::oneshot;

use crate::image::ImageAttachment;
use crate::llm::Usage;
use crate::mcp::types::{ElicitReply, ElicitRequest};
use crate::model_limits::ModelBudgets;
use crate::tool::{ToolOutput, ToolRoute};

use super::mode::ApprovalDecision;
use super::progress;

#[derive(Debug)]
pub enum AgentEvent {
    Thinking,
    AssistantDelta(String),
    ReasoningDelta(String),
    AssistantMessageDone,
    AssistantMessage(String),
    RequestApproval {
        kind: ToolRoute,
        command: String,
        timeout_secs: u64,
        warning: Option<String>,
        background: Option<u64>,
        reply: oneshot::Sender<ApprovalDecision>,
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
        images: Vec<ImageAttachment>,
    },
    ToolDeclined {
        kind: ToolRoute,
        command: String,
    },
    RequestElicitation {
        server: String,
        tool: String,
        request: ElicitRequest,
        reply: oneshot::Sender<ElicitReply>,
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
    UsageUpdated(Usage),
    ContextUpdated {
        budgets: ModelBudgets,
        context_tokens: u64,
    },
    AutoApproveChanged(bool),
    TasksUpdated(crate::tasks::TaskList),
    DecisionsUpdated(crate::decisions::DecisionLog),
    ProgressNudge {
        reminder: progress::Reminder,
        sent: usize,
    },
    GoalStarted {
        objective: String,
        max_iterations: Option<NonZeroUsize>,
    },
    GoalIteration {
        iteration: usize,
        max_iterations: Option<NonZeroUsize>,
    },
    GoalCompacting,
    ContextCompacted {
        before: usize,
        after: usize,
    },
    GoalVerifying,
    GoalCompleted(String),
    GoalBlocked(String),
    UpgradeAvailable {
        current: String,
        latest: String,
    },
    Message(String),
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
    McpAuthFinished {
        attempt_id: u64,
        name: String,
        result: std::result::Result<usize, String>,
    },
    BackgroundTaskFinished {
        task_gen: u64,
    },
    Error(String),
    UserShellDone {
        task_gen: u64,
        command: String,
        output: ToolOutput,
        success: bool,
        duration_ms: u64,
    },
}
