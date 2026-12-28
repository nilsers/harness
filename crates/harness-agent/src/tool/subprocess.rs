#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::agent::actor::CancelToken;
use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc;

use super::{next_spill_log_path, truncate_output, ToolOutput, MAX_SPILL_BYTES, MAX_TIMEOUT_SECS};

pub(crate) use harness_code::process::{configure_sandboxed_command, kill_process_group};

pub struct BashExecOptions {
    pub timeout_secs: u64,
    pub max_output_bytes: usize,
    pub extra_path_dirs: Vec<PathBuf>,
    pub chunk_tx: Option<mpsc::UnboundedSender<String>>,
    pub jobs_dir: Option<PathBuf>,
    pub kill_process_group_on_drop: bool,
    pub promote_on_timeout: bool,
    pub cancel: Option<CancelToken>,
}

struct RunRequest<'a> {
    program: &'a str,
    args: &'a [&'a str],
    workdir: &'a Path,
    timeout_secs: u64,
    max_output_bytes: usize,
    extra_path_dirs: &'a [PathBuf],
    chunk_tx: Option<mpsc::UnboundedSender<String>>,
    jobs_dir: Option<&'a Path>,
    kill_process_group_on_drop: bool,
    promote_on_timeout: bool,
    cancel: Option<CancelToken>,
}

pub async fn execute_bash_with_options(
    command: &str,
    workdir: &Path,
    opts: BashExecOptions,
) -> Result<ToolOutput> {
    run_subprocess(RunRequest {
        program: "bash",
        args: &["-c", command],
        workdir,
        timeout_secs: opts.timeout_secs,
        max_output_bytes: opts.max_output_bytes,
        extra_path_dirs: &opts.extra_path_dirs,
        chunk_tx: opts.chunk_tx,
        jobs_dir: opts.jobs_dir.as_deref(),
        kill_process_group_on_drop: opts.kill_process_group_on_drop,
        promote_on_timeout: opts.promote_on_timeout,
        cancel: opts.cancel.clone(),
    })
    .await
}

#[cfg(test)]
pub async fn execute_bash(
    command: &str,
    workdir: &Path,
    timeout_secs: u64,
    max_output_bytes: usize,
) -> Result<ToolOutput> {
    let _env_guard = super::async_env_mutex().lock().await;
    run_subprocess(RunRequest {
        program: "bash",
        args: &["-c", command],
        workdir,
        timeout_secs,
        max_output_bytes,
        extra_path_dirs: &[],
        chunk_tx: None,
        jobs_dir: None,
        kill_process_group_on_drop: false,
        promote_on_timeout: false,
        cancel: None,
    })
    .await
}

#[cfg(test)]
pub async fn execute_code(
    code: &str,
    workdir: &Path,
    timeout_secs: u64,
    max_output_bytes: usize,
) -> Result<ToolOutput> {
    let _env_guard = super::async_env_mutex().lock().await;
    run_subprocess(RunRequest {
        program: "python3",
        args: &["-c", code],
        workdir,
        timeout_secs,
        max_output_bytes,
        extra_path_dirs: &[],
        chunk_tx: None,
        jobs_dir: None,
        kill_process_group_on_drop: false,
        promote_on_timeout: false,
        cancel: None,
    })
    .await
}

struct ProcessGroupKillGuard {
    pid: Option<u32>,
}

impl ProcessGroupKillGuard {
    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessGroupKillGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &format!("-{pid}")])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

struct SpillWriter {
    path: PathBuf,
    file: tokio::fs::File,
    written: usize,
    capped: bool,
}

impl SpillWriter {
    async fn create(label: &str) -> Option<Self> {
        let path = next_spill_log_path(label)?;
        let file = tokio::fs::File::create(&path).await.ok()?;
        Some(Self {
            path,
            file,
            written: 0,
            capped: false,
        })
    }

    async fn write_bytes(&mut self, bytes: &[u8]) {
        if self.capped || bytes.is_empty() {
            return;
        }
        let rem = MAX_SPILL_BYTES.saturating_sub(self.written);
        if rem == 0 {
            let _ = self
                .file
                .write_all(b"\n... [spill log capped at 10 MiB] ...\n")
                .await;
            self.capped = true;
            return;
        }
        let take = bytes.len().min(rem);
        if self.file.write_all(&bytes[..take]).await.is_ok() {
            self.written = self.written.saturating_add(take);
            if take < bytes.len() {
                let _ = self
                    .file
                    .write_all(b"\n... [spill log capped at 10 MiB] ...\n")
                    .await;
                self.capped = true;
            }
        }
    }

    async fn flush(&mut self) {
        let _ = self.file.flush().await;
    }
}

