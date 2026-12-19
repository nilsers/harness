//! Headless `--goal` mode: run the agent goal loop and print progress to stdout.

use std::io::{self, IsTerminal, Write};
use std::num::NonZeroUsize;
use std::sync::{Arc, RwLock};
use tokio::sync::mpsc;

use crate::agent::{run_goal, Agent, AgentEvent, ApprovalDecision};
use crate::goal::GoalOutcome;
use crate::herdr::{format_approval_message, HerdrReporter, HerdrSnapshot, HerdrState};
use crate::llm::{LlmClient, Message};
use crate::osc::{BlockedKind, Osc7501Reporter, OscStatus};
use crate::session::{build_session_title_prompt, Session, SessionStore};
use crate::tool::jobs::{JobCommand, DEFAULT_JOB_TIMEOUT_SECS};

#[derive(Default)]
pub struct HeadlessGoalConfig<'a> {
    pub objective: &'a str,
    pub verify_code: Option<&'a str>,
    pub max_iterations: Option<NonZeroUsize>,
    pub compact_tokens: u64,
    pub compact_message_count: usize,
    pub initial_session: Option<Session>,
    pub session_store: Option<SessionStore>,
    pub json_output: bool,
}

#[allow(clippy::print_stdout)]
fn emit_json_event(ev: &AgentEvent) {
    let payload = match ev {
        AgentEvent::GoalStarted {
            objective,
            max_iterations,
        } => serde_json::json!({
            "type": "goal_started",
            "objective": objective,
            "max_iterations": max_iterations.map(|m| m.get()),
        }),
        AgentEvent::GoalIteration {
            iteration,
            max_iterations,
        } => serde_json::json!({
            "type": "goal_iteration",
            "iteration": iteration,
            "max_iterations": max_iterations.map(|m| m.get()),
        }),
        AgentEvent::GoalCompacting => serde_json::json!({ "type": "goal_compacting" }),
        AgentEvent::ContextCompacted { before, after } => serde_json::json!({
            "type": "context_compacted",
            "before": before,
            "after": after,
        }),
        AgentEvent::GoalVerifying => serde_json::json!({ "type": "goal_verifying" }),
        AgentEvent::AssistantDelta(delta) => serde_json::json!({
            "type": "assistant_delta",
            "delta": delta,
        }),
        AgentEvent::AssistantMessage(text) => serde_json::json!({
            "type": "assistant_message",
            "text": text,
        }),
        AgentEvent::AssistantMessageDone => serde_json::json!({ "type": "assistant_message_done" }),
        AgentEvent::Executing { kind, command } => serde_json::json!({
            "type": "executing",
            "tool": kind.display_name(),
            "command": command,
        }),
        AgentEvent::ToolResult {
            kind,
            output,
            summary,
            ..
        } => serde_json::json!({
            "type": "tool_result",
            "tool": kind.display_name(),
            "exit_code": output.exit_code,
            "timed_out": output.timed_out,
            "stdout": output.stdout,
            "stderr": output.stderr,
            "summary": summary,
        }),
        AgentEvent::ToolDeclined { kind, .. } => serde_json::json!({
            "type": "tool_declined",
            "tool": kind.display_name(),
        }),
        AgentEvent::ToolBlockedInPlanMode {
            kind,
            command,
            reason,
        } => serde_json::json!({
            "type": "tool_blocked_plan",
            "tool": kind.display_name(),
            "command": command,
            "reason": reason,
        }),
        AgentEvent::ToolBlockedByHook { tool_name, reason } => serde_json::json!({
            "type": "tool_blocked_hook",
            "tool": tool_name,
            "reason": reason,
        }),
        AgentEvent::GoalCompleted(summary) => serde_json::json!({
            "type": "goal_completed",
            "summary": crate::goal::display_summary(summary),
        }),
        AgentEvent::GoalBlocked(reason) => serde_json::json!({
            "type": "goal_blocked",
            "reason": reason,
        }),
        AgentEvent::Error(err) => serde_json::json!({
            "type": "error",
            "error": err,
        }),
        AgentEvent::Checkpoint {
            turn_idx,
            context_tokens,
        } => serde_json::json!({
            "type": "checkpoint",
            "turn_idx": turn_idx,
            "context_tokens": context_tokens,
        }),
        AgentEvent::JobFinished {
            id,
            exit_code,
            command,
        } => serde_json::json!({
            "type": "job_finished",
            "id": id,
            "exit_code": exit_code,
            "command": command,
        }),
        AgentEvent::CodeIndexFinished { result } => match result {
            Ok(summary) => serde_json::json!({
                "type": "code_index_finished",
                "ok": true,
                "summary": summary,
            }),
            Err(error) => serde_json::json!({
                "type": "code_index_finished",
                "ok": false,
                "error": error,
            }),
        },
        AgentEvent::TurnFinished => serde_json::json!({ "type": "turn_finished" }),
        _ => return,
    };
    println!("{payload}");
}

