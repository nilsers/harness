use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tokio::sync::{mpsc, oneshot, watch, Mutex};

use crate::code::model::{DefTarget, RefRoleFilter, ShowSelector};
use crate::code::targets::{
    parse_locate_target, parse_show_target, CodeLocateTarget, CodeShowTarget,
};
use crate::code::CodeWorkspace;
use crate::debug_log;
use crate::decisions::{DecisionEntry, DecisionLog, DecisionStore};
use crate::hooks::{HookEvent, HookRegistry};
use crate::mcp::types::ElicitExchange;
use crate::mcp::McpManager;
use crate::skills::SkillRegistry;
use crate::tasks::{FileStamp, TaskActionOutcome, TaskList, TaskStore};
use crate::tool::ipc::HostIpcHandler;
use crate::tool::{TasksArgs, ToolKind, ToolOutput, ToolRoute, MAX_TIMEOUT_SECS};

use super::actor::CancelToken;
use super::mode::{ApprovalDecision, ExecutionMode};
use super::AgentEvent;

#[derive(Clone)]
pub(super) struct HostActiveTurn {
    pub(super) events: mpsc::UnboundedSender<AgentEvent>,
    pub(super) cancel: CancelToken,
}

#[derive(Default)]
pub(super) struct HostTaskSync {
    pub(super) tasks: TaskList,
    pub(super) tasks_enabled: bool,
    pub(super) task_store: Option<TaskStore>,
    pub(super) task_session_id: Option<String>,
    pub(super) task_file_stamp: Option<FileStamp>,
    pub(super) max_output_bytes: usize,
    pub(super) context_window: u64,
    pub(super) compact_tokens: u64,
    pub(super) context_tokens: u64,
}

#[derive(Default)]
pub(super) struct HostDecisionSync {
    pub(super) decisions: DecisionLog,
    pub(super) decisions_enabled: bool,
    pub(super) decision_store: Option<DecisionStore>,
    pub(super) decision_session_id: Option<String>,
}

pub(super) struct AgentHostHandler {
    workdir: PathBuf,
    code: Arc<CodeWorkspace>,
    mcp: Arc<McpManager>,
    skills: Arc<SkillRegistry>,
    mode_tx: watch::Sender<ExecutionMode>,
    mode_rx: watch::Receiver<ExecutionMode>,
    hooks: HookRegistry,
    default_timeout: u64,
    max_output_bytes: usize,
    tasks_state: Arc<Mutex<HostTaskSync>>,
    decisions_state: Arc<Mutex<HostDecisionSync>>,
    active_turn: Arc<RwLock<Option<HostActiveTurn>>>,
}

pub(super) struct HostHandlerInit {
    pub(super) workdir: PathBuf,
    pub(super) mcp: Arc<McpManager>,
    pub(super) skills: Arc<SkillRegistry>,
    pub(super) mode_tx: watch::Sender<ExecutionMode>,
    pub(super) mode_rx: watch::Receiver<ExecutionMode>,
    pub(super) hooks: HookRegistry,
    pub(super) default_timeout: u64,
    pub(super) max_output_bytes: usize,
    pub(super) tasks_state: Arc<Mutex<HostTaskSync>>,
    pub(super) decisions_state: Arc<Mutex<HostDecisionSync>>,
    pub(super) active_turn: Arc<RwLock<Option<HostActiveTurn>>>,
}

impl AgentHostHandler {
    pub(super) fn new(init: HostHandlerInit) -> Self {
        let code = Arc::new(CodeWorkspace::new(init.workdir.clone()));
        Self {
            workdir: init.workdir,
            code,
            mcp: init.mcp,
            skills: init.skills,
            mode_tx: init.mode_tx,
            mode_rx: init.mode_rx,
            hooks: init.hooks,
            default_timeout: init.default_timeout,
            max_output_bytes: init.max_output_bytes,
            tasks_state: init.tasks_state,
            decisions_state: init.decisions_state,
            active_turn: init.active_turn,
        }
    }

    fn current_turn(&self) -> Option<HostActiveTurn> {
        self.active_turn
            .read()
            .ok()
            .and_then(|g| g.as_ref().cloned())
    }

    fn current_events(&self) -> Option<mpsc::UnboundedSender<AgentEvent>> {
        self.current_turn().map(|turn| turn.events)
    }