async fn read_bounded_output<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
    chunk_tx: Option<mpsc::UnboundedSender<String>>,
    spill_label: String,
) -> String {
    if max_bytes < 64 {
        let mut buf = Vec::with_capacity(max_bytes);
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Some(ref tx) = chunk_tx {
                        let _ = tx.send(String::from_utf8_lossy(&chunk[..n]).into_owned());
                    }
                    if buf.len() < max_bytes {
                        let take = (max_bytes - buf.len()).min(n);
                        buf.extend_from_slice(&chunk[..take]);
                    }
                }
            }
        }
        return truncate_output(&String::from_utf8_lossy(&buf), max_bytes);
    }

    let head_budget = max_bytes / 2;
    let tail_budget = max_bytes - head_budget;

    let mut head = Vec::with_capacity(head_budget.min(65_536));
    let mut tail: VecDeque<u8> = VecDeque::with_capacity(tail_budget.min(65_536));
    let mut total_bytes: usize = 0;
    let mut spill: Option<SpillWriter> = None;
    let mut spill_attempted = false;
    let mut chunk = [0u8; 8192];

    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let data = &chunk[..n];
                let next_total = total_bytes.saturating_add(n);
                if let Some(ref tx) = chunk_tx {
                    let _ = tx.send(String::from_utf8_lossy(data).into_owned());
                }

                if next_total > max_bytes {
                    if let Some(ref mut writer) = spill {
                        writer.write_bytes(data).await;
                    } else if !spill_attempted {
                        spill_attempted = true;
                        if let Some(mut writer) = SpillWriter::create(&spill_label).await {
                            writer.write_bytes(&head).await;
                            let (s1, s2) = tail.as_slices();
                            writer.write_bytes(s1).await;
                            writer.write_bytes(s2).await;
                            writer.write_bytes(data).await;
                            spill = Some(writer);
                        }
                    }
                }

                total_bytes = next_total;

                let head_rem = head_budget.saturating_sub(head.len());
                let to_head = head_rem.min(data.len());
                if to_head > 0 {
                    head.extend_from_slice(&data[..to_head]);
                }

                let rest = &data[to_head..];
                if !rest.is_empty() && tail_budget > 0 {
                    if rest.len() >= tail_budget {
                        tail.clear();
                        tail.extend(&rest[rest.len() - tail_budget..]);
                    } else {
                        let overflow = (tail.len() + rest.len()).saturating_sub(tail_budget);
                        if overflow > 0 {
                            tail.drain(..overflow);
                        }
                        tail.extend(rest);
                    }
                }
            }
        }
    }

    if let Some(ref mut writer) = spill {
        writer.flush().await;
    }

    if total_bytes <= max_bytes {
        head.extend(tail);
        return String::from_utf8_lossy(&head).into_owned();
    }

    let omitted = total_bytes.saturating_sub(head.len() + tail.len());
    let head_str = String::from_utf8_lossy(&head);
    let tail_vec: Vec<u8> = tail.into_iter().collect();
    let tail_str = String::from_utf8_lossy(&tail_vec);
    if let Some(ref writer) = spill {
        format!(
            "{head_str}\n... [truncated {omitted} bytes; full output: {}] ...\n{tail_str}",
            writer.path.display()
        )
    } else {
        format!(
            "{head_str}\n... [truncated {omitted} bytes; re-run with narrower output to retrieve the rest, e.g. `sed -n 'A,Bp' <file>`, or pipe through `head`/`tail`] ...\n{tail_str}"
        )
    }
}

