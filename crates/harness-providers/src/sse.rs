use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

use crate::{
    ChatCompletionResponse, Choice, FunctionCall, Message, MessageContent, MessageRole,
    ProviderEvent, StopReason, StreamChunk, ToolCall, Usage,
};

#[derive(Debug, Deserialize)]
struct ChatCompletionChunk {
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Debug, Deserialize)]
struct ChunkChoice {
    #[serde(default)]
    delta: DeltaMessage,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct DeltaMessage {
    #[serde(default)]
    role: Option<MessageRole>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<DeltaToolCall>>,
}

#[derive(Debug, Deserialize)]
struct DeltaToolCall {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    function: Option<DeltaFunctionCall>,
}

#[derive(Debug, Deserialize)]
struct DeltaFunctionCall {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Debug, Default)]
pub struct SseAccumulator {
    role: Option<MessageRole>,
    content: String,
    tool_calls: BTreeMap<usize, ToolCall>,
    started_tool_calls: BTreeSet<usize>,
    used_tool_ids: BTreeSet<String>,
    usage: Option<Usage>,
    finish_reason: Option<String>,
    done: bool,
}

impl SseAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    pub fn usage(&self) -> Option<Usage> {
        self.usage.clone()
    }

    pub fn stop_reason(&self) -> StopReason {
        if !self.tool_calls.is_empty() || self.finish_reason.as_deref() == Some("tool_calls") {
            StopReason::ToolCalls
        } else if self.finish_reason.as_deref() == Some("length") {
            StopReason::Length
        } else {
            StopReason::EndTurn
        }
    }

    fn alloc_synthetic_id(&mut self, preferred: usize) -> String {
        let mut n = preferred;
        loop {
            let candidate = format!("call_{n}");
            if self.used_tool_ids.insert(candidate.clone()) {
                return candidate;
            }
            n = n.wrapping_add(1);
        }
    }

    pub fn feed_line(&mut self, raw_line: &str) -> Result<Vec<StreamChunk>> {
        let events = self.feed_line_events(raw_line)?;
        let mut emitted = Vec::new();
        for event in events {
            match event {
                ProviderEvent::TextDelta(text) => emitted.push(StreamChunk::TextDelta(text)),
                ProviderEvent::ReasoningDelta(text) => {
                    emitted.push(StreamChunk::ReasoningDelta(text))
                }
                _ => {}
            }
        }
        Ok(emitted)
    }

    pub fn feed_line_events(&mut self, raw_line: &str) -> Result<Vec<ProviderEvent>> {
        if self.done {
            return Ok(Vec::new());
        }
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(':') {
            return Ok(Vec::new());
        }
        let Some(data) = line.strip_prefix("data:") else {
            return Ok(Vec::new());
        };
        let data = data.trim();
        if data.is_empty() {
            return Ok(Vec::new());
        }
        if data == "[DONE]" {
            self.done = true;
            return Ok(Vec::new());
        }

        let chunk: ChatCompletionChunk = serde_json::from_str(data)
            .with_context(|| format!("Failed to parse SSE chunk JSON: {data}"))?;

        if let Some(usage) = chunk.usage {
            self.usage = Some(usage);
        }

        let mut emitted = Vec::new();
        if let Some(choice) = chunk.choices.into_iter().next() {
            if let Some(reason) = choice.finish_reason {
                if !reason.is_empty() {
                    self.finish_reason = Some(reason);
                }
            }
            if let Some(role) = choice.delta.role {
                self.role = Some(role);
            }
            if let Some(reasoning) = choice.delta.reasoning_content {
                if !reasoning.is_empty() {
                    emitted.push(ProviderEvent::ReasoningDelta(reasoning));
                }
            }
            if let Some(text) = choice.delta.content {
                if !text.is_empty() {
                    self.content.push_str(&text);
                    emitted.push(ProviderEvent::TextDelta(text));
                }
            }
            if let Some(delta_calls) = choice.delta.tool_calls {
                for dc in delta_calls {
                    let assigned_id = if let Some(existing) = self.tool_calls.get_mut(&dc.index) {
                        if existing.id.is_empty() {
                            let chosen = match dc.id {
                                Some(id)
                                    if !id.is_empty() && self.used_tool_ids.insert(id.clone()) =>
                                {
                                    id
                                }
                                _ => self.alloc_synthetic_id(dc.index),
                            };
                            if let Some(entry) = self.tool_calls.get_mut(&dc.index) {
                                entry.id = chosen;
                            }
                        }
                        self.tool_calls
                            .get(&dc.index)
                            .map(|e| e.id.clone())
                            .unwrap_or_default()
                    } else {
                        let id = match dc.id {
                            Some(id) if !id.is_empty() && self.used_tool_ids.insert(id.clone()) => {
                                id
                            }
                            _ => self.alloc_synthetic_id(dc.index),
                        };
                        self.tool_calls.insert(
                            dc.index,
                            ToolCall {
                                id: id.clone(),
                                kind: "function".to_string(),
                                function: FunctionCall {
                                    name: String::new(),
                                    arguments: String::new(),
                                },
                            },
                        );
                        id
                    };

                    if let Some(entry) = self.tool_calls.get_mut(&dc.index) {
                        if let Some(kind) = dc.kind {
                            if !kind.is_empty() {
                                entry.kind = kind;
                            }
                        }
                        let (name_delta, args_delta) = match dc.function {
                            Some(func) => (func.name, func.arguments),
                            None => (None, None),
                        };
                        let first_for_index = self.started_tool_calls.insert(dc.index);
                        if first_for_index {
                            let initial_name = name_delta.unwrap_or_default();
                            entry.function.name.push_str(&initial_name);
                            emitted.push(ProviderEvent::ToolCallStart {
                                id: assigned_id.clone(),
                                name: initial_name,
                            });
                        } else if let Some(name) = name_delta {
                            if !name.is_empty() {
                                entry.function.name.push_str(&name);
                                emitted.push(ProviderEvent::ToolCallStart {
                                    id: assigned_id.clone(),
                                    name,
                                });
                            }
                        }
                        if let Some(args) = args_delta {
                            if !args.is_empty() {
                                entry.function.arguments.push_str(&args);
                                emitted.push(ProviderEvent::ToolCallArgsDelta {
                                    id: assigned_id,
                                    delta: args,
                                });
                            }
                        }
                    }
                }
            }
        }

        Ok(emitted)
    }

    pub fn finish(mut self) -> ChatCompletionResponse {
        let mut explicit_ids: BTreeSet<String> = self
            .tool_calls
            .values()
            .filter(|call| !call.id.is_empty())
            .map(|call| call.id.clone())
            .collect();
        let mut next_synth = 0usize;
        let tool_calls: Vec<ToolCall> = self
            .tool_calls
            .into_values()
            .map(|mut call| {
                if call.id.is_empty() {
                    loop {
                        let candidate = format!("call_{next_synth}");
                        next_synth = next_synth.saturating_add(1);
                        if explicit_ids.insert(candidate.clone()) {
                            call.id = candidate;
                            break;
                        }
                    }
                }
                call
            })
            .collect();
        self.used_tool_ids.clear();

        let message = Message {
            role: self.role.unwrap_or(MessageRole::Assistant),
            content: if self.content.is_empty() {
                None
            } else {
                Some(MessageContent::Text(self.content))
            },
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls)
            },
            tool_call_id: None,
        };

        ChatCompletionResponse {
            choices: vec![Choice { message }],
            usage: self.usage,
        }
    }
}
