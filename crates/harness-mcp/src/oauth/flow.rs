#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use reqwest::{Method, StatusCode, Url};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

use super::super::config::{validate_mcp_http_url, OAuthClientOverrides};
use super::super::http::{HttpTransport, RawHttpRequest};
use super::discovery::{
    canonical_resource_url, discover_oauth_metadata, DiscoveredOAuth, DEFAULT_HTTP_TIMEOUT,
};
use super::store::StoredCredentials;
use crate::unix_now;
use harness_code::crypto::{generate_oauth_state, generate_pkce_verifier, pkce_s256_challenge};
use harness_code::debug_log;

pub const DEFAULT_CALLBACK_TIMEOUT: Duration = Duration::from_secs(120);
const FALLBACK_LOOPBACK_PORT: u16 = 54545;
const MAX_CALLBACK_HTTP_BYTES: usize = 16 * 1024;

#[derive(Debug, Serialize)]
struct DynamicClientRegistrationRequest<'a> {
    client_name: &'a str,
    redirect_uris: Vec<&'a str>,
    grant_types: Vec<&'a str>,
    response_types: Vec<&'a str>,
    token_endpoint_auth_method: &'a str,
}

#[derive(Debug, Deserialize)]
struct DynamicClientRegistrationResponse {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
}

#[derive(Deserialize)]
struct TokenEndpointResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Deserialize)]
struct OAuthErrorBody {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

pub struct SignInOptions {
    pub server_name: String,
    pub server_url: Url,
    pub www_authenticate: Option<String>,
    pub overrides: OAuthClientOverrides,
    pub open_browser: bool,
    pub callback_timeout: Duration,
    pub progress_tx: Option<mpsc::UnboundedSender<String>>,
    pub paste_rx: Option<mpsc::UnboundedReceiver<String>>,
    pub cancel_rx: Option<oneshot::Receiver<()>>,
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn form_encode(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut dummy = Url::parse("http://localhost/").expect("static valid url");
    {
        let mut qp = dummy.query_pairs_mut();
        for (k, v) in pairs {
            qp.append_pair(k, v);
        }
    }
    dummy.query().unwrap_or("").as_bytes().to_vec()
}

async fn resolve_client_credentials(
    http: &dyn HttpTransport,
    discovered: &DiscoveredOAuth,
    overrides: &OAuthClientOverrides,
    redirect_uri: &str,
) -> Result<(String, Option<String>)> {
    if let Some(ref cid) = overrides.client_id {
        return Ok((cid.clone(), overrides.client_secret.clone()));
    }

    let Some(ref reg_url) = discovered.registration_endpoint else {
        bail!(
            "OAuth server does not advertise dynamic client registration ('registration_endpoint'). \
             Configure '\"oauth\": {{ \"client_id\": \"...\" }}' or a static '\"Authorization\"' header in mcp.json."
        );
    };

    let body = DynamicClientRegistrationRequest {
        client_name: "harness",
        redirect_uris: vec![redirect_uri],
        grant_types: vec!["authorization_code", "refresh_token"],
        response_types: vec!["code"],
        token_endpoint_auth_method: "none",
    };

    let resp = http
        .send(RawHttpRequest {
            method: Method::POST,
            url: reg_url.clone(),
            headers: vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                ("Accept".to_string(), "application/json".to_string()),
            ],
            body: serde_json::to_vec(&body)?,
            timeout: DEFAULT_HTTP_TIMEOUT,
        })
        .await
        .context("OAuth dynamic client registration request failed")?;
    if !resp.status.is_success() {
        bail!(
            "OAuth dynamic client registration failed with HTTP {}: {}",
            resp.status.as_u16(),
            summarize_oauth_error(&resp.text())
        );
    }