async fn run_subprocess(req: RunRequest<'_>) -> Result<ToolOutput> {
    let RunRequest {
        program,
        args,
        workdir,
        timeout_secs,
        max_output_bytes,
        extra_path_dirs,
        chunk_tx,
        jobs_dir,
        kill_process_group_on_drop,
        promote_on_timeout,
        cancel,
    } = req;
    let clamped_timeout = timeout_secs.clamp(1, MAX_TIMEOUT_SECS);

    if let Some(cancel) = &cancel {
        if cancel.is_cancelled() {
            return Err(anyhow::Error::msg("Tool execution interrupted"));
        }
        cancel.mark_awaiting();
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(workdir)
        .env("HARNESS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(!promote_on_timeout);
    static EXE_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    let exe_dir = EXE_DIR
        .get_or_init(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
        })
        .clone();
    if !extra_path_dirs.is_empty() || exe_dir.is_some() {
        let existing = std::env::var_os("PATH").unwrap_or_default();
        let mut paths: Vec<PathBuf> = extra_path_dirs.to_vec();
        if let Some(dir) = exe_dir {
            if !paths.contains(&dir) {
                paths.push(dir);
            }
        }
        paths.extend(std::env::split_paths(&existing));
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
    }
    configure_sandboxed_command(&mut cmd);
    if let Some(dir) = jobs_dir {
        cmd.env(crate::tool::jobs::meta::HARNESS_JOBS_DIR_ENV, dir);
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to spawn {program} in {}", workdir.display()))?;
    let mut pg_guard = if kill_process_group_on_drop {
        Some(ProcessGroupKillGuard { pid: child.id() })
    } else {
        None
    };

    let stdout_pipe = child.stdout.take().context("child stdout was not piped")?;
    let stderr_pipe = child.stderr.take().context("child stderr was not piped")?;

    struct AbortHandleOnDrop<T>(Option<tokio::task::JoinHandle<T>>);
    impl<T> AbortHandleOnDrop<T> {
        async fn join_with_timeout(mut self, timeout: Duration) -> Option<T> {
            let mut handle = self.0.take()?;
            match tokio::time::timeout(timeout, &mut handle).await {
                Ok(Ok(val)) => Some(val),
                Ok(Err(_)) => None,
                Err(_) => {
                    handle.abort();
                    None
                }
            }
        }
    }
    impl<T> Drop for AbortHandleOnDrop<T> {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                handle.abort();
            }
        }
    }

    let stdout_task = AbortHandleOnDrop(Some(tokio::spawn(read_bounded_output(
        stdout_pipe,
        max_output_bytes,
        chunk_tx.clone(),
        format!("{program}-stdout"),
    ))));
    let stderr_task = AbortHandleOnDrop(Some(tokio::spawn(read_bounded_output(
        stderr_pipe,
        max_output_bytes,
        chunk_tx,
        format!("{program}-stderr"),
    ))));

    enum WaitOutcome {
        Done(std::io::Result<std::process::ExitStatus>),
        Timeout,
        Cancelled,
    }
    let wait_result: WaitOutcome = if let Some(cancel) = &cancel {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => WaitOutcome::Cancelled,
            status = tokio::time::timeout(Duration::from_secs(clamped_timeout), child.wait()) => {
                match status { Ok(r) => WaitOutcome::Done(r), Err(_) => WaitOutcome::Timeout }
            }
        }
    } else {
        match tokio::time::timeout(Duration::from_secs(clamped_timeout), child.wait()).await {
            Ok(r) => WaitOutcome::Done(r),
            Err(_) => WaitOutcome::Timeout,
        }
    };
    let mut promoted_job_id: Option<u64> = None;
    let (exit_code, timed_out) = match wait_result {
        WaitOutcome::Done(status_res) => {
            if let Some(guard) = pg_guard.as_mut() {
                guard.disarm();
            }
            let status = status_res.context("Failed waiting on child process")?;
            (status.code(), false)
        }
        WaitOutcome::Cancelled => {
            if let Some(guard) = pg_guard.as_mut() {
                guard.disarm();
            }
            return Err(anyhow::Error::msg("Tool execution interrupted"));
        }
        WaitOutcome::Timeout if promote_on_timeout && program == "bash" => {
            if let Some(guard) = pg_guard.as_mut() {
                guard.disarm();
            }
            if let Some(dir) = jobs_dir {
                let pid = child.id().unwrap_or(0);
                let log_path = dir.join(format!("promoted-{pid}.log"));
                let mut registry = crate::tool::jobs::JobRegistry::with_dir(dir.to_path_buf());
                let command = args.get(1).copied().unwrap_or_default().to_string();
                let spawned = registry.adopt_running(pid, &command, workdir, log_path, u64::MAX);
                promoted_job_id = Some(spawned.id);
                std::mem::forget(registry);
            }
            stdout_task
                .join_with_timeout(Duration::from_millis(250))
                .await;
            stderr_task
                .join_with_timeout(Duration::from_millis(250))
                .await;
            return Ok(ToolOutput {
                exit_code: None,
                timed_out: true,
                stdout: String::new(),
                stderr: String::new(),
                promoted_job_id,
            });
        }
        WaitOutcome::Timeout => {
            kill_process_group(&mut child).await;
            if let Some(guard) = pg_guard.as_mut() {
                guard.disarm();
            }
            (None, true)
        }
    };

    let stdout = stdout_task
        .join_with_timeout(Duration::from_millis(250))
        .await
        .unwrap_or_default();
    let stderr = stderr_task
        .join_with_timeout(Duration::from_millis(250))
        .await
        .unwrap_or_default();

    Ok(ToolOutput {
        exit_code,
        timed_out,
        stdout,
        stderr,
        promoted_job_id,
    })
}