#[allow(clippy::print_stdout, clippy::print_stderr)]
pub async fn run_headless_goal<C: LlmClient + 'static>(
    mut agent: Agent<C>,
    config: HeadlessGoalConfig<'_>,
) -> i32 {
    let HeadlessGoalConfig {
        objective,
        verify_code,
        max_iterations,
        compact_tokens,
        compact_message_count,
        initial_session,
        session_store,
        json_output,
    } = config;
    let snapshot = agent.messages_snapshot();
    let (tx, mut rx) = mpsc::unbounded_channel::<AgentEvent>();
    let obj = objective.to_string();
    let verify = verify_code.map(str::to_string);
    let mut herdr = HerdrReporter::from_env();
    herdr.report(HerdrSnapshot::state_only(HerdrState::Working));
    let mut osc_status = if !json_output && io::stdout().is_terminal() {
        Osc7501Reporter::enabled()
    } else {
        Osc7501Reporter::disabled()
    };
    osc_status.report(&mut io::stdout(), OscStatus::Working { msg: None });

    let title_client = Arc::clone(&agent.client);
    let mut active_session =
        initial_session.unwrap_or_else(|| Session::new(agent.model.clone(), agent.workdir.clone()));
    let handle = tokio::spawn(async move {
        run_goal(
            &mut agent,
            &obj,
            verify.as_deref(),
            max_iterations,
            compact_tokens,
            compact_message_count,
            tx,
        )
        .await
    });

    let mut streamed_any = false;
    let mut stdout_needs_newline = false;
    let mut interrupted = false;
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    loop {
        let ev = tokio::select! {
            biased;
            _ = &mut ctrl_c => {
                interrupted = true;
                handle.abort();
                break;
            }
            maybe_ev = rx.recv() => match maybe_ev {
                Some(ev) => ev,
                None => break,
            }
        };

        if json_output {
            match ev {
                AgentEvent::RequestApproval {
                    kind,
                    command,
                    reply,
                    ..
                } => {
                    let payload = serde_json::json!({
                        "type": "approval_declined_non_interactive",
                        "tool": kind.display_name(),
                        "command": command,
                        "error": "Approval required in non-interactive/JSON mode; pass --yolo or remove --confirm.",
                    });
                    println!("{payload}");
                    let _ = reply.send(ApprovalDecision::Decline);
                }
                AgentEvent::Checkpoint {
                    turn_idx,
                    context_tokens,
                } => {
                    emit_json_event(&AgentEvent::Checkpoint {
                        turn_idx,
                        context_tokens,
                    });
                    save_headless_checkpoint(&snapshot, &mut active_session, &session_store);
                }
                AgentEvent::TurnFinished => {
                    emit_json_event(&AgentEvent::TurnFinished);
                    break;
                }
                other => {
                    emit_json_event(&other);
                }
            }
            continue;
        }

        match ev {
            AgentEvent::UserShellDone { .. } => {}
            AgentEvent::GoalStarted {
                objective,
                max_iterations,
            } => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                let label = max_iterations
                    .map(|m| {
                        if m.get() == 1 {
                            "max 1 iteration".to_string()
                        } else {
                            format!("max {m} iterations")
                        }
                    })
                    .unwrap_or_else(|| "unlimited iterations".to_string());
                println!("[goal] Starting ({label}): {objective}");
            }
            AgentEvent::GoalIteration {
                iteration,
                max_iterations,
            } => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                let iter_label = match max_iterations {
                    Some(max) => format!("{iteration}/{max}"),
                    None => format!("{iteration}"),
                };
                println!("\n[goal] === Iteration {iter_label} ===");
            }
            AgentEvent::GoalCompacting => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                println!("[goal] Compacting conversation history...");
            }
            AgentEvent::ContextCompacted { before, after } => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                println!("[context] Compacted {before} messages into {after}.");
            }
            AgentEvent::GoalVerifying => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                println!("[goal] Running verification check...");
            }
            AgentEvent::AssistantDelta(delta) => {
                print!("{delta}");
                let _ = io::stdout().flush();
                streamed_any = true;
                stdout_needs_newline = !delta.ends_with('\n');
            }
            AgentEvent::AssistantMessageDone => {
                if streamed_any {
                    if stdout_needs_newline {
                        println!();
                        stdout_needs_newline = false;
                    }
                    streamed_any = false;
                }
            }
            AgentEvent::AssistantMessage(text) => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                println!("{text}");
            }
            AgentEvent::RequestApproval {
                kind,
                command,
                timeout_secs,
                warning,
                background,
                reply,
            } => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                if !io::stdin().is_terminal() {
                    eprintln!(
                        "[{}] Approval required in non-interactive mode (declining). Pass --yolo or remove --confirm.",
                        kind.display_name()
                    );
                    let _ = reply.send(ApprovalDecision::Decline);
                    continue;
                }
                if let Some(warn) = warning {
                    println!("\n[HIGH RISK] {warn}");
                }
                if background.is_some() {
                    println!("\n[background job]");
                }
                let approval_msg = format_approval_message(kind.clone(), &command);
                herdr.report(HerdrSnapshot::state_only(HerdrState::Blocked {
                    message: Some(approval_msg.clone()),
                }));
                osc_status.report(
                    &mut io::stdout(),
                    OscStatus::Blocked {
                        kind: BlockedKind::Permission,
                        msg: Some(approval_msg),
                    },
                );
                println!(
                    "\n[{}] (timeout {timeout_secs}s):\n{command}",
                    kind.display_name()
                );
                print!("Approve? [y/N/a(ll)]: ");
                let _ = io::stdout().flush();
                let wait_dur = std::time::Duration::from_secs(timeout_secs.max(1));
                let read_res = tokio::time::timeout(
                    wait_dur,
                    tokio::task::spawn_blocking(|| {
                        let mut line = String::new();
                        io::stdin().read_line(&mut line).map(|_| line)
                    }),
                )
                .await;
                let decision = match read_res {
                    Ok(Ok(Ok(line))) => match line.trim().to_ascii_lowercase().as_str() {
                        "y" | "yes" => ApprovalDecision::Approve,
                        "a" | "all" => ApprovalDecision::ApproveAll,
                        _ => ApprovalDecision::Decline,
                    },
                    Err(_) => {
                        eprintln!("\n[approval] Timed out after {timeout_secs}s; declining.");
                        ApprovalDecision::Decline
                    }
                    _ => ApprovalDecision::Decline,
                };
                herdr.report(HerdrSnapshot::state_only(HerdrState::Working));
                osc_status.report(&mut io::stdout(), OscStatus::Working { msg: None });
                let _ = reply.send(decision);
            }
            AgentEvent::Executing { kind, command } => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                let first_line = command.lines().next().unwrap_or("");
                println!("[{}] {first_line}", kind.display_name());
            }
            AgentEvent::ToolResult {
                kind,
                output,
                summary,
                ..
            } => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                let status = if output.timed_out {
                    "TIMED OUT".to_string()
                } else {
                    format!(
                        "exit {}",
                        output
                            .exit_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "signal".to_string())
                    )
                };
                println!("[{}] ({status})", kind.display_name());
                if let Some(summary_text) = summary {
                    println!("{summary_text}");
                } else {
                    if !output.stdout.is_empty() {
                        print!("{}", output.stdout);
                        let _ = io::stdout().flush();
                        stdout_needs_newline = !output.stdout.ends_with('\n');
                    }
                    if !output.stderr.is_empty() {
                        eprint!("{}", output.stderr);
                        let _ = io::stderr().flush();
                    }
                }
            }
            AgentEvent::ToolDeclined { kind, .. } => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                println!("[{}] Declined by user.", kind.display_name());
            }
            AgentEvent::ToolBlockedInPlanMode {
                kind,
                command,
                reason,
            } => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                println!("[{}] BLOCKED (PLAN): {reason}", kind.display_name());
                println!("  Command: {command}");
            }
            AgentEvent::ToolBlockedByHook { tool_name, reason } => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                println!("[{tool_name}] BLOCKED (HOOK): {reason}");
            }
            AgentEvent::GoalCompleted(summary) => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                println!(
                    "\n[goal] COMPLETED: {}",
                    crate::goal::display_summary(&summary)
                );
            }
            AgentEvent::GoalBlocked(reason) => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                eprintln!("\n[goal] BLOCKED: {reason}");
            }
            AgentEvent::Error(err) => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                eprintln!("[error] {err}");
            }
            AgentEvent::Checkpoint {
                turn_idx,
                context_tokens,
            } => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                println!("[checkpoint] turn {turn_idx}, context ~{context_tokens} tokens");
                save_headless_checkpoint(&snapshot, &mut active_session, &session_store);
            }
            AgentEvent::JobFinished {
                id,
                exit_code,
                command,
            } => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                let code = exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".to_string());
                println!(
                    "[job {id}] finished (exit {code}): {}",
                    command.lines().next().unwrap_or("")
                );
            }
            AgentEvent::TurnFinished => break,
            AgentEvent::Thinking
            | AgentEvent::ReasoningDelta(_)
            | AgentEvent::ToolOutputChunk(_)
            | AgentEvent::UsageUpdated(_)
            | AgentEvent::ContextUpdated { .. }
            | AgentEvent::AutoApproveChanged(_)
            | AgentEvent::Message(_)
            | AgentEvent::McpAuthFinished { .. }
            | AgentEvent::CodeIndexFinished { .. }
            | AgentEvent::UpgradeAvailable { .. }
            | AgentEvent::ProgressNudge { .. } => {}
        }
    }

    if interrupted {
        if !json_output {
            eprintln!("\n[goal] Interrupted (SIGINT); saving checkpoint.");
        } else {
            println!("{}", serde_json::json!({ "type": "interrupted" }));
        }
        save_headless_checkpoint(&snapshot, &mut active_session, &session_store);
        osc_status.clear(&mut io::stdout());
        herdr.release().await;
        return 130;
    }

    maybe_generate_headless_title(
        &mut active_session,
        &session_store,
        objective,
        &title_client,
    )
    .await;

    let exit_code = match handle.await {
        Ok(GoalOutcome::Completed(summary)) => {
            osc_status.report(&mut io::stdout(), OscStatus::Done { msg: Some(summary) });
            0
        }
        Ok(GoalOutcome::Blocked(reason)) => {
            osc_status.report(&mut io::stdout(), OscStatus::Error { msg: Some(reason) });
            1
        }
        _ => {
            osc_status.report(
                &mut io::stdout(),
                OscStatus::Error {
                    msg: Some("Goal failed".to_string()),
                },
            );
            1
        }
    };
    save_headless_checkpoint(&snapshot, &mut active_session, &session_store);
    herdr.release().await;
    exit_code
}

