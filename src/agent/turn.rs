use std::borrow::Cow;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{mpsc, oneshot};

use crate::components::{parse_simple_harness_run_component, FILTER_RAW_CAPTURE_BYTES};
use crate::config::DEFAULT_MAX_TURNS;
use crate::debug_log;
use crate::guardrails::{
    classify_command_risk, classify_plan_mode_command, CommandRisk, PlanModeDecision,
};
use crate::hooks::HookEvent;
use crate::llm::{LlmClient, Message, StreamChunk};
use crate::model_limits::ContextWindowSource;
use crate::plan::PLAN_MODE_SYSTEM_ADDENDUM;
use crate::tool::{
    execute_bash_with_options, jobs, sanitize_terminal_output, truncate_output,
    truncate_output_with_spill, BashArgs, BashExecOptions, ExecuteCodeArgs, ToolKind, ToolOutput,
    ToolRoute, MAX_TIMEOUT_SECS,
};

use super::compaction::{
    estimate_message_tokens, estimate_messages_tokens, estimate_tools_tokens,
    is_context_length_error, CompactionMode, CompactionPolicy,
};
use super::loop_detector::{LoopAction, LoopDetector};
use super::mode::ApprovalDecision;
use super::{Agent, AgentEvent, ExecutionMode};

const CHECKPOINT_EVERY_ROUNDS: usize = 5;

pub(super) enum ApprovalOutcome {
    Proceed,
    Declined,
    Aborted,
}

pub(super) enum TurnOutcome {
    Completed(TurnResult),
    DoomLoop(String),
    Aborted(String),
}

#[derive(Debug, Clone)]
pub(super) struct TurnResult {
    pub text: String,
    pub used_tools: bool,
}

