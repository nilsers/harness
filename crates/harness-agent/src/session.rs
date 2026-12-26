#![allow(clippy::unwrap_used, clippy::expect_used)]

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::domain_log::SessionLog;
use crate::image::ImageAttachment;
use crate::llm::{Message, Usage};
use crate::tool::{ToolOutput, ToolRoute};

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum TranscriptItem {
    User(String),
    UserWithImages {
        text: String,
        images: Vec<ImageAttachment>,
    },
    Assistant(String),
    Reasoning {
        text: String,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    ToolResult {
        #[serde(default)]
        kind: ToolRoute,
        command: String,
        output: ToolOutput,
        #[serde(default)]
        summary: Option<String>,
        #[serde(default)]
        duration_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachment>,
    },
    ToolDeclined {
        #[serde(default)]
        kind: ToolRoute,
        command: String,
    },
    ToolBlocked {
        #[serde(default)]
        kind: ToolRoute,
        command: String,
        reason: String,
    },
    ToolBlockedByHook {
        tool_name: String,
        reason: String,
    },
    Compacted {
        before: usize,
        after: usize,
    },
    System(String),
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TitleSource {
    #[default]
    None,
    Prompt,
    Generated,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub title_source: TitleSource,
    pub created_at: u64,
    pub updated_at: u64,
    pub model: String,
    pub workdir: PathBuf,
    #[serde(default)]
    pub log: SessionLog,
    #[serde(default)]
    pub transcript: Vec<TranscriptItem>,
    #[serde(default)]
    pub transcript_timestamps: Vec<u64>,
    pub usage: Usage,
    #[serde(default)]
    pub session_cost: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StoredSessionRecord {
    Metadata(SessionMetadata),
    Event(crate::event_log::EventRecord),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionMetadata {
    id: String,
    title: String,
    title_source: TitleSource,
    created_at: u64,
    updated_at: u64,
    model: String,
    workdir: PathBuf,
    transcript: Vec<TranscriptItem>,
    transcript_timestamps: Vec<u64>,
    usage: Usage,
    session_cost: f64,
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
    pub const DEFAULT_TITLE: &'static str = "Untitled session";

    pub fn new(model: String, workdir: PathBuf) -> Self {
        let now = unix_now();
        Self {
            id: generate_session_id(now),
            title: Self::DEFAULT_TITLE.to_string(),
            title_source: TitleSource::None,
            created_at: now,
            updated_at: now,
            model,
            workdir,
            log: SessionLog::new(),
            transcript: Vec::new(),
            transcript_timestamps: Vec::new(),
            usage: Usage::default(),
            session_cost: 0.0,
        }
    }

    pub fn set_title_from_prompt_if_default(&mut self, prompt: &str) {
        if self.title_source == TitleSource::None && self.title == Self::DEFAULT_TITLE {
            let trimmed = prompt.trim().lines().next().unwrap_or("").trim();
            if !trimmed.is_empty() {
                let mut title: String = trimmed.chars().take(60).collect();
                if trimmed.chars().count() > 60 {
                    title.push('…');
                }
                self.title = title;
                self.title_source = TitleSource::Prompt;
            }
        }
    }

    pub fn set_title_from_prompt_or_images_if_default(
        &mut self,
        prompt: &str,
        images: &[ImageAttachment],
    ) {
        self.set_title_from_prompt_if_default(prompt);
        if self.title_source == TitleSource::None && self.title == Self::DEFAULT_TITLE {
            if let Some(first) = images.first() {
                let label = format!("[Image] {}", first.label);
                let mut title: String = label.chars().take(60).collect();
                if label.chars().count() > 60 {
                    title.push('…');
                }
                self.title = title;
                self.title_source = TitleSource::Prompt;
            }
        }
    }

    /// Apply an LLM-generated title, replacing only an unset or prompt-derived
    /// title; manual renames and previously generated titles are kept.
    /// Returns the new title when it was applied, so callers can persist it.
    pub fn set_generated_title(&mut self, title: &str) -> Option<&str> {
        let title = normalize_session_title(title)?;
        if !matches!(self.title_source, TitleSource::None | TitleSource::Prompt) {
            return None;
        }
        self.title = title;
        self.title_source = TitleSource::Generated;
        Some(&self.title)
    }

    pub fn set_manual_title(&mut self, title: String) {
        self.title = title;
        self.title_source = TitleSource::Manual;
    }

    pub fn resolved_messages(&self) -> Vec<Message> {
        self.log.project_openai_messages()
    }

    pub fn sync_from_log(&mut self, log: &SessionLog) {
        self.log = log.clone();
    }
}

const TITLE_SEED_MAX_CHARS: usize = 2_000;

/// Build the prompt that asks the model for a short session title.
pub fn build_session_title_prompt(seed: &str) -> String {
    let trimmed = seed.trim();
    let mut seed_text: String = trimmed.chars().take(TITLE_SEED_MAX_CHARS).collect();
    if trimmed.chars().count() > TITLE_SEED_MAX_CHARS {
        seed_text.push('…');
    }
    format!(
        "Generate a short title (3 to 6 words) for a coding session that begins with this \
         user message. Use plain words; no quotes, no markdown, no trailing punctuation. \
         Reply with only the title.\n\n---\n{seed_text}\n---"
    )
}

/// Clean a raw model reply into a usable session title; `None` when unusable.
pub fn normalize_session_title(raw: &str) -> Option<String> {
    let first_line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let cleaned = first_line
        .trim()
        .trim_start_matches('#')
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .trim()
        .trim_end_matches('.')
        .trim_end_matches(':')
        .trim();
    if cleaned.is_empty() || cleaned.len() > 120 {
        return None;
    }
    let mut title: String = cleaned.chars().take(60).collect();
    if cleaned.chars().count() > 60 {
        title.push('…');
    }
    Some(title)
}

#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
    delete_tasks: bool,
}

impl SessionStore {
    pub fn global() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME environment variable is not set"))?;
        Ok(Self {
            dir: home.join(".harness").join("sessions"),
            delete_tasks: true,
        })
    }

    pub fn in_dir(dir: PathBuf) -> Self {
        Self {
            dir,
            delete_tasks: false,
        }
    }

    pub fn save(&self, session: &mut Session) -> Result<PathBuf> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("Failed to create sessions dir {}", self.dir.display()))?;
        session.updated_at = unix_now();

        let final_path = self.session_path(&session.id);
        let seq = SESSION_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path = self.dir.join(format!(
            "{}.jsonl.tmp.{}.{seq}",
            session.id,
            std::process::id()
        ));
        let metadata = StoredSessionRecord::Metadata(SessionMetadata {
            id: session.id.clone(),
            title: session.title.clone(),
            title_source: session.title_source,
            created_at: session.created_at,
            updated_at: session.updated_at,
            model: session.model.clone(),
            workdir: session.workdir.clone(),
            transcript: session.transcript.clone(),
            transcript_timestamps: session.transcript_timestamps.clone(),
            usage: session.usage.clone(),
            session_cost: session.session_cost,
        });
        let mut text = serde_json::to_string(&metadata)
            .context("Failed to serialize session metadata")?
            + "\n";
        for (index, event) in session.log.entries().iter().enumerate() {
            let record = StoredSessionRecord::Event(crate::event_log::EventRecord {
                sequence: index as u64 + 1,
                event: event.clone(),
            });
            text.push_str(
                &serde_json::to_string(&record).context("Failed to serialize session event")?,
            );
            text.push('\n');
        }
        fs::write(&tmp_path, text)
            .with_context(|| format!("Failed to write temp session {}", tmp_path.display()))?;
        if let Err(err) = fs::rename(&tmp_path, &final_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err)
                .with_context(|| format!("Failed to commit session {}", final_path.display()));
        }
        let legacy = self.legacy_session_path(&session.id);
        if legacy.exists() {
            let _ = fs::remove_file(&legacy);
        }
        Ok(final_path)
    }

    pub fn load(&self, id_or_prefix: &str) -> Result<Session> {
        let needle = id_or_prefix.trim();
        if needle.is_empty() {
            return Err(anyhow!("Session ID cannot be empty."));
        }

        let exact = self.session_path(needle);
        if exact.exists() {
            return read_session_file(&exact);
        }
        let legacy = self.legacy_session_path(needle);
        if legacy.exists() {
            return read_session_file(&legacy);
        }

        let summaries = self.list()?;
        let matches: Vec<&SessionSummary> = summaries
            .iter()
            .filter(|s| s.id.starts_with(needle) || s.id.ends_with(needle))
            .collect();

        match matches.len() {
            0 => Err(anyhow!("No session found matching '{needle}'.")),
            1 => read_session_file(&self.stored_session_path(&matches[0].id)),
            _ => Err(anyhow!(
                "Session prefix '{needle}' is ambiguous ({} matches). Use a longer ID.",
                matches.len()
            )),
        }
    }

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
            if !matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("json" | "jsonl")
            ) {
                continue;
            }
            if let Ok(meta) = read_session_meta(&path) {
                out.push(SessionSummary {
                    id: meta.id,
                    title: meta.title,
                    updated_at: meta.updated_at,
                    model: meta.model,
                    workdir: meta.workdir,
                    message_count: meta
                        .message_count
                        .unwrap_or_else(|| meta.log.entries.len().max(meta.messages.len())),
                    total_tokens: meta.usage.total_tokens,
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

    pub fn load_latest_for_workdir(&self, workdir: &Path) -> Result<Session> {
        let summaries = self.list()?;
        if summaries.is_empty() {
            return Err(anyhow!("No saved sessions found."));
        }
        let Some(chosen) = summaries.iter().find(|s| s.workdir == workdir) else {
            return Err(anyhow!(
                "No saved sessions found for {}.",
                workdir.display()
            ));
        };
        read_session_file(&self.stored_session_path(&chosen.id))
    }

    pub fn rename(&self, id_or_prefix: &str, new_title: &str) -> Result<(), String> {
        match self.load(id_or_prefix) {
            Ok(mut session) => {
                session.set_manual_title(new_title.to_string());
                match self.save(&mut session) {
                    Ok(_) => Ok(()),
                    Err(e) => Err(format!("Failed to save session: {e:#}")),
                }
            }
            Err(e) => Err(format!("Failed to load session: {e}")),
        }
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        let jsonl = self.session_path(id);
        let legacy = self.legacy_session_path(id);
        let mut removed_any = false;
        let mut last_err: Option<String> = None;
        for path in [&jsonl, &legacy] {
            match fs::remove_file(path) {
                Ok(()) => removed_any = true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    last_err = Some(format!("Failed to delete session {}: {e}", path.display()));
                }
            }
        }
        if let Some(err) = last_err {
            return Err(err);
        }
        if !removed_any {
            return Err(format!(
                "Failed to delete session {}: file not found",
                jsonl.display()
            ));
        }
        if self.delete_tasks {
            if let Ok(store) = crate::tasks::TaskStore::global() {
                let _ = store.delete(id);
            }
        }
        Ok(())
    }

    fn session_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.jsonl"))
    }

    fn legacy_session_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn stored_session_path(&self, id: &str) -> PathBuf {
        let jsonl = self.session_path(id);
        if jsonl.exists() {
            jsonl
        } else {
            self.legacy_session_path(id)
        }
    }
}