/// Ask the model for a short session title after the goal loop; failures are silent.
async fn maybe_generate_headless_title<C: LlmClient + 'static>(
    session: &mut Session,
    session_store: &Option<SessionStore>,
    objective: &str,
    client: &Arc<C>,
) {
    let Some(store) = session_store else {
        return;
    };
    let prompt = build_session_title_prompt(objective);
    let messages = vec![
        Message::system("You generate concise session titles. Reply with only the title."),
        Message::user(prompt),
    ];
    let raw = match client.chat_completion(&messages, &[]).await {
        Ok(resp) => resp
            .choices
            .into_iter()
            .next()
            .and_then(|c| c.message.content),
        Err(_) => None,
    };
    let Some(raw) = raw else {
        return;
    };
    if session.set_generated_title(&raw).is_some() {
        let _ = store.save(session);
    }
}

fn save_headless_checkpoint(
    snapshot: &Arc<RwLock<Arc<Vec<Message>>>>,
    session: &mut Session,
    session_store: &Option<SessionStore>,
) {
    let Some(store) = session_store else {
        return;
    };
    let messages = match snapshot.read() {
        Ok(guard) => guard.clone(),
        Err(_) => return,
    };
    session.messages = (*messages).clone();
    let _ = store.save(session);
}

pub fn try_build_jobs_command(
    args: &crate::config::JobsArgs,
) -> Result<JobCommand<'static>, String> {
    let action = args.action.trim().to_ascii_lowercase();
    match action.as_str() {
        "list" => Ok(JobCommand::List),
        "log" => args
            .id
            .map(|id| JobCommand::Log {
                id,
                tail: args.tail.clamp(1, 1024 * 1024),
            })
            .ok_or_else(|| {
                "Missing job id for `harness jobs log <id>`.\nUsage: harness jobs <list|log|wait|kill> [id]"
                    .to_string()
            }),
        "wait" => args
            .id
            .map(|id| JobCommand::Wait {
                id,
                timeout_secs: args.timeout.unwrap_or(DEFAULT_JOB_TIMEOUT_SECS),
            })
            .ok_or_else(|| {
                "Missing job id for `harness jobs wait <id>`.\nUsage: harness jobs <list|log|wait|kill> [id]"
                    .to_string()
            }),
        "kill" => args
            .id
            .map(|id| JobCommand::Kill { id })
            .ok_or_else(|| {
                "Missing job id for `harness jobs kill <id>`.\nUsage: harness jobs <list|log|wait|kill> [id]"
                    .to_string()
            }),
        other => Err(format!(
            "Unknown jobs action '{other}'.\nUsage: harness jobs <list|log|wait|kill> [id]"
        )),
    }
}

