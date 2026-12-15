//! Headless `--goal` mode: run the agent goal loop and print progress to stdout.

use std::io::{self, IsTerminal, Write};
use std::num::NonZeroUsize;
use std::sync::{Arc, RwLock};
use tokio::sync::mpsc;

use crate::agent::{Agent, AgentEvent, ApprovalDecision};
use crate::config::DEFAULT_OPENAI_MODEL;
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
    } = config;
    let snapshot = agent.messages_snapshot();
    let (tx, mut rx) = mpsc::unbounded_channel::<AgentEvent>();
    let obj = objective.to_string();
    let verify = verify_code.map(str::to_string);
    let mut herdr = HerdrReporter::from_env();
    herdr.report(HerdrSnapshot::state_only(HerdrState::Working));
    let mut osc_status = if io::stdout().is_terminal() {
        Osc7501Reporter::enabled()
    } else {
        Osc7501Reporter::disabled()
    };
    osc_status.report(&mut io::stdout(), OscStatus::Working { msg: None });

    let title_client = Arc::clone(&agent.client);
    let handle = tokio::spawn(async move {
        agent
            .run_goal(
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
    while let Some(ev) = rx.recv().await {
        match ev {
            AgentEvent::GoalStarted {
                objective,
                max_iterations,
            } => {
                let label = max_iterations
                    .map(|m| format!("max {m} iterations"))
                    .unwrap_or_else(|| "unlimited iterations".to_string());
                println!("[goal] Starting ({label}): {objective}");
            }
            AgentEvent::GoalIteration {
                iteration,
                max_iterations,
            } => {
                let iter_label = match max_iterations {
                    Some(max) => format!("{iteration}/{max}"),
                    None => format!("{iteration}"),
                };
                println!("\n[goal] === Iteration {iter_label} ===");
            }
            AgentEvent::GoalCompacting => {
                println!("[goal] Compacting conversation history...");
            }
            AgentEvent::ContextCompacted { before, after } => {
                println!("[context] Compacted {before} messages into {after}.");
            }
            AgentEvent::GoalVerifying => {
                println!("[goal] Running verification check...");
            }
            AgentEvent::AssistantDelta(delta) => {
                print!("{delta}");
                let _ = io::stdout().flush();
                streamed_any = true;
            }
            AgentEvent::AssistantMessageDone => {
                if streamed_any {
                    println!();
                    streamed_any = false;
                }
            }
            AgentEvent::AssistantMessage(text) => {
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
                let mut line = String::new();
                let decision = if io::stdin().read_line(&mut line).is_ok() {
                    match line.trim().to_ascii_lowercase().as_str() {
                        "y" | "yes" => ApprovalDecision::Approve,
                        "a" | "all" => ApprovalDecision::ApproveAll,
                        _ => ApprovalDecision::Decline,
                    }
                } else {
                    ApprovalDecision::Decline
                };
                herdr.report(HerdrSnapshot::state_only(HerdrState::Working));
                osc_status.report(&mut io::stdout(), OscStatus::Working { msg: None });
                let _ = reply.send(decision);
            }
            AgentEvent::Executing { kind, command } => {
                let first_line = command.lines().next().unwrap_or("");
                println!("[{}] {first_line}", kind.display_name());
            }
            AgentEvent::ToolResult {
                kind,
                output,
                summary,
                ..
            } => {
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
                    }
                    if !output.stderr.is_empty() {
                        eprint!("{}", output.stderr);
                    }
                }
            }
            AgentEvent::ToolDeclined { kind, .. } => {
                println!("[{}] Declined by user.", kind.display_name());
            }
            AgentEvent::ToolBlockedInPlanMode {
                kind,
                command,
                reason,
            } => {
                println!("[{}] BLOCKED (PLAN): {reason}", kind.display_name());
                println!("  Command: {command}");
            }
            AgentEvent::GoalCompleted(summary) => {
                println!("\n[goal] COMPLETED: {summary}");
            }
            AgentEvent::GoalBlocked(reason) => {
                eprintln!("\n[goal] BLOCKED: {reason}");
            }
            AgentEvent::Error(err) => {
                eprintln!("[error] {err}");
            }
            AgentEvent::Checkpoint {
                turn_idx,
                context_tokens,
            } => {
                println!("[checkpoint] turn {turn_idx}, context ~{context_tokens} tokens");
                save_headless_checkpoint(&snapshot, &initial_session, &session_store);
            }
            AgentEvent::JobFinished {
                id,
                exit_code,
                command,
            } => {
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
            | AgentEvent::UpgradeAvailable { .. }
            | AgentEvent::ProgressNudge { .. } => {}
        }
    }

    maybe_generate_headless_title(&initial_session, &session_store, objective, &title_client).await;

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
    save_headless_checkpoint(&snapshot, &initial_session, &session_store);
    herdr.release().await;
    exit_code
}

/// Ask the model for a short session title after the goal loop; failures are silent.
async fn maybe_generate_headless_title<C: LlmClient + 'static>(
    initial_session: &Option<Session>,
    session_store: &Option<SessionStore>,
    objective: &str,
    client: &Arc<C>,
) {
    let Some(store) = session_store else {
        return;
    };
    let session_id = match initial_session {
        Some(s) => s.id.clone(),
        None => {
            let mut list = store.list().unwrap_or_default();
            list.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
            match list.first() {
                Some(s) => s.id.clone(),
                None => return,
            }
        }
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
    if let Ok(mut session) = store.load(&session_id) {
        if session.set_generated_title(&raw).is_some() {
            let _ = store.save(&mut session);
        }
    }
}

fn save_headless_checkpoint(
    snapshot: &Arc<RwLock<Arc<Vec<Message>>>>,
    initial_session: &Option<Session>,
    session_store: &Option<SessionStore>,
) {
    let Some(store) = session_store else {
        return;
    };
    let messages = match snapshot.read() {
        Ok(guard) => guard.clone(),
        Err(_) => return,
    };
    let mut session = initial_session.clone().unwrap_or_else(|| {
        Session::new(
            DEFAULT_OPENAI_MODEL.to_string(),
            std::env::current_dir().unwrap_or_default(),
        )
    });
    session.messages = (*messages).clone();
    let _ = store.save(&mut session);
}

#[allow(clippy::needless_pass_by_value)]
pub fn build_jobs_command(args: &crate::config::JobsArgs) -> JobCommand<'static> {
    let action = args.action.trim().to_ascii_lowercase();
    match action.as_str() {
        "list" => JobCommand::List,
        "log" => match args.id {
            Some(id) => JobCommand::Log {
                id,
                tail: args.tail.clamp(1, 1024 * 1024),
            },
            None => JobCommand::Parse {
                raw: "harness jobs list",
            },
        },
        "wait" => match args.id {
            Some(id) => JobCommand::Wait {
                id,
                timeout_secs: args.timeout.unwrap_or(DEFAULT_JOB_TIMEOUT_SECS),
            },
            None => JobCommand::Parse {
                raw: "harness jobs list",
            },
        },
        "kill" => match args.id {
            Some(id) => JobCommand::Kill { id },
            None => JobCommand::Parse {
                raw: "harness jobs list",
            },
        },
        _ => JobCommand::Parse {
            raw: "harness jobs list",
        },
    }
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
