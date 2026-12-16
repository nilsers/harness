pub(super) mod compaction;
mod loop_detector;
pub mod progress;
#[cfg(test)]
mod tests;
mod turn;

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

use crate::components::ComponentRegistry;
use crate::config::{
    Config, ReasoningEffort, DEFAULT_MAX_TURNS, DEFAULT_OPENAI_MODEL, GOAL_MAX_TURNS,
};
use crate::debug_log;
use crate::goal::{
    build_goal_initial_prompt, build_goal_nudge_prompt, build_post_compaction_prompt,
    build_verification_failed_prompt, parse_goal_signal, GoalOutcome, GoalSignal,
};
use crate::hooks::HookRegistry;
use crate::llm::{LlmClient, Message, Usage};
use crate::mcp::McpManager;
use crate::model_limits::{
    parse_context_limit_from_error, resolve_model_budgets, BudgetInputs, ContextWindowSource,
    ModelBudgets, MIN_CONTEXT_WINDOW,
};
use crate::tool::{tool_definitions, JobRegistry, PythonSession, ToolKind, ToolOutput, ToolRoute};
use compaction::estimate_tools_tokens;

use compaction::{CompactionMode, CompactionOutcome, CompactionPolicy};
use progress::ProgressTracker;
use turn::TurnOutcome;

const IDLE_GOAL_ROUNDS: usize = 3;
const GOAL_JOB_WAIT_SECS: u64 = 300;

/// Append progress-update guidance to the system prompt when enabled.
fn append_progress_section(system_prompt: String, enabled: bool) -> String {
    if enabled {
        format!("{system_prompt}\n\n{}", progress::PROMPT_SECTION)
    } else {
        system_prompt
    }
}

/// Parse repeated `model=tokens` compaction overrides; invalid entries are skipped
/// (logged to debug) so one bad flag value cannot abort startup.
fn parse_model_compact_overrides(entries: &[String]) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.trim();
        let Some((model, tokens)) = entry.split_once('=') else {
            debug_log::log(
                "agent.config",
                &format!("ignoring malformed --compact-tokens-model entry '{entry}'"),
            );
            continue;
        };
        let model = model.trim();
        let tokens = tokens.trim();
        if model.is_empty() {
            debug_log::log(
                "agent.config",
                &format!("ignoring --compact-tokens-model entry with empty model: '{entry}'"),
            );
            continue;
        }
        match tokens.parse::<u64>() {
            Ok(n) => out.push((model.to_string(), n)),
            Err(_) => {
                debug_log::log(
                    "agent.config",
                    &format!(
                        "ignoring --compact-tokens-model entry with non-numeric tokens: '{entry}'"
                    ),
                );
            }
        }
    }
    out
}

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
    Yolo = 3,
}

impl ExecutionMode {
    pub fn is_auto(self) -> bool {
        self == ExecutionMode::Auto
    }

    pub fn is_plan(self) -> bool {
        self == ExecutionMode::Plan
    }

    pub fn is_yolo(self) -> bool {
        self == ExecutionMode::Yolo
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
            3 => ExecutionMode::Yolo,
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

    pub fn is_yolo(&self) -> bool {
        self.get().is_yolo()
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
    },
    ToolOutputChunk(String),
    ToolResult {
        kind: ToolRoute,
        command: String,
        output: ToolOutput,
        summary: Option<String>,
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
    UsageUpdated(Usage),
    ContextUpdated {
        budgets: ModelBudgets,
        context_tokens: u64,
    },
    AutoApproveChanged(bool),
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
        name: String,
        result: std::result::Result<usize, String>,
    },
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
    pub(super) model_compact_overrides: Vec<(String, u64)>,
    pub(super) explicit_max_output_bytes: Option<usize>,
    pub(super) progress_updates: bool,
    pub(super) budgets: ModelBudgets,
    pub(super) messages: Vec<Message>,
    pub(super) system_prompt: String,
    pub(super) workdir: PathBuf,
    pub(super) components: ComponentRegistry,
    pub(super) python: PythonSession,
    pub(super) default_timeout: u64,
    pub(super) max_turns: Option<usize>,
    pub(super) compact_message_count: usize,
    pub(super) max_tokens: Option<u64>,
    pub(super) context_tokens: u64,
    pub(super) cumulative_tokens: u64,
    pub(super) stream: bool,
    pub(super) mode: SharedExecutionMode,
    pub(super) snapshot: Arc<RwLock<Arc<Vec<Message>>>>,
    pub(super) last_summary: Option<String>,
    pub(super) jobs: JobRegistry,
    pub(super) mcp: Arc<McpManager>,
    pub(super) current_tool_definitions: Vec<crate::llm::ToolDefinition>,
    pub(super) warned_tool_schema_budget: bool,
    pub(super) progress: ProgressTracker,
    pub(super) hooks: HookRegistry,
    pub(super) session_cost: f64,
    pub(super) cost_known: bool,
}

impl<C: LlmClient> Agent<C> {
    pub fn session_cost(&self) -> (f64, bool) {
        (self.session_cost, self.cost_known)
    }

