use futures_util::stream::StreamExt;
use std::borrow::Cow;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{mpsc, oneshot};

use crate::components::parse_simple_harness_run_component;
use crate::config::DEFAULT_MAX_TURNS;
use crate::debug_log;
use crate::guardrails::{
    classify_command_risk, classify_plan_mode_command, CommandRisk, PlanModeDecision,
};
use crate::hooks::HookEvent;
use crate::image::{parse_attachment_uri, ImageAttachment, MAX_IMAGES_PER_TURN};
use crate::llm::{ContentPart, Message, MessageContent, MessageRole};
use crate::model_limits::ContextWindowSource;
use crate::plan::plan_mode_system_addendum_with_decisions;
use crate::tasks::{TaskActionOutcome, TaskList};
use crate::tool::{jobs, BashArgs, ExecuteCodeArgs, SkillArgs, TasksArgs, ToolKind, ToolRoute};
use harness_providers::Provider;

use super::compaction::{
    estimate_message_tokens, estimate_messages_tokens, is_context_length_error, CompactionMode,
    CompactionPolicy,
};
use super::loop_detector::{LoopAction, LoopDetector};
use super::mode::ApprovalDecision;
use super::tools::{execute_tool_call, notify_finished_jobs, push_tool_message};
use super::{Agent, AgentEvent, ExecutionMode};

const CHECKPOINT_EVERY_ROUNDS: usize = 5;
pub const COOPERATIVE_GRACE_SECS: u64 = 5;
pub const ENDS_TURN_TOOL_NAME: &str = "submit_final_answer";
pub const STEP_INTERRUPTED_MSG: &str = "Step interrupted";
pub const TOOL_INTERRUPTED_MSG: &str = "Tool execution interrupted";

pub fn is_last_step(step: usize, limit: Option<NonZeroUsize>) -> bool {
    limit.is_some_and(|l| step + 1 >= l.get())
}

pub async fn stop_in_flight<F, O>(
    mut in_flight: futures_util::stream::FuturesUnordered<F>,
    per_call: &[super::actor::CancelToken],
    parent: &super::actor::CancelToken,
    grace: std::time::Duration,
) -> Vec<O>
where
    F: futures_util::Future<Output = O> + Send + Unpin,
    // boxed batch futures in production
{
    use futures_util::StreamExt as _;
    let mut early: Option<O> = None;
    if let Ok(Some(v)) =
        tokio::time::timeout(std::time::Duration::from_millis(1), in_flight.next()).await
    {
        early = Some(v);
    }
    let mut any_awaiting = false;
    for c in per_call {
        if c.trigger() {
            any_awaiting = true;
        }
    }
    if !any_awaiting {
        drop(in_flight);
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(v) = early {
        out.push(v);
    }
    let deadline = tokio::time::Instant::now() + grace;
    loop {
        if in_flight.is_empty() {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            drop(in_flight);
            break;
        }
        match tokio::time::timeout(remaining, in_flight.next()).await {
            Ok(Some(v)) => out.push(v),
            Ok(None) => break,
            Err(_) => {
                drop(in_flight);
                break;
            }
        }
    }
    let _ = parent;
    out
}
const COMPACTION_COOLDOWN_FRACTION_DENOM: u64 = 10;
const MIN_COMPACTION_COOLDOWN_TOKENS: u64 = 256;

pub(super) enum ApprovalOutcome {
    Proceed,
    Declined,
    Aborted,
}

#[derive(Debug)]
pub(super) enum TurnOutcome {
    Completed(TurnResult),
    DoomLoop(String),
    Aborted(String),
    Interrupted,
}

#[derive(Debug, Clone)]
pub(super) struct TurnResult {
    pub text: String,
    pub used_tools: bool,
}

pub async fn run_turn_inner<C: Provider>(
    agent: &mut Agent<C>,
    user_input: &str,
    images: &[ImageAttachment],
    max_turns: Option<NonZeroUsize>,
    compaction_policy: CompactionPolicy,
    mid_turn_mode: CompactionMode<'_>,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> TurnOutcome {
    let outcome = run_turn_inner_with_expectations(
        agent,
        user_input,
        images,
        max_turns,
        compaction_policy,
        mid_turn_mode,
        events,
    )
    .await;
    agent.pending_expectation_reminder = None;
    if let Some(expectations) = &mut agent.expectations {
        expectations.clear_pending();
    }
    outcome
}

async fn run_turn_inner_with_expectations<C: Provider>(
    agent: &mut Agent<C>,
    user_input: &str,
    images: &[ImageAttachment],
    max_turns: Option<NonZeroUsize>,
    compaction_policy: CompactionPolicy,
    mid_turn_mode: CompactionMode<'_>,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> TurnOutcome {
    agent.pending_expectation_reminder = None;
    if let Some(expectations) = &mut agent.expectations {
        expectations.clear_pending();
    }
    agent.refresh_snapshot();
    if !agent
        .projected_messages()
        .iter()
        .any(|m| m.role != MessageRole::System)
    {
        let cancel = agent.cancel.clone();
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return TurnOutcome::Aborted("Execution cancelled by user.".to_string());
            }
            _ = agent.hooks.run_event(&HookEvent::SessionStart, &agent.workdir) => {}
        }
    }
    debug_log::log_block(
        "agent.turn",
        &format!(
            "user input (mode={:?}, messages={}, cumulative_tokens={})",
            agent.execution_mode(),
            agent.projected_messages().len(),
            agent.cumulative_tokens
        ),
        user_input,
    );
    let initial_tools = agent.refresh_tool_definitions().await;
    let tool_tokens = agent.cached_tool_tokens();
    debug_log::log(
        "agent.prefix",
        &format!(
            "system_bytes={} system_tokens={} tool_count={} tool_tokens={}",
            agent.system_prompt.len(),
            agent.system_prompt_tokens(),
            initial_tools.len(),
            tool_tokens
        ),
    );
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
    let user_msg = Message::user_with_images(user_input, images);
    let user_msg_tokens = estimate_message_tokens(&user_msg);
    agent.update_history(|messages| {
        crate::llm::sanitize::reframe_deep_tool_json(messages);
    });
    agent.record_message(&user_msg);
    if agent.context_tokens == 0 {
        agent.context_tokens = estimate_messages_tokens(&agent.projected_messages()) + tool_tokens;
    } else {
        agent.context_tokens = agent.context_tokens.saturating_add(user_msg_tokens);
    }

    let mut last_assistant_text = String::new();
    let mut loop_detector = LoopDetector::default();
    agent.progress = crate::agent::progress::ProgressTracker::new();
    let mut poll_log_lens: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();

    agent.decision_log_count_at_turn_start = agent.decisions.entries().len();
    agent.decision_nudged_this_turn = false;
    agent.used_mutating_tool = false;
    let mut turn_idx = 0usize;
    let mut used_tools = false;
    let tools_used_this_round = false;
    let mut compaction_cooldown_until: Option<u64> = None;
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
                        "ephemeral reminder queued reason={label} sent={}",
                        agent.progress.reminders_sent() + 1
                    ),
                );
                agent.pending_ephemeral_nudge = Some(crate::agent::progress::REMINDER_TEXT);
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
        let cooldown_active =
            compaction_cooldown_until.is_some_and(|until| agent.context_tokens < until);
        if !cooldown_active && turn_idx > 0 && agent.needs_compaction_with(active_policy) {
            agent.compact_with_mode(mid_turn_mode, true, events).await;
            if active_policy.compact_tokens > 0
                && agent.context_tokens >= active_policy.compact_tokens
            {
                let step = (active_policy.compact_tokens / COMPACTION_COOLDOWN_FRACTION_DENOM)
                    .max(MIN_COMPACTION_COOLDOWN_TOKENS);
                compaction_cooldown_until = Some(agent.context_tokens.saturating_add(step));
            } else {
                compaction_cooldown_until = None;
            }
        }
        debug_log::log(
            "agent.turn",
            &format!(
                "round {}{} mode={:?} messages={} context_tokens={} compact_tokens={} context_window={} cumulative_tokens={}",
                turn_idx + 1,
                max_turns
                    .map(|m| format!("/{m}"))
                    .unwrap_or_default(),
                agent.execution_mode(),
                agent.projected_messages().len(),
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
        agent.pending_ephemeral_nudge = None;
        agent.pending_decision_nudge = false;

        agent.record_message(&assistant_msg);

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
            if agent.decisions_enabled
                && agent.used_mutating_tool
                && !agent.decision_nudged_this_turn
                && agent.decisions.entries().len() == agent.decision_log_count_at_turn_start
            {
                agent.decision_nudged_this_turn = true;
                agent.pending_decision_nudge = true;
                turn_idx += 1;
                continue;
            }
            let reminder = agent
                .expectations
                .as_mut()
                .and_then(|expectations| expectations.on_finish());
            if let Some(reminder) = reminder {
                if max_turns.is_some_and(|limit| turn_idx + 1 >= limit.get()) {
                    return TurnOutcome::Aborted(format!(
                        "Max turns reached ({}).",
                        max_turns.map(|limit| limit.get()).unwrap_or_default()
                    ));
                }
                agent.pending_expectation_reminder = Some(reminder);
                turn_idx += 1;
                continue;
            }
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
        let last_step = is_last_step(turn_idx, max_turns);
        if last_step {
            let notice = Message::system(format!(
                "This is your last step (step limit reached). You have one step left: do not call tools except the ends-turn tool '{}'. Finish with a plain-text reply or the ends-turn tool.",
                ENDS_TURN_TOOL_NAME
            ));
            agent.record_message(&notice);
            let _ = events.send(AgentEvent::AssistantMessage(
                "Last step: tool calls are refused except the ends-turn tool.".to_string(),
            ));
        }
        let mut doom_loop_reason: Option<String> = None;
        let mut ctx = ToolCallsCtx {
            events,
            loop_detector: &mut loop_detector,
            doom_loop_reason: &mut doom_loop_reason,
            poll_log_lens: &mut poll_log_lens,
        };
        let ends_turn = tools
            .iter()
            .any(|t| t.function.name == ENDS_TURN_TOOL_NAME)
            .then(|| ENDS_TURN_TOOL_NAME.to_string());
        let tools_used_this_round =
            match run_tool_calls_inner(agent, tool_calls, &tools, &mut ctx, ends_turn, last_step)
                .await
            {
                Ok(v) => v,
                Err(TurnOutcome::Interrupted) => {
                    let _ = events.send(AgentEvent::Error(STEP_INTERRUPTED_MSG.to_string()));
                    return TurnOutcome::Interrupted;
                }
                Err(outcome) => return outcome,
            };
        if last_step {
            return TurnOutcome::Completed(TurnResult {
                text: last_assistant_text.clone(),
                used_tools: used_tools || tools_used_this_round,
            });
        }

        if let Some(reason) = doom_loop_reason {
            return TurnOutcome::DoomLoop(reason);
        }

        if tools_used_this_round {
            used_tools = true;
        }

        if (turn_idx + 1).is_multiple_of(CHECKPOINT_EVERY_ROUNDS) {
            agent.refresh_snapshot();
            let _ = events.send(AgentEvent::Checkpoint {
                turn_idx: turn_idx + 1,
                context_tokens: agent.context_tokens,
            });
        }

        match max_turns {
            Some(limit) if turn_idx + 1 >= limit.get() => {
                break TurnOutcome::Aborted(format!("Max turns reached ({limit})."));
            }
            _ => turn_idx += 1,
        }
    }
}

