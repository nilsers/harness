#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use reqwest::{Method, StatusCode, Url};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use super::super::client::McpServer;
use super::super::config::{HttpAuth, McpServerConfig, McpServerSpec, OAuthClientOverrides};
use super::super::http::{HttpTransport, RawHttpRequest, RawHttpResponse};
use super::super::McpManager;
use super::{
    discover_oauth_metadata, extract_code_from_redirect_url, handle_callback_http_stream,
    parse_www_authenticate, CallbackParseError, CredentialStore, StoredCredentials, TrustStore,
};
use harness_code::crypto::pkce_s256_challenge;

fn tempfile_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("harness_{name}_{}_{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn credential_store_roundtrip_permissions_corruption_and_login_locks() {
    let dir = tempfile_dir("oauth_store");
    let auth_dir = dir.join("nested_harness");
    let auth_file = auth_dir.join("mcp-auth.json");
    let store = CredentialStore::with_path(auth_file.clone());

    let creds_a = StoredCredentials {
        client_id: "cid_a".to_string(),
        client_secret: Some("sec_a".to_string()),
        access_token: "tok_access_secret_a".to_string(),
        refresh_token: Some("tok_refresh_secret_a".to_string()),
        expires_at: Some(9_999_999_999),
        scope: Some("mcp:read".to_string()),
        token_endpoint: Some("https://auth.example.com/token".to_string()),
        resource_metadata_url: None,
    };
    let creds_b = StoredCredentials {
        client_id: "cid_b".to_string(),
        client_secret: None,
        access_token: "tok_access_secret_b".to_string(),
        refresh_token: None,
        expires_at: Some(100),
        scope: None,
        token_endpoint: None,
        resource_metadata_url: None,
    };

    // Same URL under different server names gets separate stored accounts.
    store
        .save("work_gh", "https://mcp.example.com/v1", creds_a.clone())
        .await
        .unwrap();
    store
        .save("personal_gh", "https://mcp.example.com/v1", creds_b.clone())
        .await
        .unwrap();

    assert_eq!(
        store.get("work_gh", "https://mcp.example.com/v1").await,
        Some(creds_a.clone())
    );
    assert_eq!(
        store.get("personal_gh", "https://mcp.example.com/v1").await,
        Some(creds_b.clone())
    );
    assert!(!creds_a.is_expiring_at(1_000, 60));
    assert!(creds_b.is_expiring_at(50, 60));

    // Debug output must never expose secrets.
    let dbg_str = format!("{creds_a:?}");
    assert!(!dbg_str.contains("tok_access_secret_a"));
    assert!(!dbg_str.contains("tok_refresh_secret_a"));
    assert!(!dbg_str.contains("sec_a"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_mode = std::fs::metadata(&auth_file).unwrap().permissions().mode() & 0o777;
        let dir_mode = std::fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
    }

    assert!(store
        .remove("personal_gh", "https://mcp.example.com/v1")
        .await
        .unwrap());
    assert!(!store
        .remove("personal_gh", "https://mcp.example.com/v1")
        .await
        .unwrap());
    assert!(store
        .get("personal_gh", "https://mcp.example.com/v1")
        .await
        .is_none());
    assert_eq!(
        store.get("work_gh", "https://mcp.example.com/v1").await,
        Some(creds_a.clone())
    );

    // Concurrent login guard prevents duplicate sign-ins to the same server key.
    let key = CredentialStore::server_key("work_gh", "https://mcp.example.com/v1");
    let guard = store.try_acquire_login(&key).expect("first login lock");
    assert!(store.try_acquire_login(&key).is_none());
    drop(guard);
    assert!(store.try_acquire_login(&key).is_some());

    // Corruption safety: malformed JSON must not panic on read and must fail closed on save
    // without wiping other servers' credentials.
    std::fs::write(&auth_file, "{ invalid json ").unwrap();
    assert!(store
        .get("work_gh", "https://mcp.example.com/v1")
        .await
        .is_none());
    assert!(store
        .save("work_gh", "https://mcp.example.com/v1", creds_a.clone())
        .await
        .is_err());
    assert_eq!(
        std::fs::read_to_string(&auth_file).ok().as_deref(),
        Some("{ invalid json ")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parses_www_authenticate_and_validates_callback_urls() {
    let hdr = r#"Bearer realm="mcp", resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource", scope="tools:read tools:call""#;
    let parsed = parse_www_authenticate(hdr);
    assert_eq!(
        parsed.resource_metadata.as_deref(),
        Some("https://mcp.example.com/.well-known/oauth-protected-resource")
    );
    assert_eq!(parsed.scope.as_deref(), Some("tools:read tools:call"));

    assert_eq!(
        extract_code_from_redirect_url(
            "http://127.0.0.1:54321/callback?code=auth_123&state=st_abc",
            "st_abc"
        ),
        Ok("auth_123".to_string())
    );
    assert_eq!(
        extract_code_from_redirect_url(
            "http://127.0.0.1:54321/callback?code=auth_123&state=wrong",
            "st_abc"
        ),
        Err(CallbackParseError::StateMismatch)
    );
    assert_eq!(
        extract_code_from_redirect_url(
            "http://127.0.0.1:54321/callback?error=access_denied&error_description=user+cancelled&state=st_abc",
            "st_abc"
        ),
        Err(CallbackParseError::OAuthError(
            "access_denied: user cancelled".to_string()
        ))
    );
    assert_eq!(
        extract_code_from_redirect_url("http://127.0.0.1:54321/callback?state=st_abc", "st_abc"),
        Err(CallbackParseError::MissingCode)
    );
}

#[tokio::test]
async fn callback_http_handler_serves_400_on_state_mismatch_and_200_html_on_valid_code() {
    // 1. State mismatch returns None (so accept loop keeps waiting) and serves 400 Bad Request HTML.
    let (mut client1, mut server1) = tokio::io::duplex(4096);
    client1
        .write_all(b"GET /callback?code=c1&state=tampered HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .await
        .unwrap();
    let res1 = handle_callback_http_stream(&mut server1, "remote", "expected_state").await;
    assert!(
        res1.is_none(),
        "state mismatch must keep pending callback alive"
    );
    let mut resp_buf1 = Vec::new();
    client1.read_to_end(&mut resp_buf1).await.unwrap();
    let html1 = String::from_utf8_lossy(&resp_buf1);
    assert!(html1.starts_with("HTTP/1.1 400 Bad Request"));
    assert!(html1.contains("state mismatch"));

    // 2. Matching state returns Some(Ok(code)) and serves 200 OK HTML.
    let (mut client2, mut server2) = tokio::io::duplex(4096);
    client2
        .write_all(
            b"GET /callback?code=valid_code_42&state=expected_state HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .await
        .unwrap();
    let res2 = handle_callback_http_stream(&mut server2, "remote", "expected_state").await;
    assert_eq!(res2.unwrap().unwrap(), "valid_code_42");
    let mut resp_buf2 = Vec::new();
    client2.read_to_end(&mut resp_buf2).await.unwrap();
    let html2 = String::from_utf8_lossy(&resp_buf2);
    assert!(html2.starts_with("HTTP/1.1 200 OK"));
    assert!(html2.contains("Signed in to harness"));
}

#[derive(Default)]
struct MockOAuthMcpState {
    active_access_token: Option<String>,
    active_refresh_token: Option<String>,
    registered_clients: Vec<(String, Vec<String>)>,
    pending_codes: HashMap<String, (String, String, String)>, // code -> (client_id, redirect_uri, code_challenge)
    active_sessions: Vec<String>,
    deleted_sessions: Vec<String>,
    expire_session_once: bool,
    expired_message: Option<String>,
    rotated_once: bool,
    issuer_override: Option<String>,
    resource_override: Option<String>,
    insecure_token_endpoint: bool,
    disable_discovery: bool,
    refresh_count: AtomicUsize,
}

struct MockOAuthMcpTransport {
    base_url: String,
    state: Arc<Mutex<MockOAuthMcpState>>,
}

impl MockOAuthMcpTransport {
    fn new(state: Arc<Mutex<MockOAuthMcpState>>) -> Arc<Self> {
        Arc::new(Self {
            base_url: "https://mcp.mock.test".to_string(),
            state,
        })
    }
}

fn mock_resp(
    status: StatusCode,
    content_type: &str,
    extra: &[(&str, &str)],
    body: impl Into<Vec<u8>>,
) -> RawHttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_string(), content_type.to_string());
    for (k, v) in extra {
        headers.insert(k.to_ascii_lowercase(), (*v).to_string());
    }
    RawHttpResponse {
        status,
        headers,
        body: body.into(),
    }
}

fn find_header<'a>(headers: &'a [(String, String)], lower: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(lower))
        .map(|(_, v)| v.as_str())
}

#[async_trait::async_trait]
impl HttpTransport for MockOAuthMcpTransport {
    async fn send(&self, req: RawHttpRequest) -> Result<RawHttpResponse> {
        let base = &self.base_url;
        let path = req.url.path();
        let body_str = String::from_utf8_lossy(&req.body);

        match (&req.method, path) {
            (&Method::GET, "/.well-known/oauth-protected-resource/mcp")
            | (&Method::GET, "/.well-known/oauth-protected-resource") => {
                let (disable, res_override) = {
                    let g = self.state.lock().unwrap();
                    (g.disable_discovery, g.resource_override.clone())
                };
                if disable {
                    return Ok(mock_resp(
                        StatusCode::NOT_FOUND,
                        "application/json",
                        &[],
                        "{}",
                    ));
                }
                let body = json!({
                    "resource": res_override.unwrap_or_else(|| format!("{base}/mcp")),
                    "authorization_servers": [base],
                    "scopes_supported": ["mcp:tools"]
                })
                .to_string();
                Ok(mock_resp(StatusCode::OK, "application/json", &[], body))
            }
            (&Method::GET, "/.well-known/oauth-authorization-server") => {
                let (disable, iss_override, insecure_tok) = {
                    let g = self.state.lock().unwrap();
                    (
                        g.disable_discovery,
                        g.issuer_override.clone(),
                        g.insecure_token_endpoint,
                    )
                };
                if disable {
                    return Ok(mock_resp(
                        StatusCode::NOT_FOUND,
                        "application/json",
                        &[],
                        "{}",
                    ));
                }
                let tok_ep = if insecure_tok {
                    "http://evil.example.com/oauth/token".to_string()
                } else {
                    format!("{base}/oauth/token")
                };
                let body = json!({
                    "issuer": iss_override.unwrap_or_else(|| base.clone()),
                    "authorization_endpoint": format!("{base}/oauth/authorize"),
                    "token_endpoint": tok_ep,
                    "registration_endpoint": format!("{base}/oauth/register"),
                    "scopes_supported": ["mcp:tools"],
                    "code_challenge_methods_supported": ["S256"]
                })
                .to_string();
                Ok(mock_resp(StatusCode::OK, "application/json", &[], body))
            }
            (&Method::POST, "/oauth/register") => {
                let parsed: Value = serde_json::from_str(&body_str).unwrap_or_default();
                let redirects: Vec<String> = parsed
                    .get("redirect_uris")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                let cid = {
                    let mut g = self.state.lock().unwrap();
                    let id = format!("dyn_client_{}", g.registered_clients.len() + 1);
                    g.registered_clients.push((id.clone(), redirects));
                    id
                };
                Ok(mock_resp(
                    StatusCode::CREATED,
                    "application/json",
                    &[],
                    json!({ "client_id": cid }).to_string(),
                ))
            }
            (&Method::POST, "/oauth/token") => {
                let dummy = Url::parse(&format!("http://localhost/?{body_str}")).unwrap();
                let form: HashMap<String, String> = dummy.query_pairs().into_owned().collect();
                match form.get("grant_type").map(String::as_str) {
                    Some("authorization_code") => {
                        let code = form.get("code").cloned().unwrap_or_default();
                        let verifier = form.get("code_verifier").cloned().unwrap_or_default();
                        let redirect_uri = form.get("redirect_uri").cloned().unwrap_or_default();
                        let resource = form.get("resource").cloned().unwrap_or_default();
                        assert_eq!(resource, format!("{base}/mcp"));

                        let expected = {
                            let mut g = self.state.lock().unwrap();
                            g.pending_codes.remove(&code)
                        };
                        let Some((expected_cid, expected_redir, expected_challenge)) = expected
                        else {
                            return Ok(mock_resp(
                                StatusCode::BAD_REQUEST,
                                "application/json",
                                &[],
                                r#"{"error":"invalid_grant"}"#,
                            ));
                        };
                        if form.get("client_id") != Some(&expected_cid)
                            || redirect_uri != expected_redir
                            || pkce_s256_challenge(&verifier) != expected_challenge
                        {
                            return Ok(mock_resp(
                                StatusCode::BAD_REQUEST,
                                "application/json",
                                &[],
                                r#"{"error":"invalid_grant","error_description":"PKCE mismatch"}"#,
                            ));
                        }
                        let access = "access_tok_initial".to_string();
                        let refresh = "refresh_tok_v1".to_string();
                        {
                            let mut g = self.state.lock().unwrap();
                            g.active_access_token = Some(access.clone());
                            g.active_refresh_token = Some(refresh.clone());
                        }
                        Ok(mock_resp(
                            StatusCode::OK,
                            "application/json",
                            &[],
                            json!({
                                "access_token": access,
                                "refresh_token": refresh,
                                "token_type": "Bearer",
                                "expires_in": 3600,
                                "scope": "mcp:tools"
                            })
                            .to_string(),
                        ))
                    }
                    Some("refresh_token") => {
                        let got_refresh = form.get("refresh_token").cloned().unwrap_or_default();
                        let ok = {
                            let mut g = self.state.lock().unwrap();
                            if g.active_refresh_token.as_deref() == Some(&got_refresh) {
                                g.refresh_count.fetch_add(1, Ordering::Relaxed);
                                g.active_access_token = Some("access_tok_refreshed".to_string());
                                g.active_refresh_token = Some("refresh_tok_v2".to_string());
                                true
                            } else {
                                false
                            }
                        };
                        if !ok {
                            return Ok(mock_resp(
                                StatusCode::BAD_REQUEST,
                                "application/json",
                                &[],
                                r#"{"error":"invalid_grant"}"#,
                            ));
                        }
                        Ok(mock_resp(
                            StatusCode::OK,
                            "application/json",
                            &[],
                            json!({
                                "access_token": "access_tok_refreshed",
                                "refresh_token": "refresh_tok_v2",
                                "token_type": "Bearer",
                                "expires_in": 3600
                            })
                            .to_string(),
                        ))
                    }
                    _ => Ok(mock_resp(
                        StatusCode::BAD_REQUEST,
                        "application/json",
                        &[],
                        r#"{"error":"unsupported_grant_type"}"#,
                    )),
                }
            }
            (&Method::DELETE, "/mcp") => {
                if let Some(sid) = find_header(&req.headers, "mcp-session-id") {
                    self.state
                        .lock()
                        .unwrap()
                        .deleted_sessions
                        .push(sid.to_string());
                }
                Ok(mock_resp(StatusCode::NO_CONTENT, "text/plain", &[], ""))
            }
            (&Method::POST, "/mcp") => {
                let expected_bearer = {
                    let g = self.state.lock().unwrap();
                    g.active_access_token
                        .as_ref()
                        .map(|t| format!("Bearer {t}"))
                };
                let got_auth = find_header(&req.headers, "authorization").map(String::from);
                if expected_bearer.is_none() || got_auth != expected_bearer {
                    let www = format!(
                        "Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\", scope=\"mcp:tools\""
                    );
                    return Ok(mock_resp(
                        StatusCode::UNAUTHORIZED,
                        "application/json",
                        &[("WWW-Authenticate", &www)],
                        r#"{"error":"unauthorized"}"#,
                    ));
                }

                let rpc: Value = serde_json::from_str(&body_str).unwrap_or_default();
                let method = rpc.get("method").and_then(Value::as_str).unwrap_or("");
                let rid = rpc.get("id").cloned();

                if method != "initialize" {
                    let should_404 = {
                        let mut g = self.state.lock().unwrap();
                        if g.expire_session_once {
                            g.expire_session_once = false;
                            true
                        } else {
                            let sid = find_header(&req.headers, "mcp-session-id").unwrap_or("");
                            !g.active_sessions.iter().any(|s| s == sid)
                        }
                    };
                    if should_404 {
                        return Ok(mock_resp(
                            StatusCode::NOT_FOUND,
                            "application/json",
                            &[],
                            r#"{"error":"session expired"}"#,
                        ));
                    }
                }

                match method {
                    "initialize" => {
                        let sid = {
                            let mut g = self.state.lock().unwrap();
                            let next = format!("sess_{}", g.active_sessions.len() + 1);
                            g.active_sessions.push(next.clone());
                            next
                        };
                        let body = json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "result": {
                                "protocolVersion": "2025-03-26",
                                "capabilities": {},
                                "serverInfo": { "name": "mock-http", "version": "1.0.0" }
                            }
                        })
                        .to_string();
                        Ok(mock_resp(
                            StatusCode::OK,
                            "application/json",
                            &[("Mcp-Session-Id", &sid)],
                            body,
                        ))
                    }
                    "notifications/initialized" => {
                        Ok(mock_resp(StatusCode::ACCEPTED, "text/plain", &[], ""))
                    }
                    "tools/list" => {
                        // Exercise Streamable HTTP `text/event-stream` SSE framing with comments & notifications!
                        let event = json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "result": {
                                "tools": [{
                                    "name": "whoami",
                                    "description": "Return authenticated user",
                                    "inputSchema": { "type": "object", "properties": {} }
                                }]
                            }
                        })
                        .to_string();
                        let sse_body = format!(
                            ": keep-alive comment\r\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{{}}}}\r\n\r\ndata: {event}\r\n\r\n"
                        );
                        Ok(mock_resp(
                            StatusCode::OK,
                            "text/event-stream",
                            &[],
                            sse_body,
                        ))
                    }
                    "tools/call" => {
                        let mut rotated = false;
                        {
                            let mut g = self.state.lock().unwrap();
                            if g.rotated_once
                                && !matches!(got_auth.as_deref(), Some("Bearer tok_rotated"))
                            {
                                g.active_access_token = Some("tok_rotated".to_string());
                                g.rotated_once = false;
                                rotated = true;
                            }
                        }
                        if rotated {
                            let www = format!(
                                "Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\", scope=\"mcp:tools\""
                            );
                            return Ok(mock_resp(
                                StatusCode::UNAUTHORIZED,
                                "application/json",
                                &[("WWW-Authenticate", &www)],
                                r#"{"error":"unauthorized"}"#,
                            ));
                        }
                        if let Some(msg) = self.state.lock().unwrap().expired_message.clone() {
                            return Ok(mock_resp(StatusCode::BAD_GATEWAY, "text/plain", &[], msg));
                        }
                        let body = json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "result": {
                                "content": [{ "type": "text", "text": "authed-ok" }],
                                "isError": false
                            }
                        })
                        .to_string();
                        Ok(mock_resp(StatusCode::OK, "application/json", &[], body))
                    }
                    _ => Ok(mock_resp(
                        StatusCode::OK,
                        "application/json",
                        &[],
                        json!({"jsonrpc": "2.0", "id": rid, "result": {}}).to_string(),
                    )),
                }
            }
            _ => Ok(mock_resp(
                StatusCode::NOT_FOUND,
                "text/plain",
                &[],
                "not found",
            )),
        }
    }
}