    pub fn new(client: Arc<C>, config: &Config, mode: SharedExecutionMode) -> Self {
        let system_prompt =
            append_progress_section(config.resolved_system_prompt(), config.progress_updates);
        let messages = vec![Message::system(system_prompt.clone())];
        let workdir = config.resolved_workdir();
        let workdir = workdir.canonicalize().unwrap_or(workdir);
        let components = ComponentRegistry::load(&workdir);
        let model = client
            .model_name()
            .or_else(|| config.explicit_model())
            .unwrap_or_else(|| DEFAULT_OPENAI_MODEL.to_string());
        let model_compact_overrides = parse_model_compact_overrides(&config.compact_tokens_models);
        let budgets = resolve_model_budgets(BudgetInputs {
            model: &model,
            is_mlx: config.mlx,
            explicit_context_window: config.context_window,
            pref_context_window: None,
            server_context_window: client.reported_context_window(&model),
            learned_context_window: None,
            explicit_compact_tokens: config.compact_tokens,
            explicit_max_output_bytes: config.max_output_bytes,
            model_compact_overrides: &model_compact_overrides,
        });
        Self {
            client,
            model,
            is_mlx: config.mlx,
            explicit_context_window: config.context_window,
            prefs_context_windows: BTreeMap::new(),
            learned_context_windows: BTreeMap::new(),
            explicit_compact_tokens: config.compact_tokens,
            model_compact_overrides,
            explicit_max_output_bytes: config.max_output_bytes,
            progress_updates: config.progress_updates,
            budgets,
            messages,
            system_prompt,
            python: PythonSession::new(workdir.clone()),
            workdir,
            hooks: HookRegistry::load(),
            session_cost: 0.0,
            cost_known: false,
            components,
            default_timeout: config.timeout,
            max_turns: config.max_turns,
            compact_message_count: config.compact_message_count,
            max_tokens: config.max_tokens,
            context_tokens: 0,
            cumulative_tokens: 0,
            stream: config.streaming_enabled(),
            mode,
            snapshot: Arc::new(RwLock::new(Arc::new(Vec::new()))),
            last_summary: None,
            jobs: JobRegistry::new(),
            mcp: Arc::new(McpManager::empty()),
            current_tool_definitions: tool_definitions(),
            warned_tool_schema_budget: false,
            progress: ProgressTracker::new(),
        }
    }

    pub fn with_mcp_manager(mut self, mcp: Arc<McpManager>) -> Self {
        self.mcp = mcp;
        self
    }

    #[cfg(test)]
    pub async fn mcp_shutdown_for_test(&self) {
        self.mcp.shutdown().await;
    }

    pub(super) fn mcp_call_timeout(&self, route: &ToolRoute) -> u64 {
        let display = route.display_name();
        self.mcp
            .server_timeout_for(&display)
            .unwrap_or(self.default_timeout)
    }