pub(super) async fn run_llm_round<C: Provider>(
    agent: &mut Agent<C>,
    mid_turn_mode: CompactionMode<'_>,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> Result<(Message, String, Vec<crate::llm::ToolCall>), TurnOutcome> {
    let tools = agent.refresh_tool_definitions().await;
    let mut retried_after_overflow = false;
    let (response, saw_reasoning) = loop {
        let _ = events.send(AgentEvent::Thinking);
        let llm_messages = build_messages_for_llm(agent);
        let llm_has_images = llm_messages.iter().any(Message::has_images);
        let saw_reasoning_flag = Arc::new(AtomicBool::new(false));

        let cancel = agent.cancel.clone();
        let forward_deltas = agent.stream;
        let request = harness_providers::CanonicalRequest {
            model: agent.model.clone(),
            messages: llm_messages.to_vec(),
            tools: tools.clone(),
            reasoning_effort: agent.reasoning_effort(),
        };
        let stream_fut = agent.client.stream(request, cancel.provider_receiver());
        let events_fwd = events.clone();
        let reasoning_flag_clone = Arc::clone(&saw_reasoning_flag);
        let collect = async move {
            let stream = match stream_fut.await {
                Ok(stream) => stream,
                Err(error) => return Err(anyhow::anyhow!(error.to_string())),
            };
            use futures_util::StreamExt;
            let mut stream = stream;
            let mut text = String::new();
            let mut calls: Vec<crate::llm::ToolCall> = Vec::new();
            let mut usage = None;
            while let Some(event) = stream.next().await {
                match event {
                    Ok(harness_providers::ProviderEvent::TextDelta(delta)) => {
                        text.push_str(&delta);
                        if forward_deltas {
                            let _ = events_fwd.send(AgentEvent::AssistantDelta(delta));
                        }
                    }
                    Ok(harness_providers::ProviderEvent::ReasoningDelta(delta)) => {
                        reasoning_flag_clone.store(true, Ordering::Relaxed);
                        if forward_deltas {
                            let _ = events_fwd.send(AgentEvent::ReasoningDelta(delta));
                        }
                    }
                    Ok(harness_providers::ProviderEvent::ToolCallStart { id, name }) => {
                        if let Some(existing) = calls.iter_mut().find(|call| call.id == id) {
                            existing.function.name.push_str(&name);
                        } else {
                            calls.push(crate::llm::ToolCall {
                                id,
                                kind: "function".to_string(),
                                function: crate::llm::FunctionCall {
                                    name,
                                    arguments: String::new(),
                                },
                            });
                        }
                    }
                    Ok(harness_providers::ProviderEvent::ToolCallArgsDelta { id, delta }) => {
                        if let Some(call) = calls.iter_mut().find(|call| call.id == id) {
                            call.function.arguments.push_str(&delta);
                        } else {
                            return Err(anyhow::anyhow!(
                                "provider emitted tool call arguments for unknown tool call id '{id}'"
                            ));
                        }
                    }
                    Ok(harness_providers::ProviderEvent::Usage(value)) => usage = Some(value),
                    Ok(harness_providers::ProviderEvent::Done(_)) => break,
                    Err(error) => return Err(anyhow::anyhow!(error.to_string())),
                }
            }
            let message = crate::llm::Message {
                role: MessageRole::Assistant,
                content: if text.is_empty() {
                    None
                } else {
                    Some(MessageContent::Text(text))
                },
                tool_calls: if calls.is_empty() { None } else { Some(calls) },
                tool_call_id: None,
            };
            Ok(crate::llm::ChatCompletionResponse {
                choices: vec![crate::llm::Choice { message }],
                usage,
            })
        };
        let res = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = events.send(AgentEvent::AssistantMessageDone);
                return Err(TurnOutcome::Aborted("Execution cancelled by user.".to_string()));
            }
            res = collect => res,
        };
        drop(llm_messages);

        match res {
            Ok(resp) => {
                if !resp.choices.is_empty() {
                    if let Some(mut reminder) = agent.pending_expectation_reminder.take() {
                        if let Some(expectations) = &mut agent.expectations {
                            expectations.commit_reminder(&mut reminder);
                        }
                    }
                }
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
            Err(err) if is_vision_unsupported_error(&err, llm_has_images) => {
                // Strip or drop the trailing image-bearing prompt so the session
                // stays usable if the user switches to a vision model or retries.
                agent.drop_tail_after_last_user_message();
                agent.update_history(|messages| {
                    if let Some(last_user) =
                        messages.iter_mut().rfind(|m| m.role == MessageRole::User)
                    {
                        if let Some(content) = last_user.content.as_mut() {
                            content.strip_images();
                        }
                    }
                });
                agent.recount_context_tokens();
                let reason = format!(
                    "Active model '{}' does not appear to support image inputs: {err:#}\n\nSwitch to a vision-capable model with `/model`, or resend without images.",
                    agent.model
                );
                let _ = events.send(AgentEvent::AssistantMessageDone);
                let _ = events.send(AgentEvent::Error(reason.clone()));
                return Err(TurnOutcome::Aborted(reason));
            }
            Err(err) if Agent::<C>::is_bad_request_error(&err) => {
                // A 400 means the provider rejects this history, not the turn.
                // Drop the trailing tool round (and the user message that
                // opened it) so the next prompt resends a shorter history,
                // and reframe any deep JSON still present as a backstop.
                let dropped = agent.drop_tail_after_last_user_message();
                agent.update_history(|messages| {
                    crate::llm::sanitize::reframe_deep_tool_json(messages);
                });
                agent.recount_context_tokens();
                let reason = format!(
                    "{err:#}\n\nDropped the last {dropped} history message(s) so the next prompt can proceed. Rephrase or retry the request."
                );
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
        agent.context_tokens_anchored = true;
        agent.cumulative_tokens = agent.cumulative_tokens.saturating_add(usage.total_tokens);
        if let Some(cost) = crate::pricing::estimate_cost(&agent.model, &usage) {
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

    let text_content = assistant_msg.text_lossy().into_owned();
    let tool_calls = assistant_msg.tool_calls.clone().unwrap_or_default();
    Ok((assistant_msg, text_content, tool_calls))
}

fn is_vision_unsupported_error(err: &anyhow::Error, llm_has_images: bool) -> bool {
    if !llm_has_images {
        return false;
    }
    let text = format!("{err:#}").to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "does not support image",
        "doesn't support image",
        "not support vision",
        "vision is not supported",
        "not a multimodal",
        "multimodal is not supported",
        "image input not supported",
        "image_url",
        "cannot read image",
        "expected a string",
        "invalid_image",
    ];
    MARKERS.iter().any(|m| text.contains(m))
}

#[allow(clippy::too_many_arguments)]
async fn check_pre_tool_hooks<C: Provider>(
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

const PARALLEL_BATCH_MAX: usize = 6;

pub(super) const DECISIONS_NUDGE_TEXT: &str =
    "Before finishing: if you made any material taste or design decisions this turn that were not specified in the prompt, record them now with `h.decisions.append(...)` (context, chosen option, alternatives and trade-offs, rationale, assumptions, risks, reversibility) and flag any that need human approval. If there were no such decisions, say so briefly and finish.";

type BatchFuture = std::pin::Pin<
    Box<
        dyn std::future::Future<Output = (usize, ResolvedCall, super::tools::ToolExecResult)>
            + Send,
    >,
>;

/// A call that has passed route resolution, pre-tool hooks, the Plan
/// Mode decision, and approval. `Batched` calls execute concurrently
/// through an owned context; `Sequential` calls execute on the agent.
enum CallPlan {
    Batched(ResolvedCall),
    Sequential(ResolvedCall),
    /// Fully handled by the pre-pass (blocked, declined, parse error...).
    Handled,
}

struct ResolvedCall {
    index: usize,
    call_id: String,
    raw_arguments: String,
    route: ToolRoute,
    payload: String,
    timeout: u64,
    plan_prefix: Option<&'static str>,
    mcp_server: Option<String>,
    background: bool,
    job_timeout: Option<u64>,
}

pub(super) struct ToolCallsCtx<'a> {
    pub events: &'a mpsc::UnboundedSender<AgentEvent>,
    pub loop_detector: &'a mut LoopDetector,
    pub doom_loop_reason: &'a mut Option<String>,
    pub poll_log_lens: &'a mut std::collections::HashMap<u64, u64>,
}

pub(super) async fn run_tool_calls_inner<C: Provider>(
    agent: &mut Agent<C>,
    tool_calls: Vec<crate::llm::ToolCall>,
    tools: &[crate::llm::ToolDefinition],
    ctx: &mut ToolCallsCtx<'_>,
    ends_turn_tool: Option<String>,
    last_step: bool,
) -> Result<bool, TurnOutcome> {
    let ToolCallsCtx {
        events,
        loop_detector,
        doom_loop_reason,
        poll_log_lens,
    } = ctx;
    let mut tools_used_this_round = false;
    let mut batch_failed = false;
    let mut round_images: Vec<ImageAttachment> = Vec::new();
    let mut batch: Vec<ResolvedCall> = Vec::new();
    let mut calls = tool_calls.into_iter();
    let mut next_index = 0usize;

    while let Some(call) = calls.next() {
        if last_step
            && ends_turn_tool
                .as_ref()
                .is_some_and(|t| t != &call.function.name)
        {
            push_tool_message(agent, call.id, "Last step: tool calls are refused except the ends-turn tool. Finish with the ends-turn tool or a plain-text reply.");
            continue;
        }
        if agent.cancel.is_cancelled() {
            push_tool_message(agent, call.id, "Execution cancelled by user.");
            for rem in calls.by_ref() {
                push_tool_message(agent, rem.id, "Execution cancelled by user.");
            }
            return Err(TurnOutcome::Aborted(
                "Execution cancelled by user.".to_string(),
            ));
        }
        if doom_loop_reason.is_some() {
            push_tool_message(agent, call.id, "Skipped due to doom-loop guardrail.");
            continue;
        }
        let index = next_index;
        next_index += 1;
        let mut sink = BatchSink {
            batch_failed: &mut batch_failed,
            events,
            loop_detector,
            doom_loop_reason,
            poll_log_lens,
            tools_used_this_round: &mut tools_used_this_round,
            round_images: &mut round_images,
        };
        match plan_call(agent, index, call, tools, &mut sink, &mut calls).await? {
            CallPlan::Batched(resolved) => batch.push(resolved),
            CallPlan::Sequential(resolved) => {
                flush_batch(agent, &mut batch, &mut sink).await?;
                execute_sequential(agent, resolved, &mut sink, &mut calls).await?;
            }
            CallPlan::Handled => {}
        }
    }
    let mut sink = BatchSink {
        batch_failed: &mut batch_failed,
        events,
        loop_detector,
        doom_loop_reason,
        poll_log_lens,
        tools_used_this_round: &mut tools_used_this_round,
        round_images: &mut round_images,
    };
    flush_batch(agent, &mut batch, &mut sink).await?;
    if batch_failed {
        for rem in calls.by_ref() {
            push_tool_message(
                agent,
                rem.id,
                "Skipped: an earlier tool call in this step failed.",
            );
        }
    }
    if !round_images.is_empty() {
        let msg = Message::user_with_images("Attached image(s) from tool result:", &round_images);
        agent.context_tokens = agent
            .context_tokens
            .saturating_add(estimate_message_tokens(&msg));
        agent.record_message(&msg);
    }
    if tools_used_this_round {
        notify_finished_jobs(agent, events);
    }
    Ok(tools_used_this_round)
}

struct BatchSink<'a> {
    batch_failed: &'a mut bool,
    events: &'a mpsc::UnboundedSender<AgentEvent>,
    loop_detector: &'a mut LoopDetector,
    doom_loop_reason: &'a mut Option<String>,
    poll_log_lens: &'a mut std::collections::HashMap<u64, u64>,
    tools_used_this_round: &'a mut bool,
    round_images: &'a mut Vec<ImageAttachment>,
}

async fn flush_batch<C: Provider>(
    agent: &mut Agent<C>,
    batch: &mut Vec<ResolvedCall>,
    sink: &mut BatchSink<'_>,
) -> Result<(), TurnOutcome> {
    if batch.is_empty() {
        return Ok(());
    }
    let batch = std::mem::take(batch);
    run_parallel_batch(agent, batch, sink).await
}

fn abort_all<C: Provider>(
    agent: &mut Agent<C>,
    call_id: String,
    remaining: &mut (dyn Iterator<Item = crate::llm::ToolCall> + Send),
) -> TurnOutcome {
    let interrupted = agent.cancel.is_user_interrupt();
    let msg = TOOL_INTERRUPTED_MSG;
    push_tool_message(agent, call_id, msg);
    for rem in remaining {
        push_tool_message(agent, rem.id, msg);
    }
    if interrupted {
        TurnOutcome::Aborted("Execution cancelled by user.".to_string())
    } else {
        TurnOutcome::Interrupted
    }
}

/// Sequential pre-pass: route, hooks, Plan Mode, approval. Only calls
/// that pass all four may join a parallel batch; anything else is
/// resolved here and handed to the sequential executor.
async fn plan_call<C: Provider>(
    agent: &mut Agent<C>,
    index: usize,
    call: crate::llm::ToolCall,
    tools: &[crate::llm::ToolDefinition],
    sink: &mut BatchSink<'_>,
    remaining: &mut (dyn Iterator<Item = crate::llm::ToolCall> + Send),
) -> Result<CallPlan, TurnOutcome> {
    let BatchSink {
        batch_failed: _,
        events,
        loop_detector,
        doom_loop_reason,
        poll_log_lens: _,
        tools_used_this_round,
        round_images: _,
    } = sink;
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
            doom_loop_reason,
        );
        push_tool_message(agent, call.id, msg);
        return Ok(CallPlan::Handled);
    };

    if let Some(kind) = route.builtin_kind() {
        if kind == ToolKind::Tasks {
            handle_tasks_tool_call(
                agent,
                call.id,
                &call.function.arguments,
                events,
                loop_detector,
                doom_loop_reason,
            )
            .await;
            return Ok(CallPlan::Handled);
        }
        let parsed = match kind {
            ToolKind::Bash => serde_json::from_str::<BashArgs>(&call.function.arguments)
                .map(|a| (a.command, a.timeout_secs, a.background, a.job_timeout_secs))
                .map_err(|e| format!("Failed to parse bash arguments: {e}")),
            ToolKind::ExecuteCode => {
                serde_json::from_str::<ExecuteCodeArgs>(&call.function.arguments)
                    .map(|a| (a.code, a.timeout_secs, false, None))
                    .map_err(|e| format!("Failed to parse execute_code arguments: {e}"))
            }
            ToolKind::Skill => serde_json::from_str::<SkillArgs>(&call.function.arguments)
                .map(|a| (a.skill_id, None, false, None))
                .map_err(|e| format!("Failed to parse skill arguments: {e}")),
            ToolKind::Tasks => Err("tasks tool is handled separately".to_string()),
            ToolKind::ToolSearch => Ok((call.function.arguments.clone(), Some(30), false, None)),
        };
        let (payload, timeout_opt, background, job_timeout_opt) = match parsed {
            Ok(v) => v,
            Err(mut msg) => {
                apply_loop_action(
                    loop_detector.record(kind.name(), &call.function.arguments, true),
                    &mut msg,
                    events,
                    doom_loop_reason,
                );
                push_tool_message(agent, call.id, msg);
                return Ok(CallPlan::Handled);
            }
        };
        let requested_timeout = match timeout_opt {
            Some(explicit) => explicit,
            None if kind == ToolKind::Bash => agent
                .components
                .timeout_for_command(&payload, agent.default_timeout)
                .map_or(agent.default_timeout, |t| t.max(agent.default_timeout)),
            None => agent.default_timeout,
        };
        let effective_timeout = requested_timeout.clamp(1, crate::tool::MAX_TIMEOUT_SECS);

        if let Some(reason) = check_pre_tool_hooks(agent, kind.name(), &payload, events).await {
            **tools_used_this_round = true;
            let mut msg = format!("Blocked by a user hook: {reason}");
            apply_loop_action(
                loop_detector.record(kind.name(), &payload, true),
                &mut msg,
                events,
                doom_loop_reason,
            );
            push_tool_message(agent, call.id, msg);
            return Ok(CallPlan::Handled);
        }

        if background && kind == ToolKind::Bash {
            if agent.execution_mode().is_plan() {
                let mut msg = "Blocked in Plan Mode: background jobs mutate state and cannot be started. Use read-only commands to inspect the codebase and present your plan.".to_string();
                apply_loop_action(
                    loop_detector.record(kind.name(), &payload, true),
                    &mut msg,
                    events,
                    doom_loop_reason,
                );
                push_tool_message(agent, call.id, msg);
                return Ok(CallPlan::Handled);
            }
            let job_timeout = job_timeout_opt.unwrap_or(jobs::DEFAULT_JOB_TIMEOUT_SECS);
            let job_timeout = job_timeout.clamp(1, jobs::MAX_JOB_TIMEOUT_SECS);
            let risk_warning = if agent.execution_mode().is_yolo() {
                None
            } else {
                match classify_command_risk(kind, &payload, &agent.workdir) {
                    CommandRisk::HighRisk { reason } => Some(reason.to_string()),
                    CommandRisk::Safe => None,
                }
            };
            let needs_approval = !agent.execution_mode().is_yolo()
                && (risk_warning.is_some() || !agent.execution_mode().is_auto());
            if needs_approval {
                debug_log::log(
                    "guardrail.approval",
                    &format!(
                        "requesting approval kind={} background=true risk={risk_warning:?} cmd={payload}",
                        kind.name()
                    ),
                );
                let cancel = agent.cancel.clone();
                let appr = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => ApprovalOutcome::Aborted,
                    res = request_approval(
                        agent,
                        ToolRoute::Builtin(kind),
                        &payload,
                        job_timeout,
                        risk_warning,
                        Some(job_timeout),
                        events,
                    ) => res,
                };
                match appr {
                    ApprovalOutcome::Proceed => {}
                    ApprovalOutcome::Declined => {
                        debug_log::log("guardrail.approval", "decision=decline");
                        push_tool_message(
                            agent,
                            call.id,
                            "Background job declined by user.".to_string(),
                        );
                        return Ok(CallPlan::Handled);
                    }
                    ApprovalOutcome::Aborted => {
                        debug_log::log("guardrail.approval", "decision=abort");
                        return Err(abort_all(agent, call.id, remaining));
                    }
                }
            }
            return Ok(CallPlan::Sequential(ResolvedCall {
                index,
                call_id: call.id,
                raw_arguments: call.function.arguments,
                route,
                payload,
                timeout: requested_timeout,
                plan_prefix: None,
                mcp_server: None,
                background: true,
                job_timeout: Some(job_timeout),
            }));
        }

        if agent.execution_mode().is_plan() {
            let decision = if kind == ToolKind::Bash
                && parse_simple_harness_run_component(&payload)
                    .is_some_and(|name| agent.components.is_read_only_component(name))
            {
                PlanModeDecision::AllowReadOnly
            } else {
                classify_plan_mode_command(kind, &payload)
            };
            match decision {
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
                        doom_loop_reason,
                    );
                    push_tool_message(agent, call.id, msg);
                    return Ok(CallPlan::Handled);
                }
                PlanModeDecision::AllowReadOnly => {
                    let resolved = ResolvedCall {
                        index,
                        call_id: call.id,
                        raw_arguments: call.function.arguments,
                        route,
                        payload,
                        timeout: requested_timeout,
                        plan_prefix: Some("Plan Mode (read-only):\n"),
                        mcp_server: None,
                        background: false,
                        job_timeout: None,
                    };
                    return Ok(if kind == ToolKind::Bash {
                        CallPlan::Batched(resolved)
                    } else {
                        CallPlan::Sequential(resolved)
                    });
                }
            }
        }

        let risk_warning = if agent.execution_mode().is_yolo() {
            None
        } else {
            match classify_command_risk(kind, &payload, &agent.workdir) {
                CommandRisk::HighRisk { reason } => Some(reason.to_string()),
                CommandRisk::Safe => None,
            }
        };
        let needs_approval = !agent.execution_mode().is_yolo()
            && (risk_warning.is_some() || !agent.execution_mode().is_auto());
        if needs_approval {
            debug_log::log(
                "guardrail.approval",
                &format!(
                    "requesting approval kind={} risk={risk_warning:?} cmd={payload}",
                    kind.name()
                ),
            );
            let cancel = agent.cancel.clone();
            let appr = tokio::select! {
                biased;
                _ = cancel.cancelled() => ApprovalOutcome::Aborted,
                res = request_approval(
                    agent,
                    ToolRoute::Builtin(kind),
                    &payload,
                    effective_timeout,
                    risk_warning,
                    None,
                    events,
                ) => res,
            };
            match appr {
                ApprovalOutcome::Proceed => {
                    debug_log::log("guardrail.approval", "decision=approve");
                }
                ApprovalOutcome::Declined => {
                    debug_log::log("guardrail.approval", "decision=decline");
                    push_tool_message(agent, call.id, "Execution declined by user.".to_string());
                    return Ok(CallPlan::Handled);
                }
                ApprovalOutcome::Aborted => {
                    debug_log::log("guardrail.approval", "decision=abort");
                    return Err(abort_all(agent, call.id, remaining));
                }
            }
            return Ok(CallPlan::Sequential(ResolvedCall {
                index,
                call_id: call.id,
                raw_arguments: call.function.arguments,
                route,
                payload,
                timeout: requested_timeout,
                plan_prefix: None,
                mcp_server: None,
                background: false,
                job_timeout: None,
            }));
        }

        let resolved = ResolvedCall {
            index,
            call_id: call.id,
            raw_arguments: call.function.arguments,
            route,
            payload,
            timeout: requested_timeout,
            plan_prefix: None,
            mcp_server: None,
            background: false,
            job_timeout: None,
        };
        let read_only_bash = kind == ToolKind::Bash && bash_is_read_only(agent, &resolved.payload);
        Ok(if read_only_bash {
            CallPlan::Batched(resolved)
        } else {
            CallPlan::Sequential(resolved)
        })
    } else {
        // MCP call.
        let route_name = route.display_name();
        if let Some(reason) =
            check_pre_tool_hooks(agent, &route_name, &call.function.arguments, events).await
        {
            **tools_used_this_round = true;
            let mut msg = format!("Blocked by a user hook: {reason}");
            apply_loop_action(
                loop_detector.record(&route_name, &call.function.arguments, true),
                &mut msg,
                events,
                doom_loop_reason,
            );
            push_tool_message(agent, call.id, msg);
            return Ok(CallPlan::Handled);
        }
        let mcp_info = agent.resolve_mcp_info(&route);
        let is_read_only = mcp_info.as_ref().is_some_and(|i| i.read_only);
        let server_requires_approval = mcp_info.as_ref().is_some_and(|i| i.requires_approval);
        let mcp_timeout = agent.mcp_call_timeout(&route);
        let mcp_server = mcp_info.as_ref().map(|i| i.server.clone());
        let make_resolved = |plan_prefix: Option<&'static str>| ResolvedCall {
            index,
            call_id: call.id.clone(),
            raw_arguments: call.function.arguments.clone(),
            route: route.clone(),
            payload: call.function.arguments.clone(),
            timeout: mcp_timeout,
            plan_prefix,
            mcp_server: mcp_server.clone(),
            background: false,
            job_timeout: None,
        };

        if agent.execution_mode().is_plan() {
            if is_read_only {
                return Ok(CallPlan::Batched(make_resolved(Some(
                    "Plan Mode (read-only):\n",
                ))));
            }
            let reason = format!("MCP tool '{route_name}' is not read-only (no read_only server flag or readOnlyHint)");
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
                "Blocked in Plan Mode: {reason}. You are in read-only Plan Mode; use read-only bash commands or read-only MCP tools to inspect context and present your plan."
            );
            apply_loop_action(
                loop_detector.record(&route_name, &call.function.arguments, true),
                &mut msg,
                events,
                doom_loop_reason,
            );
            push_tool_message(agent, call.id, msg);
            return Ok(CallPlan::Handled);
        }

        let risk_warning = if server_requires_approval {
            let srv = mcp_info
                .as_ref()
                .map(|i| i.server.as_str())
                .unwrap_or("mcp");
            Some(format!(
                "MCP server '{srv}' requires explicit approval (requires_approval: true)."
            ))
        } else if agent.execution_mode().is_yolo() {
            debug_log::log(
                "guardrail.approval",
                &format!("decision=yolo-skip kind={route_name}"),
            );
            None
        } else if !agent.execution_mode().is_auto() {
            Some(format!(
                "MCP tool '{route_name}' executes external server logic."
            ))
        } else {
            None
        };
        if risk_warning.is_some() {
            debug_log::log(
                "guardrail.approval",
                &format!(
                    "requesting approval kind={route_name} risk={risk_warning:?} cmd={}",
                    call.function.arguments
                ),
            );
            let cancel = agent.cancel.clone();
            let appr = tokio::select! {
                biased;
                _ = cancel.cancelled() => ApprovalOutcome::Aborted,
                res = request_approval(
                    agent,
                    route.clone(),
                    &call.function.arguments,
                    mcp_timeout,
                    risk_warning,
                    None,
                    events,
                ) => res,
            };
            match appr {
                ApprovalOutcome::Proceed => {
                    debug_log::log("guardrail.approval", "decision=approve");
                }
                ApprovalOutcome::Declined => {
                    debug_log::log("guardrail.approval", "decision=decline");
                    push_tool_message(agent, call.id, "Execution declined by user.".to_string());
                    return Ok(CallPlan::Handled);
                }
                ApprovalOutcome::Aborted => {
                    debug_log::log("guardrail.approval", "decision=abort");
                    return Err(abort_all(agent, call.id, remaining));
                }
            }
        }
        Ok(if is_read_only {
            CallPlan::Batched(make_resolved(None))
        } else {
            CallPlan::Sequential(make_resolved(None))
        })
    }
}

