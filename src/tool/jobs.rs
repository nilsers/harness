use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use super::spill_log_dir;

pub const MAX_JOB_TIMEOUT_SECS: u64 = 86_400;
pub const DEFAULT_JOB_TIMEOUT_SECS: u64 = 3_600;
use crate::session::unix_now;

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

fn write_meta_atomic_in(dir: &Path, meta: &JobMeta) {
    let path = meta_path(dir, meta.id);
    let tmp = path.with_extension("json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(meta) {
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn pid_alive(pid: u32) -> bool {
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

fn load_meta_in(dir: &Path, id: u64) -> Option<JobMeta> {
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

pub(crate) fn list_jobs_in(dir: &Path) -> Vec<JobMeta> {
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

pub fn poll_job_log(command: &str) -> Option<u64> {
    match parse_job_command(command.trim())? {
        JobCommand::Log { id, .. } => Some(id),
        _ => None,
    }
}

pub(crate) fn job_log_len(id: u64) -> Option<u64> {
    let meta = load_meta_in(&jobs_dir(), id)?;
    std::fs::metadata(&meta.log_path).ok().map(|m| m.len())
}

fn log_path_of_in(dir: &Path, id: u64) -> Option<PathBuf> {
    let meta = load_meta_in(dir, id)?;
    let path = PathBuf::from(&meta.log_path);
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

fn tail_bytes(path: &Path, tail: usize) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let want = (tail as u64).min(len) as usize;
    let mut buf = vec![0u8; want];
    use std::io::{Read, Seek, SeekFrom};
    if len > want as u64 && file.seek(SeekFrom::End(-(want as i64))).is_err() {
        return None;
    }
    if file.read_exact(&mut buf).is_err() {
        return None;
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if len > want as u64 {
        if let Some(nl) = text.find('\n') {
            text = text[nl + 1..].to_string();
        }
        text = format!("... [showing last {want} bytes] ...\n{text}");
    }
    Some(text)
}

async fn kill_group(pid: u32) {
    #[cfg(unix)]
    {
        let group = Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        if !group.is_ok_and(|s| s.success()) {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

pub(crate) async fn kill_job_in(dir: &Path, id: u64) -> Result<(), String> {
    let Some(meta) = load_meta_in(dir, id) else {
        return Err(format!("job {id} not found"));
    };
    if !meta.state.is_running() {
        return Err(format!("job {id} is not running ({})", meta.state.label()));
    }
    kill_group(meta.pid).await;
    let mut updated = meta;
    updated.state = JobState::Killed;
    updated.finished_at = Some(unix_now());
    write_meta_atomic_in(dir, &updated);
    Ok(())
}

pub async fn kill_job(id: u64) -> Result<(), String> {
    kill_job_in(&jobs_dir(), id).await
}

async fn wait_job_in(dir: &Path, id: u64, timeout: Duration) -> Result<JobMeta, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    let meta = load_meta_in(dir, id).ok_or_else(|| format!("job {id} not found"))?;
    let mut settled = refresh_job_meta_settled(dir, meta);
    while settled.state.is_running() {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(settled);
        }
        let next = deadline.min(now + Duration::from_millis(250));
        tokio::time::sleep(next - now).await;
        settled = refresh_job_meta_settled(dir, settled);
    }
    Ok(settled)
}

pub(crate) fn format_list(jobs: &[JobMeta]) -> String {
    if jobs.is_empty() {
        return "No background jobs.".to_string();
    }
    let mut out = String::new();
    for job in jobs {
        out.push_str(&format!(
            "job {} [{}]: {}\n",
            job.id,
            job.state.label(),
            job.command.lines().next().unwrap_or("")
        ));
    }
    out.trim_end().to_string()
}

pub async fn run_job_command(cmd: JobCommand<'_>) -> String {
    match cmd {
        JobCommand::List => format_list(&list_jobs()),
        JobCommand::Log { id, tail } => read_job_log_in(&jobs_dir(), id, tail).await,
        JobCommand::Wait { id, timeout_secs } => {
            wait_and_report_in(&jobs_dir(), id, timeout_secs).await
        }
        JobCommand::Kill { id } => match kill_job(id).await {
            Ok(()) => format!("job {id} killed."),
            Err(err) => format!("Error: {err}"),
        },
        JobCommand::Parse { raw } => match parse_job_command(raw) {
            Some(JobCommand::List) => format_list(&list_jobs()),
            Some(JobCommand::Log { id, tail }) => read_job_log_in(&jobs_dir(), id, tail).await,
            Some(JobCommand::Wait { id, timeout_secs }) => {
                wait_and_report_in(&jobs_dir(), id, timeout_secs).await
            }
            Some(JobCommand::Kill { id }) => match kill_job(id).await {
                Ok(()) => format!("job {id} killed."),
                Err(err) => format!("Error: {err}"),
            },
            Some(JobCommand::Parse { .. }) | None => {
                "Usage: harness jobs list | log <id> [--tail N] | wait <id> [--timeout N] | kill <id>"
                    .to_string()
            }
        },
    }
}

async fn read_job_log_in(dir: &Path, id: u64, tail: usize) -> String {
    match log_path_of_in(dir, id) {
        Some(path) => match tail_bytes(&path, tail) {
            Some(text) if !text.trim().is_empty() => format!("--- job {id} output ---\n{text}"),
            Some(_) => format!("job {id} has no output yet."),
            None => format!("job {id} log not found at {}", path.display()),
        },
        None => format!("job {id} not found"),
    }
}

async fn wait_and_report_in(dir: &Path, id: u64, timeout_secs: u64) -> String {
    let timeout = Duration::from_secs(timeout_secs.clamp(1, super::MAX_TIMEOUT_SECS));
    match wait_job_in(dir, id, timeout).await {
        Ok(meta) => {
            let label = meta.state.label();
            match tail_bytes(&PathBuf::from(&meta.log_path), 8192) {
                Some(text) if !text.trim().is_empty() => {
                    format!("job {id}: {label}\n--- last output ---\n{text}")
                }
                _ => format!("job {id}: {label}"),
            }
        }
        Err(err) => format!("Error: {err}"),
    }
}

fn parse_tail(tokens: &[String]) -> Result<usize, String> {
    let mut tail = 4096usize;
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "--tail" {
            let value = tokens
                .get(i + 1)
                .ok_or_else(|| "--tail requires a value".to_string())?;
            tail = value
                .parse::<usize>()
                .map_err(|_| format!("invalid --tail value '{value}'"))?;
            i += 2;
        } else {
            return Err(format!("unexpected argument '{}'", tokens[i]));
        }
    }
    Ok(tail.clamp(1, 1024 * 1024))
}

pub fn parse_job_command(raw: &str) -> Option<JobCommand<'static>> {
    let trimmed = raw.trim();
    if trimmed.contains([';', '|', '&', '>', '<', '`', '\n']) || trimmed.contains("$(") {
        return None;
    }
    let mut tokens = trimmed.split_whitespace();
    let bin = tokens.next()?;
    if bin != "harness" && !bin.ends_with("/harness") {
        return None;
    }
    if tokens.next()? != "jobs" {
        return None;
    }
    match tokens.next()? {
        "list" => Some(JobCommand::List),
        "log" => {
            let id = tokens.next()?.parse::<u64>().ok()?;
            let tail = parse_tail(&tokens.map(str::to_string).collect::<Vec<_>>()).ok()?;
            Some(JobCommand::Log { id, tail })
        }
        "wait" => {
            let id = tokens.next()?.parse::<u64>().ok()?;
            let mut timeout_secs = DEFAULT_JOB_TIMEOUT_SECS;
            let rest: Vec<String> = tokens.map(str::to_string).collect();
            let mut i = 0;
            while i < rest.len() {
                if rest[i] == "--timeout" {
                    timeout_secs = rest
                        .get(i + 1)?
                        .parse::<u64>()
                        .ok()?
                        .clamp(1, super::MAX_TIMEOUT_SECS);
                    i += 2;
                } else {
                    return None;
                }
            }
            Some(JobCommand::Wait { id, timeout_secs })
        }
        "kill" => {
            let id = tokens.next()?.parse::<u64>().ok()?;
            Some(JobCommand::Kill { id })
        }
        _ => None,
    }
}

static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
fn unix_micros() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

pub struct JobRegistry {
    dir: PathBuf,
    jobs: Vec<JobMeta>,
}

impl Default for JobRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl JobRegistry {
    pub fn new() -> Self {
        Self::with_dir(jobs_dir())
    }

    pub fn with_dir(dir: PathBuf) -> Self {
        Self {
            dir,
            jobs: Vec::new(),
        }
    }

    pub fn jobs_dir(&self) -> PathBuf {
        self.dir.clone()
    }

    fn next_id(&self) -> u64 {
        NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub async fn wait_all(&self, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        let ids: Vec<u64> = self
            .jobs
            .iter()
            .filter(|j| j.state.is_running())
            .map(|j| j.id)
            .collect();
        for id in ids {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let _ = wait_job_in(&self.dir, id, remaining).await;
        }
    }

    pub fn running_count(&self) -> usize {
        self.jobs.iter().filter(|j| j.state.is_running()).count()
    }

    pub fn has_running(&self) -> bool {
        self.running_count() > 0
    }

    pub fn active(&self) -> impl Iterator<Item = &JobMeta> {
        self.jobs.iter().filter(|j| j.state.is_running())
    }

    pub async fn spawn(
        &mut self,
        command: &str,
        workdir: &Path,
        timeout_secs: u64,
    ) -> anyhow::Result<SpawnedJob> {
        let dir = self.dir.clone();
        std::fs::create_dir_all(&dir)?;
        let id = self.next_id();
        let log_path = dir.join(format!("job-{id}.log"));
        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .await?;
        let std_file = file.into_std().await;
        let stderr_file = std_file.try_clone()?;

        let mut cmd = Command::new("bash");
        cmd.args(["-c", command])
            .current_dir(workdir)
            .env("HARNESS", "1")
            .env(HARNESS_JOBS_DIR_ENV, &dir)
            .stdin(Stdio::null())
            .stdout(Stdio::from(std_file))
            .stderr(Stdio::from(stderr_file))
            .kill_on_drop(true);
        super::subprocess::configure_sandboxed_command(&mut cmd);

        let child = cmd.spawn()?;
        let pid = child.id().unwrap_or(0);
        let meta = JobMeta {
            id,
            pid,
            state: JobState::Running { pid },
            command: command.to_string(),
            started_at: unix_now(),
            finished_at: None,
            timeout_secs,
            log_path: log_path.display().to_string(),
            timeout: false,
        };
        write_meta_atomic_in(&dir, &meta);

        let mut owned = child;
        let meta_for_task = meta.clone();
        tokio::spawn(async move {
            let outcome =
                tokio::time::timeout(Duration::from_secs(timeout_secs), owned.wait()).await;
            let state = match outcome {
                Ok(Ok(status)) => JobState::Done {
                    exit_code: status.code(),
                },
                Ok(Err(_)) => JobState::Done { exit_code: None },
                Err(_) => {
                    let _ = Command::new("kill")
                        .args(["-KILL", &format!("-{}", meta_for_task.pid)])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .await;
                    JobState::TimedOut
                }
            };
            let mut updated = meta_for_task;
            updated.state = state;
            updated.finished_at = Some(unix_now());
            write_meta_atomic_in(&dir, &updated);
        });

        self.jobs.push(meta);
        Ok(SpawnedJob { id, pid, log_path })
    }

    pub fn cleanup_all(&mut self) {
        for meta in &self.jobs {
            if meta.state.is_running() && pid_alive(meta.pid) {
                #[cfg(unix)]
                {
                    let group = std::process::Command::new("kill")
                        .args(["-KILL", &format!("-{}", meta.pid)])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    if !group.is_ok_and(|s| s.success()) {
                        let _ = std::process::Command::new("kill")
                            .args(["-KILL", &meta.pid.to_string()])
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = meta;
                }
            }
        }
        self.jobs.clear();
    }
}

impl Drop for JobRegistry {
    fn drop(&mut self) {
        self.cleanup_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_jobs_subcommands() {
        assert!(matches!(
            parse_job_command("harness jobs list"),
            Some(JobCommand::List)
        ));
        assert!(matches!(
            parse_job_command("harness jobs log 3 --tail 100"),
            Some(JobCommand::Log { id: 3, tail: 100 })
        ));
        assert!(matches!(
            parse_job_command("harness jobs wait 7 --timeout 90"),
            Some(JobCommand::Wait {
                id: 7,
                timeout_secs: 90
            })
        ));
        assert!(matches!(
            parse_job_command("harness jobs kill 2"),
            Some(JobCommand::Kill { id: 2 })
        ));
        assert!(parse_job_command("harness jobs kill 2 && rm -rf /").is_none());
        assert!(parse_job_command("git status").is_none());
        assert!(parse_job_command("harness jobs mutate 1").is_none());
        assert!(parse_job_command("harness jobs wait 1 --timeout").is_none());
    }

    #[test]
    fn job_state_labels() {
        assert!(JobState::Running { pid: 42 }.is_running());
        assert!(!JobState::Done { exit_code: Some(0) }.is_running());
        assert!(!JobState::TimedOut.is_running());
        assert!(!JobState::Killed.is_running());
        assert_eq!(
            JobState::Done { exit_code: Some(0) }.label(),
            "done (exit 0)"
        );
        assert_eq!(JobState::TimedOut.label(), "timed out");
    }

    #[test]
    fn format_list_reports_empty() {
        assert_eq!(format_list(&[]), "No background jobs.");
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-jobs-{tag}-{}", unix_micros()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn list_reads_registry_dir() {
        let dir = tmp_dir("list");
        let meta = JobMeta {
            id: 1,
            pid: std::process::id(),
            state: JobState::Running {
                pid: std::process::id(),
            },
            command: "sleep 1".to_string(),
            started_at: unix_now(),
            finished_at: None,
            timeout_secs: 30,
            log_path: dir.join("job-1.log").display().to_string(),
            timeout: false,
        };
        write_meta_atomic_in(&dir, &meta);

        let jobs = list_jobs_in(&dir);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, 1);
        assert!(jobs[0].state.is_running());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_writes_meta_and_kill_stops_group() {
        let dir = tmp_dir("spawn");
        let mut registry = JobRegistry::with_dir(dir.clone());
        let spawned = registry
            .spawn("sleep 30 & wait", std::env::temp_dir().as_path(), 300)
            .await
            .unwrap();
        assert!(spawned.pid > 0);
        assert!(registry.has_running());

        let jobs = list_jobs_in(&dir);
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].state.is_running());

        let killed = tokio::time::timeout(Duration::from_secs(5), kill_job_in(&dir, spawned.id))
            .await
            .unwrap();
        assert!(killed.is_ok(), "{killed:?}");

        let refreshed = load_meta_in(&dir, spawned.id).expect("meta");
        assert!(!refreshed.state.is_running(), "{:?}", refreshed.state);

        registry.cleanup_all();
        assert!(!registry.has_running());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wait_returns_when_job_exits() {
        let dir = tmp_dir("wait");
        let mut registry = JobRegistry::with_dir(dir.clone());
        let spawned = registry
            .spawn(
                "echo done-job && sleep 0.05",
                std::env::temp_dir().as_path(),
                30,
            )
            .await
            .unwrap();

        let waited = tokio::time::timeout(
            Duration::from_secs(10),
            wait_job_in(&dir, spawned.id, Duration::from_secs(10)),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!waited.state.is_running());
        assert_eq!(waited.state, JobState::Done { exit_code: Some(0) });
        assert!(log_path_of_in(&dir, spawned.id).is_some());

        registry.cleanup_all();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn log_reads_tail_from_job_log() {
        let dir = tmp_dir("log");
        let mut registry = JobRegistry::with_dir(dir.clone());
        let spawned = registry
            .spawn("echo hello-from-job", std::env::temp_dir().as_path(), 30)
            .await
            .unwrap();

        let out = tokio::time::timeout(
            Duration::from_secs(10),
            wait_job_in(&dir, spawned.id, Duration::from_secs(10)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(out.state, JobState::Done { exit_code: Some(0) });

        let path = log_path_of_in(&dir, spawned.id).unwrap();
        let text = tail_bytes(&path, 4096).unwrap();
        assert!(text.contains("hello-from-job"), "got: {text}");

        registry.cleanup_all();
        std::fs::remove_dir_all(&dir).ok();
    }
}
