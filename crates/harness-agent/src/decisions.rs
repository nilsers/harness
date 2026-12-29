//! Append-only engineering decision log.
//!
//! A [`DecisionLog`] is a JSON-lines file: one serialized [`DecisionEntry`] per line.
//! Entries carry an approval state and, optionally, a terminal outcome.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write as _IoWrite;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_DECISION_FIELD_BYTES: usize = 4096;
const EMPTY_LOG_MESSAGE: &str = "_No decisions recorded this session._";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    Pending,
    Approved,
}

impl Default for Approval {
    fn default() -> Self {
        Self::Pending
    }
}

impl Approval {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending `HITL`",
            Self::Approved => "approved",
        }
    }

    fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Accepted,
    Rejected,
}

impl Default for Outcome {
    fn default() -> Self {
        Self::Accepted
    }
}

impl Outcome {
    fn label(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }

    fn is_rejected(self) -> bool {
        matches!(self, Self::Rejected)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alternative {
    pub name: String,

    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tradeoffs: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DecisionEntry {
    pub id: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_at: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<Alternative>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumptions: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risks: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reversible: Option<bool>,

    #[serde(default)]
    pub approval: Approval,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
}

impl DecisionEntry {
    pub fn new(id: &str, context: &str, decision: &str) -> Result<Self> {
        let id = sanitize_inline(id);

        if id.is_empty() {
            bail!("decision ID cannot be empty");
        }

        let context = sanitize_text(context);

        if context.is_empty() {
            bail!("decision context cannot be empty");
        }

        let decision = sanitize_text(decision);

        if decision.is_empty() {
            bail!("decision cannot be empty");
        }

        Ok(Self {
            id,
            recorded_at: Some(timestamp()),
            context: Some(context),
            decision: Some(decision),
            ..Self::default()
        })
    }

    pub fn needs_human_approval(&self) -> bool {
        self.approval.is_pending()
    }

    pub fn is_terminal(&self) -> bool {
        self.outcome.is_some()
    }

    fn validate(&self) -> Result<()> {
        for (label, value) in [
            ("id", self.id.as_str()),
            ("context", self.context.as_deref().unwrap_or("")),
            ("decision", self.decision.as_deref().unwrap_or("")),
        ] {
            if sanitize_text(value).is_empty() {
                bail!("decision field `{label}` cannot be empty");
            }

            validate_string_field(label, value, MAX_DECISION_FIELD_BYTES)?;
        }

        if let Some(rationale) = &self.rationale {
            validate_string_field("rationale", rationale, MAX_DECISION_FIELD_BYTES)?;
        }

        for (index, alternative) in self.alternatives.iter().enumerate() {
            if sanitize_text(&alternative.name).is_empty() {
                bail!("alternative {} name cannot be empty", index + 1);
            }

            validate_string_field(
                "alternative name",
                &alternative.name,
                MAX_DECISION_FIELD_BYTES,
            )?;
            validate_string_field(
                "alternative tradeoffs",
                &alternative.tradeoffs,
                MAX_DECISION_FIELD_BYTES,
            )?;
        }

        if let Some(assumptions) = &self.assumptions {
            validate_string_field("assumptions", assumptions, MAX_DECISION_FIELD_BYTES)?;
        }
        if let Some(risks) = &self.risks {
            validate_string_field("risks", risks, MAX_DECISION_FIELD_BYTES)?;
        }
        if let Some(supersedes) = &self.supersedes {
            validate_string_field("supersedes", supersedes, MAX_DECISION_FIELD_BYTES)?;
        }

        for related in &self.related {
            validate_string_field("related", related, MAX_DECISION_FIELD_BYTES)?;
        }

        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct DecisionLog {
    path: PathBuf,
    entries: Vec<DecisionEntry>,
}

impl DecisionLog {
    pub fn open_in_memory() -> Self {
        Self {
            path: PathBuf::new(),
            entries: Vec::new(),
        }
    }

    pub fn is_in_memory(&self) -> bool {
        self.path.as_os_str().is_empty()
    }

    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref().to_path_buf();

        if !path.exists() {
            return Ok(Self {
                path,
                entries: Vec::new(),
            });
        }

        let content = fs::read_to_string(&path).map_err(|error| {
            anyhow::anyhow!("failed to read decision log {}: {}", path.display(), error)
        })?;

        let mut entries = Vec::new();

        for line in content.lines() {
            if is_ignorable(line) {
                continue;
            }

            let entry: DecisionEntry = serde_json::from_str(line)
                .map_err(|error| anyhow::anyhow!("failed to parse decision entry: {error}"))?;

            entries.push(entry);
        }

        Ok(Self { path, entries })
    }

    pub fn append(&mut self, entry: &DecisionEntry) -> Result<()> {
        entry.validate()?;
        if self.entries.iter().any(|existing| existing.id == entry.id) {
            bail!("duplicate decision id `{}`", entry.id);
        }
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|error| {
                    anyhow::anyhow!(
                        "failed to create decision log directory {}: {}",
                        parent.display(),
                        error
                    )
                })?;
            }
        }

        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|error| {
                anyhow::anyhow!(
                    "failed to open decision log {}: {}",
                    self.path.display(),
                    error
                )
            })?;

        let mut line = serde_json::to_string(entry)
            .map_err(|error| anyhow::anyhow!("failed to serialize decision entry: {}", error))?;

        line.push('\n');

        file.write_all(line.as_bytes())
            .and_then(|_| file.flush())
            .map_err(|error| anyhow::anyhow!("failed to write decision entry: {}", error))?;

        self.entries.push(entry.clone());

        Ok(())
    }

