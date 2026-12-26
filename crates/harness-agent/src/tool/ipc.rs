use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

static IPC_SOCKET_SEQ: AtomicU64 = AtomicU64::new(0);

#[async_trait]
pub trait HostIpcHandler: Send + Sync {
    async fn handle(&self, method: &str, params: Value) -> Result<Value>;
}

#[derive(Deserialize)]
struct IpcRequest {
    token: String,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Serialize)]
struct IpcResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

pub struct HostIpcServer {
    socket_path: PathBuf,
    token: String,
    task: JoinHandle<()>,
    conn_tasks: Arc<std::sync::Mutex<Vec<JoinHandle<()>>>>,
}

impl HostIpcServer {
    pub fn start(handler: Arc<dyn HostIpcHandler>) -> Result<Self> {
        let socket_path = next_ipc_socket_path();
        if let Some(parent) = socket_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::remove_file(&socket_path);

        let listener = UnixListener::bind(&socket_path).with_context(|| {
            format!(
                "Failed to bind host IPC socket at {}",
                socket_path.display()
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
        }

        let token = generate_ipc_token();
        let expected_token = token.clone();
        let conn_tasks: Arc<std::sync::Mutex<Vec<JoinHandle<()>>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let conn_tasks_bg = Arc::clone(&conn_tasks);
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                let expected = expected_token.clone();
                let handle = tokio::spawn(async move {
                    let (read_half, mut write_half) = stream.into_split();
                    let mut reader = BufReader::new(read_half);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        let resp = dispatch_ipc_line(line.trim(), &expected, &*handler).await;
                        let Ok(encoded) = serde_json::to_string(&resp) else {
                            break;
                        };
                        if write_half.write_all(encoded.as_bytes()).await.is_err()
                            || write_half.write_all(b"\n").await.is_err()
                            || write_half.flush().await.is_err()
                        {
                            break;
                        }
                    }
                });
                let mut tasks = conn_tasks_bg.lock().unwrap_or_else(|e| e.into_inner());
                tasks.retain(|h| !h.is_finished());
                tasks.push(handle);
            }
        });

        Ok(Self {
            socket_path,
            token,
            task,
            conn_tasks,
        })
    }

    pub fn abort_connections(&self) {
        let mut tasks = self.conn_tasks.lock().unwrap_or_else(|e| e.into_inner());
        for handle in tasks.drain(..) {
            handle.abort();
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for HostIpcServer {
    fn drop(&mut self) {
        self.task.abort();
        self.abort_connections();
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

async fn dispatch_ipc_line(
    raw: &str,
    expected_token: &str,
    handler: &dyn HostIpcHandler,
) -> IpcResponse {
    if raw.is_empty() {
        return IpcResponse {
            ok: false,
            result: None,
            error: Some("empty IPC request".to_string()),
        };
    }
    let req: IpcRequest = match serde_json::from_str(raw) {
        Ok(r) => r,
        Err(err) => {
            return IpcResponse {
                ok: false,
                result: None,
                error: Some(format!("invalid IPC JSON: {err}")),
            };
        }
    };
    if !constant_time_eq(req.token.as_bytes(), expected_token.as_bytes()) {
        return IpcResponse {
            ok: false,
            result: None,
            error: Some("unauthorized IPC token".to_string()),
        };
    }
    match handler.handle(&req.method, req.params).await {
        Ok(result) => IpcResponse {
            ok: true,
            result: Some(result),
            error: None,
        },
        Err(err) => IpcResponse {
            ok: false,
            result: None,
            error: Some(format!("{err:#}")),
        },
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn next_ipc_socket_path() -> PathBuf {
    let seq = IPC_SOCKET_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    std::env::temp_dir().join(format!("h-ipc-{pid}-{seq}.sock"))
}

fn generate_ipc_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = IPC_SOCKET_SEQ.load(Ordering::Relaxed);
    let pid = std::process::id();
    format!("{pid:x}-{seq:x}-{nanos:x}")
}

pub fn ipc_client_error(msg: &str) -> anyhow::Error {
    anyhow!("{msg}")
}
