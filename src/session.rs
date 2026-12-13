use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::llm::{Message, Usage};
use crate::tool::{ToolKind, ToolOutput};

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum TranscriptItem {
    User(String),
    Assistant(String),
    Reasoning {
        text: String,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    ToolResult {
        #[serde(default)]
        kind: ToolKind,
        command: String,
        output: ToolOutput,
        #[serde(default)]
        summary: Option<String>,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    ToolDeclined {
        #[serde(default)]
        kind: ToolKind,
        command: String,
    },
    /// A tool call was blocked in Plan Mode (read-only).
    ToolBlocked {
        #[serde(default)]
        kind: ToolKind,
        command: String,
        reason: String,
    },
    /// Conversation context was compacted.
    Compacted {
        before: usize,
        after: usize,
    },
    System(String),
    Error(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub model: String,
    pub workdir: PathBuf,
    pub messages: Vec<Message>,
    pub transcript: Vec<TranscriptItem>,
    #[serde(default)]
    pub transcript_timestamps: Vec<u64>,
    pub usage: Usage,
}

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: u64,
    pub model: String,
    pub workdir: PathBuf,
    pub message_count: usize,
    pub total_tokens: u64,
}

impl Session {
    pub fn new(model: String, workdir: PathBuf) -> Self {
        let now = unix_now();
        Self {
            id: generate_session_id(now),
            title: "Untitled session".to_string(),
            created_at: now,
            updated_at: now,
            model,
            workdir,
            messages: Vec::new(),
            transcript: Vec::new(),
            transcript_timestamps: Vec::new(),
            usage: Usage::default(),
        }
    }

    pub fn set_title_from_prompt_if_default(&mut self, prompt: &str) {
        if self.title == "Untitled session" {
            let trimmed = prompt.trim().lines().next().unwrap_or("").trim();
            if !trimmed.is_empty() {
                let mut title: String = trimmed.chars().take(60).collect();
                if trimmed.chars().count() > 60 {
                    title.push('…');
                }
                self.title = title;
            }
        }
    }
}

/// Global session store backed by JSON files in `~/.harness/sessions/`.
#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    pub fn global() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME environment variable is not set"))?;
        Ok(Self {
            dir: home.join(".harness").join("sessions"),
        })
    }

    #[cfg(test)]
    pub fn in_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn save(&self, session: &mut Session) -> Result<PathBuf> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("Failed to create sessions dir {}", self.dir.display()))?;
        session.updated_at = unix_now();

        let final_path = self.session_path(&session.id);
        let tmp_path = self.dir.join(format!("{}.json.tmp", session.id));
        let json = serde_json::to_string_pretty(session).context("Failed to serialize session")?;

        fs::write(&tmp_path, json)
            .with_context(|| format!("Failed to write temp session {}", tmp_path.display()))?;
        fs::rename(&tmp_path, &final_path)
            .with_context(|| format!("Failed to commit session {}", final_path.display()))?;
        Ok(final_path)
    }

    /// Loads a session by exact ID or unambiguous ID prefix.
    pub fn load(&self, id_or_prefix: &str) -> Result<Session> {
        let needle = id_or_prefix.trim();
        if needle.is_empty() {
            return Err(anyhow!("Session ID cannot be empty."));
        }

        let exact = self.session_path(needle);
        if exact.exists() {
            return read_session_file(&exact);
        }

        let summaries = self.list()?;
        let matches: Vec<&SessionSummary> = summaries
            .iter()
            .filter(|s| s.id.starts_with(needle) || s.id.ends_with(needle))
            .collect();

        match matches.len() {
            0 => Err(anyhow!("No session found matching '{needle}'.")),
            1 => read_session_file(&self.session_path(&matches[0].id)),
            _ => Err(anyhow!(
                "Session prefix '{needle}' is ambiguous ({} matches). Use a longer ID.",
                matches.len()
            )),
        }
    }

    /// Lists all saved sessions sorted by `updated_at` descending (newest first).
    pub fn list(&self) -> Result<Vec<SessionSummary>> {
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.dir)
            .with_context(|| format!("Failed to read sessions dir {}", self.dir.display()))?
        {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(session) = read_session_file(&path) {
                out.push(SessionSummary {
                    id: session.id,
                    title: session.title,
                    updated_at: session.updated_at,
                    model: session.model,
                    workdir: session.workdir,
                    message_count: session.messages.len(),
                    total_tokens: session.usage.total_tokens,
                });
            }
        }
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(out)
    }

    /// Finds the most recent session for `workdir`, falling back to the globally most recent session.
    pub fn load_latest_for_workdir(&self, workdir: &Path) -> Result<Session> {
        let summaries = self.list()?;
        if summaries.is_empty() {
            return Err(anyhow!("No saved sessions found."));
        }
        let chosen = summaries
            .iter()
            .find(|s| s.workdir == workdir)
            .unwrap_or(&summaries[0]);
        read_session_file(&self.session_path(&chosen.id))
    }

    /// Renames a session by ID (or prefix) to a new title, saving the update.
    pub fn rename(&self, id_or_prefix: &str, new_title: &str) -> Result<(), String> {
        match self.load(id_or_prefix) {
            Ok(mut session) => {
                session.title = new_title.to_string();
                match self.save(&mut session) {
                    Ok(_) => Ok(()),
                    Err(e) => Err(format!("Failed to save session: {e:#}")),
                }
            }
            Err(e) => Err(format!("Failed to load session: {e}")),
        }
    }

    /// Deletes a saved session file by exact ID.
    pub fn delete(&self, id: &str) -> Result<(), String> {
        let path = self.session_path(id);
        fs::remove_file(&path)
            .map_err(|e| format!("Failed to delete session {}: {e}", path.display()))
    }

    fn session_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }
}