    pub fn entries(&self) -> &[DecisionEntry] {
        &self.entries
    }

    pub fn pending_approvals(&self) -> Vec<DecisionEntry> {
        self.entries
            .clone()
            .into_iter()
            .filter(|e| e.needs_human_approval())
            .collect()
    }

    pub fn terminal_entries(&self) -> Vec<DecisionEntry> {
        self.entries
            .clone()
            .into_iter()
            .filter(|e| e.is_terminal())
            .collect()
    }

    pub fn to_markdown(&self) -> String {
        if self.entries.is_empty() {
            return format!("# Decision Log\n\n{EMPTY_LOG_MESSAGE}\n");
        }

        let mut out = String::from("# Decision Log\n\n");

        for entry in &self.entries {
            if let Some(recorded_at) = &entry.recorded_at {
                out.push_str(&format!(
                    "*Recorded at `{}`*\n\n",
                    sanitize_timestamp(recorded_at)
                ));
            }

            if let Some(supersedes) = &entry.supersedes {
                out.push_str(&format!("Supersedes: {}\n\n", sanitize_inline(supersedes)));
            }

            if let Some(context) = &entry.context {
                out.push_str(&format!("**Context:** {}\n\n", sanitize_text(context)));
            }

            if let Some(decision) = &entry.decision {
                out.push_str(&format!("**Decision:** {}\n\n", sanitize_text(decision)));
            }

            if let Some(rationale) = &entry.rationale {
                out.push_str(&format!("**Rationale:** {}\n\n", sanitize_text(rationale)));
            }
            if let Some(assumptions) = &entry.assumptions {
                out.push_str(&format!(
                    "**Assumptions:** {}\n\n",
                    sanitize_text(assumptions)
                ));
            }
            if let Some(risks) = &entry.risks {
                out.push_str(&format!("**Risks:** {}\n\n", sanitize_text(risks)));
            }
            if let Some(reversible) = entry.reversible {
                out.push_str(&format!("**Reversible:** {}\n\n", reversible));
            }

            if !entry.alternatives.is_empty() {
                out.push_str("**Alternatives:**\n");

                for alternative in &entry.alternatives {
                    let name = sanitize_text(&alternative.name);

                    if name.is_empty() || alternative.tradeoffs.trim().is_empty() {
                        continue;
                    }

                    out.push_str(&format!(
                        "- `{}`: {}\n",
                        name,
                        sanitize_text(&alternative.tradeoffs)
                    ));
                }

                out.push('\n');
            }

            if !entry.related.is_empty() {
                let related: Vec<String> =
                    entry.related.iter().map(|r| sanitize_inline(r)).collect();

                out.push_str(&format!("**Related:** {}\n\n", related.join(", ")));
            }

            out.push_str(&format!("**Approval:** {}\n\n", entry.approval.label()));

            match &entry.outcome {
                Some(outcome) => out.push_str(&format!("**Outcome:** {}\n\n", outcome.label())),
                None if entry.needs_human_approval() => {
                    out.push_str("**Status:** awaiting human approval\n\n")
                }
                None => out.push_str("**Status:** open\n\n"),
            }
        }

        let rejected = self
            .terminal_entries()
            .iter()
            .filter(|e| e.outcome.is_some_and(Outcome::is_rejected))
            .count();

        out.push_str("---\n");
        out.push_str(&format!(
            "*{} entries, {} pending approval, {} rejected*\n",
            self.entries.len(),
            self.pending_approvals().len(),
            rejected
        ));

        out
    }
}

pub const MAX_DECISION_LOG_CONTEXT_BYTES: usize = 2048;

