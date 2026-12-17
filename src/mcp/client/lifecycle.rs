//! Server lifecycle: creation, trust, connection, OAuth sign-in, shutdown,
//! and process cleanup. Tool invocation lives in `calls.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use anyhow::{anyhow, bail, Context, Result};
use reqwest::{Method, StatusCode, Url};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, Mutex};

use super::super::config::{HttpAuth, McpServerConfig, McpServerSpec, OAuthClientOverrides};
use super::super::http::{HttpTransport, RawHttpRequest, ReqwestTransport};
use super::super::oauth::{refresh_access_token, StoredCredentials, EXPIRY_SKEW_SECS};
use super::super::oauth::{run_oauth_sign_in, CredentialStore, SignInOptions, TrustStore};
use super::super::stdio::truncate_utf8_prefix;
use super::super::stdio::{
    abort_stdio_connection, format_error_with_stderr, parse_jsonrpc_envelope, read_loop,
    stderr_loop, stdio_send_notification, stdio_send_request, StderrTail, StdioConnection,
    STDIO_MCP_PROTOCOL_VERSION,
};
use super::super::stdio::{CLIENT_INFO_NAME, MAX_TOOLS_LIST_PAGES};

const MAX_OAUTH_REFRESH_ATTEMPTS: usize = 3;
use super::super::types::{McpServerStatus, McpTool, RpcError, ServerHealth};
use crate::debug_log;
use crate::guardrails::sensitive_env_vars_to_scrub;

pub(crate) const HTTP_MCP_PROTOCOL_VERSION: &str = "2025-03-26";

pub(crate) struct HttpConnection {
    pub(crate) http: Arc<dyn HttpTransport>,
    pub(crate) endpoint: Url,
    pub(crate) static_headers: BTreeMap<String, String>,
    pub(crate) auth: HttpAuth,
    pub(crate) session_id: Option<String>,
    pub(crate) protocol_version: String,
    pub(crate) next_id: AtomicU64,
}

pub(crate) enum TransportState {
    Stdio(StdioConnection),
    Http(HttpConnection),
}

pub(crate) async fn close_http_session(conn: HttpConnection, oauth_bearer: Option<&str>) {
    let Some(sid) = conn.session_id else {
        return;
    };
    let mut headers = vec![
        ("Mcp-Session-Id".to_string(), sid),
        ("MCP-Protocol-Version".to_string(), conn.protocol_version),
    ];
    for (k, v) in conn.static_headers {
        headers.push((k, v));
    }
    if let Some(tok) = oauth_bearer {
        headers.push(("Authorization".to_string(), format!("Bearer {tok}")));
    }
    let _ = conn
        .http
        .send(RawHttpRequest {
            method: Method::DELETE,
            url: conn.endpoint,
            headers,
            body: Vec::new(),
            timeout: Duration::from_secs(2),
        })
        .await;
}

pub(crate) async fn probe_www_authenticate(
    http: &dyn HttpTransport,
    endpoint: &Url,
) -> Option<String> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": HTTP_MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": CLIENT_INFO_NAME, "version": env!("CARGO_PKG_VERSION")}
        }
    });
    let resp = http
        .send(RawHttpRequest {
            method: Method::POST,
            url: endpoint.clone(),
            headers: vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                (
                    "Accept".to_string(),
                    "application/json, text/event-stream".to_string(),
                ),
            ],
            body: serde_json::to_vec(&body).ok()?,
            timeout: Duration::from_secs(10),
        })
        .await
        .ok()?;
    if resp.status == StatusCode::UNAUTHORIZED {
        resp.header("www-authenticate").map(String::from)
    } else {
        None
    }
}

pub(crate) fn extract_matching_jsonrpc(
    val: &Value,
    expected_id: u64,
) -> std::result::Result<Value, RpcError> {
    match val {
        Value::Array(items) => {
            for item in items {
                if item.get("id").and_then(Value::as_u64) == Some(expected_id) {
                    return parse_jsonrpc_envelope(item);
                }
            }
            Err(RpcError::Protocol {
                code: None,
                message: format!("JSON-RPC batch missing response for id {expected_id}"),
            })
        }
        Value::Object(_) => parse_jsonrpc_envelope(val),
        _ => Err(RpcError::Protocol {
            code: None,
            message: "unexpected non-object JSON-RPC response".to_string(),
        }),
    }
}

