use serde::{Deserialize, Serialize};

use crate::domain_log::{LogEntry, ToolInvocationEntry, ToolOutcomeStatus};
use crate::image::ImageAttachment;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventSession {
    entries: Vec<LogEntry>,
    pending_calls: Vec<String>,
}

impl Default for EventSession {
    fn default() -> Self {
        Self::new()
    }
}

impl EventSession {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            pending_calls: Vec::new(),
        }
    }

    pub fn from_log(log: &crate::domain_log::SessionLog) -> Result<Self, String> {
        let mut session = Self::new();
        for entry in log.entries() {
            match entry {
                LogEntry::System { content } => session.push_system_prompt(content.clone())?,
                LogEntry::User { content, images } => {
                    session.push_user(content.clone(), images.clone())?
                }
                LogEntry::Assistant { text, tool_calls } => {
                    session.push_assistant(text.clone(), tool_calls.clone())?;
                    for call in tool_calls {
                        session.push_tool_result(&call.call_id, call.outcome.clone())?;
                    }
                }
                LogEntry::Message { message } => {
                    let imported = crate::domain_log::SessionLog::from_legacy_messages(
                        std::slice::from_ref(message),
                    );
                    for entry in imported.entries() {
                        match entry {
                            LogEntry::System { content } => {
                                session.push_system_prompt(content.clone())?
                            }
                            LogEntry::User { content, images } => {
                                session.push_user(content.clone(), images.clone())?
                            }
                            LogEntry::Assistant { text, tool_calls } => {
                                session.push_assistant(text.clone(), tool_calls.clone())?;
                                for call in tool_calls {
                                    session
                                        .push_tool_result(&call.call_id, call.outcome.clone())?;
                                }
                            }
                            LogEntry::Compaction {
                                summary,
                                before,
                                after,
                            } => session.push_compaction(summary.clone(), *before, *after)?,
                            LogEntry::Message { .. }
                            | LogEntry::Observation { .. }
                            | LogEntry::Snapshot { .. } => {}
                        }
                    }
                }
                LogEntry::Observation { call_id, text } => {
                    session.push_tool_result(
                        call_id,
                        ToolOutcomeStatus::Succeeded { text: text.clone() },
                    )?;
                }
                LogEntry::Snapshot { messages } => {
                    let imported = crate::domain_log::SessionLog::from_legacy_messages(messages);
                    for entry in imported.entries() {
                        match entry {
                            LogEntry::System { content } => {
                                session.push_system_prompt(content.clone())?
                            }
                            LogEntry::User { content, images } => {
                                session.push_user(content.clone(), images.clone())?
                            }
                            LogEntry::Assistant { text, tool_calls } => {
                                session.push_assistant(text.clone(), tool_calls.clone())?;
                                for call in tool_calls {
                                    session
                                        .push_tool_result(&call.call_id, call.outcome.clone())?;
                                }
                            }
                            LogEntry::Compaction {
                                summary,
                                before,
                                after,
                            } => session.push_compaction(summary.clone(), *before, *after)?,
                            LogEntry::Message { .. }
                            | LogEntry::Observation { .. }
                            | LogEntry::Snapshot { .. } => {}
                        }
                    }
                }
                LogEntry::Compaction {
                    summary,
                    before,
                    after,
                } => {
                    session.push_compaction(summary.clone(), *before, *after)?;
                }
            }
        }
        Ok(session)
    }

    pub fn entries(&self) -> &[LogEntry] {
        &self.entries
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push_system_prompt(&mut self, content: String) -> Result<(), String> {
        if self
            .entries
            .iter()
            .any(|entry| matches!(entry, LogEntry::System { .. }))
        {
            return Err("system prompt is immutable after session creation".to_string());
        }
        self.entries.push(LogEntry::System { content });
        Ok(())
    }

    pub fn push_user(
        &mut self,
        content: String,
        images: Vec<ImageAttachment>,
    ) -> Result<(), String> {
        self.ensure_no_pending_calls()?;
        self.entries.push(LogEntry::User { content, images });
        Ok(())
    }

    pub fn push_assistant(
        &mut self,
        text: Option<String>,
        calls: Vec<ToolInvocationEntry>,
    ) -> Result<(), String> {
        self.ensure_no_pending_calls()?;
        let mut ids = Vec::new();
        for call in &calls {
            if self.pending_calls.contains(&call.call_id) || ids.contains(&call.call_id) {
                return Err(format!("duplicate tool call id: {}", call.call_id));
            }
            ids.push(call.call_id.clone());
        }
        self.pending_calls.extend(ids);
        self.entries.push(LogEntry::Assistant {
            text,
            tool_calls: calls,
        });
        Ok(())
    }

    pub fn push_tool_result(
        &mut self,
        call_id: &str,
        outcome: ToolOutcomeStatus,
    ) -> Result<(), String> {
        let Some(position) = self.pending_calls.iter().position(|id| id == call_id) else {
            return Err(format!("tool result has no pending call: {call_id}"));
        };
        self.pending_calls.remove(position);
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
            .ok_or_else(|| format!("tool call not found: {call_id}"))?;
        call.outcome = outcome;
        Ok(())
    }

    pub fn push_compaction(
        &mut self,
        summary: String,
        before: usize,
        after: usize,
    ) -> Result<(), String> {
        self.ensure_no_pending_calls()?;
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

    fn ensure_no_pending_calls(&self) -> Result<(), String> {
        if self.pending_calls.is_empty() {
            Ok(())
        } else {
            Err("assistant tool calls still need results".to_string())
        }
    }

    pub fn to_log(&self) -> crate::domain_log::SessionLog {
        let mut log = crate::domain_log::SessionLog::new();
        for entry in &self.entries {
            log.append(entry.clone());
        }
        log
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventRecord {
    pub sequence: u64,
    pub event: LogEntry,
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
    use crate::tool::{ToolKind, ToolRoute};

    fn call(id: &str) -> ToolInvocationEntry {
        ToolInvocationEntry {
            call_id: id.to_string(),
            route: ToolRoute::Builtin(ToolKind::Bash),
            arguments: "{}".to_string(),
            outcome: ToolOutcomeStatus::Cancelled,
        }
    }

    #[test]
    fn rejects_orphan_and_duplicate_results() {
        let mut session = EventSession::new();
        assert!(session
            .push_tool_result("missing", ToolOutcomeStatus::Cancelled)
            .is_err());
        assert!(session.push_assistant(None, vec![call("one")]).is_ok());
        assert!(session
            .push_tool_result("one", ToolOutcomeStatus::Cancelled)
            .is_ok());
        assert!(session
            .push_tool_result("one", ToolOutcomeStatus::Cancelled)
            .is_err());
    }

    #[test]
    fn jsonl_round_trip_preserves_events() {
        let path =
            std::env::temp_dir().join(format!("harness-event-log-{}.jsonl", std::process::id()));
        let records = vec![EventRecord {
            sequence: 1,
            event: LogEntry::User {
                content: "héllo".to_string(),
                images: vec![],
            },
        }];
        assert!(append_jsonl(&path, &records).is_ok());
        assert_eq!(read_jsonl(&path).as_ref(), Ok(&records));
        let _ = std::fs::remove_file(path);
    }
}