    let parsed: DynamicClientRegistrationResponse = serde_json::from_slice(&resp.body)
        .context("invalid JSON response from OAuth dynamic client registration")?;
    if parsed.client_id.trim().is_empty() {
        bail!("OAuth dynamic client registration returned an empty client_id");
    }
    Ok((parsed.client_id, parsed.client_secret))
}

async fn wait_cancel(cancel_rx: &mut Option<oneshot::Receiver<()>>) {
    match cancel_rx.as_mut() {
        Some(rx) => {
            let _ = rx.await;
        }
        None => std::future::pending().await,
    }
}

pub async fn run_oauth_sign_in(
    http: &dyn HttpTransport,
    mut opts: SignInOptions,
) -> Result<StoredCredentials> {
    let mut cancel_rx = opts.cancel_rx.take();
    let discovered = tokio::select! {
        biased;
        () = wait_cancel(&mut cancel_rx) => {
            bail!("OAuth sign-in for '{}' was cancelled", opts.server_name);
        }
        res = discover_oauth_metadata(http, &opts.server_url, opts.www_authenticate.as_deref()) => {
            res?
        }
    };

    let bind_port = opts.overrides.callback_port.unwrap_or(0);
    let listener_opt = match TcpListener::bind(("127.0.0.1", bind_port)).await {
        Ok(listener) => Some(listener),
        Err(err) => {
            debug_log::log(
                "mcp.oauth",
                &format!(
                    "server={} loopback bind on 127.0.0.1:{bind_port} failed ({err}); using paste-URL fallback",
                    opts.server_name
                ),
            );
            None
        }
    };

    let port = match listener_opt.as_ref().and_then(|l| l.local_addr().ok()) {
        Some(addr) => addr.port(),
        None => opts
            .overrides
            .callback_port
            .unwrap_or(FALLBACK_LOOPBACK_PORT),
    };
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let (client_id, client_secret) = tokio::select! {
        biased;
        () = wait_cancel(&mut cancel_rx) => {
            bail!("OAuth sign-in for '{}' was cancelled", opts.server_name);
        }
        res = resolve_client_credentials(http, &discovered, &opts.overrides, &redirect_uri) => {
            res?
        }
    };

    let verifier = generate_pkce_verifier()?;
    let challenge = pkce_s256_challenge(&verifier);
    let state = generate_oauth_state()?;

    let scopes = if !opts.overrides.scopes.is_empty() {
        opts.overrides.scopes.join(" ")
    } else {
        discovered.default_scopes.join(" ")
    };

    let mut auth_url = discovered.authorization_endpoint.clone();
    {
        let mut qp = auth_url.query_pairs_mut();
        qp.append_pair("response_type", "code");
        qp.append_pair("client_id", &client_id);
        qp.append_pair("redirect_uri", &redirect_uri);
        qp.append_pair("code_challenge", &challenge);
        qp.append_pair("code_challenge_method", "S256");
        qp.append_pair("state", &state);
        qp.append_pair("resource", &discovered.resource_url);
        if !scopes.is_empty() {
            qp.append_pair("scope", &scopes);
        }
    }

    let browser_launched = opts.open_browser
        && !harness_code::browser::is_ssh_session()
        && harness_code::browser::try_open_browser(auth_url.as_str());
    if let Some(ref tx) = opts.progress_tx {
        if browser_launched {
            let _ = tx.send(format!(
                "Signing in to '{}' — opened browser. If it did not open, visit:\n  {}",
                opts.server_name, auth_url
            ));
        } else {
            let _ = tx.send(format!(
                "Open this URL in your browser to sign in to '{}':\n  {}",
                opts.server_name, auth_url
            ));
        }
        if listener_opt.is_none() || !browser_launched {
            let _ = tx.send(
                "After authorizing, if your browser cannot reach localhost (e.g. over SSH), paste the full redirect URL.".to_string(),
            );
        }
    }

    let code = await_authorization_code(
        &opts.server_name,
        listener_opt,
        &state,
        opts.callback_timeout,
        opts.progress_tx.as_ref(),
        opts.paste_rx.take(),
        &mut cancel_rx,
    )
    .await?;

    let creds = tokio::select! {
        biased;
        () = wait_cancel(&mut cancel_rx) => {
            bail!("OAuth sign-in for '{}' was cancelled", opts.server_name);
        }
        res = exchange_authorization_code(
            http,
            &discovered,
            &client_id,
            client_secret.as_deref(),
            &code,
            &redirect_uri,
            &verifier,
        ) => {
            res?
        }
    };

    debug_log::log(
        "mcp.oauth",
        &format!("server={} OAuth sign-in succeeded", opts.server_name),
    );
    Ok(creds)
}

/// Processes a single HTTP request on the loopback OAuth callback stream.
/// Returns:
/// - `Some(Ok(code))` when a valid authorization code with matching `state` is received.
/// - `Some(Err(err))` when the authorization server returned an OAuth error (`?error=...`).
/// - `None` when the request should be ignored (e.g. `/favicon.ico` or mismatched `state`) so the
///   listener keeps waiting for the legitimate callback.
pub(crate) async fn handle_callback_http_stream<S>(
    stream: &mut S,
    server_name: &str,
    expected_state: &str,
) -> Option<Result<String>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; MAX_CALLBACK_HTTP_BYTES];
    let n = match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await {
        Ok(Ok(n)) if n > 0 => n,
        _ => return None,
    };
    let req_text = String::from_utf8_lossy(&buf[..n]);
    let first_line = req_text.lines().next().unwrap_or("");
    let Some(path_and_query) = first_line.split_whitespace().nth(1) else {
        let _ = write_http_html(stream, "400 Bad Request", "Invalid OAuth callback request.").await;
        return None;
    };
    if path_and_query.starts_with("/favicon.ico") {
        let _ = write_http_html(stream, "404 Not Found", "Not found.").await;
        return None;
    }

    let full_callback = format!("http://127.0.0.1{path_and_query}");
    match extract_code_from_redirect_url(&full_callback, expected_state) {
        Ok(code) => {
            let _ = write_http_html(
                stream,
                "200 OK",
                "Signed in to harness. You can close this browser tab.",
            )
            .await;
            Some(Ok(code))
        }
        Err(CallbackParseError::StateMismatch) => {
            debug_log::log(
                "mcp.oauth",
                &format!(
                    "server={server_name} rejected OAuth callback with mismatched state; continuing to wait"
                ),
            );
            let _ = write_http_html(
                stream,
                "400 Bad Request",
                "OAuth state mismatch — ignoring stale callback. Return to harness and complete the active sign-in.",
            )
            .await;
            None
        }
        Err(CallbackParseError::MissingCode) => {
            let _ = write_http_html(
                stream,
                "400 Bad Request",
                "Missing authorization code on callback.",
            )
            .await;
            None
        }
        Err(CallbackParseError::OAuthError(msg)) => {
            let _ = write_http_html(
                stream,
                "400 Bad Request",
                "Authorization was denied or failed. Check harness for details.",
            )
            .await;
            Some(Err(anyhow!("OAuth authorization failed: {msg}")))
        }
        Err(CallbackParseError::InvalidUrl(_)) => {
            let _ = write_http_html(stream, "400 Bad Request", "Invalid callback URL.").await;
            debug_log::log(
                "mcp.oauth",
                &format!("server={server_name} rejected malformed callback URL"),
            );
            None
        }
    }
}

