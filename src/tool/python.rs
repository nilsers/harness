use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::subprocess::{configure_sandboxed_command, kill_process_group};
use super::{truncate_output, ToolOutput, MAX_TIMEOUT_SECS};

/// Persistent stateful Python 3 REPL subprocess for `execute_code`.
/// Variables and imports survive across calls; killed and respawned cleanly on timeout or reset.
pub struct PythonSession {
    workdir: PathBuf,
    worker: Option<PythonWorker>,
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
}

const PYTHON_DRIVER: &str = r#"
import contextlib, io, json, sys, traceback

class _BoundedStream(io.TextIOBase):
    def __init__(self, limit):
        self._limit = max(64, int(limit))
        self._head_limit = self._limit // 2
        self._tail_limit = self._limit - self._head_limit
        self._head = []
        self._head_len = 0
        self._tail = ""
        self._total = 0

    def write(self, s):
        if not isinstance(s, str):
            s = str(s)
        n = len(s)
        self._total += n
        if self._head_len < self._head_limit:
            rem = self._head_limit - self._head_len
            take = s[:rem]
            self._head.append(take)
            self._head_len += len(take)
            s = s[rem:]
        if s and self._tail_limit > 0:
            if len(s) >= self._tail_limit:
                self._tail = s[-self._tail_limit:]
            else:
                combined = self._tail + s
                self._tail = combined[-self._tail_limit:]
        return n

    def flush(self):
        pass

    def getvalue(self):
        head = "".join(self._head)
        if self._total <= self._limit:
            return head + self._tail
        omitted = max(0, self._total - len(head) - len(self._tail))
        return f"{head}\n... [truncated {omitted} chars] ...\n{self._tail}"

_real_stdout = sys.stdout
_globals = {"__name__": "__main__"}

for _raw in sys.stdin:
    _raw = _raw.strip()
    if not _raw:
        continue
    _req = json.loads(_raw)
    _code = _req.get("code", "")
    _limit = _req.get("max_output_bytes", 32768)
    _out = _BoundedStream(_limit)
    _err = _BoundedStream(_limit)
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
    _resp = json.dumps({
        "exit_code": _exit_code,
        "stdout": _out.getvalue(),
        "stderr": _err.getvalue(),
    })
    _real_stdout.write(_resp + "\n")
    _real_stdout.flush()
"#;

impl PythonSession {
    pub fn new(workdir: PathBuf) -> Self {
        Self {
            workdir,
            worker: None,
        }
    }

    pub fn reset(&mut self) {
        self.worker = None;
    }

    fn ensure_worker(&mut self) -> Result<&mut PythonWorker> {
        if self.worker.is_none() {
            let mut cmd = Command::new("python3");
            cmd.args(["-u", "-c", PYTHON_DRIVER])
                .current_dir(&self.workdir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            configure_sandboxed_command(&mut cmd);

            let mut child = cmd.spawn().with_context(|| {
                format!(
                    "Failed to spawn persistent python3 worker in {}",
                    self.workdir.display()
                )
            })?;

            let stdin = child.stdin.take().expect("stdin piped");
            let stdout = BufReader::new(child.stdout.take().expect("stdout piped"));
            self.worker = Some(PythonWorker {
                child,
                stdin,
                stdout,
            });
        }
        Ok(self.worker.as_mut().expect("worker initialized"))
    }

    pub async fn execute(
        &mut self,
        code: &str,
        timeout_secs: u64,
        max_output_bytes: usize,
    ) -> Result<ToolOutput> {
        let clamped_timeout = timeout_secs.clamp(1, MAX_TIMEOUT_SECS);
        let req_line = format!(
            "{}\n",
            serde_json::to_string(&json!({
                "code": code,
                "max_output_bytes": max_output_bytes,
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
                // Worker exited unexpectedly (e.g. os._exit). Clear so next call respawns.
                self.worker = None;
                Err(anyhow!("Persistent python3 worker exited unexpectedly"))
            }
            Ok(Ok(_)) => {
                let parsed: WorkerReply = serde_json::from_str(reply_line.trim())
                    .with_context(|| format!("Invalid worker reply: {reply_line}"))?;
                Ok(ToolOutput {
                    exit_code: Some(parsed.exit_code),
                    timed_out: false,
                    stdout: truncate_output(&parsed.stdout, max_output_bytes),
                    stderr: truncate_output(&parsed.stderr, max_output_bytes),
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
                Ok(ToolOutput {
                    exit_code: None,
                    timed_out: true,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }
    }
}
