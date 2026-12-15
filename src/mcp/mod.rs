pub mod client;
pub mod config;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;

use client::{McpServer, McpServerStatus};
use config::{load_mcp_configs, McpServerConfig};
use serde_json::Value;

pub use client::McpToolCallResult as ToolCallResult;

#[derive(Debug, Clone)]
pub struct McpToolInfo {
    pub server: String,
    pub tool: String,
}

pub struct McpManager {
    servers: Vec<Arc<McpServer>>,
    tool_index: HashMap<String, McpToolInfo>,
}

impl McpManager {
    pub async fn from_config(
        workdir: &std::path::Path,
        override_path: Option<&std::path::Path>,
        env_filter: Option<&str>,
    ) -> Result<Self> {
        let configs = load_mcp_configs(workdir, override_path, env_filter)?;
        Ok(Self::from_configs(configs).await)
    }

    pub async fn from_configs(configs: Vec<McpServerConfig>) -> Self {
        let mut servers = Vec::new();
        for cfg in configs {
            let server = McpServer::start(cfg).await;
            servers.push(server);
        }
        let mut manager = Self {
            servers,
            tool_index: HashMap::new(),
        };
        manager.rebuild_index().await;
        manager
    }

    pub fn empty() -> Self {
        Self {
            servers: Vec::new(),
            tool_index: HashMap::new(),
        }
    }

    async fn rebuild_index(&mut self) {
        self.tool_index.clear();
        for server in &self.servers {
            for tool in server.tools().await {
                let prefixed = format!("mcp_{}_{}", server.name(), tool.name);
                self.tool_index.insert(
                    prefixed,
                    McpToolInfo {
                        server: server.name().to_string(),
                        tool: tool.name.clone(),
                    },
                );
            }
        }
    }

    pub async fn tool_definitions(&self) -> Vec<crate::llm::ToolDefinition> {
        let mut servers: Vec<_> = self
            .servers
            .iter()
            .filter(|s| matches!(s.status(), McpServerStatus::Up { .. }))
            .collect();
        servers.sort_by(|a, b| a.name().cmp(b.name()));
        let mut defs = Vec::new();
        for server in servers {
            for tool in server.tools().await {
                let prefixed = format!("mcp_{}_{}", server.name(), tool.name);
                defs.push(tool.to_tool_definition(&prefixed));
            }
        }
        defs
    }

    pub fn resolve(&self, name: &str) -> Option<McpToolInfo> {
        self.tool_index.get(name).cloned()
    }

    pub fn server_timeout_for(&self, prefixed_name: &str) -> Option<u64> {
        let info = self.resolve(prefixed_name)?;
        self.servers
            .iter()
            .find(|s| s.name() == info.server)
            .map(|s| s.timeout_secs())
    }

    pub async fn call(&self, prefixed_name: &str, args: Value) -> Result<ToolCallResult> {
        let info = self
            .resolve(prefixed_name)
            .ok_or_else(|| anyhow::anyhow!("unknown MCP tool '{prefixed_name}'"))?;
        let server = self
            .servers
            .iter()
            .find(|s| s.name() == info.server)
            .ok_or_else(|| anyhow::anyhow!("MCP server '{}' not found", info.server))?;
        server.call(&info.tool, args).await
    }

    pub async fn server_details(&self) -> Vec<McpServerReport> {
        let mut out = Vec::new();
        for server in &self.servers {
            let tools = server.tools().await;
            let status = match server.status_async().await {
                McpServerStatus::Up { tools: n } => format!("up ({n} tools)"),
                McpServerStatus::Down { error } => format!("down ({error})"),
            };
            let tool_names: Vec<String> = tools
                .iter()
                .map(|t| format!("mcp_{}_{}", server.name(), t.name))
                .collect();
            out.push(McpServerReport {
                name: server.name().to_string(),
                status,
                requires_approval: server.requires_approval(),
                read_only: server.read_only(),
                tools: tool_names,
            });
        }
        out
    }

    pub async fn shutdown(&self) {
        for server in &self.servers {
            server.kill().await;
        }
    }
}

pub struct McpServerReport {
    pub name: String,
    pub status: String,
    pub requires_approval: bool,
    pub read_only: bool,
    pub tools: Vec<String>,
}
