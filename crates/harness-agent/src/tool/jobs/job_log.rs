use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::session::unix_now;

use super::meta::{
    jobs_dir, list_jobs, load_meta_in, refresh_job_meta_settled_async, write_meta_atomic_in,
    JobCommand, JobMeta, JobState,
};

pub const DEFAULT_JOB_TIMEOUT_SECS: u64 = 3_600;

pub fn poll_job_log(command: &str) -> Option<u64> {
    match parse_job_command(command.trim())? {
        JobCommand::Log { id, .. } => Some(id),
        _ => None,
    }
}

pub fn job_log_len(id: u64) -> Option<u64> {
    let meta = load_meta_in(&jobs_dir(), id)?;
    std::fs::metadata(&meta.log_path).ok().map(|m| m.len())
}

pub(crate) fn log_path_of_in(dir: &Path, id: u64) -> Option<PathBuf> {
    let meta = load_meta_in(dir, id)?;
    let path = PathBuf::from(&meta.log_path);
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

pub(crate) fn tail_bytes(path: &Path, tail: usize) -> Option<String> {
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

pub async fn kill_job_in(dir: &Path, id: u64) -> Result<(), String> {
    let Some(meta) = load_meta_in(dir, id) else {
        return Err(format!("job {id} not found"));
    };
    if !meta.state.is_running() {
        return Err(format!("job {id} is not running ({})", meta.state.label()));
    }
    // Persist `Killed` BEFORE signalling the process group so the monitor task
    // observes `Killed` upon wait completion and does not overwrite it with `Done`.
    let mut updated = meta.clone();
    updated.state = JobState::Killed;
    updated.finished_at = Some(unix_now());
    write_meta_atomic_in(dir, &updated);
    kill_group(meta.pid).await;
    Ok(())
}

pub async fn kill_job(id: u64) -> Result<(), String> {
    kill_job_in(&jobs_dir(), id).await
}

pub async fn wait_job_in(dir: &Path, id: u64, timeout: Duration) -> Result<JobMeta, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    let meta = load_meta_in(dir, id).ok_or_else(|| format!("job {id} not found"))?;
    let mut settled = refresh_job_meta_settled_async(dir, meta, deadline).await;
    while settled.state.is_running() {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(settled);
        }
        let next = deadline.min(now + Duration::from_millis(100));
        tokio::time::sleep_until(next).await;
        settled = refresh_job_meta_settled_async(dir, settled, deadline).await;
    }
    Ok(settled)
}

pub fn format_list(jobs: &[JobMeta]) -> String {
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

pub async fn read_job_log_in(dir: &Path, id: u64, tail: usize) -> String {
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
    let timeout = Duration::from_secs(timeout_secs.clamp(1, crate::tool::MAX_TIMEOUT_SECS));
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
                        .clamp(1, crate::tool::MAX_TIMEOUT_SECS);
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
