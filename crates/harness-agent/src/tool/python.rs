#![allow(clippy::unwrap_used, clippy::expect_used)]

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::ipc::{HostIpcHandler, HostIpcServer};
use super::subprocess::{configure_sandboxed_command, kill_process_group};
use super::{spill_log_dir, truncate_output, ToolOutput, MAX_SPILL_BYTES, MAX_TIMEOUT_SECS};

fn harness_exe_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(std::path::Path::to_path_buf)
}

/// Path of the installed `harness` binary: the real binary when the current
/// exe is one (integration runs), otherwise a sibling in the exe directory.
fn harness_exe_env() -> std::ffi::OsString {
    let empty = std::ffi::OsString::new();
    let Ok(current) = std::env::current_exe() else {
        return empty;
    };
    let is_real_binary = current.file_stem().is_some_and(|stem| stem == "harness");
    let candidates: Vec<std::path::PathBuf> = if is_real_binary {
        vec![current.clone()]
    } else {
        let mut dirs = Vec::new();
        let mut dir = current.parent();
        while let Some(candidate) = dir {
            dirs.push(candidate.join("harness"));
            dir = candidate.parent();
        }
        dirs
    };
    for path in candidates {
        if path.is_file() {
            return std::ffi::OsString::from(path);
        }
    }
    empty
}

pub struct PythonSession {
    workdir: PathBuf,
    worker: Option<PythonWorker>,
    host_handler: Option<Arc<dyn HostIpcHandler>>,
    ipc_server: Option<HostIpcServer>,
}

struct PythonWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Drop for PythonWorker {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &format!("-{pid}")])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

#[derive(Deserialize)]
struct WorkerReply {
    exit_code: i32,
    stdout: String,
    stderr: String,
    #[serde(default)]
    stdout_spill_path: Option<String>,
    #[serde(default)]
    stderr_spill_path: Option<String>,
    #[serde(default)]
    attached_images: Vec<String>,
}

pub struct PythonExecOutcome {
    pub output: ToolOutput,
    pub attached_images: Vec<PathBuf>,
}

/// Preloaded `harness` (`h`) Python API, embedded at compile time.
const HARNESS_API_PY: &str = include_str!("harness_api.py");

const PYTHON_DRIVER: &str = r#"
import collections, contextlib, io, json, os, sys, time, traceback

_spill_seq = 0

class _BoundedStream(io.TextIOBase):
    def __init__(self, limit, spill_dir=None, spill_label="python", max_spill_bytes=10485760):
        self._limit = max(64, int(limit))
        self._head_limit = self._limit // 2
        self._tail_limit = self._limit - self._head_limit
        self._head = []
        self._head_len = 0
        self._tail = collections.deque()
        self._tail_len = 0
        self._total = 0
        self._spill_dir = spill_dir
        self._spill_label = spill_label
        self._max_spill_bytes = int(max_spill_bytes)
        self._spill_file = None
        self._spill_path = None
        self._spill_attempted = False
        self._spill_written = 0
        self._spill_capped = False

    def _write_spill(self, s):
        if self._spill_file is None or self._spill_capped or not s:
            return
        data = s.encode("utf-8", errors="replace")
        rem = self._max_spill_bytes - self._spill_written
        if rem <= 0:
            self._spill_file.write(b"\n... [spill log capped at 10 MiB] ...\n")
            self._spill_capped = True
            return
        if len(data) <= rem:
            self._spill_file.write(data)
            self._spill_written += len(data)
        else:
            self._spill_file.write(data[:rem])
            self._spill_written += rem
            self._spill_file.write(b"\n... [spill log capped at 10 MiB] ...\n")
            self._spill_capped = True

    def _open_spill(self):
        global _spill_seq
        self._spill_attempted = True
        if not self._spill_dir:
            return
        try:
            os.makedirs(self._spill_dir, exist_ok=True)
            _spill_seq += 1
            fname = f"{int(time.time())}-{os.getpid()}-{_spill_seq}-{self._spill_label}.log"
            path = os.path.join(self._spill_dir, fname)
            self._spill_file = open(path, "wb")
            self._spill_path = path
        except OSError:
            self._spill_file = None
            self._spill_path = None

    def write(self, s):
        if not isinstance(s, str):
            s = str(s)
        n = len(s)
        next_total = self._total + n
        if next_total > self._limit:
            if self._spill_file is not None:
                self._write_spill(s)
            elif not self._spill_attempted:
                self._open_spill()
                if self._spill_file is not None:
                    self._write_spill("".join(self._head))
                    self._write_spill("".join(self._tail))
                    self._write_spill(s)
        self._total = next_total
        if self._head_len < self._head_limit:
            rem = self._head_limit - self._head_len
            take = s[:rem]
            self._head.append(take)
            self._head_len += len(take)
            s = s[rem:]
        if s and self._tail_limit > 0:
            if len(s) >= self._tail_limit:
                self._tail.clear()
                trimmed = s[-self._tail_limit:]
                self._tail.append(trimmed)
                self._tail_len = len(trimmed)
            else:
                self._tail.append(s)
                self._tail_len += len(s)
                while self._tail_len > self._tail_limit:
                    excess = self._tail_len - self._tail_limit
                    first = self._tail[0]
                    if len(first) <= excess:
                        self._tail.popleft()
                        self._tail_len -= len(first)
                    else:
                        self._tail[0] = first[excess:]
                        self._tail_len -= excess
        return n

    def flush(self):
        if self._spill_file is not None:
            try:
                self._spill_file.flush()
            except OSError:
                pass

    def close_spill(self):
        if self._spill_file is not None:
            try:
                self._spill_file.close()
            except OSError:
                pass
            self._spill_file = None

    def getvalue(self):
        head = "".join(self._head)
        tail = "".join(self._tail)
        if self._total <= self._limit:
            return head + tail
        omitted = max(0, self._total - len(head) - len(tail))
        if self._spill_path:
            return f"{head}\n... [truncated {omitted} chars; full output: {self._spill_path}] ...\n{tail}"
        return f"{head}\n... [truncated {omitted} chars] ...\n{tail}"