static SESSION_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Deserialize, Default)]
struct LogMeta {
    #[serde(default)]
    entries: Vec<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct SessionMeta {
    id: String,
    title: String,
    updated_at: u64,
    model: String,
    workdir: PathBuf,
    #[serde(default)]
    log: LogMeta,
    #[serde(default)]
    messages: Vec<serde::de::IgnoredAny>,
    #[serde(default)]
    message_count: Option<usize>,
    #[serde(default)]
    usage: Usage,
}

fn read_session_meta(path: &Path) -> Result<SessionMeta> {
    if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
        let text = fs::read_to_string(path)
            .with_context(|| format!("Failed to open session file {}", path.display()))?;
        let first = text
            .lines()
            .next()
            .ok_or_else(|| anyhow!("Session file {} is empty", path.display()))?;
        let record: StoredSessionRecord = serde_json::from_str(first)
            .with_context(|| format!("Failed to parse session metadata {}", path.display()))?;
        let StoredSessionRecord::Metadata(metadata) = record else {
            return Err(anyhow!(
                "Session file {} has no metadata header",
                path.display()
            ));
        };
        let message_count = text
            .lines()
            .skip(1)
            .filter(|line| !line.trim().is_empty())
            .count();
        return Ok(SessionMeta {
            id: metadata.id,
            title: metadata.title,
            updated_at: metadata.updated_at,
            model: metadata.model,
            workdir: metadata.workdir,
            log: LogMeta::default(),
            messages: Vec::new(),
            message_count: Some(message_count),
            usage: metadata.usage,
        });
    }
    let file = fs::File::open(path)
        .with_context(|| format!("Failed to open session file {}", path.display()))?;
    serde_json::from_reader(std::io::BufReader::new(file))
        .with_context(|| format!("Failed to parse session metadata {}", path.display()))
}

