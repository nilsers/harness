//! Tool invocation: sending `tools/call` requests over either transport,
//! mapping protocol errors to anyhow errors, and parsing tool results.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use super::super::stdio::stdio_send_request;
use super::super::types::{
    ElicitExchange, ElicitKind, ElicitReply, ElicitRequest, McpImageContent, McpServerStatus,
    McpToolCallResult, RpcError,
};
use super::lifecycle::{McpServer, TransportState};

const MAX_MRTR_ROUNDS: usize = 4;
const MAX_RESOURCE_CONTENT_ITEMS: usize = 32;
const MAX_RESOURCE_TEXT_BYTES: usize = 16 * 1024;

fn resource_content_text(result: &Value) -> String {
    let mut out = String::new();
    if let Some(items) = result.get("contents").and_then(Value::as_array) {
        for item in items.iter().take(MAX_RESOURCE_CONTENT_ITEMS) {
            let text = match item.get("text").and_then(Value::as_str) {
                Some(t) => t,
                None => continue,
            };
            let budget = MAX_RESOURCE_TEXT_BYTES.saturating_sub(out.len());
            if budget == 0 {
                out.push_str("\n[truncated]");
                break;
            }
            let mut end = text.len();
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&text[..end.min(budget)]);
        }
    }
    out
}

impl McpServer {
    pub async fn read_resource(&self, uri: &str) -> Result<String> {
        let timeout = Duration::from_secs(self.config.timeout_secs);
        let (result, call_gen, is_stdio) = {
            let mut state = self.state.lock().await;
            if !self.is_trusted().await {
                bail!(
                    "MCP server '{}' is not trusted (approve with `/mcp trust {}`); its resources are unavailable",
                    self.config.name,
                    self.config.name
                );
            }
            if !self.is_up() {
                bail!(
                    "MCP server '{}' is not connected; its resources are unavailable",
                    self.config.name
                );
            }
            let Some(transport) = state.as_mut() else {
                bail!(
                    "MCP server '{}' is not connected; its resources are unavailable",
                    self.config.name
                );
            };
            let call_gen = self.conn_gen.load(Ordering::Acquire);
            let is_stdio = matches!(transport, TransportState::Stdio(_));
            let params = json!({ "uri": uri });
            let result = match transport {
                TransportState::Stdio(conn) => {
                    stdio_send_request(conn, "resources/read", params, timeout).await
                }
                TransportState::Http(conn) => {
                    self.http_request_with_session_recovery(conn, "resources/read", params)
                        .await
                }
            };
            (result, call_gen, is_stdio)
        };
        match result {
            Ok(value) => Ok(resource_content_text(&value)),
            Err(err) => Err(self.handle_rpc_error_for_gen(call_gen, err, is_stdio).await),
        }
    }

    pub async fn get_prompt(&self, name: &str) -> Result<Value> {
        let timeout = Duration::from_secs(self.config.timeout_secs);
        let (result, call_gen, is_stdio) = {
            let mut state = self.state.lock().await;
            if !self.is_trusted().await {
                bail!(
                    "MCP server '{}' is not trusted (approve with `/mcp trust {}`); its prompts are unavailable",
                    self.config.name,
                    self.config.name
                );
            }
            if !self.is_up() {
                bail!(
                    "MCP server '{}' is not connected; its prompts are unavailable",
                    self.config.name
                );
            }
            let Some(transport) = state.as_mut() else {
                bail!(
                    "MCP server '{}' is not connected; its prompts are unavailable",
                    self.config.name
                );
            };
            let call_gen = self.conn_gen.load(Ordering::Acquire);
            let is_stdio = matches!(transport, TransportState::Stdio(_));
            let params = json!({ "name": name });
            let result = match transport {
                TransportState::Stdio(conn) => {
                    stdio_send_request(conn, "prompts/get", params, timeout).await
                }
                TransportState::Http(conn) => {
                    self.http_request_with_session_recovery(conn, "prompts/get", params)
                        .await
                }
            };
            (result, call_gen, is_stdio)
        };
        match result {
            Ok(value) => Ok(value),
            Err(err) => Err(self.handle_rpc_error_for_gen(call_gen, err, is_stdio).await),
        }
    }

