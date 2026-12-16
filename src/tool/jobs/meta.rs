use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::session::unix_now;

use crate::tool::spill_log_dir;

pub const MAX_JOB_TIMEOUT_SECS: u64 = 86_400;

pub const HARNESS_JOBS_DIR_ENV: &str = "HARNESS_JOBS_DIR";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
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
    let tmp = path.with_extension("json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(meta) {
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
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

pub fn refresh_job_meta(dir: &Path, mut meta: JobMeta) -> JobMeta {
    if meta.state.is_running() && !pid_alive(meta.pid) {
        meta.state = JobState::Done { exit_code: None };
        meta.finished_at = Some(unix_now());
        write_meta_atomic_in(dir, &meta);
    }
    meta
}

pub fn refresh_job_meta_settled(dir: &Path, meta: JobMeta) -> JobMeta {
    let start = std::time::Instant::now();
    loop {
        let current = load_meta_in(dir, meta.id).unwrap_or(meta.clone());
        if !current.state.is_running() {
            return current;
        }
        if !pid_alive(current.pid) && start.elapsed() > Duration::from_millis(500) {
            let mut updated = current.clone();
            updated.state = JobState::Done { exit_code: None };
            updated.finished_at = Some(unix_now());
            write_meta_atomic_in(dir, &updated);
            return updated;
        }
        if start.elapsed() > Duration::from_secs(5) {
            return current;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn list_jobs() -> Vec<JobMeta> {
    list_jobs_in(&jobs_dir())
}

pub fn list_jobs_in(dir: &Path) -> Vec<JobMeta> {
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
        .map(|meta| refresh_job_meta(dir, meta))
        .collect();
    jobs.sort_by_key(|j| j.id);
    jobs
}
