pub(super) mod compaction;
mod loop_detector;
#[cfg(test)]
mod tests;
mod turn;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

use crate::components::ComponentRegistry;
use crate::config::{Config, ReasoningEffort, DEFAULT_OPENAI_MODEL};
use crate::debug_log;
use crate::goal::{
    build_goal_initial_prompt, build_goal_nudge_prompt, build_post_compaction_prompt,
    build_verification_failed_prompt, parse_goal_signal, GoalOutcome, GoalSignal,
};
use crate::llm::{LlmClient, Message, Usage};
use crate::model_limits::{
    parse_context_limit_from_error, resolve_model_budgets, BudgetInputs, ContextWindowSource,
    ModelBudgets, MIN_CONTEXT_WINDOW,
};
use crate::tool::{PythonSession, ToolKind, ToolOutput};

use compaction::{CompactionMode, CompactionOutcome, CompactionPolicy};
use turn::TurnOutcome;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSwitchOutcome {
    pub budgets: ModelBudgets,
    pub context_tokens: u64,
    pub exceeds_compact_threshold: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approve,
    Decline,
    ApproveAll,
}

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
    ToolBlockedInPlanMode {
        kind: ToolKind,
        command: String,
        reason: String,
    },
    UsageUpdated(Usage),
    ContextUpdated {
        budgets: ModelBudgets,
        context_tokens: u64,
    },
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
    UpgradeAvailable {
        current: String,
        latest: String,
    },
    Message(String),
    TurnFinished,
    Error(String),
}

pub struct Agent<C: LlmClient> {
    pub(super) client: Arc<C>,
    pub(super) model: String,
    pub(super) is_mlx: bool,
    pub(super) explicit_context_window: Option<u64>,
    pub(super) prefs_context_windows: BTreeMap<String, u64>,
    pub(super) learned_context_windows: BTreeMap<String, u64>,
    pub(super) explicit_compact_tokens: Option<u64>,
    pub(super) explicit_max_output_bytes: Option<usize>,
    pub(super) budgets: ModelBudgets,
    pub(super) messages: Vec<Message>,
    pub(super) system_prompt: String,
    pub(super) workdir: PathBuf,
    pub(super) components: ComponentRegistry,
    pub(super) python: PythonSession,
    pub(super) default_timeout: u64,
    pub(super) max_turns: usize,
    pub(super) compact_message_count: usize,
    pub(super) max_tokens: Option<u64>,
    pub(super) context_tokens: u64,
    pub(super) cumulative_tokens: u64,
    pub(super) stream: bool,
    pub(super) mode: SharedExecutionMode,
}

impl<C: LlmClient> Agent<C> {
    pub fn new(client: Arc<C>, config: &Config, mode: SharedExecutionMode) -> Self {
        let system_prompt = config.resolved_system_prompt();
        let messages = vec![Message::system(system_prompt.clone())];
        let workdir = config.resolved_workdir();
        let components = ComponentRegistry::load(&workdir);
        let model = client
            .model_name()
            .or_else(|| config.explicit_model())
            .unwrap_or_else(|| DEFAULT_OPENAI_MODEL.to_string());
        let budgets = resolve_model_budgets(BudgetInputs {
            model: &model,
            is_mlx: config.mlx,
            explicit_context_window: config.context_window,
            pref_context_window: None,
            server_context_window: client.reported_context_window(&model),
            learned_context_window: None,
            explicit_compact_tokens: config.compact_tokens,
            explicit_max_output_bytes: config.max_output_bytes,
        });
        Self {
            client,
            model,
            is_mlx: config.mlx,
            explicit_context_window: config.context_window,
            prefs_context_windows: BTreeMap::new(),
            learned_context_windows: BTreeMap::new(),
            explicit_compact_tokens: config.compact_tokens,
            explicit_max_output_bytes: config.max_output_bytes,
            budgets,
            messages,
            system_prompt,
            python: PythonSession::new(workdir.clone()),
            workdir,
            components,
            default_timeout: config.timeout,
            max_turns: config.max_turns,
            compact_message_count: config.compact_message_count,
            max_tokens: config.max_tokens,
            context_tokens: 0,
            cumulative_tokens: 0,
            stream: config.streaming_enabled(),
            mode,
        }
    }

