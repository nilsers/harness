//! Stdio transport for MCP servers: process spawn, JSON-RPC over stdio,
//! and the reader/stderr/reaper loops.

use anyhow::anyhow;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStderr, ChildStdin};
use tokio::sync::oneshot;

use super::types::{RpcError, ServerHealth};
use crate::client::metadata::modern_params_for;
use harness_code::debug_log;

pub(crate) const STDIO_MCP_PROTOCOL_VERSION: &str = "2024-11-05";
pub(crate) const CLIENT_INFO_NAME: &str = "harness";
pub(crate) const MAX_TOOLS_LIST_PAGES: usize = 32;
const MAX_STDERR_LINES: usize = 8;
const MAX_STDERR_LINE_BYTES: usize = 256;

pub(crate) struct PendingRequest {
    pub(crate) tx: std::sync::Mutex<Option<oneshot::Sender<std::result::Result<Value, RpcError>>>>,
}

#[derive(Default)]
pub(crate) struct PendingState {
    pub(crate) closed: bool,
    pub(crate) entries: std::collections::HashMap<u64, PendingRequest>,
}

pub(crate) type PendingMap = std::sync::Arc<std::sync::Mutex<PendingState>>;

pub(crate) type ProgressTokens =
    std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>;

pub(crate) struct ServerSession {
    pub(crate) pending: PendingMap,
    pub(crate) tools_list_changed: Arc<AtomicBool>,
    pub(crate) reader_dead: Arc<AtomicBool>,
}
pub(crate) type StderrTail = std::sync::Arc<std::sync::Mutex<VecDeque<String>>>;

pub(crate) struct StdioConnection {
    /// Protocol version reported by the server in `initialize`.
    pub(crate) protocol_version: Option<String>,
    pub(crate) modern: bool,
    pub(crate) stdin: ChildStdin,
    pub(crate) reader_done: tokio::task::JoinHandle<()>,
    pub(crate) stderr_done: tokio::task::JoinHandle<()>,
    pub(crate) reaper: tokio::task::JoinHandle<()>,
    pub(crate) pending: PendingMap,
    pub(crate) progress_tokens: ProgressTokens,
    pub(crate) reader_dead: Arc<AtomicBool>,
    pub(crate) poisoned: bool,
    pub(crate) next_id: u64,
}
pub(crate) async fn stderr_loop(name: String, stderr: ChildStderr, tail: StderrTail) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let clipped = truncate_utf8_prefix(trimmed, MAX_STDERR_LINE_BYTES);
        debug_log::log("mcp.stderr", &format!("server={name} {clipped}"));
        if let Ok(mut guard) = tail.lock() {
            if guard.len() >= MAX_STDERR_LINES {
                guard.pop_front();
            }
            guard.push_back(clipped);
        }
    }
}

pub(crate) fn format_error_with_stderr(base: &str, tail: &StderrTail) -> String {
    let suffix = tail
        .lock()
        .ok()
        .and_then(|g| g.back().cloned())
        .filter(|s| !s.is_empty());
    match suffix {
        Some(last_line) if !base.contains(&last_line) => format!("{base} (stderr: {last_line})"),
        _ => base.to_string(),
    }
}