impl DecisionLog {
    pub fn format_for_context(&self, max_bytes: usize) -> String {
        let md = self.to_markdown();
        if md.len() <= max_bytes {
            return md;
        }
        let budget = max_bytes.min(MAX_DECISION_LOG_CONTEXT_BYTES);
        let mut out = String::from("# Decision Log (truncated)\n\n");
        let mut used = out.len();
        for line in md.lines() {
            if used + line.len() + 1 > budget {
                break;
            }
            out.push_str(line);
            out.push('\n');
            used += line.len() + 1;
        }
        out
    }
}

fn validate_session_id(session_id: &str) -> Result<()> {
    if session_id.is_empty()
        || session_id.contains('/')
        || session_id.contains('\\')
        || session_id == ".."
        || session_id.contains('\0')
    {
        bail!("invalid session id");
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct DecisionStore {
    dir: PathBuf,
}

impl DecisionStore {
    pub fn global() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow::anyhow!("HOME environment variable is not set"))?;
        Ok(Self {
            dir: home.join(".harness").join("decisions"),
        })
    }

    pub fn in_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn log_path(&self, session_id: &str) -> Result<PathBuf> {
        validate_session_id(session_id)?;
        Ok(self.dir.join(format!("{session_id}.jsonl")))
    }

    pub fn load(&self, session_id: &str) -> Result<DecisionLog> {
        DecisionLog::open(self.log_path(session_id)?)
    }

    pub fn load_if_exists(&self, session_id: &str) -> Result<Option<DecisionLog>> {
        if !self.log_path(session_id)?.exists() {
            return Ok(None);
        }
        Ok(Some(self.load(session_id)?))
    }
}

fn is_ignorable(line: &str) -> bool {
    line.trim().is_empty() || line.starts_with('#') || line.starts_with("//")
}

