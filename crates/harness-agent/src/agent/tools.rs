use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::mpsc;

use super::compaction::estimate_message_tokens;
use crate::components::FILTER_RAW_CAPTURE_BYTES;
use crate::crypto::base64_decode;
use crate::debug_log;
use crate::hooks::HookEvent;
use crate::image::{ImageAttachment, MAX_IMAGES_PER_TURN};
use crate::llm::Message;
use crate::mcp::types::ElicitExchange;
use crate::tool::{
    execute_bash_with_options, extract_existing_spill_path, floor_char_boundary,
    inject_timeout_hint, jobs, next_spill_log_path, sanitize_terminal_output, truncate_output,
    truncate_output_with_spill, BashExecOptions, ToolKind, ToolOutput, ToolRoute, MAX_SPILL_BYTES,
    MAX_TIMEOUT_SECS,
};
use harness_providers::Provider;

use super::{Agent, AgentEvent};
use crate::components::ComponentRegistry;
use crate::hooks::HookRegistry;
use crate::image::AttachmentStore;
use crate::mcp::McpManager;
use crate::model_limits::{derive_inline_tool_output_bytes, ModelBudgets};

pub(super) struct ToolExecResult {
    pub text: String,
    pub failed: bool,
    pub timed_out_secs: Option<u64>,
    pub images: Vec<ImageAttachment>,
}

/// Owned, cloneable snapshot of the state needed to execute one bash or
/// MCP tool call without `&mut Agent`. Only read-only bash and read-only
/// MCP calls run through this path concurrently; every other kind stays
/// sequential on the agent.
#[derive(Clone)]
pub(super) struct ToolExecContext {
    pub cancel: super::actor::CancelToken,
    pub mcp: Arc<McpManager>,
    pub workdir: PathBuf,
    pub budgets: ModelBudgets,
    pub components: ComponentRegistry,
    pub hooks: HookRegistry,
    pub jobs_dir: PathBuf,
    pub attachment_store: Option<AttachmentStore>,
    pub explicit_max_output_bytes: Option<usize>,
}

impl<C: Provider> Agent<C> {
    pub(super) fn tool_exec_context(&self) -> ToolExecContext {
        ToolExecContext {
            cancel: self.cancel.clone(),
            mcp: Arc::clone(&self.mcp),
            workdir: self.workdir.clone(),
            budgets: self.budgets,
            components: self.components.clone(),
            hooks: self.hooks.clone(),
            jobs_dir: self.jobs.jobs_dir(),
            attachment_store: self.attachment_store.clone(),
            explicit_max_output_bytes: self.explicit_max_output_bytes,
        }
    }
}

