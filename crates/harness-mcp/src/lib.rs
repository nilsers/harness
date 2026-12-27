pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn floor_char_boundary(value: &str, mut index: usize) -> usize {
    index = index.min(value.len());
    while index > 0 && !value.is_char_boundary(index) {
        index -= 1;
    }
    index
}

pub mod client;
pub mod config;
pub mod http;
pub mod inventory;
pub mod oauth;
mod stdio;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
pub(crate) mod tests;
pub mod types;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{anyhow, Result};
use futures_util::future::join_all;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

const BASH_TOOL_NAME: &str = "bash";
const PYTHON_TOOL_NAME: &str = "execute_code";
use client::McpServer;
use config::{load_mcp_configs_with_skipped, McpServerConfig};
use oauth::{CredentialStore, TrustStore};
use types::McpServerStatus;

pub use config::{ConfigSource, McpSkipReason, SkippedMcpServer};
pub use inventory::{
    format_mcp_inventory, McpInventory, McpListFormatOptions, McpPromptSummary, McpResourceSummary,
    McpServerDetail, McpServerStateKind, McpToolSummary,
};
pub use types::{
    ElicitExchange, ElicitKind, ElicitReply, ElicitRequest, McpHttpAuthKind, McpImageContent,
    McpPrompt, McpResource, McpToolCallResult as ToolCallResult, McpTransportInfo,
};

pub const MAX_OPENAI_TOOL_NAME_LEN: usize = 64;

#[derive(Debug, Clone, serde::Serialize)]
pub struct McpToolSearchHit {
    pub wire_name: String,
    pub server: String,
    pub tool: String,
    pub description: String,
    pub read_only: bool,
    pub requires_approval: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct McpToolDetail {
    pub wire_name: String,
    pub server: String,
    pub tool: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only: bool,
    pub requires_approval: bool,
}

#[derive(Debug, Clone)]
pub struct McpToolInfo {
    pub wire_name: String,
    pub server: String,
    pub tool: String,
    pub requires_approval: bool,
    /// Effective read-only: server-level `read_only` flag OR the tool's
    /// `readOnlyHint`. Hints only admit tools in Plan Mode / parallel
    /// batches; they never bypass `requires_approval`.
    pub read_only: bool,
    pub read_only_hint: Option<bool>,
    pub destructive_hint: Option<bool>,
    pub idempotent_hint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSummary {
    pub total_servers: usize,
    pub up_servers: usize,
    pub needs_sign_in_servers: Vec<String>,
    pub needs_trust_servers: Vec<String>,
    pub down_servers: usize,
    pub total_tools: usize,
    pub failed_servers: Vec<(String, String)>,
}

#[derive(Default)]
struct ToolIndex {
    by_wire: HashMap<String, McpToolInfo>,
    server_wire_tools: HashMap<(String, String), String>,
}

pub struct McpManager {
    servers: Vec<Arc<McpServer>>,
    skipped: Vec<SkippedMcpServer>,
    env_filter: Option<String>,
    index: RwLock<ToolIndex>,
    index_rebuild_lock: tokio::sync::Mutex<()>,
    /// Bumped on every `rebuild_index`, so consumers can cache tool
    /// definitions keyed on it. A server going down without a rebuild is
    /// covered by `up_state_bitmap` instead.
    definitions_epoch: std::sync::atomic::AtomicU64,
}

impl McpManager {
    pub async fn from_config_with_store(
        workdir: &std::path::Path,
        override_path: Option<&std::path::Path>,
        env_filter: Option<&str>,
        cred_store: Arc<CredentialStore>,
    ) -> Result<Self> {
        Self::from_config_with_trust(
            workdir,
            override_path,
            env_filter,
            cred_store,
            TrustStore::global()?,
        )
        .await
    }

    pub async fn from_config_with_trust(
        workdir: &std::path::Path,
        override_path: Option<&std::path::Path>,
        env_filter: Option<&str>,
        cred_store: Arc<CredentialStore>,
        trust_store: Arc<TrustStore>,
    ) -> Result<Self> {
        let (configs, skipped) = load_mcp_configs_with_skipped(workdir, override_path, env_filter)?;
        let normalized_filter = env_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok(Self::from_configs_with_stores_and_skipped(
            configs,
            skipped,
            normalized_filter,
            cred_store,
            trust_store,
        )
        .await)
    }

