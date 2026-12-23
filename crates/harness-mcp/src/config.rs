#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use reqwest::Url;
use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpAuth {
    StaticHeader,
    OAuth,
}

/// Origin of a server entry, used to decide trust for automatic process launch.
/// Project-local and override files may declare arbitrary stdio commands, so
/// servers from these sources are gated behind explicit user trust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSource {
    Global,
    Project,
    Override,
}

impl ConfigSource {
    /// Only `Global` config is trusted by default; it is user-authored at
    /// `~/.harness/mcp.json`. Other sources require an explicit trust record.
    pub fn trusted_by_default(self) -> bool {
        matches!(self, ConfigSource::Global)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ConfigSource::Global => "global",
            ConfigSource::Project => "project",
            ConfigSource::Override => "override",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum McpSkipReason {
    Disabled,
    EnvFiltered,
}

impl McpSkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::EnvFiltered => "filtered",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct SkippedMcpServer {
    pub name: String,
    pub source: ConfigSource,
    pub reason: McpSkipReason,
}

impl SkippedMcpServer {
    pub fn new(name: impl Into<String>, source: ConfigSource, reason: McpSkipReason) -> Self {
        Self {
            name: name.into(),
            source,
            reason,
        }
    }
}

/// Stable fingerprint of a server entry (name, source, transport settings).
/// Used by the trust store: any change to the entry invalidates trust.
pub fn server_fingerprint(cfg: &McpServerConfig) -> String {
    let source = match cfg.source {
        ConfigSource::Global => "global",
        ConfigSource::Project => "project",
        ConfigSource::Override => "override",
    };
    let mut material = match &cfg.spec {
        McpServerSpec::Stdio { command, args, env } => {
            let args = args.join("\u{1f}");
            let env = env
                .iter()
                .map(|(k, v)| format!("{k}\u{1f}{v}"))
                .collect::<Vec<_>>()
                .join("\u{1e}");
            format!("stdio\u{1f}{command}\u{1f}{args}\u{1f}{env}")
        }
        McpServerSpec::Http {
            url,
            headers,
            auth,
            oauth,
        } => {
            let auth = match auth {
                HttpAuth::StaticHeader => "static-header",
                HttpAuth::OAuth => "oauth",
            };
            let headers = headers
                .iter()
                .map(|(k, v)| format!("{k}\u{1f}{v}"))
                .collect::<Vec<_>>()
                .join("\u{1e}");
            format!(
                "http\u{1f}{url}\u{1f}{auth}\u{1f}{headers}\u{1f}{:?}\u{1f}{:?}",
                oauth.client_id, oauth.scopes
            )
        }
    };
    material.push('\n');
    material.push_str(&format!("name\u{1f}{}\u{1f}source\u{1f}{source}", cfg.name));
    harness_code::crypto::sha256_hex(material.as_bytes())
}

#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
pub struct OAuthClientOverrides {
    #[serde(default, alias = "clientId")]
    pub client_id: Option<String>,
    #[serde(default, alias = "clientSecret")]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default, alias = "callbackPort")]
    pub callback_port: Option<u16>,
}

impl fmt::Debug for OAuthClientOverrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthClientOverrides")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("scopes", &self.scopes)
            .field("callback_port", &self.callback_port)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum McpServerSpec {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
        auth: HttpAuth,
        oauth: OAuthClientOverrides,
    },
}

impl fmt::Debug for McpServerSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            McpServerSpec::Stdio { command, args, env } => {
                let redacted_keys: Vec<&String> = env.keys().collect();
                f.debug_struct("Stdio")
                    .field("command", command)
                    .field("args", args)
                    .field("env_keys", &redacted_keys)
                    .finish()
            }
            McpServerSpec::Http {
                url,
                headers,
                auth,
                oauth,
            } => {
                let redacted_headers: Vec<&String> = headers.keys().collect();
                f.debug_struct("Http")
                    .field("url", url)
                    .field("header_keys", &redacted_headers)
                    .field("auth", auth)
                    .field("oauth", oauth)
                    .finish()
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct McpServerConfig {
    pub name: String,
    pub source: ConfigSource,
    pub spec: McpServerSpec,
    pub workdir: Option<PathBuf>,
    pub timeout_secs: u64,
    pub requires_approval: bool,
    pub read_only: bool,
}

#[derive(Debug, Deserialize)]
struct McpFile {
    #[serde(default, rename = "mcpServers", alias = "mcp_servers")]
    mcp_servers: BTreeMap<String, McpServerEntry>,
}

#[derive(Debug, Deserialize)]
struct McpServerEntry {
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default, alias = "serverUrl")]
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    oauth: Option<OAuthClientOverrides>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default, alias = "requiresApproval")]
    requires_approval: Option<bool>,
    #[serde(default, alias = "readOnly")]
    read_only: Option<bool>,
    #[serde(default)]
    disabled: bool,
}

