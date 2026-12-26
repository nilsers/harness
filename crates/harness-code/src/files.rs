//! Workspace file access helpers: path normalization, traversal guards,
//! and UTF-8 boundary safe line/slice extraction.

use std::io::Read;
use std::path::{Component, Path};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};

use super::treesitter::language_for_path;

/// Hard cap for parsing any single file.
pub const MAX_PARSE_FILE_BYTES: usize = 1024 * 1024;

/// Default cap for reading a workspace file as text.
pub const DEFAULT_FILE_READ_BYTES: usize = 2 * 1024 * 1024;

/// Hard cap for enumerated workspace files.
pub const MAX_WORKSPACE_FILES: usize = 20000;

/// Timeout for the `git ls-files` enumeration command.
const GIT_LIST_TIMEOUT: Duration = Duration::from_secs(5);

/// Directory names skipped by the fallback workspace walker.
pub const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".venv",
    "__pycache__",
    ".harness",
    ".cache",
    ".next",
    ".nuxt",
    ".idea",
    ".vscode",
    "vendor",
];

/// Normalize a workspace-relative path: `\` → `/`, strip leading `./`,
/// reject absolute paths and `..` traversal components.
pub fn normalize_rel_path(path: &str) -> Result<String> {
    let replaced = path.replace('\\', "/");
    let candidate = replaced.strip_prefix("./").unwrap_or(&replaced);
    let candidate = candidate.trim_start_matches('/');
    if Path::new(&replaced).is_absolute() {
        bail!("absolute paths are not allowed: {path}");
    }
    let mut cleaned = String::new();
    let mut saw_component = false;
    for component in Path::new(candidate).components() {
        match component {
            Component::Normal(part) => {
                if saw_component {
                    cleaned.push('/');
                }
                cleaned.push_str(&part.to_string_lossy());
                saw_component = true;
            }
            Component::CurDir => {}
            Component::ParentDir => bail!("path traversal is not allowed: {path}"),
            Component::Prefix(..) | Component::RootDir => {
                bail!("absolute paths are not allowed: {path}")
            }
        }
    }
    if cleaned.is_empty() {
        bail!("empty or invalid path: {path}");
    }
    Ok(cleaned)
}

/// Read a workspace file with a size cap and boundary check.
pub fn read_workspace_file(workdir: &Path, rel_path: &str, max_bytes: usize) -> Result<String> {
    let rel = normalize_rel_path(rel_path)?;
    let full = workdir.join(&rel);
    let metadata = std::fs::metadata(&full)
        .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", full.display()))?;
    if metadata.len() as usize > max_bytes {
        bail!(
            "{} is too large to parse ({} bytes > {max_bytes} byte cap)",
            rel,
            metadata.len()
        );
    }
    let bytes =
        std::fs::read(&full).map_err(|e| anyhow::anyhow!("cannot read {}: {e}", full.display()))?;
    String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("{rel} is not valid UTF-8 text"))
}

/// Slice a line to at most `max_bytes`, never splitting a UTF-8 character.
pub fn slice_utf8_safe(line: &str, max_bytes: usize) -> &str {
    if line.len() <= max_bytes {
        return line;
    }
    let mut end = max_bytes.min(line.len());
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    &line[..end]
}

/// Extract 1-based inclusive lines with `cat -n` style numbering.
/// Returns the numbered text and the number of omitted lines.
pub fn extract_numbered_lines(
    content: &str,
    start_line: usize,
    end_line: usize,
    max_lines: usize,
) -> (String, usize) {
    if start_line == 0 || end_line < start_line {
        return (String::new(), 0);
    }
    let mut out = String::new();
    let mut emitted = 0usize;
    let mut omitted = 0usize;
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        if line_no < start_line {
            continue;
        }
        if line_no > end_line {
            break;
        }
        if emitted >= max_lines {
            omitted += 1;
            continue;
        }
        out.push_str(&format!("{line_no:>6} │ {}\n", slice_utf8_safe(line, 500)));
        emitted += 1;
    }
    (out, omitted)
}

/// Line number of a 0-based byte offset (1-based result).
pub fn line_of_offset(content: &str, offset: usize) -> usize {
    let offset = offset.min(content.len());
    let mut line = 1;
    for (idx, ch) in content.char_indices() {
        if idx >= offset {
            break;
        }
        if ch == '\n' {
            line += 1;
        }
    }
    line
}

/// Column (1-based, in chars) of a 0-based byte offset within its line.
pub fn column_of_offset(content: &str, offset: usize) -> usize {
    let offset = offset.min(content.len());
    let line_start = content[..offset]
        .rfind('\n')
        .map(|idx| idx + 1)
        .unwrap_or(0);
    content[line_start..offset].chars().count() + 1
}

/// Enumerate supported workspace files. Uses `git ls-files` when the
/// workspace lives inside a git repository (honoring `.gitignore`), with a
/// bounded recursive walk as fallback. Results are sorted deterministically.
pub fn list_workspace_files(
    workdir: &Path,
    scope_rel: Option<&str>,
    max_files: usize,
) -> Result<Vec<String>> {
    let scope = match scope_rel {
        Some(scope) => Some(normalize_rel_path(scope)?),
        None => None,
    };
    let git_files = git_ls_files(workdir, scope.as_deref(), max_files);
    let mut files = match git_files {
        Some(files) => files,
        None => fallback_walk(workdir, scope.as_deref(), max_files)?,
    };
    let excludes = super::corpus::workspace_excludes(workdir);
    files.retain(|path| {
        language_for_path(path).is_some() && !super::corpus::is_excluded(path, &excludes)
    });
    files.dedup();
    files.sort();
    files.truncate(max_files.min(MAX_WORKSPACE_FILES));
    Ok(files)
}

