use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::process::Command;

use crate::session::unix_now;

use super::job_log::wait_job_in;
use super::meta::{
    jobs_dir, load_meta_in, pid_alive, refresh_job_meta, write_meta_atomic_in, JobMeta, JobState,
    SpawnedJob, HARNESS_JOBS_DIR_ENV,
};

static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);

pub struct JobRegistry {
    dir: PathBuf,
    jobs: Vec<JobMeta>,
    notified_finished: HashSet<u64>,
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
            notified_finished: HashSet::new(),
        }
    }

    pub fn jobs_dir(&self) -> PathBuf {
        self.dir.clone()
    }

    fn next_id(&self) -> u64 {
        let max_on_disk = std::fs::read_dir(&self.dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter_map(|name| {
                name.strip_prefix("job-")?
                    .strip_suffix(".json")?
                    .parse::<u64>()
                    .ok()
            })
            .max()
            .unwrap_or(0);
        loop {
            let cur = NEXT_JOB_ID.load(Ordering::Relaxed);
            let candidate = cur.max(max_on_disk.saturating_add(1));
            if NEXT_JOB_ID
                .compare_exchange_weak(
                    cur,
                    candidate.saturating_add(1),
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                return candidate;
            }
        }
    }

    /// Reconcile in-memory job states from disk so finished/killed/timed-out
    /// jobs transition out of `Running` accurately.
    pub fn reconcile_from_disk(&mut self) {
        let dir = self.dir.clone();
        for job in &mut self.jobs {
            if job.state.is_running() {
                *job = refresh_job_meta(&dir, job.clone());
            } else if let Some(on_disk) = load_meta_in(&dir, job.id) {
                if !on_disk.state.is_running() {
                    *job = on_disk;
                }
            }
        }
    }

    /// Reconcile from disk and return every finished job that has not yet been
    /// emitted as `JobFinished`. Each job is returned at most once.
    pub fn take_newly_finished(&mut self) -> Vec<JobMeta> {
        self.reconcile_from_disk();
        let mut newly = Vec::new();
        for job in &self.jobs {
            if !job.state.is_running() && self.notified_finished.insert(job.id) {
                newly.push(job.clone());
            }
        }
        newly.sort_by_key(|j| j.id);
        newly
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

    pub(crate) fn all(&self) -> impl Iterator<Item = &JobMeta> {
        self.jobs.iter()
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
        crate::tool::subprocess::configure_sandboxed_command(&mut cmd);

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
            let outcome = if timeout_secs == u64::MAX {
                Ok(owned.wait().await)
            } else {
                tokio::time::timeout(Duration::from_secs(timeout_secs), owned.wait()).await
            };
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
                    let _ = owned.wait().await;
                    JobState::TimedOut
                }
            };
            // Preserve `Killed` written by `kill_job_in` instead of overwriting
            // it with `Done { exit_code: None }` after SIGKILL.
            if let Some(existing) = load_meta_in(&dir, meta_for_task.id) {
                if matches!(existing.state, JobState::Killed) {
                    return;
                }
            }
            let mut updated = meta_for_task;
            updated.state = state;
            updated.finished_at = Some(unix_now());
            write_meta_atomic_in(&dir, &updated);
        });

        self.jobs.push(meta);
        Ok(SpawnedJob { id, pid, log_path })
    }

    pub fn adopt_running(
        &mut self,
        pid: u32,
        command: &str,
        _workdir: &Path,
        log_path: PathBuf,
        timeout_secs: u64,
    ) -> SpawnedJob {
        let dir = self.dir.clone();
        let _ = std::fs::create_dir_all(&dir);
        let id = self.next_id();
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
        self.jobs.push(meta);
        SpawnedJob { id, pid, log_path }
    }

    pub fn cleanup_all(&mut self) {
        self.reconcile_from_disk();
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
        self.notified_finished.clear();
    }
}

impl Drop for JobRegistry {
    fn drop(&mut self) {
        self.cleanup_all();
    }
}
