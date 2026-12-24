use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::process::Command;

use crate::session::unix_now;

use super::job_log::wait_job_in;
use super::meta::{
    jobs_dir, pid_alive, write_meta_atomic_in, JobMeta, JobState, SpawnedJob, HARNESS_JOBS_DIR_ENV,
};

static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);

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
