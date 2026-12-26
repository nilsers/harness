//! Server lifecycle: creation, trust, connection, OAuth sign-in, shutdown,
//! and process cleanup. Tool invocation lives in `calls.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use anyhow::{anyhow, bail, Context, Result};
use reqwest::{Method, StatusCode, Url};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, Mutex, Notify};

use super::super::config::{HttpAuth, McpServerConfig, McpServerSpec, OAuthClientOverrides};
use super::super::http::{HttpTransport, RawHttpRequest, ReqwestTransport};
use super::super::oauth::{refresh_access_token, StoredCredentials, EXPIRY_SKEW_SECS};
use super::super::oauth::{run_oauth_sign_in, CredentialStore, SignInOptions, TrustStore};
use super::super::stdio::truncate_utf8_prefix;
use super::super::stdio::{
    abort_stdio_connection, format_error_with_stderr, read_loop, stderr_loop,
    stdio_send_notification, stdio_send_request, PendingState, ProgressTokens, ServerSession,
    StderrTail, StdioConnection, STDIO_MCP_PROTOCOL_VERSION,
};
use super::super::stdio::{CLIENT_INFO_NAME, MAX_TOOLS_LIST_PAGES};
use super::super::types::{McpPrompt, McpResource};
use super::metadata::{
    encode_header_value, header_values_for_tool, mcp_method_header, modern_params,
    parse_supported_versions, validate_x_mcp_headers, MODERN_HEADER_MISMATCH,
    MODERN_PROTOCOL_VERSION, MODERN_UNSUPPORTED_VERSION,
};
use super::protocol::{
    close_http_session, collect_listed_prompts, collect_listed_resources, collect_listed_tools,
    extract_matching_jsonrpc, extract_next_cursor, probe_www_authenticate,
};

const MAX_OAUTH_REFRESH_ATTEMPTS: usize = 3;
use super::super::types::{McpServerStatus, McpTool, RpcError, ServerHealth};
use harness_code::debug_log;
use harness_code::process::sensitive_env_vars_to_scrub;

pub(crate) const HTTP_MCP_PROTOCOL_VERSION: &str = "2025-03-26";

pub(crate) struct HttpConnection {
    pub(crate) http: Arc<dyn HttpTransport>,
    pub(crate) endpoint: Url,
    pub(crate) static_headers: BTreeMap<String, String>,
    pub(crate) auth: HttpAuth,
    pub(crate) session_id: Option<String>,
    pub(crate) protocol_version: String,
    pub(crate) modern: bool,
    pub(crate) next_id: AtomicU64,
}

pub(crate) enum TransportState {
    Stdio(StdioConnection),
    Http(HttpConnection),
}

enum ModernProbe {
    Modern(String),
    Legacy,
    Err(RpcError),
}