    pub(super) fn resolve_tool_route(&self, name: &str) -> Option<ToolRoute> {
        if let Some(kind) = ToolKind::from_name(name) {
            return Some(ToolRoute::Builtin(kind));
        }
        let info = self.mcp.resolve(name)?;
        Some(ToolRoute::mcp(info.wire_name, info.server, info.tool))
    }

    pub(super) fn resolve_mcp_info(&self, route: &ToolRoute) -> Option<crate::mcp::McpToolInfo> {
        self.mcp.resolve(&route.display_name())
    }

    pub async fn all_tool_definitions(&self) -> Vec<crate::llm::ToolDefinition> {
        let mut defs = tool_definitions();
        defs.extend(self.mcp.tool_definitions().await);
        defs
    }

    pub(super) async fn refresh_tool_definitions(&mut self) -> Vec<crate::llm::ToolDefinition> {
        let defs = self.all_tool_definitions().await;
        self.current_tool_definitions = defs.clone();
        defs
    }

    /// Side-channel completion for bookkeeping requests (session titles).
    pub async fn side_channel_completion(&self, prompt: &str) -> Option<String> {
        let messages = vec![
            Message::system("You generate concise session titles. Reply with only the title."),
            Message::user(prompt),
        ];
        self.client
            .chat_completion(&messages, &[])
            .await
            .ok()?
            .choices
            .into_iter()
            .next()
            .and_then(|c| c.message.content)
    }

    pub fn messages_snapshot(&self) -> Arc<RwLock<Arc<Vec<Message>>>> {
        Arc::clone(&self.snapshot)
    }

    pub fn jobs_dir(&self) -> PathBuf {
        self.jobs.jobs_dir()
    }