pub async fn run_turn_inner<C: LlmClient>(
    agent: &mut Agent<C>,
    user_input: &str,
    max_turns: Option<NonZeroUsize>,
    compaction_policy: CompactionPolicy,
    mid_turn_mode: CompactionMode<'_>,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> TurnOutcome {
    agent.repair_dangling_tool_calls();
    agent.refresh_snapshot();
    if agent.messages.is_empty() {
        agent
            .hooks
            .run_event(&HookEvent::SessionStart, &agent.workdir)
            .await;
    }
    debug_log::log_block(
        "agent.turn",
        &format!(
            "user input (mode={:?}, messages={}, cumulative_tokens={})",
            agent.mode.get(),
            agent.messages.len(),
            agent.cumulative_tokens
        ),
        user_input,
    );
    let initial_tools = agent.refresh_tool_definitions().await;
    let tool_tokens = estimate_tools_tokens(&initial_tools);
    if !agent.warned_tool_schema_budget
        && agent.budgets.context_window > 0
        && tool_tokens > agent.budgets.context_window / 5
    {
        agent.warned_tool_schema_budget = true;
        let pct = (tool_tokens.saturating_mul(100)) / agent.budgets.context_window;
        let warning = format!(
            "Tool schemas consume ~{tool_tokens} tokens ({pct}% of {} context window). Consider filtering MCP servers via HARNESS_MCP.",
            agent.budgets.context_window
        );
        debug_log::log("mcp.budget", &warning);
        let _ = events.send(AgentEvent::Message(warning));
    }
    let user_msg = Message::user(user_input);
    let user_msg_tokens = estimate_message_tokens(&user_msg);
    agent.messages.push(user_msg);
    if agent.context_tokens == 0 {
        agent.context_tokens = estimate_messages_tokens(&agent.messages) + tool_tokens;
    } else {
        agent.context_tokens = agent.context_tokens.saturating_add(user_msg_tokens);
    }

    let mut last_assistant_text = String::new();
    let mut loop_detector = LoopDetector::default();
    agent.progress = crate::agent::progress::ProgressTracker::new();
    let mut poll_log_lens: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();

    let mut turn_idx = 0usize;
    let mut used_tools = false;
    let tools_used_this_round = false;
    loop {
        if agent.progress_updates {
            if let Some(reminder) = agent.progress.check(Instant::now()) {
                let label = match reminder {
                    crate::agent::progress::Reminder::SilentResponseBurst => {
                        "silent-response-burst"
                    }
                    crate::agent::progress::Reminder::SilentDuration => "silent-duration",
                };
                debug_log::log(
                    "agent.progress",
                    &format!(
                        "reminder injected reason={label} sent={}",
                        agent.progress.reminders_sent() + 1
                    ),
                );
                agent
                    .messages
                    .push(Message::user(crate::agent::progress::REMINDER_TEXT));
                agent.context_tokens =
                    agent
                        .context_tokens
                        .saturating_add(estimate_message_tokens(&Message::user(
                            crate::agent::progress::REMINDER_TEXT,
                        )));
                agent.progress.mark_sent();
                let _ = events.send(AgentEvent::ProgressNudge {
                    reminder,
                    sent: agent.progress.reminders_sent(),
                });
            }
        }
        let active_policy = if compaction_policy.compact_tokens > 0
            && agent.budgets.source == ContextWindowSource::RuntimeLearned
        {
            CompactionPolicy {
                compact_tokens: compaction_policy
                    .compact_tokens
                    .min(agent.budgets.compact_tokens),
                compact_message_count: compaction_policy.compact_message_count,
            }
        } else {
            compaction_policy
        };
        if turn_idx > 0 && agent.needs_compaction_with(active_policy) {
            agent.compact_with_mode(mid_turn_mode, true, events).await;
        }
        debug_log::log(
            "agent.turn",
            &format!(
                "round {}{} mode={:?} messages={} context_tokens={} compact_tokens={} context_window={} cumulative_tokens={}",
                turn_idx + 1,
                max_turns
                    .map(|m| format!("/{m}"))
                    .unwrap_or_default(),
                agent.mode.get(),
                agent.messages.len(),
                agent.context_tokens,
                active_policy.compact_tokens,
                agent.budgets.context_window,
                agent.cumulative_tokens
            ),
        );
        if let Some(budget) = agent.max_tokens {
            if agent.cumulative_tokens >= budget {
                let reason = format!(
                    "Token budget exceeded ({} / {} tokens). Stopping.",
                    agent.cumulative_tokens, budget
                );
                let _ = events.send(AgentEvent::Error(reason.clone()));
                return TurnOutcome::Aborted(reason);
            }
        }

        let (assistant_msg, text_content, tool_calls) =
            match run_llm_round(agent, mid_turn_mode, events).await {
                Ok(v) => v,
                Err(outcome) => return outcome,
            };

        agent.messages.push(assistant_msg);

        if !text_content.trim().is_empty() {
            last_assistant_text = text_content.clone();
            agent.progress.observe_text();
        } else {
            agent.progress.note_round_without_text(Instant::now());
        }

        if agent.stream {
            let _ = events.send(AgentEvent::AssistantMessageDone);
        } else if !text_content.trim().is_empty() {
            let _ = events.send(AgentEvent::AssistantMessage(text_content));
        }

        if tool_calls.is_empty() {
            notify_finished_jobs(agent, events);
            if !last_assistant_text.trim().is_empty() {
                agent
                    .hooks
                    .run_event(
                        &HookEvent::Stop {
                            last_assistant_message: last_assistant_text.clone(),
                        },
                        &agent.workdir,
                    )
                    .await;
            }
            return TurnOutcome::Completed(TurnResult {
                text: last_assistant_text.clone(),
                used_tools: used_tools || tools_used_this_round,
            });
        }

        let tools = agent.refresh_tool_definitions().await;
        let mut doom_loop_reason: Option<String> = None;
        let tools_used_this_round = match run_tool_calls(
            agent,
            tool_calls,
            &tools,
            events,
            &mut loop_detector,
            &mut doom_loop_reason,
            &mut poll_log_lens,
        )
        .await
        {
            Ok(v) => v,
            Err(outcome) => return outcome,
        };

        if let Some(reason) = doom_loop_reason {
            return TurnOutcome::DoomLoop(reason);
        }

        if tools_used_this_round {
            used_tools = true;
        }

        if (turn_idx + 1).is_multiple_of(CHECKPOINT_EVERY_ROUNDS) {
            let _ = events.send(AgentEvent::Checkpoint {
                turn_idx: turn_idx + 1,
                context_tokens: agent.context_tokens,
            });
            agent.refresh_snapshot();
        }

        match max_turns {
            Some(limit) if turn_idx + 1 >= limit.get() => {
                break TurnOutcome::Aborted(format!("Max turns reached ({limit})."));
            }
            _ => turn_idx += 1,
        }
    }
}

