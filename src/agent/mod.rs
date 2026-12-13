#[allow(dead_code)]
pub(super) mod compaction;
mod loop_detector;
mod turn;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

use crate::components::ComponentRegistry;
use crate::config::{Config, ReasoningEffort};
use crate::debug_log;
use crate::goal::{
    build_compaction_prompt, build_goal_initial_prompt, build_goal_nudge_prompt,
    build_post_compaction_prompt, build_verification_failed_prompt, parse_goal_signal, GoalOutcome,
    GoalSignal,
};
use crate::llm::{LlmClient, Message, Usage};
use crate::tool::{PythonSession, ToolKind, ToolOutput};

use turn::TurnOutcome;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approve,
    Decline,
    ApproveAll,
}

/// Execution mode for the agent (mutually exclusive — illegal combinations are unrepresentable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExecutionMode {
    Auto = 0,
    Confirm = 1,
    Plan = 2,
}

impl ExecutionMode {
    pub fn is_auto(self) -> bool {
        self == ExecutionMode::Auto
    }

    pub fn is_plan(self) -> bool {
        self == ExecutionMode::Plan
    }
}

/// Shared execution mode backed by an atomic u8, usable across threads.
#[derive(Debug, Clone)]
pub struct SharedExecutionMode(Arc<AtomicU8>);

impl SharedExecutionMode {
    pub fn new(mode: ExecutionMode) -> Self {
        Self(Arc::new(AtomicU8::new(mode as u8)))
    }

    pub fn get(&self) -> ExecutionMode {
        match self.0.load(Ordering::Relaxed) {
            0 => ExecutionMode::Auto,
            1 => ExecutionMode::Confirm,
            2 => ExecutionMode::Plan,
            _ => ExecutionMode::Auto,
        }
    }

    pub fn set(&self, mode: ExecutionMode) {
        self.0.store(mode as u8, Ordering::Relaxed);
    }

    pub fn is_plan(&self) -> bool {
        self.get().is_plan()
    }

    pub fn is_auto(&self) -> bool {
        self.get().is_auto()
    }
}

#[derive(Debug)]
pub enum AgentEvent {
    Thinking,
    AssistantDelta(String),
    ReasoningDelta(String),
    AssistantMessageDone,
    AssistantMessage(String),
    RequestApproval {
        kind: ToolKind,
        command: String,
        timeout_secs: u64,
        warning: Option<String>,
        reply: oneshot::Sender<ApprovalDecision>,
    },
    Executing {
        kind: ToolKind,
        command: String,
    },
    ToolOutputChunk(String),
    ToolResult {
        kind: ToolKind,
        command: String,
        output: ToolOutput,
        summary: Option<String>,
    },
    ToolDeclined {
        kind: ToolKind,
        command: String,
    },
    /// A tool call was blocked in Plan Mode (read-only).
    ToolBlockedInPlanMode {
        kind: ToolKind,
        command: String,
        reason: String,
    },
    UsageUpdated(Usage),
    AutoApproveChanged(bool),
    GoalStarted {
        objective: String,
        max_iterations: usize,
    },
    GoalIteration {
        iteration: usize,
        max_iterations: usize,
    },
    GoalCompacting,
    ContextCompacted {
        before: usize,
        after: usize,
    },
    GoalVerifying,
    GoalCompleted(String),
    GoalBlocked(String),
    TurnFinished,
    Error(String),
}

pub struct Agent<C: LlmClient> {
    pub(super) client: Arc<C>,
    pub(super) messages: Vec<Message>,
    pub(super) system_prompt: String,
    pub(super) workdir: PathBuf,
    pub(super) components: ComponentRegistry,
    pub(super) python: PythonSession,
    pub(super) default_timeout: u64,
    pub(super) max_turns: usize,
    pub(super) max_output_bytes: usize,
    pub(super) compact_tokens: u64,
    pub(super) compact_message_count: usize,
    pub(super) max_tokens: Option<u64>,
    pub(super) cumulative_tokens: u64,
    pub(super) stream: bool,
    pub(super) mode: SharedExecutionMode,
    /// Pre-plan mode (Auto or Confirm) — restored when exiting Plan Mode.
    pre_plan_mode: ExecutionMode,
}

