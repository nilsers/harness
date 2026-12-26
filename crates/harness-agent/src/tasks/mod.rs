#[cfg(test)]
mod proptest;
#[cfg(test)]
mod tests;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::tool::{floor_char_boundary, TaskAction, TasksArgs};

pub const MAX_TASKS: usize = 32;
pub const MAX_TASK_TITLE_BYTES: usize = 200;
pub const MAX_TASK_NOTE_BYTES: usize = 200;

pub fn task_context_budget_bytes(context_window: u64) -> usize {
    if context_window == 0 {
        return 1024;
    }
    ((context_window.saturating_mul(4).saturating_mul(5)) / 100).clamp(256, 2048) as usize
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    InProgress,
    Done,
    Skipped,
    Failed,
}

impl TaskStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Skipped | Self::Failed)
    }

    pub fn checkbox(self) -> char {
        match self {
            Self::Pending => ' ',
            Self::InProgress => '~',
            Self::Done => 'x',
            Self::Skipped => '-',
            Self::Failed => '!',
        }
    }

    fn from_checkbox(c: char) -> Option<Self> {
        match c {
            ' ' => Some(Self::Pending),
            '~' | '/' => Some(Self::InProgress),
            'x' | 'X' => Some(Self::Done),
            '-' => Some(Self::Skipped),
            '!' => Some(Self::Failed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskItem {
    pub id: usize,
    pub title: String,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskActionOutcome {
    Mutated { cleared: bool },
    ReadOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskList {
    pub items: Vec<TaskItem>,
    pub next_id: usize,
}

impl Default for TaskList {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            next_id: 1,
        }
    }
}

impl TaskList {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn total(&self) -> usize {
        self.items.len()
    }

    pub fn done_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.status == TaskStatus::Done)
            .count()
    }

    pub fn skipped_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.status == TaskStatus::Skipped)
            .count()
    }

    pub fn failed_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.status == TaskStatus::Failed)
            .count()
    }

    pub fn in_progress_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.status == TaskStatus::InProgress)
            .count()
    }

    pub fn pending_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.status == TaskStatus::Pending)
            .count()
    }

    pub fn terminal_count(&self) -> usize {
        self.items.iter().filter(|i| i.status.is_terminal()).count()
    }

    pub fn remaining_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| !i.status.is_terminal())
            .count()
    }

    pub fn current_item(&self) -> Option<&TaskItem> {
        self.items
            .iter()
            .find(|i| i.status == TaskStatus::InProgress)
            .or_else(|| self.items.iter().find(|i| i.status == TaskStatus::Pending))
    }

    pub fn current_label(&self) -> Option<String> {
        let item = self.current_item()?;
        let marker = match item.status {
            TaskStatus::InProgress => "▶",
            TaskStatus::Pending => "○",
            TaskStatus::Done => "✓",
            TaskStatus::Skipped => "⊘",
            TaskStatus::Failed => "✗",
        };
        Some(format!("{marker} #{} {}", item.id, item.title))
    }

    pub fn apply_action(
        &mut self,
        args: TasksArgs,
    ) -> std::result::Result<TaskActionOutcome, String> {
        match args.action {
            TaskAction::Plan => {
                let steps = args
                    .steps
                    .ok_or_else(|| "`plan` requires a non-empty `steps` array".to_string())?;
                if steps.is_empty() {
                    return Err(
                        "`plan` requires at least one step; use `clear` to empty the list"
                            .to_string(),
                    );
                }
                if steps.len() > MAX_TASKS {
                    return Err(format!(
                        "`plan` exceeds maximum of {MAX_TASKS} tasks (got {})",
                        steps.len()
                    ));
                }
                let mut parsed = Vec::with_capacity(steps.len());
                for (idx, raw) in steps.into_iter().enumerate() {
                    let title = sanitize_field(&raw, MAX_TASK_TITLE_BYTES)
                        .ok_or_else(|| format!("step {} has a blank title", idx + 1))?;
                    parsed.push(TaskItem {
                        id: idx + 1,
                        title,
                        status: TaskStatus::Pending,
                        note: None,
                    });
                }
                self.items = parsed;
                self.next_id = self.items.len() + 1;
                Ok(TaskActionOutcome::Mutated { cleared: false })
            }
            TaskAction::Add => {
                let steps = args
                    .steps
                    .ok_or_else(|| "`add` requires a non-empty `steps` array".to_string())?;
                if steps.is_empty() {
                    return Err("`add` requires at least one step".to_string());
                }
                if self.items.len().saturating_add(steps.len()) > MAX_TASKS {
                    return Err(format!(
                        "`add` would exceed maximum of {MAX_TASKS} tasks (current: {}, adding: {})",
                        self.items.len(),
                        steps.len()
                    ));
                }
                let mut next_id = self.next_id.max(
                    self.items
                        .iter()
                        .map(|i| i.id)
                        .max()
                        .unwrap_or(0)
                        .saturating_add(1),
                );
                let mut added = Vec::with_capacity(steps.len());
                for (idx, raw) in steps.into_iter().enumerate() {
                    let title = sanitize_field(&raw, MAX_TASK_TITLE_BYTES)
                        .ok_or_else(|| format!("added step {} has a blank title", idx + 1))?;
                    added.push(TaskItem {
                        id: next_id,
                        title,
                        status: TaskStatus::Pending,
                        note: None,
                    });
                    next_id = next_id.saturating_add(1);
                }
                self.items.extend(added);
                self.next_id = next_id;
                Ok(TaskActionOutcome::Mutated { cleared: false })
            }
            TaskAction::Start => {
                let id = args.id.ok_or_else(|| "`start` requires `id`".to_string())?;
                let idx = self.find_index(id)?;
                self.items[idx].status = TaskStatus::InProgress;
                Ok(TaskActionOutcome::Mutated { cleared: false })
            }
            TaskAction::Done => {
                let id = args.id.ok_or_else(|| "`done` requires `id`".to_string())?;
                let (idx, next_idx) = self.validate_transition_pair(id, args.next_id)?;
                self.items[idx].status = TaskStatus::Done;
                if let Some(note) = args
                    .note
                    .as_deref()
                    .and_then(|n| sanitize_field(n, MAX_TASK_NOTE_BYTES))
                {
                    self.items[idx].note = Some(note);
                }
                if let Some(nidx) = next_idx {
                    self.items[nidx].status = TaskStatus::InProgress;
                }
                Ok(TaskActionOutcome::Mutated { cleared: false })
            }
            TaskAction::Skip => {
                let id = args.id.ok_or_else(|| "`skip` requires `id`".to_string())?;
                let (idx, next_idx) = self.validate_transition_pair(id, args.next_id)?;
                let note = args
                    .note
                    .as_deref()
                    .and_then(|n| sanitize_field(n, MAX_TASK_NOTE_BYTES));
                self.items[idx].status = TaskStatus::Skipped;
                if note.is_some() {
                    self.items[idx].note = note;
                }
                if let Some(nidx) = next_idx {
                    self.items[nidx].status = TaskStatus::InProgress;
                }
                Ok(TaskActionOutcome::Mutated { cleared: false })
            }
            TaskAction::Fail => {
                let id = args.id.ok_or_else(|| "`fail` requires `id`".to_string())?;
                let idx = self.find_index(id)?;
                let note = args
                    .note
                    .as_deref()
                    .and_then(|n| sanitize_field(n, MAX_TASK_NOTE_BYTES));
                self.items[idx].status = TaskStatus::Failed;
                if note.is_some() {
                    self.items[idx].note = note;
                }
                Ok(TaskActionOutcome::Mutated { cleared: false })
            }
            TaskAction::List => Ok(TaskActionOutcome::ReadOnly),
            TaskAction::Clear => {
                self.items.clear();
                self.next_id = 1;
                Ok(TaskActionOutcome::Mutated { cleared: true })
            }
        }
    }

    fn find_index(&self, id: usize) -> std::result::Result<usize, String> {
        self.items
            .iter()
            .position(|item| item.id == id)
            .ok_or_else(|| format!("task #{id} not found"))
    }

    fn validate_transition_pair(
        &self,
        id: usize,
        next_id: Option<usize>,
    ) -> std::result::Result<(usize, Option<usize>), String> {
        let idx = self.find_index(id)?;
        let next_idx = match next_id {
            Some(nid) if nid == id => {
                return Err(format!(
                    "`next_id` (#{nid}) cannot be the same as `id` (#{id})"
                ));
            }
            Some(nid) => {
                let nidx = self.find_index(nid)?;
                if self.items[nidx].status.is_terminal() {
                    return Err(format!(
                        "`next_id` (#{nid}) is already terminal ({:?})",
                        self.items[nidx].status
                    ));
                }
                Some(nidx)
            }
            None => None,
        };
        Ok((idx, next_idx))
    }

    pub fn format_ack(&self, context_window_pct: Option<u8>) -> String {
        let mut out = if self.items.is_empty() {
            "Tasks cleared (0 tasks).".to_string()
        } else {
            let done = self.done_count();
            let total = self.total();
            let active = self.in_progress_count();
            let pending = self.pending_count();
            let remaining = self.remaining_count();
            let summary = match self.current_label() {
                Some(label) => format!("{label} · {remaining} left"),
                None => "✓ all done".to_string(),
            };
            format!("Tasks ({done}/{total} done, {active} active, {pending} pending): {summary}")
        };
        if let Some(pct) = context_window_pct {
            out.push_str(&format!(
                "\n[context {pct}% of window used — complete the active task before adding/reorganizing steps]"
            ));
        }
        out
    }

    pub fn format_list(&self, max_bytes: usize) -> String {
        if max_bytes == 0 {
            return String::new();
        }
        let mut out = if self.items.is_empty() {
            "Tasks: (empty)".to_string()
        } else {
            let mut buf = format!(
                "Tasks ({}/{} done, {} left):\n",
                self.done_count(),
                self.total(),
                self.remaining_count()
            );
            for (idx, item) in self.items.iter().enumerate() {
                let line = format_item_line(item);
                let remaining_after = self.items.len().saturating_sub(idx + 1);
                let suffix = if remaining_after > 0 {
                    format!("… (+{remaining_after} more)\n")
                } else {
                    String::new()
                };
                if buf.len() + line.len() + 1 > max_bytes {
                    if remaining_after > 0 && buf.len() + suffix.len() <= max_bytes {
                        buf.push_str(&suffix);
                    }
                    break;
                }
                buf.push_str(&line);
                buf.push('\n');
            }
            buf.trim_end_matches('\n').to_string()
        };
        if out.len() > max_bytes {
            let end = floor_char_boundary(&out, max_bytes);
            out.truncate(end);
        }
        out
    }

    pub fn format_for_context(&self, max_bytes: usize) -> String {
        if self.items.is_empty() || max_bytes == 0 {
            return String::new();
        }
        let mut out = format!(
            "# Active Task List ({}/{} done, {} left)\n",
            self.done_count(),
            self.total(),
            self.remaining_count()
        );
        let done = self.done_count();
        let skipped = self.skipped_count();
        let failed = self.failed_count();
        if done > 0 || skipped > 0 || failed > 0 {
            let mut parts = Vec::new();
            if done > 0 {
                parts.push(format!("{done} done"));
            }
            if skipped > 0 {
                parts.push(format!("{skipped} skipped"));
            }
            if failed > 0 {
                parts.push(format!("{failed} failed"));
            }
            let summary = format!("Completed: {}\n", parts.join(", "));
            if out.len() + summary.len() <= max_bytes {
                out.push_str(&summary);
            }
        }

        let remaining_items: Vec<&TaskItem> = self
            .items
            .iter()
            .filter(|i| i.status == TaskStatus::InProgress)
            .chain(
                self.items
                    .iter()
                    .filter(|i| i.status == TaskStatus::Pending),
            )
            .collect();

        for (idx, item) in remaining_items.iter().enumerate() {
            let marker = match item.status {
                TaskStatus::InProgress => "▶",
                TaskStatus::Pending => "○",
                _ => "·",
            };
            let line = format!("{marker} #{} {}\n", item.id, item.title);
            let left_after = remaining_items.len().saturating_sub(idx + 1);
            let more_line = format!("… (+{} more pending)\n", left_after + 1);
            if out.len() + line.len() > max_bytes {
                if out.len() + more_line.len() <= max_bytes {
                    out.push_str(&more_line);
                }
                break;
            }
            out.push_str(&line);
        }

        if out.len() > max_bytes {
            let end = floor_char_boundary(&out, max_bytes);
            out.truncate(end);
        }
        out
    }

    pub fn to_markdown(&self, session_id: Option<&str>) -> String {
        let mut out = match session_id {
            Some(id) if !id.is_empty() => format!("# Tasks (session: {id})\n"),
            _ => "# Tasks\n".to_string(),
        };
        if self.items.is_empty() {
            return out;
        }
        out.push('\n');
        for item in &self.items {
            out.push_str(&format_item_line(item));
            out.push('\n');
        }
        out
    }

    pub fn from_markdown(input: &str) -> Result<Self> {
        let mut items = Vec::new();
        let mut used_ids = HashSet::new();
        let mut pending_renumber = Vec::new();
        let mut max_id = 0usize;

        for (line_no, raw_line) in input.lines().enumerate() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some(after_bullet) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
            else {
                return Err(anyhow!(
                    "Invalid task markdown at line {}: expected heading or '- [ ]' item",
                    line_no + 1
                ));
            };
            let rest = after_bullet
                .strip_prefix('[')
                .ok_or_else(|| anyhow!("Invalid checkbox at line {}", line_no + 1))?;
            let mut chars = rest.chars();
            let status_char = chars
                .next()
                .ok_or_else(|| anyhow!("Empty checkbox at line {}", line_no + 1))?;
            if chars.next() != Some(']') {
                return Err(anyhow!("Unclosed checkbox at line {}", line_no + 1));
            }
            let status = TaskStatus::from_checkbox(status_char).ok_or_else(|| {
                anyhow!(
                    "Unknown task status '[{status_char}]' at line {}",
                    line_no + 1
                )
            })?;
            let body = chars.as_str().trim();
            if body.is_empty() {
                return Err(anyhow!("Empty task title at line {}", line_no + 1));
            }

            let (parsed_id, without_id) = parse_leading_id(body);
            let (raw_title, raw_note) = split_trailing_note(without_id);
            let title = sanitize_field(raw_title, MAX_TASK_TITLE_BYTES)
                .ok_or_else(|| anyhow!("Blank task title at line {}", line_no + 1))?;
            let note = raw_note.and_then(|n| sanitize_field(n, MAX_TASK_NOTE_BYTES));

            let needs_id = match parsed_id {
                Some(id) if id > 0 && !used_ids.contains(&id) => {
                    used_ids.insert(id);
                    max_id = max_id.max(id);
                    false
                }
                _ => true,
            };

            let item_idx = items.len();
            items.push(TaskItem {
                id: parsed_id.unwrap_or(0),
                title,
                status,
                note,
            });
            if needs_id {
                pending_renumber.push(item_idx);
            }
        }

        let mut next_id = max_id.saturating_add(1);
        for idx in pending_renumber {
            while used_ids.contains(&next_id) || next_id == 0 {
                next_id = next_id.saturating_add(1);
            }
            items[idx].id = next_id;
            used_ids.insert(next_id);
            next_id = next_id.saturating_add(1);
        }

        let final_max = items.iter().map(|i| i.id).max().unwrap_or(0);
        Ok(Self {
            items,
            next_id: final_max.saturating_add(1),
        })
    }
}