pub(super) async fn run_llm_round<C: LlmClient>(
    agent: &mut Agent<C>,
    mid_turn_mode: CompactionMode<'_>,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> Result<(Message, String, Vec<crate::llm::ToolCall>), TurnOutcome> {
    let tools = agent.refresh_tool_definitions().await;
    let mut retried_after_overflow = false;
    let (response, saw_reasoning) = loop {
        let _ = events.send(AgentEvent::Thinking);
        let llm_messages = build_messages_for_llm(agent);
        let saw_reasoning_flag = Arc::new(AtomicBool::new(false));

        let res = if agent.stream {
            let (chunk_tx, mut chunk_rx) = mpsc::unbounded_channel::<StreamChunk>();
            let events_fwd = events.clone();
            let reasoning_flag_clone = Arc::clone(&saw_reasoning_flag);
            let forwarder = tokio::spawn(async move {
                while let Some(chunk) = chunk_rx.recv().await {
                    match chunk {
                        StreamChunk::TextDelta(s) => {
                            let _ = events_fwd.send(AgentEvent::AssistantDelta(s));
                        }
                        StreamChunk::ReasoningDelta(s) => {
                            reasoning_flag_clone.store(true, Ordering::Relaxed);
                            let _ = events_fwd.send(AgentEvent::ReasoningDelta(s));
                        }
                    }
                }
            });

            let res = agent
                .client
                .chat_completion_stream(&llm_messages, &tools, chunk_tx)
                .await;
            let _ = forwarder.await;
            res
        } else {
            agent.client.chat_completion(&llm_messages, &tools).await
        };
        drop(llm_messages);

        match res {
            Ok(resp) => {
                break (resp, saw_reasoning_flag.load(Ordering::Relaxed));
            }
            Err(err) if !retried_after_overflow && is_context_length_error(&err) => {
                retried_after_overflow = true;
                let pre_overflow_tokens = agent.context_tokens;
                // Learn immediately if the error body explicitly names the token limit.
                agent.learn_context_limit_from_error(&err, None, events);
                let outcome = agent.compact_with_mode(mid_turn_mode, true, events).await;
                // If the error had no explicit number, ratchet heuristically from measured context.
                agent.learn_context_limit_from_error(&err, Some(pre_overflow_tokens), events);
                if outcome.did_compact() {
                    continue;
                }
                let reason = format!("{err:#}");
                let _ = events.send(AgentEvent::AssistantMessageDone);
                let _ = events.send(AgentEvent::Error(reason.clone()));
                return Err(TurnOutcome::Aborted(reason));
            }
            Err(err) => {
                let reason = format!("{err:#}");
                let _ = events.send(AgentEvent::AssistantMessageDone);
                let _ = events.send(AgentEvent::Error(reason.clone()));
                return Err(TurnOutcome::Aborted(reason));
            }
        }
    };

    let usage_opt = response.usage;
    let Some(choice) = response.choices.into_iter().next() else {
        let _ = events.send(AgentEvent::AssistantMessageDone);
        let reason = "Model returned no choices in response.".to_string();
        let _ = events.send(AgentEvent::Error(reason.clone()));
        return Err(TurnOutcome::Aborted(reason));
    };

    let assistant_msg = choice.message;
    let assistant_est = estimate_message_tokens(&assistant_msg);
    if let Some(usage) = usage_opt {
        let explicit_reasoning = usage.reasoning_tokens();
        agent.context_tokens = if explicit_reasoning > 0 {
            usage.total_tokens.saturating_sub(explicit_reasoning)
        } else if saw_reasoning && usage.completion_tokens > assistant_est.saturating_add(64) {
            usage.prompt_tokens.saturating_add(assistant_est)
        } else {
            usage.total_tokens
        };
        agent.context_tokens_stale = false;
        agent.cumulative_tokens = agent.cumulative_tokens.saturating_add(usage.total_tokens);
        if let Some(cost) = crate::pricing::estimate_cost(
            &agent.model,
            usage.prompt_tokens,
            usage.completion_tokens,
        ) {
            agent.session_cost += cost;
            agent.cost_known = true;
        }
        let _ = events.send(AgentEvent::UsageUpdated(usage));
        let _ = events.send(AgentEvent::ContextUpdated {
            budgets: agent.budgets,
            context_tokens: agent.context_tokens,
        });
    } else {
        agent.context_tokens = agent.context_tokens.saturating_add(assistant_est);
        agent.context_tokens_stale = false;
        let _ = events.send(AgentEvent::ContextUpdated {
            budgets: agent.budgets,
            context_tokens: agent.context_tokens,
        });
    }

    let text_content = assistant_msg.content.clone().unwrap_or_default();
    let tool_calls = assistant_msg.tool_calls.clone().unwrap_or_default();
    Ok((assistant_msg, text_content, tool_calls))
}

