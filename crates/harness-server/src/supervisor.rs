//! Multi-session daemon supervisor actor, workspace root validation, and agent factory.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot};

use harness_agent::agent::{Agent, AgentEvent, AgentHandle, ExecutionMode};
use harness_agent::config::{Config, DEFAULT_OPENAI_MODEL};
use harness_agent::image::AttachmentStore;
use harness_agent::llm::OpenAiClient;
use harness_agent::mcp::oauth::CredentialStore;
use harness_agent::mcp::McpManager;
use harness_agent::prefs::PrefsStore;
use harness_agent::session::{Session, SessionStore};
use harness_providers::Provider;

use crate::notify::{DeviceRegistry, NotifierHandle};
use crate::protocol::{
    CreateSessionRequest, ModelInfoDto, ProviderDto, SessionDetailDto, SessionStatus,
    SessionSummaryDto, WorkspaceEntry, WorkspacesResponse,
};
use crate::session_actor::{SessionActorHandle, SessionActorInit};
use crate::sleep_guard::SleepGuard;

pub struct BuiltAgent {
    pub handle: AgentHandle,
    pub events_rx: mpsc::UnboundedReceiver<AgentEvent>,
    pub provider_name: Option<String>,
    pub base_url: String,
    pub model: String,
    pub mcp: Arc<McpManager>,
}

#[async_trait]
pub trait AgentFactory: Send + Sync + 'static {
    async fn build(
        &self,
        workdir: &Path,
        requested_provider: Option<&str>,
        requested_model: Option<&str>,
        mode: ExecutionMode,
        resumed: Option<&Session>,
    ) -> Result<BuiltAgent>;
}

pub struct LiveAgentFactory {
    base_config: Config,
}

impl LiveAgentFactory {
    pub fn new(base_config: Config) -> Self {
        Self { base_config }
    }
}

#[async_trait]
impl AgentFactory for LiveAgentFactory {
    async fn build(
        &self,
        workdir: &Path,
        requested_provider: Option<&str>,
        requested_model: Option<&str>,
        mode: ExecutionMode,
        resumed: Option<&Session>,
    ) -> Result<BuiltAgent> {
        let mut cfg = self.base_config.clone();
        cfg.workdir = Some(workdir.to_path_buf());

        let providers_cfg =
            harness_agent::providers::ProviderStore::load_global().unwrap_or_default();
        let resolved_provider = requested_provider
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| providers_cfg.default_provider_name())
            .and_then(|name| providers_cfg.resolve(name).ok());

        let mut provider_name = None;
        if let Some(ref resolved) = resolved_provider {
            provider_name = Some(resolved.name.clone());
            cfg.base_url = Some(resolved.profile.normalized_base_url());
            cfg.mlx = resolved.profile.is_mlx();
            if let Ok(Some(key)) =
                harness_agent::providers::resolve_runtime_api_key(&resolved.profile)
            {
                cfg.api_key = Some(key);
            }
            if cfg.reasoning_effort.is_none() {
                cfg.reasoning_effort = resolved.profile.reasoning_effort;
            }
        }

        let prefs = PrefsStore::global()
            .ok()
            .and_then(|s| s.load().ok())
            .unwrap_or_default();
        let base_url = cfg.resolved_base_url();
        let model = requested_model
            .map(str::to_string)
            .or_else(|| resumed.map(|s| s.model.clone()))
            .or_else(|| {
                resolved_provider
                    .as_ref()
                    .and_then(|r| r.profile.model.clone())
            })
            .or_else(|| cfg.explicit_model())
            .or_else(|| prefs.model.clone())
            .or_else(|| prefs.model_for(&base_url).map(str::to_string))
            .unwrap_or_else(|| DEFAULT_OPENAI_MODEL.to_string());

        let reasoning_effort = cfg.reasoning_effort.or(prefs.reasoning_effort);
        let client = Arc::new(OpenAiClient::new(
            base_url.clone(),
            cfg.api_key.clone(),
            model.clone(),
            reasoning_effort,
        ));
        if !prefs.reasoning_efforts_by_model.is_empty() {
            client.seed_reasoning_effort_prefs(prefs.reasoning_efforts_by_model.clone());
        }

        let mcp = match CredentialStore::global() {
            Ok(cred_store) => McpManager::from_config_with_store(
                workdir,
                cfg.mcp_config.as_deref(),
                cfg.mcp_servers.as_deref(),
                cred_store,
            )
            .await
            .map(Arc::new)
            .unwrap_or_else(|_| Arc::new(McpManager::empty())),
            Err(_) => Arc::new(McpManager::empty()),
        };