    pub(crate) async fn call(
        &self,
        tool: &str,
        args: Value,
        elicit_tx: Option<mpsc::Sender<ElicitExchange>>,
    ) -> Result<McpToolCallResult> {
        let timeout = Duration::from_secs(self.config.timeout_secs);
        let mut elicit_tx = elicit_tx;
        let start_kill_epoch = self.kill_epoch.load(Ordering::Acquire);

        let mut base = json!({"name": tool, "arguments": args});
        let mut request_state: Option<Value> = None;
        let mut input_responses: Option<Value> = None;
        let mut rounds = 0;
        let mut call_gen: Option<u64> = None;
        let mut is_stdio = false;

        let result = loop {
            rounds += 1;
            if rounds > MAX_MRTR_ROUNDS {
                break Err(RpcError::Protocol {
                    code: None,
                    message: "too many MRTR rounds from server".to_string(),
                    data: None,
                });
            }
            if let Some(state_token) = request_state.take() {
                base["requestState"] = state_token;
            }
            if let Some(responses) = input_responses.take() {
                base["inputResponses"] = responses;
            }

            // Hold `self.state` only around the JSON-RPC round-trip, never across
            // interactive user elicitation waits so `kill()`/`shutdown()` cannot deadlock.
            let round_result = {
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
                    drop(state);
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
                let current_gen = self.conn_gen.load(Ordering::Acquire);
                match call_gen {
                    None => call_gen = Some(current_gen),
                    Some(expected) if expected != current_gen => {
                        break Err(RpcError::Transport(anyhow!(
                            "MCP server '{}' reconnected or stopped during tool call",
                            self.config.name
                        )));
                    }
                    Some(_) => {}
                }
                let transport = match state.as_mut() {
                    Some(t) => t,
                    None => {
                        break Err(RpcError::Transport(anyhow!(
                            "MCP server '{}' is not connected",
                            self.config.name
                        )));
                    }
                };
                is_stdio = matches!(transport, TransportState::Stdio(_));
                match transport {
                    TransportState::Stdio(conn) => {
                        stdio_send_request(conn, "tools/call", base.clone(), timeout).await
                    }
                    TransportState::Http(conn) => {
                        self.http_request_with_session_recovery(conn, "tools/call", base.clone())
                            .await
                    }
                }
            };

            match round_result {
                Ok(value) => match mrtr_action(&value) {
                    MrtrAction::Complete => break Ok(value),
                    MrtrAction::InputRequired {
                        input_requests,
                        state: next_state,
                    } => {
                        let elicit_outcome = tokio::select! {
                            biased;
                            () = self.wait_killed(start_kill_epoch) => {
                                Err(RpcError::Transport(anyhow!(
                                    "MCP server '{}' stopped while awaiting elicitation",
                                    self.config.name
                                )))
                            }
                            res = collect_input_responses(
                                &input_requests,
                                &next_state,
                                &mut elicit_tx,
                                timeout,
                            ) => res,
                        };
                        match elicit_outcome {
                            Ok(Some(responses)) => {
                                request_state = Some(next_state);
                                input_responses = Some(responses);
                            }
                            Ok(None) => {
                                break Err(RpcError::Protocol {
                                    code: None,
                                    message: "server cancelled the request".to_string(),
                                    data: None,
                                })
                            }
                            Err(err) => break Err(err),
                        }
                    }
                    MrtrAction::Invalid => {
                        break Err(RpcError::Protocol {
                            code: None,
                            message: "server returned an unknown resultType; expected \"complete\" or \"input_required\"".to_string(),
                            data: Some(value),
                        })
                    }
                },
                Err(err) => break Err(err),
            }
        };

        let effective_gen = call_gen.unwrap_or_else(|| self.conn_gen.load(Ordering::Acquire));
        match result {
            Ok(value) => Ok(parse_call_result(&value)),
            Err(err) => Err(self
                .handle_rpc_error_for_gen(effective_gen, err, is_stdio)
                .await),
        }
    }
}

fn parse_call_result(value: &Value) -> McpToolCallResult {
    let is_error = value
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut text = String::new();
    let mut images = Vec::new();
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
                        .unwrap_or("image/png");
                    if let Some(data) = item
                        .get("data")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        images.push(McpImageContent {
                            mime_type: mime.to_string(),
                            data_base64: data.to_string(),
                        });
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&format!("[image: {mime}]"));
                    } else {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&format!("[{mime} content omitted]"));
                    }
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
                            let mime = item
                                .pointer("/resource/mimeType")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if mime.to_ascii_lowercase().starts_with("image/")
                                && !blob.trim().is_empty()
                            {
                                images.push(McpImageContent {
                                    mime_type: mime.to_string(),
                                    data_base64: blob.to_string(),
                                });
                                format!("[image resource '{uri}': {mime}]")
                            } else {
                                format!(
                                    "[binary resource '{uri}' ({} base64 chars) omitted]",
                                    blob.len()
                                )
                            }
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
        } else if !images.is_empty() {
            text = "(see attached image)".to_string();
        }
    }
    McpToolCallResult {
        is_error,
        text,
        images,
    }
}