pub(super) async fn execute_mcp_tool_call<C: Provider>(
    agent: &mut Agent<C>,
    route: &ToolRoute,
    args_json: &str,
    timeout: u64,
    call_id: &str,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> ToolExecResult {
    let ctx = agent.tool_exec_context();
    execute_mcp_tool(&ctx, route, args_json, timeout, call_id, events).await
}

pub(super) async fn execute_mcp_tool(
    ctx: &ToolExecContext,
    route: &ToolRoute,
    args_json: &str,
    timeout: u64,
    call_id: &str,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> ToolExecResult {
    let ToolRoute::Mcp { server, tool, .. } = route else {
        return ToolExecResult {
            text: "Error: internal routing error for MCP tool call.".to_string(),
            failed: true,
            timed_out_secs: None,
            images: Vec::new(),
        };
    };
    let wire_name = route.display_name();
    let max_output_bytes = ctx.budgets.max_output_bytes;
    let clamped_timeout = timeout.clamp(1, MAX_TIMEOUT_SECS);
    let _ = events.send(AgentEvent::Executing {
        kind: route.clone(),
        command: args_json.to_string(),
        call_id: call_id.to_string(),
    });
    debug_log::log_block(
        "tool.exec",
        &format!(
            "kind=mcp timeout={clamped_timeout}s max_output_bytes={max_output_bytes} server={server} tool={tool}"
        ),
        args_json,
    );
    let started = Instant::now();
    let parsed_args: serde_json::Value = match serde_json::from_str(args_json) {
        Ok(v) => v,
        Err(err) => {
            let err_text = format!("Error: invalid MCP arguments JSON: {err}");
            let _ = events.send(AgentEvent::ToolResult {
                kind: route.clone(),
                command: args_json.to_string(),
                call_id: call_id.to_string(),
                output: ToolOutput {
                    exit_code: None,
                    timed_out: false,
                    stdout: String::new(),
                    stderr: err_text.clone(),
                    promoted_job_id: None,
                },
                summary: None,
                images: Vec::new(),
            });
            return ToolExecResult {
                text: err_text,
                failed: true,
                timed_out_secs: None,
                images: Vec::new(),
            };
        }
    };
    let (elicit_tx, elicit_rx) = mpsc::channel::<ElicitExchange>(1);
    spawn_elicitation_forwarder(events.clone(), elicit_rx, server.clone(), tool.clone());
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(clamped_timeout),
        ctx.mcp
            .call(&wire_name, parsed_args, Some(elicit_tx.clone())),
    )
    .await;
    match output {
        Ok(Ok(result)) => {
            let failed = result.is_error;
            let sanitized = sanitize_terminal_output(&result.text);
            let truncated = truncate_output_with_spill(&sanitized, max_output_bytes, &wire_name);
            let mut attached_images = Vec::new();
            let mut image_notes = Vec::new();
            if !result.images.is_empty() {
                if let Some(ref store) = ctx.attachment_store {
                    let label = format!("{server}:{tool}");
                    for (idx, img) in result.images.iter().take(MAX_IMAGES_PER_TURN).enumerate() {
                        match base64_decode(&img.data_base64)
                            .and_then(|bytes| store.ingest_bytes(&bytes, &label))
                        {
                            Ok(att) => attached_images.push(att),
                            Err(err) => {
                                let note = format!(
                                    "[MCP image #{} ({}) skipped: {err:#}]",
                                    idx + 1,
                                    img.mime_type
                                );
                                debug_log::log("tool.image", &note);
                                image_notes.push(note);
                            }
                        }
                    }
                    if result.images.len() > MAX_IMAGES_PER_TURN {
                        image_notes.push(format!(
                            "[{} additional MCP images omitted; limit is {MAX_IMAGES_PER_TURN}]",
                            result.images.len() - MAX_IMAGES_PER_TURN
                        ));
                    }
                } else {
                    image_notes
                        .push("[MCP images skipped: attachment store unavailable]".to_string());
                }
            }
            let mut formatted = if truncated.is_empty() {
                if attached_images.is_empty() {
                    "(no output)".to_string()
                } else {
                    "(see attached image)".to_string()
                }
            } else if failed {
                format!("status: mcp_error\n{truncated}")
            } else {
                truncated
            };
            if !image_notes.is_empty() {
                if !formatted.is_empty() {
                    formatted.push('\n');
                }
                formatted.push_str(&image_notes.join("\n"));
            }
            let formatted = if ctx.explicit_max_output_bytes.is_some() {
                formatted
            } else {
                let inline_cap = derive_inline_tool_output_bytes(ctx.budgets.context_window)
                    .min(max_output_bytes)
                    .max(256);
                offload_inline_tool_output(&formatted, inline_cap, &wire_name)
            };
            debug_log::log(
                "tool.result",
                &format!(
                    "kind=mcp elapsed={}ms server={server} tool={tool} is_error={failed} raw={}B images={} llm_text={}B",
                    started.elapsed().as_millis(),
                    result.text.len(),
                    attached_images.len(),
                    formatted.len()
                ),
            );
            if debug_log::is_enabled() && !result.text.is_empty() {
                debug_log::log_block("tool.raw_stdout", &wire_name, &result.text);
            }
            let ui_stdout = if sanitized.len() > max_output_bytes {
                truncate_output(&sanitized, max_output_bytes)
            } else {
                sanitized.into_owned()
            };
            let _ = events.send(AgentEvent::ToolResult {
                kind: route.clone(),
                command: args_json.to_string(),
                call_id: call_id.to_string(),
                output: ToolOutput {
                    exit_code: Some(if failed { 1 } else { 0 }),
                    timed_out: false,
                    stdout: ui_stdout,
                    stderr: String::new(),

                    promoted_job_id: None,
                },
                summary: None,
                images: attached_images.clone(),
            });
            ToolExecResult {
                text: formatted,
                failed,
                timed_out_secs: None,
                images: attached_images,
            }
        }
        Ok(Err(err)) => {
            let err_text = format!("Error: {err:#}");
            debug_log::log(
                "tool.error",
                &format!(
                    "kind=mcp elapsed={}ms server={server} tool={tool} err={err_text}",
                    started.elapsed().as_millis()
                ),
            );
            let _ = events.send(AgentEvent::ToolResult {
                kind: route.clone(),
                command: args_json.to_string(),
                call_id: call_id.to_string(),
                output: ToolOutput {
                    exit_code: None,
                    timed_out: false,
                    stdout: String::new(),
                    stderr: err_text.clone(),
                    promoted_job_id: None,
                },
                summary: None,
                images: Vec::new(),
            });
            ToolExecResult {
                text: err_text,
                failed: true,
                timed_out_secs: None,
                images: Vec::new(),
            }
        }
        Err(_) => {
            ctx.mcp.kill_server_for(&wire_name).await;
            let err_text =
                format!("Error: MCP tool call '{wire_name}' timed out after {clamped_timeout}s");
            debug_log::log("tool.error", &format!("kind=mcp {err_text}"));
            let _ = events.send(AgentEvent::ToolResult {
                kind: route.clone(),
                command: args_json.to_string(),
                call_id: call_id.to_string(),
                output: ToolOutput {
                    exit_code: None,
                    timed_out: true,
                    stdout: String::new(),
                    stderr: err_text.clone(),
                    promoted_job_id: None,
                },
                summary: None,
                images: Vec::new(),
            });
            ToolExecResult {
                text: err_text,
                failed: true,
                timed_out_secs: Some(clamped_timeout),
                images: Vec::new(),
            }
        }
    }
}

pub(super) async fn execute_builtin_tool_call<C: Provider>(
    agent: &mut Agent<C>,
    kind: ToolKind,
    payload: &str,
    timeout: u64,
    call_id: &str,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> ToolExecResult {
    if kind == ToolKind::Bash {
        let ctx = agent.tool_exec_context();
        return execute_bash_tool(&ctx, payload, timeout, call_id, events).await;
    }
    let ctx = agent.tool_exec_context();
    let route = ToolRoute::Builtin(kind);
    let effective_timeout = timeout.clamp(1, MAX_TIMEOUT_SECS);
    let _ = events.send(AgentEvent::Executing {
        kind: route.clone(),
        command: payload.to_string(),
        call_id: call_id.to_string(),
    });
    let started = Instant::now();
    let max_output_bytes = agent.budgets.max_output_bytes;
    let has_filter = kind == ToolKind::Bash && agent.components.has_filter_for_command(payload);
    debug_log::log_block(
        "tool.exec",
        &format!(
            "kind={} timeout={}s requested_timeout={}s has_filter={has_filter}",
            kind.name(),
            effective_timeout,
            timeout
        ),
        payload,
    );

    let mut python_image_paths: Vec<std::path::PathBuf> = Vec::new();
    let output = match kind {
        ToolKind::Bash => unreachable!("bash is handled by execute_bash_tool above"),
        ToolKind::ExecuteCode => {
            struct ExecuteCodeGuard {
                active_turn:
                    std::sync::Arc<std::sync::RwLock<Option<super::ipc_host::HostActiveTurn>>>,
                exec_cancel: super::actor::CancelToken,
                cancel_bridge: tokio::task::JoinHandle<()>,
            }
            impl Drop for ExecuteCodeGuard {
                fn drop(&mut self) {
                    self.cancel_bridge.abort();
                    self.exec_cancel.cancel();
                    if let Ok(mut guard) = self.active_turn.write() {
                        *guard = None;
                    }
                }
            }

            {
                let mut sync = agent.host_tasks_sync.lock().await;
                sync.tasks = agent.tasks.clone();
                sync.tasks_enabled = agent.tasks_enabled;
                sync.task_store = agent.task_store.clone();
                sync.task_session_id = agent.task_session_id.clone();
                sync.task_file_stamp = agent.task_file_stamp.clone();
                sync.max_output_bytes = agent.budgets.max_output_bytes;
                sync.context_window = agent.budgets.context_window;
                sync.compact_tokens = agent.budgets.compact_tokens;
                sync.context_tokens = agent.context_tokens;
            }
            {
                let mut decisions = agent.host_decisions_sync.lock().await;
                decisions.decisions = agent.decisions.clone();
                decisions.decisions_enabled = agent.decisions_enabled;
                decisions.decision_store = agent.decision_store.clone();
                decisions.decision_session_id = agent.decision_session_id.clone();
            }
            let exec_cancel = super::actor::CancelToken::new();
            let turn_cancel = agent.cancel.clone();
            let exec_cancel_fwd = exec_cancel.clone();
            let cancel_bridge = tokio::spawn(async move {
                turn_cancel.cancelled().await;
                exec_cancel_fwd.cancel();
            });
            if let Ok(mut guard) = agent.host_active_turn.write() {
                *guard = Some(super::ipc_host::HostActiveTurn {
                    events: events.clone(),
                    cancel: exec_cancel.clone(),
                });
            }
            let _exec_guard = ExecuteCodeGuard {
                active_turn: std::sync::Arc::clone(&agent.host_active_turn),
                exec_cancel,
                cancel_bridge,
            };
            let res = agent
                .python
                .execute_with_images(payload, timeout, max_output_bytes)
                .await
                .map(|outcome| {
                    python_image_paths = outcome.attached_images;
                    outcome.output
                });
            drop(_exec_guard);
            {
                let sync = agent.host_tasks_sync.lock().await;
                agent.tasks = sync.tasks.clone();
                agent.task_file_stamp = sync.task_file_stamp.clone();
            }
            {
                let sync = agent.host_decisions_sync.lock().await;
                agent.decisions = sync.decisions.clone();
            }
            res
        }
        ToolKind::ToolSearch => {
            let parsed = serde_json::from_str::<crate::tool::ToolSearchArgs>(payload);
            let output = match parsed {
                Ok(args) if args.name.is_some() && args.query.is_none() => {
                    let name = args.name.as_deref().unwrap_or_default();
                    match agent.mcp.describe_tool(name).await {
                        Some(detail) => ToolOutput {
                            exit_code: Some(0),
                            timed_out: false,
                            stdout: serde_json::to_string(&detail)
                                .unwrap_or_else(|error| format!("Error: {error}")),
                            stderr: String::new(),

                            promoted_job_id: None,
                        },
                        None => ToolOutput {
                            exit_code: Some(1),
                            timed_out: false,
                            stdout: String::new(),
                            stderr: format!("Error: MCP tool '{name}' was not found"),

                            promoted_job_id: None,
                        },
                    }
                }
                Ok(args) if args.query.is_some() || args.name.is_none() => {
                    let hits = agent
                        .mcp
                        .search_tools(args.query.as_deref().unwrap_or_default(), args.limit)
                        .await;
                    ToolOutput {
                        exit_code: Some(0),
                        timed_out: false,
                        stdout: serde_json::to_string(&hits)
                            .unwrap_or_else(|error| format!("Error: {error}")),
                        stderr: String::new(),

                        promoted_job_id: None,
                    }
                }
                Ok(_) => ToolOutput {
                    exit_code: Some(1),
                    timed_out: false,
                    stdout: String::new(),
                    stderr: "Error: provide exactly one of query or name".to_string(),

                    promoted_job_id: None,
                },
                Err(error) => ToolOutput {
                    exit_code: Some(1),
                    timed_out: false,
                    stdout: String::new(),
                    stderr: format!("Error: invalid tool_search arguments: {error}"),

                    promoted_job_id: None,
                },
            };
            Ok(output)
        }
        ToolKind::Skill => {
            let output = match agent.skills.get_for_model(payload) {
                Some(skill) => ToolOutput {
                    exit_code: Some(0),
                    timed_out: false,
                    stdout: truncate_output(
                        &skill.format_invocation_prompt(None),
                        max_output_bytes,
                    ),
                    stderr: String::new(),

                promoted_job_id: None,
},
                None => ToolOutput {
                    exit_code: Some(1),
                    timed_out: false,
                    stdout: String::new(),
                    stderr: format!(
                        "Error: skill '{payload}' is unknown, disabled, or not advertised. Use an exact ID from the available-skills list."
                    ),

                promoted_job_id: None,
},
            };
            Ok(output)
        }
        ToolKind::Tasks => Ok(ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: String::new(),
            stderr: String::new(),

            promoted_job_id: None,
        }),
    };
    finish_tool_output(FinishOutputArgs {
        ctx: &ctx,
        kind,
        payload,
        timeout,
        effective_timeout,
        output,
        has_filter,
        started,
        python_image_paths,
        call_id,
        events,
    })
    .await
}

struct FinishOutputArgs<'a> {
    ctx: &'a ToolExecContext,
    kind: ToolKind,
    payload: &'a str,
    timeout: u64,
    effective_timeout: u64,
    output: Result<ToolOutput, anyhow::Error>,
    has_filter: bool,
    started: Instant,
    python_image_paths: Vec<PathBuf>,
    call_id: &'a str,
    events: &'a mpsc::UnboundedSender<AgentEvent>,
}