/// MCP config file name, looked up in $HOME and in the workdir.
pub const MCP_CONFIG_FILE: &str = ".harness/mcp.json";
pub const DEFAULT_MCP_TIMEOUT_SECS: u64 = 30;
pub const MAX_MCP_TIMEOUT_SECS: u64 = 300;

/// Validates an MCP or OAuth endpoint URL:
/// - `https://` is accepted for any valid host.
/// - `http://` is accepted ONLY for loopback hosts (`127.0.0.0/8`, `[::1]`, or exact `localhost`).
/// - Rejects non-HTTP(S) schemes, missing hosts, and embedded userinfo credentials.
pub fn validate_mcp_http_url(raw_url: &str, label: &str) -> Result<Url> {
    let trimmed = raw_url.trim();
    let parsed =
        Url::parse(trimmed).with_context(|| format!("invalid URL for {label}: '{trimmed}'"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("URL for {label} must not embed username/password credentials");
    }
    let Some(host_str) = parsed.host_str() else {
        bail!("URL for {label} is missing a host: '{trimmed}'");
    };
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" => {
            let is_loopback = if host_str.eq_ignore_ascii_case("localhost") {
                true
            } else {
                let ip_raw = host_str.trim_start_matches('[').trim_end_matches(']');
                ip_raw
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
            };
            if is_loopback {
                Ok(parsed)
            } else {
                bail!(
                    "insecure 'http://' URL rejected for {label} ('{trimmed}'): \
                     non-loopback endpoints must use 'https://'"
                )
            }
        }
        other => bail!(
            "unsupported URL scheme '{other}://' for {label}: expected 'https://' (or 'http://' on loopback)"
        ),
    }
}

pub fn load_mcp_configs(
    workdir: &Path,
    override_path: Option<&Path>,
    env_filter: Option<&str>,
) -> Result<Vec<McpServerConfig>> {
    load_mcp_configs_with_skipped(workdir, override_path, env_filter).map(|(c, _)| c)
}

pub fn load_mcp_configs_with_skipped(
    workdir: &Path,
    override_path: Option<&Path>,
    env_filter: Option<&str>,
) -> Result<(Vec<McpServerConfig>, Vec<SkippedMcpServer>)> {
    let home =
        home_dir().ok_or_else(|| anyhow::anyhow!("HOME is not set; cannot locate MCP config"))?;
    let global = home.join(MCP_CONFIG_FILE);
    let project = workdir.join(MCP_CONFIG_FILE);
    load_mcp_configs_from_paths_with_skipped(
        Some(workdir),
        Some(global.as_path()),
        Some(project.as_path()),
        override_path,
        env_filter,
    )
}

pub fn load_mcp_configs_from_paths(
    workdir: Option<&Path>,
    global_path: Option<&Path>,
    project_path: Option<&Path>,
    override_path: Option<&Path>,
    env_filter: Option<&str>,
) -> Result<Vec<McpServerConfig>> {
    load_mcp_configs_from_paths_with_skipped(
        workdir,
        global_path,
        project_path,
        override_path,
        env_filter,
    )
    .map(|(c, _)| c)
}

