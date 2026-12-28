#![allow(clippy::unwrap_used, clippy::expect_used)]

pub mod job_log;
pub mod meta;
pub mod registry;

pub use job_log::{
    format_list, job_log_len, kill_job_in, poll_job_log, read_job_log_in, run_job_command,
    DEFAULT_JOB_TIMEOUT_SECS,
};
#[cfg(test)]
pub(crate) use meta::load_meta_in;
pub use meta::{
    jobs_dir, list_jobs_in, list_jobs_raw_in, refresh_job_meta, refresh_job_meta_settled_async,
    JobCommand, JobState, MAX_JOB_TIMEOUT_SECS,
};
pub use registry::JobRegistry;

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use crate::session::unix_now;

    use super::job_log::*;
    use super::meta::*;
    use super::registry::JobRegistry;

    fn unix_micros() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0)
    }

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
            .spawn(
                "trap '' TERM; sleep 30 & wait",
                std::env::temp_dir().as_path(),
                300,
            )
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
                "echo done-job && sleep 0.3",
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

    #[test]
    fn job_state_serde_distinguishes_killed_and_timed_out() {
        let killed_json = match serde_json::to_string(&JobState::Killed) {
            Ok(s) => s,
            Err(e) => panic!("serialize killed: {e}"),
        };
        let timeout_json = match serde_json::to_string(&JobState::TimedOut) {
            Ok(s) => s,
            Err(e) => panic!("serialize timed out: {e}"),
        };
        assert_ne!(killed_json, timeout_json);
        let killed: JobState = match serde_json::from_str(&killed_json) {
            Ok(s) => s,
            Err(e) => panic!("deserialize killed: {e}"),
        };
        let timed_out: JobState = match serde_json::from_str(&timeout_json) {
            Ok(s) => s,
            Err(e) => panic!("deserialize timed out: {e}"),
        };
        assert_eq!(killed, JobState::Killed);
        assert_eq!(timed_out, JobState::TimedOut);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn registry_reconciles_disk_emits_once_and_preserves_external_kill() {
        let dir = tmp_dir("reconcile");
        let mut registry = JobRegistry::with_dir(dir.clone());
        let fast = match registry
            .spawn("echo ok", std::env::temp_dir().as_path(), 30)
            .await
        {
            Ok(s) => s,
            Err(e) => panic!("spawn fast: {e}"),
        };
        let waited = wait_job_in(&dir, fast.id, Duration::from_secs(10)).await;
        assert!(matches!(
            waited,
            Ok(ref m) if m.state == JobState::Done { exit_code: Some(0) }
        ));

        let finished_1 = registry.take_newly_finished();
        assert_eq!(finished_1.len(), 1);
        assert_eq!(finished_1[0].state, JobState::Done { exit_code: Some(0) });
        assert!(!registry.has_running());
        // Second call must emit nothing (at-most-once notification).
        assert!(registry.take_newly_finished().is_empty());

        // External kill must remain JobState::Killed (never clobbered by monitor).
        let slow = match registry
            .spawn("sleep 30", std::env::temp_dir().as_path(), 30)
            .await
        {
            Ok(s) => s,
            Err(e) => panic!("spawn slow: {e}"),
        };
        assert!(kill_job_in(&dir, slow.id).await.is_ok());
        tokio::time::sleep(Duration::from_millis(200)).await;
        let reloaded = load_meta_in(&dir, slow.id);
        assert!(matches!(
            reloaded,
            Some(ref m) if m.state == JobState::Killed
        ));

        registry.cleanup_all();
        std::fs::remove_dir_all(&dir).ok();
    }
}
