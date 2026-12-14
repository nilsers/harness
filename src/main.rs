mod agent;
mod components;
mod config;
mod debug_log;
mod goal;
mod guardrails;
mod herdr;
mod llm;
mod markdown;
mod model_limits;
mod osc;
mod plan;
mod prefs;
mod session;
mod skills;
mod theme;
mod tool;
mod tui;
mod ui;
mod upgrade;

use anyhow::Result;
use clap::Parser;
use std::io::{self, IsTerminal, Write};
use std::num::NonZeroUsize;
use std::sync::{Arc, RwLock};
use tokio::sync::mpsc;

use crate::agent::{Agent, AgentEvent, ExecutionMode, SharedExecutionMode};
use crate::components::{runner::run_component, ComponentRegistry};
use crate::config::{Config, SubCommand, DEFAULT_OPENAI_MODEL};
use crate::goal::GoalOutcome;
use crate::herdr::{
    format_approval_message, HerdrReporter, HerdrResumeDefaults, HerdrSnapshot, HerdrState,
};
use crate::llm::{LlmClient, Message, ModelEntry, OpenAiClient};
use crate::model_limits::DEFAULT_MAX_OUTPUT_BYTES_CAP;
use crate::osc::{BlockedKind, Osc7501Reporter, OscStatus};
use crate::prefs::PrefsStore;
use crate::session::{format_relative_age, Session, SessionStore};
use crate::tool::jobs::{run_job_command, JobCommand, DEFAULT_JOB_TIMEOUT_SECS};