#[allow(clippy::too_many_arguments)]
async fn check_pre_tool_hooks<C: LlmClient>(
    agent: &mut Agent<C>,
    tool_name: &str,
    tool_input: &str,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> Option<String> {
    if agent.hooks.is_empty() {
        return None;
    }
    let reason = agent
        .hooks
        .run_event(
            &HookEvent::PreToolUse {
                tool_name: tool_name.to_string(),
                tool_input: tool_input.to_string(),
            },
            &agent.workdir,
        )
        .await?;
    debug_log::log(
        "hook.pre_tool_use",
        &format!("BLOCKED tool={tool_name} reason={reason}"),
    );
    let _ = events.send(AgentEvent::ToolBlockedByHook {
        tool_name: tool_name.to_string(),
        reason: reason.clone(),
    });
    Some(reason)
}

pub(super) async fn run_tool_calls<C: LlmClient>(
    agent: &mut Agent<C>,
    tool_calls: Vec<crate::llm::ToolCall>,
    tools: &[crate::llm::ToolDefinition],
    events: &mpsc::UnboundedSender<AgentEvent>,
    loop_detector: &mut LoopDetector,
    doom_loop_reason: &mut Option<String>,
    poll_log_lens: &mut std::collections::HashMap<u64, u64>,
) -> Result<bool, TurnOutcome> {
    let mut tools_used_this_round = false;
    for call in tool_calls {
        if doom_loop_reason.is_some() {
            push_tool_message(agent, call.id, "Skipped due to doom-loop guardrail.");
            continue;
        }

        let Some(route) = agent.resolve_tool_route(&call.function.name) else {
            let available: Vec<String> = tools
                .iter()
                .map(|t| format!("'{}'", t.function.name))
                .collect();
            let mut msg = format!(
                "Error: Unknown tool '{}'. Available tools: {}.",
                call.function.name,
                available.join(", ")
            );
            apply_loop_action(
                loop_detector.record(&call.function.name, &call.function.arguments, true),
                &mut msg,
                events,
                &mut *doom_loop_reason,
            );
            push_tool_message(agent, call.id, msg);
            continue;
        };

        let Some(kind) = route.builtin_kind() else {
            let route_name = route.display_name();
            if let Some(reason) =
                check_pre_tool_hooks(agent, &route_name, &call.function.arguments, events).await
            {
                tools_used_this_round = true;
                apply_loop_action(
                    loop_detector.record(&route_name, &call.function.arguments, true),
                    &mut format!("Blocked by a user hook: {reason}"),
                    events,
                    &mut *doom_loop_reason,
                );
                push_tool_message(agent, call.id, format!("Blocked by a user hook: {reason}"));
                continue;
            }
            let mcp_info = agent.resolve_mcp_info(&route);
            let is_read_only = mcp_info.as_ref().is_some_and(|i| i.read_only);
            let server_requires_approval = mcp_info.as_ref().is_some_and(|i| i.requires_approval);
            let mcp_timeout = agent.mcp_call_timeout(&route);

            if agent.mode.is_plan() {
                if is_read_only {
                    let (mut formatted, failed) = execute_tool_call(
                        agent,
                        route,
                        &call.function.arguments,
                        mcp_timeout,
                        events,
                    )
                    .await;
                    tools_used_this_round = true;
                    apply_loop_action(
                        loop_detector.record(&route_name, &call.function.arguments, failed),
                        &mut formatted,
                        events,
                        &mut *doom_loop_reason,
                    );
                    push_tool_message(
                        agent,
                        call.id,
                        format!("Plan Mode (read-only):\n{formatted}"),
                    );
                    continue;
                }

                let reason = format!("MCP tool '{route_name}' is not marked read_only in mcp.json");
                debug_log::log(
                    "guardrail.plan_mode",
                    &format!(
                        "BLOCKED kind={route_name} reason={reason} cmd={}",
                        call.function.arguments
                    ),
                );
                let _ = events.send(AgentEvent::ToolBlockedInPlanMode {
                    kind: route.clone(),
                    command: call.function.arguments.clone(),
                    reason: reason.clone(),
                });
                let mut msg = format!(
                "Blocked in Plan Mode: {reason}. You are in read-only Plan Mode; use read-only bash commands or read_only MCP servers to inspect context and present your plan."
            );
                apply_loop_action(
                    loop_detector.record(&route_name, &call.function.arguments, true),
                    &mut msg,
                    events,
                    &mut *doom_loop_reason,
                );
                push_tool_message(agent, call.id, msg);
                continue;
            }

            let risk_warning = if server_requires_approval {
                let srv = mcp_info
                    .as_ref()
                    .map(|i| i.server.as_str())
                    .unwrap_or("mcp");
                Some(format!(
                    "MCP server '{srv}' requires explicit approval (requires_approval: true)."
                ))
            } else if agent.mode.is_yolo() {
                debug_log::log(
                    "guardrail.approval",
                    &format!("decision=yolo-skip kind={route_name}"),
                );
                None
            } else if !agent.mode.is_auto() {
                Some(format!(
                    "MCP tool '{route_name}' executes external server logic."
                ))
            } else {
                None
            };
            let needs_approval = risk_warning.is_some();
            if needs_approval {
                debug_log::log(
                    "guardrail.approval",
                    &format!(
                        "requesting approval kind={route_name} risk={risk_warning:?} cmd={}",
                        call.function.arguments
                    ),
                );
                match request_approval(
                    agent,
                    route.clone(),
                    &call.function.arguments,
                    mcp_timeout,
                    risk_warning,
                    None,
                    events,
                )
                .await
                {
                    ApprovalOutcome::Proceed => {
                        debug_log::log("guardrail.approval", "decision=approve");
                    }
                    ApprovalOutcome::Declined => {
                        debug_log::log("guardrail.approval", "decision=decline");
                        push_tool_message(
                            agent,
                            call.id,
                            "Execution declined by user.".to_string(),
                        );
                        continue;
                    }
                    ApprovalOutcome::Aborted => {
                        debug_log::log("guardrail.approval", "decision=abort");
                        return Err(TurnOutcome::Aborted(
                            "Execution cancelled by user.".to_string(),
                        ));
                    }
                }
            }

            let (mut formatted, failed) =
                execute_tool_call(agent, route, &call.function.arguments, mcp_timeout, events)
                    .await;
            tools_used_this_round = true;
            apply_loop_action(
                loop_detector.record(&route_name, &call.function.arguments, failed),
                &mut formatted,
                events,
                &mut *doom_loop_reason,
            );
            push_tool_message(agent, call.id, formatted);
            continue;
        };

        let parsed = match kind {
            ToolKind::Bash => serde_json::from_str::<BashArgs>(&call.function.arguments)
                .map(|a| (a.command, a.timeout_secs, a.background, a.job_timeout_secs))
                .map_err(|e| format!("Failed to parse bash arguments: {e}")),
            ToolKind::ExecuteCode => {
                serde_json::from_str::<ExecuteCodeArgs>(&call.function.arguments)
                    .map(|a| (a.code, a.timeout_secs, false, None))
                    .map_err(|e| format!("Failed to parse execute_code arguments: {e}"))
            }
        };

        let (payload, timeout_opt, background, job_timeout_opt) = match parsed {
            Ok(v) => v,
            Err(mut msg) => {
                apply_loop_action(
                    loop_detector.record(kind.name(), &call.function.arguments, true),
                    &mut msg,
                    events,
                    &mut *doom_loop_reason,
                );
                push_tool_message(agent, call.id, msg);
                continue;
            }
        };

        let timeout = timeout_opt.unwrap_or(agent.default_timeout);

        if let Some(reason) = check_pre_tool_hooks(agent, kind.name(), &payload, events).await {
            tools_used_this_round = true;
            apply_loop_action(
                loop_detector.record(kind.name(), &payload, true),
                &mut format!("Blocked by a user hook: {reason}"),
                events,
                &mut *doom_loop_reason,
            );
            push_tool_message(agent, call.id, format!("Blocked by a user hook: {reason}"));
            continue;
        }

        if background && kind == ToolKind::Bash {
            if agent.mode.is_plan() {
                let mut msg = "Blocked in Plan Mode: background jobs mutate state and cannot be started. Use read-only commands to inspect the codebase and present your plan.".to_string();
                apply_loop_action(
                    loop_detector.record(kind.name(), &payload, true),
                    &mut msg,
                    events,
                    &mut *doom_loop_reason,
                );
                push_tool_message(agent, call.id, msg);
                continue;
            }
            let job_timeout = job_timeout_opt.unwrap_or(jobs::DEFAULT_JOB_TIMEOUT_SECS);
            let job_timeout = job_timeout.clamp(1, jobs::MAX_JOB_TIMEOUT_SECS);

            let risk_warning = if agent.mode.is_yolo() {
                None
            } else {
                match classify_command_risk(kind, &payload, &agent.workdir) {
                    CommandRisk::HighRisk { reason } => Some(reason.to_string()),
                    CommandRisk::Safe => None,
                }
            };
            let needs_approval =
                !agent.mode.is_yolo() && (risk_warning.is_some() || !agent.mode.is_auto());
            if needs_approval {
                debug_log::log(
                "guardrail.approval",
                &format!(
                    "requesting approval kind={} background=true risk={risk_warning:?} cmd={payload}",
                    kind.name()
                ),
            );
                match request_approval(
                    agent,
                    ToolRoute::Builtin(kind),
                    &payload,
                    job_timeout,
                    risk_warning,
                    Some(job_timeout),
                    events,
                )
                .await
                {
                    ApprovalOutcome::Proceed => {
                        debug_log::log("guardrail.approval", "decision=approve");
                    }
                    ApprovalOutcome::Declined => {
                        debug_log::log("guardrail.approval", "decision=decline");
                        push_tool_message(
                            agent,
                            call.id,
                            "Background job declined by user.".to_string(),
                        );
                        continue;
                    }
                    ApprovalOutcome::Aborted => {
                        debug_log::log("guardrail.approval", "decision=abort");
                        return Err(TurnOutcome::Aborted(
                            "Execution cancelled by user.".to_string(),
                        ));
                    }
                }
            }

            match agent
                .jobs
                .spawn(&payload, &agent.workdir, job_timeout)
                .await
            {
                Ok(spawned) => {
                    tools_used_this_round = true;
                    let out = format!(
                    "job={} pid={} started, output -> {}\nInspect with: harness jobs log {} | harness jobs wait {} --timeout <secs>",
                    spawned.id,
                    spawned.pid,
                    spawned.log_path.display(),
                    spawned.id,
                    spawned.id
                );
                    let _ = events.send(AgentEvent::Executing {
                        kind: ToolRoute::Builtin(kind),
                        command: format!("[background] {payload}"),
                    });
                    push_tool_message(agent, call.id, out);
                }
                Err(err) => {
                    let mut msg = format!("Error: failed to start background job: {err:#}");
                    apply_loop_action(
                        loop_detector.record(kind.name(), &payload, true),
                        &mut msg,
                        events,
                        &mut *doom_loop_reason,
                    );
                    push_tool_message(agent, call.id, msg);
                }
            }
            continue;
        }

        if agent.mode.is_plan() {
            let decision = if kind == ToolKind::Bash
                && parse_simple_harness_run_component(&payload)
                    .is_some_and(|name| agent.components.is_read_only_component(name))
            {
                PlanModeDecision::AllowReadOnly
            } else {
                classify_plan_mode_command(kind, &payload)
            };
            match decision {
                PlanModeDecision::AllowReadOnly => {
                    let (mut formatted, failed) = execute_tool_call(
                        agent,
                        ToolRoute::Builtin(kind),
                        &payload,
                        timeout,
                        events,
                    )
                    .await;
                    apply_loop_action(
                        loop_detector.record(kind.name(), &payload, failed),
                        &mut formatted,
                        events,
                        &mut *doom_loop_reason,
                    );
                    push_tool_message(
                        agent,
                        call.id,
                        format!("Plan Mode (read-only):\n{formatted}"),
                    );
                }
                PlanModeDecision::BlockMutation { reason } => {
                    debug_log::log(
                        "guardrail.plan_mode",
                        &format!("BLOCKED kind={} reason={reason} cmd={payload}", kind.name()),
                    );
                    let _ = events.send(AgentEvent::ToolBlockedInPlanMode {
                        kind: ToolRoute::Builtin(kind),
                        command: payload.clone(),
                        reason: reason.clone(),
                    });
                    let mut msg = format!(
                    "Blocked in Plan Mode: {reason}. You are in read-only Plan Mode; use read-only bash commands to inspect the codebase and present your plan."
                );
                    apply_loop_action(
                        loop_detector.record(&call.function.name, &payload, true),
                        &mut msg,
                        events,
                        &mut *doom_loop_reason,
                    );
                    push_tool_message(agent, call.id, msg);
                }
            }
            continue;
        }

        let risk_warning = if agent.mode.is_yolo() {
            None
        } else {
            match classify_command_risk(kind, &payload, &agent.workdir) {
                CommandRisk::HighRisk { reason } => Some(reason.to_string()),
                CommandRisk::Safe => None,
            }
        };
        let needs_approval =
            !agent.mode.is_yolo() && (risk_warning.is_some() || !agent.mode.is_auto());

        if needs_approval {
            debug_log::log(
                "guardrail.approval",
                &format!(
                    "requesting approval kind={} risk={risk_warning:?} cmd={payload}",
                    kind.name()
                ),
            );
            match request_approval(
                agent,
                ToolRoute::Builtin(kind),
                &payload,
                timeout,
                risk_warning,
                None,
                events,
            )
            .await
            {
                ApprovalOutcome::Proceed => {
                    debug_log::log("guardrail.approval", "decision=approve");
                }
                ApprovalOutcome::Declined => {
                    debug_log::log("guardrail.approval", "decision=decline");
                    push_tool_message(agent, call.id, "Execution declined by user.".to_string());
                    continue;
                }
                ApprovalOutcome::Aborted => {
                    debug_log::log("guardrail.approval", "decision=abort");
                    return Err(TurnOutcome::Aborted(
                        "Execution cancelled by user.".to_string(),
                    ));
                }
            }
        }

        let (mut formatted, failed) =
            execute_tool_call(agent, ToolRoute::Builtin(kind), &payload, timeout, events).await;
        tools_used_this_round = true;
        let record = if kind == ToolKind::Bash {
            match crate::tool::jobs::poll_job_log(&payload) {
                Some(id) => {
                    let now = crate::tool::jobs::job_log_len(id).unwrap_or(0);
                    let prev = poll_log_lens.insert(id, now);
                    prev.is_none_or(|prev| now <= prev)
                }
                None => {
                    poll_log_lens.clear();
                    true
                }
            }
        } else {
            poll_log_lens.clear();
            true
        };
        if record {
            apply_loop_action(
                loop_detector.record(kind.name(), &payload, failed),
                &mut formatted,
                events,
                &mut *doom_loop_reason,
            );
        }
        push_tool_message(agent, call.id, formatted);
    }
    Ok(tools_used_this_round)
}

pub(super) fn build_messages_for_llm<C: LlmClient>(agent: &Agent<C>) -> Cow<'_, [Message]> {
    if agent.mode.is_plan() {
        let mut msgs = agent.messages.clone();
        if let Some(first) = msgs.first_mut() {
            if first.role == "system" {
                let mut content = first.content.clone().unwrap_or_default();
                content.push_str(PLAN_MODE_SYSTEM_ADDENDUM);
                first.content = Some(content);
            }
        }
        Cow::Owned(msgs)
    } else {
        Cow::Borrowed(&agent.messages)
    }
}

