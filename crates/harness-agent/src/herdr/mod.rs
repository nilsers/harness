#![allow(clippy::unwrap_used, clippy::expect_used)]

mod reporter;
mod resume;

pub use reporter::HerdrReporter;
pub use resume::{
    build_resume_argv, format_approval_message, is_valid_resume_argv, HerdrEnv,
    HerdrResumeDefaults, HerdrSessionInfo, HerdrSnapshot, HerdrState, ResumeContext,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ExecutionMode;
    use crate::config::{Config, ReasoningEffort};
    use crate::herdr::reporter::SeqGenerator;
    use crate::herdr::resume::{MAX_MESSAGE_CHARS, MAX_RESUME_BYTES};
    use crate::tool::ToolRoute;
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn env_detection_requires_herdr_env_1_and_all_vars() {
        let mut vars: HashMap<&str, &str> = HashMap::new();
        assert!(HerdrEnv::from_lookup(|k| vars.get(k).map(OsString::from)).is_none());

        vars.insert("HERDR_ENV", "1");
        vars.insert("HERDR_PANE_ID", "pane-1");
        vars.insert("HERDR_BIN_PATH", "/usr/local/bin/herdr");
        assert!(HerdrEnv::from_lookup(|k| vars.get(k).map(OsString::from)).is_none());

        vars.insert("HERDR_SOCKET_PATH", "/tmp/herdr.sock");
        let parsed = HerdrEnv::from_lookup(|k| vars.get(k).map(OsString::from)).unwrap();
        assert_eq!(parsed.pane_id, "pane-1");
        assert_eq!(parsed.bin_path, PathBuf::from("/usr/local/bin/herdr"));

        vars.insert("HERDR_ENV", "0");
        assert!(HerdrEnv::from_lookup(|k| vars.get(k).map(OsString::from)).is_none());

        vars.insert("HERDR_ENV", "1");
        vars.insert("HERDR_PANE_ID", "   ");
        assert!(HerdrEnv::from_lookup(|k| vars.get(k).map(OsString::from)).is_none());
    }

    #[test]
    fn resume_argv_validation_enforces_herdr_rules() {
        assert!(is_valid_resume_argv(&[
            "harness".to_string(),
            "--resume".to_string(),
            "1234-abcd".to_string(),
        ]));
        assert!(!is_valid_resume_argv(&[]));
        assert!(!is_valid_resume_argv(&["/usr/bin/harness".to_string()]));
        assert!(!is_valid_resume_argv(&[
            "harness".to_string(),
            "it's".to_string(),
        ]));
        assert!(!is_valid_resume_argv(&[
            "harness".to_string(),
            "line1\nline2".to_string(),
        ]));
        assert!(!is_valid_resume_argv(&vec!["harness".to_string(); 65]));
        assert!(!is_valid_resume_argv(&[
            "harness".to_string(),
            "x".repeat(MAX_RESUME_BYTES),
        ]));
    }

    #[test]
    fn build_resume_argv_includes_options_and_excludes_secrets() {
        let cfg = Config {
            mlx: true,
            api_key: Some("sk-secret-123".to_string()),
            base_url: Some("http://127.0.0.1:9999/v1".to_string()),
            model: Some("qwen-coder".to_string()),
            reasoning_effort: Some(ReasoningEffort::High),
            confirm: true,
            theme: crate::theme::Theme::Dark,
            no_stream: true,
            ..Config::default()
        };
        let defaults = HerdrResumeDefaults::from_config(&cfg);
        let argv = build_resume_argv(&ResumeContext {
            session_id: Some("1700-abcd"),
            model: "qwen-coder",
            is_mlx: true,
            base_url: "http://127.0.0.1:9999/v1",
            reasoning_effort: Some(ReasoningEffort::High),
            effective_mode: ExecutionMode::Confirm,
            defaults: &defaults,
        });

        assert_eq!(argv[0], "harness");
        assert!(argv.windows(2).any(|w| w == ["--resume", "1700-abcd"]));
        assert!(argv.contains(&"--mlx".to_string()));
        assert!(argv
            .windows(2)
            .any(|w| w == ["--base-url", "http://127.0.0.1:9999/v1"]));
        assert!(argv.windows(2).any(|w| w == ["--model", "qwen-coder"]));
        assert!(argv.windows(2).any(|w| w == ["--reasoning-effort", "high"]));
        assert!(argv.contains(&"--confirm".to_string()));
        assert!(argv.windows(2).any(|w| w == ["--theme", "dark"]));
        assert!(argv.contains(&"--no-stream".to_string()));
        assert!(!argv.contains(&"--timeout".to_string()));
        assert!(!argv.iter().any(|a| a.contains("sk-secret-123")));
        assert!(!argv.contains(&"--api-key".to_string()));

        let custom_timeout_cfg = Config {
            timeout: 600,
            ..cfg
        };
        let custom_defaults = HerdrResumeDefaults::from_config(&custom_timeout_cfg);
        assert!(custom_defaults
            .static_args
            .windows(2)
            .any(|w| w == ["--timeout", "600"]));
    }

    #[test]
    fn seq_generator_is_strictly_monotonic() {
        let gen = SeqGenerator::new();
        let mut prev = 0;
        for _ in 0..100 {
            let next = gen.next();
            assert!(next > prev);
            prev = next;
        }
    }

    #[test]
    fn format_approval_message_sanitizes_and_truncates_utf8() {
        let cmd = format!("echo\t{}", "🚀".repeat(200));
        let msg = format_approval_message(ToolRoute::Builtin(crate::tool::ToolKind::Bash), &cmd);
        assert!(msg.starts_with("Approval required for bash: echo "));
        assert!(msg.ends_with('…'));
        assert!(msg.chars().count() <= MAX_MESSAGE_CHARS);
        assert!(!msg.chars().any(char::is_control));
    }

    struct MockHerdr {
        dir: std::path::PathBuf,
        bin: std::path::PathBuf,
    }

    impl MockHerdr {
        fn new(tag: &str) -> Self {
            let dir = Self::make_dir(tag);
            let log_path = dir.join("calls.log");
            let script = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
                log_path.display()
            );
            Self::with_script(dir, script)
        }

        fn new_slow(tag: &str) -> Self {
            let dir = Self::make_dir(tag);
            let started = dir.join("calls.started");
            let log = dir.join("calls.log");
            let script = format!(
                "#!/bin/sh\nprintf 'x' >> '{started}'\nsleep 0.15\nprintf '%s\\n' \"$*\" >> '{log}'\n",
                log = log.display(),
                started = started.display()
            );
            Self::with_script(dir, script)
        }

        fn make_dir(tag: &str) -> std::path::PathBuf {
            let dir = std::env::temp_dir().join(format!(
                "harness_herdr_test_{}_{}",
                tag,
                SeqGenerator::new().next()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        fn with_script(dir: std::path::PathBuf, script: String) -> Self {
            use std::os::unix::fs::PermissionsExt;

            let bin = dir.join("mock-herdr");
            std::fs::write(&bin, script).unwrap();
            let mut perms = std::fs::metadata(&bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&bin, perms).unwrap();
            Self { dir, bin }
        }

        fn started(&self) -> bool {
            self.dir.join("calls.started").exists()
        }

        async fn wait_started(&self) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            while !self.started() {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "mock herdr never started the first report"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }

        fn wait_idle(&self) {
            let deadline = std::time::Instant::now() + Duration::from_millis(500);
            while std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
                if std::fs::metadata(self.dir.join("calls.log"))
                    .map(|m| {
                        std::time::SystemTime::now()
                            .duration_since(m.modified().unwrap_or(std::time::UNIX_EPOCH))
                            .map(|age| age >= Duration::from_millis(250))
                            .unwrap_or(true)
                    })
                    .unwrap_or(true)
                {
                    return;
                }
            }
        }

        fn log(&self) -> String {
            std::fs::read_to_string(self.dir.join("calls.log")).unwrap_or_default()
        }

        fn log_lines(&self) -> Vec<String> {
            self.log().lines().map(str::to_string).collect()
        }
    }

    impl Drop for MockHerdr {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn wait_for_lines(
        mock: &MockHerdr,
        want: usize,
        extra: impl Fn(&[String]) -> bool,
    ) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let lines = mock.log_lines();
            if lines.len() >= want && extra(&lines) {
                return lines;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {want} log lines, got: {lines:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn wait_for_reports(mock: &MockHerdr, want: usize) -> Vec<String> {
        wait_for_lines(mock, want, |_| true).await
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reporter_sends_reports_coalesces_and_releases() {
        let mock = MockHerdr::new("collapse");
        let env = HerdrEnv::from_parts("pane-42".to_string(), mock.bin.clone());
        let mut reporter =
            HerdrReporter::with_env(env, Duration::from_secs(2), Duration::from_secs(2));

        let idle_snap = HerdrSnapshot {
            state: HerdrState::Idle,
            session: HerdrSessionInfo {
                session_id: Some("sess-1".to_string()),
                resume_argv: vec![
                    "harness".to_string(),
                    "--resume".to_string(),
                    "sess-1".to_string(),
                ],
            },
        };
        reporter.report(idle_snap.clone());
        // The worker reports one snapshot at a time. Wait until the first
        // report completes before queueing more, so later snapshots are not
        // coalesced into the in-flight one.
        wait_for_reports(&mock, 1).await;
        mock.wait_idle();
        // Duplicate snapshot should be deduplicated.
        reporter.report(idle_snap);

        reporter.report(HerdrSnapshot::state_only(HerdrState::Blocked {
            message: Some("Approval required for bash: rm -rf".to_string()),
        }));
        wait_for_reports(&mock, 2).await;
        mock.wait_idle();

        reporter.release().await;

        let lines = wait_for_reports(&mock, 3).await;
        assert_eq!(lines.len(), 3, "unexpected log lines: {lines:?}");
        assert!(lines[0]
            .contains("pane report-agent pane-42 --source harness --agent harness --state idle"));
        assert!(lines[0].contains("--agent-session-id sess-1 -- harness --resume sess-1"));
        assert!(lines[1].contains("--state blocked"));
        assert!(lines[1].contains("--message Approval required for bash: rm -rf"));
        assert!(lines[2]
            .starts_with("pane release-agent pane-42 --source harness --agent harness --seq "));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reporter_coalesces_burst_while_in_flight() {
        let mock = MockHerdr::new_slow("coalesce");
        let env = HerdrEnv::from_parts("pane-99".to_string(), mock.bin.clone());
        let mut reporter =
            HerdrReporter::with_env(env, Duration::from_secs(2), Duration::from_secs(2));

        reporter.report(HerdrSnapshot::state_only(HerdrState::Idle));
        // Wait until the first mock command starts (it touches calls.started
        // before sleeping), then queue transitions so the worker coalesces
        // them into a single final report.
        mock.wait_started().await;
        reporter.report(HerdrSnapshot::state_only(HerdrState::Working));
        reporter.report(HerdrSnapshot::state_only(HerdrState::Blocked {
            message: Some("wait".to_string()),
        }));
        reporter.report(HerdrSnapshot::state_only(HerdrState::Idle));

        // The coalesced report lands before release: the worker's mock
        // sleeps 0.15s per call, and release aborts an in-flight worker.
        wait_for_reports(&mock, 2).await;
        mock.wait_idle();

        reporter.release().await;

        let lines = wait_for_lines(&mock, 3, |lines| {
            lines[0].contains("--state idle")
                && lines[1].contains("--state idle")
                && lines[2].contains("pane release-agent")
        })
        .await;
        // Expect initial idle, coalesced final idle (dropping working & blocked), and release.
        assert_eq!(lines.len(), 3, "expected coalesced lines, got: {lines:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reporter_does_not_hang_on_slow_herdr_binary() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "harness_herdr_timeout_{}_{}",
            std::process::id(),
            SeqGenerator::new().next()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mock_bin = dir.join("mock-herdr-slow");
        std::fs::write(&mock_bin, "#!/bin/sh\nsleep 10\n").unwrap();
        let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_bin, perms).unwrap();

        let env = HerdrEnv::from_parts("pane-slow".to_string(), mock_bin);
        let mut reporter =
            HerdrReporter::with_env(env, Duration::from_millis(80), Duration::from_millis(80));

        let started = std::time::Instant::now();
        reporter.report(HerdrSnapshot::state_only(HerdrState::Working));
        tokio::time::sleep(Duration::from_millis(20)).await;
        reporter.release().await;
        assert!(started.elapsed() < Duration::from_secs(2));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
