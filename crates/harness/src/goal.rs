//! Headless `--goal` mode: run the agent goal loop and print progress to stdout.

use std::collections::HashSet;
use std::io::{self, IsTerminal, Write};
use std::num::NonZeroUsize;
use tokio::sync::mpsc;

use crate::events;
use harness_agent::agent::{Agent, AgentEvent, AgentHandle, ApprovalDecision};
use harness_agent::goal::GoalOutcome;
use harness_agent::herdr::{format_approval_message, HerdrReporter, HerdrSnapshot, HerdrState};
use harness_agent::image::ImageAttachment;
use harness_agent::osc::{BlockedKind, Osc7501Reporter, OscStatus};
use harness_agent::session::{build_session_title_prompt, Session, SessionStore};
use harness_agent::tasks::TaskStore;
use harness_providers::Provider;

#[derive(Default)]
pub struct HeadlessGoalConfig<'a> {
    pub objective: &'a str,
    pub model: String,
    pub initial_images: Vec<ImageAttachment>,
    pub verify_code: Option<&'a str>,
    pub max_iterations: Option<NonZeroUsize>,
    pub compact_tokens: u64,
    pub compact_message_count: usize,
    pub initial_session: Option<Session>,
    pub session_store: Option<SessionStore>,
    pub json_output: bool,
    pub event_handler: Option<fn(&AgentEvent)>,
}