pub(super) async fn request_approval<C: LlmClient>(
    agent: &Agent<C>,
    kind: ToolRoute,
    payload: &str,
    timeout_secs: u64,
    warning: Option<String>,
    background: Option<u64>,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> ApprovalOutcome {
    let (reply_tx, reply_rx) = oneshot::channel();
    let _ = events.send(AgentEvent::RequestApproval {
        kind: kind.clone(),
        command: payload.to_string(),
        timeout_secs,
        warning,
        background,
        reply: reply_tx,
    });
    match reply_rx.await {
        Ok(ApprovalDecision::Approve) => ApprovalOutcome::Proceed,
        Ok(ApprovalDecision::ApproveAll) => {
            agent.mode.set(ExecutionMode::Auto);
            let _ = events.send(AgentEvent::AutoApproveChanged(true));
            ApprovalOutcome::Proceed
        }
        Ok(ApprovalDecision::Decline) => {
            let _ = events.send(AgentEvent::ToolDeclined {
                kind: kind.clone(),
                command: payload.to_string(),
            });
            ApprovalOutcome::Declined
        }
        Err(_) => ApprovalOutcome::Aborted,
    }
}

pub(super) async fn execute_mcp_tool_call<C: LlmClient>(
    agent: &mut Agent<C>,
    route: &ToolRoute,
    args_json: &str,
    timeout: u64,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> (String, bool) {
    let ToolRoute::Mcp { server, tool, .. } = route else {
        return (
            "Error: internal routing error for MCP tool call.".to_string(),
            true,
        );
    };
    let wire_name = route.display_name();
    let max_output_bytes = agent.budgets.max_output_bytes;
    let clamped_timeout = timeout.clamp(1, MAX_TIMEOUT_SECS);
    let _ = events.send(AgentEvent::Executing {
        kind: route.clone(),
        command: args_json.to_string(),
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
                output: ToolOutput {
                    exit_code: None,
                    timed_out: false,
                    stdout: String::new(),
                    stderr: err_text.clone(),
                },
                summary: None,
            });
            return (err_text, true);
        }
    };
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(clamped_timeout),
        agent.mcp.call(&wire_name, parsed_args),
    )
    .await;
    match output {
        Ok(Ok(result)) => {
            let failed = result.is_error;
            let sanitized = sanitize_terminal_output(&result.text);
            let truncated = truncate_output_with_spill(&sanitized, max_output_bytes, &wire_name);
            let formatted = if truncated.is_empty() {
                "(no output)".to_string()
            } else if failed {
                format!("status: mcp_error\n{truncated}")
            } else {
                truncated
            };
            debug_log::log(
                "tool.result",
                &format!(
                    "kind=mcp elapsed={}ms server={server} tool={tool} is_error={failed} raw={}B llm_text={}B",
                    started.elapsed().as_millis(),
                    result.text.len(),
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
                output: ToolOutput {
                    exit_code: Some(if failed { 1 } else { 0 }),
                    timed_out: false,
                    stdout: ui_stdout,
                    stderr: String::new(),
                },
                summary: None,
            });
            (formatted, failed)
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
                output: ToolOutput {
                    exit_code: None,
                    timed_out: false,
                    stdout: String::new(),
                    stderr: err_text.clone(),
                },
                summary: None,
            });
            (err_text, true)
        }
        Err(_) => {
            agent.mcp.kill_server_for(&wire_name).await;
            let err_text =
                format!("Error: MCP tool call '{wire_name}' timed out after {clamped_timeout}s");
            debug_log::log("tool.error", &format!("kind=mcp {err_text}"));
            let _ = events.send(AgentEvent::ToolResult {
                kind: route.clone(),
                command: args_json.to_string(),
                output: ToolOutput {
                    exit_code: None,
                    timed_out: true,
                    stdout: String::new(),
                    stderr: err_text.clone(),
                },
                summary: None,
            });
            (err_text, true)
        }
    }
}