        let mut agent = Agent::new(client, &cfg, mode)
            .with_mcp_manager(Arc::clone(&mcp))
            .await;
        agent.set_tasks_enabled(!cfg.no_tasks && prefs.tasks_enabled.unwrap_or(true));
        agent.set_decisions_enabled(!cfg.no_decisions);
        if !prefs.context_windows_by_model.is_empty() {
            agent.seed_context_window_prefs(prefs.context_windows_by_model.clone());
        }
        if let Some(session) = resumed {
            agent.load_session(session);
            agent.set_cumulative_tokens(session.usage.total_tokens);
        }

        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let handle = AgentHandle::spawn(agent, events_tx);
        Ok(BuiltAgent {
            handle,
            events_rx,
            provider_name,
            base_url,
            model,
            mcp,
        })
    }
}

/// Helper factory for spawning any custom `Provider` (primarily used in integration tests).
pub struct ProviderAgentFactory<F> {
    base_config: Config,
    make_provider: F,
}

impl<C, F> ProviderAgentFactory<F>
where
    C: Provider + 'static,
    F: Fn() -> Arc<C> + Send + Sync + 'static,
{
    pub fn new(base_config: Config, make_provider: F) -> Self {
        Self {
            base_config,
            make_provider,
        }
    }
}

#[async_trait]
impl<C, F> AgentFactory for ProviderAgentFactory<F>
where
    C: Provider + 'static,
    F: Fn() -> Arc<C> + Send + Sync + 'static,
{
    async fn build(
        &self,
        workdir: &Path,
        requested_provider: Option<&str>,
        requested_model: Option<&str>,
        mode: ExecutionMode,
        resumed: Option<&Session>,
    ) -> Result<BuiltAgent> {
        let mut cfg = self.base_config.clone();
        cfg.workdir = Some(workdir.to_path_buf());
        let model = requested_model
            .map(str::to_string)
            .or_else(|| resumed.map(|s| s.model.clone()))
            .or_else(|| cfg.explicit_model())
            .unwrap_or_else(|| "mock-model".to_string());
        cfg.model = Some(model.clone());
        let mcp = Arc::new(McpManager::empty());
        let provider = (self.make_provider)();
        let mut agent = Agent::new(provider, &cfg, mode)
            .with_mcp_manager(Arc::clone(&mcp))
            .await;
        if let Some(session) = resumed {
            agent.load_session(session);
            agent.set_cumulative_tokens(session.usage.total_tokens);
        }
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let handle = AgentHandle::spawn(agent, events_tx);
        Ok(BuiltAgent {
            handle,
            events_rx,
            provider_name: requested_provider.map(str::to_string),
            base_url: cfg.resolved_base_url(),
            model,
            mcp,
        })
    }
}

pub struct SupervisorConfig {
    pub workspace_roots: Vec<PathBuf>,
    pub default_mode: ExecutionMode,
    pub compact_message_count: usize,
    pub session_store: Option<SessionStore>,
    pub attachment_store: AttachmentStore,
    pub device_registry: DeviceRegistry,
    pub notifier: NotifierHandle,
    pub sleep_guard: SleepGuard,
}

enum SupervisorCommand {
    ListWorkspaces {
        reply: oneshot::Sender<WorkspacesResponse>,
    },
    ListSessions {
        reply: oneshot::Sender<Result<Vec<SessionSummaryDto>>>,
    },
    CreateSession {
        req: CreateSessionRequest,
        reply: oneshot::Sender<Result<SessionDetailDto>>,
    },
    GetOrAttach {
        id: String,
        reply: oneshot::Sender<Result<SessionActorHandle>>,
    },
    DeleteSession {
        id: String,
        reply: oneshot::Sender<Result<()>>,
    },
    ListProviders {
        reply: oneshot::Sender<Vec<ProviderDto>>,
    },
    ListModels {
        provider: Option<String>,
        reply: oneshot::Sender<Result<Vec<ModelInfoDto>>>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

#[derive(Clone)]
pub struct DaemonHandle {
    cmd_tx: mpsc::UnboundedSender<SupervisorCommand>,
    attachment_store: AttachmentStore,
    device_registry: DeviceRegistry,
}

impl DaemonHandle {
    pub fn spawn(cfg: SupervisorConfig, factory: Arc<dyn AgentFactory>) -> Self {
        let attachment_store = cfg.attachment_store.clone();
        let device_registry = cfg.device_registry.clone();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        tokio::spawn(run_supervisor(cfg, factory, cmd_rx));
        Self {
            cmd_tx,
            attachment_store,
            device_registry,
        }
    }

    pub fn attachment_store(&self) -> &AttachmentStore {
        &self.attachment_store
    }

    pub fn device_registry(&self) -> &DeviceRegistry {
        &self.device_registry
    }

    pub async fn list_workspaces(&self) -> Result<WorkspacesResponse> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SupervisorCommand::ListWorkspaces { reply })
            .map_err(|_| anyhow!("daemon supervisor closed"))?;
        rx.await.map_err(|_| anyhow!("supervisor dropped reply"))
    }

