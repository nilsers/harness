//! HTTP transport for MCP servers: JSON-RPC POST with SSE handling,
//! session lifecycle, and OAuth token refresh on 401.

use anyhow::{anyhow, Context};
use reqwest::{Method, StatusCode, Url};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::client::{
    extract_matching_jsonrpc, HttpConnection, McpServer, TransportState, HTTP_MCP_PROTOCOL_VERSION,
};
use super::config::HttpAuth;
use super::http::{HttpTransport, RawHttpRequest};
use super::oauth::{refresh_access_token, CredentialStore, StoredCredentials, EXPIRY_SKEW_SECS};
use super::stdio::truncate_utf8_prefix;
use super::stdio::{CLIENT_INFO_NAME, MAX_TOOLS_LIST_PAGES};
use super::types::{McpTool, RpcError};
use crate::debug_log;

const MAX_OAUTH_REFRESH_ATTEMPTS: usize = 3;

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
            super::client::collect_listed_tools(&listed, &mut tools);
            next_cursor = super::client::extract_next_cursor(&listed);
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
