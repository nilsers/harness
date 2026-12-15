use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{oneshot, Mutex};

use super::config::{McpServerConfig, McpServerSpec};
use crate::debug_log;
use crate::llm::ToolDefinition;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const CLIENT_INFO_NAME: &str = "harness";

pub struct McpToolCallResult {
    pub is_error: bool,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

impl McpTool {
    pub fn to_tool_definition(&self, prefixed_name: &str) -> ToolDefinition {
        ToolDefinition {
            kind: "function".to_string(),
            function: crate::llm::FunctionDefinition {
                name: prefixed_name.to_string(),
                description: self.description.clone(),
                parameters: self.input_schema.clone(),
            },
        }
    }
}

#[derive(Debug, Clone)]
pub enum McpServerStatus {
    Up { tools: usize },
    Down { error: String },
}

struct PendingRequest {
    tx: std::sync::Mutex<Option<oneshot::Sender<Result<Value>>>>,
}

type PendingMap = std::sync::Arc<std::sync::Mutex<std::collections::HashMap<u64, PendingRequest>>>;

struct ConnectionState {
    stdin: ChildStdin,
    reader_done: tokio::task::JoinHandle<()>,
    reaper: tokio::task::JoinHandle<()>,
    pending: PendingMap,
    next_id: u64,
}

async fn read_loop(name: String, stdout: tokio::process::ChildStdout, pending: PendingMap) {
    let mut lines = BufReader::new(stdout).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(&line) {
                    Ok(msg) => {
                        let Some(id) = msg.get("id").and_then(Value::as_u64) else {
                            continue;
                        };
                        let Ok(guard) = pending.lock() else { continue };
                        if let Some(entry) = guard.get(&id) {
                            let result = if let Some(err) = msg.get("error") {
                                Err(anyhow!(
                                    "MCP error from server '{name}': {}",
                                    err.get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("unknown")
                                ))
                            } else {
                                match msg.get("result") {
                                    Some(v) => Ok(v.clone()),
                                    None => Err(anyhow!("MCP response missing result")),
                                }
                            };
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
                debug_log::log("mcp.protocol", &format!("server={name} read error: {err}"));
                break;
            }
        }
    }
    if let Ok(guard) = pending.lock() {
        for entry in guard.values() {
            if let Ok(mut slot) = entry.tx.lock() {
                if let Some(tx) = slot.take() {
                    let _ = tx.send(Err(anyhow!("MCP server '{name}' closed the connection")));
                }
            }
        }
    }
}

pub struct McpServer {
    config: McpServerConfig,
    state: Mutex<Option<ConnectionState>>,
    tools: Mutex<Vec<McpTool>>,
    child_pid: Mutex<Option<u32>>,
}

impl McpServer {
    pub async fn start(config: McpServerConfig) -> Arc<Self> {
        let name = config.name.clone();
        let timeout = Duration::from_secs(config.timeout_secs);
        let server = Arc::new(Self {
            config,
            state: Mutex::new(None),
            tools: Mutex::new(Vec::new()),
            child_pid: Mutex::new(None),
        });

        let spawn = async {
            let McpServerSpec::Stdio { command, args, env } = &server.config.spec;
            let mut cmd = Command::new(command);
            cmd.args(args)
                .envs(env.iter())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let mut child = cmd.spawn().context("failed to spawn MCP server")?;
            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| anyhow!("MCP server has no stdin"))?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| anyhow!("MCP server has no stdout"))?;
            let pid = child.id();
            let reaper = tokio::spawn(async move {
                let _ = child.wait().await;
            });

            let pending = std::collections::HashMap::new();
            let pending_for_reader = std::sync::Arc::new(std::sync::Mutex::new(pending));
            let reader_done = tokio::spawn(read_loop(
                name.clone(),
                stdout,
                std::sync::Arc::clone(&pending_for_reader),
            ));

            let mut state = ConnectionState {
                stdin,
                reader_done,
                reaper,
                pending: pending_for_reader,
                next_id: 1,
            };