pub(crate) fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    if max_bytes < 3 {
        return s[..crate::floor_char_boundary(s, max_bytes)].to_string();
    }
    // Reserve 3 bytes for the ellipsis so the result never exceeds max_bytes.
    let end = crate::floor_char_boundary(s, max_bytes - 3);
    format!("{}…", &s[..end])
}
pub(crate) async fn read_loop(
    name: String,
    stdout: tokio::process::ChildStdout,
    session: ServerSession,
    alive: Arc<AtomicBool>,
    health: Arc<std::sync::Mutex<ServerHealth>>,
    stderr_tail: StderrTail,
    progress_tokens: ProgressTokens,
) {
    let ServerSession {
        pending,
        tools_list_changed,
        reader_dead,
    } = &session;
    let mut lines = BufReader::new(stdout).lines();
    let mut disconnect_reason = "connection closed by server".to_string();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(&line) {
                    Ok(msg) => {
                        if let Some(method) = msg.get("method").and_then(Value::as_str) {
                            // Messages with `"method"` are notifications or server-initiated requests,
                            // never client-request responses; never match them against `pending`.
                            if msg.get("id").is_none() {
                                match method {
                                    "notifications/progress" => {
                                        log_progress_notification(&name, &msg, &progress_tokens);
                                    }
                                    "notifications/tools/list_changed" => {
                                        tools_list_changed.store(true, Ordering::Relaxed);
                                    }
                                    _ => {}
                                }
                            } else {
                                debug_log::log(
                                    "mcp.protocol",
                                    &format!("server={name} ignored unsupported server request '{method}'"),
                                );
                            }
                            continue;
                        }
                        let Some(id) = msg.get("id").and_then(Value::as_u64) else {
                            continue;
                        };
                        let entry_opt = pending
                            .lock()
                            .ok()
                            .and_then(|mut guard| guard.entries.remove(&id));
                        if let Some(entry) = entry_opt {
                            let result = parse_jsonrpc_envelope(&msg);
                            if let Ok(mut slot) = entry.tx.lock() {
                                if let Some(tx) = slot.take() {
                                    let _ = tx.send(result);
                                }
                            }
                        }
                    }
                    Err(err) => {
                        debug_log::log(
                            "mcp.protocol",
                            &format!("server={name} invalid JSON line: {err}"),
                        );
                    }
                }
            }
            Ok(None) => break,
            Err(err) => {
                disconnect_reason = format!("stdout read error: {err}");
                debug_log::log("mcp.protocol", &format!("server={name} read error: {err}"));
                break;
            }
        }
    }

    reader_dead.store(true, Ordering::Release);
    {
        let mut h = health.lock().unwrap_or_else(|e| e.into_inner());
        let was_alive = alive.swap(false, Ordering::AcqRel);
        if was_alive && matches!(*h, ServerHealth::Up) {
            let detailed = format_error_with_stderr(&disconnect_reason, &stderr_tail);
            *h = ServerHealth::Down(detailed);
        }
    }

    if let Ok(mut guard) = pending.lock() {
        guard.closed = true;
        for (_, entry) in guard.entries.drain() {
            if let Ok(mut slot) = entry.tx.lock() {
                if let Some(tx) = slot.take() {
                    let _ = tx.send(Err(RpcError::Transport(anyhow!(
                        "MCP server '{name}' closed the connection"
                    ))));
                }
            }
        }
    }
}

fn log_progress_notification(server: &str, msg: &Value, progress_tokens: &ProgressTokens) {
    let params = msg.get("params");
    let token = params
        .and_then(|p| p.get("progressToken"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let known = token.is_empty()
        || progress_tokens
            .lock()
            .map(|guard| guard.contains(token))
            .unwrap_or(false);
    if !known {
        debug_log::log(
            "mcp.progress",
            &format!("server={server} unknown progressToken {token:?}"),
        );
        return;
    }
    let progress = params
        .and_then(|p| p.get("progress"))
        .and_then(Value::as_f64);
    let total = params.and_then(|p| p.get("total")).and_then(Value::as_f64);
    let message = params
        .and_then(|p| p.get("message"))
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty());
    let pct = match (progress, total) {
        (Some(p), Some(t)) if t > 0.0 => format!(" {:.0}%", p / t * 100.0),
        _ => String::new(),
    };
    debug_log::log(
        "mcp.progress",
        &format!(
            "server={server} token={token} progress={} total={}{}{}",
            progress
                .map(|p| p.to_string())
                .unwrap_or_else(|| "-".to_string()),
            total
                .map(|t| t.to_string())
                .unwrap_or_else(|| "-".to_string()),
            pct,
            message.map(|m| format!(" {m}")).unwrap_or_default()
        ),
    );
}

pub(crate) fn parse_jsonrpc_envelope(msg: &Value) -> std::result::Result<Value, RpcError> {
    if let Some(err) = msg.get("error") {
        Err(RpcError::Protocol {
            code: err.get("code").and_then(Value::as_i64),
            message: err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            data: err.get("data").cloned(),
        })
    } else {
        match msg.get("result") {
            Some(v) => Ok(v.clone()),
            None => Err(RpcError::Protocol {
                code: None,
                message: "MCP response missing result".to_string(),
                data: None,
            }),
        }
    }
}
pub(crate) async fn abort_stdio_connection(mut conn: StdioConnection) {
    conn.reader_dead.store(true, Ordering::Release);
    conn.reader_done.abort();
    conn.stderr_done.abort();
    conn.reaper.abort();
    let _ = conn.stdin.shutdown().await;
    if let Ok(mut guard) = conn.pending.lock() {
        guard.closed = true;
        for (_, pending) in guard.entries.drain() {
            if let Ok(mut slot) = pending.tx.lock() {
                if let Some(tx) = slot.take() {
                    let _ = tx.send(Err(RpcError::Transport(anyhow!("MCP server killed"))));
                }
            }
        }
    }
    if let Ok(mut tokens) = conn.progress_tokens.lock() {
        tokens.clear();
    }
}

struct StdioRequestGuard {
    id: u64,
    pending: PendingMap,
    progress_token: Option<String>,
    progress_tokens: ProgressTokens,
}

impl Drop for StdioRequestGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.pending.lock() {
            guard.entries.remove(&self.id);
        }
        if let Some(token) = self.progress_token.take() {
            if let Ok(mut tokens) = self.progress_tokens.lock() {
                tokens.remove(&token);
            }
        }
    }
}