#[allow(clippy::print_stdout, clippy::print_stderr)]
#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();

    let config = Config::parse();

    if let Some(log_path) = config.resolved_debug_log_path() {
        let actual_path = debug_log::init(log_path)?;
        debug_log::log(
            "startup",
            &format!(
                "harness v{} pid={} workdir={} base_url={} mlx={} stream={} confirm={} timeout={}s max_turns={} max_output_bytes={:?} context_window={:?} compact_tokens={:?} debug_log={}",
                env!("CARGO_PKG_VERSION"),
                std::process::id(),
                config.resolved_workdir().display(),
                config.resolved_base_url(),
                config.mlx,
                config.streaming_enabled(),
                config.confirm,
                config.timeout,
                config.max_turns,
                config.max_output_bytes,
                config.context_window,
                config.compact_tokens,
                actual_path.display()
            ),
        );
    }

    if let Some(SubCommand::Jobs(ref jobs_args)) = config.command {
        let cmd = build_jobs_command(jobs_args);
        let output = run_job_command(cmd).await;
        println!("{output}");
        return Ok(());
    }

    if let Some(SubCommand::Upgrade(ref upgrade_args)) = config.command {
        match upgrade::run_upgrade(
            upgrade_args.check,
            upgrade_args.version.as_deref(),
            upgrade_args.force,
        )
        .await?
        {
            upgrade::UpgradeOutcome::AlreadyUpToDate { current, latest } => {
                println!("harness v{current} is already up to date (latest: v{latest}).");
            }
            upgrade::UpgradeOutcome::UpdateAvailable { current, latest } => {
                println!(
                    "Update available: v{latest} (current: v{current}). Run `harness upgrade` to install."
                );
            }
            upgrade::UpgradeOutcome::Upgraded { from, to, exe_path } => {
                println!(
                    "Upgraded harness from v{from} to v{to} ({}).",
                    exe_path.display()
                );
            }
        }
        return Ok(());
    }

    if let Some(SubCommand::Run(ref run_args)) = config.command {
        let workdir = config.resolved_workdir();
        let registry = ComponentRegistry::load(&workdir);

        if run_args.list || run_args.name.is_none() {
            let list = registry.list();
            if list.is_empty() {
                println!(
                    "No components configured. Create .harness/components.json or executable scripts in .harness/bin/."
                );
            } else {
                for spec in list {
                    let ro = if registry.is_read_only_component(&spec.name) {
                        " [read-only]"
                    } else {
                        ""
                    };
                    let desc = if spec.description.is_empty() {
                        spec.command.as_deref().unwrap_or("composite component")
                    } else {
                        spec.description.as_str()
                    };
                    println!("{:<16} {desc}{ro}", spec.name);
                }
            }
            return Ok(());
        }

        let name = run_args.name.as_deref().unwrap_or_default();
        let res = run_component(
            &registry,
            name,
            &run_args.extra_args,
            run_args.raw,
            &workdir,
            config.timeout,
            config
                .max_output_bytes
                .unwrap_or(DEFAULT_MAX_OUTPUT_BYTES_CAP),
        )
        .await?;
        print!("{}", res.output);
        if res.exit_code != 0 {
            std::process::exit(res.exit_code);
        }
        return Ok(());
    }

    let session_store = SessionStore::global().ok();

    if config.sessions {
        let store = SessionStore::global()?;
        let list = store.list()?;
        if list.is_empty() {
            println!("No saved sessions in ~/.harness/sessions.");
        } else {
            for s in list {
                let age = format_relative_age(s.updated_at);
                println!(
                    "{}  ({age}, {} msgs, {})  {}",
                    s.id, s.message_count, s.model, s.title
                );
            }
        }
        return Ok(());
    }

    if let Some(ref rename_spec) = config.rename {
        let store = SessionStore::global()?;
        let parts: Vec<&str> = rename_spec.splitn(2, ' ').collect();
        if parts.len() != 2 {
            eprintln!("Usage: harness --rename '<session_id_or_prefix> <new title>'");
            return Ok(());
        }
        let (id_or_prefix, new_title) = (parts[0], parts[1]);
        match store.rename(id_or_prefix, new_title) {
            Ok(()) => {
                println!("Session '{}' renamed to '{}'.", id_or_prefix, new_title);
            }
            Err(err) => {
                eprintln!("Failed to rename session: {}", err);
                return Ok(());
            }
        }
        return Ok(());
    }

    let workdir = config.resolved_workdir();
    let initial_session = if let Some(ref id) = config.resume {
        let store = SessionStore::global()?;
        Some(store.load(id)?)
    } else if config.continue_session {
        let store = SessionStore::global()?;
        Some(store.load_latest_for_workdir(&workdir)?)
    } else {
        None
    };

    let base_url = config.resolved_base_url();
    let prefs_store = PrefsStore::global().ok();
    let saved_prefs = prefs_store
        .as_ref()
        .and_then(|s| s.load().ok())
        .unwrap_or_default();

    let mut discovered_entries: Vec<ModelEntry> = Vec::new();
    let model = match config.explicit_model() {
        Some(m) => m,
        None => match saved_prefs.model_for(&base_url) {
            Some(saved) => saved.to_string(),
            None if config.mlx => {
                let (first, entries) =
                    OpenAiClient::fetch_first_model_entry(&base_url, config.api_key.as_deref())
                        .await?;
                discovered_entries = entries;
                first
            }
            None => DEFAULT_OPENAI_MODEL.to_string(),
        },
    };
    let reasoning_effort = config.reasoning_effort.or(saved_prefs.reasoning_effort);
    let icon_mode = config.icons.or(saved_prefs.icon_mode).unwrap_or_default();

    let mode = SharedExecutionMode::new(if config.auto_approve() {
        ExecutionMode::Auto
    } else {
        ExecutionMode::Confirm
    });
    let workdir_display = workdir.display().to_string();

    let client = Arc::new(OpenAiClient::new(
        base_url.clone(),
        config.api_key.clone(),
        model.clone(),
        reasoning_effort,
    ));
    if !discovered_entries.is_empty() {
        client.seed_reported_context_windows(&discovered_entries);
    }
    let mut agent = Agent::new(client, &config, mode);
    if !saved_prefs.context_windows_by_model.is_empty() {
        agent.seed_context_window_prefs(saved_prefs.context_windows_by_model.clone());
    }
    let resolved_budgets = agent.budgets();
    if debug_log::is_enabled() {
        debug_log::log(
            "startup",
            &format!(
                "resolved model={model} context_window={} ({}) compact_tokens={} max_output_bytes={} reasoning_effort={reasoning_effort:?} mode={:?} resumed_session={}",
                resolved_budgets.context_window,
                resolved_budgets.source,
                resolved_budgets.compact_tokens,
                resolved_budgets.max_output_bytes,
                agent.execution_mode(),
                initial_session.as_ref().map(|s| s.id.as_str()).unwrap_or("none")
            ),
        );
        debug_log::log_block(
            "startup.system_prompt",
            "resolved system prompt",
            agent.system_prompt_text(),
        );
    }
    if let Some(ref session) = initial_session {
        agent.load_messages(session.messages.clone());
        agent.set_cumulative_tokens(session.usage.total_tokens);
    }

    if let Some(objective) = config.goal.clone() {
        if let Some(path) = debug_log::log_path() {
            println!("[debug] Logging to {}", path.display());
        }
        let goal_compact_tokens = agent.budgets().compact_tokens;
        let exit_code = run_headless_goal(
            agent,
            HeadlessGoalConfig {
                objective: &objective,
                verify_code: config.verify.as_deref(),
                max_iterations: config.max_goal_iterations_limit(),
                compact_tokens: goal_compact_tokens,
                compact_message_count: config.compact_message_count,
                initial_session: initial_session.clone(),
                session_store: session_store.clone(),
            },
        )
        .await;
        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        return Ok(());
    }

    let initial_mode = agent.execution_mode();
    let initial_budgets = agent.budgets();
    let herdr_resume_defaults = HerdrResumeDefaults::from_config(&config);
    tui::run(
        agent,
        tui::TuiOptions {
            model,
            workdir,
            workdir_display,
            is_mlx: config.mlx,
            mode: initial_mode,
            max_goal_iterations: config.max_goal_iterations_limit(),
            budgets: initial_budgets,
            compact_message_count: config.compact_message_count,
            session_store,
            prefs_store,
            base_url,
            initial_session,
            theme: config.theme,
            icon_mode,
            check_for_updates: !config.no_update_check,
            herdr_resume_defaults,
        },
    )
    .await
}