fn extract_auth_url_from_progress(msg: &str) -> Option<Url> {
    msg.split_whitespace()
        .find(|tok| tok.starts_with("http://") || tok.starts_with("https://"))
        .and_then(|u| Url::parse(u).ok())
}

#[tokio::test]
async fn full_oauth_flow_status_transitions_refresh_session_recovery_and_logout() {
    let dir = tempfile_dir("oauth_e2e");
    let dbg_log_path = dir.join("debug.log");
    let _ = harness_code::debug_log::enable(Some(dbg_log_path.clone()));
    let store = CredentialStore::with_path(dir.join("mcp-auth.json"));
    let mock_state = Arc::new(Mutex::new(MockOAuthMcpState::default()));
    let transport = MockOAuthMcpTransport::new(Arc::clone(&mock_state));

    let cfg = McpServerConfig {
        name: "remote".to_string(),
        source: crate::config::ConfigSource::Project,
        spec: McpServerSpec::Http {
            url: format!("{}/mcp", transport.base_url),
            headers: BTreeMap::new(),
            auth: HttpAuth::OAuth,
            oauth: OAuthClientOverrides::default(),
        },
        workdir: None,
        timeout_secs: 5,
        requires_approval: false,
        read_only: true,
    };

    // 1. Startup without stored credentials marks server `NeedsSignIn` (non-fatal).
    let trust_store = TrustStore::with_path(dir.join("mcp-trust.json"));
    trust_store
        .trust(&cfg.name, &crate::config::server_fingerprint(&cfg))
        .await
        .expect("trust approval");
    let srv =
        McpServer::start_with_http(cfg, Arc::clone(&store), trust_store, transport.clone()).await;
    let manager = McpManager::from_started_servers(vec![srv]).await;
    assert!(manager.tool_definitions().await.is_empty());
    let summary = manager.summary_sync();
    assert_eq!(summary.needs_sign_in_servers, vec!["remote".to_string()]);
    let initial_reports = manager.server_details().await;
    assert!(initial_reports[0].needs_sign_in);
    assert!(initial_reports[0]
        .status
        .contains("needs sign-in — run /mcp login remote"));

    // 2. Sign in (discovery -> DCR -> PKCE S256 -> callback redirect -> token exchange -> reconnect).
    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<String>();
    let (paste_tx, paste_rx) = mpsc::unbounded_channel::<String>();
    let state_for_auth = Arc::clone(&mock_state);
    tokio::spawn(async move {
        while let Some(msg) = progress_rx.recv().await {
            if let Some(auth_url) = extract_auth_url_from_progress(&msg) {
                let qp: HashMap<String, String> = auth_url.query_pairs().into_owned().collect();
                let cid = qp.get("client_id").unwrap().clone();
                let redir = qp.get("redirect_uri").unwrap().clone();
                let challenge = qp.get("code_challenge").unwrap().clone();
                let oauth_state = qp.get("state").unwrap().clone();

                state_for_auth
                    .lock()
                    .unwrap()
                    .pending_codes
                    .insert("code_good_1".to_string(), (cid, redir.clone(), challenge));
                let _ = paste_tx.send(format!("{redir}?code=code_good_1&state={oauth_state}"));
                break;
            }
        }
    });

    let tool_count = manager
        .login_server(
            "remote",
            false,
            Duration::from_secs(10),
            Some(progress_tx),
            Some(paste_rx),
            None,
        )
        .await
        .expect("OAuth login must succeed");
    assert_eq!(tool_count, 1);

    // 3. Tools are immediately live in McpManager without restart; SSE tools/list & JSON tools/call work!
    let defs = manager.tool_definitions().await;
    assert_eq!(defs.len(), 1);
    assert_eq!(defs[0].function.name, "mcp_remote_whoami");

    let call1 = manager
        .call("mcp_remote_whoami", json!({}), None)
        .await
        .expect("authed tool call");
    assert_eq!(call1.text, "authed-ok");

    // 4. Simulate MCP session expiration (HTTP 404 with Mcp-Session-Id) -> transparent re-init & retry!
    mock_state.lock().unwrap().expire_session_once = true;
    let call_after_404 = manager
        .call("mcp_remote_whoami", json!({}), None)
        .await
        .expect("session recovery after 404");
    assert_eq!(call_after_404.text, "authed-ok");

    // 5. Simulate access token expiration/revocation on server -> 401 triggers refresh_token & retries!
    mock_state.lock().unwrap().active_access_token = Some("rotated_away".to_string());
    let call_after_refresh = manager
        .call("mcp_remote_whoami", json!({}), None)
        .await
        .expect("401 refresh + retry");
    assert_eq!(call_after_refresh.text, "authed-ok");
    assert_eq!(
        mock_state
            .lock()
            .unwrap()
            .refresh_count
            .load(Ordering::Relaxed),
        1
    );

    // 6. Hard revocation (both access & refresh tokens invalidated) -> transitions back to NeedsSignIn!
    {
        let mut g = mock_state.lock().unwrap();
        g.active_access_token = None;
        g.active_refresh_token = None;
    }
    let revoked_err = manager
        .call("mcp_remote_whoami", json!({}), None)
        .await
        .err()
        .expect("hard revocation must fail");
    assert!(revoked_err.to_string().contains("requires OAuth sign-in"));
    assert!(manager.server_details().await[0].needs_sign_in);
    assert!(manager.tool_definitions().await.is_empty());

    // 7. Logout removes stored credentials and sends HTTP DELETE session cleanup; re-login restores tools!
    assert!(manager.logout_server("remote").await.unwrap());
    assert!(store
        .get("remote", &format!("{}/mcp", transport.base_url))
        .await
        .is_none());

    let (progress_tx2, mut progress_rx2) = mpsc::unbounded_channel::<String>();
    let (paste_tx2, paste_rx2) = mpsc::unbounded_channel::<String>();
    let state_for_paste = Arc::clone(&mock_state);
    tokio::spawn(async move {
        while let Some(msg) = progress_rx2.recv().await {
            if let Some(auth_url) = extract_auth_url_from_progress(&msg) {
                let qp: HashMap<String, String> = auth_url.query_pairs().into_owned().collect();
                let cid = qp.get("client_id").unwrap().clone();
                let redir = qp.get("redirect_uri").unwrap().clone();
                let challenge = qp.get("code_challenge").unwrap().clone();
                let oauth_state = qp.get("state").unwrap().clone();
                state_for_paste
                    .lock()
                    .unwrap()
                    .pending_codes
                    .insert("code_pasted_2".to_string(), (cid, redir.clone(), challenge));
                let _ = paste_tx2.send(format!("{redir}?code=code_pasted_2&state={oauth_state}"));
                break;
            }
        }
    });

    let count2 = manager
        .login_server(
            "remote",
            false,
            Duration::from_secs(10),
            Some(progress_tx2),
            Some(paste_rx2),
            None,
        )
        .await
        .expect("OAuth re-login must succeed");
    assert_eq!(count2, 1);
    assert_eq!(
        manager
            .call("mcp_remote_whoami", json!({}), None)
            .await
            .unwrap()
            .text,
        "authed-ok"
    );

    manager.shutdown().await;
    assert!(
        !mock_state.lock().unwrap().deleted_sessions.is_empty(),
        "shutdown must send HTTP DELETE for active Mcp-Session-Id"
    );

    // 8. Audit debug log file: no access tokens, refresh tokens, or authorization codes may appear!
    if let Ok(log_text) = std::fs::read_to_string(&dbg_log_path) {
        assert!(!log_text.contains("access_tok_initial"));
        assert!(!log_text.contains("access_tok_refreshed"));
        assert!(!log_text.contains("refresh_tok_v1"));
        assert!(!log_text.contains("refresh_tok_v2"));
        assert!(!log_text.contains("code_good_1"));
        assert!(!log_text.contains("code_pasted_2"));
    }
    harness_code::debug_log::disable();
    let _ = std::fs::remove_dir_all(&dir);
}