fn read_session_file(path: &Path) -> Result<Session> {
    if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
        return read_jsonl_session(path);
    }
    let legacy: LegacySession = serde_json::from_reader(std::io::BufReader::new(
        fs::File::open(path)
            .with_context(|| format!("Failed to open session file {}", path.display()))?,
    ))
    .with_context(|| format!("Failed to parse session file {}", path.display()))?;
    Ok(legacy.into_session())
}

#[derive(Deserialize)]
struct LegacySession {
    id: String,
    title: String,
    #[serde(default)]
    title_source: TitleSource,
    created_at: u64,
    updated_at: u64,
    model: String,
    workdir: PathBuf,
    #[serde(default)]
    log: SessionLog,
    #[serde(default)]
    messages: Vec<Message>,
    #[serde(default)]
    transcript: Vec<TranscriptItem>,
    #[serde(default)]
    transcript_timestamps: Vec<u64>,
    usage: Usage,
    #[serde(default)]
    session_cost: f64,
}

impl LegacySession {
    fn into_session(self) -> Session {
        let log = if self.log.is_empty() {
            SessionLog::from_legacy_messages(&self.messages)
        } else {
            self.log
        };
        Session {
            id: self.id,
            title: self.title,
            title_source: self.title_source,
            created_at: self.created_at,
            updated_at: self.updated_at,
            model: self.model,
            workdir: self.workdir,
            log,
            transcript: self.transcript,
            transcript_timestamps: self.transcript_timestamps,
            usage: self.usage,
            session_cost: self.session_cost,
        }
    }
}

