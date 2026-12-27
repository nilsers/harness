//! `rmcp`-backed stdio client (replacement path for the hand-rolled
//! `stdio.rs` transport).
//!
//! This module wraps `rmcp::service::RunningService<RoleClient, ()>` and
//! exposes the same `McpTool` / `McpToolCallResult` surface `McpManager`
//! consumes. It is deliberately stdio-only for now: the legacy
//! `McpServer` state machine (trust, OAuth, elicitation, HTTP) still owns
//! production connections, and this client is exercised against the
//! `rmcp-spike-server` fixture. Promoting it to the default transport is
//! the remaining Phase 4 work; deleting `stdio.rs`/`http.rs`/`client/`
//! only becomes safe once the manager is switched over.

use anyhow::Result;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::TokioChildProcess;
use rmcp::ServiceExt;
use tokio::process::Command;

use crate::types::{McpImageContent, McpTool, McpToolCallResult};

pub struct RmcpStdioClient {
    service: rmcp::service::RunningService<rmcp::RoleClient, ()>,
}

impl RmcpStdioClient {
    pub async fn connect(command: &str, args: &[String]) -> Result<Self> {
        let mut cmd = Command::new(command);
        cmd.args(args);
        let (transport, _stderr) = TokioChildProcess::builder(cmd).spawn()?;
        let service = ().serve(transport).await?;
        Ok(Self { service })
    }

    pub async fn list_tools(&self) -> Result<Vec<McpTool>> {
        let result = self.service.peer().list_tools(None).await?;
        Ok(result
            .tools
            .into_iter()
            .map(|tool| McpTool {
                name: tool.name.to_string(),
                description: tool.description.map(|d| d.to_string()).unwrap_or_default(),
                input_schema: serde_json::to_value(&tool.input_schema)
                    .unwrap_or_else(|_| serde_json::json!({"type": "object"})),
                read_only_hint: tool.annotations.as_ref().and_then(|a| a.read_only_hint),
                destructive_hint: tool.annotations.as_ref().and_then(|a| a.destructive_hint),
                idempotent_hint: tool.annotations.as_ref().and_then(|a| a.idempotent_hint),
            })
            .collect())
    }

    pub async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<McpToolCallResult> {
        let name = name.to_string();
        let args: serde_json::Map<String, serde_json::Value> = match arguments {
            serde_json::Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        let result = self
            .service
            .peer()
            .call_tool(CallToolRequestParams::new(name).with_arguments(args))
            .await?;
        let mut text = String::new();
        let mut images = Vec::new();
        for block in result.content {
            match block {
                rmcp::model::ContentBlock::Text(t) => {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&t.text);
                }
                rmcp::model::ContentBlock::Image(img) => images.push(McpImageContent {
                    mime_type: img.mime_type,
                    data_base64: img.data,
                }),
                _ => {}
            }
        }
        Ok(McpToolCallResult {
            is_error: result.is_error.unwrap_or(false),
            text,
            images,
        })
    }

    pub async fn list_resources(&self) -> Result<Vec<crate::types::McpResource>> {
        let result = self.service.peer().list_resources(None).await?;
        Ok(result
            .resources
            .into_iter()
            .map(|r| crate::types::McpResource {
                uri: r.uri.to_string(),
                name: r.name.to_string(),
                description: r.description.unwrap_or_default(),
                mime_type: r.mime_type.unwrap_or_default(),
            })
            .collect())
    }

    pub async fn list_prompts(&self) -> Result<Vec<crate::types::McpPrompt>> {
        let result = self.service.peer().list_prompts(None).await?;
        Ok(result
            .prompts
            .into_iter()
            .map(|p| crate::types::McpPrompt {
                name: p.name.to_string(),
                description: p.description.unwrap_or_default(),
                arguments: p
                    .arguments
                    .unwrap_or_default()
                    .iter()
                    .map(|a| serde_json::json!({"name": a.name}))
                    .collect(),
            })
            .collect())
    }

    pub async fn shutdown(self) -> Result<()> {
        self.service
            .cancel()
            .await
            .map(|_| ())
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn spike_server_path() -> PathBuf {
        // Workspace target dir lives at the repo root, two levels above the crate.
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/rmcp-spike-server")
    }

    #[tokio::test]
    #[ignore = "requires the rmcp-spike-server binary built first"]
    async fn rmcp_client_lists_and_calls_echo() -> anyhow::Result<()> {
        let client = RmcpStdioClient::connect(&spike_server_path().to_string_lossy(), &[]).await?;
        let tools = client.list_tools().await?;
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo");
        let result = client
            .call_tool("echo", serde_json::json!({"text": "hello rmcp"}))
            .await?;
        assert!(!result.is_error);
        assert_eq!(result.text, "hello rmcp");
        client.shutdown().await?;
        Ok(())
    }
}