impl<C: LlmClient> Agent<C> {
    pub fn new(client: Arc<C>, config: &Config, mode: SharedExecutionMode) -> Self {
        let system_prompt = config.resolved_system_prompt();
        let messages = vec![Message::system(system_prompt.clone())];
        let workdir = config.resolved_workdir();
        let components = ComponentRegistry::load(&workdir);
        let pre_plan_mode = mode.get();
        Self {
            client,
            messages,
            system_prompt,
            python: PythonSession::new(workdir.clone()),
            workdir,
            components,
            default_timeout: config.timeout,
            max_turns: config.max_turns,
            max_output_bytes: config.max_output_bytes,
            compact_tokens: config.compact_tokens,
            compact_message_count: config.compact_message_count,
            max_tokens: config.max_tokens,
            cumulative_tokens: 0,
            stream: config.streaming_enabled(),
            mode,
            pre_plan_mode,
        }
    }

    /// Enters Plan Mode, saving the current mode as `pre_plan_mode`.
    pub fn enter_plan_mode(&mut self) {
        if !self.mode.is_plan() {
            self.pre_plan_mode = self.mode.get();
        }
        self.mode.set(ExecutionMode::Plan);
    }

    /// Exits Plan Mode, restoring the saved `pre_plan_mode`.
    /// Returns the restored mode.
    pub fn exit_plan_mode(&mut self) -> ExecutionMode {
        let restored = self.pre_plan_mode;
        self.mode.set(restored);
        restored
    }

    /// Returns the current execution mode.
    pub fn execution_mode(&self) -> ExecutionMode {
        self.mode.get()
    }

    pub fn clear_history(&mut self) {
        self.messages = vec![Message::system(self.system_prompt.clone())];
        self.cumulative_tokens = 0;
        self.python.reset();
        self.compact_tokens = 96_000;
        self.compact_message_count = 0;
    }

    /// Checks whether the conversation needs compaction based on token budget or message count.
    fn needs_compaction(&self) -> bool {
        // Token-based compaction (primary, always on by default at 32K)
        let token_triggered =
            self.compact_tokens > 0 && self.cumulative_tokens >= self.compact_tokens;
        // Message count fallback (only when token budget is disabled via 0)
        let message_triggered = self.compact_tokens == 0
            && self.compact_message_count > 0
            && self.messages.len() >= self.compact_message_count;
        token_triggered || message_triggered
    }

    /// Version of `needs_compaction` that accepts runtime compact thresholds (used by goal mode).
    fn needs_compaction_helper(&self, compact_tokens: u64, compact_message_count: usize) -> bool {
        // Token-based compaction (primary, always on by default at 32K)
        let token_triggered = compact_tokens > 0 && self.cumulative_tokens >= compact_tokens;
        // Message count fallback (only when token budget is disabled via 0)
        let message_triggered = compact_tokens == 0
            && compact_message_count > 0
            && self.messages.len() >= compact_message_count;
        token_triggered || message_triggered
    }

    pub fn set_cumulative_tokens(&mut self, total: u64) {
        self.cumulative_tokens = total;
    }

    pub fn reasoning_effort(&self) -> Option<ReasoningEffort> {
        self.client.reasoning_effort()
    }

    pub fn set_reasoning_effort(&self, effort: Option<ReasoningEffort>) {
        self.client.set_reasoning_effort(effort);
    }

    pub fn set_model(&self, model: String) {
        self.client.set_model(model);
    }

    pub async fn list_models(&self) -> anyhow::Result<Vec<String>> {
        self.client.list_models().await
    }