async fn finish_tool_output(args: FinishOutputArgs<'_>) -> ToolExecResult {
    let FinishOutputArgs {
        ctx,
        kind,
        payload,
        timeout,
        effective_timeout,
        output,
        has_filter,
        started,
        python_image_paths,
        call_id,
        events,
    } = args;
    let max_output_bytes = ctx.budgets.max_output_bytes;
    match output {
        Ok(tool_output) => {
            let failed = tool_output.promoted_job_id.is_none()
                && (tool_output.timed_out || tool_output.exit_code != Some(0));
            let mut attached_images = Vec::new();
            let mut image_notes = Vec::new();
            if !python_image_paths.is_empty() {
                if let Some(ref store) = ctx.attachment_store {
                    for path in python_image_paths.iter().take(MAX_IMAGES_PER_TURN) {
                        match store.ingest_file(path, &ctx.workdir) {
                            Ok(att) => attached_images.push(att),
                            Err(err) => {
                                let note = format!(
                                    "[h.attach_image('{}') failed: {err:#}]",
                                    path.display()
                                );
                                debug_log::log("tool.image", &note);
                                image_notes.push(note);
                            }
                        }
                    }
                } else {
                    image_notes
                        .push("[h.attach_image skipped: attachment store unavailable]".to_string());
                }
            }
            let (mut formatted, summary) = if kind == ToolKind::Skill {
                let text = if failed {
                    tool_output.stderr.clone()
                } else {
                    tool_output.stdout.clone()
                };
                (text, None)
            } else if has_filter {
                let filtered = ctx
                    .components
                    .filter_command_output(payload, &tool_output, max_output_bytes, &ctx.workdir)
                    .await;
                (filtered.llm_text, filtered.summary)
            } else {
                (tool_output.format_for_llm(), None)
            };
            if let Some(job_id) = tool_output.promoted_job_id {
                formatted = format!(
                    "Foreground timeout after {timeout}s: command promoted to background job={job_id}. It is still running; inspect with: harness jobs log {job_id} | harness jobs wait {job_id} --timeout <secs>\n{formatted}"
                );
            } else if tool_output.timed_out {
                formatted = inject_timeout_hint(formatted, kind, timeout);
            }
            if !image_notes.is_empty() {
                if !formatted.ends_with('\n') {
                    formatted.push('\n');
                }
                formatted.push_str(&image_notes.join("\n"));
            }
            let formatted = if ctx.explicit_max_output_bytes.is_some() || kind == ToolKind::Skill {
                formatted
            } else {
                let inline_cap = derive_inline_tool_output_bytes(ctx.budgets.context_window)
                    .min(max_output_bytes)
                    .max(256);
                offload_inline_tool_output(&formatted, inline_cap, kind.name())
            };
            if debug_log::is_enabled() {
                debug_log::log(
                    "tool.result",
                    &format!(
                        "kind={} elapsed={}ms exit_code={:?} timed_out={} raw_stdout={}B raw_stderr={}B llm_text={}B summary={:?}",
                        kind.name(),
                        started.elapsed().as_millis(),
                        tool_output.exit_code,
                        tool_output.timed_out,
                        tool_output.stdout.len(),
                        tool_output.stderr.len(),
                        formatted.len(),
                        summary
                    ),
                );
                if !tool_output.stdout.is_empty() {
                    debug_log::log_block("tool.raw_stdout", kind.name(), &tool_output.stdout);
                }
                if !tool_output.stderr.is_empty() {
                    debug_log::log_block("tool.raw_stderr", kind.name(), &tool_output.stderr);
                }
                if has_filter {
                    debug_log::log_block("tool.filtered_llm", kind.name(), &formatted);
                }
            }
            let ui_output = if tool_output.stdout.len() > max_output_bytes
                || tool_output.stderr.len() > max_output_bytes
            {
                ToolOutput {
                    exit_code: tool_output.exit_code,
                    timed_out: tool_output.timed_out,
                    stdout: truncate_output(&tool_output.stdout, max_output_bytes),
                    stderr: truncate_output(&tool_output.stderr, max_output_bytes),
                    promoted_job_id: tool_output.promoted_job_id,
                }
            } else {
                tool_output
            };
            let timed_out_secs = ui_output.timed_out.then_some(effective_timeout);
            let ui_exit_code = ui_output.exit_code;
            let _ = events.send(AgentEvent::ToolResult {
                kind: ToolRoute::Builtin(kind),
                command: payload.to_string(),
                call_id: call_id.to_string(),
                output: ui_output,
                summary,
                images: attached_images.clone(),
            });
            ctx.hooks
                .run_event(
                    &HookEvent::PostToolUse {
                        tool_name: kind.name().to_string(),
                        tool_input: payload.to_string(),
                        tool_response: formatted.clone(),
                        exit_code: ui_exit_code,
                        duration_ms: started.elapsed().as_millis() as u64,
                    },
                    &ctx.workdir,
                )
                .await;
            ToolExecResult {
                text: formatted,
                failed,
                timed_out_secs,
                images: attached_images,
            }
        }
        Err(err) => {
            let err_text = format!("Error: {err:#}");
            debug_log::log(
                "tool.error",
                &format!(
                    "kind={} elapsed={}ms err={err_text}",
                    kind.name(),
                    started.elapsed().as_millis()
                ),
            );
            let _ = events.send(AgentEvent::ToolResult {
                kind: ToolRoute::Builtin(kind),
                command: payload.to_string(),
                call_id: call_id.to_string(),
                output: ToolOutput {
                    exit_code: None,
                    timed_out: false,
                    stdout: String::new(),
                    stderr: err_text.clone(),
                    promoted_job_id: None,
                },
                summary: None,
                images: Vec::new(),
            });
            ToolExecResult {
                text: err_text,
                failed: true,
                timed_out_secs: None,
                images: Vec::new(),
            }
        }
    }
}