    pub(super) fn refresh_snapshot(&self) {
        if let Ok(mut guard) = self.snapshot.write() {
            *guard = Arc::new(self.messages.clone());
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
            model_compact_overrides: &self.model_compact_overrides,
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
        self.last_summary = None;
        self.progress = ProgressTracker::new();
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
        self.recover_last_summary();
        self.repair_dangling_tool_calls();
        self.recompute_context_tokens();
    }

    pub(super) fn recover_last_summary(&mut self) {
        self.last_summary = self
            .messages
            .iter()
            .skip(1)
            .find(|m| m.role == "user")
            .and_then(|m| m.content.as_deref())
            .map(|c| {
                const PREFIX: &str = "Conversation summary so far:\n";
                c.strip_prefix(PREFIX).unwrap_or(c).to_string()
            });
    }

    pub(super) fn recompute_context_tokens(&mut self) {
        self.context_tokens = compaction::estimate_messages_tokens(&self.messages)
            + estimate_tools_tokens(&self.current_tool_definitions);
    }

    pub fn repair_dangling_tool_calls(&mut self) {
        let mut referenced: BTreeSet<String> = BTreeSet::new();
        for msg in &self.messages {
            if msg.role == "assistant" {
                if let Some(calls) = msg.tool_calls.as_ref() {
                    for call in calls {
                        referenced.insert(call.id.clone());
                    }
                }
            }
        }

        let kept: Vec<Message> = self
            .messages
            .iter()
            .filter(|msg| {
                if msg.role != "tool" {
                    return true;
                }
                match msg.tool_call_id.as_deref() {
                    Some(id) if !referenced.contains(id) => {
                        debug_log::log(
                            "agent.repair",
                            &format!("removed orphaned tool message id={id}"),
                        );
                        false
                    }
                    _ => true,
                }
            })
            .cloned()
            .collect();

        let mut messages = kept;
        let mut responded: BTreeSet<String> = BTreeSet::new();
        for msg in &messages {
            if msg.role == "tool" {
                if let Some(id) = msg.tool_call_id.as_deref() {
                    responded.insert(id.to_string());
                }
            }
        }

        let mut missing: Vec<String> = referenced
            .iter()
            .filter(|id| !responded.contains(*id))
            .cloned()
            .collect();
        if missing.is_empty() {
            self.messages = messages;
            return;
        }
        missing.sort();

        let mut insert_pos = 1usize;
        for (idx, msg) in messages.iter().enumerate().skip(1) {
            let is_tool_round = msg.role == "tool"
                || msg
                    .tool_calls
                    .as_ref()
                    .is_some_and(|calls| !calls.is_empty());
            if is_tool_round {
                insert_pos = idx + 1;
            }
        }
        insert_pos = insert_pos.min(messages.len());

        let mut inserts: Vec<Message> = missing
            .iter()
            .map(|id| Message::tool(id, "Execution cancelled by user."))
            .collect();
        inserts.extend(messages[insert_pos..].iter().cloned());
        messages.truncate(insert_pos);
        messages.append(&mut inserts);
        self.messages = messages;
    }

    pub async fn run_turn(&mut self, user_input: &str, events: mpsc::UnboundedSender<AgentEvent>) {
        let policy = CompactionPolicy {
            compact_tokens: self.budgets.compact_tokens,
            compact_message_count: self.compact_message_count,
        };
        if self.needs_compaction_for_incoming(policy, user_input) {
            self.compact_conversation(&events).await;
        }
        let max_turns = NonZeroUsize::new(self.max_turns.unwrap_or(DEFAULT_MAX_TURNS));
        if let TurnOutcome::Aborted(reason) = self
            .run_turn_inner(
                user_input,
                max_turns,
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
        max_iterations: Option<NonZeroUsize>,
        compact_tokens: u64,
        compact_message_count: usize,
        events: mpsc::UnboundedSender<AgentEvent>,
    ) -> GoalOutcome {
        let max_label = max_iterations
            .map(|m| m.to_string())
            .unwrap_or_else(|| "unlimited".to_string());
        debug_log::log(
            "agent.goal",
            &format!("starting goal max_iterations={max_label} objective={objective}"),
        );
        let _ = events.send(AgentEvent::GoalStarted {
            objective: objective.to_string(),
            max_iterations,
        });

        let mut prompt = build_goal_initial_prompt(objective, verify_code);
        let goal_turn_limit = NonZeroUsize::new(self.max_turns.unwrap_or(GOAL_MAX_TURNS));
        let mut idle_rounds = 0usize;
        let mut iteration = 0usize;
        loop {
            match max_iterations {
                Some(limit) if iteration >= limit.get() => break,
                _ => iteration += 1,
            }
            debug_log::log(
                "agent.goal",
                &format!(
                    "iteration {iteration}{}",
                    max_iterations.map(|m| format!("/{m}")).unwrap_or_default()
                ),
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
                    goal_turn_limit,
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
                TurnOutcome::Completed(result) => match parse_goal_signal(&result.text) {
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
                        if self.jobs.has_running() {
                            let waiting = self.jobs.active().map(|j| j.id).collect::<Vec<_>>();
                            let label = waiting
                                .iter()
                                .map(|id| id.to_string())
                                .collect::<Vec<_>>()
                                .join(", ");
                            debug_log::log(
                                "agent.goal",
                                &format!("awaiting background jobs [{label}] before nudging"),
                            );
                            self.jobs
                                .wait_all(Duration::from_secs(GOAL_JOB_WAIT_SECS))
                                .await;
                            continue;
                        }
                        if result.used_tools {
                            idle_rounds = 0;
                        } else {
                            idle_rounds += 1;
                            if idle_rounds >= IDLE_GOAL_ROUNDS {
                                let reason = format!(
                                    "Goal stalled: {idle_rounds} consecutive iterations used no tools and emitted no completion signal."
                                );
                                let _ = events.send(AgentEvent::GoalBlocked(reason.clone()));
                                let _ = events.send(AgentEvent::TurnFinished);
                                return GoalOutcome::Blocked(reason);
                            }
                        }
                        prompt = build_goal_nudge_prompt(iteration, max_iterations, objective);
                    }
                },
            }
        }

        let _ = events.send(AgentEvent::GoalBlocked(format!(
            "Reached maximum iterations ({max_label}) without completing the goal."
        )));
        let _ = events.send(AgentEvent::TurnFinished);
        GoalOutcome::MaxIterationsReached
    }
}