    pub fn message_count(&self) -> usize {
        self.messages.len()
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Returns the estimated token count for the system prompt (base + AGENTS.md).
    pub fn system_prompt_tokens(&self) -> u64 {
        compaction::estimate_message_tokens(&Message::system(self.system_prompt.clone()))
    }

    /// Returns the raw system prompt text (base + AGENTS.md).
    pub fn system_prompt_text(&self) -> &str {
        &self.system_prompt
    }

    /// Restores saved conversation messages, ensuring a system prompt is present and
    /// repairing any dangling `tool_calls` so the restored history is API-valid.
    pub fn load_messages(&mut self, messages: Vec<Message>) {
        self.python.reset();
        if messages.is_empty() {
            self.clear_history();
            return;
        }
        self.messages = messages;
        if self.messages.first().map(|m| m.role.as_str()) != Some("system") {
            self.messages
                .insert(0, Message::system(self.system_prompt.clone()));
        }
        self.repair_dangling_tool_calls();
    }

    /// If a previous turn was cancelled mid-tool-call, ensure every assistant `tool_call`
    /// has a matching `tool` response so OpenAI-compatible APIs accept the next request.
    pub fn repair_dangling_tool_calls(&mut self) {
        let missing_ids: Vec<String> = match self.messages.last() {
            Some(last) if last.role == "assistant" => last
                .tool_calls
                .as_ref()
                .map(|calls| calls.iter().map(|c| c.id.clone()).collect())
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        for id in missing_ids {
            self.messages
                .push(Message::tool(id, "Execution cancelled by user."));
        }
    }

    pub async fn run_turn(&mut self, user_input: &str, events: mpsc::UnboundedSender<AgentEvent>) {
        if self.needs_compaction() {
            self.compact_conversation(&events).await;
        }
        let _ = self.run_turn_inner(user_input, &events).await;
        let _ = events.send(AgentEvent::TurnFinished);
    }

    /// Summarizes older interactive conversation messages to keep context within limits.
    pub async fn compact_conversation(
        &mut self,
        events: &mpsc::UnboundedSender<AgentEvent>,
    ) -> bool {
        if self.messages.len() <= 2 {
            return false;
        }
        self.repair_dangling_tool_calls();
        let before = self.messages.len();
        let mut summary_messages = self.messages.clone();
        summary_messages.push(Message::user(
            "Summarize the conversation so far concisely (key decisions, files touched, current state, and open items) so we can continue seamlessly.",
        ));

        if let Ok(resp) = self.client.chat_completion(&summary_messages, &[]).await {
            if let Some(usage) = resp.usage {
                self.cumulative_tokens = self.cumulative_tokens.saturating_add(usage.total_tokens);
                let _ = events.send(AgentEvent::UsageUpdated(usage));
            }
            if let Some(summary) = resp
                .choices
                .into_iter()
                .next()
                .and_then(|c| c.message.content)
                .filter(|s| !s.trim().is_empty())
            {
                self.messages = vec![
                    Message::system(self.system_prompt.clone()),
                    Message::user(format!("Conversation summary so far:\n{summary}")),
                ];
                let after = self.messages.len();
                debug_log::log(
                    "agent.compact",
                    &format!("compacted conversation {before} -> {after} messages"),
                );
                let _ = events.send(AgentEvent::ContextCompacted { before, after });
                return true;
            }
        }
        false
    }

    pub async fn run_goal(
        &mut self,
        objective: &str,
        verify_code: Option<&str>,
        max_iterations: usize,
        compact_tokens: u64,
        compact_message_count: usize,
        events: mpsc::UnboundedSender<AgentEvent>,
    ) -> GoalOutcome {
        debug_log::log(
            "agent.goal",
            &format!("starting goal max_iterations={max_iterations} objective={objective}"),
        );
        let _ = events.send(AgentEvent::GoalStarted {
            objective: objective.to_string(),
            max_iterations,
        });

        let mut prompt = build_goal_initial_prompt(objective, verify_code);

        for iteration in 1..=max_iterations {
            debug_log::log(
                "agent.goal",
                &format!("iteration {iteration}/{max_iterations}"),
            );
            let _ = events.send(AgentEvent::GoalIteration {
                iteration,
                max_iterations,
            });

            if self.needs_compaction_helper(compact_tokens, compact_message_count) {
                let _ = events.send(AgentEvent::GoalCompacting);
                self.repair_dangling_tool_calls();
                let before = self.messages.len();
                let mut summary_messages = self.messages.clone();
                summary_messages.push(Message::user(build_compaction_prompt(objective)));
                if let Ok(resp) = self.client.chat_completion(&summary_messages, &[]).await {
                    if let Some(usage) = resp.usage {
                        self.cumulative_tokens =
                            self.cumulative_tokens.saturating_add(usage.total_tokens);
                        let _ = events.send(AgentEvent::UsageUpdated(usage));
                    }
                    if let Some(summary) = resp
                        .choices
                        .into_iter()
                        .next()
                        .and_then(|c| c.message.content)
                        .filter(|s| !s.trim().is_empty())
                    {
                        self.messages = vec![Message::system(self.system_prompt.clone())];
                        let after = self.messages.len();
                        let _ = events.send(AgentEvent::ContextCompacted { before, after });
                        prompt = build_post_compaction_prompt(objective, &summary, verify_code);
                    }
                }
            }

            match self.run_turn_inner(&prompt, &events).await {
                TurnOutcome::Aborted => {
                    let _ = events.send(AgentEvent::TurnFinished);
                    return GoalOutcome::Blocked("Goal execution aborted.".to_string());
                }
                TurnOutcome::DoomLoop(reason) => {
                    let _ = events.send(AgentEvent::GoalBlocked(reason.clone()));
                    let _ = events.send(AgentEvent::TurnFinished);
                    return GoalOutcome::Blocked(reason);
                }
                TurnOutcome::Completed(text) => match parse_goal_signal(&text) {
                    Some(GoalSignal::Complete(summary)) => {
                        if let Some(code) = verify_code {
                            let _ = events.send(AgentEvent::GoalVerifying);
                            let verify_out = match self
                                .python
                                .execute(code, self.default_timeout, self.max_output_bytes)
                                .await
                            {
                                Ok(out) => out,
                                Err(err) => ToolOutput {
                                    exit_code: None,
                                    timed_out: false,
                                    stdout: String::new(),
                                    stderr: format!("Verification error: {err:#}"),
                                },
                            };
                            if verify_out.exit_code == Some(0) && !verify_out.timed_out {
                                let _ = events.send(AgentEvent::GoalCompleted(summary.clone()));
                                let _ = events.send(AgentEvent::TurnFinished);
                                return GoalOutcome::Completed(summary);
                            }
                            prompt = build_verification_failed_prompt(&verify_out);
                        } else {
                            let _ = events.send(AgentEvent::GoalCompleted(summary.clone()));
                            let _ = events.send(AgentEvent::TurnFinished);
                            return GoalOutcome::Completed(summary);
                        }
                    }
                    Some(GoalSignal::Blocked(reason)) => {
                        let _ = events.send(AgentEvent::GoalBlocked(reason.clone()));
                        let _ = events.send(AgentEvent::TurnFinished);
                        return GoalOutcome::Blocked(reason);
                    }
                    None => {
                        prompt = build_goal_nudge_prompt(iteration, max_iterations, objective);
                    }
                },
            }
        }

        let _ = events.send(AgentEvent::GoalBlocked(format!(
            "Reached maximum iterations ({max_iterations}) without completing the goal."
        )));
        let _ = events.send(AgentEvent::TurnFinished);
        GoalOutcome::MaxIterationsReached
    }
}