#[derive(Default)]
struct HeadlessGoalConfig<'a> {
    objective: &'a str,
    verify_code: Option<&'a str>,
    max_iterations: Option<NonZeroUsize>,
    compact_tokens: u64,
    compact_message_count: usize,
    initial_session: Option<Session>,
    session_store: Option<SessionStore>,
}

#[allow(clippy::print_stdout, clippy::print_stderr)]
async fn run_headless_goal<C: LlmClient + 'static>(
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
                let approval_msg = format_approval_message(kind, &command);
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
                println!("\n[{}] (timeout {timeout_secs}s):\n{command}", kind.name());
                print!("Approve? [y/N/a(ll)]: ");
                let _ = io::stdout().flush();
                let mut line = String::new();
                let decision = if io::stdin().read_line(&mut line).is_ok() {
                    match line.trim().to_ascii_lowercase().as_str() {
                        "y" | "yes" => agent::ApprovalDecision::Approve,
                        "a" | "all" => agent::ApprovalDecision::ApproveAll,
                        _ => agent::ApprovalDecision::Decline,
                    }
                } else {
                    agent::ApprovalDecision::Decline
                };
                herdr.report(HerdrSnapshot::state_only(HerdrState::Working));
                osc_status.report(&mut io::stdout(), OscStatus::Working { msg: None });
                let _ = reply.send(decision);
            }
            AgentEvent::Executing { kind, command } => {
                let first_line = command.lines().next().unwrap_or("");
                println!("[{}] {first_line}", kind.name());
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
                println!("[{}] ({status})", kind.name());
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
                println!("[{}] Declined by user.", kind.name());
            }
            AgentEvent::ToolBlockedInPlanMode {
                kind,
                command,
                reason,
            } => {
                println!("[{}] BLOCKED (PLAN): {reason}", kind.name());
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
            | AgentEvent::UpgradeAvailable { .. } => {}
        }
    }

    save_headless_checkpoint(&snapshot, &initial_session, &session_store);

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
    herdr.release().await;
    exit_code
}

#[allow(clippy::needless_pass_by_value)]
fn build_jobs_command(args: &crate::config::JobsArgs) -> JobCommand<'static> {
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
