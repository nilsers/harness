//! Single-owner agent actor runtime, cooperative cancellation token, and
//! lock-free snapshot channel.

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, watch};

use crate::config::ReasoningEffort;
use crate::decisions::{DecisionLog, DecisionStore};
use crate::domain_log::SessionLog;
use crate::image::ImageAttachment;
use crate::llm::Message;
use crate::model_limits::ModelBudgets;
use crate::session::Session;
use crate::tasks::{TaskList, TaskStore};
use harness_providers::Provider;

use super::mode::{ExecutionMode, ModelSwitchOutcome};
use super::{run_goal_with_images, run_turn_with_images, Agent, AgentEvent, GoalInput};

/// Cooperative cancellation signal checked across LLM streaming and tool execution.
pub type ModelListResponse = anyhow::Result<(Vec<(String, ModelBudgets)>, ModelBudgets)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterruptKind {
    User,
    System,
}

#[derive(Clone, Debug)]
pub struct CancelToken {
    tx: Arc<watch::Sender<bool>>,
    rx: watch::Receiver<bool>,
    awaiting: Arc<std::sync::atomic::AtomicBool>,
    kind: Arc<std::sync::Mutex<Option<InterruptKind>>>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self {
            tx: Arc::new(tx),
            rx,
            awaiting: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            kind: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    pub fn cancel(&self) {
        self.cancel_as(InterruptKind::User);
    }

    pub fn cancel_as(&self, kind: InterruptKind) {
        if let Ok(mut g) = self.kind.lock() {
            *g = Some(kind);
        }
        let _ = self.tx.send(true);
    }

    pub fn interrupt_kind(&self) -> Option<InterruptKind> {
        self.kind.lock().map(|g| *g).unwrap_or(None)
    }

    pub fn is_user_interrupt(&self) -> bool {
        self.interrupt_kind() == Some(InterruptKind::User)
    }

    pub fn was_awaiting(&self) -> bool {
        self.awaiting.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        if *self.rx.borrow() {
            return;
        }
        let mut rx = self.rx.clone();
        self.awaiting
            .store(true, std::sync::atomic::Ordering::SeqCst);
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }

    pub fn mark_awaiting(&self) {
        self.awaiting
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// One-shot trigger for per-call cancels: completes the gate and
    /// reports whether tool code was currently awaiting it.
    pub fn trigger(&self) -> bool {
        self.cancel();
        self.was_awaiting()
    }

    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    pub fn provider_receiver(&self) -> watch::Receiver<bool> {
        self.rx.clone()
    }
}

#[derive(Clone, Debug)]
pub struct AgentSnapshot {
    pub model: String,
    pub workdir: PathBuf,
    pub default_timeout: u64,
    pub extra_path_dirs: Vec<PathBuf>,
    pub jobs_dir: PathBuf,
    pub budgets: ModelBudgets,
    pub context_tokens: u64,
    pub session_cost: f64,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub supported_reasoning_efforts: Vec<Option<ReasoningEffort>>,
    pub system_prompt_text: String,
    pub system_prompt_tokens: u64,
    pub context_breakdown: (u64, u64, u64),
    pub messages: Vec<Message>,
    pub log: SessionLog,
    pub message_count: usize,
    pub tasks: TaskList,
    pub decisions_enabled: bool,
    pub decisions: DecisionLog,
}

enum AgentCommand {
    RunTurn {
        input: String,
        images: Vec<ImageAttachment>,
        cancel: CancelToken,
    },
    RunGoal {
        objective: String,
        images: Vec<ImageAttachment>,
        verify_code: Option<String>,
        max_iterations: Option<NonZeroUsize>,
        compact_tokens: u64,
        compact_message_count: usize,
        cancel: CancelToken,
        reply: oneshot::Sender<crate::goal::GoalOutcome>,
    },
    Compact {
        cancel: CancelToken,
        reply: oneshot::Sender<bool>,
    },
    SwitchModel {
        model: String,
        reply: oneshot::Sender<ModelSwitchOutcome>,
    },
    SwitchProviderModel {
        base_url: String,
        api_key: Option<String>,
        is_mlx: bool,
        model: String,
        reply: oneshot::Sender<ModelSwitchOutcome>,
    },
    SetReasoningEffort {
        effort: Option<ReasoningEffort>,
        reply: oneshot::Sender<()>,
    },
    SetModelContextPref {
        tokens: Option<u64>,
        reply: oneshot::Sender<ModelSwitchOutcome>,
    },
    SetTasksEnabled {
        enabled: bool,
        reply: oneshot::Sender<(String, u64, u64, TaskList)>,
    },
    SetDecisionsEnabled {
        enabled: bool,
        reply: oneshot::Sender<(String, u64, u64, DecisionLog)>,
    },
    ClearTasks {
        reply: oneshot::Sender<()>,
    },
    ClearHistory {
        reply: oneshot::Sender<()>,
    },
    BindTaskSession {
        session_id: String,
        store: Option<TaskStore>,
        reply: oneshot::Sender<TaskList>,
    },
    LoadSession {
        session: Box<Session>,
        total_tokens: u64,
        reply: oneshot::Sender<(TaskList, u64)>,
    },
    InjectUserContext {
        content: String,
        reply: oneshot::Sender<()>,
    },
    SideChannelCompletion {
        prompt: String,
        reply: oneshot::Sender<Option<String>>,
    },
    ListModels {
        reply: oneshot::Sender<ModelListResponse>,
    },
    ListModelsForEndpoint {
        base_url: String,
        api_key: Option<String>,
        reply: oneshot::Sender<ModelListResponse>,
    },
}

/// Non-generic handle for driving an `Agent` actor via commands and snapshots.
#[derive(Clone)]
pub struct AgentHandle {
    cmd_tx: mpsc::UnboundedSender<AgentCommand>,
    mode_tx: watch::Sender<ExecutionMode>,
    snapshot_rx: watch::Receiver<AgentSnapshot>,
}

impl AgentHandle {
    pub fn spawn<C: Provider + 'static>(
        mut agent: Agent<C>,
        events: mpsc::UnboundedSender<AgentEvent>,
    ) -> Self {
        let mode_tx = agent.mode_tx.clone();
        let (snapshot_tx, snapshot_rx) = watch::channel(agent.build_snapshot());
        agent.snapshot_tx = Some(snapshot_tx.clone());
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<AgentCommand>();

        tokio::spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    AgentCommand::RunTurn {
                        input,
                        images,
                        cancel,
                    } => {
                        agent.cancel = cancel;
                        run_turn_with_images(&mut agent, &input, &images, &events).await;
                        agent.cancel = CancelToken::new();
                        agent.refresh_snapshot();
                    }
                    AgentCommand::RunGoal {
                        objective,
                        images,
                        verify_code,
                        max_iterations,
                        compact_tokens,
                        compact_message_count,
                        cancel,
                        reply,
                    } => {
                        agent.cancel = cancel;
                        let outcome = run_goal_with_images(
                            &mut agent,
                            GoalInput {
                                objective: &objective,
                                initial_images: &images,
                                verify_code: verify_code.as_deref(),
                            },
                            max_iterations,
                            compact_tokens,
                            compact_message_count,
                            events.clone(),
                        )
                        .await;
                        agent.cancel = CancelToken::new();
                        agent.refresh_snapshot();
                        let _ = reply.send(outcome);
                    }
                    AgentCommand::Compact { cancel, reply } => {
                        agent.cancel = cancel.clone();
                        let compacted = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                                let _ = events.send(AgentEvent::Error(
                                    "Compaction cancelled by user.".to_string(),
                                ));
                                false
                            }
                            res = agent.compact_conversation(&events) => {
                                if !res {
                                    let _ = events.send(AgentEvent::Error(
                                        "Nothing to compact yet (need more conversation history)."
                                            .to_string(),
                                    ));
                                }
                                res
                            }
                        };
                        agent.cancel = CancelToken::new();
                        agent.refresh_snapshot();
                        let _ = events.send(AgentEvent::TurnFinished);
                        let _ = reply.send(compacted);
                    }
                    AgentCommand::SwitchModel { model, reply } => {
                        let outcome = agent.set_model(model);
                        agent.refresh_snapshot();
                        let _ = reply.send(outcome);
                    }
                    AgentCommand::SwitchProviderModel {
                        base_url,
                        api_key,
                        is_mlx,
                        model,
                        reply,
                    } => {
                        let outcome = agent.set_provider_model(base_url, api_key, is_mlx, model);
                        agent.refresh_snapshot();
                        let _ = reply.send(outcome);
                    }
                    AgentCommand::SetReasoningEffort { effort, reply } => {
                        agent.set_reasoning_effort(effort);
                        agent.refresh_snapshot();
                        let _ = reply.send(());
                    }
                    AgentCommand::SetModelContextPref { tokens, reply } => {
                        let outcome = agent.set_model_context_pref(tokens);
                        agent.refresh_snapshot();
                        let _ = reply.send(outcome);
                    }
                    AgentCommand::SetTasksEnabled { enabled, reply } => {
                        agent.set_tasks_enabled(enabled);
                        agent.refresh_snapshot();
                        let _ = reply.send((
                            agent.system_prompt_text().to_string(),
                            agent.system_prompt_tokens(),
                            agent.context_tokens(),
                            agent.tasks().clone(),
                        ));
                    }
                    AgentCommand::SetDecisionsEnabled { enabled, reply } => {
                        agent.set_decisions_enabled(enabled);
                        agent.refresh_snapshot();
                        let _ = reply.send((
                            agent.system_prompt_text().to_string(),
                            agent.system_prompt_tokens(),
                            agent.context_tokens(),
                            agent.decisions().clone(),
                        ));
                    }
                    AgentCommand::ClearTasks { reply } => {
                        agent.clear_tasks();
                        agent.refresh_snapshot();
                        let _ = reply.send(());
                    }
                    AgentCommand::ClearHistory { reply } => {
                        agent.clear_history();
                        agent.refresh_snapshot();
                        let _ = reply.send(());
                    }
                    AgentCommand::BindTaskSession {
                        session_id,
                        store,
                        reply,
                    } => {
                        agent.bind_task_session(session_id.clone(), store);
                        agent.bind_decision_session(session_id, DecisionStore::global().ok());
                        agent.refresh_snapshot();
                        let _ =
                            events.send(AgentEvent::DecisionsUpdated(agent.decisions().clone()));
                        let _ = reply.send(agent.tasks().clone());
                    }
                    AgentCommand::LoadSession {
                        session,
                        total_tokens,
                        reply,
                    } => {
                        agent.load_session(&session);
                        agent.set_cumulative_tokens(total_tokens);
                        agent.bind_task_session(session.id.clone(), TaskStore::global().ok());
                        agent.bind_decision_session(
                            session.id.clone(),
                            DecisionStore::global().ok(),
                        );
                        agent.refresh_snapshot();
                        let _ =
                            events.send(AgentEvent::DecisionsUpdated(agent.decisions().clone()));
                        let _ = reply.send((agent.tasks().clone(), agent.context_tokens()));
                    }
                    AgentCommand::InjectUserContext { content, reply } => {
                        agent.inject_user_context(content);
                        agent.refresh_snapshot();
                        let _ = reply.send(());
                    }
                    AgentCommand::SideChannelCompletion { prompt, reply } => {
                        let res = agent.side_channel_completion(&prompt).await;
                        let _ = reply.send(res);
                    }
                    AgentCommand::ListModels { reply } => {
                        let res = agent.list_models().await.map(|list| {
                            let refreshed = agent.budgets();
                            (list, refreshed)
                        });
                        agent.refresh_snapshot();
                        let _ = reply.send(res);
                    }
                    AgentCommand::ListModelsForEndpoint {
                        base_url,
                        api_key,
                        reply,
                    } => {
                        let res = agent
                            .list_models_for_endpoint(&base_url, api_key.as_deref())
                            .await
                            .map(|list| {
                                let refreshed = agent.budgets();
                                (list, refreshed)
                            });
                        agent.refresh_snapshot();
                        let _ = reply.send(res);
                    }
                }
            }
        });

        Self {
            cmd_tx,
            mode_tx,
            snapshot_rx,
        }
    }

    pub fn snapshot(&self) -> AgentSnapshot {
        self.snapshot_rx.borrow().clone()
    }

    pub fn set_mode(&self, mode: ExecutionMode) {
        let _ = self.mode_tx.send(mode);
    }

    pub fn submit_turn(&self, input: String, images: Vec<ImageAttachment>) -> CancelToken {
        let cancel = CancelToken::new();
        let _ = self.cmd_tx.send(AgentCommand::RunTurn {
            input,
            images,
            cancel: cancel.clone(),
        });
        cancel
    }

    pub fn submit_goal(
        &self,
        objective: String,
        images: Vec<ImageAttachment>,
        verify_code: Option<String>,
        max_iterations: Option<NonZeroUsize>,
        compact_tokens: u64,
        compact_message_count: usize,
    ) -> (CancelToken, oneshot::Receiver<crate::goal::GoalOutcome>) {
        let cancel = CancelToken::new();
        let (reply, rx) = oneshot::channel();
        let _ = self.cmd_tx.send(AgentCommand::RunGoal {
            objective,
            images,
            verify_code,
            max_iterations,
            compact_tokens,
            compact_message_count,
            cancel: cancel.clone(),
            reply,
        });
        (cancel, rx)
    }

    pub async fn compact(&self) -> bool {
        self.compact_with_cancel(CancelToken::new()).await
    }

    pub async fn compact_with_cancel(&self, cancel: CancelToken) -> bool {
        let (reply, rx) = oneshot::channel();
        let _ = self.cmd_tx.send(AgentCommand::Compact { cancel, reply });
        rx.await.unwrap_or(false)
    }

    pub async fn set_model(&self, model: String) -> Option<ModelSwitchOutcome> {
        let (reply, rx) = oneshot::channel();
        let _ = self.cmd_tx.send(AgentCommand::SwitchModel { model, reply });
        rx.await.ok()
    }

    pub async fn set_provider_model(
        &self,
        base_url: String,
        api_key: Option<String>,
        is_mlx: bool,
        model: String,
    ) -> Option<ModelSwitchOutcome> {
        let (reply, rx) = oneshot::channel();
        let _ = self.cmd_tx.send(AgentCommand::SwitchProviderModel {
            base_url,
            api_key,
            is_mlx,
            model,
            reply,
        });
        rx.await.ok()
    }

    pub fn supported_reasoning_efforts(&self) -> Vec<Option<ReasoningEffort>> {
        self.snapshot().supported_reasoning_efforts.clone()
    }

    pub async fn set_reasoning_effort(&self, effort: Option<ReasoningEffort>) {
        let (reply, rx) = oneshot::channel();
        let _ = self
            .cmd_tx
            .send(AgentCommand::SetReasoningEffort { effort, reply });
        let _ = rx.await;
    }

    pub async fn set_model_context_pref(&self, tokens: Option<u64>) -> Option<ModelSwitchOutcome> {
        let (reply, rx) = oneshot::channel();
        let _ = self
            .cmd_tx
            .send(AgentCommand::SetModelContextPref { tokens, reply });
        rx.await.ok()
    }

    pub async fn set_tasks_enabled(&self, enabled: bool) -> Option<(String, u64, u64, TaskList)> {
        let (reply, rx) = oneshot::channel();
        let _ = self
            .cmd_tx
            .send(AgentCommand::SetTasksEnabled { enabled, reply });
        rx.await.ok()
    }

    pub async fn set_decisions_enabled(
        &self,
        enabled: bool,
    ) -> Option<(String, u64, u64, DecisionLog)> {
        let (reply, rx) = oneshot::channel();
        let _ = self
            .cmd_tx
            .send(AgentCommand::SetDecisionsEnabled { enabled, reply });
        rx.await.ok()
    }

    pub async fn clear_tasks(&self) {
        let (reply, rx) = oneshot::channel();
        let _ = self.cmd_tx.send(AgentCommand::ClearTasks { reply });
        let _ = rx.await;
    }

    pub async fn clear_history(&self) {
        let (reply, rx) = oneshot::channel();
        let _ = self.cmd_tx.send(AgentCommand::ClearHistory { reply });
        let _ = rx.await;
    }

    pub async fn bind_task_session(
        &self,
        session_id: String,
        store: Option<TaskStore>,
    ) -> TaskList {
        let (reply, rx) = oneshot::channel();
        let _ = self.cmd_tx.send(AgentCommand::BindTaskSession {
            session_id,
            store,
            reply,
        });
        rx.await.unwrap_or_default()
    }

    pub async fn load_session(
        &self,
        session: Session,
        total_tokens: u64,
    ) -> Option<(TaskList, u64)> {
        let (reply, rx) = oneshot::channel();
        let _ = self.cmd_tx.send(AgentCommand::LoadSession {
            session: Box::new(session),
            total_tokens,
            reply,
        });
        rx.await.ok()
    }

    pub async fn inject_user_context(&self, content: String) {
        let (reply, rx) = oneshot::channel();
        let _ = self
            .cmd_tx
            .send(AgentCommand::InjectUserContext { content, reply });
        let _ = rx.await;
    }

    pub async fn side_channel_completion(&self, prompt: String) -> Option<String> {
        let (reply, rx) = oneshot::channel();
        let _ = self
            .cmd_tx
            .send(AgentCommand::SideChannelCompletion { prompt, reply });
        rx.await.ok().flatten()
    }

    pub async fn list_models(&self) -> ModelListResponse {
        let (reply, rx) = oneshot::channel();
        let _ = self.cmd_tx.send(AgentCommand::ListModels { reply });
        rx.await
            .map_err(|_| anyhow::anyhow!("Agent actor channel closed"))?
    }

    pub async fn list_models_for_endpoint(
        &self,
        base_url: String,
        api_key: Option<String>,
    ) -> ModelListResponse {
        let (reply, rx) = oneshot::channel();
        let _ = self.cmd_tx.send(AgentCommand::ListModelsForEndpoint {
            base_url,
            api_key,
            reply,
        });
        rx.await
            .map_err(|_| anyhow::anyhow!("Agent actor channel closed"))?
    }
}