    pub async fn list_sessions(&self) -> Result<Vec<SessionSummaryDto>> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SupervisorCommand::ListSessions { reply })
            .map_err(|_| anyhow!("daemon supervisor closed"))?;
        rx.await.map_err(|_| anyhow!("supervisor dropped reply"))?
    }

    pub async fn create_session(&self, req: CreateSessionRequest) -> Result<SessionDetailDto> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SupervisorCommand::CreateSession { req, reply })
            .map_err(|_| anyhow!("daemon supervisor closed"))?;
        rx.await.map_err(|_| anyhow!("supervisor dropped reply"))?
    }

    pub async fn session(&self, id: String) -> Result<SessionActorHandle> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SupervisorCommand::GetOrAttach { id, reply })
            .map_err(|_| anyhow!("daemon supervisor closed"))?;
        rx.await.map_err(|_| anyhow!("supervisor dropped reply"))?
    }

    pub async fn delete_session(&self, id: String) -> Result<()> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SupervisorCommand::DeleteSession { id, reply })
            .map_err(|_| anyhow!("daemon supervisor closed"))?;
        rx.await.map_err(|_| anyhow!("supervisor dropped reply"))?
    }

    pub async fn list_providers(&self) -> Result<Vec<ProviderDto>> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SupervisorCommand::ListProviders { reply })
            .map_err(|_| anyhow!("daemon supervisor closed"))?;
        rx.await.map_err(|_| anyhow!("supervisor dropped reply"))
    }

    pub async fn list_models(&self, provider: Option<String>) -> Result<Vec<ModelInfoDto>> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(SupervisorCommand::ListModels { provider, reply })
            .map_err(|_| anyhow!("daemon supervisor closed"))?;
        rx.await.map_err(|_| anyhow!("supervisor dropped reply"))?
    }

    pub async fn shutdown(&self) {
        let (reply, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(SupervisorCommand::Shutdown { reply })
            .is_ok()
        {
            let _ = rx.await;
        }
    }
}

