//! Tool invocation: sending `tools/call` requests over either transport,
//! mapping protocol errors to anyhow errors, and parsing tool results.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::super::stdio::{format_error_with_stderr, stdio_send_request};
use super::super::types::{McpServerStatus, McpToolCallResult, RpcError, ServerHealth};
use super::lifecycle::{McpServer, TransportState};

impl McpServer {
    pub(crate) async fn call(&self, tool: &str, args: Value) -> Result<McpToolCallResult> {
        let timeout = Duration::from_secs(self.config.timeout_secs);
        let mut state = self.state.lock().await;
        if !self.is_trusted().await {
            drop(state);
            bail!(
                "MCP server '{}' is not trusted (approve with `/mcp trust {}`); its tools are unavailable",
                self.config.name,
                self.config.name
            );
        }
        if !self.is_up() || state.is_none() {
            return match self.status() {
                McpServerStatus::NeedsSignIn { reason } => Err(anyhow!(
                    "MCP server '{}' needs sign-in ({reason}); its tools are unavailable",
                    self.config.name
                )),
                McpServerStatus::AwaitingTrust { reason } => Err(anyhow!(
                    "MCP server '{}' is not trusted ({reason}); its tools are unavailable",
                    self.config.name
                )),
                McpServerStatus::Down { error } => Err(anyhow!(
                    "MCP server '{}' is down ({error}); its tools are unavailable",
                    self.config.name
                )),
                McpServerStatus::Up { .. } => Err(anyhow!(
                    "MCP server '{}' is not connected",
                    self.config.name
                )),
            };
        }

        let params = json!({"name": tool, "arguments": args});
        let result = match state.as_mut().expect("checked is_some") {
            TransportState::Stdio(conn) => {
                stdio_send_request(conn, "tools/call", params, timeout).await
            }
            TransportState::Http(conn) => {
                self.http_request_with_session_recovery(conn, "tools/call", params)
                    .await
            }
        };

        match result {
            Ok(value) => Ok(parse_call_result(&value)),
            Err(RpcError::Protocol {
                code,
                message,
                data,
            }) => Err(RpcError::Protocol {
                code,
                message,
                data,
            }
            .into_anyhow(&self.config.name)),
            Err(RpcError::NeedsSignIn(reason)) => {
                drop(state);
                self.alive.store(false, Ordering::Release);
                *self.tools.lock().await = Vec::new();
                *self.state.lock().await = None;
                if let Ok(mut h) = self.health.lock() {
                    *h = ServerHealth::NeedsSignIn(reason.clone());
                }
                Err(RpcError::NeedsSignIn(reason).into_anyhow(&self.config.name))
            }
            Err(RpcError::Transport(err)) => {
                let is_stdio = matches!(state.as_ref(), Some(TransportState::Stdio(_)));
                drop(state);
                if is_stdio {
                    let msg = format_error_with_stderr(&format!("{err:#}"), &self.stderr_tail);
                    if let Ok(mut h) = self.health.lock() {
                        *h = ServerHealth::Down(msg);
                    }
                    self.kill().await;
                }
                Err(err)
            }
            Err(RpcError::HttpStatus { status, message }) => {
                drop(state);
                Err(RpcError::HttpStatus { status, message }.into_anyhow(&self.config.name))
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
                    let mime = item
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("image");
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&format!("[{mime} content omitted]"));
                }
                Some("resource") => {
                    let desc =
                        if let Some(t) = item.pointer("/resource/text").and_then(Value::as_str) {
                            t.to_string()
                        } else if let Some(blob) =
                            item.pointer("/resource/blob").and_then(Value::as_str)
                        {
                            let uri = item
                                .pointer("/resource/uri")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown");
                            format!(
                                "[binary resource '{uri}' ({} base64 chars) omitted]",
                                blob.len()
                            )
                        } else {
                            "[resource omitted]".to_string()
                        };
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&desc);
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
