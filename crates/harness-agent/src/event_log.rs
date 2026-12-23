use std::collections::{HashMap, HashSet};
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::domain_log::{LogEntry, ToolInvocationEntry, ToolOutcomeStatus};
use crate::image::ImageAttachment;
use crate::llm::{FunctionCall, Message, MessageContent, ToolCall as WireToolCall};
use crate::tool::{ToolKind, ToolRoute};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Ok(String),
    Err(String),
    Declined,
    Cancelled,
    Blocked { reason: String },
}

impl Outcome {
    pub fn as_wire_text(&self) -> &str {
        match self {
            Self::Ok(text) | Self::Err(text) => text,
            Self::Declined => "Execution declined by user.",
            Self::Cancelled => "Execution cancelled by user.",
            Self::Blocked { reason } => reason,
        }
    }

    fn from_legacy(status: &ToolOutcomeStatus) -> Self {
        match status {
            ToolOutcomeStatus::Succeeded { text } => Self::Ok(text.clone()),
            ToolOutcomeStatus::Failed { text } => Self::Err(text.clone()),
            ToolOutcomeStatus::Declined => Self::Declined,
            ToolOutcomeStatus::Cancelled => Self::Cancelled,
            ToolOutcomeStatus::Blocked { reason } => Self::Blocked {
                reason: reason.clone(),
            },
        }
    }