fn spawn_elicitation_forwarder(
    events: mpsc::UnboundedSender<AgentEvent>,
    mut requests: mpsc::Receiver<ElicitExchange>,
    server: String,
    tool: String,
) {
    tokio::spawn(async move {
        while let Some((request, reply)) = requests.recv().await {
            if events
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

pub(super) async fn execute_tool_call<C: Provider>(
    agent: &mut Agent<C>,
    route: ToolRoute,
    payload: &str,
    timeout: u64,
    call_id: &str,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> ToolExecResult {
    match route {
        ToolRoute::Builtin(kind) => {
            execute_builtin_tool_call(agent, kind, payload, timeout, call_id, events).await
        }
        ToolRoute::Mcp { .. } => {
            execute_mcp_tool_call(agent, &route, payload, timeout, call_id, events).await
        }
    }
}

/// Run one foreground bash command through the owned context, so a
/// read-only batch can execute concurrently. Chunk events are tagged
/// with `call_id` so concurrent output stays attributable.
pub(super) async fn execute_bash_tool(
    ctx: &ToolExecContext,
    payload: &str,
    timeout: u64,
    call_id: &str,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> ToolExecResult {
    let route = ToolRoute::Builtin(ToolKind::Bash);
    let effective_timeout = timeout.clamp(1, MAX_TIMEOUT_SECS);
    let _ = events.send(AgentEvent::Executing {
        kind: route.clone(),
        command: payload.to_string(),
        call_id: call_id.to_string(),
    });
    let started = Instant::now();
    let max_output_bytes = ctx.budgets.max_output_bytes;
    let has_filter = ctx.components.has_filter_for_command(payload);
    let capture_limit = if has_filter {
        max_output_bytes.max(FILTER_RAW_CAPTURE_BYTES)
    } else {
        max_output_bytes
    };
    debug_log::log_block(
        "tool.exec",
        &format!(
            "kind=bash timeout={}s requested_timeout={}s has_filter={has_filter} capture_limit={capture_limit}",
            effective_timeout, timeout
        ),
        payload,
    );

    struct AbortFwdOnDrop(Option<tokio::task::JoinHandle<()>>);
    impl AbortFwdOnDrop {
        async fn finish(mut self) {
            if let Some(handle) = self.0.take() {
                let _ = handle.await;
            }
        }
    }
    impl Drop for AbortFwdOnDrop {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                handle.abort();
            }
        }
    }

    let (chunk_tx, mut chunk_rx) = mpsc::unbounded_channel::<String>();
    let events_fwd = events.clone();
    let call_id_fwd = call_id.to_string();
    let fwd_task = AbortFwdOnDrop(Some(tokio::spawn(async move {
        while let Some(chunk) = chunk_rx.recv().await {
            let _ = events_fwd.send(AgentEvent::ToolOutputChunk {
                call_id: call_id_fwd.clone(),
                chunk,
            });
        }
    })));
    let opts = BashExecOptions {
        promote_on_timeout: true,
        cancel: Some(ctx.cancel.clone()),
        timeout_secs: timeout,
        max_output_bytes: capture_limit,
        extra_path_dirs: ctx.components.extra_path_dirs().to_vec(),
        chunk_tx: Some(chunk_tx),
        jobs_dir: Some(ctx.jobs_dir.clone()),
        kill_process_group_on_drop: true,
    };
    let res = execute_bash_with_options(payload, &ctx.workdir, opts).await;
    fwd_task.finish().await;
    finish_tool_output(FinishOutputArgs {
        ctx,
        kind: ToolKind::Bash,
        payload,
        timeout,
        effective_timeout,
        output: res,
        has_filter,
        started,
        python_image_paths: Vec::new(),
        call_id,
        events,
    })
    .await
}

pub(super) fn notify_finished_jobs<C: Provider>(
    agent: &mut Agent<C>,
    events: &mpsc::UnboundedSender<AgentEvent>,
) {
    let newly_finished = agent.jobs.take_newly_finished();
    if agent.expectations.is_some() {
        let jobs_dir = agent.jobs.jobs_dir();
        let mut all_jobs = agent.jobs.all().cloned().collect::<Vec<_>>();
        all_jobs.sort_by_key(|job| job.id);
        for job in all_jobs {
            if agent.observed_finished_jobs.contains(&job.id) {
                continue;
            }
            let meta = jobs::refresh_job_meta(&jobs_dir, job);
            observe_finished_job(agent, meta);
        }
    }

    for meta in newly_finished {
        let exit_code = match &meta.state {
            jobs::JobState::Done { exit_code } => *exit_code,
            _ => None,
        };
        debug_log::log(
            "tool.job",
            &format!("job {} finished: {}", meta.id, meta.state.label()),
        );
        let _ = events.send(AgentEvent::JobFinished {
            id: meta.id,
            exit_code,
            command: meta.command,
        });
    }
}

pub(super) fn observe_finished_job<C: Provider>(
    agent: &mut Agent<C>,
    meta: crate::tool::jobs::meta::JobMeta,
) {
    if meta.state.is_running() || agent.observed_finished_jobs.contains(&meta.id) {
        return;
    }
    agent.observed_finished_jobs.insert(meta.id);
    if let Some(expectations) = &mut agent.expectations {
        expectations.observe_background_job(&meta.command, &meta.state);
    }
}

pub(super) fn offload_inline_tool_output(
    formatted: &str,
    inline_cap: usize,
    label: &str,
) -> String {
    if formatted.len() <= inline_cap {
        return formatted.to_string();
    }
    let lines = formatted.lines().count();
    let spill_path_display = if let Some(existing) = extract_existing_spill_path(formatted) {
        existing.to_string()
    } else {
        let Some(path) = next_spill_log_path(&format!("{label}-inline")) else {
            return truncate_output(formatted, inline_cap);
        };
        let capped = if formatted.len() > MAX_SPILL_BYTES {
            &formatted[..floor_char_boundary(formatted, MAX_SPILL_BYTES)]
        } else {
            formatted
        };
        if std::fs::write(&path, capped).is_err() {
            return truncate_output(formatted, inline_cap);
        }
        path.display().to_string()
    };
    let footer = format!(
        "\n... [tool output offloaded to {} ({} bytes, {} lines); inspect slices via bash/execute_code]",
        spill_path_display,
        formatted.len(),
        lines
    );
    let preview_budget = inline_cap.saturating_sub(footer.len());
    if preview_budget < 128 {
        return format!(
            "[tool output offloaded to {} ({} bytes, {} lines); inspect slices via bash/execute_code]",
            spill_path_display,
            formatted.len(),
            lines
        );
    }
    let head_budget = preview_budget / 2;
    let tail_budget = preview_budget - head_budget;
    let raw_head_end = floor_char_boundary(formatted, head_budget);
    let head_end = formatted[..raw_head_end]
        .rfind('\n')
        .filter(|&pos| pos >= head_budget / 2)
        .unwrap_or(raw_head_end);
    let mut raw_tail_start =
        floor_char_boundary(formatted, formatted.len().saturating_sub(tail_budget));
    while raw_tail_start < formatted.len() && !formatted.is_char_boundary(raw_tail_start) {
        raw_tail_start += 1;
    }
    let tail_start = formatted[raw_tail_start..]
        .find('\n')
        .filter(|&rel| rel <= tail_budget / 2)
        .map(|rel| raw_tail_start + rel + 1)
        .unwrap_or(raw_tail_start);
    if head_end >= tail_start {
        return formatted.to_string();
    }
    format!(
        "{}\n... [truncated middle]{}\n{}",
        &formatted[..head_end],
        footer,
        &formatted[tail_start..]
    )
}

pub(super) fn push_tool_message<C: Provider>(
    agent: &mut Agent<C>,
    call_id: impl Into<String>,
    content: impl Into<String>,
) {
    let msg = Message::tool(call_id, content);
    agent.context_tokens = agent
        .context_tokens
        .saturating_add(estimate_message_tokens(&msg));
    agent.record_message(&msg);
}