    pub fn budgets(&self) -> ModelBudgets {
        self.budgets
    }

    pub fn context_tokens(&self) -> u64 {
        self.context_tokens
    }

    pub fn budgets_for_model(&self, model: &str) -> ModelBudgets {
        resolve_model_budgets(BudgetInputs {
            model,
            is_mlx: self.is_mlx,
            explicit_context_window: self.explicit_context_window,
            pref_context_window: self.prefs_context_windows.get(model.trim()).copied(),
            server_context_window: self.client.reported_context_window(model.trim()),
            learned_context_window: self.learned_context_windows.get(model.trim()).copied(),
            explicit_compact_tokens: self.explicit_compact_tokens,
            explicit_max_output_bytes: self.explicit_max_output_bytes,
        })
    }

    fn recompute_budgets(&mut self) -> ModelSwitchOutcome {
        self.budgets = self.budgets_for_model(&self.model);
        if self.context_tokens == 0 && self.messages.len() > 1 {
            self.context_tokens = compaction::estimate_messages_tokens(&self.messages);
        }
        let exceeds_compact_threshold = self.budgets.compact_tokens > 0
            && self.messages.len() > 2
            && self.context_tokens >= self.budgets.compact_tokens;
        ModelSwitchOutcome {
            budgets: self.budgets,
            context_tokens: self.context_tokens,
            exceeds_compact_threshold,
        }
    }

    pub fn seed_context_window_prefs(&mut self, prefs: BTreeMap<String, u64>) {
        self.prefs_context_windows = prefs;
        let _ = self.recompute_budgets();
    }

    pub fn set_model_context_pref(&mut self, tokens: Option<u64>) -> ModelSwitchOutcome {
        let key = self.model.trim().to_string();
        if !key.is_empty() {
            match tokens {
                Some(n) => {
                    self.prefs_context_windows.insert(key.clone(), n);
                    self.learned_context_windows.remove(&key);
                }
                None => {
                    self.prefs_context_windows.remove(&key);
                }
            }
        }
        self.recompute_budgets()
    }

    pub(super) fn learn_context_limit_from_error(
        &mut self,
        err: &anyhow::Error,
        measured_tokens: Option<u64>,
        events: &mpsc::UnboundedSender<AgentEvent>,
    ) {
        let err_text = format!("{err:#}");
        let candidate = match parse_context_limit_from_error(&err_text) {
            Some(limit) => Some(limit),
            None => measured_tokens
                .filter(|&t| t >= 4_096 && t < self.budgets.context_window)
                .map(|t| ((t.saturating_mul(85)) / 100).max(MIN_CONTEXT_WINDOW)),
        };

        if let Some(new_limit) = candidate {
            if new_limit < self.budgets.context_window {
                let key = self.model.trim().to_string();
                let entry = self.learned_context_windows.entry(key).or_insert(new_limit);
                if new_limit < *entry {
                    *entry = new_limit;
                }
                let prev = self.budgets.context_window;
                let _ = self.recompute_budgets();
                debug_log::log(
                    "agent.context",
                    &format!(
                        "learned smaller context window for model={} ({prev} -> {} tokens, compact_tokens={}, max_output_bytes={})",
                        self.model,
                        self.budgets.context_window,
                        self.budgets.compact_tokens,
                        self.budgets.max_output_bytes
                    ),
                );
                let _ = events.send(AgentEvent::ContextUpdated {
                    budgets: self.budgets,
                    context_tokens: self.context_tokens,
                });
            }
        }
    }

    pub fn execution_mode(&self) -> ExecutionMode {
        self.mode.get()
    }

    pub fn shared_mode(&self) -> SharedExecutionMode {
        self.mode.clone()
    }