    fn to_legacy(&self) -> ToolOutcomeStatus {
        match self {
            Self::Ok(text) => ToolOutcomeStatus::Succeeded { text: text.clone() },
            Self::Err(text) => ToolOutcomeStatus::Failed { text: text.clone() },
            Self::Declined => ToolOutcomeStatus::Declined,
            Self::Cancelled => ToolOutcomeStatus::Cancelled,
            Self::Blocked { reason } => ToolOutcomeStatus::Blocked {
                reason: reason.clone(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
    pub route: ToolRoute,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    SystemPrompt {
        text: String,
    },
    User {
        content: MessageContent,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachment>,
    },
    Assistant {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<MessageContent>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
    },
    ToolResult {
        call_id: String,
        outcome: Outcome,
    },
    Compaction {
        summary: String,
        dropped_events: Range<usize>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    entries: Vec<Event>,
    pending_calls: Vec<String>,
    known_call_ids: HashSet<String>,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            pending_calls: Vec::new(),
            known_call_ids: HashSet::new(),
        }
    }

    pub fn with_system_prompt(text: impl Into<String>) -> Result<Self, String> {
        let mut session = Self::new();
        session.push_system_prompt(text)?;
        Ok(session)
    }

    pub fn entries(&self) -> &[Event] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push_system_prompt(&mut self, text: impl Into<String>) -> Result<(), String> {
        if self
            .entries
            .iter()
            .any(|event| matches!(event, Event::SystemPrompt { .. }))
        {
            return Err("system prompt is immutable after session creation".to_string());
        }
        if !self.entries.is_empty() {
            return Err("system prompt must be the first event".to_string());
        }
        self.entries.push(Event::SystemPrompt { text: text.into() });
        Ok(())
    }

    pub fn push_user(
        &mut self,
        content: MessageContent,
        images: Vec<ImageAttachment>,
    ) -> Result<(), String> {
        self.ensure_no_pending_calls()?;
        self.entries.push(Event::User { content, images });
        Ok(())
    }

    pub fn push_user_text(
        &mut self,
        text: impl Into<String>,
        images: Vec<ImageAttachment>,
    ) -> Result<(), String> {
        let text = text.into();
        let message = if images.is_empty() {
            Message::user(text.clone())
        } else {
            Message::user_with_images(&text, &images)
        };
        self.push_user(
            message.content.unwrap_or(MessageContent::Text(text)),
            images,
        )
    }

    pub fn push_assistant(
        &mut self,
        content: Option<MessageContent>,
        tool_calls: Vec<ToolCall>,
    ) -> Result<(), String> {
        self.ensure_no_pending_calls()?;
        let mut ids = Vec::new();
        for call in &tool_calls {
            if self.known_call_ids.contains(&call.id) || ids.contains(&call.id) {
                return Err(format!("duplicate tool call id: {}", call.id));
            }
            ids.push(call.id.clone());
        }
        self.known_call_ids.extend(ids.iter().cloned());
        self.pending_calls.extend(ids);
        self.entries.push(Event::Assistant {
            content,
            tool_calls,
        });
        Ok(())
    }

    pub fn push_assistant_text(
        &mut self,
        text: Option<String>,
        tool_calls: Vec<ToolCall>,
    ) -> Result<(), String> {
        let content = text.map(MessageContent::Text);
        self.push_assistant(content, tool_calls)
    }

    pub fn push_tool_result(&mut self, call_id: &str, outcome: Outcome) -> Result<(), String> {
        let Some(position) = self.pending_calls.iter().position(|id| id == call_id) else {
            return Err(format!("tool result has no pending call: {call_id}"));
        };
        self.pending_calls.remove(position);
        self.entries.push(Event::ToolResult {
            call_id: call_id.to_string(),
            outcome,
        });
        Ok(())
    }

    pub fn push_compaction(
        &mut self,
        summary: impl Into<String>,
        dropped_events: Range<usize>,
    ) -> Result<(), String> {
        self.ensure_no_pending_calls()?;
        if dropped_events.start > dropped_events.end || dropped_events.end > self.entries.len() {
            return Err("invalid compaction range".to_string());
        }
        if self.entries[dropped_events.clone()]
            .iter()
            .any(|event| matches!(event, Event::SystemPrompt { .. }))
        {
            return Err("compaction cannot drop the system prompt".to_string());
        }
        self.entries.push(Event::Compaction {
            summary: summary.into(),
            dropped_events,
        });
        Ok(())
    }

    fn ensure_no_pending_calls(&self) -> Result<(), String> {
        if self.pending_calls.is_empty() {
            Ok(())
        } else {
            Err("assistant tool calls still need results".to_string())
        }
    }

    pub fn from_legacy_log(log: &crate::domain_log::SessionLog) -> Result<Self, String> {
        let mut session = Self::new();
        for entry in log.entries() {
            match entry {
                LogEntry::System { content } => session.push_system_prompt(content.clone())?,
                LogEntry::User { content, images } => {
                    session.push_user(MessageContent::Text(content.clone()), images.clone())?
                }
                LogEntry::Assistant { text, tool_calls } => {
                    let calls = tool_calls
                        .iter()
                        .map(|call| ToolCall {
                            id: call.call_id.clone(),
                            name: call.route.display_name(),
                            arguments: call.arguments.clone(),
                            route: call.route.clone(),
                        })
                        .collect();
                    session.push_assistant_text(text.clone(), calls)?;
                    for call in tool_calls {
                        session
                            .push_tool_result(&call.call_id, Outcome::from_legacy(&call.outcome))?;
                    }
                }
                LogEntry::Compaction {
                    summary,
                    before,
                    after,
                } => {
                    let range = if before <= after && *after <= log.entries().len() {
                        *before..*after
                    } else {
                        0..0
                    };
                    session.push_compaction(summary.clone(), range)?;
                }
            }
        }
        Ok(session)
    }

    pub fn from_legacy_messages(messages: &[Message]) -> Result<Self, String> {
        let mut session = Self::new();
        let mut outputs = HashMap::new();
        for message in messages {
            if message.role == "tool" {
                if let Some(id) = message.tool_call_id.as_deref() {
                    outputs.insert(id.to_string(), message.text_lossy().into_owned());
                }
            }
        }
        for message in messages {
            match message.role.as_str() {
                "system" => {
                    session.push_system_prompt(message.text_lossy().into_owned())?;
                }
                "user" => {
                    session.push_user(
                        message
                            .content
                            .clone()
                            .unwrap_or(MessageContent::Text(String::new())),
                        Vec::new(),
                    )?;
                }
                "assistant" => {
                    let calls = message
                        .tool_calls
                        .clone()
                        .unwrap_or_default()
                        .into_iter()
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
                            ToolCall {
                                id: call.id,
                                name: call.function.name,
                                arguments: call.function.arguments,
                                route,
                            }
                        })
                        .collect();
                    session.push_assistant(message.content.clone(), calls)?;
                }
                "tool" => {
                    let Some(id) = message.tool_call_id.as_deref() else {
                        continue;
                    };
                    if !session.pending_calls.iter().any(|pending| pending == id) {
                        continue;
                    }
                    let text = outputs
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| message.text_lossy().into_owned());
                    session.push_tool_result(id, outcome_from_text(&text))?;
                }
                _ => return Err(format!("unsupported legacy role: {}", message.role)),
            }
        }
        let missing: Vec<String> = session.pending_calls.clone();
        for id in missing {
            session.push_tool_result(&id, Outcome::Cancelled)?;
        }
        Ok(session)
    }

