use crate::debug_log;
pub(super) mod actor;
pub(super) mod compaction;
mod events;
mod goal;
mod ipc_host;
mod loop_detector;
mod mode;
mod pairing;
pub mod progress;
#[cfg(test)]
mod tests;
mod tools;
mod turn;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tokio::sync::{mpsc, watch};

use crate::components::ComponentRegistry;
use crate::config::prompt::append_tasks_section;
use crate::config::{Config, ReasoningEffort, DEFAULT_OPENAI_MODEL};
use crate::domain_log::{OpenAiProjectionCache, SessionLog};
use crate::hooks::HookRegistry;
use crate::image::AttachmentStore;
use crate::llm::{LlmClient, Message};
use crate::mcp::McpManager;
use crate::model_limits::{
    parse_context_limit_from_error, resolve_model_budgets, BudgetInputs, ModelBudgets,
    MIN_CONTEXT_WINDOW,
};
use crate::skills::SkillRegistry;
use crate::tasks::{FileStamp, TaskList, TaskStore};
use crate::tool::{
    tasks_tool_definition, tool_definitions_for, JobRegistry, PythonSession, ToolKind, ToolRoute,
    TASKS_TOOL_NAME,
};
use compaction::{estimate_tools_tokens, CompactionMode};
use ipc_host::{AgentHostHandler, HostHandlerInit, HostTaskSync};
use progress::ProgressTracker;

pub use actor::{AgentHandle, AgentSnapshot, CancelToken};
pub use events::AgentEvent;
pub use goal::{collect_trail_entries, run_goal, run_goal_with_images, GoalInput};
pub use mode::{ApprovalDecision, ExecutionMode, ModelSwitchOutcome};
pub use turn::{run_turn, run_turn_with_images};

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
    pub(super) tasks_enabled: bool,
    pub(super) budgets: ModelBudgets,
    pub(super) log: SessionLog,
    pub(super) wire_cache: OpenAiProjectionCache,
    pub(super) messages: Vec<Message>,
    pub(super) configured_system_prompt: String,
    pub(super) mcp_resources_context: String,
    pub(super) mcp_prompts_context: String,
    pub(super) system_prompt: String,
    pub(super) workdir: PathBuf,
    pub(super) components: ComponentRegistry,
    pub(super) python: PythonSession,
    pub(super) default_timeout: u64,
    pub(super) max_turns: Option<usize>,
    pub(super) compact_message_count: usize,
    pub(super) max_tokens: Option<u64>,
    pub(super) context_tokens: u64,
    pub(super) context_tokens_stale: bool,
    pub(super) context_tokens_anchored: bool,
    pub(super) pending_ephemeral_nudge: Option<&'static str>,
    pub(super) cumulative_tokens: u64,
    pub(super) stream: bool,
    pub(super) mode_tx: watch::Sender<ExecutionMode>,
    pub(super) mode_rx: watch::Receiver<ExecutionMode>,
    pub(super) snapshot_tx: Option<watch::Sender<AgentSnapshot>>,
    pub(super) cancel: CancelToken,
    pub(super) last_summary: Option<String>,
    pub(super) jobs: JobRegistry,
    pub(super) skills: Arc<SkillRegistry>,
    pub(super) mcp: Arc<McpManager>,
    pub(super) eager_mcp: bool,
    pub(super) consolidate_tools: bool,
    pub(super) explicit_scip_index: Option<PathBuf>,
    host_tasks_sync: Arc<tokio::sync::Mutex<HostTaskSync>>,
    host_active_events: Arc<RwLock<Option<mpsc::UnboundedSender<AgentEvent>>>>,
    pub(super) current_tool_definitions: Vec<crate::llm::ToolDefinition>,
    pub(super) warned_tool_schema_budget: bool,
    pub(super) progress: ProgressTracker,
    pub(super) hooks: HookRegistry,
    pub(super) session_cost: f64,
    pub(super) cost_known: bool,
    pub(super) tasks: TaskList,
    pub(super) task_store: Option<TaskStore>,
    pub(super) task_session_id: Option<String>,
    pub(super) task_file_stamp: Option<FileStamp>,
    pub(super) attachment_store: Option<AttachmentStore>,
}

impl<C: LlmClient> Agent<C> {
    pub fn session_cost(&self) -> (f64, bool) {
        (self.session_cost, self.cost_known)
    }