pub fn load_mcp_configs_from_paths_with_skipped(
    workdir: Option<&Path>,
    global_path: Option<&Path>,
    project_path: Option<&Path>,
    override_path: Option<&Path>,
    env_filter: Option<&str>,
) -> Result<(Vec<McpServerConfig>, Vec<SkippedMcpServer>)> {
    let mut merged: BTreeMap<String, McpServerConfig> = BTreeMap::new();
    let mut disabled: BTreeMap<String, ConfigSource> = BTreeMap::new();

    if let Some(global) = global_path {
        if global.is_file() {
            load_file_into_with_disabled(
                global,
                ConfigSource::Global,
                workdir,
                false,
                &mut merged,
                &mut disabled,
            )?;
        }
    }
    if let Some(project) = project_path {
        if project.is_file() {
            load_file_into_with_disabled(
                project,
                ConfigSource::Project,
                workdir,
                false,
                &mut merged,
                &mut disabled,
            )?;
        }
    }
    if let Some(extra) = override_path {
        load_file_into_with_disabled(
            extra,
            ConfigSource::Override,
            workdir,
            true,
            &mut merged,
            &mut disabled,
        )
        .with_context(|| format!("failed to load MCP config {}", extra.display()))?;
    }

    let only: Option<Vec<String>> = env_filter
        .map(|f| {
            f.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty());

    let mut skipped: Vec<SkippedMcpServer> = disabled
        .into_iter()
        .map(|(name, source)| SkippedMcpServer {
            name,
            source,
            reason: McpSkipReason::Disabled,
        })
        .collect();

    let mut configs: Vec<McpServerConfig> = Vec::with_capacity(merged.len());
    for cfg in merged.into_values() {
        if let Some(ref only) = only {
            if !only.iter().any(|name| name == &cfg.name) {
                skipped.push(SkippedMcpServer {
                    name: cfg.name,
                    source: cfg.source,
                    reason: McpSkipReason::EnvFiltered,
                });
                continue;
            }
        }
        configs.push(cfg);
    }
    skipped.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((configs, skipped))
}

#[cfg(test)]
fn load_file_into(
    path: &Path,
    source: ConfigSource,
    workdir: Option<&Path>,
    require_exists: bool,
    out: &mut BTreeMap<String, McpServerConfig>,
) -> Result<()> {
    let mut disabled = BTreeMap::new();
    load_file_into_with_disabled(path, source, workdir, require_exists, out, &mut disabled)
}

fn load_file_into_with_disabled(
    path: &Path,
    source: ConfigSource,
    workdir: Option<&Path>,
    require_exists: bool,
    out: &mut BTreeMap<String, McpServerConfig>,
    disabled: &mut BTreeMap<String, ConfigSource>,
) -> Result<()> {
    if !path.is_file() {
        if require_exists {
            bail!("MCP config file does not exist: {}", path.display());
        }
        return Ok(());
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let parsed: McpFile = serde_json::from_str(&raw)
        .with_context(|| format!("invalid MCP config JSON in {}", path.display()))?;

    for (name, entry) in parsed.mcp_servers {
        if entry.disabled {
            out.remove(&name);
            disabled.insert(name, source);
            continue;
        }
        disabled.remove(&name);
        let has_cmd = entry
            .command
            .as_deref()
            .is_some_and(|c| !c.trim().is_empty());
        let has_url = entry.url.as_deref().is_some_and(|u| !u.trim().is_empty());

        let spec = match (has_cmd, has_url) {
            (true, true) => bail!(
                "MCP server '{name}' in {} cannot specify both 'command' and 'url'",
                path.display()
            ),
            (false, false) => bail!(
                "MCP server '{name}' in {} must specify either 'command' (stdio) or 'url' (http)",
                path.display()
            ),
            (true, false) => {
                let command = entry.command.expect("checked has_cmd");
                let env = expand_env_vars(&entry.env)?;
                McpServerSpec::Stdio {
                    command,
                    args: entry.args,
                    env,
                }
            }
            (false, true) => {
                let raw_url = expand_vars(entry.url.as_deref().expect("checked has_url"))?;
                let validated = validate_mcp_http_url(
                    &raw_url,
                    &format!("MCP server '{name}' in {}", path.display()),
                )?;
                let headers = expand_env_vars(&entry.headers)?;
                let has_auth_header = headers
                    .keys()
                    .any(|k| k.eq_ignore_ascii_case("authorization"));
                let auth = if has_auth_header {
                    HttpAuth::StaticHeader
                } else {
                    HttpAuth::OAuth
                };
                let mut oauth = entry.oauth.unwrap_or_default();
                oauth.client_id = oauth
                    .client_id
                    .as_deref()
                    .map(expand_vars)
                    .transpose()?
                    .filter(|v| !v.trim().is_empty());
                oauth.client_secret = oauth
                    .client_secret
                    .as_deref()
                    .map(expand_vars)
                    .transpose()?
                    .filter(|v| !v.trim().is_empty());
                McpServerSpec::Http {
                    url: validated.to_string(),
                    headers,
                    auth,
                    oauth,
                }
            }
        };

        out.insert(
            name.clone(),
            McpServerConfig {
                name,
                source,
                spec,
                workdir: workdir.map(Path::to_path_buf),
                timeout_secs: entry
                    .timeout_secs
                    .unwrap_or(DEFAULT_MCP_TIMEOUT_SECS)
                    .clamp(1, MAX_MCP_TIMEOUT_SECS),
                requires_approval: entry.requires_approval.unwrap_or(false),
                read_only: entry.read_only.unwrap_or(false),
            },
        );
    }
    Ok(())
}

fn expand_env_vars(map: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for (key, value) in map {
        out.insert(key.clone(), expand_vars(value)?);
    }
    Ok(out)
}

pub(crate) fn expand_vars(input: &str) -> Result<String> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let var = &after[..end];
            let value = std::env::var(var)
                .map_err(|_| anyhow::anyhow!("environment variable '${{{var}}}' is not set"))?;
            out.push_str(&value);
            rest = &after[end + 1..];
        } else {
            out.push_str("${");
            rest = after;
        }
    }
    out.push_str(rest);
    Ok(out)
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stdio_server_with_options_and_preserves_sensitive_env() {
        std::env::set_var("HARNESS_MCP_GH_TEST_TOKEN", "ghp_secret_value");
        let dir = tempfile_dir("mcp_config_parse");
        let path = dir.join("mcp.json");
        std::fs::write(
            &path,
            r#"{
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"],
      "env": { "GITHUB_TOKEN": "${HARNESS_MCP_GH_TEST_TOKEN}" },
      "timeout_secs": 60,
      "requires_approval": true,
      "read_only": false
    },
    "skipme": {"command": "true", "disabled": true}
  }
}"#,
        )
        .unwrap();
        let mut merged = BTreeMap::new();
        load_file_into(&path, ConfigSource::Project, Some(&dir), true, &mut merged).unwrap();
        let cfg = merged.get("github").expect("github server");
        assert_eq!(cfg.timeout_secs, 60);
        assert!(cfg.requires_approval);
        assert!(!cfg.read_only);
        let McpServerSpec::Stdio { ref env, .. } = cfg.spec else {
            panic!("expected Stdio spec");
        };
        assert_eq!(
            env.get("GITHUB_TOKEN").map(String::as_str),
            Some("ghp_secret_value"),
            "explicitly configured sensitive env vars must reach the MCP server"
        );
        assert!(!format!("{:?}", cfg.spec).contains("ghp_secret_value"));
        assert!(!merged.contains_key("skipme"));
    }

    #[test]
    fn parses_http_servers_auth_modes_and_enforces_url_security() {
        std::env::set_var("HARNESS_MCP_BEARER_TEST", "tok_live_123");
        let dir = tempfile_dir("mcp_config_http");
        let path = dir.join("mcp.json");
        std::fs::write(
            &path,
            r#"{
  "mcpServers": {
    "remote_oauth": {
      "url": "https://mcp.example.com/v1/mcp",
      "oauth": { "scopes": ["mcp:tools"] }
    },
    "local_http": {
      "url": "http://127.0.0.1:8787/mcp",
      "headers": { "authorization": "Bearer ${HARNESS_MCP_BEARER_TEST}" }
    },
    "localhost_ipv6": {
      "url": "http://[::1]:9000/mcp"
    },
    "localhost_domain": {
      "url": "http://localhost:3000/mcp"
    }
  }
}"#,
        )
        .unwrap();

        let mut merged = BTreeMap::new();
        load_file_into(&path, ConfigSource::Project, Some(&dir), true, &mut merged).unwrap();

        let oauth_srv = merged.get("remote_oauth").unwrap();
        match &oauth_srv.spec {
            McpServerSpec::Http {
                url, auth, oauth, ..
            } => {
                assert_eq!(url, "https://mcp.example.com/v1/mcp");
                assert_eq!(*auth, HttpAuth::OAuth);
                assert_eq!(oauth.scopes, vec!["mcp:tools".to_string()]);
            }
            other => panic!("expected Http spec, got {other:?}"),
        }

        let static_srv = merged.get("local_http").unwrap();
        match &static_srv.spec {
            McpServerSpec::Http {
                url, headers, auth, ..
            } => {
                assert_eq!(url, "http://127.0.0.1:8787/mcp");
                assert_eq!(*auth, HttpAuth::StaticHeader);
                assert_eq!(
                    headers.get("authorization").map(String::as_str),
                    Some("Bearer tok_live_123")
                );
                assert!(!format!("{:?}", static_srv.spec).contains("tok_live_123"));
            }
            other => panic!("expected Http spec, got {other:?}"),
        }

        assert!(merged.contains_key("localhost_ipv6"));
        assert!(merged.contains_key("localhost_domain"));

        // Non-loopback http:// must be rejected (downgrade protection).
        assert!(validate_mcp_http_url("http://mcp.example.com/mcp", "remote").is_err());
        assert!(validate_mcp_http_url("http://localhost.evil.com/mcp", "spoof").is_err());
        assert!(validate_mcp_http_url("ftp://mcp.example.com/mcp", "ftp").is_err());
        assert!(validate_mcp_http_url("https://user:pass@mcp.example.com/mcp", "creds").is_err());
    }

    #[test]
    fn rejects_server_with_both_or_neither_command_and_url() {
        let dir = tempfile_dir("mcp_config_invalid");
        let both = dir.join("both.json");
        std::fs::write(
            &both,
            r#"{"mcpServers": {"bad": {"command": "npx", "url": "https://example.com/mcp"}}}"#,
        )
        .unwrap();
        let mut merged = BTreeMap::new();
        let err =
            load_file_into(&both, ConfigSource::Project, None, true, &mut merged).unwrap_err();
        assert!(err.to_string().contains("cannot specify both"));

        let neither = dir.join("neither.json");
        std::fs::write(&neither, r#"{"mcpServers": {"bad": {"timeout_secs": 10}}}"#).unwrap();
        let err2 =
            load_file_into(&neither, ConfigSource::Project, None, true, &mut merged).unwrap_err();
        assert!(err2.to_string().contains("must specify either"));
    }

    #[test]
    fn project_and_override_merge_and_can_disable_global_server() {
        let dir = tempfile_dir("mcp_config_merge");
        let global = dir.join("global.json");
        let project = dir.join("project.json");
        let extra = dir.join("extra.json");
        std::fs::write(
            &global,
            r#"{"mcpServers": {
                "alpha": {"command": "alpha-global", "timeout_secs": 10},
                "beta": {"command": "beta-global"}
            }}"#,
        )
        .unwrap();
        std::fs::write(
            &project,
            r#"{"mcpServers": {
                "alpha": {"disabled": true},
                "beta": {"command": "beta-project", "read_only": true}
            }}"#,
        )
        .unwrap();
        std::fs::write(
            &extra,
            r#"{"mcpServers": {
                "gamma": {"command": "gamma-extra", "requires_approval": true}
            }}"#,
        )
        .unwrap();

        let configs = load_mcp_configs_from_paths(
            Some(&dir),
            Some(&global),
            Some(&project),
            Some(&extra),
            None,
        )
        .unwrap();
        let names: Vec<&str> = configs.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["beta", "gamma"]);
        let beta = configs.iter().find(|c| c.name == "beta").unwrap();
        assert!(beta.read_only);
        let McpServerSpec::Stdio { ref command, .. } = beta.spec else {
            panic!("expected Stdio spec");
        };
        assert_eq!(command, "beta-project");
    }

    #[test]
    fn expands_env_placeholders() {
        std::env::set_var("HARNESS_MCP_TEST_VAR", "secret123");
        let expanded =
            expand_vars("Bearer ${HARNESS_MCP_TEST_VAR}").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(expanded, "Bearer secret123");
        let missing = expand_vars("x${HARNESS_MCP_MISSING_VAR}y");
        assert!(missing.is_err());
        assert!(missing
            .unwrap_err()
            .to_string()
            .contains("HARNESS_MCP_MISSING_VAR"));
    }

    #[test]
    fn accepts_server_entries_with_known_fields() {
        let dir = tempfile_dir("mcp_config_known");
        let path = dir.join("mcp.json");
        std::fs::write(
            &path,
            r#"{"mcpServers": {"srv": {"command": "true", "args": [], "env": {}, "timeout_secs": 10}}}"#,
        )
        .unwrap();
        let mut merged = BTreeMap::new();
        load_file_into(&path, ConfigSource::Project, None, true, &mut merged).unwrap();
        assert!(merged.contains_key("srv"));
    }

    #[test]
    fn load_with_skipped_reports_disabled_and_env_filtered_entries() {
        let dir = tempfile_dir("mcp_config_skipped");
        let global = dir.join("global.json");
        let project = dir.join("project.json");
        if let Err(err) = std::fs::write(
            &global,
            r#"{"mcpServers": {
                "alpha": {"command": "echo"},
                "beta": {"command": "echo"},
                "off_global": {"command": "echo", "disabled": true}
            }}"#,
        ) {
            panic!("write global: {err}");
        }
        if let Err(err) = std::fs::write(
            &project,
            r#"{"mcpServers": {
                "beta": {"disabled": true},
                "gamma": {"command": "echo"}
            }}"#,
        ) {
            panic!("write project: {err}");
        }

        let (configs, skipped) = match load_mcp_configs_from_paths_with_skipped(
            Some(&dir),
            Some(&global),
            Some(&project),
            None,
            Some("alpha"),
        ) {
            Ok(res) => res,
            Err(err) => panic!("load configs: {err}"),
        };

        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].name, "alpha");
        assert_eq!(
            skipped,
            vec![
                SkippedMcpServer {
                    name: "beta".to_string(),
                    source: ConfigSource::Project,
                    reason: McpSkipReason::Disabled,
                },
                SkippedMcpServer {
                    name: "gamma".to_string(),
                    source: ConfigSource::Project,
                    reason: McpSkipReason::EnvFiltered,
                },
                SkippedMcpServer {
                    name: "off_global".to_string(),
                    source: ConfigSource::Global,
                    reason: McpSkipReason::Disabled,
                },
            ]
        );
    }

    fn tempfile_dir(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("harness_{name}_{}_{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