pub(super) async fn execute_builtin_tool_call<C: LlmClient>(
    agent: &mut Agent<C>,
    kind: ToolKind,
    payload: &str,
    timeout: u64,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> (String, bool) {
    let route = ToolRoute::Builtin(kind);
    let _ = events.send(AgentEvent::Executing {
        kind: route.clone(),
        command: payload.to_string(),
    });
    let started = Instant::now();
    let max_output_bytes = agent.budgets.max_output_bytes;
    let has_filter = kind == ToolKind::Bash && agent.components.has_filter_for_command(payload);
    let capture_limit = if has_filter {
        max_output_bytes.max(FILTER_RAW_CAPTURE_BYTES)
    } else {
        max_output_bytes
    };
    debug_log::log_block(
        "tool.exec",
        &format!(
            "kind={} timeout={}s has_filter={has_filter} capture_limit={capture_limit}",
            kind.name(),
            timeout
        ),
        payload,
    );

    let output = match kind {
        ToolKind::Bash => {
            let (chunk_tx, mut chunk_rx) = mpsc::unbounded_channel::<String>();
            let events_fwd = events.clone();
            let fwd_task = tokio::spawn(async move {
                while let Some(chunk) = chunk_rx.recv().await {
                    let _ = events_fwd.send(AgentEvent::ToolOutputChunk(chunk));
                }
            });
            let opts = BashExecOptions {
                timeout_secs: timeout,
                max_output_bytes: capture_limit,
                extra_path_dirs: agent.components.extra_path_dirs().to_vec(),
                chunk_tx: Some(chunk_tx),
                jobs_dir: Some(agent.jobs.jobs_dir()),
                kill_process_group_on_drop: false,
            };
            let res = execute_bash_with_options(payload, &agent.workdir, opts).await;
            let _ = fwd_task.await;
            res
        }
        ToolKind::ExecuteCode => {
            agent
                .python
                .execute(payload, timeout, max_output_bytes)
                .await
        }
    };
    match output {
        Ok(tool_output) => {
            let failed = tool_output.timed_out || tool_output.exit_code != Some(0);
            let (formatted, summary) = if has_filter {
                let filtered = agent
                    .components
                    .filter_command_output(payload, &tool_output, max_output_bytes, &agent.workdir)
                    .await;
                (filtered.llm_text, filtered.summary)
            } else {
                (tool_output.format_for_llm(), None)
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
                }
            } else {
                tool_output
            };
            let ui_exit_code = ui_output.exit_code;
            let _ = events.send(AgentEvent::ToolResult {
                kind: ToolRoute::Builtin(kind),
                command: payload.to_string(),
                output: ui_output,
                summary,
            });
            agent
                .hooks
                .run_event(
                    &HookEvent::PostToolUse {
                        tool_name: kind.name().to_string(),
                        tool_input: payload.to_string(),
                        tool_response: formatted.clone(),
                        exit_code: ui_exit_code,
                        duration_ms: started.elapsed().as_millis() as u64,
                    },
                    &agent.workdir,
                )
                .await;
            (formatted, failed)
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
                kind: route.clone(),
                command: payload.to_string(),
                output: ToolOutput {
                    exit_code: None,
                    timed_out: false,
                    stdout: String::new(),
                    stderr: err_text.clone(),
                },
                summary: None,
            });
            (err_text, true)
        }
    }
}

