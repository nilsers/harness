use tokio::sync::mpsc;

use crate::goal::{build_compaction_prompt, build_post_compaction_prompt};
use crate::llm::{LlmClient, Message};

use super::{Agent, AgentEvent};

/// Maximum bytes kept per tool output when shrinking messages for a retry summarization call.
const SHRINK_TOOL_MAX_BYTES: usize = 2_000;
/// Maximum bytes kept per non-system message during hard fallback trimming.
const FALLBACK_MSG_MAX_BYTES: usize = 4_000;
/// Minimum number of recent atomic message groups to keep during shrink/fallback.
const MIN_RECENT_GROUPS: usize = 2;

#[derive(Debug, Clone, Copy)]
pub(super) struct CompactionPolicy {
    pub compact_tokens: u64,
    pub compact_message_count: usize,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum CompactionMode<'a> {
    /// Between user turns or manual `/compact`.
    BetweenTurns,
    /// Mid-turn during an interactive turn; keeps the active user request so work resumes.
    MidTurnInteractive { user_input: &'a str },
    /// Between autonomous Goal mode iterations; `run_goal` supplies the next prompt.
    GoalBetweenIterations { objective: &'a str },
    /// Mid-turn during autonomous Goal mode; replaces history with system + post-compaction prompt.
    GoalMidTurn {
        objective: &'a str,
        verify_code: Option<&'a str>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CompactionOutcome {
    Skipped,
    Compacted { summary: String },
    FallbackTrimmed,
}

impl CompactionOutcome {
    pub(super) fn did_compact(&self) -> bool {
        !matches!(self, Self::Skipped)
    }
}

/// Estimates token count for a single message using a conservative ~4 chars/token heuristic
/// plus a small per-message framing overhead.
pub(super) fn estimate_message_tokens(msg: &Message) -> u64 {
    let mut chars = 0usize;
    if let Some(content) = &msg.content {
        chars += content.chars().count();
    }
    if let Some(calls) = &msg.tool_calls {
        for call in calls {
            chars += call.function.name.chars().count();
            chars += call.function.arguments.chars().count();
            chars += 16;
        }
    }
    (chars / 4) as u64 + 8
}

/// Estimates total token count across a slice of messages.
pub(super) fn estimate_messages_tokens(messages: &[Message]) -> u64 {
    messages.iter().map(estimate_message_tokens).sum()
}

/// Returns true if an LLM client error looks like a context-window / prompt-too-long rejection
/// from OpenAI-compatible, vLLM, or local MLX servers.
pub(super) fn is_context_length_error(err: &anyhow::Error) -> bool {
    let text = format!("{err:#}").to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "context_length_exceeded",
        "maximum context length",
        "context window",
        "prompt is too long",
        "too many tokens",
        "exceeds the context",
        "max_model_len",
        "context length",
        "context_length",
        "input length",
        "token limit",
        "maximum prompt length",
    ];
    MARKERS.iter().any(|m| text.contains(m))
}

/// Truncates `s` on valid UTF-8 char boundaries, keeping head and tail when `s.len() > max_bytes`.
pub(super) fn truncate_utf8_head_tail(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    if max_bytes < 32 {
        let end = floor_char_boundary(s, max_bytes);
        return s[..end].to_string();
    }
    let marker = "\n... [truncated for compaction] ...\n";
    let budget = max_bytes.saturating_sub(marker.len());
    let head_budget = budget / 2;
    let tail_budget = budget - head_budget;

    let head_end = floor_char_boundary(s, head_budget);
    let tail_start = ceil_char_boundary(s, s.len().saturating_sub(tail_budget));
    if head_end >= tail_start {
        return s.to_string();
    }
    format!("{}{marker}{}", &s[..head_end], &s[tail_start..])
}

fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Splits non-system messages into atomic API-valid groups so an `assistant` message with
/// `tool_calls` is never separated from its matching `tool` response messages.
fn group_messages(msgs: &[Message]) -> Vec<Vec<Message>> {
    let mut groups: Vec<Vec<Message>> = Vec::new();
    let mut i = 0;
    while i < msgs.len() {
        let msg = &msgs[i];
        let has_tool_calls = msg.role == "assistant"
            && msg
                .tool_calls
                .as_ref()
                .is_some_and(|calls| !calls.is_empty());
        if has_tool_calls {
            let mut group = vec![msg.clone()];
            i += 1;
            while i < msgs.len() && msgs[i].role == "tool" {
                group.push(msgs[i].clone());
                i += 1;
            }
            groups.push(group);
        } else {
            groups.push(vec![msg.clone()]);
            i += 1;
        }
    }
    groups
}

/// Produces a smaller, API-valid copy of `messages` for retrying summarization when the full
/// history exceeded the model's context window: truncates oversized tool outputs and drops the
/// oldest half of message groups.
fn shrink_messages_for_summary(messages: &[Message]) -> Vec<Message> {
    let (system, rest) = match messages.split_first() {
        Some((first, tail)) if first.role == "system" => (Some(first.clone()), tail),
        _ => (None, messages),
    };

    let mut groups = group_messages(rest);
    if groups.len() > MIN_RECENT_GROUPS {
        let drop_count = (groups.len() / 2).min(groups.len() - MIN_RECENT_GROUPS);
        groups.drain(..drop_count);
    }

    let mut shrunk = Vec::with_capacity(messages.len());
    if let Some(sys) = system {
        shrunk.push(sys);
    }
    for group in groups {
        for mut msg in group {
            if msg.role == "tool" {
                if let Some(content) = msg.content.as_deref() {
                    if content.len() > SHRINK_TOOL_MAX_BYTES {
                        msg.content = Some(truncate_utf8_head_tail(content, SHRINK_TOOL_MAX_BYTES));
                    }
                }
            }
            shrunk.push(msg);
        }
    }
    shrunk
}

/// Deterministic sliding-window trim used only when LLM summarization fails during a reactive
/// context-overflow recovery. Preserves the system prompt, adds a resume notice, and keeps the
/// most recent API-valid message groups (truncating oversized payloads).
fn fallback_trim_messages(
    system_prompt: &str,
    messages: &[Message],
    mode: CompactionMode<'_>,
) -> Option<Vec<Message>> {
    let before_tokens = estimate_messages_tokens(messages);
    let rest = match messages.split_first() {
        Some((first, tail)) if first.role == "system" => tail,
        _ => messages,
    };

    let mut groups = group_messages(rest);
    let kept_groups: Vec<Vec<Message>> = if groups.len() > MIN_RECENT_GROUPS {
        let drop_count = (groups.len() / 2)
            .max(1)
            .min(groups.len() - MIN_RECENT_GROUPS);
        groups.drain(..drop_count);
        groups
    } else {
        groups
    };

    let mut trimmed = vec![Message::system(system_prompt.to_string())];
    match mode {
        CompactionMode::MidTurnInteractive { user_input } => {
            trimmed.push(Message::user(format!(
                "Earlier conversation history was trimmed to fit the context window. \
                 Continue working on the user's request without asking them to repeat themselves.\n\n\
                 Original request:\n{user_input}"
            )));
        }
        CompactionMode::GoalMidTurn { objective, .. }
        | CompactionMode::GoalBetweenIterations { objective } => {
            trimmed.push(Message::user(format!(
                "Earlier conversation history was trimmed to fit the context window. \
                 Continue working toward the goal objective:\n{objective}"
            )));
        }
        CompactionMode::BetweenTurns => {
            trimmed.push(Message::user(
                "Earlier conversation history was trimmed to fit the context window.",
            ));
        }
    }

    for group in kept_groups {
        for mut msg in group {
            if let Some(content) = msg.content.as_deref() {
                if content.len() > FALLBACK_MSG_MAX_BYTES {
                    msg.content = Some(truncate_utf8_head_tail(content, FALLBACK_MSG_MAX_BYTES));
                }
            }
            trimmed.push(msg);
        }
    }

    let after_tokens = estimate_messages_tokens(&trimmed);
    if trimmed.len() < messages.len() || after_tokens < before_tokens {
        Some(trimmed)
    } else {
        None
    }
}

fn build_compaction_request_prompt(mode: CompactionMode<'_>) -> String {
    match mode {
        CompactionMode::BetweenTurns => {
            "Summarize the conversation so far concisely (key decisions, files touched, \
             current state, and open items) so we can continue seamlessly. Do NOT call any tools."
                .to_string()
        }
        CompactionMode::MidTurnInteractive { user_input } => format!(
            "Context is getting long mid-task. Summarize your progress so far on the current request:\n\
             Original request: {user_input}\n\n\
             Provide a concise bullet list of: (1) what is already completed, \
             (2) relevant files/state/latest tool findings, and (3) exact next steps remaining to finish the request. \
             Do NOT call any tools."
        ),
        CompactionMode::GoalBetweenIterations { objective }
        | CompactionMode::GoalMidTurn { objective, .. } => build_compaction_prompt(objective),
    }
}

fn build_mid_turn_resume_prompt(user_input: &str, summary: &str) -> String {
    format!(
        "Context was compacted mid-task. Continue working on the user's request.\n\n\
         Original request:\n{user_input}\n\n\
         --- Progress Summary ---\n\
         {summary}\n\
         --- End Summary ---\n\n\
         Resume from the next remaining step without asking the user to repeat themselves."
    )
}

impl<C: LlmClient> Agent<C> {
    pub(super) fn needs_compaction_with(&self, policy: CompactionPolicy) -> bool {
        let token_triggered =
            policy.compact_tokens > 0 && self.cumulative_tokens >= policy.compact_tokens;
        let message_triggered = policy.compact_tokens == 0
            && policy.compact_message_count > 0
            && self.messages.len() >= policy.compact_message_count;
        token_triggered || message_triggered
    }

    /// Compacts conversation history according to `mode`.
    ///
    /// - First attempts LLM summarization of the current messages.
    /// - If that fails (e.g. because the history is already over the model's hard limit),
    ///   shrinks oversized tool outputs / oldest groups and retries summarization once.
    /// - If `allow_fallback_trim` is true and summarization still fails, performs a deterministic
    ///   sliding-window trim so reactive overflow recovery can resume work.
    pub(super) async fn compact_with_mode(
        &mut self,
        mode: CompactionMode<'_>,
        allow_fallback_trim: bool,
        events: &mpsc::UnboundedSender<AgentEvent>,
    ) -> CompactionOutcome {
        if !allow_fallback_trim && self.messages.len() <= 2 {
            return CompactionOutcome::Skipped;
        }
        self.repair_dangling_tool_calls();
        let before = self.messages.len();
        let request_prompt = build_compaction_request_prompt(mode);

        let summary = self
            .request_compaction_summary(self.messages.clone(), &request_prompt)
            .await;

        let summary = match summary {
            Some(s) => Some(s),
            None => {
                let shrunk = shrink_messages_for_summary(&self.messages);
                if shrunk.len() < self.messages.len()
                    || estimate_messages_tokens(&shrunk) < estimate_messages_tokens(&self.messages)
                {
                    self.request_compaction_summary(shrunk, &request_prompt)
                        .await
                } else {
                    None
                }
            }
        };

        if let Some(summary) = summary {
            self.messages = match mode {
                CompactionMode::BetweenTurns => vec![
                    Message::system(self.system_prompt.clone()),
                    Message::user(format!("Conversation summary so far:\n{summary}")),
                ],
                CompactionMode::MidTurnInteractive { user_input } => vec![
                    Message::system(self.system_prompt.clone()),
                    Message::user(build_mid_turn_resume_prompt(user_input, &summary)),
                ],
                CompactionMode::GoalBetweenIterations { .. } => {
                    vec![Message::system(self.system_prompt.clone())]
                }
                CompactionMode::GoalMidTurn {
                    objective,
                    verify_code,
                } => vec![
                    Message::system(self.system_prompt.clone()),
                    Message::user(build_post_compaction_prompt(
                        objective,
                        &summary,
                        verify_code,
                    )),
                ],
            };
            self.cumulative_tokens = estimate_messages_tokens(&self.messages);
            let after = self.messages.len();
            let _ = events.send(AgentEvent::ContextCompacted { before, after });
            return CompactionOutcome::Compacted { summary };
        }

        if allow_fallback_trim {
            if let Some(trimmed) = fallback_trim_messages(&self.system_prompt, &self.messages, mode)
            {
                self.messages = trimmed;
                self.cumulative_tokens = estimate_messages_tokens(&self.messages);
                let after = self.messages.len();
                let _ = events.send(AgentEvent::ContextCompacted { before, after });
                return CompactionOutcome::FallbackTrimmed;
            }
        }

        CompactionOutcome::Skipped
    }

    async fn request_compaction_summary(
        &mut self,
        mut summary_messages: Vec<Message>,
        request_prompt: &str,
    ) -> Option<String> {
        summary_messages.push(Message::user(request_prompt));

        let resp = self
            .client
            .chat_completion(&summary_messages, &[])
            .await
            .ok()?;
        if let Some(usage) = resp.usage {
            self.cumulative_tokens = self.cumulative_tokens.saturating_add(usage.total_tokens);
        }
        resp.choices
            .into_iter()
            .next()
            .and_then(|c| c.message.content)
            .filter(|s| !s.trim().is_empty())
    }
}