#[allow(clippy::needless_pass_by_value)]
pub fn build_jobs_command(args: &crate::config::JobsArgs) -> JobCommand<'static> {
    try_build_jobs_command(args).unwrap_or(JobCommand::Parse {
        raw: "harness jobs list",
    })
}

#[allow(clippy::print_stdout, clippy::print_stderr)]
pub async fn run_mcp_subcommand(
    mcp_args: &crate::config::McpArgs,
    workdir: &std::path::Path,
    override_path: Option<&std::path::Path>,
    env_filter: Option<&str>,
    cred_store: Arc<crate::mcp::oauth::CredentialStore>,
) -> i32 {
    use crate::config::McpCommands;
    use crate::mcp::config::{load_mcp_configs, HttpAuth, McpServerSpec};
    use crate::mcp::McpManager;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::sync::oneshot;

    match mcp_args.command.as_ref().unwrap_or(&McpCommands::List) {
        McpCommands::List => {
            let manager = match McpManager::from_config_with_store(
                workdir,
                override_path,
                env_filter,
                cred_store,
            )
            .await
            {
                Ok(m) => m,
                Err(err) => {
                    eprintln!("Failed to load MCP configs: {err:#}");
                    return 1;
                }
            };
            let reports = manager.server_details().await;
            if reports.is_empty() {
                println!(
                    "No MCP servers configured. Add entries to ~/.harness/mcp.json or .harness/mcp.json."
                );
            } else {
                for r in &reports {
                    let mut flags = Vec::new();
                    if r.requires_approval {
                        flags.push("requires-approval");
                    }
                    if r.read_only {
                        flags.push("read-only");
                    }
                    let flag_suffix = if flags.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", flags.join(", "))
                    };
                    println!("{} — {}{flag_suffix}", r.name, r.status);
                    for tool in &r.tools {
                        println!("  {tool}");
                    }
                }
            }
            manager.shutdown().await;
            0
        }
        McpCommands::Login {
            name,
            no_browser,
            timeout,
        } => {
            let configs = match load_mcp_configs(workdir, override_path, None) {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("Failed to load MCP configs: {err:#}");
                    return 1;
                }
            };
            let target_name = name.trim();
            let Some(cfg) = configs.into_iter().find(|c| c.name == target_name) else {
                eprintln!("MCP server '{target_name}' not found in configuration.");
                return 1;
            };
            let manager = McpManager::from_configs_with_stores(
                vec![cfg],
                cred_store,
                crate::mcp::oauth::TrustStore::global(),
            )
            .await;
            let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<String>();
            let progress_task = tokio::spawn(async move {
                while let Some(msg) = progress_rx.recv().await {
                    println!("{msg}");
                }
            });

            let (paste_tx, paste_rx) = oneshot::channel::<String>();
            let stdin_task = tokio::spawn(async move {
                let mut lines = BufReader::new(tokio::io::stdin()).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let _ = paste_tx.send(trimmed.to_string());
                    break;
                }
            });

            let login_res = manager
                .login_server(
                    target_name,
                    !*no_browser,
                    Duration::from_secs((*timeout).max(5)),
                    Some(progress_tx),
                    Some(paste_rx),
                    None,
                )
                .await;
            stdin_task.abort();
            let _ = progress_task.await;
            manager.shutdown().await;

            match login_res {
                Ok(tool_count) => {
                    println!("Signed in to '{target_name}' ({tool_count} tools available).");
                    0
                }
                Err(err) => {
                    eprintln!("Failed to sign in to '{target_name}': {err:#}");
                    1
                }
            }
        }
        McpCommands::Logout { name } => {
            let configs = match load_mcp_configs(workdir, override_path, None) {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("Failed to load MCP configs: {err:#}");
                    return 1;
                }
            };
            let target_name = name.trim();
            let Some(cfg) = configs.into_iter().find(|c| c.name == target_name) else {
                eprintln!("MCP server '{target_name}' not found in configuration.");
                return 1;
            };
            match cfg.spec {
                McpServerSpec::Http {
                    url,
                    auth: HttpAuth::OAuth,
                    ..
                } => match cred_store.remove(&cfg.name, &url) {
                    Ok(true) => {
                        println!("Signed out of '{target_name}'.");
                        0
                    }
                    Ok(false) => {
                        println!("No stored OAuth credentials for '{target_name}'.");
                        0
                    }
                    Err(err) => {
                        eprintln!("Failed to remove credentials for '{target_name}': {err:#}");
                        1
                    }
                },
                McpServerSpec::Http {
                    auth: HttpAuth::StaticHeader,
                    ..
                } => {
                    eprintln!(
                        "MCP server '{target_name}' uses a static Authorization header in mcp.json."
                    );
                    1
                }
                McpServerSpec::Stdio { .. } => {
                    eprintln!(
                        "MCP server '{target_name}' uses stdio transport and has no OAuth credentials."
                    );
                    1
                }
            }
        }
        McpCommands::Trust { name } => {
            let configs = match load_mcp_configs(workdir, override_path, None) {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("Failed to load MCP configs: {err:#}");
                    return 1;
                }
            };
            let target_name = name.trim();
            let Some(cfg) = configs.into_iter().find(|c| c.name == target_name) else {
                eprintln!("MCP server '{target_name}' not found in configuration.");
                return 1;
            };
            if cfg.source.trusted_by_default() {
                println!(
                    "MCP server '{target_name}' comes from the global config and is already trusted."
                );
                return 0;
            }
            let trust_store = crate::mcp::oauth::TrustStore::global();
            let fingerprint = crate::mcp::config::server_fingerprint(&cfg);
            match trust_store.trust(&cfg.name, &fingerprint) {
                Ok(()) => println!(
                    "Trusted MCP server '{target_name}' — its process may launch on the next run."
                ),
                Err(err) => {
                    eprintln!("Failed to store trust for '{target_name}': {err:#}");
                    return 1;
                }
            }
            0
        }
        McpCommands::Untrust { name } => {
            let trust_store = crate::mcp::oauth::TrustStore::global();
            let target_name = name.trim();
            match trust_store.untrust(target_name) {
                Ok(true) => {
                    println!(
                        "Removed trust for MCP server '{target_name}' — its process will not launch automatically until trusted again."
                    );
                    0
                }
                Ok(false) => {
                    println!("No stored trust record for MCP server '{target_name}'.");
                    0
                }
                Err(err) => {
                    eprintln!("Failed to remove trust for '{target_name}': {err:#}");
                    1
                }
            }
        }
    }
}