    pub fn new(client: Arc<C>, config: &Config, mode: ExecutionMode) -> Self {
        let workdir = config.resolved_workdir();
        let skills = Arc::new(SkillRegistry::load(&workdir));
        let configured_system_prompt = config.resolved_system_prompt();
        let tasks_enabled = !config.no_tasks;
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
        let host_tasks_sync = Arc::new(tokio::sync::Mutex::new(HostTaskSync {
            tasks: TaskList::default(),
            tasks_enabled,
            task_store: None,
            task_session_id: None,
            task_file_stamp: None,
            max_output_bytes: budgets.max_output_bytes,
            context_window: budgets.context_window,
            compact_tokens: budgets.compact_tokens,
            context_tokens: 0,
        }));
        let (mode_tx, mode_rx) = watch::channel(mode);
        let host_active_events = Arc::new(RwLock::new(None));
        let current_tool_definitions = if config.consolidate_tools {
            vec![
                crate::tool::bash_tool_definition(),
                crate::tool::execute_code_tool_definition(),
            ]
        } else {
            tool_definitions_for(tasks_enabled)
        };
        let mut agent = Self {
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
            tasks_enabled,
            budgets,
            log: SessionLog::new(),
            wire_cache: OpenAiProjectionCache::default(),
            messages: Vec::new(),
            configured_system_prompt,
            mcp_resources_context: String::new(),
            mcp_prompts_context: String::new(),
            system_prompt: String::new(),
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
            context_tokens_stale: false,
            context_tokens_anchored: false,
            pending_ephemeral_nudge: None,
            cumulative_tokens: 0,
            stream: config.streaming_enabled(),
            mode_tx,
            mode_rx,
            snapshot_tx: None,
            cancel: CancelToken::new(),
            last_summary: None,
            jobs: JobRegistry::new(),
            skills,
            mcp: Arc::new(McpManager::empty()),
            eager_mcp: config.eager_mcp,
            consolidate_tools: config.consolidate_tools,
            explicit_scip_index: std::env::var_os("HARNESS_SCIP_INDEX")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            host_tasks_sync,
            host_active_events,
            current_tool_definitions,
            warned_tool_schema_budget: false,
            progress: ProgressTracker::new(),
            tasks: TaskList::default(),
            task_store: None,
            task_session_id: None,
            task_file_stamp: None,
            attachment_store: AttachmentStore::global().ok(),
        };
        agent.refresh_python_host_bridge();
        agent.rebuild_system_prompt();
        agent
    }

    fn refresh_python_host_bridge(&mut self) {
        let handler = Arc::new(AgentHostHandler::new(HostHandlerInit {
            workdir: self.workdir.clone(),
            explicit_scip_index: self.explicit_scip_index.clone(),
            mcp: Arc::clone(&self.mcp),
            skills: Arc::clone(&self.skills),
            mode_tx: self.mode_tx.clone(),
            mode_rx: self.mode_rx.clone(),
            hooks: self.hooks.clone(),
            default_timeout: self.default_timeout,
            max_output_bytes: self.budgets.max_output_bytes,
            tasks_state: Arc::clone(&self.host_tasks_sync),
            active_events: Arc::clone(&self.host_active_events),
        }));
        self.python.set_host_handler(handler);
    }

    pub async fn with_mcp_manager(mut self, mcp: Arc<McpManager>) -> Self {
        if self.eager_mcp {
            self.mcp_resources_context = mcp.resources_context().await;
            self.mcp_prompts_context = mcp.prompts_context().await;
        } else {
            self.mcp_resources_context = mcp.lazy_discovery_summary().await;
            self.mcp_prompts_context.clear();
        }
        self.mcp = mcp;
        self.refresh_python_host_bridge();
        self.rebuild_system_prompt();
        self
    }

    pub fn with_attachment_store(mut self, store: AttachmentStore) -> Self {
        self.attachment_store = Some(store);
        self
    }

    fn build_system_prompt(&self) -> String {
        let base = format!(
            "{}{}",
            self.configured_system_prompt,
            self.skills.model_prompt()
        );
        let with_progress = append_progress_section(base, self.progress_updates);
        let with_tasks = append_tasks_section(with_progress, self.tasks_enabled);
        let with_resources =
            append_mcp_resources_section(&with_tasks, self.mcp_resources_context.clone());
        append_mcp_resources_section(&with_resources, self.mcp_prompts_context.clone())
    }

