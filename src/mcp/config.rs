use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::guardrails::is_sensitive_env_var;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpServerSpec {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone)]
pub struct McpServerConfig {
    pub name: String,
    pub spec: McpServerSpec,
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
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default, alias = "requiresApproval")]
    requires_approval: Option<bool>,
    #[serde(default, alias = "readOnly")]
    read_only: Option<bool>,
    #[serde(default)]
    disabled: bool,
}

pub const GLOBAL_MCP_CONFIG: &str = ".harness/mcp.json";
pub const PROJECT_MCP_CONFIG: &str = ".harness/mcp.json";
pub const DEFAULT_MCP_TIMEOUT_SECS: u64 = 30;
pub const MAX_MCP_TIMEOUT_SECS: u64 = 300;

pub fn load_mcp_configs(
    workdir: &Path,
    override_path: Option<&Path>,
    env_filter: Option<&str>,
) -> Result<Vec<McpServerConfig>> {
    let mut merged: BTreeMap<String, McpServerConfig> = BTreeMap::new();

    if let Some(path) = override_path {
        load_file_into(path, &mut merged)
            .with_context(|| format!("failed to load MCP config {}", path.display()))?;
    } else {
        let global = home_dir().join(GLOBAL_MCP_CONFIG);
        let _ = load_file_into(&global, &mut merged);
        let project = workdir.join(PROJECT_MCP_CONFIG);
        let _ = load_file_into(&project, &mut merged);
    }

    let only: Option<Vec<String>> = env_filter
        .map(|f| f.split(',').map(|s| s.trim().to_string()).collect())
        .filter(|v: &Vec<String>| !v.is_empty());

    let mut configs: Vec<McpServerConfig> = merged.into_values().collect();
    if let Some(only) = only {
        configs.retain(|c| only.iter().any(|name| name == &c.name));
    }
    Ok(configs)
}

fn load_file_into(path: &Path, out: &mut BTreeMap<String, McpServerConfig>) -> Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let parsed: McpFile = serde_json::from_str(&raw)
        .with_context(|| format!("invalid MCP config JSON in {}", path.display()))?;

    for (name, entry) in parsed.mcp_servers {
        if entry.disabled {
            continue;
        }
        let env = expand_env_vars(&entry.env);
        let sanitized = env
            .into_iter()
            .filter(|(k, _)| !is_sensitive_env_var(k))
            .collect();
        out.insert(
            name.clone(),
            McpServerConfig {
                name,
                spec: McpServerSpec::Stdio {
                    command: entry.command,
                    args: entry.args,
                    env: sanitized,
                },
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

fn expand_env_vars(map: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (key, value) in map {
        out.insert(key.clone(), expand_vars(value));
    }
    out
}

fn expand_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let var = &after[..end];
            out.push_str(&std::env::var(var).unwrap_or_default());
            rest = &after[end + 1..];
        } else {
            out.push_str("${");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stdio_server_with_options() {
        let dir = tempfile_dir("mcp_config_parse");
        let path = dir.join("mcp.json");
        std::fs::write(
            &path,
            r#"{
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"],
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
        load_file_into(&path, &mut merged).unwrap();
        let cfg = merged.get("github").expect("github server");
        assert_eq!(cfg.timeout_secs, 60);
        assert!(cfg.requires_approval);
        assert!(!cfg.read_only);
        assert!(!merged.contains_key("skipme"));
    }

    #[test]
    fn expands_env_placeholders() {
        std::env::set_var("HARNESS_MCP_TEST_VAR", "secret123");
        let expanded = expand_vars("Bearer ${HARNESS_MCP_TEST_VAR}");
        assert_eq!(expanded, "Bearer secret123");
        let missing = expand_vars("x${HARNESS_MCP_MISSING_VAR}y");
        assert_eq!(missing, "xy");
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
        load_file_into(&path, &mut merged).unwrap();
        assert!(merged.contains_key("srv"));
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
