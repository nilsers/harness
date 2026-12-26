//! OAuth 2.1 discovery: `WWW-Authenticate` challenge parsing and
//! protected-resource / authorization-server metadata resolution.

use anyhow::{anyhow, bail, Result};
use reqwest::{Method, Url};
use serde::Deserialize;

use super::super::config::validate_mcp_http_url;
use super::super::http::{HttpTransport, RawHttpRequest};

use std::time::Duration;

pub(crate) const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WwwAuthenticateChallenge {
    pub resource_metadata: Option<String>,
    pub scope: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProtectedResourceMetadata {
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub authorization_servers: Vec<String>,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuthorizationServerMetadata {
    #[serde(default)]
    pub issuer: Option<String>,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default)]
    pub registration_endpoint: Option<String>,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
    #[serde(default)]
    pub code_challenge_methods_supported: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DiscoveredOAuth {
    pub resource_url: String,
    pub resource_metadata_url: Option<String>,
    pub authorization_endpoint: Url,
    pub token_endpoint: Url,
    pub registration_endpoint: Option<Url>,
    pub default_scopes: Vec<String>,
}
/// Parses `WWW-Authenticate: Bearer resource_metadata="...", scope="..."` header attributes.
pub fn parse_www_authenticate(header_val: &str) -> WwwAuthenticateChallenge {
    let mut out = WwwAuthenticateChallenge::default();
    let trimmed = header_val.trim();
    let rest = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
        &trimmed[7..]
    } else {
        trimmed
    };

    for part in split_auth_params(rest) {
        let Some((raw_k, raw_v)) = part.split_once('=') else {
            continue;
        };
        let key = raw_k.trim().to_ascii_lowercase();
        let val = raw_v.trim().trim_matches('"').trim().to_string();
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "resource_metadata" => out.resource_metadata = Some(val),
            "scope" => out.scope = Some(val),
            _ => {}
        }
    }
    out
}

fn split_auth_params(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_quotes = false;
    let mut start = 0usize;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_quotes = !in_quotes,
            b',' if !in_quotes => {
                parts.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start <= s.len() {
        let tail = s[start..].trim();
        if !tail.is_empty() {
            parts.push(tail);
        }
    }
    parts
}
pub fn canonical_resource_url(mcp_url: &Url) -> String {
    let mut clean = mcp_url.clone();
    clean.set_query(None);
    clean.set_fragment(None);
    clean.to_string()
}

pub(crate) fn origin_string(url: &Url) -> Result<String> {
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("URL missing host: {url}"))?;
    match url.port() {
        Some(port) => Ok(format!("{}://{host}:{port}", url.scheme())),
        None => Ok(format!("{}://{host}", url.scheme())),
    }
}

pub(crate) fn normalize_url_slash(s: &str) -> &str {
    s.trim().trim_end_matches('/')
}