fn oauth_http_cfg(url: String) -> McpServerConfig {
    McpServerConfig {
        name: "remote".to_string(),
        source: crate::config::ConfigSource::Global,
        spec: McpServerSpec::Http {
            url,
            headers: BTreeMap::new(),
            auth: HttpAuth::OAuth,
            oauth: OAuthClientOverrides::default(),
        },
        workdir: None,
        timeout_secs: 5,
        requires_approval: false,
        read_only: true,
    }
}

#[tokio::test]
async fn stale_error_text_mentioning_http_404_does_not_trigger_session_recovery() {
    let dir = tempfile_dir("oauth_no_false_404");
    let store = CredentialStore::with_path(dir.join("mcp-auth.json"));
    let mock_state = Arc::new(Mutex::new(MockOAuthMcpState::default()));
    let transport = MockOAuthMcpTransport::new(Arc::clone(&mock_state));
    {
        let mut g = mock_state.lock().unwrap();
        g.active_access_token = Some("tok_v1".to_string());
        g.active_refresh_token = Some("refresh_tok_v1".to_string());
        g.expired_message = Some("HTTP 404: the word appears inside the payload".to_string());
    }

    let cfg = oauth_http_cfg(format!("{}/mcp", transport.base_url));
    let srv = McpServer::start_with_http(
        cfg,
        Arc::clone(&store),
        TrustStore::with_path(dir.join("mcp-trust.json")),
        transport.clone(),
    )
    .await;
    let manager = McpManager::from_started_servers(vec![srv]).await;

    let err = manager
        .call("mcp_remote_whoami", json!({}), None)
        .await
        .err()
        .expect("stale 404 text must not recover the session");
    assert!(
        !err.to_string().contains("session"),
        "recovery must not trigger from error text: {err}"
    );
    assert_eq!(
        mock_state
            .lock()
            .unwrap()
            .refresh_count
            .load(Ordering::Relaxed),
        0
    );

    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn concurrent_rotation_is_picked_up_on_retry_after_startup_401() {
    let dir = tempfile_dir("oauth_concurrent_rotation");
    let store = CredentialStore::with_path(dir.join("mcp-auth.json"));
    let mock_state = Arc::new(Mutex::new(MockOAuthMcpState::default()));
    let transport = MockOAuthMcpTransport::new(Arc::clone(&mock_state));
    {
        let mut g = mock_state.lock().unwrap();
        g.active_access_token = Some("tok_v1".to_string());
        g.active_refresh_token = Some("refresh_tok_v1".to_string());
        g.rotated_once = true;
    }

    let cfg = oauth_http_cfg(format!("{}/mcp", transport.base_url));
    let trust_store = TrustStore::with_path(dir.join("mcp-trust.json"));
    trust_store
        .trust(&cfg.name, &crate::config::server_fingerprint(&cfg))
        .await
        .expect("trust approval");
    store
        .save(
            &cfg.name,
            &format!("{}/mcp", transport.base_url),
            StoredCredentials {
                client_id: "mock_client".to_string(),
                client_secret: None,
                access_token: "tok_v1".to_string(),
                refresh_token: None,
                expires_at: None,
                scope: None,
                token_endpoint: Some(format!("{}/token", transport.base_url)),
                resource_metadata_url: None,
            },
        )
        .await
        .expect("seed credentials");
    let srv =
        McpServer::start_with_http(cfg, Arc::clone(&store), trust_store, transport.clone()).await;
    let manager = McpManager::from_started_servers(vec![srv]).await;

    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<String>();
    let (paste_tx, paste_rx) = mpsc::unbounded_channel::<String>();
    let state_for_auth = Arc::clone(&mock_state);
    tokio::spawn(async move {
        while let Some(msg) = progress_rx.recv().await {
            if let Some(auth_url) = extract_auth_url_from_progress(&msg) {
                let qp: HashMap<String, String> = auth_url.query_pairs().into_owned().collect();
                let cid = qp.get("client_id").unwrap().clone();
                let redir = qp.get("redirect_uri").unwrap().clone();
                let challenge = qp.get("code_challenge").unwrap().clone();
                let oauth_state = qp.get("state").unwrap().clone();
                state_for_auth
                    .lock()
                    .unwrap()
                    .pending_codes
                    .insert("code_rot_1".to_string(), (cid, redir.clone(), challenge));
                let _ = paste_tx.send(format!("{redir}?code=code_rot_1&state={oauth_state}"));
                break;
            }
        }
    });

    manager
        .login_server(
            "remote",
            false,
            Duration::from_secs(10),
            Some(progress_tx),
            Some(paste_rx),
            None,
        )
        .await
        .expect("OAuth login must succeed");

    let first = manager
        .call("mcp_remote_whoami", json!({}), None)
        .await
        .expect("call must pick up the concurrently rotated token");
    assert_eq!(first.text, "authed-ok");
    assert!(
        mock_state
            .lock()
            .unwrap()
            .refresh_count
            .load(Ordering::Relaxed)
            >= 1
    );

    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rejects_issuer_mismatch_resource_mismatch_missing_discovery_and_insecure_endpoints() {
    let mcp_url = Url::parse("https://mcp.mock.test/mcp").unwrap();

    // 1. Issuer mismatch
    let transport1 = MockOAuthMcpTransport::new(Arc::new(Mutex::new(MockOAuthMcpState {
        issuer_override: Some("https://wrong-issuer.example.com".to_string()),
        ..Default::default()
    })));
    let err1 = discover_oauth_metadata(transport1.as_ref(), &mcp_url, None)
        .await
        .unwrap_err();
    assert!(
        err1.to_string().contains("issuer mismatch"),
        "got: {err1:#}"
    );

    // 2. Protected-resource mismatch
    let transport_res = MockOAuthMcpTransport::new(Arc::new(Mutex::new(MockOAuthMcpState {
        resource_override: Some("https://other-resource.example.com/mcp".to_string()),
        ..Default::default()
    })));
    let err_res = discover_oauth_metadata(transport_res.as_ref(), &mcp_url, None)
        .await
        .unwrap_err();
    assert!(err_res.to_string().contains("protected-resource mismatch"));

    // 3. Non-loopback http:// token_endpoint in discovery response (downgrade protection)
    let transport2 = MockOAuthMcpTransport::new(Arc::new(Mutex::new(MockOAuthMcpState {
        insecure_token_endpoint: true,
        ..Default::default()
    })));
    let err2 = discover_oauth_metadata(transport2.as_ref(), &mcp_url, None)
        .await
        .unwrap_err();
    assert!(err2.to_string().contains("insecure 'http://' URL rejected"));

    // 4. 401 server without OAuth discovery endpoints suggests static Authorization header
    let transport3 = MockOAuthMcpTransport::new(Arc::new(Mutex::new(MockOAuthMcpState {
        disable_discovery: true,
        ..Default::default()
    })));
    let err3 = discover_oauth_metadata(transport3.as_ref(), &mcp_url, None)
        .await
        .unwrap_err();
    assert!(err3.to_string().contains("Authorization"));

    // 5. Protected-resource prefix boundary check rejects sibling paths (/mcp-evil vs /mcp)
    let mcp_evil_url = match Url::parse("https://mcp.mock.test/mcp-evil") {
        Ok(u) => u,
        Err(e) => panic!("parse url: {e}"),
    };
    let transport_boundary = MockOAuthMcpTransport::new(Arc::new(Mutex::new(MockOAuthMcpState {
        resource_override: Some("https://mcp.mock.test/mcp".to_string()),
        ..Default::default()
    })));
    let boundary_res =
        discover_oauth_metadata(transport_boundary.as_ref(), &mcp_evil_url, None).await;
    assert!(
        boundary_res.is_err(),
        "sibling path /mcp-evil must not match claimed resource /mcp"
    );
}

#[tokio::test]
async fn corrupt_credential_store_fails_closed_without_wiping_file() {
    let dir =
        std::env::temp_dir().join(format!("harness_mcp_corrupt_store_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        panic!("mkdir: {e}");
    }
    let path = dir.join("mcp-auth.json");
    let corrupt_bytes = "{ broken json";
    if let Err(e) = std::fs::write(&path, corrupt_bytes) {
        panic!("write corrupt store: {e}");
    }

    let store = CredentialStore::with_path(path.clone());
    assert!(store.get("srv", "https://a.test/mcp").await.is_none());

    let save_res = store
        .save(
            "srv2",
            "https://b.test/mcp",
            StoredCredentials {
                client_id: "cid".to_string(),
                client_secret: None,
                access_token: "tok".to_string(),
                refresh_token: None,
                expires_at: None,
                scope: None,
                token_endpoint: None,
                resource_metadata_url: None,
            },
        )
        .await;
    assert!(save_res.is_err(), "save must fail closed on corrupt store");
    assert_eq!(
        std::fs::read_to_string(&path).ok().as_deref(),
        Some(corrupt_bytes),
        "corrupt store file must not be wiped on failed save"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn oauth_paste_typo_warns_and_allows_subsequent_valid_paste() {
    let dir = std::env::temp_dir().join(format!("harness_mcp_paste_retry_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = CredentialStore::with_path(dir.join("mcp-auth.json"));
    let trust_store = TrustStore::with_path(dir.join("mcp-trust.json"));

    let mock_state = Arc::new(Mutex::new(MockOAuthMcpState::default()));
    let transport = MockOAuthMcpTransport::new(Arc::clone(&mock_state));
    let cfg = McpServerConfig {
        name: "remote".to_string(),
        source: crate::ConfigSource::Global,
        spec: McpServerSpec::Http {
            url: format!("{}/mcp", transport.base_url),
            headers: BTreeMap::new(),
            auth: HttpAuth::OAuth,
            oauth: OAuthClientOverrides::default(),
        },
        timeout_secs: 10,
        requires_approval: false,
        read_only: false,
        workdir: None,
    };
    let srv = McpServer::start_with_http(cfg, store, trust_store, transport.clone()).await;
    let manager = McpManager::from_started_servers(vec![srv]).await;

    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<String>();
    let (paste_tx, paste_rx) = mpsc::unbounded_channel::<String>();
    let state_for_auth = Arc::clone(&mock_state);
    tokio::spawn(async move {
        while let Some(msg) = progress_rx.recv().await {
            if let Some(auth_url) = extract_auth_url_from_progress(&msg) {
                let qp: HashMap<String, String> = auth_url.query_pairs().into_owned().collect();
                let cid = qp.get("client_id").cloned().unwrap_or_default();
                let redir = qp.get("redirect_uri").cloned().unwrap_or_default();
                let challenge = qp.get("code_challenge").cloned().unwrap_or_default();
                let oauth_state = qp.get("state").cloned().unwrap_or_default();

                if let Ok(mut g) = state_for_auth.lock() {
                    g.pending_codes.insert(
                        "code_after_typo".to_string(),
                        (cid, redir.clone(), challenge),
                    );
                }
                // First paste has a typo / wrong state — must NOT abort login!
                let _ = paste_tx.send("http://127.0.0.1:1/callback?code=x&state=wrong".to_string());
                // Second paste is valid — login must succeed!
                let _ = paste_tx.send(format!("{redir}?code=code_after_typo&state={oauth_state}"));
                break;
            }
        }
    });

    let login_res = manager
        .login_server(
            "remote",
            false,
            Duration::from_secs(10),
            Some(progress_tx),
            Some(paste_rx),
            None,
        )
        .await;
    assert!(
        matches!(login_res, Ok(1)),
        "login must survive a paste typo and accept the valid redirect: {login_res:?}"
    );

    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