fn bash_is_read_only<C: Provider>(agent: &Agent<C>, payload: &str) -> bool {
    if parse_simple_harness_run_component(payload)
        .is_some_and(|name| agent.components.is_read_only_component(name))
    {
        return true;
    }
    matches!(
        classify_plan_mode_command(ToolKind::Bash, payload),
        PlanModeDecision::AllowReadOnly
    )
}

/// Execute one resolved call on the agent (never parallelized):
/// background jobs, execute_code, skill, tool_search, write-y bash,
/// non-read-only MCP, and approved calls.
async fn execute_sequential<C: Provider>(
    agent: &mut Agent<C>,
    resolved: ResolvedCall,
    sink: &mut BatchSink<'_>,
    remaining: &mut (dyn Iterator<Item = crate::llm::ToolCall> + Send),
) -> Result<(), TurnOutcome> {
    let BatchSink {
        batch_failed,
        events,
        loop_detector,
        doom_loop_reason,
        poll_log_lens,
        tools_used_this_round,
        round_images,
    } = sink;
    let call_id = resolved.call_id.clone();
    if resolved.background {
        let kind = ToolKind::Bash;
        let payload = resolved.payload.clone();
        let job_timeout = resolved
            .job_timeout
            .unwrap_or(jobs::DEFAULT_JOB_TIMEOUT_SECS);
        let job_timeout = job_timeout.clamp(1, jobs::MAX_JOB_TIMEOUT_SECS);
        **tools_used_this_round = true;
        match agent
            .jobs
            .spawn(&payload, &agent.workdir, job_timeout)
            .await
        {
            Ok(spawned) => {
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
                    call_id: call_id.clone(),
                });
                push_tool_message(agent, call_id, out);
            }
            Err(err) => {
                let mut msg = format!("Error: failed to start background job: {err:#}");
                apply_loop_action(
                    loop_detector.record(kind.name(), &payload, true),
                    &mut msg,
                    events,
                    doom_loop_reason,
                );
                push_tool_message(agent, call_id, msg);
            }
        }
        return Ok(());
    }

    let route = resolved.route.clone();
    let kind = route.builtin_kind();
    let cancel = agent.cancel.clone();
    let super::tools::ToolExecResult {
        text: mut formatted,
        failed,
        timed_out_secs,
        images,
    } = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            if kind == Some(ToolKind::ExecuteCode) {
                agent.python.reset();
                let sync = agent.host_tasks_sync.lock().await;
                agent.tasks = sync.tasks.clone();
                agent.task_file_stamp = sync.task_file_stamp.clone();
            }
            return Err(abort_all(agent, call_id, remaining));
        }
        res = execute_tool_call(agent, route.clone(), &resolved.payload, resolved.timeout, &call_id, events) => res,
    };
    **batch_failed = failed;
    agent.observe_tool_expectation(&route, &resolved.raw_arguments, failed);
    append_round_images(round_images, images);
    **tools_used_this_round = true;
    agent.used_mutating_tool = true;
    let record = if kind == Some(ToolKind::Bash) {
        match crate::tool::jobs::poll_job_log(&resolved.payload) {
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
            loop_detector.record_with_timeout(
                &route.display_name(),
                &resolved.payload,
                failed,
                timed_out_secs,
            ),
            &mut formatted,
            events,
            doom_loop_reason,
        );
    }
    let msg = match resolved.plan_prefix {
        Some(prefix) => format!("{prefix}{formatted}"),
        None => formatted,
    };
    push_tool_message(agent, call_id, msg);
    if failed {
        for rem in remaining {
            push_tool_message(
                agent,
                rem.id,
                "Skipped: an earlier tool call in this step failed.",
            );
        }
    }
    Ok(())
}

