//! Canonical append-only typed domain log for a conversation session.
//!
//! Assistant tool calls and their outcomes are paired at the type level,
//! making dangling `tool_call_id`s unrepresentable inside core session state.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::image::ImageAttachment;
use crate::llm::{FunctionCall, Message, MessageContent, ToolCall};
use crate::session::TranscriptItem;
use crate::tool::{ToolKind, ToolOutput, ToolRoute};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ToolOutcomeStatus {
    Succeeded { text: String },
    Failed { text: String },
    Declined,
    Cancelled,
    Blocked { reason: String },
}

impl ToolOutcomeStatus {
    pub fn as_wire_text(&self) -> &str {
        match self {
            Self::Succeeded { text } | Self::Failed { text } => text.as_str(),
            Self::Declined => "Execution declined by user.",
            Self::Cancelled => "Execution cancelled by user.",
            Self::Blocked { reason } => reason.as_str(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolInvocationEntry {
    pub call_id: String,
    pub route: ToolRoute,
    pub arguments: String,
    pub outcome: ToolOutcomeStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LogEntry {
    System {
        content: String,
    },
    User {
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachment>,
    },
    Assistant {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolInvocationEntry>,
    },
    Compaction {
        summary: String,
        before: usize,
        after: usize,
    },
    Message {
        message: Message,
    },
    Observation {
        call_id: String,
        text: String,
    },
    Snapshot {
        messages: Vec<Message>,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionLog {
    #[serde(default)]
    entries: Vec<LogEntry>,
}

impl SessionLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn entries(&self) -> &[LogEntry] {
        &self.entries
    }

    pub fn append(&mut self, entry: LogEntry) {
        self.entries.push(entry);
    }

    pub fn replace_with(&mut self, entries: Vec<LogEntry>) {
        self.entries = entries;
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn push_system(&mut self, content: String) {
        self.entries.push(LogEntry::System { content });
    }

    pub fn push_user(&mut self, content: String, images: Vec<ImageAttachment>) {
        self.entries.push(LogEntry::User { content, images });
    }

    pub fn push_assistant(&mut self, text: Option<String>, tool_calls: Vec<ToolInvocationEntry>) {
        self.entries.push(LogEntry::Assistant { text, tool_calls });
    }

    pub fn push_tool_result(
        &mut self,
        call_id: &str,
        outcome: ToolOutcomeStatus,
    ) -> Result<(), String> {
        let call = self
            .entries
            .iter_mut()
            .rev()
            .find_map(|entry| match entry {
                LogEntry::Assistant { tool_calls, .. } => {
                    tool_calls.iter_mut().find(|call| call.call_id == call_id)
                }
                _ => None,
            })
            .ok_or_else(|| format!("tool result has no matching call: {call_id}"))?;
        if call.outcome != ToolOutcomeStatus::Cancelled {
            return Err(format!("tool result already exists: {call_id}"));
        }
        call.outcome = outcome;
        Ok(())
    }

    pub fn push_compaction(
        &mut self,
        summary: String,
        before: usize,
        after: usize,
    ) -> Result<(), String> {
        if before > self.entries.len() || after > before {
            return Err("invalid compaction range".to_string());
        }
        self.entries.push(LogEntry::Compaction {
            summary,
            before,
            after,
        });
        Ok(())
    }

    pub fn push_message(&mut self, message: Message) {
        self.entries.push(LogEntry::Message { message });
    }

    pub fn push_observation(&mut self, call_id: String, text: String) {
        self.entries.push(LogEntry::Observation { call_id, text });
    }

    pub fn push_snapshot(&mut self, messages: Vec<Message>) {
        self.entries.push(LogEntry::Snapshot { messages });
    }

    /// Upgrade a legacy OpenAI wire-format `Vec<Message>` into a typed `SessionLog`.
    pub fn from_legacy_messages(messages: &[Message]) -> Self {
        let mut tool_outputs: HashMap<&str, String> = HashMap::new();
        for msg in messages {
            if msg.role == "tool" {
                if let Some(id) = msg.tool_call_id.as_deref() {
                    tool_outputs.insert(id, msg.text_lossy().into_owned());
                }
            }
        }

        let mut entries = Vec::with_capacity(messages.len());
        for msg in messages {
            match msg.role.as_str() {
                "system" => {
                    entries.push(LogEntry::System {
                        content: msg.text_lossy().into_owned(),
                    });
                }
                "user" => {
                    entries.push(LogEntry::User {
                        content: msg.text_lossy().into_owned(),
                        images: Vec::new(),
                    });
                }
                "assistant" => {
                    let text = msg
                        .content
                        .as_ref()
                        .map(|c| c.text_lossy().into_owned())
                        .filter(|t| !t.is_empty());
                    let tool_calls = msg
                        .tool_calls
                        .as_ref()
                        .map(|calls| {
                            calls
                                .iter()
                                .map(|call| {
                                    let route = ToolKind::from_name(&call.function.name)
                                        .map(ToolRoute::Builtin)
                                        .unwrap_or_else(|| {
                                            ToolRoute::mcp(
                                                call.function.name.clone(),
                                                "mcp",
                                                call.function.name.clone(),
                                            )
                                        });
                                    let outcome = match tool_outputs.get(call.id.as_str()) {
                                        Some(out) if out == "Execution declined by user." => {
                                            ToolOutcomeStatus::Declined
                                        }
                                        Some(out) if out == "Execution cancelled by user." => {
                                            ToolOutcomeStatus::Cancelled
                                        }
                                        Some(out) if out.starts_with("Blocked in Plan Mode:") => {
                                            ToolOutcomeStatus::Blocked {
                                                reason: out.clone(),
                                            }
                                        }
                                        Some(out) if out.starts_with("Error:") => {
                                            ToolOutcomeStatus::Failed { text: out.clone() }
                                        }
                                        Some(out) => {
                                            ToolOutcomeStatus::Succeeded { text: out.clone() }
                                        }
                                        None => ToolOutcomeStatus::Cancelled,
                                    };
                                    ToolInvocationEntry {
                                        call_id: call.id.clone(),
                                        route,
                                        arguments: call.function.arguments.clone(),
                                        outcome,
                                    }
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    entries.push(LogEntry::Assistant { text, tool_calls });
                }
                _ => {}
            }
        }
        Self { entries }
    }

    /// Project the domain log into OpenAI ChatCompletions wire messages.
    pub fn project_openai_messages(&self) -> Vec<Message> {
        let mut current: Vec<Message> = Vec::new();
        let mut legacy = SessionLog::new();
        for entry in &self.entries {
            match entry {
                LogEntry::Snapshot { messages } => {
                    current = messages.clone();
                    legacy = SessionLog::from_legacy_messages(messages);
                }
                LogEntry::Message { message } => {
                    current.push(message.clone());
                    legacy.append(LogEntry::Message {
                        message: message.clone(),
                    });
                }
                LogEntry::Observation { call_id, text } => {
                    if let Some(existing) = current
                        .iter_mut()
                        .rev()
                        .find(|message| message.tool_call_id.as_deref() == Some(call_id))
                    {
                        existing.content = Some(MessageContent::Text(text.clone()));
                    } else {
                        current.push(Message::tool(call_id, text));
                    }
                    legacy.append(entry.clone());
                }
                _ => legacy.append(entry.clone()),
            }
        }
        if legacy.is_empty() {
            return current;
        }
        let mut projected = Vec::new();
        for entry in legacy.entries() {
            project_entry_openai(entry, &mut projected);
        }
        for entry in &self.entries {
            if let LogEntry::Observation { call_id, text } = entry {
                if let Some(existing) = projected
                    .iter_mut()
                    .rev()
                    .find(|message| message.tool_call_id.as_deref() == Some(call_id))
                {
                    existing.content = Some(MessageContent::Text(text.clone()));
                }
            }
        }
        projected
    }

    /// Project the domain log into UI transcript items.
    pub fn project_transcript(&self) -> Vec<TranscriptItem> {
        let mut out = Vec::new();
        for entry in &self.entries {
            match entry {
                LogEntry::System { .. } => {}
                LogEntry::User { content, images } => {
                    if images.is_empty() {
                        out.push(TranscriptItem::User(content.clone()));
                    } else {
                        out.push(TranscriptItem::UserWithImages {
                            text: content.clone(),
                            images: images.clone(),
                        });
                    }
                }
                LogEntry::Assistant { text, tool_calls } => {
                    if let Some(t) = text {
                        if !t.trim().is_empty() {
                            out.push(TranscriptItem::Assistant(t.clone()));
                        }
                    }
                    for call in tool_calls {
                        match &call.outcome {
                            ToolOutcomeStatus::Declined => out.push(TranscriptItem::ToolDeclined {
                                kind: call.route.clone(),
                                command: call.arguments.clone(),
                            }),
                            ToolOutcomeStatus::Blocked { reason } => {
                                out.push(TranscriptItem::ToolBlocked {
                                    kind: call.route.clone(),
                                    command: call.arguments.clone(),
                                    reason: reason.clone(),
                                });
                            }
                            ToolOutcomeStatus::Succeeded { text } => {
                                out.push(TranscriptItem::ToolResult {
                                    kind: call.route.clone(),
                                    command: call.arguments.clone(),
                                    output: ToolOutput {
                                        exit_code: Some(0),
                                        timed_out: false,
                                        stdout: text.clone(),
                                        stderr: String::new(),
                                    },
                                    summary: None,
                                    duration_ms: None,
                                    images: Vec::new(),
                                });
                            }
                            ToolOutcomeStatus::Failed { text } => {
                                out.push(TranscriptItem::ToolResult {
                                    kind: call.route.clone(),
                                    command: call.arguments.clone(),
                                    output: ToolOutput {
                                        exit_code: Some(1),
                                        timed_out: false,
                                        stdout: String::new(),
                                        stderr: text.clone(),
                                    },
                                    summary: None,
                                    duration_ms: None,
                                    images: Vec::new(),
                                });
                            }
                            ToolOutcomeStatus::Cancelled => {
                                out.push(TranscriptItem::ToolResult {
                                    kind: call.route.clone(),
                                    command: call.arguments.clone(),
                                    output: ToolOutput {
                                        exit_code: None,
                                        timed_out: false,
                                        stdout: String::new(),
                                        stderr: "Execution cancelled by user.".to_string(),
                                    },
                                    summary: None,
                                    duration_ms: None,
                                    images: Vec::new(),
                                });
                            }
                        }
                    }
                }
                LogEntry::Message { message } => {
                    let mut snapshot = SessionLog::new();
                    snapshot.push_snapshot(vec![message.clone()]);
                    out.extend(snapshot.project_transcript());
                }
                LogEntry::Observation { call_id, text } => {
                    out.push(TranscriptItem::ToolResult {
                        kind: ToolRoute::Builtin(ToolKind::Bash),
                        command: call_id.clone(),
                        output: ToolOutput {
                            exit_code: Some(0),
                            timed_out: false,
                            stdout: text.clone(),
                            stderr: String::new(),
                        },
                        summary: None,
                        duration_ms: None,
                        images: Vec::new(),
                    });
                }
                LogEntry::Snapshot { messages } => {
                    for message in messages {
                        match message.role.as_str() {
                            "user" => {
                                out.push(TranscriptItem::User(message.text_lossy().into_owned()))
                            }
                            "assistant" => out
                                .push(TranscriptItem::Assistant(message.text_lossy().into_owned())),
                            "tool" => {
                                if let Some(call_id) = message.tool_call_id.as_deref() {
                                    out.push(TranscriptItem::ToolResult {
                                        kind: ToolRoute::Builtin(ToolKind::Bash),
                                        command: call_id.to_string(),
                                        output: ToolOutput {
                                            exit_code: Some(0),
                                            timed_out: false,
                                            stdout: message.text_lossy().into_owned(),
                                            stderr: String::new(),
                                        },
                                        summary: None,
                                        duration_ms: None,
                                        images: Vec::new(),
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }
                LogEntry::Compaction { before, after, .. } => {
                    out.push(TranscriptItem::Compacted {
                        before: *before,
                        after: *after,
                    });
                }
            }
        }
        out
    }
}

fn project_entry_openai(entry: &LogEntry, out: &mut Vec<Message>) {
    match entry {
        LogEntry::System { content } => out.push(Message::system(content.clone())),
        LogEntry::User { content, images } => {
            out.push(Message::user_with_images(content.as_str(), images));
        }
        LogEntry::Assistant { text, tool_calls } => {
            if tool_calls.is_empty() {
                out.push(Message::assistant(text.as_deref().unwrap_or("")));
            } else {
                let wire_calls: Vec<ToolCall> = tool_calls
                    .iter()
                    .map(|c| ToolCall {
                        id: c.call_id.clone(),
                        kind: "function".to_string(),
                        function: FunctionCall {
                            name: c.route.display_name(),
                            arguments: c.arguments.clone(),
                        },
                    })
                    .collect();
                out.push(Message {
                    role: "assistant".to_string(),
                    content: text.as_ref().map(|t| MessageContent::Text(t.clone())),
                    tool_calls: Some(wire_calls),
                    tool_call_id: None,
                });
                for call in tool_calls {
                    out.push(Message::tool(
                        call.call_id.clone(),
                        call.outcome.as_wire_text(),
                    ));
                }
            }
        }
        LogEntry::Compaction { summary, .. } => {
            out.push(Message::user(format!(
                "Conversation summary so far:\n{summary}"
            )));
        }
        LogEntry::Message { message } => out.push(message.clone()),
        LogEntry::Observation { call_id, text } => {
            if let Some(existing) = out
                .iter_mut()
                .rev()
                .find(|message| message.tool_call_id.as_deref() == Some(call_id))
            {
                existing.content = Some(MessageContent::Text(text.clone()));
            } else {
                out.push(Message::tool(call_id, text));
            }
        }
        LogEntry::Snapshot { messages } => {
            let imported = SessionLog::from_legacy_messages(messages);
            for entry in imported.entries() {
                project_entry_openai(entry, out);
            }
        }
    }
}

/// Incremental per-adapter cache of projected OpenAI wire messages.
#[derive(Debug, Clone, Default)]
pub struct OpenAiProjectionCache {
    synced_len: usize,
    messages: Vec<Message>,
}

impl OpenAiProjectionCache {
    pub fn invalidate(&mut self) {
        self.synced_len = 0;
        self.messages.clear();
    }

    pub fn sync(&mut self, log: &SessionLog) -> &[Message] {
        let entries = log.entries();
        if entries.len() < self.synced_len {
            self.invalidate();
        }
        for entry in &entries[self.synced_len..] {
            project_entry_openai(entry, &mut self.messages);
        }
        self.synced_len = entries.len();
        &self.messages
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_messages_upgrade_pairs_dangling_calls_and_caches_projection() {
        let msgs = vec![
            Message::system("sys"),
            Message::user("run ls"),
            Message {
                role: "assistant".to_string(),
                content: None,
                tool_calls: Some(vec![
                    ToolCall {
                        id: "c1".to_string(),
                        kind: "function".to_string(),
                        function: FunctionCall {
                            name: "bash".to_string(),
                            arguments: r#"{"command":"ls"}"#.to_string(),
                        },
                    },
                    ToolCall {
                        id: "c2".to_string(),
                        kind: "function".to_string(),
                        function: FunctionCall {
                            name: "bash".to_string(),
                            arguments: r#"{"command":"pwd"}"#.to_string(),
                        },
                    },
                ]),
                tool_call_id: None,
            },
            Message::tool("c1", "Cargo.toml\n"),
        ];

        let mut log = SessionLog::from_legacy_messages(&msgs);
        let mut cache = OpenAiProjectionCache::default();
        let projected = cache.sync(&log);
        // c2 had no tool response in legacy input -> paired as Cancelled automatically
        assert_eq!(projected.len(), 5);
        assert_eq!(projected[3].tool_call_id.as_deref(), Some("c1"));
        assert_eq!(projected[4].tool_call_id.as_deref(), Some("c2"));

        log.append(LogEntry::User {
            content: "next".to_string(),
            images: Vec::new(),
        });
        let projected2 = cache.sync(&log);
        assert_eq!(projected2.len(), 6);
        assert_eq!(projected2[5].text(), Some("next"));
    }
    #[test]
    fn append_methods_preserve_projection_and_validate_results() {
        let mut log = SessionLog::new();
        log.push_system("sys".to_string());
        log.push_user("hello".to_string(), Vec::new());
        log.push_assistant(
            None,
            vec![ToolInvocationEntry {
                call_id: "call".to_string(),
                route: ToolRoute::Builtin(ToolKind::Bash),
                arguments: "{}".to_string(),
                outcome: ToolOutcomeStatus::Cancelled,
            }],
        );
        assert!(log
            .push_tool_result("missing", ToolOutcomeStatus::Cancelled)
            .is_err());
        assert!(log
            .push_tool_result(
                "call",
                ToolOutcomeStatus::Succeeded {
                    text: "ok".to_string(),
                },
            )
            .is_ok());
        assert!(log
            .push_tool_result("call", ToolOutcomeStatus::Cancelled)
            .is_err());
        let messages = log.project_openai_messages();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[3].tool_call_id.as_deref(), Some("call"));
        assert_eq!(messages[3].text_lossy(), "ok");
        assert!(log.push_compaction("summary".to_string(), 3, 1).is_ok());
        assert!(log
            .project_openai_messages()
            .iter()
            .any(|message| message.text_lossy().contains("summary")));
    }
    #[test]
    fn snapshot_events_preserve_observation_and_compaction_projection() {
        let mut log = SessionLog::new();
        log.push_system("sys".to_string());
        log.push_user("old".to_string(), Vec::new());
        log.push_assistant(
            None,
            vec![ToolInvocationEntry {
                call_id: "call".to_string(),
                route: ToolRoute::Builtin(ToolKind::Bash),
                arguments: "{}".to_string(),
                outcome: ToolOutcomeStatus::Cancelled,
            }],
        );
        log.push_observation("call".to_string(), "masked".to_string());
        log.push_snapshot(vec![
            Message::system("sys"),
            Message::user("compacted"),
            Message {
                role: "assistant".to_string(),
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call".to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: "bash".to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
                tool_call_id: None,
            },
            Message::tool("call", "original"),
        ]);
        assert!(log.push_compaction("summary".to_string(), 5, 1).is_ok());
        let messages = log.project_openai_messages();
        assert!(messages
            .iter()
            .any(|message| message.tool_call_id.as_deref() == Some("call")
                && message.text_lossy() == "masked"));
        assert!(messages
            .iter()
            .any(|message| message.text_lossy() == "compacted"));
        assert!(messages
            .iter()
            .any(|message| message.text_lossy().contains("summary")));
    }
    #[test]
    fn snapshot_projection_matches_legacy_messages_for_images_and_repairs() {
        let image = ImageAttachment {
            id: "0123456789abcdef".to_string(),
            format: crate::image::ImageFormat::Png,
            width: Some(2),
            height: Some(1),
            byte_len: 68,
            label: "pixel.png".to_string(),
            resize_note: None,
        };
        let messages = vec![
            Message::system("sys"),
            Message::user_with_images("look", std::slice::from_ref(&image)),
            Message {
                role: "assistant".to_string(),
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call".to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: "bash".to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
                tool_call_id: None,
            },
            Message::tool("call", "ok"),
            Message::user("next"),
        ];
        let legacy = SessionLog::from_legacy_messages(&messages);
        let mut snapshot = SessionLog::new();
        snapshot.push_snapshot(messages);
        assert_eq!(
            snapshot.project_openai_messages(),
            legacy.project_openai_messages()
        );
    }

    #[test]
    fn snapshot_projection_handles_interleaved_legacy_tool_results() {
        let messages = vec![
            Message::system("sys"),
            Message {
                role: "assistant".to_string(),
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "one".to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: "bash".to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
                tool_call_id: None,
            },
            Message::user("follow up"),
            Message {
                role: "assistant".to_string(),
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "two".to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: "bash".to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
                tool_call_id: None,
            },
            Message::tool("two", "done"),
            Message::tool("orphan", "ignored"),
            Message::assistant("all done"),
        ];
        let legacy = SessionLog::from_legacy_messages(&messages);
        let mut snapshot = SessionLog::new();
        snapshot.push_snapshot(messages);
        assert_eq!(
            snapshot.project_openai_messages(),
            legacy.project_openai_messages()
        );
    }
    #[test]
    fn complete_messages_and_observations_preserve_wire_history() {
        let image = ImageAttachment {
            id: "0123456789abcdef".to_string(),
            format: crate::image::ImageFormat::Png,
            width: Some(2),
            height: Some(1),
            byte_len: 68,
            label: "pixel.png".to_string(),
            resize_note: None,
        };
        let mut log = SessionLog::new();
        log.push_message(Message::system("sys"));
        log.push_message(Message::user_with_images(
            "look",
            std::slice::from_ref(&image),
        ));
        log.push_message(Message {
            role: "assistant".to_string(),
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "call".to_string(),
                kind: "function".to_string(),
                function: FunctionCall {
                    name: "bash".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
            tool_call_id: None,
        });
        log.push_message(Message::tool("call", "original"));
        log.push_observation("call".to_string(), "masked".to_string());
        let messages = log.project_openai_messages();
        assert_eq!(messages.len(), 4);
        assert_eq!(
            messages[1]
                .content
                .as_ref()
                .map(MessageContent::image_count),
            Some(1)
        );
        assert_eq!(messages[3].text_lossy(), "masked");
    }
}