async fn run_supervisor(
    cfg: SupervisorConfig,
    factory: Arc<dyn AgentFactory>,
    mut cmd_rx: mpsc::UnboundedReceiver<SupervisorCommand>,
) {
    let canonical_roots: Vec<PathBuf> = cfg
        .workspace_roots
        .iter()
        .filter_map(|p| fs::canonicalize(p).ok())
        .collect();
    let mut live: HashMap<String, SessionActorHandle> = HashMap::new();

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            SupervisorCommand::ListWorkspaces { reply } => {
                let workspaces = discover_workspaces(&canonical_roots);
                let _ = reply.send(WorkspacesResponse {
                    roots: canonical_roots.clone(),
                    workspaces,
                });
            }
            SupervisorCommand::ListSessions { reply } => {
                let res = list_merged_sessions(&live, cfg.session_store.as_ref()).await;
                let _ = reply.send(res);
            }
            SupervisorCommand::CreateSession { req, reply } => {
                let res = async {
                    let workdir =
                        resolve_allowed_workdir(req.workdir.as_deref(), &canonical_roots)?;
                    let mode = req.mode.unwrap_or(cfg.default_mode);
                    let built = factory
                        .build(
                            &workdir,
                            req.provider.as_deref(),
                            req.model.as_deref(),
                            mode,
                            None,
                        )
                        .await?;
                    let mut session = Session::new(built.model.clone(), workdir);
                    if let Some(store) = &cfg.session_store {
                        let _ = store.save(&mut session);
                    }
                    let id = session.id.clone();
                    let actor = SessionActorHandle::spawn(SessionActorInit {
                        handle: built.handle,
                        events_rx: built.events_rx,
                        session,
                        provider_name: built.provider_name,
                        base_url: built.base_url,
                        mode,
                        session_store: cfg.session_store.clone(),
                        mcp: built.mcp,
                        compact_message_count: cfg.compact_message_count,
                        notifier: cfg.notifier.clone(),
                        sleep_guard: cfg.sleep_guard.clone(),
                    });
                    let detail = actor.detail().await?;
                    live.insert(id, actor);
                    Ok(detail)
                }
                .await;
                let _ = reply.send(res);
            }
            SupervisorCommand::GetOrAttach { id, reply } => {
                if let Some(actor) = live.get(&id) {
                    let _ = reply.send(Ok(actor.clone()));
                    continue;
                }
                let res = async {
                    let store = cfg
                        .session_store
                        .as_ref()
                        .ok_or_else(|| anyhow!("Session '{id}' not found"))?;
                    let session = store
                        .load(&id)
                        .with_context(|| format!("Session '{id}' not found"))?;
                    let workdir = if session.workdir.is_dir() {
                        session.workdir.clone()
                    } else {
                        canonical_roots
                            .first()
                            .cloned()
                            .unwrap_or_else(|| PathBuf::from("."))
                    };
                    let built = factory
                        .build(
                            &workdir,
                            None,
                            Some(&session.model),
                            cfg.default_mode,
                            Some(&session),
                        )
                        .await?;
                    let canonical_id = session.id.clone();
                    let actor = SessionActorHandle::spawn(SessionActorInit {
                        handle: built.handle,
                        events_rx: built.events_rx,
                        session,
                        provider_name: built.provider_name,
                        base_url: built.base_url,
                        mode: cfg.default_mode,
                        session_store: cfg.session_store.clone(),
                        mcp: built.mcp,
                        compact_message_count: cfg.compact_message_count,
                        notifier: cfg.notifier.clone(),
                        sleep_guard: cfg.sleep_guard.clone(),
                    });
                    live.insert(canonical_id, actor.clone());
                    Ok(actor)
                }
                .await;
                let _ = reply.send(res);
            }
            SupervisorCommand::DeleteSession { id, reply } => {
                if let Some(actor) = live.remove(&id) {
                    actor.shutdown().await;
                }
                let res = if let Some(store) = &cfg.session_store {
                    match store.load(&id) {
                        Ok(s) => store.delete(&s.id).map_err(|e| anyhow!("{e}")),
                        Err(_) => Ok(()),
                    }
                } else {
                    Ok(())
                };
                let _ = reply.send(res);
            }
            SupervisorCommand::ListProviders { reply } => {
                let _ = reply.send(discover_providers());
            }
            SupervisorCommand::ListModels { provider, reply } => {
                let res = list_models_for_request(
                    provider.as_deref(),
                    &live,
                    &canonical_roots,
                    &factory,
                    cfg.default_mode,
                )
                .await;
                let _ = reply.send(res);
            }
            SupervisorCommand::Shutdown { reply } => {
                for (_, actor) in live.drain() {
                    actor.shutdown().await;
                }
                let _ = reply.send(());
                break;
            }
        }
    }
}