pub async fn discover_oauth_metadata(
    http: &dyn HttpTransport,
    mcp_url: &Url,
    www_authenticate: Option<&str>,
) -> Result<DiscoveredOAuth> {
    let challenge = www_authenticate
        .map(parse_www_authenticate)
        .unwrap_or_default();
    let origin = origin_string(mcp_url)?;
    let path = mcp_url.path().trim_end_matches('/');

    let mut prm_candidates: Vec<Url> = Vec::new();
    if let Some(ref hinted) = challenge.resource_metadata {
        let validated =
            validate_mcp_http_url(hinted, "WWW-Authenticate resource_metadata endpoint")?;
        prm_candidates.push(validated);
    }
    if !path.is_empty() {
        if let Ok(u) = Url::parse(&format!(
            "{origin}/.well-known/oauth-protected-resource{path}"
        )) {
            if !prm_candidates.contains(&u) {
                prm_candidates.push(u);
            }
        }
    }
    if let Ok(u) = Url::parse(&format!("{origin}/.well-known/oauth-protected-resource")) {
        if !prm_candidates.contains(&u) {
            prm_candidates.push(u);
        }
    }

    let expected_resource = canonical_resource_url(mcp_url);
    let mut discovered_prm: Option<(Url, ProtectedResourceMetadata)> = None;
    for candidate in prm_candidates {
        let req = RawHttpRequest {
            method: Method::GET,
            url: candidate.clone(),
            headers: vec![("Accept".to_string(), "application/json".to_string())],
            body: Vec::new(),
            timeout: DEFAULT_HTTP_TIMEOUT,
        };
        if let Ok(resp) = http.send(req).await {
            if resp.status.is_success() {
                if let Ok(meta) = serde_json::from_slice::<ProtectedResourceMetadata>(&resp.body) {
                    discovered_prm = Some((candidate, meta));
                    break;
                }
            }
        }
    }

    let (prm_url_opt, expected_issuer_opt, prm_scopes) = match discovered_prm {
        Some((u, prm)) => {
            if let Some(ref claimed_res) = prm.resource {
                let claimed_norm = normalize_url_slash(claimed_res);
                let expected_norm = normalize_url_slash(&expected_resource);
                let boundary_match = expected_norm == claimed_norm
                    || expected_norm
                        .strip_prefix(claimed_norm)
                        .is_some_and(|rest| rest.starts_with('/'));
                if !boundary_match {
                    bail!(
                        "OAuth protected-resource mismatch: server metadata claimed '{}', expected '{}'",
                        claimed_res,
                        expected_resource
                    );
                }
            }
            let first_as = prm
                .authorization_servers
                .into_iter()
                .find(|s| !s.trim().is_empty());
            (Some(u.to_string()), first_as, prm.scopes_supported)
        }
        None => (None, None, Vec::new()),
    };

    let issuer_url = match expected_issuer_opt {
        Some(ref raw_iss) => validate_mcp_http_url(raw_iss, "OAuth authorization server issuer")?,
        None => validate_mcp_http_url(&origin, "MCP server origin")?,
    };
    let issuer_origin = origin_string(&issuer_url)?;
    let issuer_path = issuer_url.path().trim_end_matches('/');

    let mut as_candidates: Vec<Url> = Vec::new();
    if issuer_path.is_empty() {
        as_candidates.push(Url::parse(&format!(
            "{issuer_origin}/.well-known/oauth-authorization-server"
        ))?);
        as_candidates.push(Url::parse(&format!(
            "{issuer_origin}/.well-known/openid-configuration"
        ))?);
    } else {
        as_candidates.push(Url::parse(&format!(
            "{issuer_origin}/.well-known/oauth-authorization-server{issuer_path}"
        ))?);
        as_candidates.push(Url::parse(&format!(
            "{issuer_origin}/.well-known/openid-configuration{issuer_path}"
        ))?);
        as_candidates.push(Url::parse(&format!(
            "{issuer_origin}{issuer_path}/.well-known/openid-configuration"
        ))?);
    }

    let mut as_meta_opt: Option<AuthorizationServerMetadata> = None;
    for candidate in as_candidates {
        let req = RawHttpRequest {
            method: Method::GET,
            url: candidate,
            headers: vec![("Accept".to_string(), "application/json".to_string())],
            body: Vec::new(),
            timeout: DEFAULT_HTTP_TIMEOUT,
        };
        if let Ok(resp) = http.send(req).await {
            if resp.status.is_success() {
                if let Ok(meta) = serde_json::from_slice::<AuthorizationServerMetadata>(&resp.body)
                {
                    as_meta_opt = Some(meta);
                    break;
                }
            }
        }
    }

    let Some(as_meta) = as_meta_opt else {
        bail!(
            "server returned 401 Unauthorized, and no OAuth 2.1 discovery metadata was found at \
             '/.well-known/oauth-protected-resource' or '/.well-known/oauth-authorization-server'. \
             If this server uses a static API token, configure '\"headers\": {{ \"Authorization\": \"Bearer ${{TOKEN}}\" }}' in mcp.json."
        );
    };

    if let Some(ref expected_iss) = expected_issuer_opt {
        match as_meta.issuer {
            Some(ref actual_iss)
                if normalize_url_slash(expected_iss) == normalize_url_slash(actual_iss) => {}
            Some(ref actual_iss) => {
                bail!(
                    "OAuth issuer mismatch: protected resource expected '{}', but authorization server reported '{}'",
                    expected_iss,
                    actual_iss
                );
            }
            None => {
                bail!(
                    "OAuth issuer mismatch: protected resource expected '{}', but authorization server omitted 'issuer'",
                    expected_iss
                );
            }
        }
    }

    if !as_meta.code_challenge_methods_supported.is_empty()
        && !as_meta
            .code_challenge_methods_supported
            .iter()
            .any(|m| m == "S256")
    {
        bail!("OAuth authorization server does not advertise PKCE S256 support");
    }

    let authorization_endpoint = validate_mcp_http_url(
        &as_meta.authorization_endpoint,
        "OAuth authorization_endpoint",
    )?;
    let token_endpoint = validate_mcp_http_url(&as_meta.token_endpoint, "OAuth token_endpoint")?;
    let registration_endpoint = match as_meta.registration_endpoint {
        Some(ref reg) if !reg.trim().is_empty() => {
            Some(validate_mcp_http_url(reg, "OAuth registration_endpoint")?)
        }
        _ => None,
    };

    let default_scopes = if let Some(challenge_scope) = challenge.scope {
        challenge_scope
            .split_whitespace()
            .map(String::from)
            .collect()
    } else if !prm_scopes.is_empty() {
        prm_scopes
    } else {
        as_meta.scopes_supported
    };

    Ok(DiscoveredOAuth {
        resource_url: expected_resource,
        resource_metadata_url: prm_url_opt,
        authorization_endpoint,
        token_endpoint,
        registration_endpoint,
        default_scopes,
    })
}
