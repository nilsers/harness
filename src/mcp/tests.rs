#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use serde_json::json;

use super::client::McpServer;
use super::config::{server_fingerprint, ConfigSource, McpServerConfig, McpServerSpec};
use super::oauth::{CredentialStore, TrustStore};
use super::{sanitize_mcp_tool_name, McpManager, MAX_OPENAI_TOOL_NAME_LEN};

fn test_config(name: &str, command: &str, args: &[&str]) -> McpServerConfig {
    trusted_test_config(name, command, args)
}

fn trusted_test_config(name: &str, command: &str, args: &[&str]) -> McpServerConfig {
    McpServerConfig {
        name: name.to_string(),
        source: ConfigSource::Global,
        spec: McpServerSpec::Stdio {
            command: command.to_string(),
            args: args.iter().map(|s| s.to_string()).collect(),
            env: Default::default(),
        },
        workdir: None,
        timeout_secs: 5,
        requires_approval: false,
        read_only: false,
    }
}

const FAKE_SERVER: &str = r#"import os, sys, json

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    params = req.get("params") or {}
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fake", "version": "0.0.1"}}}
    elif method == "tools/list":
        if "cursor" in params and params["cursor"] is None:
            resp = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32602, "message": "cursor must be string if present"}}
        elif params.get("cursor") == "page2":
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "env:check", "description": "Inspect env", "inputSchema": {"type": "object", "properties": {}}}]}}
        else:
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "echo", "description": "Echo text", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}}], "nextCursor": "page2"}}
    elif method == "tools/call":
        name = params.get("name")
        args = params.get("arguments", {})
        if name == "echo":
            if args.get("bad"):
                resp = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32602, "message": "invalid arguments"}}
            else:
                resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "echo:" + str(args.get("text", ""))}], "isError": False}}
        elif name == "env:check":
            payload = f"gh={os.environ.get('GITHUB_TOKEN', 'NONE')}|openai={os.environ.get('OPENAI_API_KEY', 'NONE')}"
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": payload}], "isError": False}}
        else:
            resp = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "unknown tool"}}
    elif rid is not None:
        resp = {"jsonrpc": "2.0", "id": rid, "result": {}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

#[tokio::test]
async fn manager_paginates_sanitizes_scrubs_parent_env_and_survives_rpc_errors() {
    let script_dir = tempfile_dir("mcp_manager");
    let script = script_dir.join("server.py");
    std::fs::write(&script, FAKE_SERVER).unwrap();
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());

    std::env::set_var("OPENAI_API_KEY", "parent_openai_secret_should_not_leak");
    let mut explicit_env = BTreeMap::new();
    explicit_env.insert("GITHUB_TOKEN".to_string(), "explicit_gh_secret".to_string());

    let mut cfg = test_config("fake.srv", &python, &[script.to_str().unwrap()]);
    cfg.spec = McpServerSpec::Stdio {
        command: python,
        args: vec![script.to_str().unwrap().to_string()],
        env: explicit_env,
    };
    let manager = McpManager::from_configs(vec![cfg]).await;

    let defs = manager.tool_definitions().await;
    assert_eq!(defs.len(), 2, "both paginated tools/list pages must load");
    assert_eq!(defs[0].function.name, "mcp_fake_srv_echo");
    assert_eq!(defs[1].function.name, "mcp_fake_srv_env_check");

    let info = manager
        .resolve("mcp_fake_srv_env_check")
        .expect("sanitized tool indexed");
    assert_eq!(info.server, "fake.srv");
    assert_eq!(info.tool, "env:check");
    assert!(manager.resolve("mcp_missing").is_none());

    // JSON-RPC protocol error (-32602) must NOT kill the server.
    let err = manager
        .call("mcp_fake_srv_echo", json!({"bad": true}))
        .await
        .err()
        .expect("expected RPC protocol error");
    assert!(err.to_string().contains("invalid arguments"));

    // Subsequent valid call still works because server was kept alive.
    let result = manager
        .call("mcp_fake_srv_echo", json!({"text": "hello"}))
        .await
        .expect("call ok after protocol error");
    assert!(!result.is_error);
    assert_eq!(result.text, "echo:hello");

    // Parent OPENAI_API_KEY was scrubbed, while explicit GITHUB_TOKEN from mcp.json was passed.
    let env_res = manager
        .call("mcp_fake_srv_env_check", json!({}))
        .await
        .expect("env:check ok");
    assert_eq!(env_res.text, "gh=explicit_gh_secret|openai=NONE");

    let reports = manager.server_details().await;
    assert_eq!(reports.len(), 1);
    assert!(reports[0].status.starts_with("up"));
    assert_eq!(
        reports[0].tools,
        vec![
            "mcp_fake_srv_echo".to_string(),
            "mcp_fake_srv_env_check".to_string()
        ]
    );

    manager.shutdown().await;
}