async fn await_authorization_code(
    server_name: &str,
    listener_opt: Option<TcpListener>,
    expected_state: &str,
    timeout: Duration,
    progress_tx: Option<&mpsc::UnboundedSender<String>>,
    mut paste_rx: Option<mpsc::UnboundedReceiver<String>>,
    cancel_rx: &mut Option<oneshot::Receiver<()>>,
) -> Result<String> {
    let deadline = Instant::now() + timeout;

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!(
                "OAuth sign-in for '{server_name}' timed out after {}s waiting for callback",
                timeout.as_secs()
            );
        }

        let accept_fut = async {
            match listener_opt.as_ref() {
                Some(listener) => listener
                    .accept()
                    .await
                    .context("failed accepting OAuth loopback callback"),
                None => std::future::pending().await,
            }
        };
        let paste_fut = async {
            match paste_rx.as_mut() {
                Some(rx) => rx.recv().await,
                None => std::future::pending().await,
            }
        };

        tokio::select! {
            biased;
            () = wait_cancel(cancel_rx) => {
                bail!("OAuth sign-in for '{server_name}' was cancelled")
            }
            accepted = accept_fut => {
                let (mut stream, _) = accepted?;
                if let Some(outcome) =
                    handle_callback_http_stream(&mut stream, server_name, expected_state).await
                {
                    return outcome;
                }
            }
            pasted_opt = paste_fut => {
                let Some(pasted) = pasted_opt else {
                    paste_rx = None;
                    continue;
                };
                match extract_code_from_redirect_url(pasted.trim(), expected_state) {
                    Ok(code) => return Ok(code),
                    Err(CallbackParseError::OAuthError(msg)) => {
                        bail!("OAuth authorization failed: {msg}")
                    }
                    Err(CallbackParseError::StateMismatch) => {
                        if let Some(tx) = progress_tx {
                            let _ = tx.send(
                                "Ignored pasted URL with mismatched OAuth state; still waiting for browser callback or another redirect URL.".to_string(),
                            );
                        }
                    }
                    Err(CallbackParseError::MissingCode) => {
                        if let Some(tx) = progress_tx {
                            let _ = tx.send(
                                "Ignored pasted URL missing 'code' query parameter; still waiting for browser callback or another redirect URL.".to_string(),
                            );
                        }
                    }
                    Err(CallbackParseError::InvalidUrl(msg)) => {
                        if let Some(tx) = progress_tx {
                            let _ = tx.send(format!(
                                "Ignored invalid pasted redirect URL ({msg}); still waiting for browser callback or another redirect URL."
                            ));
                        }
                    }
                }
            }
            () = tokio::time::sleep(remaining) => {
                bail!(
                    "OAuth sign-in for '{server_name}' timed out after {}s waiting for callback",
                    timeout.as_secs()
                )
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CallbackParseError {
    InvalidUrl(String),
    StateMismatch,
    MissingCode,
    OAuthError(String),
}

pub fn extract_code_from_redirect_url(
    raw_url: &str,
    expected_state: &str,
) -> std::result::Result<String, CallbackParseError> {
    let trimmed = raw_url.trim();
    let normalized = if trimmed.starts_with("/callback") || trimmed.starts_with("/?") {
        format!("http://127.0.0.1{trimmed}")
    } else if trimmed.starts_with('?') {
        format!("http://127.0.0.1/callback{trimmed}")
    } else {
        trimmed.to_string()
    };

    let parsed =
        Url::parse(&normalized).map_err(|e| CallbackParseError::InvalidUrl(e.to_string()))?;

    let mut code: Option<String> = None;
    let mut state: Option<String> = None;
    let mut error: Option<String> = None;
    let mut error_desc: Option<String> = None;

    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" if !v.is_empty() => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            "error" if !v.is_empty() => error = Some(v.into_owned()),
            "error_description" if !v.is_empty() => error_desc = Some(v.into_owned()),
            _ => {}
        }
    }

    match state {
        Some(ref got) if constant_time_eq(got, expected_state) => {}
        _ => return Err(CallbackParseError::StateMismatch),
    }

    if let Some(err) = error {
        let msg = match error_desc {
            Some(desc) => format!("{err}: {desc}"),
            None => err,
        };
        return Err(CallbackParseError::OAuthError(msg));
    }

    code.ok_or(CallbackParseError::MissingCode)
}