    fn rebuild_system_prompt(&mut self) {
        self.system_prompt = self.build_system_prompt();
        if self.messages.is_empty() {
            self.messages
                .push(Message::system(self.system_prompt.clone()));
        } else if self.messages.len() == 1 && self.messages[0].role == "system" {
            self.messages[0] = Message::system(self.system_prompt.clone());
        }
    }

    pub fn tasks_enabled(&self) -> bool {
        self.tasks_enabled
    }

    pub fn set_tasks_enabled(&mut self, enabled: bool) {
        if self.tasks_enabled == enabled {
            return;
        }
        self.tasks_enabled = enabled;
        self.rebuild_system_prompt();
        self.current_tool_definitions
            .retain(|def| def.function.name != TASKS_TOOL_NAME);
        if enabled && !self.consolidate_tools {
            self.current_tool_definitions.push(tasks_tool_definition());
            self.reload_bound_tasks();
        } else if enabled {
            self.reload_bound_tasks();
        } else {
            self.tasks = TaskList::default();
            self.task_file_stamp = None;
        }
        self.recompute_context_tokens();
        self.refresh_snapshot();
    }

    pub fn bind_task_session(&mut self, session_id: String, store: Option<TaskStore>) {
        self.task_session_id = Some(session_id);
        self.task_store = store;
        if self.tasks_enabled {
            self.reload_bound_tasks();
        } else {
            self.tasks = TaskList::default();
            self.task_file_stamp = None;
        }
    }

    fn reload_bound_tasks(&mut self) {
        let (Some(store), Some(id)) = (&self.task_store, &self.task_session_id) else {
            self.tasks = TaskList::default();
            self.task_file_stamp = None;
            return;
        };
        match store.load_if_exists(id) {
            Ok(Some(loaded)) => {
                self.tasks = loaded.list;
                self.task_file_stamp = Some(loaded.stamp);
            }
            Ok(None) => {
                self.tasks = TaskList::default();
                self.task_file_stamp = None;
            }
            Err(err) => {
                debug_log::log(
                    "tasks.load",
                    &format!("failed to load tasks for {id}: {err:#}"),
                );
                self.tasks = TaskList::default();
                self.task_file_stamp = None;
            }
        }
    }

    pub fn tasks(&self) -> &TaskList {
        &self.tasks
    }

