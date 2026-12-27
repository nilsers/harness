//! JSON-RPC/HTTP protocol helpers for MCP servers.

use std::time::Duration;

use reqwest::{Method, StatusCode, Url};
use serde_json::{json, Value};

use super::super::http::{HttpTransport, RawHttpRequest};
use super::super::stdio::{parse_jsonrpc_envelope, CLIENT_INFO_NAME};
use super::super::types::{McpPrompt, McpResource, McpTool, RpcError};
use super::lifecycle::HttpConnection;
use super::lifecycle::HTTP_MCP_PROTOCOL_VERSION;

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
                data: None,
            })
        }
        Value::Object(_) => parse_jsonrpc_envelope(val),
        _ => Err(RpcError::Protocol {
            code: None,
            message: "unexpected non-object JSON-RPC response".to_string(),
            data: None,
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
            let hint = |key: &str| {
                entry
                    .get("annotations")
                    .and_then(Value::as_object)
                    .and_then(|ann| ann.get(key))
                    .and_then(Value::as_bool)
            };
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
                read_only_hint: hint("readOnlyHint"),
                destructive_hint: hint("destructiveHint"),
                idempotent_hint: hint("idempotentHint"),
            });
        }
    }
}

pub(crate) fn collect_listed_resources(listed: &Value, out: &mut Vec<McpResource>) {
    if let Some(list) = listed.get("resources").and_then(Value::as_array) {
        for entry in list {
            let uri = entry
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if uri.is_empty() {
                continue;
            }
            out.push(McpResource {
                uri,
                name: entry
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                description: entry
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                mime_type: entry
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("text/plain")
                    .to_string(),
            });
        }
    }
}

pub(crate) fn collect_listed_prompts(listed: &Value, out: &mut Vec<McpPrompt>) {
    if let Some(list) = listed.get("prompts").and_then(Value::as_array) {
        for entry in list {
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if name.is_empty() {
                continue;
            }
            out.push(McpPrompt {
                name,
                description: entry
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                arguments: entry
                    .get("arguments")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_listed_tools_parses_annotation_hints() {
        let listed = json!({
            "tools": [
                {
                    "name": "read_file",
                    "description": "reads",
                    "inputSchema": {"type": "object"},
                    "annotations": {
                        "readOnlyHint": true,
                        "destructiveHint": false,
                        "idempotentHint": true
                    }
                },
                { "name": "write_file", "description": "writes", "inputSchema": {"type": "object"} },
                {
                    "name": "delete_file",
                    "description": "deletes",
                    "inputSchema": {"type": "object"},
                    "annotations": { "readOnlyHint": false, "destructiveHint": true }
                }
            ]
        });
        let mut out = Vec::new();
        collect_listed_tools(&listed, &mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].read_only_hint, Some(true));
        assert_eq!(out[0].destructive_hint, Some(false));
        assert_eq!(out[0].idempotent_hint, Some(true));
        assert_eq!(out[1].read_only_hint, None);
        assert_eq!(out[1].destructive_hint, None);
        assert_eq!(out[1].idempotent_hint, None);
        assert_eq!(out[2].read_only_hint, Some(false));
        assert_eq!(out[2].destructive_hint, Some(true));
        assert_eq!(out[2].idempotent_hint, None);
    }
}