    pub fn clear_history(&mut self) {
        self.messages = vec![Message::system(self.system_prompt.clone())];
        self.context_tokens = 0;
        self.cumulative_tokens = 0;
        self.python.reset();
    }

    pub fn set_cumulative_tokens(&mut self, total: u64) {
        self.cumulative_tokens = total;
        self.context_tokens = compaction::estimate_messages_tokens(&self.messages);
    }

    pub fn reasoning_effort(&self) -> Option<ReasoningEffort> {
        self.client.reasoning_effort()
    }

    pub fn set_reasoning_effort(&self, effort: Option<ReasoningEffort>) {
        self.client.set_reasoning_effort(effort);
    }

    pub fn set_model(&mut self, model: String) -> ModelSwitchOutcome {
        self.client.set_model(model.clone());
        self.model = model;
        self.recompute_budgets()
    }

    pub async fn list_models(&mut self) -> anyhow::Result<Vec<(String, ModelBudgets)>> {
        let ids = self.client.list_models().await?;
        let _ = self.recompute_budgets();
        let out = ids
            .into_iter()
            .map(|id| {
                let b = self.budgets_for_model(&id);
                (id, b)
            })
            .collect();
        Ok(out)
    }

    pub fn message_count(&self) -> usize {
        self.messages.len()
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn system_prompt_tokens(&self) -> u64 {
        compaction::estimate_message_tokens(&Message::system(self.system_prompt.clone()))
    }

    pub fn system_prompt_text(&self) -> &str {
        &self.system_prompt
    }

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
        self.context_tokens = compaction::estimate_messages_tokens(&self.messages);
    }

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
        let policy = CompactionPolicy {
            compact_tokens: self.budgets.compact_tokens,
            compact_message_count: self.compact_message_count,
        };
        if self.needs_compaction_for_incoming(policy, user_input) {
            self.compact_conversation(&events).await;
        }
        if let TurnOutcome::Aborted(reason) = self
            .run_turn_inner(
                user_input,
                policy,
                CompactionMode::MidTurnInteractive { user_input },
                &events,
            )
            .await
        {
            let _ = events.send(AgentEvent::Error(reason));
        }
        let _ = events.send(AgentEvent::TurnFinished);
    }

    pub async fn compact_conversation(
        &mut self,
        events: &mpsc::UnboundedSender<AgentEvent>,
    ) -> bool {
        let outcome = self
            .compact_with_mode(CompactionMode::BetweenTurns, true, events)
            .await;
        if outcome.did_compact() {
            debug_log::log(
                "agent.compact",
                &format!("compacted conversation -> {} messages", self.messages.len()),
            );
            true
        } else {
            false
        }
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

            let effective_compact_tokens = if compact_tokens > 0
                && self.budgets.source == ContextWindowSource::RuntimeLearned
            {
                compact_tokens.min(self.budgets.compact_tokens)
            } else {
                compact_tokens
            };
            let goal_policy = CompactionPolicy {
                compact_tokens: effective_compact_tokens,
                compact_message_count,
            };
            if self.needs_compaction_for_incoming(goal_policy, &prompt) {
                let _ = events.send(AgentEvent::GoalCompacting);
                if let CompactionOutcome::Compacted { summary } = self
                    .compact_with_mode(
                        CompactionMode::GoalBetweenIterations { objective },
                        true,
                        &events,
                    )
                    .await
                {
                    prompt = build_post_compaction_prompt(objective, &summary, verify_code);
                }
            }

            match self
                .run_turn_inner(
                    &prompt,
                    goal_policy,
                    CompactionMode::GoalMidTurn {
                        objective,
                        verify_code,
                    },
                    &events,
                )
                .await
            {
                TurnOutcome::Aborted(reason) => {
                    let _ = events.send(AgentEvent::TurnFinished);
                    return GoalOutcome::Blocked(reason);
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
                                .execute(code, self.default_timeout, self.budgets.max_output_bytes)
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