pub(crate) fn collect_listed_tools(listed: &Value, out: &mut Vec<McpTool>) {
    if let Some(list) = listed.get("tools").and_then(Value::as_array) {
        for entry in list {
            let tool_name = entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if tool_name.is_empty() {
                continue;
            }
            out.push(McpTool {
                name: tool_name,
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
}

pub(crate) fn extract_next_cursor(listed: &Value) -> Option<String> {
    listed
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

pub struct McpServer {
    pub(crate) config: McpServerConfig,
    pub(crate) cred_store: Arc<CredentialStore>,
    pub(crate) http_transport: Arc<dyn HttpTransport>,
    pub(crate) state: Mutex<Option<TransportState>>,
    pub(crate) tools: Mutex<Vec<McpTool>>,
    pub(crate) child_pid: Mutex<Option<u32>>,
    pub(crate) alive: Arc<AtomicBool>,
    pub(crate) health: Arc<std::sync::Mutex<ServerHealth>>,
    pub(crate) stderr_tail: StderrTail,
    pub(crate) last_www_authenticate: std::sync::Mutex<Option<String>>,
    pub(crate) trust_store: Arc<TrustStore>,
}

impl McpServer {
    pub async fn start_with_trust(
        config: McpServerConfig,
        cred_store: Arc<CredentialStore>,
        trust_store: Arc<TrustStore>,
    ) -> Arc<Self> {
        Self::start_with_deps(config, cred_store, trust_store).await
    }

    async fn start_with_deps(
        config: McpServerConfig,
        cred_store: Arc<CredentialStore>,
        trust_store: Arc<TrustStore>,
    ) -> Arc<Self> {
        let http: Arc<dyn HttpTransport> = Arc::new(ReqwestTransport::new(Duration::from_secs(
            config.timeout_secs,
        )));
        Self::start_with_http(config, cred_store, trust_store, http).await
    }

    pub async fn start_with_http(
        config: McpServerConfig,
        cred_store: Arc<CredentialStore>,
        trust_store: Arc<TrustStore>,
        http_transport: Arc<dyn HttpTransport>,
    ) -> Arc<Self> {
        let alive = Arc::new(AtomicBool::new(false));
        let health = Arc::new(std::sync::Mutex::new(ServerHealth::Down(
            "initializing".to_string(),
        )));
        let stderr_tail: StderrTail = Arc::new(std::sync::Mutex::new(VecDeque::new()));
        let server = Arc::new(Self {
            config,
            cred_store,
            http_transport,
            state: Mutex::new(None),
            tools: Mutex::new(Vec::new()),
            child_pid: Mutex::new(None),
            alive,
            health,
            stderr_tail,
            last_www_authenticate: std::sync::Mutex::new(None),
            trust_store,
        });
        if server.is_trusted() {
            let _ = server.connect_inner().await;
        } else {
            let reason = format!(
                "not trusted — approve with `/mcp trust {}` or `harness mcp trust {}`",
                server.config.name, server.config.name
            );
            if let Ok(mut h) = server.health.lock() {
                *h = ServerHealth::AwaitingTrust(reason.clone());
            }
            debug_log::log(
                "mcp.trust",
                &format!(
                    "server={} source={:?} awaiting trust; process not launched",
                    server.config.name, server.config.source
                ),
            );
        }
        server
    }

    /// True when the server entry may launch automatically: global config is
    /// always trusted; other sources need a stored trust record whose
    /// fingerprint matches the current entry.
    pub(crate) fn is_trusted(&self) -> bool {
        if self.config.source.trusted_by_default() {
            return true;
        }
        let fingerprint = crate::mcp::config::server_fingerprint(&self.config);
        self.trust_store.is_trusted(&self.config.name, &fingerprint)
    }

    /// Persist explicit trust for this server entry. Global config entries
    /// are already trusted and need no record.
    pub fn trust(&self) -> Result<()> {
        if self.config.source.trusted_by_default() {
            return Ok(());
        }
        let fingerprint = crate::mcp::config::server_fingerprint(&self.config);
        self.trust_store.trust(&self.config.name, &fingerprint)?;
        debug_log::log(
            "mcp.trust",
            &format!("server={} trusted by user", self.config.name),
        );
        Ok(())
    }

    /// Remove the stored trust record for this server entry. Returns true
    /// when a record existed.
    pub fn untrust(&self) -> Result<bool> {
        self.trust_store.untrust(&self.config.name)
    }

    pub async fn reconnect(&self) -> Result<usize> {
        self.kill().await;
        self.connect_inner().await
    }

    pub async fn reconnect_if_trusted(&self) -> Result<usize> {
        if !self.is_trusted() {
            bail!(
                "MCP server '{}' is not trusted; approve with `/mcp trust {}` first",
                self.config.name,
                self.config.name
            );
        }
        self.reconnect().await
    }

    async fn connect_inner(&self) -> Result<usize> {
        if let Ok(mut guard) = self.stderr_tail.lock() {
            guard.clear();
        }
        let res = match &self.config.spec {
            McpServerSpec::Stdio { command, args, env } => {
                self.connect_stdio(command, args, env).await
            }
            McpServerSpec::Http {
                url, headers, auth, ..
            } => self.connect_http(url, headers, *auth).await,
        };

        match res {
            Ok((transport, tools)) => {
                let count = tools.len();
                *self.tools.lock().await = tools;
                *self.state.lock().await = Some(transport);
                self.alive.store(true, Ordering::Release);
                if let Ok(mut h) = self.health.lock() {
                    *h = ServerHealth::Up;
                }
                debug_log::log(
                    "mcp.start",
                    &format!("server={} started with {count} tools", self.config.name),
                );
                Ok(count)
            }
            Err(RpcError::NeedsSignIn(reason)) => {
                self.alive.store(false, Ordering::Release);
                *self.tools.lock().await = Vec::new();
                *self.state.lock().await = None;
                if let Ok(mut h) = self.health.lock() {
                    *h = ServerHealth::NeedsSignIn(reason.clone());
                }
                debug_log::log(
                    "mcp.start",
                    &format!("server={} needs OAuth sign-in: {reason}", self.config.name),
                );
                Err(RpcError::NeedsSignIn(reason).into_anyhow(&self.config.name))
            }
            Err(other) => {
                self.alive.store(false, Ordering::Release);
                self.kill_process_group().await;
                *self.tools.lock().await = Vec::new();
                *self.state.lock().await = None;
                let err = other.into_anyhow(&self.config.name);
                let msg = format_error_with_stderr(&format!("{err:#}"), &self.stderr_tail);
                if let Ok(mut h) = self.health.lock() {
                    *h = ServerHealth::Down(msg.clone());
                }
                debug_log::log(
                    "mcp.start",
                    &format!("server={} failed to start: {msg}", self.config.name),
                );
                Err(anyhow!(msg))
            }
        }
    }

    async fn connect_stdio(
        &self,
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
    ) -> std::result::Result<(TransportState, Vec<McpTool>), RpcError> {
        let name = self.config.name.clone();
        let timeout = Duration::from_secs(self.config.timeout_secs);
        let mut cmd = Command::new(command);
        for var in sensitive_env_vars_to_scrub() {
            cmd.env_remove(var);
        }
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        if let Some(ref wd) = self.config.workdir {
            if wd.is_dir() {
                cmd.current_dir(wd);
            }
        }
        cmd.args(args)
            .envs(env.iter())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn MCP server '{command}'"))
            .map_err(RpcError::Transport)?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| RpcError::Transport(anyhow!("MCP server has no stdin")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| RpcError::Transport(anyhow!("MCP server has no stdout")))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| RpcError::Transport(anyhow!("MCP server has no stderr")))?;
        *self.child_pid.lock().await = child.id();

        let reaper = tokio::spawn(async move {
            let _ = child.wait().await;
        });
        let stderr_done = tokio::spawn(stderr_loop(
            name.clone(),
            stderr,
            Arc::clone(&self.stderr_tail),
        ));
        let pending_map = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let reader_done = tokio::spawn(read_loop(
            name.clone(),
            stdout,
            Arc::clone(&pending_map),
            Arc::clone(&self.alive),
            Arc::clone(&self.health),
            Arc::clone(&self.stderr_tail),
        ));

        let mut conn = StdioConnection {
            stdin,
            reader_done,
            stderr_done,
            reaper,
            pending: pending_map,
            next_id: 1,
        };

        let init_params = json!({
            "protocolVersion": STDIO_MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": CLIENT_INFO_NAME, "version": env!("CARGO_PKG_VERSION")}
        });
        let init = match stdio_send_request(&mut conn, "initialize", init_params, timeout).await {
            Ok(v) => v,
            Err(rpc_err) => {
                abort_stdio_connection(conn).await;
                return Err(rpc_err);
            }
        };
        debug_log::log(
            "mcp.start",
            &format!(
                "server={name} stdio initialized: {}",
                init.get("serverInfo")
                    .map(|v| v.to_string())
                    .unwrap_or_default()
            ),
        );
        stdio_send_notification(&mut conn, "notifications/initialized", json!({})).await;

        let mut tools = Vec::new();
        let mut next_cursor: Option<String> = None;
        for _ in 0..MAX_TOOLS_LIST_PAGES {
            let list_params = match &next_cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let listed =
                match stdio_send_request(&mut conn, "tools/list", list_params, timeout).await {
                    Ok(v) => v,
                    Err(rpc_err) => {
                        abort_stdio_connection(conn).await;
                        return Err(rpc_err);
                    }
                };
            collect_listed_tools(&listed, &mut tools);
            next_cursor = extract_next_cursor(&listed);
            if next_cursor.is_none() {
                break;
            }
        }

        Ok((TransportState::Stdio(conn), tools))
    }

    pub async fn sign_in(
        &self,
        open_browser: bool,
        callback_timeout: Duration,
        progress_tx: Option<mpsc::UnboundedSender<String>>,
        paste_rx: Option<oneshot::Receiver<String>>,
        cancel_rx: Option<oneshot::Receiver<()>>,
    ) -> Result<usize> {
        let (url_str, overrides) = self.require_oauth_http_spec()?;
        let store_key = CredentialStore::server_key(&self.config.name, &url_str);
        let Some(_login_guard) = self.cred_store.try_acquire_login(&store_key) else {
            bail!(
                "Already signing in to MCP server '{}'. Complete the open browser prompt or run `/mcp cancel`.",
                self.config.name
            );
        };

        let endpoint = Url::parse(&url_str)?;
        let mut www_hint = self
            .last_www_authenticate
            .lock()
            .ok()
            .and_then(|g| g.clone());
        if www_hint.is_none() {
            www_hint = probe_www_authenticate(self.http_transport.as_ref(), &endpoint).await;
            if let Some(ref hdr) = www_hint {
                if let Ok(mut slot) = self.last_www_authenticate.lock() {
                    *slot = Some(hdr.clone());
                }
            }
        }

        let creds = run_oauth_sign_in(
            self.http_transport.as_ref(),
            SignInOptions {
                server_name: self.config.name.clone(),
                server_url: endpoint,
                www_authenticate: www_hint,
                overrides,
                open_browser,
                callback_timeout,
                progress_tx,
                paste_rx,
                cancel_rx,
            },
        )
        .await?;

        self.cred_store
            .save(&self.config.name, &url_str, creds)
            .context("failed to save MCP OAuth credentials")?;
        self.reconnect_if_trusted().await
    }

    pub async fn sign_out(&self) -> Result<bool> {
        let (url_str, _) = self.require_oauth_http_spec()?;
        self.kill().await;
        let existed = self.cred_store.remove(&self.config.name, &url_str)?;
        if let Ok(mut h) = self.health.lock() {
            *h = ServerHealth::NeedsSignIn(format!("run /mcp login {}", self.config.name));
        }
        Ok(existed)
    }

    fn require_oauth_http_spec(&self) -> Result<(String, OAuthClientOverrides)> {
        match &self.config.spec {
            McpServerSpec::Stdio { .. } => bail!(
                "MCP server '{}' uses stdio transport and does not support OAuth sign-in.",
                self.config.name
            ),
            McpServerSpec::Http {
                auth: HttpAuth::StaticHeader,
                ..
            } => bail!(
                "MCP server '{}' is configured with a static Authorization header in mcp.json.",
                self.config.name
            ),
            McpServerSpec::Http {
                url,
                auth: HttpAuth::OAuth,
                oauth,
                ..
            } => Ok((url.clone(), oauth.clone())),
        }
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

    pub fn is_up(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub fn needs_sign_in(&self) -> bool {
        matches!(self.status(), McpServerStatus::NeedsSignIn { .. })
    }

    pub async fn tools(&self) -> Vec<McpTool> {
        if !self.is_up() {
            return Vec::new();
        }
        self.tools.lock().await.iter().cloned().collect()
    }

    pub fn status(&self) -> McpServerStatus {
        if self.is_up() {
            let count = self.tools.try_lock().map(|t| t.len()).unwrap_or(0);
            return McpServerStatus::Up { tools: count };
        }
        match self.health.lock().ok().map(|g| g.clone()) {
            Some(ServerHealth::NeedsSignIn(reason)) => McpServerStatus::NeedsSignIn { reason },
            Some(ServerHealth::AwaitingTrust(reason)) => McpServerStatus::AwaitingTrust { reason },
            Some(ServerHealth::Down(error)) => McpServerStatus::Down { error },
            _ => McpServerStatus::Down {
                error: "server not running".to_string(),
            },
        }
    }

    pub async fn status_async(&self) -> McpServerStatus {
        let guard = self.state.lock().await;
        if self.is_up() && guard.is_some() {
            McpServerStatus::Up {
                tools: self.tools.lock().await.len(),
            }
        } else {
            drop(guard);
            self.status()
        }
    }

    pub(crate) async fn kill_process_group(&self) {
        if let Some(pid) = self.child_pid.lock().await.take() {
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
    }

    pub async fn kill(&self) {
        self.alive.store(false, Ordering::Release);
        self.kill_process_group().await;
        *self.tools.lock().await = Vec::new();
        if let Some(transport) = self.state.lock().await.take() {
            match transport {
                TransportState::Stdio(conn) => abort_stdio_connection(conn).await,
                TransportState::Http(conn) => {
                    let bearer = if conn.auth == HttpAuth::OAuth {
                        self.cred_store
                            .get(&self.config.name, conn.endpoint.as_str())
                            .map(|c| c.access_token)
                    } else {
                        None
                    };
                    close_http_session(conn, bearer.as_deref()).await;
                }
            }
        }
        if let Ok(mut h) = self.health.lock() {
            if matches!(*h, ServerHealth::Up) {
                *h = ServerHealth::Down("server stopped".to_string());
            }
        }
        debug_log::log("mcp.stop", &format!("server={} stopped", self.config.name));
    }
}

impl McpServer {
    pub(crate) async fn connect_http(
        &self,
        url_str: &str,
        headers: &BTreeMap<String, String>,
        auth: HttpAuth,
    ) -> std::result::Result<(TransportState, Vec<McpTool>), RpcError> {
        let endpoint = Url::parse(url_str)
            .with_context(|| format!("invalid MCP HTTP URL '{url_str}'"))
            .map_err(RpcError::Transport)?;
        let mut conn = HttpConnection {
            http: Arc::clone(&self.http_transport),
            endpoint,
            static_headers: headers.clone(),
            auth,
            session_id: None,
            protocol_version: HTTP_MCP_PROTOCOL_VERSION.to_string(),
            next_id: AtomicU64::new(1),
        };

        self.http_handshake(&mut conn).await?;

        let mut tools = Vec::new();
        let mut next_cursor: Option<String> = None;
        for _ in 0..MAX_TOOLS_LIST_PAGES {
            let list_params = match &next_cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let listed = self
                .http_request_with_session_recovery(&mut conn, "tools/list", list_params)
                .await?;
            collect_listed_tools(&listed, &mut tools);
            next_cursor = extract_next_cursor(&listed);
            if next_cursor.is_none() {
                break;
            }
        }

        Ok((TransportState::Http(conn), tools))
    }

    async fn http_handshake(&self, conn: &mut HttpConnection) -> std::result::Result<(), RpcError> {
        conn.session_id = None;
        let init_params = json!({
            "protocolVersion": HTTP_MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": CLIENT_INFO_NAME, "version": env!("CARGO_PKG_VERSION")}
        });
        let init = self
            .http_send_jsonrpc(conn, "initialize", init_params)
            .await?;
        if let Some(ver) = init.get("protocolVersion").and_then(Value::as_str) {
            if !ver.trim().is_empty() {
                conn.protocol_version = ver.trim().to_string();
            }
        }
        debug_log::log(
            "mcp.start",
            &format!(
                "server={} http initialized (session_id_present={}): {}",
                self.config.name,
                conn.session_id.is_some(),
                init.get("serverInfo")
                    .map(|v| v.to_string())
                    .unwrap_or_default()
            ),
        );
        self.http_send_notification(conn, "notifications/initialized", json!({}))
            .await?;
        Ok(())
    }

    pub(crate) async fn http_request_with_session_recovery(
        &self,
        conn: &mut HttpConnection,
        method: &str,
        params: Value,
    ) -> std::result::Result<Value, RpcError> {
        match self.http_send_jsonrpc(conn, method, params.clone()).await {
            Ok(v) => Ok(v),
            Err(RpcError::HttpStatus { status, .. })
                if status == 404 && conn.session_id.is_some() =>
            {
                debug_log::log(
                    "mcp.http",
                    &format!(
                        "server={} session expired (404); re-initializing",
                        self.config.name
                    ),
                );
                self.http_handshake(conn).await?;
                self.http_send_jsonrpc(conn, method, params).await
            }
            Err(e) => Err(e),
        }
    }

    async fn http_send_notification(
        &self,
        conn: &mut HttpConnection,
        method: &str,
        params: Value,
    ) -> std::result::Result<(), RpcError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let _ = self.http_post_payload(conn, &payload, None).await?;
        Ok(())
    }

    async fn http_send_jsonrpc(
        &self,
        conn: &mut HttpConnection,
        method: &str,
        params: Value,
    ) -> std::result::Result<Value, RpcError> {
        let id = conn.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.http_post_payload(conn, &payload, Some(id)).await
    }

    async fn http_post_payload(
        &self,
        conn: &mut HttpConnection,
        payload: &Value,
        expected_id: Option<u64>,
    ) -> std::result::Result<Value, RpcError> {
        let name = &self.config.name;
        let url_str = conn.endpoint.as_str().to_string();
        let store_key = CredentialStore::server_key(name, &url_str);
        let timeout = Duration::from_secs(self.config.timeout_secs);
        let body_bytes = serde_json::to_vec(payload).map_err(|e| RpcError::Transport(e.into()))?;

        let mut sent_oauth_token: Option<String> = match conn.auth {
            HttpAuth::StaticHeader => None,
            HttpAuth::OAuth => self
                .resolve_proactive_oauth_token(conn.http.as_ref(), &conn.endpoint, &store_key)
                .await
                .map(|c| c.access_token),
        };

        let mut refresh_attempts = 0usize;
        loop {
            let mut headers = vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                (
                    "Accept".to_string(),
                    "application/json, text/event-stream".to_string(),
                ),
                (
                    "MCP-Protocol-Version".to_string(),
                    conn.protocol_version.clone(),
                ),
            ];
            if let Some(ref sid) = conn.session_id {
                headers.push(("Mcp-Session-Id".to_string(), sid.clone()));
            }
            for (k, v) in &conn.static_headers {
                headers.push((k.clone(), v.clone()));
            }
            if conn.auth == HttpAuth::OAuth {
                if let Some(ref tok) = sent_oauth_token {
                    headers.push(("Authorization".to_string(), format!("Bearer {tok}")));
                }
            }

            let resp = conn
                .http
                .send_mcp(
                    RawHttpRequest {
                        method: Method::POST,
                        url: conn.endpoint.clone(),
                        headers,
                        body: body_bytes.clone(),
                        timeout,
                    },
                    expected_id,
                    name,
                )
                .await
                .map_err(RpcError::Transport)?;

            if let Some(sid) = resp
                .header("mcp-session-id")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                conn.session_id = Some(sid.to_string());
            }

            let status = resp.status;
            if status == StatusCode::UNAUTHORIZED {
                let www_auth = resp.header("www-authenticate").map(String::from);
                if let Some(ref hdr) = www_auth {
                    if let Ok(mut slot) = self.last_www_authenticate.lock() {
                        *slot = Some(hdr.clone());
                    }
                }

                if conn.auth == HttpAuth::StaticHeader {
                    return Err(RpcError::Transport(anyhow!(
                        "HTTP 401 Unauthorized from MCP server '{name}' (verify static Authorization header in mcp.json)"
                    )));
                }

                // Retry at most MAX_OAUTH_REFRESH_ATTEMPTS times, re-reading the
                // credential store each round so a token rotated by a concurrent
                // refresh is picked up. This bounds loops while never getting
                // stuck after a single attempt.
                if refresh_attempts < MAX_OAUTH_REFRESH_ATTEMPTS {
                    refresh_attempts += 1;
                    if let Some(new_token) = self
                        .try_refresh_after_401(
                            conn.http.as_ref(),
                            &conn.endpoint,
                            &store_key,
                            sent_oauth_token.as_deref(),
                            www_auth.as_deref(),
                        )
                        .await
                    {
                        sent_oauth_token = Some(new_token);
                        continue;
                    }
                }

                let reason = format!("run /mcp login {name}");
                return Err(RpcError::NeedsSignIn(reason));
            }

            if status == StatusCode::ACCEPTED {
                return Ok(Value::Null);
            }

            if !status.is_success() {
                let preview = truncate_utf8_prefix(resp.text().trim(), 200);
                return Err(RpcError::HttpStatus {
                    status: status.as_u16(),
                    message: format!(
                        "MCP server '{name}' returned HTTP {}: {}",
                        status.as_u16(),
                        if preview.is_empty() {
                            status.canonical_reason().unwrap_or("error")
                        } else {
                            preview.as_str()
                        }
                    ),
                });
            }

            let Some(expected_id) = expected_id else {
                return Ok(Value::Null);
            };

            if resp.body.is_empty() {
                return Ok(Value::Null);
            }
            let json_val: Value = serde_json::from_slice(&resp.body)
                .with_context(|| format!("invalid JSON from MCP server '{name}'"))
                .map_err(RpcError::Transport)?;
            return extract_matching_jsonrpc(&json_val, expected_id);
        }
    }

    async fn resolve_proactive_oauth_token(
        &self,
        http: &dyn HttpTransport,
        endpoint: &Url,
        store_key: &str,
    ) -> Option<StoredCredentials> {
        let name = &self.config.name;
        let url_str = endpoint.as_str();
        let current = self.cred_store.get(name, url_str)?;
        if !current.is_expiring_within(EXPIRY_SKEW_SECS) || current.refresh_token.is_none() {
            return Some(current);
        }

        let mutex = self.cred_store.refresh_mutex(store_key);
        let _guard = mutex.lock().await;
        let latest = self.cred_store.get(name, url_str)?;
        if !latest.is_expiring_within(EXPIRY_SKEW_SECS) {
            return Some(latest);
        }

        let www_hint = self
            .last_www_authenticate
            .lock()
            .ok()
            .and_then(|g| g.clone());
        match refresh_access_token(http, endpoint, &latest, www_hint.as_deref()).await {
            Ok(refreshed) => {
                let _ = self.cred_store.save(name, url_str, refreshed.clone());
                debug_log::log(
                    "mcp.oauth",
                    &format!("server={name} proactively refreshed token"),
                );
                Some(refreshed)
            }
            Err(err) => {
                debug_log::log(
                    "mcp.oauth",
                    &format!("server={name} proactive token refresh failed: {err:#}"),
                );
                Some(latest)
            }
        }
    }

    async fn try_refresh_after_401(
        &self,
        http: &dyn HttpTransport,
        endpoint: &Url,
        store_key: &str,
        sent_token: Option<&str>,
        www_authenticate: Option<&str>,
    ) -> Option<String> {
        let name = &self.config.name;
        let url_str = endpoint.as_str();
        let mutex = self.cred_store.refresh_mutex(store_key);
        let _guard = mutex.lock().await;

        let latest = self.cred_store.get(name, url_str)?;
        if let Some(sent) = sent_token {
            if latest.access_token != sent {
                return Some(latest.access_token);
            }
        }
        latest.refresh_token.as_ref()?;

        match refresh_access_token(http, endpoint, &latest, www_authenticate).await {
            Ok(refreshed) => {
                if self
                    .cred_store
                    .save(name, url_str, refreshed.clone())
                    .is_ok()
                {
                    debug_log::log(
                        "mcp.oauth",
                        &format!("server={name} refreshed access token after 401"),
                    );
                    Some(refreshed.access_token)
                } else {
                    None
                }
            }
            Err(err) => {
                debug_log::log(
                    "mcp.oauth",
                    &format!("server={name} token refresh after 401 failed: {err:#}"),
                );
                None
            }
        }
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        if let Ok(mut guard) = self.state.try_lock() {
            if let Some(TransportState::Stdio(conn)) = guard.take() {
                conn.reader_done.abort();
                conn.stderr_done.abort();
                conn.reaper.abort();
                if let Ok(mut pending) = conn.pending.lock() {
                    for (_, entry) in pending.drain() {
                        if let Ok(mut slot) = entry.tx.lock() {
                            if let Some(tx) = slot.take() {
                                let _ = tx
                                    .send(Err(RpcError::Transport(anyhow!("MCP server dropped"))));
                            }
                        }
                    }
                }
            }
        }
        if let Ok(mut pid_slot) = self.child_pid.try_lock() {
            if let Some(pid) = pid_slot.take() {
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
