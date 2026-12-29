use std::num::NonZeroUsize;
use std::time::Duration;
use tokio::sync::mpsc;

use crate::config::GOAL_MAX_TURNS;
use crate::debug_log;
use crate::goal::{
    build_goal_initial_prompt_with_tasks_and_decisions,
    build_goal_nudge_prompt_with_tasks_and_decisions,
    build_post_compaction_prompt_with_tasks_and_decisions, build_verification_failed_prompt,
    parse_goal_signal, GoalOutcome, GoalSignal,
};
use crate::model_limits::ContextWindowSource;
use crate::tasks::task_context_budget_bytes;
use crate::tool::ToolOutput;

use super::compaction::{CompactionMode, CompactionOutcome, CompactionPolicy};
use super::turn::{run_turn_inner, TurnOutcome};
use super::{Agent, AgentEvent};
use crate::image::ImageAttachment;
use crate::llm::{Message, MessageRole};
use harness_providers::Provider;

pub fn collect_trail_entries(
    messages: &[Message],
    seen: &mut std::collections::HashSet<String>,
) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .filter_map(Message::text)
        .filter(|content| content.contains("[!SUMMARY]"))
        .filter(|content| seen.insert(content.to_string()))
        .map(str::to_string)
        .collect()
}

const IDLE_GOAL_ROUNDS: usize = 3;
const GOAL_JOB_WAIT_SECS: u64 = 300;

pub struct GoalInput<'a> {
    pub objective: &'a str,
    pub initial_images: &'a [ImageAttachment],
    pub verify_code: Option<&'a str>,
}

pub async fn run_goal<C: Provider>(
    agent: &mut Agent<C>,
    objective: &str,
    verify_code: Option<&str>,
    max_iterations: Option<NonZeroUsize>,
    compact_tokens: u64,
    compact_message_count: usize,
    events: mpsc::UnboundedSender<AgentEvent>,
) -> GoalOutcome {
    run_goal_with_images(
        agent,
        GoalInput {
            objective,
            initial_images: &[],
            verify_code,
        },
        max_iterations,
        compact_tokens,
        compact_message_count,
        events,
    )
    .await
}