    pub async fn from_configs(configs: Vec<McpServerConfig>) -> Self {
        let dir =
            std::env::temp_dir().join(format!("harness_mcp_from_configs_{}", std::process::id()));
        Self::from_configs_with_stores(
            configs,
            CredentialStore::with_path(dir.join("mcp-auth.json")),
            TrustStore::with_path(dir.join("mcp-trust.json")),
        )
        .await
    }

    pub async fn from_configs_with_stores(
        configs: Vec<McpServerConfig>,
        cred_store: Arc<CredentialStore>,
        trust_store: Arc<TrustStore>,
    ) -> Self {
        Self::from_configs_with_stores_and_skipped(
            configs,
            Vec::new(),
            None,
            cred_store,
            trust_store,
        )
        .await
    }

    async fn from_configs_with_stores_and_skipped(
        configs: Vec<McpServerConfig>,
        skipped: Vec<SkippedMcpServer>,
        env_filter: Option<String>,
        cred_store: Arc<CredentialStore>,
        trust_store: Arc<TrustStore>,
    ) -> Self {
        let mut servers = join_all(configs.into_iter().map(|cfg| {
            McpServer::start_with_trust(cfg, Arc::clone(&cred_store), Arc::clone(&trust_store))
        }))
        .await;
        servers.sort_by(|a, b| a.name().cmp(b.name()));
        let mut manager = Self::from_started_servers(servers).await;
        manager.skipped = skipped;
        manager.env_filter = env_filter;
        manager
    }

    pub async fn from_started_servers(mut servers: Vec<Arc<McpServer>>) -> Self {
        servers.sort_by(|a, b| a.name().cmp(b.name()));
        let manager = Self {
            servers,
            skipped: Vec::new(),
            env_filter: None,
            index: RwLock::new(ToolIndex::default()),
            index_rebuild_lock: tokio::sync::Mutex::new(()),
            definitions_epoch: std::sync::atomic::AtomicU64::new(0),
        };
        manager.rebuild_index().await;
        manager
    }