            let init_params = json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": CLIENT_INFO_NAME, "version": env!("CARGO_PKG_VERSION")}
            });
            let init = send_request(&mut state, "initialize", init_params, timeout).await??;
            debug_log::log(
                "mcp.start",
                &format!(
                    "server={name} initialized: {}",
                    init.get("serverInfo")
                        .map(|v| v.to_string())
                        .unwrap_or_default()
                ),
            );
            send_notification(&mut state, "notifications/initialized", json!({})).await;

            let listed = send_request(
                &mut state,
                "tools/list",
                json!({"cursor": Value::Null}),
                timeout,
            )
            .await??;
            let mut tools = Vec::new();
            if let Some(list) = listed.get("tools").and_then(Value::as_array) {
                for entry in list {
                    let name = entry
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if name.is_empty() {
                        continue;
                    }
                    tools.push(McpTool {
                        name,
                        description: entry
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        input_schema: entry
                            .get("inputSchema")
                            .cloned()
                            .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                    });
                }
            }

            Ok::<_, anyhow::Error>((state, pid, tools))
        };

        match spawn.await {
            Ok((state, pid, tools)) => {
                *server.child_pid.lock().await = pid;
                *server.tools.lock().await = tools;
                *server.state.lock().await = Some(state);
                debug_log::log(
                    "mcp.start",
                    &format!(
                        "server={} started with {} tools",
                        server.config.name,
                        server.tools.lock().await.len()
                    ),
                );
            }
            Err(err) => {
                debug_log::log(
                    "mcp.start",
                    &format!("server={} failed to start: {err:#}", server.config.name),
                );
            }
        }
        server
    }

    pub fn name(&self) -> &str {
        &self.config.name
    }

    pub fn timeout_secs(&self) -> u64 {
        self.config.timeout_secs
    }

    pub fn requires_approval(&self) -> bool {
        self.config.requires_approval
    }

    pub fn read_only(&self) -> bool {
        self.config.read_only
    }

    pub async fn tools(&self) -> Vec<McpTool> {
        self.tools.lock().await.iter().cloned().collect()
    }

    pub fn status(&self) -> McpServerStatus {
        match self.state.try_lock() {
            Ok(guard) if guard.is_some() => McpServerStatus::Up {
                tools: self.tools.try_lock().map(|t| t.len()).unwrap_or(0),
            },
            _ => McpServerStatus::Down {
                error: "server not running".to_string(),
            },
        }
    }

    pub async fn status_async(&self) -> McpServerStatus {
        let _guard = self.state.lock().await;
        if _guard.is_some() {
            McpServerStatus::Up {
                tools: self.tools.lock().await.len(),
            }
        } else {
            McpServerStatus::Down {
                error: "server not running".to_string(),
            }
        }
    }

    pub async fn call(&self, tool: &str, args: Value) -> Result<McpToolCallResult> {
        let timeout = Duration::from_secs(self.config.timeout_secs);
        let mut state = self.state.lock().await;
        let Some(conn) = state.as_mut() else {
            return Err(anyhow!(
                "MCP server '{}' is not running; its tools are unavailable",
                self.config.name
            ));
        };
        let params = json!({"name": tool, "arguments": args});
        let result = send_request(conn, "tools/call", params, timeout).await?;
        match result {
            Ok(value) => Ok(parse_call_result(&value)),
            Err(err) => {
                drop(state);
                self.kill().await;
                Err(err)
            }
        }
    }

    pub async fn kill(&self) {
        if let Some(pid) = *self.child_pid.lock().await {
            #[cfg(unix)]
            {
                let _ = tokio::process::Command::new("kill")
                    .args(["-KILL", &format!("-{pid}")])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            }
        }
        *self.tools.lock().await = Vec::new();
        if let Some(mut conn) = self.state.lock().await.take() {
            conn.reader_done.abort();
            let _ = conn.stdin.shutdown().await;
            if let Ok(mut guard) = conn.pending.lock() {
                for (_, pending) in guard.drain() {
                    if let Ok(mut slot) = pending.tx.lock() {
                        if let Some(tx) = slot.take() {
                            let _ = tx.send(Err(anyhow!("MCP server killed")));
                        }
                    }
                }
            }
        }
        debug_log::log("mcp.stop", &format!("server={} killed", self.config.name));
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.try_lock() {
            if let Some(conn) = guard.take() {
                conn.reader_done.abort();
                conn.reaper.abort();
                if let Ok(mut pending) = conn.pending.lock() {
                    for (_, entry) in pending.drain() {
                        if let Ok(mut slot) = entry.tx.lock() {
                            if let Some(tx) = slot.take() {
                                let _ = tx.send(Err(anyhow!("MCP server dropped")));
                            }
                        }
                    }
                }
            }
        }
        if let Ok(pid) = self.child_pid.try_lock() {
            if let Some(pid) = *pid {
                #[cfg(unix)]
                {
                    let _ = std::process::Command::new("kill")
                        .args(["-KILL", &format!("-{pid}")])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
            }
        }
    }
}

fn parse_call_result(value: &Value) -> McpToolCallResult {
    let is_error = value
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut text = String::new();
    if let Some(content) = value.get("content").and_then(Value::as_array) {
        for item in content {
            match item.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = item.get("text").and_then(Value::as_str) {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(t);
                    }
                }
                Some("image") => {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str("[image content omitted]");
                }
                Some("resource") => {
                    let desc = item
                        .pointer("/resource/text")
                        .and_then(Value::as_str)
                        .or_else(|| item.pointer("/resource/blob").and_then(Value::as_str))
                        .unwrap_or("[resource omitted]");
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(desc);
                }
                _ => {}
            }
        }
    }
    if text.is_empty() {
        if let Some(structured) = value.get("structuredContent") {
            text = structured.to_string();
        }
    }
    McpToolCallResult { is_error, text }
}

async fn send_request(
    conn: &mut ConnectionState,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Result<Value>> {
    let id = conn.next_id;
    conn.next_id += 1;
    let (tx, rx) = oneshot::channel();
    if let Ok(mut guard) = conn.pending.lock() {
        guard.insert(
            id,
            PendingRequest {
                tx: std::sync::Mutex::new(Some(tx)),
            },
        );
    }

    let payload = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    let line = serde_json::to_string(&payload)?;
    conn.stdin
        .write_all(line.as_bytes())
        .await
        .context("failed to write MCP request")?;
    conn.stdin.write_all(b"\n").await.ok();
    let _ = conn.stdin.flush().await;

    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(res)) => Ok(res),
        Ok(Err(_)) => {
            if let Ok(mut guard) = conn.pending.lock() {
                guard.remove(&id);
            }
            Err(anyhow!("MCP server closed the connection"))
        }
        Err(_) => {
            if let Ok(mut guard) = conn.pending.lock() {
                guard.remove(&id);
            }
            Err(anyhow!(
                "MCP request '{method}' timed out after {}s",
                timeout.as_secs()
            ))
        }
    }
}

async fn send_notification(conn: &mut ConnectionState, method: &str, params: Value) {
    let payload = json!({"jsonrpc": "2.0", "method": method, "params": params});
    if let Ok(line) = serde_json::to_string(&payload) {
        let _ = conn.stdin.write_all(line.as_bytes()).await;
        let _ = conn.stdin.write_all(b"\n").await;
        let _ = conn.stdin.flush().await;
    }
}
