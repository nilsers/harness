use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::process::Command;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::debug_log;

const HERDR_SOURCE: &str = "harness";
const HERDR_AGENT: &str = "harness";
const DEFAULT_REPORT_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_RELEASE_TIMEOUT: Duration = Duration::from_secs(1);

use super::{is_valid_resume_argv, HerdrEnv, HerdrSnapshot};

pub(crate) struct SeqGenerator {
    last: AtomicU64,
}

impl SeqGenerator {
    pub(crate) fn new() -> Self {
        Self {
            last: AtomicU64::new(0),
        }
    }

    pub(crate) fn next(&self) -> u64 {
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

#[derive(Default)]
struct DeliveryState {
    last_submitted: Option<HerdrSnapshot>,
    last_delivered: Option<HerdrSnapshot>,
    in_flight: bool,
}

struct SharedWorkerState {
    env: HerdrEnv,
    seq: SeqGenerator,
    pending_tx: watch::Sender<Option<HerdrSnapshot>>,
    delivery: std::sync::Mutex<DeliveryState>,
    report_timeout: Duration,
    release_timeout: Duration,
}

struct ActiveReporter {
    shared: Arc<SharedWorkerState>,
    worker: JoinHandle<()>,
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
        let (pending_tx, pending_rx) = watch::channel(None);
        let shared = Arc::new(SharedWorkerState {
            env,
            seq: SeqGenerator::new(),
            pending_tx,
            delivery: std::sync::Mutex::new(DeliveryState::default()),
            report_timeout,
            release_timeout,
        });
        let worker_shared = Arc::clone(&shared);
        let worker = tokio::spawn(async move {
            run_worker(worker_shared, pending_rx).await;
        });
        Self {
            active: Some(ActiveReporter { shared, worker }),
        }
    }

    pub fn report(&mut self, snapshot: HerdrSnapshot) {
        let Some(ref mut active) = self.active else {
            return;
        };
        {
            let mut guard = active
                .shared
                .delivery
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // Only deduplicate when the exact snapshot was ALREADY delivered,
            // is the latest submitted value, and no report is in flight.
            if !guard.in_flight
                && guard.last_delivered.as_ref() == Some(&snapshot)
                && guard.last_submitted.as_ref() == Some(&snapshot)
            {
                return;
            }
            guard.last_submitted = Some(snapshot.clone());
        }
        let _ = active.shared.pending_tx.send(Some(snapshot));
    }

    pub async fn release(mut self) {
        let Some(active) = self.active.take() else {
            return;
        };
        let _ = active.shared.pending_tx.send(None);
        active.worker.abort();
        let _ = active.worker.await;

        let seq = active.shared.seq.next();
        let args = build_release_args(&active.shared.env.pane_id, seq);
        let _ = run_herdr_command(&active.shared.env, &args, active.shared.release_timeout).await;
    }
}

impl Drop for HerdrReporter {
    fn drop(&mut self) {
        if let Some(active) = self.active.take() {
            active.worker.abort();
        }
    }
}

async fn run_worker(
    shared: Arc<SharedWorkerState>,
    mut pending_rx: watch::Receiver<Option<HerdrSnapshot>>,
) {
    loop {
        if pending_rx.changed().await.is_err() {
            return;
        }
        let Some(snapshot) = pending_rx.borrow_and_update().clone() else {
            continue;
        };
        {
            let mut guard = shared.delivery.lock().unwrap_or_else(|e| e.into_inner());
            guard.in_flight = true;
        }
        let seq = shared.seq.next();
        let args = build_report_args(&shared.env.pane_id, seq, &snapshot);
        let ok = run_herdr_command(&shared.env, &args, shared.report_timeout).await;
        {
            let mut guard = shared.delivery.lock().unwrap_or_else(|e| e.into_inner());
            guard.in_flight = false;
            if ok {
                guard.last_delivered = Some(snapshot);
            } else {
                // Clear dedup state on transient failure so the next `report()` retries.
                guard.last_delivered = None;
                guard.last_submitted = None;
            }
        }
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

async fn run_herdr_command(env: &HerdrEnv, args: &[String], timeout: Duration) -> bool {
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
            status.success()
        }
        Ok(Err(err)) => {
            if debug_log::is_enabled() {
                debug_log::log("herdr", &format!("failed to spawn herdr: {err}"));
            }
            false
        }
        Err(_) => {
            if debug_log::is_enabled() {
                debug_log::log("herdr", "herdr command timed out");
            }
            false
        }
    }
}