    pub fn empty() -> Self {
        Self {
            servers: Vec::new(),
            skipped: Vec::new(),
            env_filter: None,
            index: RwLock::new(ToolIndex::default()),
            index_rebuild_lock: tokio::sync::Mutex::new(()),
            definitions_epoch: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub async fn rebuild_index(&self) {
        let _rebuild_guard = self.index_rebuild_lock.lock().await;
        let mut by_wire = HashMap::new();
        let mut server_wire_tools = HashMap::new();
        let mut used: HashSet<String> =
            HashSet::from([BASH_TOOL_NAME.to_string(), PYTHON_TOOL_NAME.to_string()]);
        for server in &self.servers {
            for tool in server.tools().await {
                let wire_name = sanitize_mcp_tool_name(server.name(), &tool.name, &used);
                used.insert(wire_name.clone());
                server_wire_tools.insert(
                    (server.name().to_string(), tool.name.clone()),
                    wire_name.clone(),
                );
                by_wire.insert(
                    wire_name.clone(),
                    McpToolInfo {
                        wire_name,
                        server: server.name().to_string(),
                        tool: tool.name.clone(),
                        requires_approval: server.requires_approval(),
                        read_only: server.read_only() || tool.read_only_hint.unwrap_or(false),
                        read_only_hint: tool.read_only_hint,
                        destructive_hint: tool.destructive_hint,
                        idempotent_hint: tool.idempotent_hint,
                    },
                );
            }
        }
        if let Ok(mut guard) = self.index.write() {
            *guard = ToolIndex {
                by_wire,
                server_wire_tools,
            };
        }
        self.definitions_epoch
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    pub fn definitions_epoch(&self) -> u64 {
        self.definitions_epoch
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// One bit per configured server, in configuration order, marking
    /// whether `is_up()`. Cheap atomic loads; used as a cache key so a
    /// server going down (or up) without a `rebuild_index` invalidates
    /// cached tool definitions.
    pub fn up_state_bitmap(&self) -> u64 {
        let mut bitmap = 0u64;
        for (i, server) in self.servers.iter().take(64).enumerate() {
            if server.is_up() {
                bitmap |= 1u64 << i;
            }
        }
        bitmap
    }

    pub async fn login_server(
        &self,
        server_name: &str,
        open_browser: bool,
        callback_timeout: Duration,
        progress_tx: Option<mpsc::UnboundedSender<String>>,
        paste_rx: Option<mpsc::UnboundedReceiver<String>>,
        cancel_rx: Option<oneshot::Receiver<()>>,
    ) -> Result<usize> {
        let server = self.find_server(server_name)?;
        let count = server
            .sign_in(
                open_browser,
                callback_timeout,
                progress_tx,
                paste_rx,
                cancel_rx,
            )
            .await?;
        self.rebuild_index().await;
        Ok(count)
    }

    pub async fn logout_server(&self, server_name: &str) -> Result<bool> {
        let server = self.find_server(server_name)?;
        let removed = server.sign_out().await?;
        self.rebuild_index().await;
        Ok(removed)
    }

    /// Explicitly trust a server entry so its process may launch, then start
    /// it if it was waiting for trust.
    pub async fn trust_server(&self, server_name: &str) -> Result<usize> {
        let server = self.find_server(server_name)?;
        server.trust().await?;
        let count = server.reconnect().await?;
        self.rebuild_index().await;
        Ok(count)
    }

    /// Remove the stored trust record for a server entry, stop any live
    /// connection, and refresh the tool index.
    pub async fn untrust_server(&self, server_name: &str) -> Result<bool> {
        let server = self.find_server(server_name)?;
        let existed = server.untrust().await?;
        self.rebuild_index().await;
        Ok(existed)
    }

    /// Reconnect a trusted server and refresh the tool index.
    pub async fn reconnect_server(&self, server_name: &str) -> Result<usize> {
        let server = self.find_server(server_name)?;
        let count = server.reconnect_if_trusted().await?;
        self.rebuild_index().await;
        Ok(count)
    }

    fn find_server(&self, server_name: &str) -> Result<&Arc<McpServer>> {
        let needle = server_name.trim();
        self.servers.iter().find(|s| s.name() == needle).ok_or_else(|| {
            let known: Vec<&str> = self.servers.iter().map(|s| s.name()).collect();
            if known.is_empty() {
                anyhow!(
                    "MCP server '{needle}' not found (no MCP servers configured in ~/.harness/mcp.json or .harness/mcp.json)"
                )
            } else {
                anyhow!(
                    "MCP server '{needle}' not found. Configured servers: {}",
                    known.join(", ")
                )
            }
        })
    }

    pub async fn tool_definitions(&self) -> Vec<harness_providers::ToolDefinition> {
        self.refresh_stale_servers().await;
        let mut defs = Vec::new();
        for server in &self.servers {
            if !server.is_up() {
                continue;
            }
            for tool in server.tools().await {
                let wire_opt = self.index.read().ok().and_then(|g| {
                    g.server_wire_tools
                        .get(&(server.name().to_string(), tool.name.clone()))
                        .cloned()
                });
                if let Some(wire_name) = wire_opt {
                    defs.push(tool.to_tool_definition(&wire_name));
                }
            }
        }
        defs
    }

    pub fn resolve(&self, name: &str) -> Option<McpToolInfo> {
        self.index
            .read()
            .ok()
            .and_then(|g| g.by_wire.get(name).cloned())
    }

    pub fn resolve_server_tool(&self, server: &str, tool: &str) -> Option<McpToolInfo> {
        let wire_name = self.index.read().ok().and_then(|g| {
            g.server_wire_tools
                .get(&(server.to_string(), tool.to_string()))
                .cloned()
        })?;
        self.resolve(&wire_name)
    }

    pub async fn search_tools(&self, query: &str, limit: usize) -> Vec<McpToolSearchHit> {
        self.refresh_stale_servers().await;
        let needle = query.trim().to_ascii_lowercase();
        let cap = limit.clamp(1, 100);
        let mut hits = Vec::new();
        for server in &self.servers {
            if !server.is_up() {
                continue;
            }
            for tool in server.tools().await {
                let wire_name = self
                    .index
                    .read()
                    .ok()
                    .and_then(|g| {
                        g.server_wire_tools
                            .get(&(server.name().to_string(), tool.name.clone()))
                            .cloned()
                    })
                    .unwrap_or_else(|| format!("mcp_{}_{}", server.name(), tool.name));
                if !needle.is_empty() {
                    let hay = format!(
                        "{} {} {} {}",
                        server.name(),
                        tool.name,
                        wire_name,
                        tool.description
                    )
                    .to_ascii_lowercase();
                    if !hay.contains(&needle) {
                        continue;
                    }
                }
                hits.push(McpToolSearchHit {
                    wire_name,
                    server: server.name().to_string(),
                    tool: tool.name.clone(),
                    description: tool.description.clone(),
                    read_only: server.read_only(),
                    requires_approval: server.requires_approval(),
                });
                if hits.len() >= cap {
                    return hits;
                }
            }
        }
        hits
    }

    pub async fn describe_tool(&self, name: &str) -> Option<McpToolDetail> {
        self.refresh_stale_servers().await;
        let info = self.resolve(name).or_else(|| {
            name.split_once('.')
                .and_then(|(s, t)| self.resolve_server_tool(s, t))
        })?;
        let server = self.servers.iter().find(|s| s.name() == info.server)?;
        let tool = server
            .tools()
            .await
            .into_iter()
            .find(|t| t.name == info.tool)?;
        Some(McpToolDetail {
            wire_name: info.wire_name,
            server: info.server,
            tool: info.tool,
            description: tool.description,
            input_schema: tool.input_schema,
            read_only: info.read_only,
            requires_approval: info.requires_approval,
        })
    }

    pub fn server_timeout_for(&self, wire_name: &str) -> Option<u64> {
        let info = self.resolve(wire_name)?;
        self.servers
            .iter()
            .find(|s| s.name() == info.server)
            .map(|s| s.timeout_secs())
    }

    pub async fn call(
        &self,
        wire_name: &str,
        args: Value,
        elicit_tx: Option<mpsc::Sender<ElicitExchange>>,
    ) -> Result<ToolCallResult> {
        let info = self
            .resolve(wire_name)
            .ok_or_else(|| anyhow::anyhow!("unknown MCP tool '{wire_name}'"))?;
        let server = self
            .servers
            .iter()
            .find(|s| s.name() == info.server)
            .ok_or_else(|| anyhow::anyhow!("MCP server '{}' not found", info.server))?;
        if server.tools_list_changed() {
            server.refresh_tools().await;
            self.rebuild_index().await;
        }
        let res = server.call(&info.tool, args, elicit_tx).await;
        if !server.is_up() {
            self.rebuild_index().await;
        }
        res
    }

    pub async fn kill_server_for(&self, wire_name: &str) {
        let Some(info) = self.resolve(wire_name) else {
            return;
        };
        if let Some(server) = self.servers.iter().find(|s| s.name() == info.server) {
            server.kill().await;
            self.rebuild_index().await;
        }
    }

    pub fn summary_sync(&self) -> McpSummary {
        let mut up_servers = 0usize;
        let mut needs_sign_in_servers = Vec::new();
        let mut needs_trust_servers = Vec::new();
        let mut down_servers = 0usize;
        let mut total_tools = 0usize;
        let mut failed_servers = Vec::new();
        for server in &self.servers {
            match server.status() {
                McpServerStatus::Up { tools } => {
                    up_servers += 1;
                    total_tools += tools;
                }
                McpServerStatus::NeedsSignIn { .. } => {
                    needs_sign_in_servers.push(server.name().to_string());
                }
                McpServerStatus::AwaitingTrust { .. } => {
                    needs_trust_servers.push(server.name().to_string());
                }
                McpServerStatus::Down { error } => {
                    down_servers += 1;
                    failed_servers.push((server.name().to_string(), error));
                }
            }
        }
        McpSummary {
            total_servers: self.servers.len(),
            up_servers,
            needs_sign_in_servers,
            needs_trust_servers,
            down_servers,
            total_tools,
            failed_servers,
        }
    }

    pub async fn server_details(&self) -> Vec<McpServerReport> {
        let mut out = Vec::new();
        for server in &self.servers {
            let tools = server.tools().await;
            let raw_status = server.status_async().await;
            let needs_sign_in = matches!(raw_status, McpServerStatus::NeedsSignIn { .. });
            let awaiting_trust = matches!(raw_status, McpServerStatus::AwaitingTrust { .. });
            let status = match raw_status {
                McpServerStatus::Up { tools: n } => format!("up ({n} tools)"),
                McpServerStatus::NeedsSignIn { .. } => {
                    format!("needs sign-in — run /mcp login {}", server.name())
                }
                McpServerStatus::AwaitingTrust { .. } => {
                    format!("awaiting trust — run /mcp trust {}", server.name())
                }
                McpServerStatus::Down { error } => format!("down ({error})"),
            };
            let tool_names: Vec<String> = tools
                .iter()
                .filter_map(|t| {
                    self.index.read().ok().and_then(|g| {
                        g.server_wire_tools
                            .get(&(server.name().to_string(), t.name.clone()))
                            .cloned()
                    })
                })
                .collect();
            out.push(McpServerReport {
                name: server.name().to_string(),
                status,
                needs_sign_in,
                awaiting_trust,
                requires_approval: server.requires_approval(),
                read_only: server.read_only(),
                protocol_version: server.protocol_version(),
                tools: tool_names,
            });
        }
        out
    }

    /// Return a rich, secret-redacted inventory of active and skipped MCP servers.
    pub async fn inventory(&self) -> McpInventory {
        let mut servers = Vec::with_capacity(self.servers.len());
        for server in &self.servers {
            let tools_raw = server.tools().await;
            let resources_raw = server.resources().await;
            let prompts_raw = server.prompts().await;
            let raw_status = server.status_async().await;
            let (state, status_detail) = match raw_status {
                McpServerStatus::Up { .. } => (McpServerStateKind::Up, None),
                McpServerStatus::NeedsSignIn { reason } => {
                    (McpServerStateKind::NeedsSignIn, Some(reason))
                }
                McpServerStatus::AwaitingTrust { reason } => {
                    (McpServerStateKind::AwaitingTrust, Some(reason))
                }
                McpServerStatus::Down { error } => (McpServerStateKind::Down, Some(error)),
            };
            let tools = tools_raw
                .into_iter()
                .map(|t| {
                    let wire_name = self
                        .index
                        .read()
                        .ok()
                        .and_then(|g| {
                            g.server_wire_tools
                                .get(&(server.name().to_string(), t.name.clone()))
                                .cloned()
                        })
                        .unwrap_or_else(|| t.name.clone());
                    McpToolSummary {
                        name: t.name,
                        wire_name,
                        description: t.description,
                    }
                })
                .collect();
            let resources = resources_raw
                .into_iter()
                .map(|r| McpResourceSummary {
                    uri: r.uri,
                    name: r.name,
                    description: r.description,
                    mime_type: r.mime_type,
                })
                .collect();
            let prompts = prompts_raw
                .into_iter()
                .map(|p| McpPromptSummary {
                    name: p.name,
                    description: p.description,
                    arguments: inventory::prompt_argument_names(&p.arguments),
                })
                .collect();
            servers.push(McpServerDetail {
                name: server.name().to_string(),
                state,
                status_detail,
                source: server.source(),
                transport: server.transport_info(),
                timeout_secs: server.timeout_secs(),
                requires_approval: server.requires_approval(),
                read_only: server.read_only(),
                protocol_version: server.protocol_version(),
                tools,
                resources,
                prompts,
                stderr_tail: server.stderr_tail_lines(),
            });
        }
        McpInventory {
            servers,
            skipped: self.skipped.clone(),
            env_filter: self.env_filter.clone(),
        }
    }

    pub async fn shutdown(&self) {
        join_all(self.servers.iter().map(|s| s.kill())).await;
    }

    pub async fn resources_context(&self) -> String {
        let mut lines = String::new();
        for server in &self.servers {
            for resource in server.resources().await {
                lines.push_str(&format!(
                    "- {} ({}): {}\n",
                    resource.name, resource.uri, resource.description
                ));
            }
        }
        if lines.is_empty() {
            return String::new();
        }
        format!("## MCP Resources\n\nAvailable MCP resources (fetch with a read tool when relevant):\n\n{lines}")
    }

    pub async fn read_resource(&self, server: &str, uri: &str) -> Result<String> {
        for s in &self.servers {
            if s.name() == server {
                return s.read_resource(uri).await;
            }
        }
        Err(anyhow!("MCP server '{server}' not found"))
    }

    async fn refresh_stale_servers(&self) {
        let stale: Vec<Arc<McpServer>> = self
            .servers
            .iter()
            .filter(|s| s.tools_list_changed())
            .cloned()
            .collect();
        if stale.is_empty() {
            return;
        }
        for server in stale {
            server.refresh_tools().await;
        }
        self.rebuild_index().await;
    }

    pub async fn prompts_context(&self) -> String {
        let mut lines = String::new();
        for server in &self.servers {
            for prompt in server.prompts().await {
                let args: Vec<String> = prompt
                    .arguments
                    .iter()
                    .filter_map(|a| a.get("name").and_then(Value::as_str))
                    .map(String::from)
                    .collect();
                let args = if args.is_empty() {
                    String::new()
                } else {
                    format!(" (args: {})", args.join(", "))
                };
                lines.push_str(&format!(
                    "- {}/{}: {}{args}\n",
                    server.name(),
                    prompt.name,
                    prompt.description
                ));
            }
        }
        if lines.is_empty() {
            return String::new();
        }
        format!("## MCP Prompts\n\nAvailable MCP prompts (arguments follow the listed names):\n\n{lines}")
    }

    pub async fn read_prompt(&self, server: &str, name: &str) -> Result<Value> {
        let s = self.find_server(server)?;
        s.get_prompt(name).await
    }

    pub async fn lazy_discovery_summary(&self) -> String {
        let mut tool_count = 0usize;
        let mut resource_count = 0usize;
        let mut prompt_count = 0usize;
        let mut server_names = Vec::new();
        for server in &self.servers {
            if !server.is_up() {
                continue;
            }
            server_names.push(server.name().to_string());
            tool_count += server.tools().await.len();
            resource_count += server.resources().await.len();
            prompt_count += server.prompts().await.len();
        }
        if server_names.is_empty() || (tool_count == 0 && resource_count == 0 && prompt_count == 0)
        {
            return String::new();
        }
        format!(
            "## MCP\nServers ({}): {} tools, {} resources, {} prompts available lazily via `h.mcp.search()` / `h.mcp.describe()` / `h.mcp.call()`.",
            server_names.join(", "),
            tool_count,
            resource_count,
            prompt_count
        )
    }
}

pub struct McpServerReport {
    pub name: String,
    pub status: String,
    pub needs_sign_in: bool,
    pub awaiting_trust: bool,
    pub requires_approval: bool,
    pub read_only: bool,
    /// Protocol version adopted from the server's `initialize` response.
    pub protocol_version: Option<String>,
    pub tools: Vec<String>,
}

pub fn sanitize_mcp_tool_name(server: &str, tool: &str, used: &HashSet<String>) -> String {
    let clean_server = sanitize_identifier_segment(server);
    let clean_tool = sanitize_identifier_segment(tool);
    let raw = format!("mcp_{clean_server}_{clean_tool}");

    let base: String = raw.chars().take(MAX_OPENAI_TOOL_NAME_LEN).collect();
    if !used.contains(&base) {
        return base;
    }

    let mut idx = 2usize;
    loop {
        let suffix = format!("_{idx}");
        let prefix_budget = MAX_OPENAI_TOOL_NAME_LEN.saturating_sub(suffix.len());
        let prefix: String = raw.chars().take(prefix_budget).collect();
        let candidate = format!("{prefix}{suffix}");
        if !used.contains(&candidate) {
            return candidate;
        }
        idx += 1;
    }
}

fn sanitize_identifier_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len().max(1));
    for ch in segment.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

#[cfg(test)]
mod spike_tests;