fn format_item_line(item: &TaskItem) -> String {
    match &item.note {
        Some(note) if !note.is_empty() => format!(
            "- [{}] #{} {} (note: {})",
            item.status.checkbox(),
            item.id,
            item.title,
            note
        ),
        _ => format!("- [{}] #{} {}", item.status.checkbox(), item.id, item.title),
    }
}

fn sanitize_field(raw: &str, max_bytes: usize) -> Option<String> {
    let collapsed = raw.replace(['\r', '\n'], " ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() <= max_bytes {
        return Some(trimmed.to_string());
    }
    let end = floor_char_boundary(trimmed, max_bytes);
    let sliced = trimmed[..end].trim_end();
    if sliced.is_empty() {
        None
    } else {
        Some(sliced.to_string())
    }
}

fn parse_leading_id(body: &str) -> (Option<usize>, &str) {
    let Some(after_hash) = body.strip_prefix('#') else {
        return (None, body);
    };
    let digits_len = after_hash
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digits_len == 0 {
        return (None, body);
    }
    let after_digits = &after_hash[digits_len..];
    if !after_digits.is_empty() && !after_digits.starts_with(char::is_whitespace) {
        return (None, body);
    }
    match after_hash[..digits_len].parse::<usize>() {
        Ok(id) => (Some(id), after_digits.trim_start()),
        Err(_) => (None, body),
    }
}