/// `git ls-files -z --cached --others --exclude-standard`, or `None` when
/// git is unavailable or the workspace is not inside a repository.
fn git_ls_files(workdir: &Path, scope: Option<&str>, max_files: usize) -> Option<Vec<String>> {
    let mut cmd = Command::new("git");
    cmd.current_dir(workdir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_CONFIG_GLOBAL")
        .env_remove("GIT_CONFIG_SYSTEM")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_LFS_PATH")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ]);
    if let Some(scope) = scope {
        cmd.arg("--").arg(scope);
    }
    let output = run_captured(cmd, GIT_LIST_TIMEOUT)?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    let mut files = Vec::new();
    for entry in raw.split('\0') {
        if entry.is_empty() {
            continue;
        }
        if files.len() >= max_files.min(MAX_WORKSPACE_FILES) {
            break;
        }
        match normalize_rel_path(entry) {
            Ok(path) => files.push(path),
            Err(_) => continue,
        }
    }
    Some(files)
}

/// Bounded recursive fallback walk for non-git directories.
fn fallback_walk(workdir: &Path, scope: Option<&str>, max_files: usize) -> Result<Vec<String>> {
    let root = match scope {
        Some(scope) => workdir.join(scope),
        None => workdir.to_path_buf(),
    };
    if !root.is_dir() {
        bail!("{} is not a directory", root.display());
    }
    let mut files = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let read = std::fs::read_dir(&dir)
            .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", dir.display()))?;
        let mut entries = Vec::new();
        for entry in read {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            entries.push(entry);
        }
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if SKIP_DIRS.iter().any(|skip| *skip == name) {
                    continue;
                }
                if name.starts_with('.') {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !path.is_file() {
                continue;
            }
            let rel = path
                .strip_prefix(workdir)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"));
            match normalize_rel_path(&rel) {
                Ok(rel) => {
                    if files.len() < max_files.min(MAX_WORKSPACE_FILES) {
                        files.push(rel);
                    }
                }
                Err(_) => continue,
            }
        }
    }
    Ok(files)
}

const MAX_CAPTURED_PIPE_BYTES: usize = 16 * 1024 * 1024;
const PIPE_JOIN_GRACE: Duration = Duration::from_millis(250);

fn drain_pipe_bounded<R: Read>(mut pipe: R, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let keep = n.min(max_bytes - out.len());
                    out.extend_from_slice(&chunk[..keep]);
                }
            }
        }
    }
    out
}

/// Run a command with captured output and a wall-clock deadline.
///
/// Drains stdout and stderr concurrently on dedicated threads so children that
/// write more than the OS pipe buffer (~64 KiB) never deadlock before exiting.
fn run_captured(mut cmd: Command, timeout: Duration) -> Option<std::process::Output> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().ok()?;
    let child_pid = child.id();
    let stdout_done = Arc::new(AtomicBool::new(false));
    let stderr_done = Arc::new(AtomicBool::new(false));
    let stdout_handle = child.stdout.take().map(|pipe| {
        let done = Arc::clone(&stdout_done);
        std::thread::spawn(move || {
            let bytes = drain_pipe_bounded(pipe, MAX_CAPTURED_PIPE_BYTES);
            done.store(true, Ordering::Release);
            bytes
        })
    });
    if stdout_handle.is_none() {
        stdout_done.store(true, Ordering::Release);
    }
    let stderr_handle = child.stderr.take().map(|pipe| {
        let done = Arc::clone(&stderr_done);
        std::thread::spawn(move || {
            let bytes = drain_pipe_bounded(pipe, MAX_CAPTURED_PIPE_BYTES);
            done.store(true, Ordering::Release);
            bytes
        })
    });
    if stderr_handle.is_none() {
        stderr_done.store(true, Ordering::Release);
    }
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let grace_deadline = Instant::now() + PIPE_JOIN_GRACE;
                while !(stdout_done.load(Ordering::Acquire) && stderr_done.load(Ordering::Acquire))
                {
                    if Instant::now() >= grace_deadline {
                        // A background grandchild kept stdout/stderr open after
                        // the direct child exited; tear down the process group so
                        // pipe reader threads always finish promptly.
                        crate::process::kill_process_group_sync(child_pid);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                let stdout = stdout_handle
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                let stderr = stderr_handle
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                return Some(std::process::Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    crate::process::kill_process_group_sync(child_pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = stdout_handle {
                        let _ = h.join();
                    }
                    if let Some(h) = stderr_handle {
                        let _ = h.join();
                    }
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                crate::process::kill_process_group_sync(child_pid);
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_captured_drains_large_stdout_and_stderr_without_deadlock() {
        let mut cmd = Command::new("python3");
        cmd.args([
            "-c",
            "import sys; sys.stdout.write('a'*140000); sys.stderr.write('b'*140000)",
        ]);
        let output = match run_captured(cmd, Duration::from_secs(5)) {
            Some(out) => out,
            None => panic!("run_captured timed out or failed on large pipe output"),
        };
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 140_000);
        assert_eq!(output.stderr.len(), 140_000);
    }
}
