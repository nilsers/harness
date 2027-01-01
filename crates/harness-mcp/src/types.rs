//! Shared MCP types: tool metadata, server status, and RPC error mapping.

use anyhow::anyhow;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use harness_providers::ToolDefinition;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpImageContent {
    pub mime_type: String,
    pub data_base64: String,
}

pub struct McpToolCallResult {
    pub is_error: bool,
    pub text: String,
    pub images: Vec<McpImageContent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpResource {
    pub uri: String,
    pub name: String,
    pub description: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpPrompt {
    pub name: String,
    pub description: String,
    pub arguments: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElicitRequest {
    pub kind: ElicitKind,
    pub message: Option<String>,
    pub schema: Option<Value>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElicitKind {
    Form,
    Url,
    Deprecated,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", content = "content", rename_all = "snake_case")]
pub enum ElicitReply {
    Accept(Value),
    Cancel,
    Decline(String),
}

pub type ElicitExchange = (ElicitRequest, tokio::sync::oneshot::Sender<ElicitReply>);

impl ElicitRequest {
    pub(crate) fn parse(kind: ElicitKind, value: &Value) -> Self {
        Self {
            kind,
            message: value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string),
            schema: value
                .get("requestedSchema")
                .or_else(|| value.get("schema"))
                .cloned(),
            url: value.get("url").and_then(Value::as_str).map(str::to_string),
        }
    }
}

#[derive(Debug, Clone)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// Server-declared `annotations.readOnlyHint` (hints, not guarantees;
    /// never used to skip approvals for destructive actions).
    pub read_only_hint: Option<bool>,
    pub destructive_hint: Option<bool>,
    pub idempotent_hint: Option<bool>,
}

impl McpTool {
    pub fn to_tool_definition(&self, wire_name: &str) -> ToolDefinition {
        ToolDefinition {
            kind: "function".to_string(),
            function: harness_providers::FunctionDefinition {
                name: wire_name.to_string(),
                description: self.description.clone(),
                parameters: self.input_schema.clone(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpServerStatus {
    Up {
        tools: usize,
    },
    NeedsSignIn {
        reason: String,
    },
    /// Server entry comes from an untrusted source (project file or
    /// `--mcp-config` override) and is waiting for explicit user trust
    /// before its process may launch.
    AwaitingTrust {
        reason: String,
    },
    Down {
        error: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum McpHttpAuthKind {
    StaticHeader,
    OAuth,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum McpTransportInfo {
    Stdio { command: String, args: Vec<String> },
    Http { url: String, auth: McpHttpAuthKind },
}

#[derive(Debug, Clone)]
pub(crate) enum ServerHealth {
    Up,
    NeedsSignIn(String),
    AwaitingTrust(String),
    Down(String),
}

#[derive(Debug)]
pub(crate) enum RpcError {
    Transport(anyhow::Error),
    /// Non-success HTTP status from an MCP server endpoint. Carries the
    /// status code so callers can react structurally (e.g. session-expiry
    /// recovery on 404) without parsing error strings.
    HttpStatus {
        status: u16,
        message: String,
    },
    NeedsSignIn(String),
    Protocol {
        code: Option<i64>,
        message: String,
        data: Option<Value>,
    },
}

impl RpcError {
    pub(crate) fn into_anyhow(self, server_name: &str) -> anyhow::Error {
        match self {
            RpcError::Transport(err) => err,
            RpcError::HttpStatus { message, .. } => anyhow!(message),
            RpcError::NeedsSignIn(reason) => anyhow!(
                "MCP server '{server_name}' requires OAuth sign-in ({reason}); run `/mcp login {server_name}` or `harness mcp login {server_name}`"
            ),
            RpcError::Protocol {
                code: Some(code),
                message,
                ..
            } => anyhow!("MCP error ({code}) from server '{server_name}': {message}"),
            RpcError::Protocol {
                code: None,
                message,
                ..
            } => anyhow!("MCP error from server '{server_name}': {message}"),
        }
    }
}