#[allow(clippy::print_stdout, clippy::print_stderr)]
pub async fn run_code_subcommand(
    args: &crate::config::CodeArgs,
    workdir: &std::path::Path,
    max_output_bytes: usize,
) -> i32 {
    use crate::code::format as code_format;
    use crate::code::CodeWorkspace;
    use crate::config::CodeCommands;

    let ws = CodeWorkspace::with_options(
        workdir.to_path_buf(),
        args.backend.into(),
        args.scip_index.clone(),
    );
    let json = args.json;
    let result: Result<String, String> = match &args.command {
        CodeCommands::Status => {
            let status = ws.status();
            Ok(match json {
                true => code_format::to_json_pretty(&status),
                false => code_format::format_status(&status),
            })
        }
        CodeCommands::Map { path, limit } => match ws.map(path.as_deref(), *limit) {
            Ok(map) => Ok(match json {
                true => code_format::to_json_pretty(&map),
                false => code_format::format_repo_map(&map),
            }),
            Err(err) => Err(format!("{err:#}")),
        },
        CodeCommands::Outline { file, limit } => match ws.outline(file, *limit) {
            Ok(outline) => Ok(match json {
                true => code_format::to_json_pretty(&outline),
                false => code_format::format_outline(&outline),
            }),
            Err(err) => Err(format!("{err:#}")),
        },
        CodeCommands::Show { target, max_lines } => {
            let parsed = match crate::config::parse_show_target(target) {
                Some(parsed) => parsed,
                None => {
                    return {
                        eprintln!(
                            "invalid show target '{target}': expected file:symbol or file:line"
                        );
                        1
                    };
                }
            };
            let selector = match parsed.1 {
                crate::config::CodeShowTarget::Line(line) => {
                    crate::code::model::ShowSelector::Line(line)
                }
                crate::config::CodeShowTarget::Symbol(symbol) => {
                    crate::code::model::ShowSelector::Symbol(symbol)
                }
            };
            match ws.show(&parsed.0, &selector, *max_lines) {
                Ok(slice) => Ok(match json {
                    true => code_format::to_json_pretty(&slice),
                    false => code_format::format_symbol_slice(&slice),
                }),
                Err(err) => Err(format!("{err:#}")),
            }
        }
        CodeCommands::Search { query, limit } => match ws.search(query, *limit) {
            Ok(result) => Ok(match json {
                true => code_format::to_json_pretty(&result),
                false => code_format::format_search(&result),
            }),
            Err(err) => Err(format!("{err:#}")),
        },
        CodeCommands::Def { target } => {
            let target = match crate::config::parse_locate_target(target) {
                Some(crate::config::CodeLocateTarget::Location { path, line, col }) => {
                    crate::code::model::DefTarget::Location { path, line, col }
                }
                Some(_) => crate::code::model::DefTarget::Symbol(target.to_string()),
                None => crate::code::model::DefTarget::Symbol(target.to_string()),
            };
            match ws.def(&target) {
                Ok(result) => Ok(match json {
                    true => code_format::to_json_pretty(&result),
                    false => code_format::format_def(&result),
                }),
                Err(err) => Err(format!("{err:#}")),
            }
        }
        CodeCommands::Refs {
            target,
            role,
            limit,
        } => match ws.refs(target, (*role).into(), *limit) {
            Ok(result) => Ok(match json {
                true => code_format::to_json_pretty(&result),
                false => code_format::format_refs(&result),
            }),
            Err(err) => Err(format!("{err:#}")),
        },
        CodeCommands::Impls { target, limit } => match ws.impls(target, *limit) {
            Ok(result) => Ok(match json {
                true => code_format::to_json_pretty(&result),
                false => code_format::format_impls(&result),
            }),
            Err(err) => Err(format!("{err:#}")),
        },
        CodeCommands::Check { files } => match ws.check(files) {
            Ok(result) => {
                let text = match json {
                    true => code_format::to_json_pretty(&result),
                    false => code_format::format_syntax_check(&result),
                };
                Ok(text)
            }
            Err(err) => Err(format!("{err:#}")),
        },
        CodeCommands::Index {
            indexer,
            timeout,
            out,
            list_indexers,
            incremental,
        } => {
            if *list_indexers {
                let detected = crate::code::scip::indexer::detect_indexers(workdir);
                let custom = crate::code::scip::indexer::custom_indexers(workdir);
                let text = code_format::format_indexer_list(&detected, &custom);
                return emit_code_text(&text, json, max_output_bytes);
            }
            let opts = crate::code::scip::indexer::IndexRunOptions {
                indexer: indexer.clone(),
                timeout_secs: *timeout,
                out: out.clone(),
                strategy: if *incremental {
                    crate::code::scip::indexer::Strategy::ReindexOnSourceChange
                } else {
                    crate::code::scip::indexer::Strategy::FullOnly
                },
            };
            match crate::code::scip::indexer::run_indexers(workdir, opts).await {
                Ok(report) => {
                    let text = code_format::format_index_run_report(&report);
                    return emit_code_text(&text, json, max_output_bytes);
                }
                Err(err) => return emit_code_err(&format!("{err:#}")),
            }
        }
    };
    match result {
        Ok(text) => emit_code_text(&text, json, max_output_bytes),
        Err(err) => emit_code_err(&err),
    }
}

#[allow(clippy::print_stdout, clippy::print_stderr)]
fn emit_code_text(text: &str, _json: bool, max_output_bytes: usize) -> i32 {
    use crate::tool::truncate_output;
    println!("{}", truncate_output(text, max_output_bytes));
    0
}

#[allow(clippy::print_stdout, clippy::print_stderr)]
fn emit_code_err(err: &str) -> i32 {
    eprintln!("code error: {err}");
    1
}