    pub fn project(&self) -> Vec<Message> {
        let mut dropped = HashSet::new();
        let mut latest_compaction = None;
        for (index, event) in self.entries.iter().enumerate() {
            if let Event::Compaction {
                summary: _,
                dropped_events,
            } = event
            {
                dropped.extend(dropped_events.clone());
                latest_compaction = Some(index);
            }
        }
        let results: HashMap<String, Outcome> = self
            .entries
            .iter()
            .filter_map(|event| match event {
                Event::ToolResult { call_id, outcome } => Some((call_id.clone(), outcome.clone())),
                _ => None,
            })
            .collect();
        let mut output = Vec::new();
        for (index, event) in self.entries.iter().enumerate() {
            if dropped.contains(&index) {
                continue;
            }
            match event {
                Event::SystemPrompt { text } => output.push(Message::system(text.clone())),
                Event::User { content, images } => {
                    let message = match content {
                        MessageContent::Text(text) if !images.is_empty() => {
                            Message::user_with_images(text, images)
                        }
                        _ => Message {
                            role: "user".to_string(),
                            content: Some(content.clone()),
                            tool_calls: None,
                            tool_call_id: None,
                        },
                    };
                    output.push(message);
                }
                Event::Assistant {
                    content,
                    tool_calls,
                } => {
                    let mut message = Message {
                        role: "assistant".to_string(),
                        content: content.clone(),
                        tool_calls: None,
                        tool_call_id: None,
                    };
                    if !tool_calls.is_empty() {
                        message.tool_calls = Some(
                            tool_calls
                                .iter()
                                .map(|call| WireToolCall {
                                    id: call.id.clone(),
                                    kind: "function".to_string(),
                                    function: FunctionCall {
                                        name: call.name.clone(),
                                        arguments: call.arguments.clone(),
                                    },
                                })
                                .collect(),
                        );
                    }
                    output.push(message);
                    for call in tool_calls {
                        let outcome = results.get(&call.id).cloned().unwrap_or(Outcome::Cancelled);
                        output.push(Message::tool(&call.id, outcome.as_wire_text()));
                    }
                }
                Event::ToolResult { .. } => {}
                Event::Compaction { summary, .. } => {
                    if latest_compaction == Some(index) {
                        output.push(Message::user(format!(
                            "Conversation summary so far:\n{summary}"
                        )));
                    }
                }
            }
        }
        output
    }

    pub fn to_legacy_log(&self) -> crate::domain_log::SessionLog {
        let results: HashMap<String, Outcome> = self
            .entries
            .iter()
            .filter_map(|event| match event {
                Event::ToolResult { call_id, outcome } => Some((call_id.clone(), outcome.clone())),
                _ => None,
            })
            .collect();
        let mut log = crate::domain_log::SessionLog::new();
        for event in &self.entries {
            match event {
                Event::SystemPrompt { text } => log.append(LogEntry::System {
                    content: text.clone(),
                }),
                Event::User { content, images } => log.append(LogEntry::User {
                    content: content.text_lossy().into_owned(),
                    images: images.clone(),
                }),
                Event::Assistant {
                    content,
                    tool_calls,
                } => {
                    let text = content
                        .as_ref()
                        .map(|content| content.text_lossy().into_owned());
                    let calls = tool_calls
                        .iter()
                        .map(|call| ToolInvocationEntry {
                            call_id: call.id.clone(),
                            route: call.route.clone(),
                            arguments: call.arguments.clone(),
                            outcome: results
                                .get(&call.id)
                                .cloned()
                                .unwrap_or(Outcome::Cancelled)
                                .to_legacy(),
                        })
                        .collect();
                    log.append(LogEntry::Assistant {
                        text,
                        tool_calls: calls,
                    });
                }
                Event::ToolResult { .. } => {}
                Event::Compaction {
                    summary,
                    dropped_events,
                } => log.append(LogEntry::Compaction {
                    summary: summary.clone(),
                    before: dropped_events.start,
                    after: dropped_events.end,
                }),
            }
        }
        log
    }

    pub fn from_records(records: &[EventRecord]) -> Result<Self, String> {
        let mut session = Self::new();
        for (index, record) in records.iter().enumerate() {
            if record.sequence as usize != index + 1 {
                return Err(format!("invalid event sequence at record {}", index + 1));
            }
            match &record.event {
                Event::SystemPrompt { text } => session.push_system_prompt(text.clone())?,
                Event::User { content, images } => {
                    session.push_user(content.clone(), images.clone())?
                }
                Event::Assistant {
                    content,
                    tool_calls,
                } => session.push_assistant(content.clone(), tool_calls.clone())?,
                Event::ToolResult { call_id, outcome } => {
                    session.push_tool_result(call_id, outcome.clone())?
                }
                Event::Compaction {
                    summary,
                    dropped_events,
                } => session.push_compaction(summary.clone(), dropped_events.clone())?,
            }
        }
        Ok(session)
    }
}