async fn list_merged_sessions(
    live: &HashMap<String, SessionActorHandle>,
    store: Option<&SessionStore>,
) -> Result<Vec<SessionSummaryDto>> {
    let mut by_id: HashMap<String, SessionSummaryDto> = HashMap::new();
    if let Some(store) = store {
        if let Ok(saved) = store.list() {
            for s in saved {
                by_id.insert(
                    s.id.clone(),
                    SessionSummaryDto {
                        id: s.id,
                        title: s.title,
                        updated_at: s.updated_at,
                        model: s.model,
                        workdir: s.workdir,
                        message_count: s.message_count,
                        total_tokens: s.total_tokens,
                        is_live: false,
                        status: SessionStatus::Idle,
                        pending_approvals: 0,
                    },
                );
            }
        }
    }
    for actor in live.values() {
        if let Ok(summary) = actor.summary().await {
            by_id.insert(summary.id.clone(), summary);
        }
    }
    let mut list: Vec<SessionSummaryDto> = by_id.into_values().collect();
    list.sort_by(|a, b| {
        b.pending_approvals
            .cmp(&a.pending_approvals)
            .then_with(|| b.is_live.cmp(&a.is_live))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    Ok(list)
}

fn resolve_allowed_workdir(requested: Option<&Path>, roots: &[PathBuf]) -> Result<PathBuf> {
    let target = match requested {
        Some(path) => path.to_path_buf(),
        None => roots
            .first()
            .cloned()
            .or_else(|| std::env::current_dir().ok())
            .ok_or_else(|| anyhow!("No default workspace directory available"))?,
    };
    let canonical = fs::canonicalize(&target)
        .with_context(|| format!("Workspace directory '{}' does not exist", target.display()))?;
    if !canonical.is_dir() {
        bail!("'{}' is not a directory", canonical.display());
    }
    if !roots.is_empty() && !roots.iter().any(|root| canonical.starts_with(root)) {
        bail!(
            "Workspace '{}' is outside allowed roots",
            canonical.display()
        );
    }
    Ok(canonical)
}

fn discover_workspaces(roots: &[PathBuf]) -> Vec<WorkspaceEntry> {
    let mut entries = Vec::new();
    for root in roots {
        if root.join(".git").exists() {
            entries.push(WorkspaceEntry {
                name: root
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| root.display().to_string()),
                path: root.clone(),
                is_git_repo: true,
            });
        }
        let Ok(read_dir) = fs::read_dir(root) else {
            continue;
        };
        for entry in read_dir.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let is_git_repo = path.join(".git").exists();
            entries.push(WorkspaceEntry {
                name,
                path,
                is_git_repo,
            });
        }
    }
    entries.sort_by(|a, b| {
        b.is_git_repo
            .cmp(&a.is_git_repo)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    entries.truncate(100);
    entries
}

fn discover_providers() -> Vec<ProviderDto> {
    let cfg = harness_agent::providers::ProviderStore::load_global().unwrap_or_default();
    let default_name = cfg.default_provider_name().map(str::to_string);
    let mut out = Vec::new();
    for (name, (profile, source)) in cfg.merged() {
        let is_default = default_name.as_deref() == Some(name.as_str());
        let needs_key = profile.is_openrouter() || (!profile.is_mlx() && !profile.is_local());
        let has_credentials = if !needs_key {
            true
        } else {
            harness_agent::providers::resolve_runtime_api_key(&profile)
                .ok()
                .flatten()
                .is_some_and(|k| !k.trim().is_empty())
        };
        out.push(ProviderDto {
            name,
            base_url: profile.normalized_base_url(),
            source: source.label().to_string(),
            is_mlx: profile.is_mlx(),
            is_default,
            default_model: profile.model,
            has_credentials,
        });
    }
    out.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| b.has_credentials.cmp(&a.has_credentials))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

async fn list_models_for_request(
    requested_provider: Option<&str>,
    live: &HashMap<String, SessionActorHandle>,
    canonical_roots: &[PathBuf],
    factory: &Arc<dyn AgentFactory>,
    default_mode: ExecutionMode,
) -> Result<Vec<ModelInfoDto>> {
    if let Some(provider_name) = requested_provider.map(str::trim).filter(|s| !s.is_empty()) {
        let cfg = harness_agent::providers::ProviderStore::load_global().unwrap_or_default();
        let resolved = cfg.resolve(provider_name)?;
        let api_key = harness_agent::providers::resolve_runtime_api_key(&resolved.profile)?;
        let base_url = resolved.profile.normalized_base_url();
        if let Some(actor) = live.values().next() {
            return actor.list_models_for_endpoint(base_url, api_key).await;
        }
        let workdir = canonical_roots
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from("."));
        let built = factory
            .build(&workdir, Some(provider_name), None, default_mode, None)
            .await?;
        let models = built
            .handle
            .list_models_for_endpoint(base_url, api_key)
            .await
            .map(|(list, _)| {
                list.into_iter()
                    .map(|(id, budgets)| ModelInfoDto::from_budget(id, budgets))
                    .collect()
            });
        built.mcp.shutdown().await;
        return models;
    }

    if let Some(actor) = live.values().next() {
        return actor.list_models().await;
    }
    let workdir = canonical_roots
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("."));
    let built = factory
        .build(&workdir, None, None, default_mode, None)
        .await?;
    let models = built.handle.list_models().await.map(|(list, _)| {
        list.into_iter()
            .map(|(id, budgets)| ModelInfoDto::from_budget(id, budgets))
            .collect()
    });
    built.mcp.shutdown().await;
    models
}