#[tokio::test]
async fn adopts_server_announced_protocol_version() {
    let script_dir = tempfile_dir("mcp_protocol");
    let script = script_dir.join("server.py");
    std::fs::write(&script, FAKE_SERVER).unwrap_or_else(|e| panic!("write script: {e}"));
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());

    let cfg = test_config(
        "proto.srv",
        &python,
        &[script.to_str().expect("utf-8 path")],
    );
    let trust_store = TrustStore::with_path(script_dir.join("mcp-trust.json"));
    trust_store
        .trust(&cfg.name, &server_fingerprint(&cfg))
        .await
        .unwrap_or_else(|e| panic!("trust approval: {e}"));
    let srv = McpServer::start_with_trust(
        cfg,
        CredentialStore::with_path(script_dir.join("mcp-auth.json")),
        trust_store,
    )
    .await;
    assert_eq!(
        srv.protocol_version().as_deref(),
        Some("2024-11-05"),
        "version announced by the fake server must be adopted"
    );
    let manager = McpManager::from_started_servers(vec![srv]).await;
    let reports = manager.server_details().await;
    assert_eq!(reports[0].protocol_version.as_deref(), Some("2024-11-05"));
    manager.shutdown().await;
}

#[tokio::test]
async fn failed_or_crashed_server_surfaces_stderr_and_drops_tools() {
    let script_dir = tempfile_dir("mcp_crash");
    let script = script_dir.join("crash.py");
    std::fs::write(
        &script,
        r#"import sys, json

for line in sys.stdin:
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "c", "version": "1"}}}) + "\n")
        sys.stdout.flush()
    elif method == "tools/list":
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "boom", "description": "Crash", "inputSchema": {"type": "object"}}]}}) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        sys.stderr.write("fatal: token expired\n")
        sys.stderr.flush()
        sys.exit(1)
"#,
    )
    .unwrap();
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());

    let broken = test_config("broken", "/nonexistent-binary-xyz", &[]);
    let crasher = test_config("crasher", &python, &[script.to_str().unwrap()]);
    let manager = McpManager::from_configs(vec![broken, crasher]).await;

    assert_eq!(manager.tool_definitions().await.len(), 1);
    let summary = manager.summary_sync();
    assert_eq!(summary.up_servers, 1);
    assert_eq!(summary.down_servers, 1);

    let call_err = manager.call("mcp_crasher_boom", json!({})).await;
    assert!(call_err.is_err());

    // After mid-session crash, tools are dropped from tool_definitions() and status records reason.
    assert!(manager.tool_definitions().await.is_empty());
    let reports = manager.server_details().await;
    let crash_report = reports.iter().find(|r| r.name == "crasher").unwrap();
    assert!(
        crash_report.status.starts_with("down"),
        "unexpected status: {}",
        crash_report.status
    );

    manager.shutdown().await;
}