pub async fn run_goal_with_images<C: Provider>(
    agent: &mut Agent<C>,
    input: GoalInput<'_>,
    max_iterations: Option<NonZeroUsize>,
    compact_tokens: u64,
    compact_message_count: usize,
    events: mpsc::UnboundedSender<AgentEvent>,
) -> GoalOutcome {
    let GoalInput {
        objective,
        initial_images,
        verify_code,
    } = input;
    let max_label = max_iterations
        .map(|m| m.to_string())
        .unwrap_or_else(|| "unlimited".to_string());
    debug_log::log(
        "agent.goal",
        &format!("starting goal max_iterations={max_label} objective={objective}"),
    );
    let _ = events.send(AgentEvent::GoalStarted {
        objective: objective.to_string(),
        max_iterations,
    });

    let mut prompt = build_goal_initial_prompt_with_tasks_and_decisions(
        objective,
        verify_code,
        agent.tasks_enabled,
        agent.decisions_enabled,
    );
    let goal_turn_limit = NonZeroUsize::new(agent.max_turns.unwrap_or(GOAL_MAX_TURNS));
    let mut idle_rounds = 0usize;
    let mut iteration = 0usize;
    loop {
        match max_iterations {
            Some(limit) if iteration >= limit.get() => break,
            _ => iteration += 1,
        }
        debug_log::log(
            "agent.goal",
            &format!(
                "iteration {iteration}{}",
                max_iterations.map(|m| format!("/{m}")).unwrap_or_default()
            ),
        );
        let _ = events.send(AgentEvent::GoalIteration {
            iteration,
            max_iterations,
        });

        let effective_compact_tokens =
            if compact_tokens > 0 && agent.budgets.source == ContextWindowSource::RuntimeLearned {
                compact_tokens.min(agent.budgets.compact_tokens)
            } else {
                compact_tokens
            };
        let goal_policy = CompactionPolicy {
            compact_tokens: effective_compact_tokens,
            compact_message_count,
        };
        if agent.needs_compaction_for_incoming(goal_policy, &prompt) {
            let _ = events.send(AgentEvent::GoalCompacting);
            if let CompactionOutcome::Compacted { summary } = agent
                .compact_with_mode(
                    CompactionMode::GoalBetweenIterations { objective },
                    true,
                    &events,
                )
                .await
            {
                let task_ctx = (agent.tasks_enabled && !agent.tasks.is_empty()).then(|| {
                    agent
                        .tasks
                        .format_for_context(task_context_budget_bytes(agent.budgets.context_window))
                });
                let decision_ctx = (agent.decisions_enabled
                    && !agent.decisions.entries().is_empty())
                .then(|| {
                    agent
                        .decisions
                        .format_for_context(task_context_budget_bytes(agent.budgets.context_window))
                });
                prompt = build_post_compaction_prompt_with_tasks_and_decisions(
                    objective,
                    &summary,
                    verify_code,
                    agent.tasks_enabled,
                    task_ctx.as_deref(),
                    agent.decisions_enabled,
                    decision_ctx.as_deref(),
                );
            }
        }

        let turn_images: &[ImageAttachment] = if iteration == 1 { initial_images } else { &[] };
        match run_turn_inner(
            agent,
            &prompt,
            turn_images,
            goal_turn_limit,
            goal_policy,
            CompactionMode::GoalMidTurn {
                objective,
                verify_code,
            },
            &events,
        )
        .await
        {
            TurnOutcome::Aborted(reason) => {
                agent.refresh_snapshot();
                let _ = events.send(AgentEvent::TurnFinished);
                return GoalOutcome::Blocked(reason);
            }
            TurnOutcome::DoomLoop(reason) => {
                agent.refresh_snapshot();
                let _ = events.send(AgentEvent::GoalBlocked(reason.clone()));
                let _ = events.send(AgentEvent::TurnFinished);
                return GoalOutcome::Blocked(reason);
            }
            TurnOutcome::Interrupted => {
                agent.refresh_snapshot();
                let _ = events.send(AgentEvent::TurnFinished);
                return GoalOutcome::Blocked("Step interrupted".to_string());
            }
            TurnOutcome::Completed(result) => match parse_goal_signal(&result.text) {
                Some(GoalSignal::Complete(summary)) => {
                    if let Some(code) = verify_code {
                        let _ = events.send(AgentEvent::GoalVerifying);
                        let verify_timeout = agent
                            .components
                            .timeout_for_command(code, agent.default_timeout)
                            .map_or(agent.default_timeout, |t| t.max(agent.default_timeout));
                        let verify_opts = crate::tool::BashExecOptions {
                            timeout_secs: verify_timeout,
                            max_output_bytes: agent.budgets.max_output_bytes,
                            extra_path_dirs: agent.components.extra_path_dirs().to_vec(),
                            chunk_tx: None,
                            jobs_dir: None,
                            kill_process_group_on_drop: true,
                            promote_on_timeout: false,
                            cancel: None,
                        };
                        let cancel = agent.cancel.clone();
                        let verify_res = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                                let reason = "Goal verification cancelled by user.".to_string();
                                agent.refresh_snapshot();
                                let _ = events.send(AgentEvent::GoalBlocked(reason.clone()));
                                let _ = events.send(AgentEvent::TurnFinished);
                                return GoalOutcome::Blocked(reason);
                            }
                            res = crate::tool::execute_bash_with_options(
                                code,
                                &agent.workdir,
                                verify_opts,
                            ) => res,
                        };
                        let verify_out = match verify_res {
                            Ok(out) => out,
                            Err(err) => ToolOutput {
                                exit_code: None,
                                timed_out: false,
                                stdout: String::new(),
                                stderr: format!("Verification error: {err:#}"),

                                promoted_job_id: None,
                            },
                        };
                        if verify_out.exit_code == Some(0) && !verify_out.timed_out {
                            agent.refresh_snapshot();
                            let _ = events.send(AgentEvent::GoalCompleted(summary.clone()));
                            let _ = events.send(AgentEvent::TurnFinished);
                            return GoalOutcome::Completed(summary);
                        }
                        prompt = build_verification_failed_prompt(&verify_out);
                    } else {
                        agent.refresh_snapshot();
                        let _ = events.send(AgentEvent::GoalCompleted(summary.clone()));
                        let _ = events.send(AgentEvent::TurnFinished);
                        return GoalOutcome::Completed(summary);
                    }
                }
                Some(GoalSignal::Blocked(reason)) => {
                    agent.refresh_snapshot();
                    let _ = events.send(AgentEvent::GoalBlocked(reason.clone()));
                    let _ = events.send(AgentEvent::TurnFinished);
                    return GoalOutcome::Blocked(reason);
                }
                None => {
                    agent.jobs.reconcile_from_disk();
                    if agent.jobs.has_running() {
                        let waiting = agent.jobs.active().map(|j| j.id).collect::<Vec<_>>();
                        let label = waiting
                            .iter()
                            .map(|id| id.to_string())
                            .collect::<Vec<_>>()
                            .join(", ");
                        debug_log::log(
                            "agent.goal",
                            &format!("awaiting background jobs [{label}] before nudging"),
                        );
                        let cancel = agent.cancel.clone();
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                                let reason = "Goal cancelled while awaiting background jobs.".to_string();
                                agent.refresh_snapshot();
                                let _ = events.send(AgentEvent::GoalBlocked(reason.clone()));
                                let _ = events.send(AgentEvent::TurnFinished);
                                return GoalOutcome::Blocked(reason);
                            }
                            () = agent.jobs.wait_all(Duration::from_secs(GOAL_JOB_WAIT_SECS)) => {
                                agent.jobs.reconcile_from_disk();
                            }
                        }
                        continue;
                    }
                    if result.used_tools {
                        idle_rounds = 0;
                    } else {
                        idle_rounds += 1;
                        if idle_rounds >= IDLE_GOAL_ROUNDS {
                            let reason = format!(
                                    "Goal stalled: {idle_rounds} consecutive iterations used no tools and emitted no completion signal."
                                );
                            agent.refresh_snapshot();
                            let _ = events.send(AgentEvent::GoalBlocked(reason.clone()));
                            let _ = events.send(AgentEvent::TurnFinished);
                            return GoalOutcome::Blocked(reason);
                        }
                    }
                    prompt = build_goal_nudge_prompt_with_tasks_and_decisions(
                        iteration,
                        max_iterations,
                        objective,
                        agent.tasks_enabled,
                        agent.decisions_enabled,
                    );
                }
            },
        }
    }

    agent.refresh_snapshot();
    let _ = events.send(AgentEvent::GoalBlocked(format!(
        "Reached maximum iterations ({max_label}) without completing the goal."
    )));
    let _ = events.send(AgentEvent::TurnFinished);
    GoalOutcome::MaxIterationsReached
}

#[cfg(test)]
mod trail_tests {
    use super::*;
    use crate::llm::Message;

    fn msg(role: MessageRole, content: Option<&str>) -> Message {
        Message {
            role,
            content: content.map(|s| crate::llm::MessageContent::Text(s.to_string())),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    #[test]
    fn collects_only_assistant_summaries_once() {
        let messages = vec![
            msg(MessageRole::User, Some("do it")),
            msg(
                MessageRole::Assistant,
                Some("[!SUMMARY] first\nproof: tests green"),
            ),
            msg(
                MessageRole::Assistant,
                Some("[!SUMMARY] first\nproof: tests green"),
            ),
            msg(
                MessageRole::Assistant,
                Some("[!SUMMARY] second\nproof: clippy clean"),
            ),
            msg(MessageRole::Tool, Some("[!SUMMARY] not from assistant")),
        ];
        let mut seen = std::collections::HashSet::new();
        assert_eq!(
            collect_trail_entries(&messages, &mut seen),
            vec![
                "[!SUMMARY] first\nproof: tests green".to_string(),
                "[!SUMMARY] second\nproof: clippy clean".to_string(),
            ]
        );
    }
}