_real_stdout = sys.stdout
_globals = {"__name__": "__main__"}

HARNESS_API_SOURCE = os.environ.get("HARNESS_API_SOURCE", "")
import types as _types
try:
    _h = _types.ModuleType("harness_api")
    _h.__dict__["__name__"] = "harness_api"
    sys.modules["harness_api"] = _h
    exec(compile(HARNESS_API_SOURCE, "harness_api.py", "exec"), _h.__dict__, _h.__dict__)
except BaseException as _exc:
    _h = None
    _real_stdout.write(f"harness API preload failed: {_exc}\n")
if _h is not None:
    _globals["h"] = _h
    _globals["harness"] = _h

for _raw in sys.stdin:
    _raw = _raw.strip()
    if not _raw:
        continue
    _req = json.loads(_raw)
    _code = _req.get("code", "")
    _limit = _req.get("max_output_bytes", 32768)
    _spill_dir = _req.get("spill_dir")
    _max_spill = _req.get("max_spill_bytes", 10485760)
    _out = _BoundedStream(_limit, _spill_dir, "python-stdout", _max_spill)
    _err = _BoundedStream(_limit, _spill_dir, "python-stderr", _max_spill)
    if _h is not None and hasattr(_h, "_attached_images"):
        _h._attached_images.clear()
    _exit_code = 0
    try:
        with contextlib.redirect_stdout(_out), contextlib.redirect_stderr(_err):
            exec(compile(_code, "<execute_code>", "exec"), _globals)
    except SystemExit as _e:
        if isinstance(_e.code, int):
            _exit_code = _e.code
        elif _e.code is None:
            _exit_code = 0
        else:
            _err.write(f"{_e.code}\n")
            _exit_code = 1
    except BaseException:
        traceback.print_exc(file=_err)
        _exit_code = 1
    _out.close_spill()
    _err.close_spill()
    _attached = []
    if _h is not None and hasattr(_h, "_attached_images"):
        _attached = list(_h._attached_images)
        _h._attached_images.clear()
    _resp = json.dumps({
        "exit_code": _exit_code,
        "stdout": _out.getvalue(),
        "stderr": _err.getvalue(),
        "stdout_spill_path": _out._spill_path,
        "stderr_spill_path": _err._spill_path,
        "attached_images": _attached,
    })
    _real_stdout.write(_resp + "\n")
    _real_stdout.flush()
"#;

impl PythonSession {
    pub fn new(workdir: PathBuf) -> Self {
        Self {
            workdir,
            worker: None,
            host_handler: None,
            ipc_server: None,
        }
    }

    pub fn set_host_handler(&mut self, handler: Arc<dyn HostIpcHandler>) {
        self.host_handler = Some(handler);
        self.ipc_server = None;
        self.worker = None;
    }

    pub fn reset(&mut self) {
        self.worker = None;
    }