fn read_jsonl_session(path: &Path) -> Result<Session> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("Failed to open session file {}", path.display()))?;
    let mut metadata = None;
    let mut entries = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let record: StoredSessionRecord = serde_json::from_str(line).with_context(|| {
            format!(
                "Failed to parse session file {} at line {}",
                path.display(),
                index + 1
            )
        })?;
        match record {
            StoredSessionRecord::Metadata(value) if metadata.is_none() => metadata = Some(value),
            StoredSessionRecord::Event(crate::event_log::EventRecord { sequence, event }) => {
                if sequence as usize != entries.len() + 1 {
                    return Err(anyhow!(
                        "Invalid event sequence in session file {} at line {}",
                        path.display(),
                        index + 1
                    ));
                }
                entries.push(event);
            }
            _ => {
                return Err(anyhow!(
                    "Unexpected session record in {} at line {}",
                    path.display(),
                    index + 1
                ));
            }
        }
    }
    let metadata =
        metadata.ok_or_else(|| anyhow!("Session file {} has no metadata", path.display()))?;
    let mut log = SessionLog::new();
    log.replace_with(entries);
    Ok(Session {
        id: metadata.id,
        title: metadata.title,
        title_source: metadata.title_source,
        created_at: metadata.created_at,
        updated_at: metadata.updated_at,
        model: metadata.model,
        workdir: metadata.workdir,
        log,
        transcript: metadata.transcript,
        transcript_timestamps: metadata.transcript_timestamps,
        usage: metadata.usage,
        session_cost: metadata.session_cost,
    })
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn format_hhmm(unix_secs: u64) -> String {
    let secs_in_day = unix_secs % 86_400;
    let hours = secs_in_day / 3_600;
    let minutes = (secs_in_day % 3_600) / 60;
    format!("{hours:02}:{minutes:02} UTC")
}