pub(super) async fn execute_tool_call<C: LlmClient>(
    agent: &mut Agent<C>,
    route: ToolRoute,
    payload: &str,
    timeout: u64,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> (String, bool) {
    match route {
        ToolRoute::Builtin(kind) => {
            execute_builtin_tool_call(agent, kind, payload, timeout, events).await
        }
        ToolRoute::Mcp { .. } => {
            execute_mcp_tool_call(agent, &route, payload, timeout, events).await
        }
    }
}

pub(super) fn notify_finished_jobs<C: LlmClient>(
    agent: &mut Agent<C>,
    events: &mpsc::UnboundedSender<AgentEvent>,
) {
    for job in agent.jobs.active().cloned().collect::<Vec<_>>() {
        let meta = jobs::refresh_job_meta(&agent.jobs.jobs_dir(), job);
        if meta.state.is_running() {
            continue;
        }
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

pub(super) fn push_tool_message<C: LlmClient>(
    agent: &mut Agent<C>,
    call_id: impl Into<String>,
    content: impl Into<String>,
) {
    let msg = Message::tool(call_id, content);
    agent.context_tokens = agent
        .context_tokens
        .saturating_add(estimate_message_tokens(&msg));
    agent.messages.push(msg);
}

fn apply_loop_action(
    action: LoopAction,
    tool_msg: &mut String,
    events: &mpsc::UnboundedSender<AgentEvent>,
    doom_loop_reason: &mut Option<String>,
) {
    match action {
        LoopAction::Continue => {}
        LoopAction::Warn(hint) => {
            debug_log::log("guardrail.doom_loop", &format!("WARN: {}", hint.trim()));
            tool_msg.push_str(hint);
        }
        LoopAction::Abort(reason) => {
            debug_log::log("guardrail.doom_loop", &format!("ABORT: {reason}"));
            let _ = events.send(AgentEvent::Error(reason.clone()));
            *doom_loop_reason = Some(reason);
        }
    }
}

pub async fn run_turn<C: LlmClient>(
    agent: &mut Agent<C>,
    user_input: &str,
    events: &mpsc::UnboundedSender<AgentEvent>,
) {
    let policy = CompactionPolicy {
        compact_tokens: agent.budgets.compact_tokens,
        compact_message_count: agent.compact_message_count,
    };
    if agent.needs_compaction_for_incoming(policy, user_input) {
        agent.compact_conversation(events).await;
    }
    let max_turns = NonZeroUsize::new(agent.max_turns.unwrap_or(DEFAULT_MAX_TURNS));
    if let TurnOutcome::Aborted(reason) = run_turn_inner(
        agent,
        user_input,
        max_turns,
        policy,
        CompactionMode::MidTurnInteractive { user_input },
        events,
    )
    .await
    {
        let _ = events.send(AgentEvent::Error(reason));
    }
    let _ = events.send(AgentEvent::TurnFinished);
}
