use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::session::unix_now;

use crate::tool::spill_log_dir;

pub const MAX_JOB_TIMEOUT_SECS: u64 = 86_400;

pub const HARNESS_JOBS_DIR_ENV: &str = "HARNESS_JOBS_DIR";

static META_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum JobState {
    Running { pid: u32 },
    Done { exit_code: Option<i32> },
    TimedOut,
    Killed,
}

impl JobState {
    pub fn is_running(&self) -> bool {
        matches!(self, JobState::Running { .. })
    }

    pub fn label(&self) -> String {
        match self {
            JobState::Running { pid } => format!("running (pid {pid})"),
            JobState::Done {
                exit_code: Some(code),
            } => format!("done (exit {code})"),
            JobState::Done { exit_code: None } => "done (signal)".to_string(),
            JobState::TimedOut => "timed out".to_string(),
            JobState::Killed => "killed".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobMeta {
    pub id: u64,
    pub pid: u32,
    pub state: JobState,
    pub command: String,
    pub started_at: u64,
    pub finished_at: Option<u64>,
    pub timeout_secs: u64,
    pub log_path: String,
    pub timeout: bool,
}

#[derive(Debug, Clone)]
pub struct SpawnedJob {
    pub id: u64,
    pub pid: u32,
    pub log_path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobCommand<'a> {
    List,
    Log { id: u64, tail: usize },
    Wait { id: u64, timeout_secs: u64 },
    Kill { id: u64 },
    Parse { raw: &'a str },
}

pub fn jobs_dir() -> PathBuf {
    std::env::var_os(HARNESS_JOBS_DIR_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| spill_log_dir().join("jobs"))
}

fn meta_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("job-{id}.json"))
}

pub(crate) fn write_meta_atomic_in(dir: &Path, meta: &JobMeta) {
    let path = meta_path(dir, meta.id);
    let seq = META_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        "job-{}.json.tmp.{}.{seq}",
        meta.id,
        std::process::id()
    ));
    if let Ok(json) = serde_json::to_string_pretty(meta) {
        if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

pub(crate) fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

pub(crate) fn load_meta_in(dir: &Path, id: u64) -> Option<JobMeta> {
    let raw = std::fs::read(meta_path(dir, id)).ok()?;
    serde_json::from_slice(&raw).ok()
}

pub fn refresh_job_meta(dir: &Path, meta: JobMeta) -> JobMeta {
    // Always consult disk first so a terminal state already persisted by the
    // monitor task or `kill_job_in` is never clobbered by a stale caller snapshot.
    let mut current = load_meta_in(dir, meta.id).unwrap_or(meta);
    if current.state.is_running() && !pid_alive(current.pid) {
        // Re-check disk after observing `!pid_alive` in case the monitor task
        // wrote `Done { exit_code: Some(0) }` or `Killed` concurrently.
        if let Some(reloaded) = load_meta_in(dir, current.id) {
            if !reloaded.state.is_running() {
                return reloaded;
            }
        }
        current.state = JobState::Done { exit_code: None };
        current.finished_at = Some(unix_now());
        write_meta_atomic_in(dir, &current);
    }
    current
}

pub async fn refresh_job_meta_settled_async(
    dir: &Path,
    meta: JobMeta,
    deadline: tokio::time::Instant,
) -> JobMeta {
    let settle_start = tokio::time::Instant::now();
    loop {
        let current = load_meta_in(dir, meta.id).unwrap_or_else(|| meta.clone());
        if !current.state.is_running() {
            return current;
        }
        let now = tokio::time::Instant::now();
        if !pid_alive(current.pid) {
            if settle_start.elapsed() > Duration::from_millis(500) {
                if let Some(reloaded) = load_meta_in(dir, current.id) {
                    if !reloaded.state.is_running() {
                        return reloaded;
                    }
                }
                let mut updated = current;
                updated.state = JobState::Done { exit_code: None };
                updated.finished_at = Some(unix_now());
                write_meta_atomic_in(dir, &updated);
                return updated;
            }
            if now >= deadline {
                // Caller deadline expired before the settle grace completed;
                // return the freshest disk snapshot without clobbering a
                // monitor task that may still be writing the exit code.
                return load_meta_in(dir, current.id).unwrap_or(current);
            }
            let sleep_until = deadline.min(now + Duration::from_millis(50));
            tokio::time::sleep_until(sleep_until).await;
            continue;
        }
        return current;
    }
}

pub fn list_jobs() -> Vec<JobMeta> {
    list_jobs_in(&jobs_dir())
}

/// Read job metadata files on disk without mutating running entries, allowing
/// async callers to run `refresh_job_meta_settled_async` without racing the
/// background monitor's exit-code persistence.
pub fn list_jobs_raw_in(dir: &Path) -> Vec<JobMeta> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut jobs: Vec<JobMeta> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|name| {
            let stem = name.strip_prefix("job-")?.strip_suffix(".json")?;
            stem.parse::<u64>().ok()
        })
        .filter_map(|id| load_meta_in(dir, id))
        .collect();
    jobs.sort_by_key(|j| j.id);
    jobs
}

pub fn list_jobs_in(dir: &Path) -> Vec<JobMeta> {
    list_jobs_raw_in(dir)
        .into_iter()
        .map(|meta| refresh_job_meta(dir, meta))
        .collect()
}