    async fn handle_code(&self, action: &str, params: Value) -> Result<Value> {
        let code = Arc::clone(&self.code);
        let workdir = self.workdir.clone();
        match action {
            "status" => {
                let res = tokio::task::spawn_blocking(move || code.status())
                    .await
                    .context("code.status join error")?;
                Ok(serde_json::to_value(res)?)
            }
            "map" => {
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(80) as usize;
                let res = tokio::task::spawn_blocking(move || code.map(path.as_deref(), limit))
                    .await
                    .context("code.map join error")??;
                Ok(serde_json::to_value(res)?)
            }
            "outline" => {
                let file = params
                    .get("file")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("code.outline requires 'file'"))?
                    .to_string();
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(200) as usize;
                let res = tokio::task::spawn_blocking(move || code.outline(&file, limit))
                    .await
                    .context("code.outline join error")??;
                Ok(serde_json::to_value(res)?)
            }
            "show" => {
                let target = params
                    .get("target")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("code.show requires 'target'"))?;
                let max_lines = params
                    .get("max_lines")
                    .and_then(Value::as_u64)
                    .unwrap_or(120) as usize;
                let (file, sel) = parse_show_target(target)
                    .ok_or_else(|| anyhow!("invalid show target '{target}'"))?;
                let selector = match sel {
                    CodeShowTarget::Line(line) => ShowSelector::Line(line),
                    CodeShowTarget::Symbol(symbol) => ShowSelector::Symbol(symbol),
                };
                let res =
                    tokio::task::spawn_blocking(move || code.show(&file, &selector, max_lines))
                        .await
                        .context("code.show join error")??;
                Ok(serde_json::to_value(res)?)
            }
            "search" => {
                let query = params
                    .get("query")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("code.search requires 'query'"))?
                    .to_string();
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
                let res = tokio::task::spawn_blocking(move || code.search(&query, limit))
                    .await
                    .context("code.search join error")??;
                Ok(serde_json::to_value(res)?)
            }
            "def" => {
                let raw_target = params
                    .get("target")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("code.def requires 'target'"))?;
                let target = match parse_locate_target(raw_target) {
                    Some(CodeLocateTarget::Location { path, line, col }) => {
                        DefTarget::Location { path, line, col }
                    }
                    _ => DefTarget::Symbol(raw_target.to_string()),
                };
                let res = tokio::task::spawn_blocking(move || code.def(&target))
                    .await
                    .context("code.def join error")??;
                Ok(serde_json::to_value(res)?)
            }
            "refs" => {
                let target = params
                    .get("target")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("code.refs requires 'target'"))?
                    .to_string();
                let role = match params.get("role").and_then(Value::as_str).unwrap_or("read") {
                    "def" => RefRoleFilter::Def,
                    "write" => RefRoleFilter::Write,
                    "import" => RefRoleFilter::Import,
                    _ => RefRoleFilter::Read,
                };
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                let res = tokio::task::spawn_blocking(move || code.refs(&target, role, limit))
                    .await
                    .context("code.refs join error")??;
                Ok(serde_json::to_value(res)?)
            }
            "impls" => {
                let target = params
                    .get("target")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("code.impls requires 'target'"))?
                    .to_string();
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                let res = tokio::task::spawn_blocking(move || code.impls(&target, limit))
                    .await
                    .context("code.impls join error")??;
                Ok(serde_json::to_value(res)?)
            }
            "callers" => {
                let target = params
                    .get("target")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("code.callers requires 'target'"))?
                    .to_string();
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                let res = tokio::task::spawn_blocking(move || code.callers(&target, limit))
                    .await
                    .context("code.callers join error")??;
                Ok(serde_json::to_value(res)?)
            }
            "callees" => {
                let target = params
                    .get("target")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("code.callees requires 'target'"))?
                    .to_string();
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                let res = tokio::task::spawn_blocking(move || code.callees(&target, limit))
                    .await
                    .context("code.callees join error")??;
                Ok(serde_json::to_value(res)?)
            }
            "impact" => {
                let target = params
                    .get("target")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("code.impact requires 'target'"))?
                    .to_string();
                let depth = params.get("depth").and_then(Value::as_u64).unwrap_or(3) as usize;
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                let res = tokio::task::spawn_blocking(move || code.impact(&target, depth, limit))
                    .await
                    .context("code.impact join error")??;
                Ok(serde_json::to_value(res)?)
            }
            "explore" => {
                let query = params
                    .get("query")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("code.explore requires 'query'"))?
                    .to_string();
                let max_lines = params
                    .get("max_lines")
                    .and_then(Value::as_u64)
                    .unwrap_or(240) as usize;
                let depth = params.get("depth").and_then(Value::as_u64).unwrap_or(1) as usize;
                let res =
                    tokio::task::spawn_blocking(move || code.explore(&query, max_lines, depth))
                        .await
                        .context("code.explore join error")??;
                Ok(serde_json::to_value(res)?)
            }
            "check" => {
                let files: Vec<String> = params
                    .get("files")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let res = tokio::task::spawn_blocking(move || code.check(&files))
                    .await
                    .context("code.check join error")??;
                Ok(serde_json::to_value(res)?)
            }
            "index" => {
                if params
                    .get("list_indexers")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    let detected = crate::code::scip::indexer::detect_indexers(&workdir);
                    let custom = crate::code::scip::indexer::custom_indexers(&workdir);
                    let text = crate::code::format::format_indexer_list(&detected, &custom);
                    return Ok(json!({ "text": text }));
                }
                let indexer = params
                    .get("indexer")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let timeout_secs = params
                    .get("timeout_secs")
                    .and_then(Value::as_u64)
                    .unwrap_or(120);
                let incremental = params
                    .get("incremental")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let opts = crate::code::scip::indexer::IndexRunOptions {
                    indexer,
                    timeout_secs,
                    out: None,
                    strategy: if incremental {
                        crate::code::scip::indexer::Strategy::ReindexOnSourceChange
                    } else {
                        crate::code::scip::indexer::Strategy::FullOnly
                    },
                };
                let report = crate::code::scip::indexer::run_indexers(&workdir, opts).await?;
                let text = crate::code::format::format_index_run_report(&report);
                Ok(json!({ "text": text }))
            }
            other => bail!("unknown code IPC method: code.{other}"),
        }
    }

    async fn handle_mcp(&self, action: &str, params: Value) -> Result<Value> {
        match action {
            "search" => {
                let query = params.get("query").and_then(Value::as_str).unwrap_or("");
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
                let hits = self.mcp.search_tools(query, limit).await;
                Ok(serde_json::to_value(hits)?)
            }
            "describe" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("mcp.describe requires 'name'"))?;
                let detail = self
                    .mcp
                    .describe_tool(name)
                    .await
                    .ok_or_else(|| anyhow!("unknown MCP tool '{name}'"))?;
                Ok(serde_json::to_value(detail)?)
            }
            "call" => {
                #[derive(Deserialize)]
                struct McpCallParams {
                    name: String,
                    #[serde(default)]
                    arguments: Value,
                }
                let parsed: McpCallParams =
                    serde_json::from_value(params).context("invalid mcp.call params")?;
                let info = self
                    .mcp
                    .resolve(&parsed.name)
                    .or_else(|| {
                        parsed
                            .name
                            .split_once('.')
                            .and_then(|(s, t)| self.mcp.resolve_server_tool(s, t))
                    })
                    .ok_or_else(|| anyhow!("unknown MCP tool '{}'", parsed.name))?;
                let args_val = if parsed.arguments.is_null() {
                    json!({})
                } else {
                    parsed.arguments
                };
                let args_json = serde_json::to_string(&args_val)?;
                let route = ToolRoute::mcp(
                    info.wire_name.clone(),
                    info.server.clone(),
                    info.tool.clone(),
                );

                if !self.hooks.is_empty() {
                    if let Some(reason) = self
                        .hooks
                        .run_event(
                            &HookEvent::PreToolUse {
                                tool_name: info.wire_name.clone(),
                                tool_input: args_json.clone(),
                            },
                            &self.workdir,
                        )
                        .await
                    {
                        if let Some(tx) = self.current_events() {
                            let _ = tx.send(AgentEvent::ToolBlockedByHook {
                                tool_name: info.wire_name.clone(),
                                reason: reason.clone(),
                            });
                        }
                        bail!("Blocked by a user hook: {reason}");
                    }
                }

                let Some(active) = self.current_turn() else {
                    bail!(
                        "MCP tool call '{}' rejected outside active execution",
                        info.wire_name
                    );
                };
                if active.cancel.is_cancelled() {
                    bail!("Execution cancelled by user.");
                }

                let current_mode = *self.mode_rx.borrow();
                if current_mode.is_plan() && !info.read_only {
                    let reason = format!(
                        "MCP tool '{}' is not marked read_only in mcp.json",
                        info.wire_name
                    );
                    let _ = active.events.send(AgentEvent::ToolBlockedInPlanMode {
                        kind: route,
                        command: args_json,
                        reason: reason.clone(),
                    });
                    bail!("Blocked in Plan Mode: {reason}");
                }

                let timeout = self
                    .mcp
                    .server_timeout_for(&info.wire_name)
                    .unwrap_or(self.default_timeout)
                    .clamp(1, MAX_TIMEOUT_SECS);
                let risk_warning = if info.requires_approval {
                    Some(format!(
                        "MCP server '{}' requires explicit approval (requires_approval: true).",
                        info.server
                    ))
                } else if current_mode.is_yolo() || current_mode.is_auto() {
                    None
                } else {
                    Some(format!(
                        "MCP tool '{}' executes external server logic.",
                        info.wire_name
                    ))
                };

                if let Some(warning) = risk_warning {
                    let (reply_tx, reply_rx) = oneshot::channel();
                    let _ = active.events.send(AgentEvent::RequestApproval {
                        kind: route.clone(),
                        command: args_json.clone(),
                        timeout_secs: timeout,
                        warning: Some(warning),
                        background: None,
                        reply: reply_tx,
                    });
                    let decision = tokio::select! {
                        biased;
                        _ = active.cancel.cancelled() => {
                            bail!("Execution cancelled by user.");
                        }
                        res = reply_rx => res,
                    };
                    match decision {
                        Ok(ApprovalDecision::Approve) => {
                            if self.mode_rx.borrow().is_plan() && !info.read_only {
                                let _ = active.events.send(AgentEvent::ToolDeclined {
                                    kind: route,
                                    command: args_json,
                                });
                                bail!("Blocked in Plan Mode: tool requires mutation.");
                            }
                        }
                        Ok(ApprovalDecision::ApproveAll) => {
                            if self.mode_rx.borrow().is_plan() && !info.read_only {
                                let _ = active.events.send(AgentEvent::ToolDeclined {
                                    kind: route,
                                    command: args_json,
                                });
                                bail!("Blocked in Plan Mode: tool requires mutation.");
                            }
                            if matches!(*self.mode_rx.borrow(), ExecutionMode::Confirm) {
                                let _ = self.mode_tx.send(ExecutionMode::Auto);
                                let _ = active.events.send(AgentEvent::AutoApproveChanged(true));
                            }
                        }
                        Ok(ApprovalDecision::Decline) | Err(_) => {
                            let _ = active.events.send(AgentEvent::ToolDeclined {
                                kind: route,
                                command: args_json,
                            });
                            bail!("Execution declined by user.");
                        }
                    }
                }

                if active.cancel.is_cancelled() {
                    bail!("Execution cancelled by user.");
                }

                let (elicit_tx, mut elicit_rx) = mpsc::channel::<ElicitExchange>(1);
                {
                    let tx = active.events.clone();
                    let server = info.server.clone();
                    let tool = info.tool.clone();
                    tokio::spawn(async move {
                        while let Some((request, reply)) = elicit_rx.recv().await {
                            if tx
                                .send(AgentEvent::RequestElicitation {
                                    server: server.clone(),
                                    tool: tool.clone(),
                                    request,
                                    reply,
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    });
                }

                let call_res = tokio::select! {
                    biased;
                    _ = active.cancel.cancelled() => {
                        self.mcp.kill_server_for(&info.wire_name).await;
                        bail!("Execution cancelled by user.");
                    }
                    res = tokio::time::timeout(
                        std::time::Duration::from_secs(timeout),
                        self.mcp.call(&info.wire_name, args_val, Some(elicit_tx)),
                    ) => res,
                };
                let res = match call_res {
                    Ok(res) => res?,
                    Err(_) => {
                        self.mcp.kill_server_for(&info.wire_name).await;
                        bail!(
                            "MCP tool call '{}' timed out after {timeout}s",
                            info.wire_name
                        );
                    }
                };

                if let Some(tx) = self.current_events() {
                    let _ = tx.send(AgentEvent::ToolResult {
                        kind: route,
                        command: args_json,
                        call_id: String::new(),
                        output: ToolOutput {
                            exit_code: Some(if res.is_error { 1 } else { 0 }),
                            timed_out: false,
                            stdout: res.text.clone(),
                            stderr: String::new(),

                            promoted_job_id: None,
                        },
                        summary: None,
                        images: Vec::new(),
                    });
                }
                debug_log::log(
                    "ipc.mcp",
                    &format!(
                        "server={} tool={} is_error={} bytes={}",
                        info.server,
                        info.tool,
                        res.is_error,
                        res.text.len()
                    ),
                );
                Ok(json!({
                    "is_error": res.is_error,
                    "text": res.text,
                    "server": info.server,
                    "tool": info.tool,
                }))
            }
            other => bail!("unknown mcp IPC method: mcp.{other}"),
        }
    }

    async fn handle_skills(&self, action: &str, params: Value) -> Result<Value> {
        match action {
            "list" => {
                let list = self.skills.list_for_model();
                Ok(serde_json::to_value(list)?)
            }
            "load" => {
                let skill_id = params
                    .get("skill_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("skills.load requires 'skill_id'"))?;
                let spec = self.skills.get_for_model(skill_id).ok_or_else(|| {
                    anyhow!("skill '{skill_id}' is unknown, disabled, or not advertised")
                })?;
                Ok(json!({
                    "id": spec.name,
                    "prompt": spec.format_invocation_prompt(None),
                }))
            }
            other => bail!("unknown skills IPC method: skills.{other}"),
        }
    }

    async fn handle_tasks(&self, action: &str, params: Value) -> Result<Value> {
        if action != "apply" {
            bail!("unknown tasks IPC method: tasks.{action}");
        }
        let args: TasksArgs = serde_json::from_value(params).context("invalid tasks args")?;
        let raw_args = serde_json::to_string(&args)?;
        if !self.hooks.is_empty() {
            if let Some(reason) = self
                .hooks
                .run_event(
                    &HookEvent::PreToolUse {
                        tool_name: ToolKind::Tasks.name().to_string(),
                        tool_input: raw_args,
                    },
                    &self.workdir,
                )
                .await
            {
                if let Some(tx) = self.current_events() {
                    let _ = tx.send(AgentEvent::ToolBlockedByHook {
                        tool_name: ToolKind::Tasks.name().to_string(),
                        reason: reason.clone(),
                    });
                }
                bail!("Blocked by a user hook: {reason}");
            }
        }

        let mut guard = self.tasks_state.lock().await;
        if !guard.tasks_enabled {
            bail!("task tracking is disabled");
        }
        let (mut next_list, expected_stamp) =
            if let (Some(store), Some(session_id)) = (&guard.task_store, &guard.task_session_id) {
                match store.load_if_exists(session_id) {
                    Ok(Some(loaded)) => (loaded.list, Some(loaded.stamp)),
                    Ok(None) => (TaskList::default(), None),
                    Err(err) => return Err(err.context("failed to read task store")),
                }
            } else {
                (guard.tasks.clone(), None)
            };

        let outcome = next_list.apply_action(args).map_err(|e| anyhow!("{e}"))?;
        if let TaskActionOutcome::Mutated { cleared } = outcome {
            if let (Some(store), Some(session_id)) = (&guard.task_store, &guard.task_session_id) {
                if cleared {
                    store.delete_checked(session_id, expected_stamp.as_ref())?;
                    guard.task_file_stamp = None;
                } else {
                    let new_stamp =
                        store.save_checked(session_id, &next_list, expected_stamp.as_ref())?;
                    guard.task_file_stamp = Some(new_stamp);
                }
            }
            guard.tasks = next_list.clone();
            if let Some(tx) = self.current_events() {
                let _ = tx.send(AgentEvent::TasksUpdated(next_list));
            }
        } else if guard.tasks != next_list {
            guard.tasks = next_list;
        }

        let pct = (guard.compact_tokens > 0
            && guard.context_window > 0
            && guard.context_tokens.saturating_mul(100) >= guard.compact_tokens.saturating_mul(85))
        .then(|| {
            ((guard.context_tokens.saturating_mul(100)) / guard.context_window).min(100) as u8
        });
        let max_bytes = guard.max_output_bytes.max(self.max_output_bytes);
        let reply = match outcome {
            TaskActionOutcome::ReadOnly => guard.tasks.format_list(max_bytes),
            TaskActionOutcome::Mutated { .. } => guard.tasks.format_ack(pct),
        };
        Ok(json!({ "text": reply, "items": guard.tasks.items }))
    }
}

#[derive(Deserialize, Default)]
struct DecisionAppendArgs {
    id: Option<String>,
    context: Option<String>,
    decision: Option<String>,
    rationale: Option<String>,
    alternatives: Option<Vec<serde_json::Value>>,
    supersedes: Option<String>,
    related: Option<Vec<String>>,
    assumptions: Option<String>,
    risks: Option<String>,
    reversible: Option<bool>,
    approval: Option<String>,
    outcome: Option<String>,
}

impl AgentHostHandler {
    async fn handle_decisions(&self, action: &str, params: Value) -> Result<Value> {
        let mut guard = self.decisions_state.lock().await;
        if !guard.decisions_enabled {
            bail!("decision log is disabled");
        }
        match action {
            "append" => {
                let args: DecisionAppendArgs =
                    serde_json::from_value(params).context("invalid decisions.append args")?;
                let context = args.context.as_deref().unwrap_or("");
                let decision = args.decision.as_deref().unwrap_or("");
                if context.trim().is_empty() || decision.trim().is_empty() {
                    bail!("decisions.append requires non-empty `context` and `decision`");
                }
                let id = args
                    .id
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| format!("D-{}", guard.decisions.entries().len() + 1));
                let mut entry = DecisionEntry::new(&id, context, decision)?;
                entry.rationale = args.rationale;
                if let Some(alts) = args.alternatives {
                    entry.alternatives = alts
                        .iter()
                        .map(|value| {
                            serde_json::from_value::<crate::decisions::Alternative>(value.clone())
                                .map_err(|err| anyhow!("invalid alternative: {err}"))
                        })
                        .collect::<Result<Vec<_>>>()?;
                }
                entry.supersedes = args.supersedes;
                entry.related = args.related.unwrap_or_default();
                entry.assumptions = args.assumptions;
                entry.risks = args.risks;
                entry.reversible = args.reversible;
                if let Some(approval) = args.approval {
                    entry.approval = match approval.as_str() {
                        "pending" => crate::decisions::Approval::Pending,
                        "approved" => crate::decisions::Approval::Approved,
                        other => bail!("invalid approval `{other}`"),
                    };
                }
                if let Some(outcome) = args.outcome {
                    entry.outcome = Some(match outcome.as_str() {
                        "accepted" => crate::decisions::Outcome::Accepted,
                        "rejected" => crate::decisions::Outcome::Rejected,
                        other => bail!("invalid outcome `{other}`"),
                    });
                }
                if let (Some(store), Some(session_id)) =
                    (&guard.decision_store, &guard.decision_session_id)
                {
                    let mut log = store.load(session_id)?;
                    log.append(&entry)?;
                    guard.decisions = log;
                } else {
                    guard.decisions.append(&entry)?;
                }
                if let Some(tx) = self.current_events() {
                    let _ = tx.send(AgentEvent::DecisionsUpdated(guard.decisions.clone()));
                }
                Ok(json!({
                    "text": format!("Recorded decision `{}`.", entry.id),
                    "id": entry.id,
                    "entries": guard.decisions.entries().len(),
                }))
            }
            "list" => Ok(json!({
                "text": guard.decisions.to_markdown(),
                "entries": serde_json::to_value(guard.decisions.entries())?,
            })),
            "markdown" => Ok(json!({ "text": guard.decisions.to_markdown() })),
            other => bail!("unknown decisions IPC method: decisions.{other}"),
        }
    }
}

#[async_trait]
impl HostIpcHandler for AgentHostHandler {
    async fn handle(&self, method: &str, params: Value) -> Result<Value> {
        let Some((ns, action)) = method.split_once('.') else {
            bail!("invalid IPC method '{method}'");
        };
        match ns {
            "code" => self.handle_code(action, params).await,
            "mcp" => self.handle_mcp(action, params).await,
            "skills" => self.handle_skills(action, params).await,
            "tasks" => self.handle_tasks(action, params).await,
            "decisions" => self.handle_decisions(action, params).await,
            _ => bail!("unknown IPC namespace '{ns}'"),
        }
    }
}