fn parse_rejected_modern_error(message: &str) -> Option<(i64, String, Option<Value>)> {
    let start = message.find(r#""jsonrpc""#)?;
    let parsed: Value = serde_json::from_str(&message[start..]).ok()?;
    let err = parsed.get("error")?;
    let code = err.get("code").and_then(Value::as_i64)?;
    let m = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let data = err.get("data").cloned();
    Some((code, m, data))
}

fn recognized_modern_error(err: &RpcError) -> Option<(i64, Option<Value>)> {
    match err {
        RpcError::Protocol {
            code: Some(MODERN_UNSUPPORTED_VERSION),
            data,
            ..
        } => Some((MODERN_UNSUPPORTED_VERSION, data.clone())),
        _ => None,
    }
}

async fn stdio_probe_modern(conn: &mut StdioConnection, timeout: Duration) -> ModernProbe {
    match stdio_send_request(conn, "server/discover", json!({}), timeout).await {
        Ok(result) => {
            let offered: Vec<String> = result
                .get("supportedVersions")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            match pick_version(&offered) {
                Some(v) => ModernProbe::Modern(v),
                None => ModernProbe::Err(RpcError::Protocol {
                    code: Some(MODERN_UNSUPPORTED_VERSION),
                    message: "server/discover returned no supportedVersions".to_string(),
                    data: None,
                }),
            }
        }
        Err(err) => match recognized_modern_error(&err) {
            Some((_, data)) => {
                let offered = parse_supported_versions(data.as_ref().unwrap_or(&Value::Null));
                match pick_version(&offered) {
                    Some(v) => ModernProbe::Modern(v),
                    None => ModernProbe::Err(err),
                }
            }
            None => ModernProbe::Legacy,
        },
    }
}

struct ResourcePages {
    resources: Vec<McpResource>,
    cursor: Option<String>,
}

impl ResourcePages {
    fn new() -> Self {
        Self {
            resources: Vec::new(),
            cursor: None,
        }
    }

    fn params(&self) -> Value {
        match &self.cursor {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        }
    }

    fn ingest(&mut self, listed: &Value) {
        collect_listed_resources(listed, &mut self.resources);
        self.cursor = extract_next_cursor(listed);
    }

    fn done(&self) -> bool {
        self.cursor.is_none()
    }
}

fn pick_version(versions: &[String]) -> Option<String> {
    versions
        .iter()
        .find(|v| v.as_str() == MODERN_PROTOCOL_VERSION)
        .or_else(|| versions.iter().find(|v| v.starts_with("2026")))
        .or_else(|| versions.last())
        .cloned()
}

pub struct McpServer {
    pub(crate) config: McpServerConfig,
    pub(crate) cred_store: Arc<CredentialStore>,
    pub(crate) http_transport: Arc<dyn HttpTransport>,
    pub(crate) connect_lock: Mutex<()>,
    pub(crate) state: Mutex<Option<TransportState>>,
    pub(crate) tools: Mutex<Vec<McpTool>>,
    pub(crate) tools_count: AtomicUsize,
    pub(crate) resources: Mutex<Vec<McpResource>>,
    pub(crate) child_pid: Arc<std::sync::Mutex<Option<u32>>>,
    pub(crate) protocol_version: std::sync::Mutex<Option<String>>,
    pub(crate) alive: Arc<AtomicBool>,
    pub(crate) conn_gen: AtomicU64,
    pub(crate) kill_epoch: AtomicU64,
    pub(crate) kill_notify: Arc<Notify>,
    pub(crate) health: Arc<std::sync::Mutex<ServerHealth>>,
    pub(crate) stderr_tail: StderrTail,
    pub(crate) last_www_authenticate: std::sync::Mutex<Option<String>>,
    pub(crate) trust_store: Arc<TrustStore>,

    /// Prompts cache from `prompts/list`, populated best-effort at connect.
    pub(crate) prompts: Mutex<Vec<McpPrompt>>,

    /// Set by `notifications/tools/list_changed` from the reader task;
    /// consumed lazily by `McpManager` before serving tool definitions.
    tools_list_changed: Arc<AtomicBool>,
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
            connect_lock: Mutex::new(()),
            state: Mutex::new(None),
            tools: Mutex::new(Vec::new()),
            tools_count: AtomicUsize::new(0),
            resources: Mutex::new(Vec::new()),
            child_pid: Arc::new(std::sync::Mutex::new(None)),
            protocol_version: std::sync::Mutex::new(None),
            alive,
            conn_gen: AtomicU64::new(0),
            kill_epoch: AtomicU64::new(0),
            kill_notify: Arc::new(Notify::new()),
            health,
            stderr_tail,
            last_www_authenticate: std::sync::Mutex::new(None),
            trust_store,
            prompts: Mutex::new(Vec::new()),
            tools_list_changed: Arc::new(AtomicBool::new(false)),
        });
        if server.is_trusted().await {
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
    pub(crate) async fn is_trusted(&self) -> bool {
        if self.config.source.trusted_by_default() {
            return true;
        }
        let fingerprint = crate::config::server_fingerprint(&self.config);
        self.trust_store
            .is_trusted(&self.config.name, &fingerprint)
            .await
    }

    /// Persist explicit trust for this server entry. Global config entries
    /// are already trusted and need no record.
    pub async fn trust(&self) -> Result<()> {
        if self.config.source.trusted_by_default() {
            return Ok(());
        }
        let fingerprint = crate::config::server_fingerprint(&self.config);
        self.trust_store
            .trust(&self.config.name, &fingerprint)
            .await?;
        debug_log::log(
            "mcp.trust",
            &format!("server={} trusted by user", self.config.name),
        );
        Ok(())
    }

    /// Remove the stored trust record for this server entry, tear down any
    /// active connection, and transition the server to `AwaitingTrust`.
    pub async fn untrust(&self) -> Result<bool> {
        let existed = self.trust_store.untrust(&self.config.name).await?;
        self.kill_epoch.fetch_add(1, Ordering::AcqRel);
        self.kill_notify.notify_waiters();
        let _connect_guard = self.connect_lock.lock().await;
        self.kill_locked().await;
        if !self.is_trusted().await {
            let reason = format!(
                "not trusted — approve with `/mcp trust {}` or `harness mcp trust {}`",
                self.config.name, self.config.name
            );
            let mut h = self.health.lock().unwrap_or_else(|e| e.into_inner());
            *h = ServerHealth::AwaitingTrust(reason);
        }
        Ok(existed)
    }

    pub(crate) async fn wait_killed(&self, start_epoch: u64) {
        loop {
            let notified = self.kill_notify.notified();
            if self.kill_epoch.load(Ordering::Acquire) != start_epoch {
                return;
            }
            notified.await;
            if self.kill_epoch.load(Ordering::Acquire) != start_epoch {
                return;
            }
        }
    }

    pub async fn reconnect(&self) -> Result<usize> {
        let _connect_guard = self.connect_lock.lock().await;
        self.kill_locked().await;
        self.connect_locked().await
    }

    pub async fn reconnect_if_trusted(&self) -> Result<usize> {
        if !self.is_trusted().await {
            bail!(
                "MCP server '{}' is not trusted; approve with `/mcp trust {}` first",
                self.config.name,
                self.config.name
            );
        }
        self.reconnect().await
    }

    async fn connect_inner(&self) -> Result<usize> {
        let _connect_guard = self.connect_lock.lock().await;
        self.connect_locked().await
    }

    async fn connect_locked(&self) -> Result<usize> {
        // Ensure any prior transport is torn down before spawning a new one.
        if self.state.lock().await.is_some() {
            self.kill_locked().await;
        }
        if !self.is_trusted().await {
            let reason = format!(
                "not trusted — approve with `/mcp trust {}` or `harness mcp trust {}`",
                self.config.name, self.config.name
            );
            self.alive.store(false, Ordering::Release);
            let mut h = self.health.lock().unwrap_or_else(|e| e.into_inner());
            *h = ServerHealth::AwaitingTrust(reason);
            bail!(
                "MCP server '{}' is not trusted; approve with `/mcp trust {}` first",
                self.config.name,
                self.config.name
            );
        }
        let start_kill_epoch = self.kill_epoch.load(Ordering::Acquire);
        if let Ok(mut guard) = self.stderr_tail.lock() {
            guard.clear();
        }
        let res = tokio::select! {
            biased;
            () = self.wait_killed(start_kill_epoch) => {
                Err(RpcError::Transport(anyhow!("MCP server killed during startup")))
            }
            res = async {
                match &self.config.spec {
                    McpServerSpec::Stdio { command, args, env } => {
                        self.connect_stdio(command, args, env).await
                    }
                    McpServerSpec::Http {
                        url, headers, auth, ..
                    } => self.connect_http(url, headers, *auth).await,
                }
            } => res,
        };

        if self.kill_epoch.load(Ordering::Acquire) != start_kill_epoch || !self.is_trusted().await {
            if let Ok((transport, _, _, _)) = res {
                match transport {
                    TransportState::Stdio(conn) => abort_stdio_connection(conn).await,
                    TransportState::Http(conn) => close_http_session(conn, None).await,
                }
            }
            self.kill_process_group().await;
            self.alive.store(false, Ordering::Release);
            *self.tools.lock().await = Vec::new();
            self.tools_count.store(0, Ordering::Release);
            *self.resources.lock().await = Vec::new();
            *self.prompts.lock().await = Vec::new();
            *self.state.lock().await = None;
            if !self.is_trusted().await {
                let reason = format!(
                    "not trusted — approve with `/mcp trust {}` or `harness mcp trust {}`",
                    self.config.name, self.config.name
                );
                let mut h = self.health.lock().unwrap_or_else(|e| e.into_inner());
                *h = ServerHealth::AwaitingTrust(reason);
                return Err(anyhow!(
                    "MCP server '{}' was untrusted during startup",
                    self.config.name
                ));
            }
            return Err(anyhow!(
                "MCP server '{}' was killed during startup",
                self.config.name
            ));
        }

        match res {
            Ok((transport, tools, resources, prompts)) => {
                let count = tools.len();
                let stdio_reader_dead = match &transport {
                    TransportState::Stdio(conn) => Some(Arc::clone(&conn.reader_dead)),
                    TransportState::Http(_) => None,
                };
                *self.tools.lock().await = tools;
                self.tools_count.store(count, Ordering::Release);
                *self.resources.lock().await = resources;
                *self.prompts.lock().await = prompts;
                *self.state.lock().await = Some(transport);

                // Synchronize with `read_loop` under `self.health` so a stdio
                // server that exited before publish can never stick in `Up`.
                let dead_on_publish = {
                    let mut h = self.health.lock().unwrap_or_else(|e| e.into_inner());
                    let is_dead = stdio_reader_dead
                        .as_ref()
                        .is_some_and(|flag| flag.load(Ordering::Acquire));
                    if is_dead {
                        self.alive.store(false, Ordering::Release);
                        let msg = format_error_with_stderr(
                            "connection closed by server during startup",
                            &self.stderr_tail,
                        );
                        *h = ServerHealth::Down(msg);
                        true
                    } else {
                        self.conn_gen.fetch_add(1, Ordering::AcqRel);
                        self.alive.store(true, Ordering::Release);
                        *h = ServerHealth::Up;
                        false
                    }
                };

                if dead_on_publish {
                    if let Some(TransportState::Stdio(conn)) = self.state.lock().await.take() {
                        abort_stdio_connection(conn).await;
                    }
                    self.kill_process_group().await;
                    *self.tools.lock().await = Vec::new();
                    self.tools_count.store(0, Ordering::Release);
                    *self.resources.lock().await = Vec::new();
                    *self.prompts.lock().await = Vec::new();
                    return Err(anyhow!(
                        "MCP server '{}' closed the connection during startup",
                        self.config.name
                    ));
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
                self.tools_count.store(0, Ordering::Release);
                *self.resources.lock().await = Vec::new();
                *self.prompts.lock().await = Vec::new();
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
                self.tools_count.store(0, Ordering::Release);
                *self.resources.lock().await = Vec::new();
                *self.prompts.lock().await = Vec::new();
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
    ) -> std::result::Result<
        (
            TransportState,
            Vec<McpTool>,
            Vec<McpResource>,
            Vec<McpPrompt>,
        ),
        RpcError,
    > {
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
        let spawned_pid = child.id();
        {
            let mut pid_slot = self.child_pid.lock().unwrap_or_else(|e| e.into_inner());
            *pid_slot = spawned_pid;
        }

        let pid_slot_for_reaper = Arc::clone(&self.child_pid);
        let reaper = tokio::spawn(async move {
            let _ = child.wait().await;
            let mut slot = pid_slot_for_reaper
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if *slot == spawned_pid {
                *slot = None;
            }
        });
        let stderr_done = tokio::spawn(stderr_loop(
            name.clone(),
            stderr,
            Arc::clone(&self.stderr_tail),
        ));
        let pending_map = Arc::new(std::sync::Mutex::new(PendingState::default()));
        let progress_tokens: ProgressTokens =
            Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        let reader_dead = Arc::new(AtomicBool::new(false));
        let reader_done = tokio::spawn(read_loop(
            name.clone(),
            stdout,
            ServerSession {
                pending: Arc::clone(&pending_map),
                tools_list_changed: Arc::clone(&self.tools_list_changed),
                reader_dead: Arc::clone(&reader_dead),
            },
            Arc::clone(&self.alive),
            Arc::clone(&self.health),
            Arc::clone(&self.stderr_tail),
            Arc::clone(&progress_tokens),
        ));

        let mut conn = StdioConnection {
            protocol_version: None,
            modern: false,
            stdin,
            reader_done,
            stderr_done,
            reaper,
            pending: pending_map,
            progress_tokens,
            reader_dead,
            poisoned: false,
            next_id: 1,
        };

        let probe_timeout = Duration::from_secs(timeout.as_secs().min(10));
        let discovered = stdio_probe_modern(&mut conn, probe_timeout).await;
        match discovered {
            ModernProbe::Modern(version) => {
                conn.modern = true;
                conn.protocol_version = Some(version);
                *self
                    .protocol_version
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = conn.protocol_version.clone();
                debug_log::log(
                    "mcp.start",
                    &format!(
                        "server={name} stdio modern protocol_version={}",
                        conn.protocol_version.as_deref().unwrap_or_default()
                    ),
                );
            }
            ModernProbe::Legacy | ModernProbe::Err(_) => {
                conn.modern = false;
                let init_params = json!({
                    "protocolVersion": STDIO_MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": CLIENT_INFO_NAME, "version": env!("CARGO_PKG_VERSION")}
                });
                let init =
                    match stdio_send_request(&mut conn, "initialize", init_params, timeout).await {
                        Ok(v) => v,
                        Err(rpc_err) => {
                            abort_stdio_connection(conn).await;
                            return Err(rpc_err);
                        }
                    };
                if let Some(ver) = init.get("protocolVersion").and_then(Value::as_str) {
                    if !ver.trim().is_empty() {
                        conn.protocol_version = Some(ver.trim().to_string());
                        *self
                            .protocol_version
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some(ver.trim().to_string());
                    }
                }
                debug_log::log(
                    "mcp.start",
                    &format!(
                        "server={name} stdio initialized protocol_version={}: {}",
                        conn.protocol_version
                            .as_deref()
                            .unwrap_or(STDIO_MCP_PROTOCOL_VERSION),
                        init.get("serverInfo")
                            .map(|v| v.to_string())
                            .unwrap_or_default()
                    ),
                );
                stdio_send_notification(&mut conn, "notifications/initialized", json!({})).await;
            }
        }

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
        if conn.modern {
            tools.retain(|t| {
                let ok = validate_x_mcp_headers(&t.input_schema).is_ok();
                if !ok {
                    debug_log::log(
                        "mcp.http",
                        &format!(
                            "server={} rejected tool '{}' with invalid x-mcp-header schema",
                            name, t.name
                        ),
                    );
                }
                ok
            });
        }

        let mut pages = ResourcePages::new();
        for _ in 0..MAX_TOOLS_LIST_PAGES {
            match stdio_send_request(&mut conn, "resources/list", pages.params(), timeout).await {
                Ok(listed) => {
                    pages.ingest(&listed);
                    if pages.done() {
                        break;
                    }
                }
                Err(err) => {
                    debug_log::log(
                        "mcp.resources",
                        &format!("server={name} resources/list failed: {err:?}"),
                    );
                    break;
                }
            }
        }

        let mut prompt_pages = ResourcePages::new();
        let mut prompts = Vec::new();
        for _ in 0..MAX_TOOLS_LIST_PAGES {
            match stdio_send_request(&mut conn, "prompts/list", prompt_pages.params(), timeout)
                .await
            {
                Ok(listed) => {
                    collect_listed_prompts(&listed, &mut prompts);
                    prompt_pages.ingest(&listed);
                    if prompt_pages.done() {
                        break;
                    }
                }
                Err(err) => {
                    debug_log::log(
                        "mcp.prompts",
                        &format!("server={name} prompts/list failed: {err:?}"),
                    );
                    break;
                }
            }
        }

        Ok((TransportState::Stdio(conn), tools, pages.resources, prompts))
    }

    pub async fn sign_in(
        &self,
        open_browser: bool,
        callback_timeout: Duration,
        progress_tx: Option<mpsc::UnboundedSender<String>>,
        paste_rx: Option<mpsc::UnboundedReceiver<String>>,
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

        {
            let refresh_mutex = self.cred_store.refresh_mutex(&store_key);
            let _refresh_guard = refresh_mutex.lock().await;
            self.cred_store
                .save(&self.config.name, &url_str, creds)
                .await
                .context("failed to save MCP OAuth credentials")?;
        }
        self.reconnect_if_trusted().await
    }

    pub async fn sign_out(&self) -> Result<bool> {
        let (url_str, _) = self.require_oauth_http_spec()?;
        let store_key = CredentialStore::server_key(&self.config.name, &url_str);
        // Remove credentials under `refresh_mutex` BEFORE acquiring `connect_lock`/`state`
        // so lock ordering never inverts against in-flight OAuth calls (`state -> refresh_mutex`).
        let existed = {
            let refresh_mutex = self.cred_store.refresh_mutex(&store_key);
            let _refresh_guard = refresh_mutex.lock().await;
            self.cred_store.remove(&self.config.name, &url_str).await?
        };
        self.kill_epoch.fetch_add(1, Ordering::AcqRel);
        self.kill_notify.notify_waiters();
        let _connect_guard = self.connect_lock.lock().await;
        self.kill_locked().await;
        if self
            .cred_store
            .get(&self.config.name, &url_str)
            .await
            .is_none()
        {
            if let Ok(mut h) = self.health.lock() {
                *h = ServerHealth::NeedsSignIn(format!("run /mcp login {}", self.config.name));
            }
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

    pub fn source(&self) -> super::super::config::ConfigSource {
        self.config.source
    }

    pub fn transport_info(&self) -> super::super::types::McpTransportInfo {
        match &self.config.spec {
            McpServerSpec::Stdio { command, args, .. } => {
                super::super::types::McpTransportInfo::Stdio {
                    command: command.clone(),
                    args: args.clone(),
                }
            }
            McpServerSpec::Http { url, auth, .. } => super::super::types::McpTransportInfo::Http {
                url: url.clone(),
                auth: match auth {
                    HttpAuth::StaticHeader => super::super::types::McpHttpAuthKind::StaticHeader,
                    HttpAuth::OAuth => super::super::types::McpHttpAuthKind::OAuth,
                },
            },
        }
    }

    pub fn stderr_tail_lines(&self) -> Vec<String> {
        self.stderr_tail
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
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

    pub fn protocol_version(&self) -> Option<String> {
        self.protocol_version
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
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

    pub async fn resources(&self) -> Vec<McpResource> {
        if !self.is_up() {
            return Vec::new();
        }
        self.resources.lock().await.iter().cloned().collect()
    }

    pub async fn prompts(&self) -> Vec<McpPrompt> {
        if !self.is_up() {
            return Vec::new();
        }
        self.prompts.lock().await.iter().cloned().collect()
    }

    pub(crate) fn tools_list_changed(&self) -> bool {
        self.tools_list_changed.load(Ordering::Relaxed)
    }

    /// Re-run `tools/list` after the server pushed `notifications/tools/
    /// list_changed`. Best-effort: on failure the cached list stays and the
    /// connection is kept alive.
    pub(crate) async fn refresh_tools(&self) -> Vec<McpTool> {
        self.tools_list_changed.store(false, Ordering::Relaxed);
        if !self.is_up() {
            return self.tools().await;
        }
        let timeout = Duration::from_secs(self.config.timeout_secs);
        let mut tools = Vec::new();
        let mut next_cursor: Option<String> = None;
        let (modern, call_gen) = {
            let mut state = self.state.lock().await;
            let gen = self.conn_gen.load(Ordering::Acquire);
            match state.as_mut() {
                Some(TransportState::Stdio(conn)) => {
                    for _ in 0..MAX_TOOLS_LIST_PAGES {
                        let params = match &next_cursor {
                            Some(c) => json!({ "cursor": c }),
                            None => json!({}),
                        };
                        match stdio_send_request(conn, "tools/list", params, timeout).await {
                            Ok(listed) => {
                                collect_listed_tools(&listed, &mut tools);
                                next_cursor = extract_next_cursor(&listed);
                                if next_cursor.is_none() {
                                    break;
                                }
                            }
                            Err(err) => {
                                debug_log::log(
                                    "mcp.tools",
                                    &format!(
                                        "server={} tools/list refresh failed, keeping old cache: {err:?}",
                                        self.config.name
                                    ),
                                );
                                return self.tools().await;
                            }
                        }
                    }
                    (conn.modern, gen)
                }
                Some(TransportState::Http(conn)) => {
                    for _ in 0..MAX_TOOLS_LIST_PAGES {
                        let params = match &next_cursor {
                            Some(c) => json!({ "cursor": c }),
                            None => json!({}),
                        };
                        match self
                            .http_request_with_session_recovery(conn, "tools/list", params)
                            .await
                        {
                            Ok(listed) => {
                                collect_listed_tools(&listed, &mut tools);
                                next_cursor = extract_next_cursor(&listed);
                                if next_cursor.is_none() {
                                    break;
                                }
                            }
                            Err(err) => {
                                debug_log::log(
                                    "mcp.tools",
                                    &format!(
                                        "server={} tools/list refresh failed, keeping old cache: {err:?}",
                                        self.config.name
                                    ),
                                );
                                return self.tools().await;
                            }
                        }
                    }
                    (conn.modern, gen)
                }
                None => return self.tools().await,
            }
        };
        if modern {
            tools.retain(|t| validate_x_mcp_headers(&t.input_schema).is_ok());
        }
        if self.conn_gen.load(Ordering::Acquire) == call_gen && self.is_up() {
            self.tools_count.store(tools.len(), Ordering::Release);
            *self.tools.lock().await = tools;
        }
        self.tools().await
    }

    pub fn status(&self) -> McpServerStatus {
        if self.is_up() {
            let count = self.tools_count.load(Ordering::Acquire);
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
        let mut slot = self.child_pid.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pid) = slot.take() {
            kill_process_group_sync(pid);
        }
    }

    pub(crate) async fn handle_rpc_error_for_gen(
        &self,
        call_gen: u64,
        err: RpcError,
        is_stdio: bool,
    ) -> anyhow::Error {
        match err {
            RpcError::Protocol {
                code,
                message,
                data,
            } => RpcError::Protocol {
                code,
                message,
                data,
            }
            .into_anyhow(&self.config.name),
            RpcError::NeedsSignIn(reason) => {
                let _connect_guard = self.connect_lock.lock().await;
                if self.conn_gen.load(Ordering::Acquire) == call_gen {
                    self.conn_gen.fetch_add(1, Ordering::AcqRel);
                    self.alive.store(false, Ordering::Release);
                    *self.tools.lock().await = Vec::new();
                    self.tools_count.store(0, Ordering::Release);
                    *self.resources.lock().await = Vec::new();
                    *self.prompts.lock().await = Vec::new();
                    *self.state.lock().await = None;
                    if let Ok(mut h) = self.health.lock() {
                        *h = ServerHealth::NeedsSignIn(reason.clone());
                    }
                }
                RpcError::NeedsSignIn(reason).into_anyhow(&self.config.name)
            }
            RpcError::Transport(err) => {
                if is_stdio {
                    let _connect_guard = self.connect_lock.lock().await;
                    if self.conn_gen.load(Ordering::Acquire) == call_gen {
                        let msg = format_error_with_stderr(&format!("{err:#}"), &self.stderr_tail);
                        if let Ok(mut h) = self.health.lock() {
                            *h = ServerHealth::Down(msg);
                        }
                        self.kill_locked().await;
                    }
                }
                err
            }
            RpcError::HttpStatus { status, message } => {
                RpcError::HttpStatus { status, message }.into_anyhow(&self.config.name)
            }
        }
    }

    pub async fn kill(&self) {
        self.kill_epoch.fetch_add(1, Ordering::AcqRel);
        self.kill_notify.notify_waiters();
        let _connect_guard = self.connect_lock.lock().await;
        self.kill_locked().await;
    }

    async fn kill_locked(&self) {
        self.conn_gen.fetch_add(1, Ordering::AcqRel);
        self.alive.store(false, Ordering::Release);
        self.kill_process_group().await;
        *self.tools.lock().await = Vec::new();
        self.tools_count.store(0, Ordering::Release);
        *self.resources.lock().await = Vec::new();
        *self.prompts.lock().await = Vec::new();
        if let Some(transport) = self.state.lock().await.take() {
            match transport {
                TransportState::Stdio(conn) => abort_stdio_connection(conn).await,
                TransportState::Http(conn) => {
                    let bearer = if conn.auth == HttpAuth::OAuth {
                        self.cred_store
                            .get(&self.config.name, conn.endpoint.as_str())
                            .await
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
    ) -> std::result::Result<
        (
            TransportState,
            Vec<McpTool>,
            Vec<McpResource>,
            Vec<McpPrompt>,
        ),
        RpcError,
    > {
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
            modern: false,
            next_id: AtomicU64::new(1),
        };

        match self
            .http_probe_modern(&mut conn, MODERN_PROTOCOL_VERSION)
            .await
        {
            ModernProbe::Modern(version) => {
                conn.modern = true;
                conn.protocol_version = version.clone();
                *self
                    .protocol_version
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(version);
                debug_log::log(
                    "mcp.start",
                    &format!(
                        "server={} http modern protocol_version={}",
                        self.config.name, conn.protocol_version
                    ),
                );
            }
            ModernProbe::Legacy => {
                conn.modern = false;
                conn.protocol_version = HTTP_MCP_PROTOCOL_VERSION.to_string();
                debug_log::log(
                    "mcp.start",
                    &format!(
                        "server={} http legacy fallback (probe: unrecognized 400 body)",
                        self.config.name
                    ),
                );
                self.http_handshake(&mut conn).await?;
            }
            ModernProbe::Err(RpcError::NeedsSignIn(reason)) => {
                return Err(RpcError::NeedsSignIn(reason));
            }
            ModernProbe::Err(e) => {
                conn.modern = false;
                conn.protocol_version = HTTP_MCP_PROTOCOL_VERSION.to_string();
                debug_log::log(
                    "mcp.start",
                    &format!(
                        "server={} http legacy fallback (probe: {e:?})",
                        self.config.name
                    ),
                );
                self.http_handshake(&mut conn).await?;
            }
        }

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
            let mut page = Vec::new();
            collect_listed_tools(&listed, &mut page);
            if conn.modern {
                for tool in page {
                    if let Err(reason) = validate_x_mcp_headers(&tool.input_schema) {
                        debug_log::log(
                            "mcp.http",
                            &format!(
                                "server={} rejected tool '{}' with invalid x-mcp-header schema: {reason}",
                                self.config.name, tool.name
                            ),
                        );
                        continue;
                    }
                    tools.push(tool);
                }
            } else {
                tools.extend(page);
            }
            next_cursor = extract_next_cursor(&listed);
            if next_cursor.is_none() {
                break;
            }
        }

        let mut pages = ResourcePages::new();
        for _ in 0..MAX_TOOLS_LIST_PAGES {
            match self
                .http_request_with_session_recovery(&mut conn, "resources/list", pages.params())
                .await
            {
                Ok(listed) => {
                    pages.ingest(&listed);
                    if pages.done() {
                        break;
                    }
                }
                Err(err) => {
                    debug_log::log(
                        "mcp.resources",
                        &format!("server={} resources/list failed: {err:?}", self.config.name),
                    );
                    break;
                }
            }
        }

        let mut prompt_pages = ResourcePages::new();
        let mut prompts = Vec::new();
        for _ in 0..MAX_TOOLS_LIST_PAGES {
            match self
                .http_request_with_session_recovery(
                    &mut conn,
                    "prompts/list",
                    prompt_pages.params(),
                )
                .await
            {
                Ok(listed) => {
                    collect_listed_prompts(&listed, &mut prompts);
                    prompt_pages.ingest(&listed);
                    if prompt_pages.done() {
                        break;
                    }
                }
                Err(err) => {
                    debug_log::log(
                        "mcp.prompts",
                        &format!("server={} prompts/list failed: {err:?}", self.config.name),
                    );
                    break;
                }
            }
        }

        Ok((TransportState::Http(conn), tools, pages.resources, prompts))
    }

    async fn http_handshake(&self, conn: &mut HttpConnection) -> std::result::Result<(), RpcError> {
        let prev_session_id = conn.session_id.take();
        let init_params = json!({
            "protocolVersion": HTTP_MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": CLIENT_INFO_NAME, "version": env!("CARGO_PKG_VERSION")}
        });
        let init = match self
            .http_send_jsonrpc(conn, "initialize", init_params)
            .await
        {
            Ok(v) => v,
            Err(err) => {
                if conn.session_id.is_none() {
                    conn.session_id = prev_session_id;
                }
                return Err(err);
            }
        };
        if let Some(ver) = init.get("protocolVersion").and_then(Value::as_str) {
            if !ver.trim().is_empty() {
                conn.protocol_version = ver.trim().to_string();
                *self
                    .protocol_version
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(ver.trim().to_string());
            }
        }
        debug_log::log(
            "mcp.start",
            &format!(
                "server={} http initialized protocol_version={} (session_id_present={}): {}",
                self.config.name,
                conn.protocol_version,
                conn.session_id.is_some(),
                init.get("serverInfo")
                    .map(|v| v.to_string())
                    .unwrap_or_default()
            ),
        );
        if let Err(err) = self
            .http_send_notification(conn, "notifications/initialized", json!({}))
            .await
        {
            if conn.session_id.is_none() {
                conn.session_id = prev_session_id;
            }
            return Err(err);
        }
        Ok(())
    }

    async fn http_probe_modern(&self, conn: &mut HttpConnection, version: &str) -> ModernProbe {
        match self
            .http_send_jsonrpc(conn, "tools/list", modern_params(version, json!({})))
            .await
        {
            Ok(_) => ModernProbe::Modern(version.to_string()),
            Err(RpcError::HttpStatus {
                status: 400,
                message,
            }) => match parse_rejected_modern_error(&message) {
                Some((code, _message, data)) if code == MODERN_UNSUPPORTED_VERSION => {
                    let offered = parse_supported_versions(data.as_ref().unwrap_or(&json!({})));
                    let picked = pick_version(&offered).unwrap_or_else(|| version.to_string());
                    match self
                        .http_send_jsonrpc(conn, "tools/list", modern_params(&picked, json!({})))
                        .await
                    {
                        Ok(_) => ModernProbe::Modern(picked),
                        Err(retry) => ModernProbe::Err(retry),
                    }
                }
                Some((c, m, d)) => ModernProbe::Err(RpcError::Protocol {
                    code: Some(c),
                    message: m,
                    data: d,
                }),
                None => ModernProbe::Legacy,
            },
            Err(err) => ModernProbe::Err(err),
        }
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
                if conn.modern {
                    debug_log::log(
                        "mcp.http",
                        &format!(
                            "server={} modern session expired (404); retrying without stale session id",
                            self.config.name
                        ),
                    );
                    let prev_session_id = conn.session_id.take();
                    match self.http_send_jsonrpc(conn, method, params).await {
                        Ok(v) => Ok(v),
                        Err(err) => {
                            if conn.session_id.is_none() {
                                conn.session_id = prev_session_id;
                            }
                            Err(err)
                        }
                    }
                } else {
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
            }
            Err(RpcError::Protocol {
                code: Some(MODERN_HEADER_MISMATCH),
                ..
            }) if conn.modern => {
                let mut refreshed_tools = Vec::new();
                let mut next_cursor: Option<String> = None;
                for _ in 0..MAX_TOOLS_LIST_PAGES {
                    let list_params = match &next_cursor {
                        Some(c) => json!({ "cursor": c }),
                        None => json!({}),
                    };
                    let listed = self
                        .http_send_jsonrpc(conn, "tools/list", list_params)
                        .await?;
                    let mut page = Vec::new();
                    collect_listed_tools(&listed, &mut page);
                    for tool in page {
                        if validate_x_mcp_headers(&tool.input_schema).is_ok() {
                            refreshed_tools.push(tool);
                        }
                    }
                    next_cursor = extract_next_cursor(&listed);
                    if next_cursor.is_none() {
                        break;
                    }
                }
                self.tools_count
                    .store(refreshed_tools.len(), Ordering::Release);
                *self.tools.lock().await = refreshed_tools;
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
        let mut params = params;
        if conn.modern {
            params = modern_params(&conn.protocol_version, params);
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.http_post_payload(conn, &payload, Some(id))
            .await
            .map_err(|err| self.annotate_modern_protocol_error(conn, err))
    }

    fn annotate_modern_protocol_error(&self, conn: &HttpConnection, err: RpcError) -> RpcError {
        if !conn.modern {
            return err;
        }
        let RpcError::HttpStatus { status, message } = &err else {
            return err;
        };
        if *status != 400 {
            return err;
        }
        match parse_rejected_modern_error(message) {
            Some((code, m, data)) => RpcError::Protocol {
                code: Some(code),
                message: m,
                data,
            },
            None => err,
        }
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
                    if conn.modern {
                        conn.protocol_version.clone()
                    } else {
                        HTTP_MCP_PROTOCOL_VERSION.to_string()
                    },
                ),
            ];
            if conn.modern {
                let method = payload
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                headers.push(("Mcp-Method".to_string(), mcp_method_header(method)));
                match method {
                    "tools/call" => {
                        if let Some(name) = payload
                            .get("params")
                            .and_then(|p| p.get("name"))
                            .and_then(Value::as_str)
                        {
                            headers.push(("Mcp-Name".to_string(), encode_header_value(name)));
                        }
                    }
                    "resources/read" => {
                        if let Some(uri) = payload
                            .get("params")
                            .and_then(|p| p.get("uri"))
                            .and_then(Value::as_str)
                        {
                            headers.push(("Mcp-Name".to_string(), encode_header_value(uri)));
                        }
                    }
                    "prompts/get" => {
                        if let Some(prompt_name) = payload
                            .get("params")
                            .and_then(|p| p.get("name"))
                            .and_then(Value::as_str)
                        {
                            headers
                                .push(("Mcp-Name".to_string(), encode_header_value(prompt_name)));
                        }
                    }
                    _ => {}
                }
                if method == "tools/call" {
                    if let (Some(name), Some(args)) = (
                        payload
                            .get("params")
                            .and_then(|p| p.get("name"))
                            .and_then(Value::as_str),
                        payload.get("params").and_then(|p| p.get("arguments")),
                    ) {
                        let schema = self
                            .tools
                            .lock()
                            .await
                            .iter()
                            .find(|t| t.name == name)
                            .map(|t| t.input_schema.clone());
                        if let Some(schema) = schema {
                            for (k, v) in header_values_for_tool(name, args, &schema) {
                                if k.eq_ignore_ascii_case("Mcp-Name")
                                    && headers.iter().any(|(hk, _)| hk.eq_ignore_ascii_case(&k))
                                {
                                    continue;
                                }
                                headers.push((k, v));
                            }
                        }
                    }
                }
            }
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
                let body = resp.text().trim().to_string();
                let preview = truncate_utf8_prefix(
                    &body,
                    if status == StatusCode::BAD_REQUEST {
                        4000
                    } else {
                        200
                    },
                );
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
        let current = self.cred_store.get(name, url_str).await?;
        if !current.is_expiring_within(EXPIRY_SKEW_SECS) || current.refresh_token.is_none() {
            return Some(current);
        }

        let mutex = self.cred_store.refresh_mutex(store_key);
        let _guard = mutex.lock().await;
        let latest = self.cred_store.get(name, url_str).await?;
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
                if let Err(err) = self.cred_store.save(name, url_str, refreshed.clone()).await {
                    debug_log::log(
                        "mcp.oauth",
                        &format!(
                            "server={name} failed to persist proactively refreshed token: {err:#}"
                        ),
                    );
                } else {
                    debug_log::log(
                        "mcp.oauth",
                        &format!("server={name} proactively refreshed token"),
                    );
                }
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

        let latest = self.cred_store.get(name, url_str).await?;
        match sent_token {
            Some(sent) if latest.access_token != sent => return Some(latest.access_token),
            None if !latest.access_token.is_empty()
                && !latest.is_expiring_within(EXPIRY_SKEW_SECS) =>
            {
                return Some(latest.access_token);
            }
            _ => {}
        }
        latest.refresh_token.as_ref()?;

        match refresh_access_token(http, endpoint, &latest, www_authenticate).await {
            Ok(refreshed) => {
                if self
                    .cred_store
                    .save(name, url_str, refreshed.clone())
                    .await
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
        if let Ok(mut pid_slot) = self.child_pid.lock() {
            if let Some(pid) = pid_slot.take() {
                kill_process_group_sync(pid);
            }
        }
        if let Ok(mut guard) = self.state.try_lock() {
            if let Some(TransportState::Stdio(conn)) = guard.take() {
                conn.reader_dead.store(true, Ordering::Release);
                conn.reader_done.abort();
                conn.stderr_done.abort();
                conn.reaper.abort();
                if let Ok(mut pending) = conn.pending.lock() {
                    pending.closed = true;
                    for (_, entry) in pending.entries.drain() {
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
    }
}

#[cfg(unix)]
fn kill_process_group_sync(pid: u32) {
    use nix::sys::signal::{kill, Signal};
    let _ = kill(nix::unistd::Pid::from_raw(-(pid as i32)), Signal::SIGKILL);
}