async fn write_http_html<S>(stream: &mut S, status: &str, message: &str) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>harness MCP OAuth</title>\
         <style>body{{font-family:system-ui,sans-serif;max-width:520px;margin:4rem auto;padding:0 1rem;color:#222}}</style>\
         </head><body><h2>harness</h2><p>{message}</p></body></html>"
    );
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    let _ = stream.shutdown().await;
    Ok(())
}

async fn exchange_authorization_code(
    http: &dyn HttpTransport,
    discovered: &DiscoveredOAuth,
    client_id: &str,
    client_secret: Option<&str>,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<StoredCredentials> {
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", client_id),
        ("code_verifier", code_verifier),
        ("resource", &discovered.resource_url),
    ];
    if let Some(secret) = client_secret {
        form.push(("client_secret", secret));
    }

    let resp = http
        .send(RawHttpRequest {
            method: Method::POST,
            url: discovered.token_endpoint.clone(),
            headers: vec![
                (
                    "Content-Type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                ),
                ("Accept".to_string(), "application/json".to_string()),
            ],
            body: form_encode(&form),
            timeout: DEFAULT_HTTP_TIMEOUT,
        })
        .await
        .context("OAuth token exchange request failed")?;
    if !resp.status.is_success() {
        bail!(
            "OAuth token exchange failed with HTTP {}: {}",
            resp.status.as_u16(),
            summarize_oauth_error(&resp.text())
        );
    }

    let parsed: TokenEndpointResponse = serde_json::from_slice(&resp.body)
        .context("invalid JSON response from OAuth token endpoint")?;
    if parsed.access_token.trim().is_empty() {
        bail!("OAuth token endpoint returned an empty access_token");
    }

    let expires_at = parsed
        .expires_in
        .map(|secs| unix_now().saturating_add(secs));
    Ok(StoredCredentials {
        client_id: client_id.to_string(),
        client_secret: client_secret.map(String::from),
        access_token: parsed.access_token,
        refresh_token: parsed.refresh_token,
        expires_at,
        scope: parsed.scope,
        token_endpoint: Some(discovered.token_endpoint.to_string()),
        resource_metadata_url: discovered.resource_metadata_url.clone(),
    })
}

pub async fn refresh_access_token(
    http: &dyn HttpTransport,
    mcp_url: &Url,
    current: &StoredCredentials,
    www_authenticate: Option<&str>,
) -> Result<StoredCredentials> {
    let Some(ref refresh_tok) = current.refresh_token else {
        bail!("no refresh_token available");
    };

    let token_endpoint = match current.token_endpoint {
        Some(ref ep) => validate_mcp_http_url(ep, "stored OAuth token_endpoint")?,
        None => {
            discover_oauth_metadata(http, mcp_url, www_authenticate)
                .await?
                .token_endpoint
        }
    };

    let resource_url = canonical_resource_url(mcp_url);
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_tok.as_str()),
        ("client_id", current.client_id.as_str()),
        ("resource", resource_url.as_str()),
    ];
    if let Some(ref secret) = current.client_secret {
        form.push(("client_secret", secret.as_str()));
    }

    let resp = http
        .send(RawHttpRequest {
            method: Method::POST,
            url: token_endpoint.clone(),
            headers: vec![
                (
                    "Content-Type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                ),
                ("Accept".to_string(), "application/json".to_string()),
            ],
            body: form_encode(&form),
            timeout: DEFAULT_HTTP_TIMEOUT,
        })
        .await
        .context("OAuth token refresh request failed")?;
    let status = resp.status;
    if status == StatusCode::UNAUTHORIZED
        || status == StatusCode::BAD_REQUEST
        || !status.is_success()
    {
        bail!(
            "OAuth token refresh failed with HTTP {}: {}",
            status.as_u16(),
            summarize_oauth_error(&resp.text())
        );
    }

    let parsed: TokenEndpointResponse = serde_json::from_slice(&resp.body)
        .context("invalid JSON response from OAuth refresh endpoint")?;
    if parsed.access_token.trim().is_empty() {
        bail!("OAuth refresh endpoint returned an empty access_token");
    }

    let expires_at = parsed
        .expires_in
        .map(|secs| unix_now().saturating_add(secs));
    Ok(StoredCredentials {
        client_id: current.client_id.clone(),
        client_secret: current.client_secret.clone(),
        access_token: parsed.access_token,
        refresh_token: parsed
            .refresh_token
            .or_else(|| current.refresh_token.clone()),
        expires_at,
        scope: parsed.scope.or_else(|| current.scope.clone()),
        token_endpoint: Some(token_endpoint.to_string()),
        resource_metadata_url: current.resource_metadata_url.clone(),
    })
}

fn summarize_oauth_error(body: &str) -> String {
    if let Ok(parsed) = serde_json::from_str::<OAuthErrorBody>(body) {
        if let Some(err) = parsed.error {
            return match parsed.error_description {
                Some(desc) if !desc.is_empty() => format!("{err} ({desc})"),
                _ => err,
            };
        }
    }
    let single_line = body.lines().next().unwrap_or("").trim();
    if single_line.is_empty() {
        "empty error body".to_string()
    } else {
        let mut end = single_line.len().min(160);
        while end > 0 && !single_line.is_char_boundary(end) {
            end -= 1;
        }
        single_line[..end].to_string()
    }
}