fn read_session_file(path: &Path) -> Result<Session> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("Failed to read session file {}", path.display()))?;
    serde_json::from_str(&raw)
        .with_context(|| format!("Failed to parse session file {}", path.display()))
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Formats a Unix timestamp (seconds) as `HH:MM` (UTC).
pub fn format_hhmm(unix_secs: u64) -> String {
    let secs_in_day = unix_secs % 86_400;
    let hours = secs_in_day / 3_600;
    let minutes = (secs_in_day % 3_600) / 60;
    format!("{hours:02}:{minutes:02}")
}

fn generate_session_id(now_secs: u64) -> String {
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let suffix = (nanos as u64 ^ ((pid as u64) << 16) ^ seq) & 0xffff;
    format!("{now_secs}-{suffix:04x}")
}

/// Formats an age like `just now`, `5m ago`, `2h ago`, `3d ago`.
pub fn format_relative_age(updated_at: u64) -> String {
    let delta = unix_now().saturating_sub(updated_at);
    if delta < 60 {
        "just now".to_string()
    } else if delta < 3600 {
        format!("{}m ago", delta / 60)
    } else if delta < 86_400 {
        format!("{}h ago", delta / 3600)
    } else {
        format!("{}d ago", delta / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_loads_and_lists_sessions_newest_first() {
        let dir = std::env::temp_dir().join(format!(
            "harness_sessions_test_{}",
            generate_session_id(unix_now())
        ));
        let store = SessionStore::in_dir(dir.clone());

        let mut s1 = Session::new("gpt-4o".to_string(), PathBuf::from("/tmp/proj_a"));
        s1.set_title_from_prompt_if_default("First task");
        s1.messages.push(Message::user("First task"));
        s1.transcript
            .push(TranscriptItem::User("First task".to_string()));
        store.save(&mut s1).unwrap();

        let mut s2 = Session::new("qwen".to_string(), PathBuf::from("/tmp/proj_b"));
        s2.set_title_from_prompt_if_default("Second task");
        s2.updated_at = s1.updated_at + 10;
        store.save(&mut s2).unwrap();

        // Reload by exact ID
        let loaded = store.load(&s1.id).unwrap();
        assert_eq!(loaded.title, "First task");
        assert_eq!(loaded.messages.len(), 1);
        assert_eq!(loaded.transcript.len(), 1);

        // List returns both sessions
        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 2);

        // Latest for specific workdir prefers matching workdir
        let latest_a = store
            .load_latest_for_workdir(Path::new("/tmp/proj_a"))
            .unwrap();
        assert_eq!(latest_a.id, s1.id);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncates_long_default_title_on_utf8_boundary() {
        let mut s = Session::new("m".to_string(), PathBuf::from("."));
        let long = "🚀".repeat(80);
        s.set_title_from_prompt_if_default(&long);
        assert!(s.title.ends_with('…'));
        assert_eq!(s.title.chars().count(), 61);
    }
}
