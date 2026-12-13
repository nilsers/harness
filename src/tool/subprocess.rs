use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

use crate::guardrails::sensitive_env_vars_to_scrub;

use super::{truncate_output, ToolOutput, MAX_TIMEOUT_SECS};

/// Execution options for `bash -c` subprocesses.
pub struct BashExecOptions {
    pub timeout_secs: u64,
    pub max_output_bytes: usize,
    pub extra_path_dirs: Vec<PathBuf>,
    pub chunk_tx: Option<mpsc::UnboundedSender<String>>,
}

/// Executes a shell command via `bash -c` inside `workdir` with custom options.
pub async fn execute_bash_with_options(
    command: &str,
    workdir: &Path,
    opts: BashExecOptions,
) -> Result<ToolOutput> {
    run_subprocess(
        "bash",
        &["-c", command],
        workdir,
        opts.timeout_secs,
        opts.max_output_bytes,
        &opts.extra_path_dirs,
        opts.chunk_tx,
    )
    .await
}

/// Executes a shell command via `bash -c` inside `workdir`, enforcing `timeout_secs` and output truncation.
#[cfg(test)]
pub async fn execute_bash(
    command: &str,
    workdir: &Path,
    timeout_secs: u64,
    max_output_bytes: usize,
) -> Result<ToolOutput> {
    run_subprocess(
        "bash",
        &["-c", command],
        workdir,
        timeout_secs,
        max_output_bytes,
        &[],
        None,
    )
    .await
}

/// Executes ephemeral Python 3 code via `python3 -c`.
#[cfg(test)]
pub async fn execute_code(
    code: &str,
    workdir: &Path,
    timeout_secs: u64,
    max_output_bytes: usize,
) -> Result<ToolOutput> {
    run_subprocess(
        "python3",
        &["-c", code],
        workdir,
        timeout_secs,
        max_output_bytes,
        &[],
        None,
    )
    .await
}

pub(super) fn configure_sandboxed_command(cmd: &mut Command) {
    for var in sensitive_env_vars_to_scrub() {
        cmd.env_remove(var);
    }
    #[cfg(unix)]
    {
        // Place the child in its own process group so timeouts/cancels can kill grandchildren too.
        cmd.process_group(0);
    }
}

pub(super) async fn kill_process_group(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // Send SIGKILL to the entire process group (-pgid).
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// Reads from `reader` using bounded memory (`O(max_bytes)`), preserving head + tail
/// on valid UTF-8 boundaries when the stream exceeds `max_bytes`.
async fn read_bounded_output<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
    chunk_tx: Option<mpsc::UnboundedSender<String>>,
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
    let mut chunk = [0u8; 8192];

    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                total_bytes = total_bytes.saturating_add(n);
                let data = &chunk[..n];
                if let Some(ref tx) = chunk_tx {
                    let _ = tx.send(String::from_utf8_lossy(data).into_owned());
                }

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

    if total_bytes <= max_bytes {
        head.extend(tail);
        return String::from_utf8_lossy(&head).into_owned();
    }

    let omitted = total_bytes.saturating_sub(head.len() + tail.len());
    let head_str = String::from_utf8_lossy(&head);
    let tail_vec: Vec<u8> = tail.into_iter().collect();
    let tail_str = String::from_utf8_lossy(&tail_vec);
    format!("{head_str}\n... [truncated {omitted} bytes] ...\n{tail_str}")
}

async fn run_subprocess(
    program: &str,
    args: &[&str],
    workdir: &Path,
    timeout_secs: u64,
    max_output_bytes: usize,
    extra_path_dirs: &[PathBuf],
    chunk_tx: Option<mpsc::UnboundedSender<String>>,
) -> Result<ToolOutput> {
    let clamped_timeout = timeout_secs.clamp(1, MAX_TIMEOUT_SECS);

    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(workdir)
        .env("HARNESS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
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

    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to spawn {program} in {}", workdir.display()))?;

    let stdout_pipe = child.stdout.take().expect("stdout piped");
    let stderr_pipe = child.stderr.take().expect("stderr piped");

    let stdout_task = tokio::spawn(read_bounded_output(
        stdout_pipe,
        max_output_bytes,
        chunk_tx.clone(),
    ));
    let stderr_task = tokio::spawn(read_bounded_output(stderr_pipe, max_output_bytes, chunk_tx));

    let wait_result =
        tokio::time::timeout(Duration::from_secs(clamped_timeout), child.wait()).await;

    let (exit_code, timed_out) = match wait_result {
        Ok(status_res) => {
            let status = status_res.context("Failed waiting on child process")?;
            (status.code(), false)
        }
        Err(_) => {
            kill_process_group(&mut child).await;
            (None, true)
        }
    };

    let stdout = tokio::time::timeout(Duration::from_millis(250), stdout_task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();
    let stderr = tokio::time::timeout(Duration::from_millis(250), stderr_task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();

    Ok(ToolOutput {
        exit_code,
        timed_out,
        stdout,
        stderr,
    })
}