fn split_trailing_note(s: &str) -> (&str, Option<&str>) {
    let Some(without_paren) = s.strip_suffix(')') else {
        return (s, None);
    };
    let Some(idx) = without_paren.rfind(" (note: ") else {
        return (s, None);
    };
    let title = &without_paren[..idx];
    let note = &without_paren[idx + " (note: ".len()..];
    if title.trim().is_empty() {
        return (s, None);
    }
    (title, Some(note))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStamp {
    pub modified: Option<SystemTime>,
    pub len: u64,
    pub content_hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedTaskList {
    pub list: TaskList,
    pub stamp: FileStamp,
}

#[derive(Debug, Clone)]
pub struct TaskStore {
    dir: PathBuf,
}

impl TaskStore {
    pub fn global() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME environment variable is not set"))?;
        Ok(Self {
            dir: home.join(".harness").join("tasks"),
        })
    }

    pub fn in_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn task_path(&self, session_id: &str) -> Result<PathBuf> {
        validate_session_id(session_id)?;
        Ok(self.dir.join(format!("{session_id}.md")))
    }

    pub fn load_if_exists(&self, session_id: &str) -> Result<Option<LoadedTaskList>> {
        let path = self.task_path(session_id)?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("Failed to read task file {}", path.display()))
            }
        };
        let meta = fs::metadata(&path)
            .with_context(|| format!("Failed to stat task file {}", path.display()))?;
        let raw = String::from_utf8(bytes.clone())
            .with_context(|| format!("Task file {} is not valid UTF-8", path.display()))?;
        let list = TaskList::from_markdown(&raw)
            .with_context(|| format!("Failed to parse task file {}", path.display()))?;
        Ok(Some(LoadedTaskList {
            list,
            stamp: compute_stamp(&meta, &bytes),
        }))
    }

    pub fn save_checked(
        &self,
        session_id: &str,
        list: &TaskList,
        expected_stamp: Option<&FileStamp>,
    ) -> Result<FileStamp> {
        let path = self.task_path(session_id)?;
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("Failed to create task dir {}", self.dir.display()))?;
        let _lock = TaskFileLock::acquire(&path)?;
        verify_expected_stamp(&path, expected_stamp)?;

        let markdown = list.to_markdown(Some(session_id));
        let seq = TASK_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path = self
            .dir
            .join(format!("{session_id}.md.tmp.{}.{seq}", std::process::id()));
        fs::write(&tmp_path, markdown.as_bytes())
            .with_context(|| format!("Failed to write temp task file {}", tmp_path.display()))?;
        if let Err(err) = fs::rename(&tmp_path, &path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err)
                .with_context(|| format!("Failed to commit task file {}", path.display()));
        }
        let meta = fs::metadata(&path)
            .with_context(|| format!("Failed to stat saved task file {}", path.display()))?;
        Ok(compute_stamp(&meta, markdown.as_bytes()))
    }

    pub fn delete_checked(
        &self,
        session_id: &str,
        expected_stamp: Option<&FileStamp>,
    ) -> Result<()> {
        let path = self.task_path(session_id)?;
        if !self.dir.exists() && expected_stamp.is_none() {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("Failed to create task dir {}", self.dir.display()))?;
        let _lock = TaskFileLock::acquire(&path)?;
        verify_expected_stamp(&path, expected_stamp)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => {
                Err(err).with_context(|| format!("Failed to delete task file {}", path.display()))
            }
        }
    }

    pub fn delete(&self, session_id: &str) -> Result<()> {
        let path = self.task_path(session_id)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => {
                Err(err).with_context(|| format!("Failed to delete task file {}", path.display()))
            }
        }
    }
}