enum MrtrAction {
    Complete,
    InputRequired {
        input_requests: Vec<(String, Value)>,
        state: Value,
    },
    Invalid,
}

fn mrtr_action(value: &Value) -> MrtrAction {
    match value.get("resultType").and_then(Value::as_str) {
        None | Some("complete") => MrtrAction::Complete,
        Some("input_required") => {
            let Some(input_requests) = value.get("inputRequests").and_then(Value::as_object) else {
                return MrtrAction::Invalid;
            };
            let Some(state) = value.get("requestState").cloned() else {
                return MrtrAction::Invalid;
            };
            MrtrAction::InputRequired {
                input_requests: input_requests
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                state,
            }
        }
        Some(_) => MrtrAction::Invalid,
    }
}

async fn collect_input_responses(
    input_requests: &[(String, Value)],
    request_state: &Value,
    elicit_tx: &mut Option<mpsc::Sender<ElicitExchange>>,
    timeout: Duration,
) -> std::result::Result<Option<Value>, RpcError> {
    let mut responses = serde_json::Map::new();
    for (name, request) in input_requests {
        let Some(kind) = input_request_kind(request) else {
            responses.insert(
                name.clone(),
                json!({
                    "action": "error",
                    "message": "harness does not support this request type"
                }),
            );
            continue;
        };
        let Some(elicit_tx) = elicit_tx.as_mut() else {
            return Err(RpcError::Protocol {
                code: None,
                message: "MCP server requires elicitation input, but no user channel is available; decline the call or run interactively".to_string(),
                data: None,
            });
        };
        let elicit = ElicitRequest::parse(kind, request);
        let (reply_tx, reply_rx) = oneshot::channel();
        let sent = elicit_tx.send((elicit, reply_tx)).await;
        let reply = match sent {
            Ok(()) => match tokio::time::timeout(timeout, reply_rx).await {
                Ok(Ok(reply)) => reply,
                Ok(Err(_)) | Err(_) => ElicitReply::Decline("no elicitation response".into()),
            },
            Err(_) => ElicitReply::Decline("no elicitation response".into()),
        };
        let was_cancel = matches!(reply, ElicitReply::Cancel);
        let outcome = match reply {
            ElicitReply::Accept(content) => {
                json!({"action": "accept", "content": content, "requestState": request_state})
            }
            ElicitReply::Cancel => {
                json!({"action": "cancel", "requestState": request_state})
            }
            ElicitReply::Decline(reason) => json!({
                "action": "error",
                "message": reason,
                "requestState": request_state,
            }),
        };
        responses.insert(name.clone(), outcome);
        if was_cancel {
            return Ok(None);
        }
    }
    Ok(Some(Value::Object(responses)))
}

fn input_request_kind(request: &Value) -> Option<ElicitKind> {
    if request.get("mode").is_some() {
        return Some(ElicitKind::Deprecated);
    }
    if request.get("message").is_some() || request.get("requestedSchema").is_some() {
        return Some(ElicitKind::Form);
    }
    if request.get("url").is_some() {
        return Some(ElicitKind::Url);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_call_result_extracts_images_and_image_resources() {
        let val = json!({
            "content": [
                { "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" },
                {
                    "type": "resource",
                    "resource": {
                        "uri": "file:///tmp/shot.webp",
                        "mimeType": "image/webp",
                        "blob": "UklGRg=="
                    }
                },
                {
                    "type": "resource",
                    "resource": {
                        "uri": "file:///tmp/blob.bin",
                        "mimeType": "application/octet-stream",
                        "blob": "AAAA"
                    }
                }
            ],
            "isError": false
        });
        let parsed = parse_call_result(&val);
        assert!(!parsed.is_error);
        assert_eq!(parsed.images.len(), 2);
        assert_eq!(parsed.images[0].mime_type, "image/png");
        assert_eq!(parsed.images[1].mime_type, "image/webp");
        assert!(parsed.text.contains("[image: image/png]"));
        assert!(parsed
            .text
            .contains("[image resource 'file:///tmp/shot.webp': image/webp]"));
        assert!(parsed
            .text
            .contains("[binary resource 'file:///tmp/blob.bin'"));
    }

    #[test]
    fn parse_call_result_uses_placeholder_for_image_only_response() {
        let val = json!({
            "content": [
                { "type": "image", "data": "AAAA", "mimeType": "image/jpeg" }
            ]
        });
        let parsed = parse_call_result(&val);
        assert_eq!(parsed.images.len(), 1);
        assert!(!parsed.text.is_empty());
    }
}
