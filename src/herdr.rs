use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::agent::ExecutionMode;
use crate::config::{Config, ReasoningEffort, DEFAULT_MLX_BASE_URL, DEFAULT_OPENAI_BASE_URL};
use crate::debug_log;
use crate::theme::Theme;
use crate::tool::ToolRoute;

const HERDR_SOURCE: &str = "harness";
const HERDR_AGENT: &str = "harness";
const HERDR_COMMAND_NAME: &str = "harness";
const MAX_RESUME_ARGS: usize = 64;
const MAX_RESUME_BYTES: usize = 8 * 1024;
const MAX_MESSAGE_CHARS: usize = 160;
const DEFAULT_REPORT_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_RELEASE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HerdrEnv {
    pub pane_id: String,
    pub bin_path: PathBuf,
    pub socket_path: PathBuf,
}

impl HerdrEnv {
    pub fn from_env() -> Option<Self> {
        Self::from_lookup(|key| std::env::var_os(key))
    }

    pub fn from_lookup<F>(mut get: F) -> Option<Self>
    where
        F: FnMut(&str) -> Option<OsString>,
    {
        if get("HERDR_ENV")?.to_str()? != "1" {
            return None;
        }
        let pane_id = get("HERDR_PANE_ID")?.into_string().ok()?;
        let bin_path = get("HERDR_BIN_PATH")?;
        let socket_path = get("HERDR_SOCKET_PATH")?;
        if pane_id.trim().is_empty() || bin_path.is_empty() || socket_path.is_empty() {
            return None;
        }
        Some(Self {
            pane_id,
            bin_path: PathBuf::from(bin_path),
            socket_path: PathBuf::from(socket_path),
        })
    }