/// Run a pre-approved batch of read-only calls concurrently, capped at
/// `PARALLEL_BATCH_MAX` in flight and one in flight per MCP server
/// (so an MCP timeout's server kill cannot strand a sibling). Results
/// are pushed in original call order.
async fn run_parallel_batch<C: Provider>(
    agent: &mut Agent<C>,
    batch: Vec<ResolvedCall>,
    sink: &mut BatchSink<'_>,
) -> Result<(), TurnOutcome> {
    let BatchSink {
        batch_failed,
        events,
        loop_detector,
        doom_loop_reason,
        poll_log_lens,
        tools_used_this_round,
        round_images,
    } = sink;
    let ctx = agent.tool_exec_context();
    let cancel = agent.cancel.clone();
    let mut per_call_cancels: Vec<super::actor::CancelToken> = Vec::new();
    let mut pending: std::collections::VecDeque<ResolvedCall> = batch.into_iter().collect();
    let mut in_flight: futures_util::stream::FuturesUnordered<BatchFuture> =
        futures_util::stream::FuturesUnordered::new();
    let mut busy_servers: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut results: std::collections::BTreeMap<
        usize,
        (ResolvedCall, super::tools::ToolExecResult),
    > = std::collections::BTreeMap::new();

    loop {
        // Spawn while capacity and per-server slots allow.
        while in_flight.len() < PARALLEL_BATCH_MAX {
            let Some(next_idx) = pending.iter().position(|c| {
                c.mcp_server
                    .as_ref()
                    .is_none_or(|s| !busy_servers.contains(s))
            }) else {
                break;
            };
            let Some(call) = pending.remove(next_idx) else {
                break;
            };
            if let Some(server) = &call.mcp_server {
                busy_servers.insert(server.clone());
            }
            let ctx = ctx.clone();
            let events = events.clone();
            let per_call = super::actor::CancelToken::new();
            per_call_cancels.push(per_call.clone());
            let index = call.index;
            in_flight.push(Box::pin(async move {
                let result = match call.route.builtin_kind() {
                    Some(ToolKind::Bash) => {
                        super::tools::execute_bash_tool(
                            &ctx,
                            &call.payload,
                            call.timeout,
                            &call.call_id,
                            &events,
                        )
                        .await
                    }
                    _ => {
                        super::tools::execute_mcp_tool(
                            &ctx,
                            &call.route,
                            &call.payload,
                            call.timeout,
                            &call.call_id,
                            &events,
                        )
                        .await
                    }
                };
                (index, call, result)
            }));
        }
        if in_flight.is_empty() {
            break;
        }
        let (index, call, result) = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let user = cancel.is_user_interrupt();
                let _ = stop_in_flight(std::mem::replace(&mut in_flight, futures_util::stream::FuturesUnordered::new()), &per_call_cancels, &cancel, std::time::Duration::from_secs(COOPERATIVE_GRACE_SECS)).await;
                for c in pending.into_iter() {
                    push_tool_message(agent, c.call_id, TOOL_INTERRUPTED_MSG);
                }
                if user {
                    return Err(TurnOutcome::Aborted("Execution cancelled by user.".to_string()));
                } else {
                    return Err(TurnOutcome::Interrupted);
                }
            }
            joined = in_flight.next() => match joined {
                Some(v) => v,
                None => break,
            },
        };
        if let Some(server) = &call.mcp_server {
            busy_servers.remove(server);
        }
        results.insert(index, (call, result));
    }

    let mut ordered: Vec<(ResolvedCall, super::tools::ToolExecResult)> =
        results.into_values().collect();
    ordered.sort_by_key(|(c, _)| c.index);
    for (resolved, mut result) in ordered {
        if result.failed {
            **batch_failed = true;
        }
        if doom_loop_reason.is_some() {
            push_tool_message(
                agent,
                resolved.call_id.clone(),
                "Skipped due to doom-loop guardrail.",
            );
            continue;
        }
        agent.observe_tool_expectation(&resolved.route, &resolved.raw_arguments, result.failed);
        append_round_images(round_images, result.images);
        **tools_used_this_round = true;
        let record = if resolved.route.builtin_kind() == Some(ToolKind::Bash) {
            match crate::tool::jobs::poll_job_log(&resolved.payload) {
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
                loop_detector.record_with_timeout(
                    &resolved.route.display_name(),
                    &resolved.payload,
                    result.failed,
                    result.timed_out_secs,
                ),
                &mut result.text,
                events,
                doom_loop_reason,
            );
        }
        let msg = match resolved.plan_prefix {
            Some(prefix) => format!("{prefix}{}", result.text),
            None => result.text,
        };
        push_tool_message(agent, resolved.call_id, msg);
    }
    Ok(())
}