pub async fn run_headless_goal<C: Provider + 'static>(
    mut agent: Agent<C>,
    config: HeadlessGoalConfig<'_>,
) -> i32 {
    let HeadlessGoalConfig {
        objective,
        model,
        initial_images,
        verify_code,
        max_iterations,
        compact_tokens,
        compact_message_count,
        initial_session,
        session_store,
        json_output,
        event_handler,
    } = config;
    let (tx, mut rx) = mpsc::unbounded_channel::<AgentEvent>();
    let mut herdr = HerdrReporter::from_env();
    herdr.report(HerdrSnapshot::state_only(HerdrState::Working));
    let mut osc_status = if !json_output && io::stdout().is_terminal() {
        Osc7501Reporter::enabled()
    } else {
        Osc7501Reporter::disabled()
    };
    osc_status.report(&mut io::stdout(), OscStatus::Working { msg: None });

    let mut active_session =
        initial_session.unwrap_or_else(|| Session::new(model, agent.workdir().clone()));
    agent.bind_task_session(active_session.id.clone(), TaskStore::global().ok());
    agent.bind_decision_session(
        active_session.id.clone(),
        harness_agent::decisions::DecisionStore::global().ok(),
    );
    let actor = AgentHandle::spawn(agent, tx);
    let (cancel, mut goal_rx) = actor.submit_goal(
        objective.to_string(),
        initial_images,
        verify_code.map(str::to_string),
        max_iterations,
        compact_tokens,
        compact_message_count,
    );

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
                cancel.cancel();
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), &mut goal_rx).await;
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
                    events::emit_json_event(&AgentEvent::Checkpoint {
                        turn_idx,
                        context_tokens,
                    });
                    save_headless_checkpoint(&actor, &mut active_session, &session_store);
                }
                AgentEvent::TurnFinished => {
                    events::emit_json_event(&AgentEvent::TurnFinished);
                    break;
                }
                other => {
                    if let Some(handler) = event_handler {
                        handler(&other);
                    } else {
                        events::emit_json_event(&other);
                    }
                }
            }
            continue;
        }

        match ev {
            AgentEvent::UserShellDone { .. }
            | AgentEvent::BackgroundTaskFinished { .. }
            | AgentEvent::RequestElicitation { .. } => {}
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
                let read_fut = tokio::time::timeout(
                    wait_dur,
                    tokio::task::spawn_blocking(|| {
                        let mut line = String::new();
                        io::stdin().read_line(&mut line).map(|_| line)
                    }),
                );
                let decision = tokio::select! {
                    biased;
                    _ = &mut ctrl_c => {
                        interrupted = true;
                        cancel.cancel();
                        let _ = reply.send(ApprovalDecision::Decline);
                        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), &mut goal_rx).await;
                        break;
                    }
                    read_res = read_fut => match read_res {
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
                    },
                };
                herdr.report(HerdrSnapshot::state_only(HerdrState::Working));
                osc_status.report(&mut io::stdout(), OscStatus::Working { msg: None });
                let _ = reply.send(decision);
            }
            AgentEvent::Executing { kind, command, .. } => {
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
                images,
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
                if !images.is_empty() {
                    for img in &images {
                        println!("[image] {}", img.format_badge());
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
                    harness_agent::goal::display_summary(&summary)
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
                save_headless_checkpoint(&actor, &mut active_session, &session_store);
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
            AgentEvent::TasksUpdated(tasks) => {
                if stdout_needs_newline {
                    println!();
                    stdout_needs_newline = false;
                }
                let done = tasks.done_count();
                let total = tasks.total();
                let remaining = tasks.remaining_count();
                match tasks.current_item() {
                    Some(item) => {
                        let status_msg = format!("{done}/{total}: {}", item.title);
                        println!(
                            "[tasks] {done}/{total} done · ▶ #{} {} ({remaining} left)",
                            item.id, item.title
                        );
                        osc_status.report(
                            &mut io::stdout(),
                            OscStatus::Working {
                                msg: Some(status_msg),
                            },
                        );
                    }
                    None => {
                        println!("[tasks] {done}/{total} done ({remaining} left)");
                        osc_status.report(&mut io::stdout(), OscStatus::Working { msg: None });
                    }
                }
            }
            AgentEvent::DecisionsUpdated(decisions) => {
                if let Some(latest) = decisions.entries().last() {
                    if stdout_needs_newline {
                        println!();
                        stdout_needs_newline = false;
                    }
                    let summary = latest.decision.as_deref().unwrap_or("");
                    let suffix = if latest.needs_human_approval() {
                        " (pending HITL)"
                    } else {
                        ""
                    };
                    println!("[decision] {}: {summary}{suffix}", latest.id);
                }
            }
            AgentEvent::TurnFinished => break,
            AgentEvent::Thinking
            | AgentEvent::ReasoningDelta(_)
            | AgentEvent::ToolOutputChunk { .. }
            | AgentEvent::UsageUpdated(_)
            | AgentEvent::ContextUpdated { .. }
            | AgentEvent::AutoApproveChanged(_)
            | AgentEvent::Message(_)
            | AgentEvent::McpAuthFinished { .. }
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
        save_headless_checkpoint(&actor, &mut active_session, &session_store);
        osc_status.clear(&mut io::stdout());
        herdr.release().await;
        return 130;
    }

    let goal_result = goal_rx.await;

    maybe_generate_headless_title(&mut active_session, &session_store, objective, &actor).await;

    if !json_output {
        let mut seen = HashSet::new();
        let snap = actor.snapshot();
        let entries = harness_agent::agent::collect_trail_entries(&snap.messages, &mut seen);
        print!("{}", harness_agent::goal::format_goal_trail(&entries));
        if !snap.decisions.entries().is_empty() {
            println!("\n{}", snap.decisions.to_markdown());
        }
    }

    let exit_code = match goal_result {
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
    save_headless_checkpoint(&actor, &mut active_session, &session_store);
    herdr.release().await;
    exit_code
}

/// Ask the model for a short session title after the goal loop; failures are silent.
async fn maybe_generate_headless_title(
    session: &mut Session,
    session_store: &Option<SessionStore>,
    objective: &str,
    actor: &AgentHandle,
) {
    let Some(store) = session_store else {
        return;
    };
    let prompt = build_session_title_prompt(objective);
    let Some(raw) = actor.side_channel_completion(prompt).await else {
        return;
    };
    if session.set_generated_title(&raw).is_some() {
        let _ = store.save(session);
    }
}

fn save_headless_checkpoint(
    actor: &AgentHandle,
    session: &mut Session,
    session_store: &Option<SessionStore>,
) {
    let Some(store) = session_store else {
        return;
    };
    let snapshot = actor.snapshot();
    session.log = snapshot.log;
    let _ = store.save(session);
}