fn outcome_from_text(text: &str) -> Outcome {
    if text == "Execution declined by user." {
        Outcome::Declined
    } else if text == "Execution cancelled by user." {
        Outcome::Cancelled
    } else if text.starts_with("Blocked in Plan Mode:") {
        Outcome::Blocked {
            reason: text.to_string(),
        }
    } else if text.starts_with("Error:") {
        Outcome::Err(text.to_string())
    } else {
        Outcome::Ok(text.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventRecord {
    pub sequence: u64,
    pub event: Event,
}

pub fn append_jsonl(path: &std::path::Path, records: &[EventRecord]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    for record in records {
        let line = serde_json::to_string(record).map_err(std::io::Error::other)?;
        writeln!(file, "{line}")?;
    }
    file.flush()
}

pub fn read_jsonl(path: &std::path::Path) -> Result<Vec<EventRecord>, String> {
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    text.lines()
        .enumerate()
        .map(|(index, line)| {
            serde_json::from_str(line).map_err(|error| format!("line {}: {error}", index + 1))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: "bash".to_string(),
            arguments: "{}".to_string(),
            route: ToolRoute::Builtin(ToolKind::Bash),
        }
    }

    #[test]
    fn rejects_orphan_and_duplicate_results() -> Result<(), String> {
        let mut session = Session::new();
        assert!(session
            .push_tool_result("missing", Outcome::Cancelled)
            .is_err());
        session.push_assistant_text(None, vec![call("one")])?;
        session.push_tool_result("one", Outcome::Cancelled)?;
        assert!(session.push_tool_result("one", Outcome::Cancelled).is_err());
        Ok(())
    }

    #[test]
    fn projection_pairs_every_call_with_its_result() -> Result<(), String> {
        let mut session = Session::with_system_prompt("sys")?;
        session.push_user_text("run", vec![])?;
        session.push_assistant_text(None, vec![call("one")])?;
        session.push_tool_result("one", Outcome::Ok("ok".to_string()))?;
        let messages = session.project();
        assert_eq!(messages.len(), 4);
        assert_eq!(
            messages[2].tool_calls.as_ref().map(|calls| calls.len()),
            Some(1)
        );
        assert_eq!(messages[3].tool_call_id.as_deref(), Some("one"));
        Ok(())
    }

    #[test]
    fn legacy_messages_round_trip_through_projection() -> Result<(), String> {
        let messages = vec![
            Message::system("sys"),
            Message::user("run"),
            Message {
                role: "assistant".to_string(),
                content: None,
                tool_calls: Some(vec![WireToolCall {
                    id: "one".to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: "bash".to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
                tool_call_id: None,
            },
            Message::tool("one", "ok"),
        ];
        let session = Session::from_legacy_messages(&messages)?;
        assert_eq!(session.project(), messages);
        Ok(())
    }

    #[test]
    fn legacy_messages_preserve_images_and_fill_missing_results() -> Result<(), String> {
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
                tool_calls: Some(vec![WireToolCall {
                    id: "one".to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: "bash".to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
                tool_call_id: None,
            },
        ];
        let session = Session::from_legacy_messages(&messages)?;
        let projected = session.project();
        assert_eq!(projected.len(), 4);
        assert_eq!(
            projected[1]
                .content
                .as_ref()
                .map(MessageContent::image_count),
            Some(1)
        );
        assert_eq!(projected[3].tool_call_id.as_deref(), Some("one"));
        assert_eq!(projected[3].text_lossy(), "Execution cancelled by user.");
        Ok(())
    }

    #[test]
    fn legacy_session_fixtures_project_identically() -> Result<(), String> {
        for json in [
            include_str!("../tests/fixtures/plain.json"),
            include_str!("../tests/fixtures/with-images.json"),
            include_str!("../tests/fixtures/compacted.json"),
        ] {
            let legacy: crate::session::Session =
                serde_json::from_str(json).map_err(|error| error.to_string())?;
            let expected = legacy.log.project_openai_messages();
            let session = Session::from_legacy_log(&legacy.log)?;
            assert_eq!(session.project(), expected, "fixture mismatch");
        }
        Ok(())
    }

    #[test]
    fn jsonl_round_trip_preserves_events() -> Result<(), String> {
        let path =
            std::env::temp_dir().join(format!("harness-event-log-{}.jsonl", std::process::id()));
        let records = vec![EventRecord {
            sequence: 1,
            event: Event::User {
                content: MessageContent::Text("héllo".to_string()),
                images: vec![],
            },
        }];
        append_jsonl(&path, &records).map_err(|error| error.to_string())?;
        assert_eq!(read_jsonl(&path)?, records);
        let _ = std::fs::remove_file(path);
        Ok(())
    }
}