#[test]
fn sanitizes_tool_names_to_openai_64_char_charset_and_deduplicates_collisions() {
    let mut used = HashSet::new();
    let n1 = sanitize_mcp_tool_name("a_b", "c", &used);
    used.insert(n1.clone());
    let n2 = sanitize_mcp_tool_name("a", "b_c", &used);
    used.insert(n2.clone());
    assert_eq!(n1, "mcp_a_b_c");
    assert_eq!(n2, "mcp_a_b_c_2");

    let long_srv = "server.with/special:chars-".repeat(3);
    let long_tool = "tool name 🚀 with unicode".repeat(3);
    let n3 = sanitize_mcp_tool_name(&long_srv, &long_tool, &used);
    used.insert(n3.clone());
    let n4 = sanitize_mcp_tool_name(&long_srv, &long_tool, &used);

    for candidate in [&n1, &n2, &n3, &n4] {
        assert!(candidate.len() <= MAX_OPENAI_TOOL_NAME_LEN);
        assert!(candidate
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
    }
    assert_ne!(n3, n4);

    let short = "srv";
    let tool = "t";
    let mut saturated: HashSet<String> = HashSet::new();
    let mut names = Vec::new();
    for _ in 0..2_500 {
        let name = sanitize_mcp_tool_name(short, tool, &saturated);
        assert!(!saturated.contains(&name));
        saturated.insert(name.clone());
        names.push(name);
    }
    assert_eq!(names[0], "mcp_srv_t");
    assert_eq!(names[1], "mcp_srv_t_2");
    assert_eq!(names[2], "mcp_srv_t_3");
    assert!(saturated.contains("mcp_srv_t_2500"));
}

#[tokio::test]
async fn untrusted_project_server_is_not_launched_until_trusted() {
    let script_dir = tempfile_dir("mcp_trust_gate");
    let script = script_dir.join("server.py");
    std::fs::write(&script, FAKE_SERVER).unwrap();
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());

    let dir = tempfile_dir("mcp_trust_gate_stores");
    let cred_store = crate::mcp::oauth::CredentialStore::with_path(dir.join("mcp-auth.json"));
    let trust_store = crate::mcp::oauth::TrustStore::with_path(dir.join("mcp-trust.json"));

    let mut cfg = test_config("trusted.later", &python, &[script.to_str().unwrap()]);
    cfg.source = ConfigSource::Project;
    let manager = McpManager::from_configs_with_stores(vec![cfg], cred_store, trust_store).await;

    assert!(
        manager.tool_definitions().await.is_empty(),
        "untrusted project server must expose no tools"
    );
    let summary = manager.summary_sync();
    assert_eq!(
        summary.needs_trust_servers,
        vec!["trusted.later".to_string()]
    );
    let reports = manager.server_details().await;
    assert!(reports[0].awaiting_trust);
    assert!(reports[0].status.contains("awaiting trust"));

    let err = manager
        .call("mcp_trusted_later_echo", json!({"text": "hi"}))
        .await
        .err()
        .expect("call while untrusted must fail");
    assert!(err.to_string().contains("unknown MCP tool"));

    let count = manager
        .trust_server("trusted.later")
        .await
        .expect("trust approval");
    assert_eq!(count, 2);

    let defs = manager.tool_definitions().await;
    assert_eq!(defs.len(), 2, "trusted server tools must load");
    let result = manager
        .call("mcp_trusted_later_echo", json!({"text": "hi"}))
        .await
        .expect("call after trust");
    assert_eq!(result.text, "echo:hi");

    assert!(manager.untrust_server("trusted.later").await.unwrap());
    let err = manager
        .call("mcp_trusted_later_echo", json!({"text": "hi"}))
        .await
        .err()
        .expect("call after untrust must fail");
    assert!(err.to_string().contains("not trusted"));
    assert!(!manager.untrust_server("trusted.later").await.unwrap());

    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

fn tempfile_dir(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("harness_{name}_{}_{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const MODERN_DISCOVER_SERVER: &str = r#"import sys, json

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    params = req.get("params") or {}
    meta = params.get("_meta") or {}
    if method == "server/discover":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"resultType": "complete", "supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}}}}
    elif method == "tools/list":
        assert meta.get("io.modelcontextprotocol/protocolVersion"), "modern tools/list must carry _meta protocolVersion"
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"resultType": "complete", "tools": [{"name": "echo", "description": "Echo", "inputSchema": {"type": "object", "properties": {}}}]}}
    elif method == "initialize":
        raise AssertionError("modern server must not receive initialize")
    elif rid is not None:
        resp = {"jsonrpc": "2.0", "id": rid, "result": {}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

const VERSION_MISMATCH_SERVER: &str = r#"import sys, json

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "server/discover":
        resp = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32022, "message": "unsupported protocol version", "data": {"supported": ["2026-06-01"], "requested": "2026-07-28"}}}
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"resultType": "complete", "tools": [{"name": "echo", "description": "Echo", "inputSchema": {"type": "object", "properties": {}}}]}}
    elif rid is not None:
        resp = {"jsonrpc": "2.0", "id": rid, "result": {}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

const SILENT_THEN_LEGACY: &str = r#"import sys, json

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "server/discover":
        continue
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fake", "version": "0.0.1"}}}
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "echo", "description": "Echo", "inputSchema": {"type": "object", "properties": {}}}]}}
    else:
        resp = {"jsonrpc": "2.0", "id": rid, "result": {}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

fn discover_test_config(name: &str, script: &std::path::Path) -> McpServerConfig {
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    McpServerConfig {
        timeout_secs: 1,
        ..trusted_test_config(name, &python, &[script.to_str().unwrap()])
    }
}

async fn start_probe_server(dir: &std::path::Path, script_body: &str) -> std::sync::Arc<McpServer> {
    let script = dir.join("server.py");
    std::fs::write(&script, script_body).unwrap();
    let cfg = discover_test_config("probe.srv", &script);
    let trust = TrustStore::with_path(dir.join("trust.json"));
    trust
        .trust(&cfg.name, &server_fingerprint(&cfg))
        .await
        .unwrap();
    McpServer::start_with_trust(
        cfg,
        CredentialStore::with_path(dir.join("auth.json")),
        trust,
    )
    .await
}

#[tokio::test]
async fn stdio_probe_detects_modern_server_and_skips_initialize() {
    let srv =
        start_probe_server(&tempfile_dir("mcp_modern_discover"), MODERN_DISCOVER_SERVER).await;
    let names: Vec<_> = srv.tools().await.iter().map(|t| t.name.clone()).collect();
    assert_eq!(names, vec!["echo".to_string()]);
    assert_eq!(srv.protocol_version().as_deref(), Some("2026-07-28"));
    McpManager::from_started_servers(vec![srv])
        .await
        .shutdown()
        .await;
}

#[tokio::test]
async fn stdio_probe_negotiates_version_from_error_data() {
    let srv = start_probe_server(
        &tempfile_dir("mcp_version_mismatch"),
        VERSION_MISMATCH_SERVER,
    )
    .await;
    let names: Vec<_> = srv.tools().await.iter().map(|t| t.name.clone()).collect();
    assert_eq!(names, vec!["echo".to_string()]);
    assert_eq!(srv.protocol_version().as_deref(), Some("2026-06-01"));
    McpManager::from_started_servers(vec![srv])
        .await
        .shutdown()
        .await;
}

#[tokio::test]
async fn stdio_probe_times_out_and_falls_back_to_initialize() {
    let srv = start_probe_server(&tempfile_dir("mcp_probe_timeout"), SILENT_THEN_LEGACY).await;
    assert!(srv.is_up(), "legacy fallback must still connect");
    assert_eq!(srv.protocol_version().as_deref(), Some("2024-11-05"));
    assert!(
        !srv.tools().await.is_empty(),
        "tools must load after fallback"
    );
    McpManager::from_started_servers(vec![srv])
        .await
        .shutdown()
        .await;
}