fn sanitize_inline(value: &str) -> String {
    value
        .trim()
        .replace(['\n', '\r', '\t'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn sanitize_text(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();

    cleaned.trim().to_string()
}

fn sanitize_timestamp(value: &str) -> String {
    let cleaned: String = value.chars().filter(|c| !c.is_control()).collect();

    truncate_chars(cleaned.trim(), 64)
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }

    value.chars().take(max_chars).collect()
}

fn validate_string_field(label: &str, value: &str, max_bytes: usize) -> Result<()> {
    if value.len() > max_bytes {
        bail!("decision field `{label}` exceeds {max_bytes} bytes");
    }

    Ok(())
}

fn timestamp() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "harness-decisions-{name}-{}.jsonl",
            std::process::id()
        ))
    }

    fn sample_entry() -> DecisionEntry {
        DecisionEntry {
            id: "D-1".to_string(),
            recorded_at: Some("1700000000".to_string()),
            context: Some("We need a store.".to_string()),
            decision: Some("Use JSONL.".to_string()),
            rationale: Some("Append-only and easy to inspect.".to_string()),
            alternatives: vec![Alternative {
                name: "SQLite".to_string(),
                tradeoffs: "More setup.".to_string(),
            }],
            supersedes: None,
            related: vec!["tasks".to_string()],
            assumptions: None,
            risks: None,
            reversible: None,
            approval: Approval::Pending,
            outcome: None,
        }
    }

    #[test]
    fn new_rejects_empty_fields() {
        assert!(DecisionEntry::new("  ", "ctx", "dec").is_err());
        assert!(DecisionEntry::new("D-1", "  ", "dec").is_err());
        assert!(DecisionEntry::new("D-1", "ctx", "  ").is_err());
    }

    #[test]
    fn append_round_trips_and_queries() -> Result<()> {
        let path = temp_path("roundtrip");
        let _ = fs::remove_file(&path);
        let mut log = DecisionLog::open(&path)?;

        let mut entry = sample_entry();
        log.append(&entry)?;

        entry.id = "D-2".to_string();
        entry.approval = Approval::Approved;
        entry.outcome = Some(Outcome::Rejected);
        log.append(&entry)?;

        assert_eq!(log.entries().len(), 2);
        assert_eq!(log.pending_approvals().len(), 1);
        assert_eq!(log.terminal_entries().len(), 1);

        let reopened = DecisionLog::open(&path)?;
        assert_eq!(reopened.entries().len(), 2);
        assert_eq!(reopened.entries()[0].id, "D-1");

        let _ = fs::remove_file(&path);
        Ok(())
    }

    #[test]
    fn append_rejects_oversized_field() -> Result<()> {
        let path = temp_path("oversized");
        let _ = fs::remove_file(&path);
        let mut log = DecisionLog::open(&path)?;
        let mut entry = sample_entry();
        entry.decision = Some("x".repeat(MAX_DECISION_FIELD_BYTES + 1));
        assert!(log.append(&entry).is_err());
        let _ = fs::remove_file(&path);
        Ok(())
    }

    #[test]
    fn markdown_empty_log() -> Result<()> {
        let path = temp_path("empty");
        let _ = fs::remove_file(&path);
        let log = DecisionLog::open(&path)?;
        let md = log.to_markdown();
        assert!(md.contains("# Decision Log"));
        assert!(md.contains(EMPTY_LOG_MESSAGE));
        Ok(())
    }

    #[test]
    fn markdown_renders_pending_and_rejected() -> Result<()> {
        let path = temp_path("markdown");
        let _ = fs::remove_file(&path);
        let mut log = DecisionLog::open(&path)?;
        log.append(&sample_entry())?;

        let mut rejected = sample_entry();
        rejected.id = "D-2".to_string();
        rejected.approval = Approval::Approved;
        rejected.outcome = Some(Outcome::Rejected);
        log.append(&rejected)?;

        let md = log.to_markdown();
        assert!(md.contains("**Decision:** Use JSONL."));
        assert!(md.contains("pending `HITL`"));
        assert!(md.contains("**Outcome:** rejected"));
        assert!(md.contains("2 entries, 1 pending approval, 1 rejected"));

        let _ = fs::remove_file(&path);
        Ok(())
    }

    #[test]
    fn open_skips_comments_blanks_and_split_lines() -> Result<()> {
        let path = temp_path("mixed");
        let _ = fs::remove_file(&path);
        let entry = sample_entry();
        let mut file = fs::File::create(&path)?;
        file.write_all(b"# comment\n\n// comment\n")?;
        file.write_all(serde_json::to_string(&entry)?.as_bytes())?;
        file.write_all(b"\n")?;
        drop(file);

        let log = DecisionLog::open(&path)?;
        assert_eq!(log.entries().len(), 1);
        let _ = fs::remove_file(&path);
        Ok(())
    }

    #[test]
    fn duplicate_ids_are_rejected() -> Result<()> {
        let path = temp_path("dup");
        let _ = fs::remove_file(&path);
        let mut log = DecisionLog::open(&path)?;
        log.append(&sample_entry())?;
        assert!(log.append(&sample_entry()).is_err());
        let _ = fs::remove_file(&path);
        Ok(())
    }

    #[test]
    fn new_fields_round_trip_and_render() -> Result<()> {
        let path = temp_path("fields");
        let _ = fs::remove_file(&path);
        let mut entry = sample_entry();
        entry.assumptions = Some("Assumption text".to_string());
        entry.risks = Some("Risk text".to_string());
        entry.reversible = Some(false);
        let mut log = DecisionLog::open(&path)?;
        log.append(&entry)?;
        let reopened = DecisionLog::open(&path)?;
        assert_eq!(
            reopened.entries()[0].assumptions,
            Some("Assumption text".to_string())
        );
        assert_eq!(reopened.entries()[0].risks, Some("Risk text".to_string()));
        assert_eq!(reopened.entries()[0].reversible, Some(false));
        let md = reopened.to_markdown();
        assert!(md.contains("**Assumptions:** Assumption text"));
        assert!(md.contains("**Risks:** Risk text"));
        assert!(md.contains("**Reversible:** false"));
        let _ = fs::remove_file(&path);
        Ok(())
    }

    #[test]
    fn store_loads_per_session_and_rejects_bad_ids() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("harness-decision-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        let store = DecisionStore::in_dir(dir.clone());
        let mut log = store.load("sess-1")?;
        log.append(&sample_entry())?;
        assert_eq!(store.load("sess-1")?.entries().len(), 1);
        assert!(store.load_if_exists("nope")?.is_none());
        assert!(store.log_path("../escape").is_err());
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn format_for_context_truncates_on_line_boundaries() -> Result<()> {
        let path = temp_path("ctx");
        let _ = fs::remove_file(&path);
        let mut log = DecisionLog::open(&path)?;
        for i in 0..10 {
            let mut entry = sample_entry();
            entry.id = format!("D-{i}");
            entry.decision = Some(format!("Decision number {i} with some detail"));
            log.append(&entry)?;
        }
        let ctx = log.format_for_context(300);
        assert!(ctx.len() <= 300 + 64);
        assert!(ctx.contains("# Decision Log"));
        let _ = fs::remove_file(&path);
        Ok(())
    }

    #[test]
    fn non_ascii_truncation_stays_on_char_boundaries() {
        let value = "é".repeat(100);
        let truncated = truncate_chars(&value, 10);
        assert_eq!(truncated.chars().count(), 10);
        assert!(truncated.is_char_boundary(truncated.len()));
        assert_eq!(sanitize_text("café\nsecond"), "café\nsecond");
    }
}