pub(crate) async fn stdio_send_request(
    conn: &mut StdioConnection,
    method: &str,
    mut params: Value,
    timeout: Duration,
) -> std::result::Result<Value, RpcError> {
    if conn.poisoned {
        return Err(RpcError::Transport(anyhow!(
            "MCP stdio connection framing is poisoned after a prior write failure or cancellation"
        )));
    }
    let id = conn.next_id;
    conn.next_id += 1;
    let progress_token = if conn.modern {
        let version = conn
            .protocol_version
            .as_deref()
            .unwrap_or(crate::client::metadata::MODERN_PROTOCOL_VERSION);
        let token = format!("harness-{id}");
        params = modern_params_for(version, params, Some(token.clone()));
        Some(token)
    } else {
        None
    };

    let payload = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    let mut frame = serde_json::to_string(&payload).map_err(|e| RpcError::Transport(e.into()))?;
    frame.push('\n');

    let (tx, rx) = oneshot::channel();
    {
        let mut guard = conn.pending.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return Err(RpcError::Transport(anyhow!(
                "MCP server closed the connection"
            )));
        }
        guard.entries.insert(
            id,
            PendingRequest {
                tx: std::sync::Mutex::new(Some(tx)),
            },
        );
    }
    if let Some(ref token) = progress_token {
        if let Ok(mut guard) = conn.progress_tokens.lock() {
            guard.insert(token.clone());
        }
    }
    let _cleanup_guard = StdioRequestGuard {
        id,
        pending: Arc::clone(&conn.pending),
        progress_token,
        progress_tokens: Arc::clone(&conn.progress_tokens),
    };

    // Mark poisoned across the single NDJSON write_all so cancellation or partial
    // write can never corrupt a subsequent request on the same pipe.
    conn.poisoned = true;
    if let Err(err) = conn.stdin.write_all(frame.as_bytes()).await {
        return Err(RpcError::Transport(
            anyhow!(err).context("failed to write MCP request"),
        ));
    }
    let _ = conn.stdin.flush().await;
    conn.poisoned = false;

    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err(RpcError::Transport(anyhow!(
            "MCP server closed the connection"
        ))),
        Err(_) => Err(RpcError::Transport(anyhow!(
            "MCP request '{method}' timed out after {}s",
            timeout.as_secs()
        ))),
    }
}

pub(crate) async fn stdio_send_notification(
    conn: &mut StdioConnection,
    method: &str,
    params: Value,
) {
    if conn.poisoned {
        return;
    }
    let payload = json!({"jsonrpc": "2.0", "method": method, "params": params});
    if let Ok(mut frame) = serde_json::to_string(&payload) {
        frame.push('\n');
        conn.poisoned = true;
        if conn.stdin.write_all(frame.as_bytes()).await.is_ok() {
            let _ = conn.stdin.flush().await;
            conn.poisoned = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_utf8_prefix_respects_small_limits() {
        assert_eq!(truncate_utf8_prefix("hello", 0), "");
        assert_eq!(truncate_utf8_prefix("hello", 1), "h");
        assert_eq!(truncate_utf8_prefix("hello", 2), "he");
        assert_eq!(truncate_utf8_prefix("hello", 3), "…");
        assert_eq!(truncate_utf8_prefix("héllo", 2), "h");
        assert_eq!(truncate_utf8_prefix("hello", 10), "hello");
        for max in 0..=6 {
            assert!(truncate_utf8_prefix("日本語テスト", max).len() <= max);
        }
    }
}
