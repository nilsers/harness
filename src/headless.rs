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
use crate::session::{Session, SessionStore};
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
