#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Per-turn snapshots of the working directory, enabling `/undo` and `/diff`.
//!
//! Every folder worked in gets one private git repository under
//! `~/.harness/snapshots/`, shared by all sessions that work in that folder.
//! Before each turn the working tree is committed there; `/undo` restores the
//! files a turn changed back to the state recorded before the turn, and
//! `/diff` shows what changed since a checkpoint. The project's own git
//! repository is never touched: when the folder is inside a git repository the
//! private store borrows its object store via `objects/info/alternates` (and a
//! separate index file), so already-committed files are not stored again.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::session::unix_now;

static SNAPSHOT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static SNAPSHOT_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();

fn lock_for_store(index_path: &Path) -> Arc<Mutex<()>> {
    let map = SNAPSHOT_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        guard
            .entry(index_path.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

const GIT_CMD_TIMEOUT: Duration = Duration::from_secs(5);
const NON_GIT_MAX_ENTRIES: usize = 2_000;

const SNAPSHOT_VERSION: u64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
}

impl FileStatus {
    pub fn label(&self) -> &'static str {
        match self {
            FileStatus::Added => "A",
            FileStatus::Modified => "M",
            FileStatus::Deleted => "D",
        }
    }

    fn from_git(text: &str) -> Option<Self> {
        let code = text.split('\t').next().unwrap_or("");
        match code.chars().next()? {
            'A' | '?' => Some(FileStatus::Added),
            'M' | 'T' => Some(FileStatus::Modified),
            'D' => Some(FileStatus::Deleted),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileChange {
    pub status: FileStatus,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct Diff {
    pub changes: Vec<FileChange>,
    pub patch: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Checkpoint {
    pub commit: String,
    pub label: String,
    pub time: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
struct CheckpointIndex {
    #[serde(default)]
    version: u64,
    #[serde(default)]
    checkpoints: Vec<Checkpoint>,
    #[serde(default)]
    turn_ends: Vec<String>,
}

#[derive(Debug)]
pub enum RestoreError {
    NoCheckpoints,
    Conflict(Vec<String>),
    GitFailed(String),
}

impl std::fmt::Display for RestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RestoreError::NoCheckpoints => write!(f, "no checkpoints recorded yet"),
            RestoreError::Conflict(paths) => {
                write!(
                    f,
                    "{} changed after the agent edited them; nothing was restored",
                    paths.join(", ")
                )
            }
            RestoreError::GitFailed(msg) => write!(f, "snapshot git failed: {msg}"),
        }
    }
}

impl std::error::Error for RestoreError {}

#[derive(Debug, Clone, Default)]
pub struct RestoreOutcome {
    pub changes: Vec<FileChange>,
    pub overwritten: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SnapshotStore {
    git_dir: PathBuf,
    index_path: PathBuf,
    workdir: PathBuf,
}

impl SnapshotStore {
    pub fn for_workdir(workdir: &Path) -> Option<Self> {
        let resolved = workdir.canonicalize().ok()?;
        if is_perforce_or_large_non_git(&resolved) {
            crate::debug_log::log(
                "snapshots",
                &format!(
                    "skipping shadow-git snapshots for non-git/Perforce workspace {}",
                    resolved.display()
                ),
            );
            return None;
        }
        Self::at(&resolved, &PathBuf::from(std::env::var_os("HOME")?))
    }

    pub fn at(workdir: &Path, home: &Path) -> Option<Self> {
        let resolved = workdir.canonicalize().ok()?;
        if resolved == *home || resolved == Path::new("/") {
            return None;
        }
        let key = stable_folder_key(&resolved);
        let name = resolved
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("root")
            .to_string();
        let base = home.join(".harness").join("snapshots");
        let dir = base.join(format!("{name}-{key}"));
        let git_dir = dir.join("git");
        let index_path = dir.join("checkpoints.json");
        Some(Self {
            git_dir,
            index_path,
            workdir: resolved,
        })
    }

    pub fn checkpoints(&self) -> Vec<Checkpoint> {
        let lock = lock_for_store(&self.index_path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.load_index().checkpoints
    }

    fn load_index(&self) -> CheckpointIndex {
        match fs::read(&self.index_path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(_) => CheckpointIndex::default(),
        }
    }

    fn save_index(&self, index: &CheckpointIndex) {
        if let Some(parent) = self.index_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let index = CheckpointIndex {
            version: SNAPSHOT_VERSION,
            ..index.clone()
        };
        if let Ok(json) = serde_json::to_string_pretty(&index) {
            let seq = SNAPSHOT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = self
                .index_path
                .with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
            if fs::write(&tmp, json).is_ok() && fs::rename(&tmp, &self.index_path).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    fn git_bytes(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        let build = |args: &[&str]| {
            let mut cmd = Command::new("git");
            cmd.env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_OBJECT_DIRECTORY")
                .env_remove("GIT_COMMON_DIR")
                .env_remove("GIT_CONFIG_GLOBAL")
                .env_remove("GIT_CONFIG_SYSTEM")
                .env_remove("GIT_CONFIG_COUNT")
                .env_remove("GIT_LFS_PATH");
            cmd.arg("-C")
                .arg(&self.workdir)
                .arg("--git-dir")
                .arg(&self.git_dir)
                .args(args);
            cmd
        };
        run_git_bytes_with_retry(&build, args, GIT_CMD_TIMEOUT)
    }

    fn git(&self, args: &[&str]) -> Result<String, String> {
        self.git_bytes(args)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }

    fn ensure_repo(&self) -> Result<(), String> {
        if self.git_dir.join("HEAD").exists() {
            self.link_project_objects()?;
            return Ok(());
        }
        fs::create_dir_all(&self.git_dir)
            .map_err(|e| format!("failed to create {}: {e}", self.git_dir.display()))?;
        self.git(&["init", "-q"])?;
        self.git(&["config", "core.bare", "false"])?;
        self.git(&["config", "core.worktree", &self.workdir_path_string()])?;
        self.git(&["config", "commit.gpgsign", "false"])?;
        self.link_project_objects()?;
        Ok(())
    }

    fn workdir_path_string(&self) -> String {
        self.workdir.to_string_lossy().into_owned()
    }

    /// Borrow the project's object store when the folder lives inside a git
    /// repository, so already-committed files are not duplicated. A private
    /// index file keeps the project's own index untouched.
    fn link_project_objects(&self) -> Result<(), String> {
        let probe = Command::new("git")
            .arg("-C")
            .arg(&self.workdir)
            .args(["rev-parse", "--git-common-dir"])
            .output();
        let Ok(probe) = probe else { return Ok(()) };
        if !probe.status.success() {
            return Ok(());
        }
        let common = PathBuf::from(String::from_utf8_lossy(&probe.stdout).trim());
        let common = if common.is_absolute() {
            common
        } else {
            self.workdir.join(common)
        };
        let objects = common.join("objects");
        if !objects.is_dir() {
            return Ok(());
        }
        let info = self.git_dir.join("objects").join("info");
        let _ = fs::create_dir_all(&info);
        let alternates = info.join("alternates");
        let target = format!("{}\n", objects.display());
        let current = fs::read_to_string(&alternates).unwrap_or_default();
        if current != target {
            let _ = fs::write(&alternates, target);
        }
        let _ = self.git(&["config", "core.splitIndex", "true"]);
        let _ = self.git(&[
            "config",
            "index.snapshot",
            &self.git_dir.join("index").display().to_string(),
        ]);
        Ok(())
    }

    fn git_in_workdir(&self, args: &[&str]) -> Result<String, String> {
        let build = |args: &[&str]| {
            let mut cmd = Command::new("git");
            cmd.env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .arg("-C")
                .arg(&self.workdir)
                .arg("--git-dir")
                .arg(&self.git_dir)
                .args(args);
            cmd
        };
        run_git_with_retry(&build, args, GIT_CMD_TIMEOUT)
    }

    fn commit_all(&self, message: &str) -> Result<String, String> {
        self.ensure_repo()?;
        self.git_in_workdir(&["add", "--all", "--", "."])?;
        let tree = self.git(&["write-tree"])?.trim().to_string();
        let commit = self.git(&[
            "-c",
            "user.name=harness",
            "-c",
            "user.email=harness@localhost",
            "commit-tree",
            &tree,
            "-m",
            message,
        ])?;
        Ok(commit.trim().to_string())
    }

    fn current_commit(&self) -> Result<String, String> {
        self.commit_all("harness: current state")
    }

    /// Commit the working tree before a turn starts. Returns the checkpoint to
    /// record for this turn.
    pub fn checkpoint_turn(&self, label: &str) -> Option<()> {
        let lock = lock_for_store(&self.index_path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let label: String = label.chars().take(200).collect();
        match self.commit_all(&format!("before: {label}")) {
            Ok(commit) => {
                let checkpoint = Checkpoint {
                    commit,
                    label,
                    time: unix_now(),
                };
                let mut index = self.load_index();
                // Keep checkpoints and turn_ends strictly aligned if a prior turn
                // never completed cleanly.
                if index.checkpoints.len() > index.turn_ends.len() {
                    index.checkpoints.truncate(index.turn_ends.len());
                }
                index.checkpoints.push(checkpoint);
                self.save_index(&index);
                Some(())
            }
            Err(e) => {
                crate::debug_log::log("snapshots", &format!("checkpoint failed: {e}"));
                None
            }
        }
    }

    /// Record the end of the most recent turn so `/undo` can attribute its edits.
    /// Returns false when no open checkpoint exists or the commit fails.
    pub fn finish_turn(&self) -> bool {
        let lock = lock_for_store(&self.index_path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut index = self.load_index();
        if index.turn_ends.len() >= index.checkpoints.len() {
            return false;
        }
        let commit = match self.current_commit() {
            Ok(commit) => commit,
            Err(_) => {
                // Drop the unmatched open checkpoint so index stays aligned.
                index.checkpoints.truncate(index.turn_ends.len());
                self.save_index(&index);
                return false;
            }
        };
        index.turn_ends.push(commit);
        self.save_index(&index);
        true
    }

    /// Unified diff between a checkpoint commit and the current files.
    pub fn diff_since(&self, commit: &str, path: Option<&str>) -> Result<Diff, RestoreError> {
        let lock = lock_for_store(&self.index_path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.current_commit().map_err(RestoreError::GitFailed)?;
        let mut status_args = vec!["diff", "--name-status", "--no-renames", commit, &now, "--"];
        if let Some(path) = path {
            status_args.push(path);
        }
        let status_out = self.git(&status_args).map_err(RestoreError::GitFailed)?;
        let changes = parse_name_status(&status_out);

        let mut patch_args = vec![
            "diff",
            "--no-renames",
            "--no-color",
            "--no-ext-diff",
            "--unified=3",
            commit,
            &now,
        ];
        if let Some(path) = path {
            patch_args.push("--");
            patch_args.push(path);
        }
        let patch = self.git(&patch_args).map_err(RestoreError::GitFailed)?;
        const MAX_PATCH_CHARS: usize = 400_000;
        let (patch, truncated) = if patch.chars().count() > MAX_PATCH_CHARS {
            let cut: String = patch.chars().take(MAX_PATCH_CHARS).collect();
            (cut, true)
        } else {
            (patch, false)
        };
        Ok(Diff {
            changes,
            patch,
            truncated,
        })
    }

    /// Restore the files to the state before the last N turns (all-or-nothing).
    ///
    /// Checks every owned file against the latest turn-end commit BEFORE writing
    /// or deleting any file on disk. Any mismatch (modification, post-turn
    /// deletion, or post-turn re-creation) aborts the entire restore with
    /// `RestoreError::Conflict` leaving the working tree completely untouched.
    pub fn undo_last_turns(&self, n: usize) -> Result<RestoreOutcome, RestoreError> {
        let lock = lock_for_store(&self.index_path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut index = self.load_index();
        if index.checkpoints.is_empty() {
            return Err(RestoreError::NoCheckpoints);
        }
        let completed = index.checkpoints.len().min(index.turn_ends.len());
        if completed == 0 {
            return Err(RestoreError::GitFailed(
                "missing end-of-turn snapshot".to_string(),
            ));
        }
        let n = n.min(completed);
        let keep = completed - n;

        let mut owned: Vec<(String, FileStatus)> = Vec::new();
        for i in keep..completed {
            let turn = &index.checkpoints[i];
            let Some(end_commit) = index.turn_ends.get(i) else {
                return Err(RestoreError::GitFailed(
                    "missing end-of-turn snapshot".to_string(),
                ));
            };
            let out = self
                .git(&[
                    "diff",
                    "--name-status",
                    "--no-renames",
                    "-z",
                    &turn.commit,
                    end_commit,
                ])
                .map_err(RestoreError::GitFailed)?;
            owned.extend(
                parse_name_status(&out)
                    .into_iter()
                    .map(|c| (c.path, c.status)),
            );
        }

        let base_commit = index.checkpoints[keep].commit.clone();
        let latest_end_commit = index.turn_ends[completed - 1].clone();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut plan: Vec<(String, Option<Vec<u8>>)> = Vec::new();
        let mut overwritten: Vec<String> = Vec::new();

        // Phase 1: check every owned file for post-turn user edits/deletions/recreations.
        for (path, _status) in &owned {
            if !seen.insert(path.clone()) {
                continue;
            }
            let current = self.read_workdir_file(path);
            let end_bytes = self.file_blob_of_commit(&latest_end_commit, path);
            if current != end_bytes {
                overwritten.push(path.clone());
                continue;
            }
            let before = self.file_blob_of_commit(&base_commit, path);
            plan.push((path.clone(), before));
        }

        if !overwritten.is_empty() {
            return Err(RestoreError::Conflict(overwritten));
        }

        // Phase 2: conflict-free -> apply all restores atomically per file.
        let mut changes: Vec<FileChange> = Vec::new();
        for (path, before) in plan {
            match before {
                Some(bytes) => {
                    self.write_workdir_file(&path, Some(&bytes));
                    changes.push(FileChange {
                        status: FileStatus::Modified,
                        path,
                    });
                }
                None => {
                    let _ = fs::remove_file(self.workdir.join(&path));
                    changes.push(FileChange {
                        status: FileStatus::Deleted,
                        path,
                    });
                }
            }
        }

        index.checkpoints.truncate(keep);
        index.turn_ends.truncate(keep);
        self.save_index(&index);

        Ok(RestoreOutcome {
            changes,
            overwritten: Vec::new(),
        })
    }

    fn file_blob_of_commit(&self, commit: &str, path: &str) -> Option<Vec<u8>> {
        self.git_bytes(&["show", &format!("{commit}:{path}")]).ok()
    }

    fn read_workdir_file(&self, path: &str) -> Option<Vec<u8>> {
        fs::read(self.workdir.join(path)).ok()
    }

    fn write_workdir_file(&self, path: &str, bytes: Option<&Vec<u8>>) {
        let full = self.workdir.join(path);
        match bytes {
            Some(bytes) => {
                if let Some(parent) = full.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::write(&full, bytes);
            }
            None => {
                let _ = fs::remove_file(&full);
            }
        }
    }
}

fn parse_name_status(out: &str) -> Vec<FileChange> {
    let mut changes = Vec::new();
    let mut pending: Option<FileStatus> = None;
    for token in out.split(['\t', '\0', '\n']) {
        if token.is_empty() {
            continue;
        }
        if pending.is_none() {
            pending = FileStatus::from_git(token);
            continue;
        }
        changes.push(FileChange {
            status: pending.unwrap(),
            path: token.to_string(),
        });
        pending = None;
    }
    changes
}

fn run_git_bytes_with_retry(
    build: &dyn Fn(&[&str]) -> Command,
    args: &[&str],
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    match run_git_bytes_with_timeout(build(args), timeout) {
        Err(first) => {
            crate::debug_log::log(
                "snapshots",
                &format!("git command failed: {first}; retrying"),
            );
            run_git_bytes_with_timeout(build(args), timeout)
                .map_err(|second| format!("{first}; retry failed: {second}"))
        }
        result => result,
    }
}

fn run_git_with_retry(
    build: &dyn Fn(&[&str]) -> Command,
    args: &[&str],
    timeout: Duration,
) -> Result<String, String> {
    run_git_bytes_with_retry(build, args, timeout)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn run_git_bytes_with_timeout(mut cmd: Command, timeout: Duration) -> Result<Vec<u8>, String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn git: {e}"))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(format!(
                        "snapshot git command timed out after {}s",
                        timeout.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => break Err(format!("failed waiting on git: {e}")),
        }
    };

    let stdout_bytes = out_handle.join().unwrap_or_default();
    let stderr_bytes = err_handle.join().unwrap_or_default();
    let status = status?;
    if status.success() {
        Ok(stdout_bytes)
    } else {
        Err(String::from_utf8_lossy(&stderr_bytes).trim().to_string())
    }
}

fn is_perforce_or_large_non_git(workdir: &Path) -> bool {
    let mut has_p4_marker = false;
    for ancestor in workdir.ancestors() {
        if ancestor.join(".git").exists() {
            return false;
        }
        if ancestor.join(".p4config").exists() || ancestor.join(".p4ignore").exists() {
            has_p4_marker = true;
        }
    }
    if has_p4_marker
        || std::env::var_os("P4CLIENT").is_some()
        || std::env::var_os("P4PORT").is_some()
    {
        return true;
    }
    let mut queue = std::collections::VecDeque::new();
    queue.push_back(workdir.to_path_buf());
    let mut count = 0usize;
    while let Some(dir) = queue.pop_front() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            count += 1;
            if count > NON_GIT_MAX_ENTRIES {
                return true;
            }
            if let Ok(ft) = entry.file_type() {
                if ft.is_dir() {
                    queue.push_back(entry.path());
                }
            }
        }
    }
    false
}

fn stable_folder_key(resolved: &Path) -> String {
    use std::hash::{DefaultHasher, Hasher};
    let mut hasher = DefaultHasher::new();
    hasher.write(resolved.to_string_lossy().as_bytes());
    format!("{:016x}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn tmp_root(tag: &str) -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "harness-snap-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("proj")).unwrap();
        fs::create_dir_all(dir.join("home")).unwrap();
        dir
    }

    #[test]
    fn checkpoints_and_undo_restore_files() {
        let tmp = tmp_root("undo");
        let workdir = tmp.join("proj");
        let home = tmp.join("home");
        fs::write(workdir.join("a.txt"), "v1\n").unwrap();

        let store = SnapshotStore::at(&workdir, &home).unwrap();
        let turn1 = store.checkpoint_turn("turn 1");
        assert!(turn1.is_some());
        fs::write(workdir.join("a.txt"), "v2\n").unwrap();
        fs::write(workdir.join("b.txt"), "new\n").unwrap();
        assert!(store.finish_turn());

        let outcome = store.undo_last_turns(1);
        let outcome = outcome.unwrap();
        assert_eq!(fs::read_to_string(workdir.join("a.txt")).unwrap(), "v1\n");
        assert!(!workdir.join("b.txt").exists());
        assert!(outcome.changes.iter().any(|c| c.path == "a.txt"));
        assert!(store.checkpoints().is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn undo_refuses_when_user_edited_after_turn() {
        let tmp = tmp_root("conflict");
        let workdir = tmp.join("proj");
        let home = tmp.join("home");
        fs::write(workdir.join("a.txt"), "v1\n").unwrap();

        let store = SnapshotStore::at(&workdir, &home).unwrap();
        store.checkpoint_turn("turn 1");
        fs::write(workdir.join("a.txt"), "v2\n").unwrap();
        assert!(store.finish_turn());
        fs::write(workdir.join("a.txt"), "user edit\n").unwrap();

        let outcome = store.undo_last_turns(1);
        match outcome {
            Err(RestoreError::Conflict(paths)) => assert_eq!(paths, vec!["a.txt".to_string()]),
            other => panic!("expected conflict, got {other:?}"),
        }
        assert_eq!(
            fs::read_to_string(workdir.join("a.txt")).unwrap(),
            "user edit\n"
        );
        assert!(!store.checkpoints().is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn diff_since_reports_changes() {
        let tmp = tmp_root("diff");
        let workdir = tmp.join("proj");
        let home = tmp.join("home");
        fs::write(workdir.join("a.txt"), "v1\n").unwrap();

        let store = SnapshotStore::at(&workdir, &home).unwrap();
        store.checkpoint_turn("turn");
        fs::write(workdir.join("a.txt"), "v2\n").unwrap();

        let checkpoint = store.checkpoints().last().cloned().expect("checkpoint");
        let diff = store
            .diff_since(&checkpoint.commit, None)
            .unwrap_or_else(|err| panic!("diff_since failed: {err}"));
        assert!(diff.changes.iter().any(|c| c.path == "a.txt"));
        assert!(diff.patch.contains("v2"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_name_status_handles_tabs() {
        let out = "M\tsrc/main.rs\nA\tsrc/new.rs\n";
        let changes = parse_name_status(out);
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].path, "src/main.rs");
        assert_eq!(changes[0].status, FileStatus::Modified);
        assert_eq!(changes[1].status, FileStatus::Added);
    }

    #[test]
    fn skips_perforce_workspace_without_git() {
        let tmp = tmp_root("p4");
        let workdir = tmp.join("proj");
        let _ = fs::write(workdir.join(".p4config"), "P4CLIENT=my_ws\n");
        assert!(is_perforce_or_large_non_git(&workdir));
        assert!(SnapshotStore::for_workdir(&workdir).is_none());

        // If a .git directory is also present, git snapshots remain allowed.
        let _ = fs::create_dir_all(workdir.join(".git"));
        assert!(!is_perforce_or_large_non_git(&workdir));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn undo_is_all_or_nothing_detects_post_turn_deletions_and_multi_turn_edits() {
        let tmp = tmp_root("all_or_nothing");
        let workdir = tmp.join("proj");
        let home = tmp.join("home");
        if let Err(e) = fs::write(workdir.join("a.txt"), "a1\n") {
            panic!("write a1: {e}");
        }
        if let Err(e) = fs::write(workdir.join("b.txt"), "b1\n") {
            panic!("write b1: {e}");
        }

        let store = match SnapshotStore::at(&workdir, &home) {
            Some(s) => s,
            None => panic!("store"),
        };

        // Turn 1 modifies a.txt and b.txt
        assert!(store.checkpoint_turn("turn 1").is_some());
        let _ = fs::write(workdir.join("a.txt"), "a2\n");
        let _ = fs::write(workdir.join("b.txt"), "b2\n");
        assert!(store.finish_turn());

        // Turn 2 modifies a.txt again
        assert!(store.checkpoint_turn("turn 2").is_some());
        let _ = fs::write(workdir.join("a.txt"), "a3\n");
        assert!(store.finish_turn());

        // User deletes b.txt after turn 2 -> multi-turn undo(2) must detect conflict on b.txt
        // AND must NOT partially restore a.txt!
        let _ = fs::remove_file(workdir.join("b.txt"));
        let res = store.undo_last_turns(2);
        match res {
            Err(RestoreError::Conflict(paths)) => {
                assert!(paths.contains(&"b.txt".to_string()), "got {paths:?}");
            }
            other => panic!("expected Conflict on deleted b.txt, got {other:?}"),
        }
        assert_eq!(
            fs::read_to_string(workdir.join("a.txt")).ok().as_deref(),
            Some("a3\n"),
            "a.txt must remain untouched when undo aborts due to conflict on b.txt"
        );

        // Restore b.txt to end-of-turn-2 state -> now undo(2) must cleanly restore both to turn 1 base!
        let _ = fs::write(workdir.join("b.txt"), "b2\n");
        let ok = store.undo_last_turns(2);
        assert!(ok.is_ok(), "clean multi-turn undo failed: {ok:?}");
        assert_eq!(
            fs::read_to_string(workdir.join("a.txt")).ok().as_deref(),
            Some("a1\n")
        );
        assert_eq!(
            fs::read_to_string(workdir.join("b.txt")).ok().as_deref(),
            Some("b1\n")
        );

        // Stray finish_turn without checkpoint must return false without desyncing index.
        assert!(!store.finish_turn());
        let _ = fs::remove_dir_all(&tmp);
    }
}