fn append_round_images(dst: &mut Vec<ImageAttachment>, src: Vec<ImageAttachment>) {
    for img in src {
        if dst.len() >= MAX_IMAGES_PER_TURN {
            break;
        }
        if !dst.iter().any(|existing| existing.id == img.id) {
            dst.push(img);
        }
    }
}

pub(super) fn build_messages_for_llm<C: Provider>(agent: &Agent<C>) -> Cow<'_, [Message]> {
    let needs_plan = agent.execution_mode().is_plan();
    let needs_hydrate = agent.projected_messages().iter().any(Message::has_images);
    let needs_nudge = agent.pending_ephemeral_nudge.is_some();
    let needs_decision_nudge = agent.pending_decision_nudge;
    let needs_expectation = agent.pending_expectation_reminder.is_some();
    if !needs_plan && !needs_hydrate && !needs_nudge && !needs_decision_nudge && !needs_expectation
    {
        return Cow::Owned(agent.projected_messages());
    }
    let mut msgs = agent.projected_messages();
    if needs_hydrate {
        for msg in &mut msgs {
            if let Some(MessageContent::Parts(parts)) = &mut msg.content {
                for part in parts.iter_mut() {
                    if let ContentPart::ImageUrl { image_url } = part {
                        if let Some((id, fmt)) = parse_attachment_uri(&image_url.url) {
                            match agent
                                .attachment_store
                                .as_ref()
                                .and_then(|store| store.to_data_url(id, fmt).ok())
                            {
                                Some(data_url) => image_url.url = data_url,
                                None => {
                                    *part = ContentPart::Text {
                                        text: format!("[missing image attachment: {id}]"),
                                    };
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if needs_plan {
        msgs.push(Message::user(plan_mode_system_addendum_with_decisions(
            agent.tasks_enabled,
            agent.decisions_enabled,
        )));
    }
    if let Some(nudge) = agent.pending_ephemeral_nudge {
        msgs.push(Message::user(nudge));
    }
    if agent.pending_decision_nudge {
        msgs.push(Message::user(DECISIONS_NUDGE_TEXT));
    }
    if let Some(reminder) = &agent.pending_expectation_reminder {
        msgs.push(Message::user(reminder.message()));
    }
    Cow::Owned(msgs)
}

async fn handle_tasks_tool_call<C: Provider>(
    agent: &mut Agent<C>,
    call_id: String,
    raw_arguments: &str,
    events: &mpsc::UnboundedSender<AgentEvent>,
    loop_detector: &mut LoopDetector,
    doom_loop_reason: &mut Option<String>,
) {
    let args = match serde_json::from_str::<TasksArgs>(raw_arguments) {
        Ok(args) => args,
        Err(err) => {
            let mut msg = format!("Failed to parse tasks arguments: {err}");
            apply_loop_action(
                loop_detector.record(ToolKind::Tasks.name(), raw_arguments, true),
                &mut msg,
                events,
                doom_loop_reason,
            );
            push_tool_message(agent, call_id, msg);
            return;
        }
    };

    if let Some(reason) =
        check_pre_tool_hooks(agent, ToolKind::Tasks.name(), raw_arguments, events).await
    {
        let mut msg = format!("Blocked by a user hook: {reason}");
        apply_loop_action(
            loop_detector.record(ToolKind::Tasks.name(), raw_arguments, true),
            &mut msg,
            events,
            doom_loop_reason,
        );
        push_tool_message(agent, call_id, msg);
        return;
    }

    if !agent.tasks_enabled {
        let mut msg = "Error: task tracking is disabled.".to_string();
        apply_loop_action(
            loop_detector.record(ToolKind::Tasks.name(), raw_arguments, true),
            &mut msg,
            events,
            doom_loop_reason,
        );
        push_tool_message(agent, call_id, msg);
        return;
    }

    let (mut next_list, expected_stamp) =
        if let (Some(store), Some(session_id)) = (&agent.task_store, &agent.task_session_id) {
            match store.load_if_exists(session_id) {
                Ok(Some(loaded)) => (loaded.list, Some(loaded.stamp)),
                Ok(None) => (TaskList::default(), None),
                Err(err) => {
                    let mut msg = format!("Error: failed to read task store: {err:#}");
                    apply_loop_action(
                        loop_detector.record(ToolKind::Tasks.name(), raw_arguments, true),
                        &mut msg,
                        events,
                        doom_loop_reason,
                    );
                    push_tool_message(agent, call_id, msg);
                    return;
                }
            }
        } else {
            (agent.tasks.clone(), None)
        };

    let outcome = match next_list.apply_action(args) {
        Ok(outcome) => outcome,
        Err(err) => {
            let mut msg = format!("Error: {err}");
            apply_loop_action(
                loop_detector.record(ToolKind::Tasks.name(), raw_arguments, true),
                &mut msg,
                events,
                doom_loop_reason,
            );
            push_tool_message(agent, call_id, msg);
            return;
        }
    };

    if let TaskActionOutcome::Mutated { cleared } = outcome {
        if let (Some(store), Some(session_id)) = (&agent.task_store, &agent.task_session_id) {
            if cleared {
                if let Err(err) = store.delete_checked(session_id, expected_stamp.as_ref()) {
                    let mut msg = format!("Error: failed to clear task store: {err:#}");
                    apply_loop_action(
                        loop_detector.record(ToolKind::Tasks.name(), raw_arguments, true),
                        &mut msg,
                        events,
                        doom_loop_reason,
                    );
                    push_tool_message(agent, call_id, msg);
                    return;
                }
                agent.task_file_stamp = None;
            } else {
                match store.save_checked(session_id, &next_list, expected_stamp.as_ref()) {
                    Ok(new_stamp) => {
                        agent.task_file_stamp = Some(new_stamp);
                    }
                    Err(err) => {
                        let mut msg = format!("Error: failed to save task store: {err:#}");
                        apply_loop_action(
                            loop_detector.record(ToolKind::Tasks.name(), raw_arguments, true),
                            &mut msg,
                            events,
                            doom_loop_reason,
                        );
                        push_tool_message(agent, call_id, msg);
                        return;
                    }
                }
            }
        }
        agent.tasks = next_list;
        let _ = events.send(AgentEvent::TasksUpdated(agent.tasks.clone()));
    } else if agent.tasks != next_list {
        agent.tasks = next_list;
    }

    let compact_tokens = agent.budgets.compact_tokens;
    let context_window = agent.budgets.context_window;
    let context_window_pct = (compact_tokens > 0
        && context_window > 0
        && agent.context_tokens.saturating_mul(100) >= compact_tokens.saturating_mul(85))
    .then(|| ((agent.context_tokens.saturating_mul(100)) / context_window).min(100) as u8);

    let mut reply = match outcome {
        TaskActionOutcome::ReadOnly => agent.tasks.format_list(agent.budgets.max_output_bytes),
        TaskActionOutcome::Mutated { .. } => agent.tasks.format_ack(context_window_pct),
    };
    apply_loop_action(
        loop_detector.record(ToolKind::Tasks.name(), raw_arguments, false),
        &mut reply,
        events,
        doom_loop_reason,
    );
    push_tool_message(agent, call_id, reply);
}

pub(super) async fn request_approval<C: Provider>(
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
        Ok(ApprovalDecision::Approve) => {
            if agent.execution_mode().is_plan() {
                let _ = events.send(AgentEvent::ToolDeclined {
                    kind: kind.clone(),
                    command: payload.to_string(),
                });
                return ApprovalOutcome::Declined;
            }
            ApprovalOutcome::Proceed
        }
        Ok(ApprovalDecision::ApproveAll) => {
            if agent.execution_mode().is_plan() {
                let _ = events.send(AgentEvent::ToolDeclined {
                    kind: kind.clone(),
                    command: payload.to_string(),
                });
                return ApprovalOutcome::Declined;
            }
            if matches!(agent.execution_mode(), ExecutionMode::Confirm) {
                agent.set_execution_mode(ExecutionMode::Auto);
                let _ = events.send(AgentEvent::AutoApproveChanged(true));
            }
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

pub async fn run_turn<C: Provider>(
    agent: &mut Agent<C>,
    user_input: &str,
    events: &mpsc::UnboundedSender<AgentEvent>,
) {
    run_turn_with_images(agent, user_input, &[], events).await;
}

pub async fn run_turn_with_images<C: Provider>(
    agent: &mut Agent<C>,
    user_input: &str,
    images: &[ImageAttachment],
    events: &mpsc::UnboundedSender<AgentEvent>,
) {
    let policy = CompactionPolicy {
        compact_tokens: agent.budgets.compact_tokens,
        compact_message_count: agent.compact_message_count,
    };
    if agent.needs_compaction_for_incoming_with_images(policy, user_input, images) {
        agent.compact_conversation(events).await;
    }
    let max_turns = NonZeroUsize::new(agent.max_turns.unwrap_or(DEFAULT_MAX_TURNS));
    let _ = run_turn_inner(
        agent,
        user_input,
        images,
        max_turns,
        policy,
        CompactionMode::MidTurnInteractive { user_input },
        events,
    )
    .await;
    agent.refresh_snapshot();
    let _ = events.send(AgentEvent::TurnFinished);
}

#[cfg(test)]
mod step_tests {
    use super::*;
    use crate::agent::actor::{CancelToken, InterruptKind};
    use std::time::Duration;

    #[test]
    fn last_step_only_on_final() {
        let one = NonZeroUsize::new(1);
        let two = NonZeroUsize::new(2);
        assert!(is_last_step(0, one));
        assert!(is_last_step(1, two));
        assert!(!is_last_step(0, two));
        assert!(!is_last_step(9, None));
    }

    #[tokio::test]
    async fn cooperative_tool_settles_within_grace() {
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        let set = futures_util::stream::FuturesUnordered::from_iter([Box::pin(async move {
            c2.cancelled().await;
            42u32
        })]);
        let out = stop_in_flight(
            set,
            std::slice::from_ref(&cancel),
            &CancelToken::new(),
            Duration::from_secs(COOPERATIVE_GRACE_SECS),
        )
        .await;
        // trigger() marks awaiting via cancelled() having run; verify result arrived
        assert_eq!(out, vec![42]);
    }

    #[tokio::test]
    async fn non_cooperative_tool_is_interrupted_after_grace() {
        let parent = CancelToken::new();
        let set = futures_util::stream::FuturesUnordered::from_iter([Box::pin(async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            7u32
        })]);
        let started = std::time::Instant::now();
        let out = stop_in_flight(
            set,
            &[CancelToken::new()],
            &parent,
            Duration::from_millis(50),
        )
        .await;
        assert!(out.is_empty());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn user_and_system_interrupts_distinct() {
        let u = CancelToken::new();
        u.cancel_as(InterruptKind::User);
        assert!(u.is_user_interrupt());
        let s = CancelToken::new();
        s.cancel_as(InterruptKind::System);
        assert!(!s.is_user_interrupt());
        assert_eq!(s.interrupt_kind(), Some(InterruptKind::System));
    }
}
