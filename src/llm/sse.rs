use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;

use super::types::{
    ChatCompletionResponse, Choice, FunctionCall, Message, StreamChunk, ToolCall, Usage,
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
}

#[derive(Debug, Default, Deserialize)]
struct DeltaMessage {
    #[serde(default)]
    role: Option<String>,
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

/// Stateful accumulator that parses OpenAI-compatible SSE `data:` lines into live
/// `StreamChunk`s and a final assembled `ChatCompletionResponse`.
#[derive(Debug, Default)]
pub struct SseAccumulator {
    role: Option<String>,
    content: String,
    tool_calls: BTreeMap<usize, ToolCall>,
    usage: Option<Usage>,
}

impl SseAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds a single SSE line (with or without trailing `\r`). Returns any live text/reasoning deltas.
    pub fn feed_line(&mut self, raw_line: &str) -> Result<Vec<StreamChunk>> {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(':') {
            return Ok(Vec::new());
        }
        let Some(data) = line.strip_prefix("data:") else {
            return Ok(Vec::new());
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Ok(Vec::new());
        }

        let chunk: ChatCompletionChunk = serde_json::from_str(data)
            .with_context(|| format!("Failed to parse SSE chunk JSON: {data}"))?;

        if let Some(usage) = chunk.usage {
            self.usage = Some(usage);
        }

        let mut emitted = Vec::new();
        if let Some(choice) = chunk.choices.into_iter().next() {
            if let Some(role) = choice.delta.role {
                self.role = Some(role);
            }
            if let Some(reasoning) = choice.delta.reasoning_content {
                if !reasoning.is_empty() {
                    emitted.push(StreamChunk::ReasoningDelta(reasoning));
                }
            }
            if let Some(text) = choice.delta.content {
                if !text.is_empty() {
                    self.content.push_str(&text);
                    emitted.push(StreamChunk::TextDelta(text));
                }
            }
            if let Some(delta_calls) = choice.delta.tool_calls {
                for dc in delta_calls {
                    let entry = self.tool_calls.entry(dc.index).or_insert_with(|| ToolCall {
                        id: String::new(),
                        kind: "function".to_string(),
                        function: FunctionCall {
                            name: String::new(),
                            arguments: String::new(),
                        },
                    });
                    if let Some(id) = dc.id {
                        if !id.is_empty() {
                            entry.id = id;
                        }
                    }
                    if let Some(kind) = dc.kind {
                        if !kind.is_empty() {
                            entry.kind = kind;
                        }
                    }
                    if let Some(func) = dc.function {
                        if let Some(name) = func.name {
                            entry.function.name.push_str(&name);
                        }
                        if let Some(args) = func.arguments {
                            entry.function.arguments.push_str(&args);
                        }
                    }
                }
            }
        }

        Ok(emitted)
    }

    pub fn finish(self) -> ChatCompletionResponse {
        let tool_calls: Vec<ToolCall> = self
            .tool_calls
            .into_iter()
            .enumerate()
            .map(|(i, (_, mut call))| {
                if call.id.is_empty() {
                    call.id = format!("call_{i}");
                }
                call
            })
            .collect();

        let message = Message {
            role: self.role.unwrap_or_else(|| "assistant".to_string()),
            content: if self.content.is_empty() {
                None
            } else {
                Some(self.content)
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