pub fn format_date(unix_secs: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut days = (unix_secs / 86_400) as i64;
    let mut year = 1970i64;
    loop {
        let is_leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        let days_in_year = if is_leap { 366 } else { 365 };
        if days < days_in_year {
            break;
        }
        days -= days_in_year;
        year += 1;
    }
    let is_leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let month_days = [
        31,
        if is_leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut month = 0usize;
    for (i, &len) in month_days.iter().enumerate() {
        if days < len as i64 {
            month = i;
            break;
        }
        days -= len as i64;
    }
    format!("{} {:02} {}", MONTHS[month], days + 1, year)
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
    fn format_date_renders_utc_dates() {
        assert_eq!(format_date(0), "Jan 01 1970");
        assert_eq!(format_date(1_700_000_000), "Nov 14 2023");
        assert_eq!(format_date(951_696_000), "Feb 28 2000");
        assert_eq!(format_date(951_782_400), "Feb 29 2000");
        assert_eq!(format_date(1_737_072_000), "Jan 17 2025");
    }

    #[test]
    fn saves_loads_and_lists_sessions_newest_first() {
        let dir = std::env::temp_dir().join(format!(
            "harness_sessions_test_{}",
            generate_session_id(unix_now())
        ));
        let store = SessionStore::in_dir(dir.clone());

        let mut s1 = Session::new("gpt-4o".to_string(), PathBuf::from("/tmp/proj_a"));
        s1.set_title_from_prompt_if_default("First task");
        s1.log.push_message(Message::user("First task"));
        s1.transcript
            .push(TranscriptItem::User("First task".to_string()));
        store
            .save(&mut s1)
            .unwrap_or_else(|error| panic!("{error:?}"));

        let mut s2 = Session::new("qwen".to_string(), PathBuf::from("/tmp/proj_b"));
        s2.set_title_from_prompt_if_default("Second task");
        s2.updated_at = s1.updated_at + 10;
        store
            .save(&mut s2)
            .unwrap_or_else(|error| panic!("{error:?}"));

        let loaded = store
            .load(&s1.id)
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(loaded.title, "First task");
        assert_eq!(loaded.resolved_messages().len(), 1);
        assert_eq!(loaded.transcript.len(), 1);

        let listed = store.list().unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(listed.len(), 2);

        let latest_a = store
            .load_latest_for_workdir(Path::new("/tmp/proj_a"))
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(latest_a.id, s1.id);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_upgrades_messages_only_sessions_and_loads_legacy_prefixes() {
        let dir = std::env::temp_dir().join(format!(
            "harness_legacy_save_{}",
            generate_session_id(unix_now())
        ));
        let store = SessionStore::in_dir(dir.clone());
        let mut session = Session::new("model".to_string(), PathBuf::from("/tmp"));
        session.log.push_message(Message::user("héllo"));
        let path = store
            .save(&mut session)
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(
            path.extension().and_then(|value| value.to_str()),
            Some("jsonl")
        );
        assert_eq!(
            store
                .load(&session.id[..8])
                .unwrap_or_else(|error| panic!("{error:?}"))
                .resolved_messages(),
            session.log.project_openai_messages()
        );
        store
            .delete(&session.id)
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn jsonl_round_trip_preserves_images_observations_and_snapshots() {
        let dir = std::env::temp_dir().join(format!(
            "harness_jsonl_round_trip_{}",
            generate_session_id(unix_now())
        ));
        let store = SessionStore::in_dir(dir.clone());
        let mut session = Session::new("model".to_string(), PathBuf::from("/tmp"));
        let image = ImageAttachment {
            id: "0123456789abcdef".to_string(),
            format: crate::image::ImageFormat::Png,
            width: Some(1),
            height: Some(1),
            byte_len: 4,
            label: "héllo.png".to_string(),
            resize_note: None,
        };
        session.log.push_message(Message::user_with_images(
            "look 🚀",
            std::slice::from_ref(&image),
        ));
        session
            .log
            .push_observation("call".to_string(), " masked ".to_string());
        session
            .log
            .push_snapshot(vec![Message::system("sys"), Message::user("compacted")]);
        session
            .log
            .push_compaction("summary".to_string(), 3, 1)
            .unwrap_or_else(|error| panic!("{error:?}"));
        session
            .transcript
            .push(TranscriptItem::User("look 🚀".to_string()));
        session.transcript_timestamps.push(42);
        session.usage = Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            ..Default::default()
        };
        let path = store
            .save(&mut session)
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(
            path.extension().and_then(|value| value.to_str()),
            Some("jsonl")
        );
        let loaded = store
            .load(&session.id)
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(loaded.log, session.log);
        assert_eq!(
            loaded.resolved_messages(),
            session.log.project_openai_messages()
        );
        assert_eq!(loaded.transcript, session.transcript);
        assert_eq!(loaded.transcript_timestamps, vec![42]);
        assert_eq!(loaded.usage.total_tokens, 15);
        assert_eq!(
            store.list().unwrap_or_else(|error| panic!("{error:?}"))[0].message_count,
            4
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn jsonl_rejects_nonsequential_events() {
        let dir = std::env::temp_dir().join(format!(
            "harness_jsonl_sequence_{}",
            generate_session_id(unix_now())
        ));
        let store = SessionStore::in_dir(dir.clone());
        let mut session = Session::new("model".to_string(), PathBuf::from("/tmp"));
        session.log.push_user("first".to_string(), Vec::new());
        session.log.push_user("second".to_string(), Vec::new());
        let path = store
            .save(&mut session)
            .unwrap_or_else(|error| panic!("{error:?}"));
        let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{error:?}"));
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let mut record: serde_json::Value =
            serde_json::from_str(&lines[2]).unwrap_or_else(|error| panic!("{error:?}"));
        record["sequence"] = serde_json::json!(3);
        lines[2] = serde_json::to_string(&record).unwrap_or_else(|error| panic!("{error:?}"));
        fs::write(&path, lines.join("\n") + "\n").unwrap_or_else(|error| panic!("{error:?}"));
        assert!(store.load(&session.id).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn generated_title_replaces_prompt_title_but_not_manual() {
        let mut s = Session::new("m".to_string(), PathBuf::from("/tmp"));
        s.set_title_from_prompt_if_default("Fix the build");
        assert_eq!(s.title_source, TitleSource::Prompt);
        assert!(s.set_generated_title("Build fix session").is_some());
        assert_eq!(s.title, "Build fix session");
        assert_eq!(s.title_source, TitleSource::Generated);
        assert!(s.set_generated_title("Another title").is_none());

        let mut manual = Session::new("m".to_string(), PathBuf::from("/tmp"));
        manual.set_manual_title("My title".to_string());
        assert!(manual.set_generated_title("Generated").is_none());
        assert_eq!(manual.title, "My title");
        assert_eq!(manual.title_source, TitleSource::Manual);
    }

    #[test]
    fn normalizes_raw_title_output() {
        assert_eq!(
            normalize_session_title("\"Fix the build\"\n").as_deref(),
            Some("Fix the build")
        );
        assert_eq!(
            normalize_session_title("  # Refactor parser.  ").as_deref(),
            Some("Refactor parser")
        );
        assert_eq!(normalize_session_title(""), None);
        assert_eq!(normalize_session_title("   \n  "), None);
        let long = "x".repeat(100);
        let normalized =
            normalize_session_title(&long).unwrap_or_else(|| panic!("missing normalized title"));
        assert_eq!(normalized.chars().count(), 61);
        assert!(normalized.ends_with('…'));
    }

    #[test]
    fn title_prompt_contains_seed_and_truncates() {
        let prompt = build_session_title_prompt(&"y".repeat(5_000));
        assert!(prompt.contains("y".repeat(2_000).as_str()));
        assert!(!prompt.contains(&"y".repeat(2_001)));
        assert!(build_session_title_prompt("hello").contains("hello"));
    }

    #[test]
    fn truncates_long_default_title_on_utf8_boundary() {
        let mut s = Session::new("m".to_string(), PathBuf::from("."));
        let long = "🚀".repeat(80);
        s.set_title_from_prompt_if_default(&long);
        assert!(s.title.ends_with('…'));
        assert_eq!(s.title.chars().count(), 61);
    }

    #[test]
    fn deserializes_legacy_tool_kind_and_mcp_tool_route_in_transcript() {
        use crate::tool::ToolKind;

        let legacy_json = r#"{
            "ToolResult": {
                "kind": "Bash",
                "command": "ls",
                "output": { "exit_code": 0, "timed_out": false, "stdout": "ok\n", "stderr": "" }
            }
        }"#;
        let item: TranscriptItem = serde_json::from_str(legacy_json)
            .unwrap_or_else(|error| panic!("legacy ToolKind string must deserialize: {error:?}"));
        assert!(matches!(
            item,
            TranscriptItem::ToolResult {
                kind: ToolRoute::Builtin(ToolKind::Bash),
                ..
            }
        ));

        let v011_mcp_json = r#"{
            "ToolDeclined": {
                "kind": { "Mcp": { "server": "github", "tool": "create_issue" } },
                "command": "{}"
            }
        }"#;
        let mcp_item: TranscriptItem = serde_json::from_str(v011_mcp_json)
            .unwrap_or_else(|error| panic!("v0.11 ToolRoute::Mcp must deserialize: {error:?}"));
        match mcp_item {
            TranscriptItem::ToolDeclined { kind, .. } => {
                assert_eq!(kind.display_name(), "mcp_github_create_issue");
                assert_eq!(kind.human_label(), "github · create_issue");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn legacy_session_file_upgrades_to_domain_log_and_projects_transcript() {
        let dir = std::env::temp_dir().join(format!(
            "harness_legacy_upgrade_{}",
            generate_session_id(unix_now())
        ));
        let store = SessionStore::in_dir(dir.clone());
        let id = "legacy-123".to_string();
        let legacy_json = serde_json::json!({
            "id": id,
            "title": "Legacy session",
            "created_at": 1_700_000_000u64,
            "updated_at": 1_700_000_005u64,
            "model": "gpt-4o",
            "workdir": "/tmp/legacy",
            "messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "hello"},
                {"role": "assistant", "content": "world"}
            ],
            "transcript": [],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
        });
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(
            dir.join("legacy-123.json"),
            serde_json::to_string_pretty(&legacy_json).unwrap_or_else(|e| panic!("{e}")),
        );

        let loaded = store.load("legacy-123").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(loaded.resolved_messages().len(), 3);
        assert_eq!(loaded.resolved_messages().len(), 3);
        let projected_ui = loaded.log.project_transcript();
        assert_eq!(projected_ui.len(), 2);
        let listed = store.list().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(listed[0].message_count, 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_and_deleting_upgraded_session_leaves_no_legacy_json_zombie() {
        let dir = std::env::temp_dir().join(format!(
            "harness_legacy_zombie_{}",
            generate_session_id(unix_now())
        ));
        let store = SessionStore::in_dir(dir.clone());
        let _ = fs::create_dir_all(&dir);
        let legacy_path = dir.join("sess-z.json");
        let legacy_json = serde_json::json!({
            "id": "sess-z",
            "title": "Old",
            "created_at": 1_700_000_000u64,
            "updated_at": 1_700_000_005u64,
            "model": "gpt-4o",
            "workdir": "/tmp/z",
            "messages": [{"role": "user", "content": "hi"}],
            "transcript": [],
            "usage": {}
        });
        let _ = fs::write(
            &legacy_path,
            serde_json::to_string(&legacy_json).unwrap_or_default(),
        );

        let mut loaded = match store.load("sess-z") {
            Ok(s) => s,
            Err(e) => panic!("load legacy: {e}"),
        };
        assert!(store.save(&mut loaded).is_ok());
        assert!(
            !legacy_path.exists(),
            "save must remove migrated legacy .json file"
        );
        assert!(store.delete("sess-z").is_ok());
        assert!(
            store.load("sess-z").is_err(),
            "deleted session must not resurrect"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