    pub fn clear_tasks(&mut self) {
        if let (Some(store), Some(id)) = (&self.task_store, &self.task_session_id) {
            let _ = store.delete(id);
        }
        self.tasks = TaskList::default();
        self.task_file_stamp = None;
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
            if kind == ToolKind::Tasks && !self.tasks_enabled {
                return None;
            }
            return Some(ToolRoute::Builtin(kind));
        }
        let info = self.mcp.resolve(name)?;
        Some(ToolRoute::mcp(info.wire_name, info.server, info.tool))
    }

    pub(super) fn resolve_mcp_info(&self, route: &ToolRoute) -> Option<crate::mcp::McpToolInfo> {
        self.mcp.resolve(&route.display_name())
    }

    pub async fn all_tool_definitions(&self) -> Vec<crate::llm::ToolDefinition> {
        let mut defs = if self.consolidate_tools {
            vec![
                crate::tool::bash_tool_definition(),
                crate::tool::execute_code_tool_definition(),
            ]
        } else {
            tool_definitions_for(self.tasks_enabled)
        };
        if self.eager_mcp {
            defs.extend(self.mcp.tool_definitions().await);
        }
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
            .map(|c| c.message.text_lossy().into_owned())
            .filter(|s| !s.is_empty())
    }

    pub fn build_snapshot(&self) -> AgentSnapshot {
        AgentSnapshot {
            model: self.model.clone(),
            workdir: self.workdir.clone(),
            default_timeout: self.default_timeout,
            extra_path_dirs: self.extra_path_dirs(),
            jobs_dir: self.jobs_dir(),
            budgets: self.budgets,
            context_tokens: self.context_tokens,
            session_cost: self.session_cost,
            reasoning_effort: self.reasoning_effort(),
            system_prompt_text: self.system_prompt.clone(),
            system_prompt_tokens: self.system_prompt_tokens(),
            context_breakdown: self.context_breakdown(),
            messages: self.messages.clone(),
            message_count: self.messages.len(),
            tasks: self.tasks.clone(),
        }
    }

    pub fn jobs_dir(&self) -> PathBuf {
        self.jobs.jobs_dir()
    }

    pub fn workdir(&self) -> &PathBuf {
        &self.workdir
    }

    pub fn default_timeout(&self) -> u64 {
        self.default_timeout
    }

    pub fn extra_path_dirs(&self) -> Vec<PathBuf> {
        self.components.extra_path_dirs().to_vec()
    }

    pub fn inject_user_context(&mut self, content: String) {
        self.messages.push(Message::user(content));
        self.recompute_context_tokens();
        self.refresh_snapshot();
    }

    pub(super) fn refresh_snapshot(&self) {
        if let Some(ref tx) = self.snapshot_tx {
            let _ = tx.send(self.build_snapshot());
        }
    }

    pub fn budgets(&self) -> ModelBudgets {
        self.budgets
    }

    pub fn context_tokens(&self) -> u64 {
        self.context_tokens
    }

    /// True when the provider rejected the request with a 400. A 400 means
    /// the history itself is invalid for this provider, so retrying the
    /// identical request (including after compaction) always fails again and
    /// would wedge the session.
    pub(super) fn is_bad_request_error(err: &anyhow::Error) -> bool {
        let text = format!("{err:#}");
        text.contains("API error (400") || text.contains("status: 400")
    }

    /// Drop history after the last user message so a history the provider
    /// rejects (HTTP 400) cannot wedge the session. Returns the number of
    /// messages removed.
    pub(super) fn drop_tail_after_last_user_message(&mut self) -> usize {
        let cut = self
            .messages
            .iter()
            .rposition(|m| m.role == "user")
            .map(|i| i + 1)
            .unwrap_or(0);
        let removed = self.messages.len().saturating_sub(cut);
        self.messages.truncate(cut);
        self.log.push_snapshot(self.messages.clone());
        debug_log::log(
            "agent.repair",
            &format!("dropped {removed} message(s) after last user message (provider 400)"),
        );
        removed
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
        let prev_window = self.budgets.context_window;
        self.budgets = self.budgets_for_model(&self.model);
        if self.context_tokens == 0 && self.messages.len() > 1 {
            self.context_tokens = compaction::estimate_messages_tokens(&self.messages)
                + estimate_tools_tokens(&self.current_tool_definitions);
            self.context_tokens_stale = false;
            self.context_tokens_anchored = false;
        } else if self.budgets.context_window != prev_window {
            self.context_tokens_stale = true;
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
        *self.mode_rx.borrow()
    }

    pub fn set_execution_mode(&self, mode: ExecutionMode) {
        let _ = self.mode_tx.send(mode);
    }

    pub fn clear_history(&mut self) {
        self.messages = vec![Message::system(self.system_prompt.clone())];
        self.log = SessionLog::from_legacy_messages(&self.messages);
        self.wire_cache.invalidate();
        self.wire_cache.sync(&self.log);
        self.context_tokens = 0;
        self.context_tokens_stale = false;
        self.context_tokens_anchored = false;
        self.pending_ephemeral_nudge = None;
        self.cumulative_tokens = 0;
        self.last_summary = None;
        self.progress = ProgressTracker::new();
        self.tasks = TaskList::default();
        self.task_file_stamp = None;
        self.python.reset();
    }

    pub fn set_cumulative_tokens(&mut self, total: u64) {
        self.cumulative_tokens = total;
        self.context_tokens_anchored = false;
        self.context_tokens = compaction::estimate_messages_tokens(&self.messages)
            + estimate_tools_tokens(&self.current_tool_definitions);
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

    pub fn session_log(&self) -> SessionLog {
        SessionLog::from_legacy_messages(&self.messages)
    }

    pub fn load_session(&mut self, session: &crate::session::Session) {
        if !session.log.is_empty() {
            self.log = session.log.clone();
            self.wire_cache.invalidate();
            let projected = self.wire_cache.sync(&self.log).to_vec();
            self.load_messages(projected);
        } else {
            self.load_messages(session.resolved_messages());
        }
    }

    pub fn system_prompt_tokens(&self) -> u64 {
        compaction::estimate_message_tokens(&Message::system(self.system_prompt.clone()))
    }

    pub fn system_prompt_text(&self) -> &str {
        &self.system_prompt
    }

    pub fn context_breakdown(&self) -> (u64, u64, u64) {
        let system = self
            .messages
            .first()
            .filter(|m| m.role == "system")
            .map_or(0, compaction::estimate_message_tokens);
        let tools = estimate_tools_tokens(&self.current_tool_definitions);
        let history = compaction::estimate_messages_tokens(&self.messages) - system;
        (system, tools, history)
    }

    pub(super) fn record_message(&mut self, message: &Message) {
        let entry = match message.role.as_str() {
            "system" => crate::domain_log::LogEntry::System {
                content: message.text_lossy().into_owned(),
            },
            "user" => crate::domain_log::LogEntry::User {
                content: message.text_lossy().into_owned(),
                images: Vec::new(),
            },
            "assistant" => {
                let text = message
                    .content
                    .as_ref()
                    .map(|content| content.text_lossy().into_owned())
                    .filter(|text| !text.is_empty());
                let tool_calls = message
                    .tool_calls
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|call| crate::domain_log::ToolInvocationEntry {
                        call_id: call.id,
                        route: ToolKind::from_name(&call.function.name)
                            .map(ToolRoute::Builtin)
                            .unwrap_or_else(|| {
                                ToolRoute::mcp(
                                    call.function.name.clone(),
                                    "mcp",
                                    call.function.name.clone(),
                                )
                            }),
                        arguments: call.function.arguments,
                        outcome: crate::domain_log::ToolOutcomeStatus::Cancelled,
                    })
                    .collect();
                crate::domain_log::LogEntry::Assistant { text, tool_calls }
            }
            "tool" => {
                let call_id = message.tool_call_id.clone().unwrap_or_default();
                let text = message.text_lossy().into_owned();
                let outcome = if text == "Execution declined by user." {
                    crate::domain_log::ToolOutcomeStatus::Declined
                } else if text == "Execution cancelled by user." {
                    crate::domain_log::ToolOutcomeStatus::Cancelled
                } else if text.starts_with("Blocked in Plan Mode:") {
                    crate::domain_log::ToolOutcomeStatus::Blocked { reason: text }
                } else if text.starts_with("Error:") {
                    crate::domain_log::ToolOutcomeStatus::Failed { text }
                } else {
                    crate::domain_log::ToolOutcomeStatus::Succeeded { text }
                };
                if self.log.push_tool_result(&call_id, outcome).is_err() {
                    self.log.push_snapshot(vec![message.clone()]);
                }
                self.messages.push(message.clone());
                return;
            }
            _ => return,
        };
        self.log.append(entry);
        self.messages.push(message.clone());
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
        let changed = pairing::repair_tool_pairing(&mut self.messages);
        if changed || self.context_tokens == 0 {
            self.recount_context_tokens();
        }
        self.log = SessionLog::from_legacy_messages(&self.messages);
        self.wire_cache.invalidate();
        self.wire_cache.sync(&self.log);
        self.recompute_context_tokens();
    }

    pub(super) fn recover_last_summary(&mut self) {
        self.last_summary = self
            .messages
            .iter()
            .skip(1)
            .find(|m| m.role == "user")
            .map(|m| {
                let text = m.text_lossy();
                const PREFIX: &str = "Conversation summary so far:\n";
                text.strip_prefix(PREFIX).unwrap_or(&text).to_string()
            })
            .filter(|s| !s.is_empty());
    }

    pub(super) fn recompute_context_tokens(&mut self) {
        self.context_tokens = compaction::estimate_messages_tokens(&self.messages)
            + estimate_tools_tokens(&self.current_tool_definitions);
        self.context_tokens_stale = false;
        self.context_tokens_anchored = false;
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
}

fn append_progress_section(system_prompt: String, enabled: bool) -> String {
    if enabled {
        format!("{system_prompt}\n\n{}", progress::PROMPT_SECTION)
    } else {
        system_prompt
    }
}

fn append_mcp_resources_section(system_prompt: &str, resources: String) -> String {
    if resources.is_empty() {
        system_prompt.to_string()
    } else {
        format!("{system_prompt}\n\n{resources}")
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