static TASK_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TASK_PROCESS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct TaskFileLock {
    _in_proc: std::sync::MutexGuard<'static, ()>,
    lock_path: PathBuf,
}

impl TaskFileLock {
    fn acquire(task_path: &Path) -> Result<Self> {
        let in_proc = TASK_PROCESS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let lock_path = task_path.with_extension("md.lock");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(_) => {
                    return Ok(Self {
                        _in_proc: in_proc,
                        lock_path,
                    });
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                    if let Ok(meta) = fs::metadata(&lock_path) {
                        if let Ok(modified) = meta.modified() {
                            if modified.elapsed().unwrap_or_default()
                                > std::time::Duration::from_secs(30)
                            {
                                let _ = fs::remove_file(&lock_path);
                                continue;
                            }
                        }
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(anyhow!(
                            "Timed out waiting for task file lock {}",
                            lock_path.display()
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("Failed to acquire task file lock {}", lock_path.display())
                    });
                }
            }
        }
    }
}

impl Drop for TaskFileLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock_path);
    }
}

fn verify_expected_stamp(path: &Path, expected_stamp: Option<&FileStamp>) -> Result<()> {
    if let Some(current_stamp) = read_stamp_if_exists(path)? {
        match expected_stamp {
            None => {
                return Err(anyhow!(
                    "Task file {} was created externally; reload before saving",
                    path.display()
                ));
            }
            Some(expected) if expected != &current_stamp => {
                return Err(anyhow!(
                    "Task file {} was modified externally; reload before saving",
                    path.display()
                ));
            }
            Some(_) => {}
        }
    } else if expected_stamp.is_some() {
        return Err(anyhow!(
            "Task file {} was removed externally; reload before saving",
            path.display()
        ));
    }
    Ok(())
}

fn validate_session_id(session_id: &str) -> Result<()> {
    if session_id.is_empty()
        || session_id == "."
        || session_id.contains('/')
        || session_id.contains('\\')
        || session_id.contains("..")
        || session_id.contains('\0')
    {
        return Err(anyhow!("Invalid session id for task store: '{session_id}'"));
    }
    Ok(())
}

fn read_stamp_if_exists(path: &Path) -> Result<Option<FileStamp>> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("Failed to read task file {}", path.display()))
        }
    };
    let meta = fs::metadata(path)
        .with_context(|| format!("Failed to stat task file {}", path.display()))?;
    Ok(Some(compute_stamp(&meta, &bytes)))
}

fn compute_stamp(meta: &fs::Metadata, bytes: &[u8]) -> FileStamp {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
        content_hash: hasher.finish(),
    }
}