    fn ensure_worker(&mut self) -> Result<&mut PythonWorker> {
        if self.worker.is_none() {
            if self.ipc_server.is_none() {
                if let Some(ref handler) = self.host_handler {
                    self.ipc_server = Some(HostIpcServer::start(Arc::clone(handler))?);
                }
            }
            let mut cmd = Command::new("python3");
            cmd.args(["-u", "-c", PYTHON_DRIVER])
                .env("HARNESS_API_SOURCE", HARNESS_API_PY)
                .env("HARNESS_EXE", harness_exe_env())
                .current_dir(&self.workdir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            if let Some(ref ipc) = self.ipc_server {
                cmd.env("HARNESS_IPC_SOCKET", ipc.socket_path())
                    .env("HARNESS_IPC_TOKEN", ipc.token());
            }
            if let Some(dir) = harness_exe_dir() {
                let existing = std::env::var_os("PATH").unwrap_or_default();
                let dirs = std::env::split_paths(&existing)
                    .filter(|entry| *entry != dir.as_path())
                    .collect::<Vec<_>>();
                let mut paths = vec![dir];
                paths.extend(dirs);
                if let Ok(joined) = std::env::join_paths(paths) {
                    cmd.env("PATH", joined);
                }
            }
            configure_sandboxed_command(&mut cmd);

            let mut child = cmd.spawn().with_context(|| {
                format!(
                    "Failed to spawn persistent python3 worker in {}",
                    self.workdir.display()
                )
            })?;

            let stdin = child.stdin.take().context("worker stdin was not piped")?;
            let stdout =
                BufReader::new(child.stdout.take().context("worker stdout was not piped")?);
            self.worker = Some(PythonWorker {
                child,
                stdin,
                stdout,
            });
        }
        self.worker
            .as_mut()
            .context("python worker not initialized after spawn")
    }

    pub async fn execute(
        &mut self,
        code: &str,
        timeout_secs: u64,
        max_output_bytes: usize,
    ) -> Result<ToolOutput> {
        Ok(self
            .execute_with_images(code, timeout_secs, max_output_bytes)
            .await?
            .output)
    }

    pub async fn execute_with_images(
        &mut self,
        code: &str,
        timeout_secs: u64,
        max_output_bytes: usize,
    ) -> Result<PythonExecOutcome> {
        let clamped_timeout = timeout_secs.clamp(1, MAX_TIMEOUT_SECS);
        let req_line = format!(
            "{}\n",
            serde_json::to_string(&json!({
                "code": code,
                "max_output_bytes": max_output_bytes,
                "spill_dir": spill_log_dir().to_string_lossy(),
                "max_spill_bytes": MAX_SPILL_BYTES,
            }))?
        );

        let worker = self.ensure_worker()?;
        if let Err(err) = worker.stdin.write_all(req_line.as_bytes()).await {
            self.worker = None;
            return Err(err).context("Failed writing to persistent python3 worker");
        }
        if let Err(err) = worker.stdin.flush().await {
            self.worker = None;
            return Err(err).context("Failed flushing persistent python3 worker");
        }

        let mut reply_line = String::new();
        let read_res = tokio::time::timeout(
            Duration::from_secs(clamped_timeout),
            worker.stdout.read_line(&mut reply_line),
        )
        .await;

        match read_res {
            Ok(Ok(0)) => {
                self.worker = None;
                Err(anyhow!("Persistent python3 worker exited unexpectedly"))
            }
            Ok(Ok(_)) => {
                let parsed: WorkerReply = serde_json::from_str(reply_line.trim())
                    .with_context(|| format!("Invalid worker reply: {reply_line}"))?;
                let stdout = finalize_python_stream(
                    &parsed.stdout,
                    parsed.stdout_spill_path.as_deref(),
                    max_output_bytes,
                );
                let stderr = finalize_python_stream(
                    &parsed.stderr,
                    parsed.stderr_spill_path.as_deref(),
                    max_output_bytes,
                );
                Ok(PythonExecOutcome {
                    output: ToolOutput {
                        exit_code: Some(parsed.exit_code),
                        timed_out: false,
                        stdout,
                        stderr,
                    },
                    attached_images: parsed
                        .attached_images
                        .into_iter()
                        .map(PathBuf::from)
                        .collect(),
                })
            }
            Ok(Err(err)) => {
                self.worker = None;
                Err(err).context("Failed reading from persistent python3 worker")
            }
            Err(_) => {
                if let Some(mut w) = self.worker.take() {
                    kill_process_group(&mut w.child).await;
                }
                Ok(PythonExecOutcome {
                    output: ToolOutput {
                        exit_code: None,
                        timed_out: true,
                        stdout: String::new(),
                        stderr: String::new(),
                    },
                    attached_images: Vec::new(),
                })
            }
        }
    }
}

fn finalize_python_stream(text: &str, spill_path: Option<&str>, max_output_bytes: usize) -> String {
    let needs_truncate = match spill_path {
        Some(_) => text.len() > max_output_bytes.saturating_add(256),
        None => text.len() > max_output_bytes,
    };
    if !needs_truncate {
        return text.to_string();
    }
    let mut truncated = truncate_output(text, max_output_bytes);
    if let Some(path) = spill_path {
        if !truncated.contains(path) {
            if !truncated.ends_with('\n') {
                truncated.push('\n');
            }
            truncated.push_str(&format!("[full output: {path}]\n"));
        }
    }
    truncated
}