    #[cfg(test)]
    pub fn from_parts(pane_id: String, bin_path: PathBuf, socket_path: PathBuf) -> Self {
        Self {
            pane_id,
            bin_path,
            socket_path,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HerdrState {
    Idle,
    Working,
    Blocked { message: Option<String> },
}

impl HerdrState {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked { .. } => "blocked",
        }
    }

    fn message(&self) -> Option<&str> {
        match self {
            Self::Blocked { message } => message.as_deref().filter(|m| !m.is_empty()),
            Self::Idle | Self::Working => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HerdrSessionInfo {
    pub session_id: Option<String>,
    pub resume_argv: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HerdrSnapshot {
    pub state: HerdrState,
    pub session: HerdrSessionInfo,
}

impl HerdrSnapshot {
    pub fn state_only(state: HerdrState) -> Self {
        Self {
            state,
            session: HerdrSessionInfo::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HerdrResumeDefaults {
    pub static_args: Vec<String>,
}

impl HerdrResumeDefaults {
    pub fn from_config(config: &Config) -> Self {
        let mut args = Vec::new();
        if let Some(ref workdir) = config.workdir {
            if let Some(s) = workdir.to_str() {
                if !s.is_empty() {
                    args.push("--workdir".to_string());
                    args.push(s.to_string());
                }
            }
        }
        if config.timeout != 30 {
            args.push("--timeout".to_string());
            args.push(config.timeout.to_string());
        }
        if let Some(limit) = config
            .max_turns
            .filter(|v| *v != crate::config::DEFAULT_MAX_TURNS)
        {
            args.push("--max-turns".to_string());
            args.push(limit.to_string());
        }
        if let Some(bytes) = config.max_output_bytes {
            args.push("--max-output-bytes".to_string());
            args.push(bytes.to_string());
        }
        if config.no_stream {
            args.push("--no-stream".to_string());
        }
        if let Some(limit) = config.max_goal_iterations_limit() {
            if limit.get() != 30 {
                args.push("--max-goal-iterations".to_string());
                args.push(limit.to_string());
            }
        }
        if let Some(cw) = config.context_window {
            args.push("--context-window".to_string());
            args.push(cw.to_string());
        }
        if let Some(ct) = config.compact_tokens {
            args.push("--compact-tokens".to_string());
            args.push(ct.to_string());
        }
        if config.compact_message_count != 24 {
            args.push("--compact-message-count".to_string());
            args.push(config.compact_message_count.to_string());
        }
        if let Some(mt) = config.max_tokens {
            args.push("--max-tokens".to_string());
            args.push(mt.to_string());
        }
        if config.theme != Theme::Ansi {
            args.push("--theme".to_string());
            args.push(config.theme.as_str().to_string());
        }
        if config.no_update_check {
            args.push("--no-update-check".to_string());
        }
        Self { static_args: args }
    }
}

pub struct ResumeContext<'a> {
    pub session_id: Option<&'a str>,
    pub model: &'a str,
    pub is_mlx: bool,
    pub base_url: &'a str,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub effective_mode: ExecutionMode,
    pub defaults: &'a HerdrResumeDefaults,
}

pub fn build_resume_argv(ctx: &ResumeContext<'_>) -> Vec<String> {
    let mut argv = vec![HERDR_COMMAND_NAME.to_string()];
    if let Some(id) = ctx.session_id.filter(|id| !id.is_empty()) {
        argv.push("--resume".to_string());
        argv.push(id.to_string());
    }
    if ctx.is_mlx {
        argv.push("--mlx".to_string());
    }
    let default_url = if ctx.is_mlx {
        DEFAULT_MLX_BASE_URL
    } else {
        DEFAULT_OPENAI_BASE_URL
    };
    if !ctx.base_url.is_empty() && ctx.base_url != default_url {
        argv.push("--base-url".to_string());
        argv.push(ctx.base_url.to_string());
    }
    if !ctx.model.is_empty() {
        argv.push("--model".to_string());
        argv.push(ctx.model.to_string());
    }
    if let Some(effort) = ctx.reasoning_effort {
        argv.push("--reasoning-effort".to_string());
        argv.push(effort.as_str().to_string());
    }
    if ctx.effective_mode == ExecutionMode::Confirm {
        argv.push("--confirm".to_string());
    }
    argv.extend(ctx.defaults.static_args.iter().cloned());
    if is_valid_resume_argv(&argv) {
        argv
    } else {
        debug_log::log(
            "herdr",
            "Skipping resume_argv that failed Herdr validation rules",
        );
        Vec::new()
    }
}

pub fn is_valid_resume_argv(argv: &[String]) -> bool {
    let Some(first) = argv.first() else {
        return false;
    };
    if first.is_empty() || first.contains('/') || first.contains('\\') {
        return false;
    }
    if argv.len() > MAX_RESUME_ARGS {
        return false;
    }
    let mut total_bytes = 0usize;
    for arg in argv {
        total_bytes = total_bytes.saturating_add(arg.len());
        if total_bytes > MAX_RESUME_BYTES {
            return false;
        }
        if arg.chars().any(|c| c == '\'' || c.is_control()) {
            return false;
        }
    }
    true
}

pub fn format_approval_message(kind: ToolRoute, command: &str) -> String {
    let first_line = command
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let cleaned: String = first_line
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return format!("Approval required for {}", kind.display_name());
    }
    let prefix = format!("Approval required for {}: ", kind.display_name());
    let budget = MAX_MESSAGE_CHARS.saturating_sub(prefix.chars().count());
    let snippet = if trimmed.chars().count() > budget {
        let mut s: String = trimmed.chars().take(budget.saturating_sub(1)).collect();
        s.push('…');
        s
    } else {
        trimmed.to_string()
    };
    format!("{prefix}{snippet}")
}

struct SeqGenerator {
    last: AtomicU64,
}

impl SeqGenerator {
    fn new() -> Self {
        Self {
            last: AtomicU64::new(0),
        }
    }

    fn next(&self) -> u64 {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1);
        let mut prev = self.last.load(Ordering::Relaxed);
        loop {
            let next = now_ms.max(prev.saturating_add(1));
            match self
                .last
                .compare_exchange_weak(prev, next, Ordering::SeqCst, Ordering::Relaxed)
            {
                Ok(_) => return next,
                Err(actual) => prev = actual,
            }
        }
    }
}

struct SharedWorkerState {
    env: HerdrEnv,
    seq: SeqGenerator,
    pending: Mutex<Option<HerdrSnapshot>>,
    notify: Notify,
    report_timeout: Duration,
    release_timeout: Duration,
}

struct ActiveReporter {
    shared: Arc<SharedWorkerState>,
    worker: JoinHandle<()>,
    last_submitted: Option<HerdrSnapshot>,
}

pub struct HerdrReporter {
    active: Option<ActiveReporter>,
}

impl HerdrReporter {
    pub fn from_env() -> Self {
        match HerdrEnv::from_env() {
            Some(env) => Self::with_env(env, DEFAULT_REPORT_TIMEOUT, DEFAULT_RELEASE_TIMEOUT),
            None => Self::disabled(),
        }
    }

    pub fn disabled() -> Self {
        Self { active: None }
    }

    pub fn with_env(env: HerdrEnv, report_timeout: Duration, release_timeout: Duration) -> Self {
        let shared = Arc::new(SharedWorkerState {
            env,
            seq: SeqGenerator::new(),
            pending: Mutex::new(None),
            notify: Notify::new(),
            report_timeout,
            release_timeout,
        });
        let worker_shared = Arc::clone(&shared);
        let worker = tokio::spawn(async move {
            run_worker(worker_shared).await;
        });
        Self {
            active: Some(ActiveReporter {
                shared,
                worker,
                last_submitted: None,
            }),
        }
    }

    pub fn report(&mut self, snapshot: HerdrSnapshot) {
        let Some(ref mut active) = self.active else {
            return;
        };
        if active.last_submitted.as_ref() == Some(&snapshot) {
            return;
        }
        active.last_submitted = Some(snapshot.clone());
        if let Ok(mut slot) = active.shared.pending.lock() {
            *slot = Some(snapshot);
        }
        active.shared.notify.notify_one();
    }

    pub async fn release(mut self) {
        let Some(active) = self.active.take() else {
            return;
        };
        if let Ok(mut slot) = active.shared.pending.lock() {
            *slot = None;
        }
        active.worker.abort();
        let _ = active.worker.await;

        let seq = active.shared.seq.next();
        let args = build_release_args(&active.shared.env.pane_id, seq);
        run_herdr_command(&active.shared.env, &args, active.shared.release_timeout).await;
    }
}

impl Drop for HerdrReporter {
    fn drop(&mut self) {
        if let Some(active) = self.active.take() {
            active.worker.abort();
        }
    }
}

async fn run_worker(shared: Arc<SharedWorkerState>) {
    loop {
        let next = { shared.pending.lock().ok().and_then(|mut slot| slot.take()) };
        let Some(snapshot) = next else {
            shared.notify.notified().await;
            continue;
        };
        let seq = shared.seq.next();
        let args = build_report_args(&shared.env.pane_id, seq, &snapshot);
        run_herdr_command(&shared.env, &args, shared.report_timeout).await;
    }
}

fn build_report_args(pane_id: &str, seq: u64, snapshot: &HerdrSnapshot) -> Vec<String> {
    let mut args = vec![
        "pane".to_string(),
        "report-agent".to_string(),
        pane_id.to_string(),
        "--source".to_string(),
        HERDR_SOURCE.to_string(),
        "--agent".to_string(),
        HERDR_AGENT.to_string(),
        "--state".to_string(),
        snapshot.state.as_str().to_string(),
        "--seq".to_string(),
        seq.to_string(),
    ];
    if let Some(msg) = snapshot.state.message() {
        args.push("--message".to_string());
        args.push(msg.to_string());
    }
    if let Some(ref session_id) = snapshot.session.session_id {
        if !session_id.is_empty() {
            args.push("--agent-session-id".to_string());
            args.push(session_id.clone());
        }
    }
    if !snapshot.session.resume_argv.is_empty()
        && is_valid_resume_argv(&snapshot.session.resume_argv)
    {
        args.push("--".to_string());
        args.extend(snapshot.session.resume_argv.iter().cloned());
    }
    args
}

fn build_release_args(pane_id: &str, seq: u64) -> Vec<String> {
    vec![
        "pane".to_string(),
        "release-agent".to_string(),
        pane_id.to_string(),
        "--source".to_string(),
        HERDR_SOURCE.to_string(),
        "--agent".to_string(),
        HERDR_AGENT.to_string(),
        "--seq".to_string(),
        seq.to_string(),
    ]
}

async fn run_herdr_command(env: &HerdrEnv, args: &[String], timeout: Duration) {
    let mut cmd = Command::new(&env.bin_path);
    cmd.args(args)
        .env_remove("OSC7577_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    match tokio::time::timeout(timeout, cmd.status()).await {
        Ok(Ok(status)) => {
            if !status.success() && debug_log::is_enabled() {
                debug_log::log(
                    "herdr",
                    &format!("herdr {:?} exited with {status}", args.get(1)),
                );
            }
        }
        Ok(Err(err)) => {
            if debug_log::is_enabled() {
                debug_log::log("herdr", &format!("failed to spawn herdr: {err}"));
            }
        }
        Err(_) => {
            if debug_log::is_enabled() {
                debug_log::log("herdr", "herdr command timed out");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::collections::HashMap;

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
        assert_eq!(parsed.socket_path, PathBuf::from("/tmp/herdr.sock"));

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
        let cfg = Config::parse_from([
            "harness",
            "--mlx",
            "--api-key",
            "sk-secret-123",
            "--base-url",
            "http://127.0.0.1:9999/v1",
            "--model",
            "qwen-coder",
            "--reasoning-effort",
            "high",
            "--confirm",
            "--theme",
            "dark",
            "--no-stream",
        ]);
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
        assert!(!argv.iter().any(|a| a.contains("sk-secret-123")));
        assert!(!argv.contains(&"--api-key".to_string()));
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

    #[cfg(unix)]
    #[tokio::test]
    async fn reporter_sends_reports_coalesces_and_releases() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "harness_herdr_test_{}_{}",
            std::process::id(),
            SeqGenerator::new().next()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("calls.log");
        let mock_bin = dir.join("mock-herdr");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
            log_path.display()
        );
        std::fs::write(&mock_bin, script).unwrap();
        let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_bin, perms).unwrap();

        let env = HerdrEnv::from_parts("pane-42".to_string(), mock_bin, dir.join("sock"));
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
        // Duplicate snapshot should be deduplicated.
        reporter.report(idle_snap);
        tokio::time::sleep(Duration::from_millis(120)).await;

        reporter.report(HerdrSnapshot::state_only(HerdrState::Blocked {
            message: Some("Approval required for bash: rm -rf".to_string()),
        }));
        tokio::time::sleep(Duration::from_millis(120)).await;

        reporter.release().await;

        let content = std::fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 3, "unexpected log lines: {lines:?}");
        assert!(lines[0]
            .contains("pane report-agent pane-42 --source harness --agent harness --state idle"));
        assert!(lines[0].contains("--agent-session-id sess-1 -- harness --resume sess-1"));
        assert!(lines[1].contains("--state blocked"));
        assert!(lines[1].contains("--message Approval required for bash: rm -rf"));
        assert!(lines[2]
            .starts_with("pane release-agent pane-42 --source harness --agent harness --seq "));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reporter_coalesces_burst_while_in_flight() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "harness_herdr_coalesce_{}_{}",
            std::process::id(),
            SeqGenerator::new().next()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("calls.log");
        let mock_bin = dir.join("mock-herdr");
        let started_path = dir.join("calls.started");
        let script = format!(
            "#!/bin/sh\nprintf 'x' >> '{started}'\nsleep 0.15\nprintf '%s\\n' \"$*\" >> '{log}'\n",
            log = log_path.display(),
            started = started_path.display()
        );
        std::fs::write(&mock_bin, script).unwrap();
        let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_bin, perms).unwrap();

        let env = HerdrEnv::from_parts("pane-99".to_string(), mock_bin, dir.join("sock"));
        let mut reporter =
            HerdrReporter::with_env(env, Duration::from_secs(2), Duration::from_secs(2));

        reporter.report(HerdrSnapshot::state_only(HerdrState::Idle));
        // Wait until the first mock command starts (it touches calls.started
        // before sleeping), then queue transitions so the worker coalesces
        // them into a single final report.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !started_path.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "mock herdr never started the first report"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        reporter.report(HerdrSnapshot::state_only(HerdrState::Working));
        reporter.report(HerdrSnapshot::state_only(HerdrState::Blocked {
            message: Some("wait".to_string()),
        }));
        reporter.report(HerdrSnapshot::state_only(HerdrState::Idle));

        tokio::time::sleep(Duration::from_millis(450)).await;
        reporter.release().await;

        let content = std::fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        // Expect initial idle, coalesced final idle (dropping working & blocked), and release.
        assert_eq!(lines.len(), 3, "expected coalesced lines, got: {lines:?}");
        assert!(lines[0].contains("--state idle"));
        assert!(lines[1].contains("--state idle"));
        assert!(lines[2].contains("pane release-agent"));

        let _ = std::fs::remove_dir_all(&dir);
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

        let env = HerdrEnv::from_parts("pane-slow".to_string(), mock_bin, dir.join("sock"));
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
