#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use serde_json::{json, Value};

use super::client::McpServer;
use super::config::{server_fingerprint, ConfigSource, McpServerConfig, McpServerSpec};
use super::oauth::{CredentialStore, TrustStore};
use super::{sanitize_mcp_tool_name, McpManager, McpPrompt, McpResource, MAX_OPENAI_TOOL_NAME_LEN};
use crate::mcp::types::{ElicitKind, ElicitReply, ElicitRequest};
use std::sync::Arc;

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

pub(crate) const FAKE_SERVER: &str = r#"import os, sys, json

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
        .call("mcp_fake_srv_echo", json!({"bad": true}), None)
        .await
        .err()
        .expect("expected RPC protocol error");
    assert!(err.to_string().contains("invalid arguments"));

    // Subsequent valid call still works because server was kept alive.
    let result = manager
        .call("mcp_fake_srv_echo", json!({"text": "hello"}), None)
        .await
        .expect("call ok after protocol error");
    assert!(!result.is_error);
    assert_eq!(result.text, "echo:hello");

    // Parent OPENAI_API_KEY was scrubbed, while explicit GITHUB_TOKEN from mcp.json was passed.
    let env_res = manager
        .call("mcp_fake_srv_env_check", json!({}), None)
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

    let call_err = manager.call("mcp_crasher_boom", json!({}), None).await;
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
        .call("mcp_trusted_later_echo", json!({"text": "hi"}), None)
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
        .call("mcp_trusted_later_echo", json!({"text": "hi"}), None)
        .await
        .expect("call after trust");
    assert_eq!(result.text, "echo:hi");

    assert!(manager.untrust_server("trusted.later").await.unwrap());
    let err = manager
        .call("mcp_trusted_later_echo", json!({"text": "hi"}), None)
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

const FAKE_MODERN_SERVER: &str = r#"import sys, json

state = {"tools_changed": False}

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    params = req.get("params") or {}
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2026-07-28", "capabilities": {}, "serverInfo": {"name": "fake-modern", "version": "0.0.1"}}}
    elif method == "tools/list":
        tools = [{"name": "mrtr", "description": "MRTR tool", "inputSchema": {"type": "object", "properties": {}}}]
        if state["tools_changed"]:
            tools.append({"name": "late", "description": "late tool", "inputSchema": {"type": "object", "properties": {}}})
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"tools": tools}}
    elif method == "resources/list":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"resources": [{"uri": "file:///a.txt", "name": "a", "description": "first file", "mimeType": "text/plain"}]}}
    elif method == "resources/read":
        if params.get("uri") == "file:///a.txt":
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"contents": [{"uri": "file:///a.txt", "mimeType": "text/plain", "text": "hello file:///a.txt"}]}}
        else:
            resp = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32002, "message": "resource not found: " + str(params.get("uri"))}}
    elif method == "prompts/list":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"prompts": [{"name": "greet", "description": "say hello", "arguments": [{"name": "who", "description": "who to greet"}]}]}}
    elif method == "prompts/get":
        if params.get("name") == "greet":
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"description": "say hello", "messages": [{"role": "user", "content": {"type": "text", "text": "hello " + str((params.get("arguments") or {}).get("who", ""))}}]}}
        else:
            resp = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32602, "message": "unknown prompt: " + str(params.get("name"))}}
    elif method == "tools/call":
        mode = params.get("arguments", {}).get("mode", "complete")
        if mode == "slow":
            token = (params.get("_meta") or {}).get("io.modelcontextprotocol/progressToken")
            sys.stdout.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progressToken": token, "progress": 1, "total": 2}}) + "\n")
            sys.stdout.flush()
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "done:slow"}], "isError": False}}
        elif mode == "listchanged":
            state["tools_changed"] = True
            sys.stdout.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}) + "\n")
            sys.stdout.flush()
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "done:listchanged"}], "isError": False}}
        elif mode != "forever" and "inputResponses" in params:
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "res:" + json.dumps(params["inputResponses"], sort_keys=True)}], "isError": False}}
        elif mode in ("formmode", "url"):
            req = {"message": "Give value", "requestedSchema": {"type": "object"}} if mode == "formmode" else {"url": "https://example.com/consent"}
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"resultType": "input_required", "inputRequests": {"ask": req}, "requestState": {"mode": mode}}}
        elif mode == "unknown":
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"resultType": "future_thing"}}
        elif mode == "deprecated":
            req = {"mode": "CreateMessageRequest", "message": "say hi"}
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"resultType": "input_required", "inputRequests": {"ask": req}, "requestState": {"mode": mode}}}
        elif mode == "forever":
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"resultType": "input_required", "inputRequests": {"ask": {"mode": "CreateMessageRequest", "message": "again"}}, "requestState": {"n": rid}}}
        else:
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "done:" + mode}], "isError": False}}
    elif rid is not None:
        resp = {"jsonrpc": "2.0", "id": rid, "result": {}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

async fn resource_server() -> McpManager {
    let script_dir = tempfile_dir("mcp_resources");
    let script = script_dir.join("server.py");
    if let Err(e) = std::fs::write(&script, FAKE_MODERN_SERVER) {
        panic!("write server script: {e}");
    }
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let Some(arg) = script.to_str() else {
        panic!("script path is not valid UTF-8");
    };
    McpManager::from_configs(vec![test_config("res.srv", &python, &[arg])]).await
}

async fn modern_server() -> McpManager {
    let script_dir = tempfile_dir("mcp_mrtr");
    let script = script_dir.join("server.py");
    if let Err(e) = std::fs::write(&script, FAKE_MODERN_SERVER) {
        panic!("write server script: {e}");
    }
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let Some(arg) = script.to_str() else {
        panic!("script path is not valid UTF-8");
    };
    let cfg = test_config("modern.srv", &python, &[arg]);
    McpManager::from_configs(vec![cfg]).await
}

fn echoed_json(text: &str) -> serde_json::Value {
    let Some(rest) = text.strip_prefix("res:") else {
        panic!("expected res: prefix, got: {text}");
    };
    match serde_json::from_str(rest) {
        Ok(v) => v,
        Err(e) => panic!("echoed json: {e}: {rest}"),
    }
}

#[tokio::test]
async fn resources_are_cached_at_startup_readable_and_surfaced_as_prompt_context() {
    let manager = resource_server().await;
    let resources = manager.servers[0].resources().await;
    assert_eq!(
        resources,
        vec![McpResource {
            uri: "file:///a.txt".to_string(),
            name: "a".to_string(),
            description: "first file".to_string(),
            mime_type: "text/plain".to_string(),
        }],
        "resources/list must be cached at connect time"
    );

    let text = match manager.read_resource("res.srv", "file:///a.txt").await {
        Ok(text) => text,
        Err(e) => panic!("read ok: {e}"),
    };
    assert_eq!(text, "hello file:///a.txt");

    let err = match manager
        .read_resource("res.srv", "file:///missing.txt")
        .await
    {
        Ok(_) => panic!("read of unknown uri must error, not succeed"),
        Err(e) => e,
    };
    assert!(err.to_string().contains("file:///missing.txt"));

    assert!(manager
        .read_resource("nope.srv", "file:///a.txt")
        .await
        .is_err());

    let context = manager.resources_context().await;
    assert!(context.contains("## MCP Resources"));
    assert!(
        context.contains("- a (file:///a.txt): first file"),
        "context must list the resource: {context}"
    );
    manager.shutdown().await;
    assert!(manager.resources_context().await.is_empty());
}

#[tokio::test]
async fn resource_list_errors_do_not_break_startup() {
    let script_dir = tempfile_dir("mcp_res_err");
    let script = script_dir.join("server.py");
    let failing = FAKE_MODERN_SERVER.replace(
        "resp = {\"jsonrpc\": \"2.0\", \"id\": rid, \"result\": {\"resources\": [{\"uri\": \"file:///a.txt\", \"name\": \"a\", \"description\": \"first file\", \"mimeType\": \"text/plain\"}]}}",
        "resp = {\"jsonrpc\": \"2.0\", \"id\": rid, \"error\": {\"code\": -32601, \"message\": \"no resources here\"}}",
    );
    assert!(
        failing.contains("no resources here"),
        "replacement must apply"
    );
    if let Err(e) = std::fs::write(&script, failing) {
        panic!("write server script: {e}");
    }
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let Some(arg) = script.to_str() else {
        panic!("script path is not valid UTF-8");
    };
    let manager = McpManager::from_configs(vec![test_config("errsrv.srv", &python, &[arg])]).await;
    let reports = manager.server_details().await;
    assert!(
        reports[0].status.starts_with("up"),
        "startup must survive resources/list error"
    );
    assert!(manager.servers[0].resources().await.is_empty());
    manager.shutdown().await;
}

#[tokio::test]
async fn legacy_server_without_resource_support_starts_cleanly() {
    let script_dir = tempfile_dir("mcp_legacy_res");
    let script = script_dir.join("server.py");
    if let Err(e) = std::fs::write(&script, FAKE_SERVER) {
        panic!("write server script: {e}");
    }
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let Some(arg) = script.to_str() else {
        panic!("script path is not valid UTF-8");
    };
    let manager = McpManager::from_configs(vec![test_config("legacy.srv", &python, &[arg])]).await;
    let reports = manager.server_details().await;
    assert_eq!(reports.len(), 1);
    assert!(reports[0].status.starts_with("up"));
    assert!(manager.resources_context().await.is_empty());
    assert!(manager.prompts_context().await.is_empty());
    manager.shutdown().await;
}

#[tokio::test]
async fn prompts_are_cached_at_startup_readable_and_surfaced_as_prompt_context() {
    let manager = modern_server().await;
    let prompts = manager.servers[0].prompts().await;
    assert_eq!(
        prompts,
        vec![McpPrompt {
            name: "greet".to_string(),
            description: "say hello".to_string(),
            arguments: vec![json!({"name": "who", "description": "who to greet"})],
        }],
        "prompts/list must be cached at connect time"
    );

    let value = match manager.read_prompt("modern.srv", "greet").await {
        Ok(value) => value,
        Err(e) => panic!("prompts/get ok: {e}"),
    };
    let text = value
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|m| m.first())
        .and_then(|m| m.get("content"))
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str)
        .map(String::from);
    assert_eq!(text.as_deref(), Some("hello "));

    let err = match manager.read_prompt("modern.srv", "nope").await {
        Ok(_) => panic!("prompts/get of unknown prompt must error, not succeed"),
        Err(e) => e,
    };
    assert!(err.to_string().contains("unknown prompt: nope"));
    assert!(manager.read_prompt("nope.srv", "greet").await.is_err());

    let context = manager.prompts_context().await;
    assert!(context.contains("## MCP Prompts"));
    assert!(
        context.contains("- modern.srv/greet: say hello (args: who)"),
        "context must list the prompt: {context}"
    );
    manager.shutdown().await;
    assert!(manager.prompts_context().await.is_empty());
}

#[tokio::test]
async fn prompt_list_errors_do_not_break_startup() {
    let script_dir = tempfile_dir("mcp_prompt_err");
    let script = script_dir.join("server.py");
    let failing = FAKE_MODERN_SERVER.replace(
        "resp = {\"jsonrpc\": \"2.0\", \"id\": rid, \"result\": {\"prompts\": [{\"name\": \"greet\", \"description\": \"say hello\", \"arguments\": [{\"name\": \"who\", \"description\": \"who to greet\"}]}]}}",
        "resp = {\"jsonrpc\": \"2.0\", \"id\": rid, \"error\": {\"code\": -32601, \"message\": \"no prompts here\"}}",
    );
    assert!(
        failing.contains("no prompts here"),
        "replacement must apply"
    );
    if let Err(e) = std::fs::write(&script, failing) {
        panic!("write server script: {e}");
    }
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let Some(arg) = script.to_str() else {
        panic!("script path is not valid UTF-8");
    };
    let manager = McpManager::from_configs(vec![test_config("prerrs.srv", &python, &[arg])]).await;
    let reports = manager.server_details().await;
    assert!(
        reports[0].status.starts_with("up"),
        "startup must survive prompts/list error"
    );
    assert!(manager.servers[0].prompts().await.is_empty());
    assert!(manager.prompts_context().await.is_empty());
    manager.shutdown().await;
}

#[tokio::test]
async fn tools_list_changed_notification_reindexes_tool_set() {
    let manager = modern_server().await;
    assert!(manager.resolve("mcp_modern_srv_late").is_none());
    assert_eq!(manager.tool_definitions().await.len(), 1);

    let result = match manager
        .call("mcp_modern_srv_mrtr", json!({"mode": "listchanged"}), None)
        .await
    {
        Ok(result) => result,
        Err(e) => panic!("listchanged call: {e}"),
    };
    assert!(!result.is_error, "call must not report error");

    for _ in 0..50 {
        if manager.resolve("mcp_modern_srv_late").is_some() {
            break;
        }
        manager.tool_definitions().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let defs = manager.tool_definitions().await;
    assert_eq!(
        defs.len(),
        2,
        "late tool must appear after re-index: {:?}",
        defs.iter().map(|d| &d.function.name).collect::<Vec<_>>()
    );
    assert!(manager.resolve("mcp_modern_srv_late").is_some());
    manager.shutdown().await;
}

#[tokio::test]
async fn mrtr_form_round_accepts_and_retries_with_new_id_and_state() {
    let manager = modern_server().await;
    let (elicit_tx, mut elicit_rx) =
        tokio::sync::mpsc::channel::<(ElicitRequest, tokio::sync::oneshot::Sender<ElicitReply>)>(1);
    let handle = tokio::spawn(async move {
        let (request, reply_tx) = match elicit_rx.recv().await {
            Some(pair) => pair,
            None => panic!("no elicitation exchange"),
        };
        assert_eq!(request.kind, ElicitKind::Form);
        assert_eq!(request.message.as_deref(), Some("Give value"));
        assert_eq!(
            request.schema.as_ref().map(|s| s["type"].as_str()),
            Some(Some("object"))
        );
        let _ = reply_tx.send(ElicitReply::Accept(json!({"value": 42})));
    });
    let result = manager
        .call(
            "mcp_modern_srv_mrtr",
            json!({"mode": "formmode"}),
            Some(elicit_tx),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("mrtr accept must succeed: {e}"),
    };
    if let Err(e) = handle.await {
        panic!("respond task: {e}");
    }
    let echoed = echoed_json(&result.text);
    assert_eq!(
        echoed["ask"],
        json!({"action": "accept", "content": {"value": 42}, "requestState": {"mode": "formmode"}}),
        "retry must echo requestState and accept content"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn mrtr_url_consent_accept_and_cancel() {
    let manager = modern_server().await;
    let (elicit_tx, mut elicit_rx) =
        tokio::sync::mpsc::channel::<(ElicitRequest, tokio::sync::oneshot::Sender<ElicitReply>)>(1);
    let handle = tokio::spawn(async move {
        let (request, reply_tx) = match elicit_rx.recv().await {
            Some(pair) => pair,
            None => panic!("no elicitation exchange"),
        };
        assert_eq!(request.kind, ElicitKind::Url);
        assert_eq!(request.url.as_deref(), Some("https://example.com/consent"));
        let _ = reply_tx.send(ElicitReply::Accept(Value::Null));
    });
    let result = manager
        .call(
            "mcp_modern_srv_mrtr",
            json!({"mode": "url"}),
            Some(elicit_tx),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("url accept must succeed: {e}"),
    };
    if let Err(e) = handle.await {
        panic!("respond task: {e}");
    }
    let echoed = echoed_json(&result.text);
    assert_eq!(echoed["ask"]["action"], json!("accept"));

    let (elicit_tx, mut elicit_rx) =
        tokio::sync::mpsc::channel::<(ElicitRequest, tokio::sync::oneshot::Sender<ElicitReply>)>(1);
    let handle = tokio::spawn(async move {
        let (_request, reply_tx) = match elicit_rx.recv().await {
            Some(pair) => pair,
            None => panic!("no elicitation exchange"),
        };
        let _ = reply_tx.send(ElicitReply::Cancel);
    });
    let result = manager
        .call(
            "mcp_modern_srv_mrtr",
            json!({"mode": "url"}),
            Some(elicit_tx),
        )
        .await;
    let err = match result {
        Ok(_) => panic!("cancel must abort the call"),
        Err(e) => e,
    };
    if let Err(e) = handle.await {
        panic!("respond task: {e}");
    }
    assert!(
        err.to_string().contains("server cancelled the request"),
        "got: {err}"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn mrtr_unknown_resulttype_deprecated_request_and_round_cap() {
    let manager = modern_server().await;

    let result = manager
        .call("mcp_modern_srv_mrtr", json!({"mode": "unknown"}), None)
        .await;
    let err = match result {
        Ok(_) => panic!("unknown resultType must error"),
        Err(e) => e,
    };
    assert!(
        err.to_string().contains(
            "server returned an unknown resultType; expected \"complete\" or \"input_required\""
        ),
        "got: {err}"
    );

    let (elicit_tx, mut elicit_rx) =
        tokio::sync::mpsc::channel::<(ElicitRequest, tokio::sync::oneshot::Sender<ElicitReply>)>(1);
    let handle = tokio::spawn(async move {
        let (request, reply_tx) = match elicit_rx.recv().await {
            Some(pair) => pair,
            None => panic!("no elicitation exchange"),
        };
        assert_eq!(request.kind, ElicitKind::Deprecated);
        let _ = reply_tx.send(ElicitReply::Decline("user declined".into()));
    });
    let result = manager
        .call(
            "mcp_modern_srv_mrtr",
            json!({"mode": "deprecated"}),
            Some(elicit_tx),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("decline must surface as server error result: {e}"),
    };
    if let Err(e) = handle.await {
        panic!("respond task: {e}");
    }
    assert!(
        result.text.contains("user declined"),
        "server must see the decline reason, got: {}",
        result.text
    );

    let (dead_tx, dead_rx) = tokio::sync::mpsc::channel(1);
    drop(dead_rx);
    let res = manager
        .call(
            "mcp_modern_srv_mrtr",
            json!({"mode": "forever"}),
            Some(dead_tx),
        )
        .await;
    let err = match res {
        Ok(r) => panic!("round cap must error, got: {}", r.text),
        Err(e) => e,
    };
    assert!(
        err.to_string().contains("too many MRTR rounds from server"),
        "got: {err}"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn progress_notification_does_not_break_response_routing() {
    let manager = modern_server().await;
    let log_path =
        std::env::temp_dir().join(format!("harness_progress_test_{}.log", std::process::id()));
    let _ = std::fs::remove_file(&log_path);
    let _ = crate::debug_log::enable(Some(log_path.clone()));
    let result = manager
        .call("mcp_modern_srv_mrtr", json!({"mode": "slow"}), None)
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => panic!("slow call must succeed: {e}"),
    };
    assert_eq!(result.text, "done:slow");
    crate::debug_log::disable();
    let log_text = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert!(
        log_text.contains("mcp.progress") && log_text.contains("50%"),
        "progress notification must be logged with percent, got: {log_text}"
    );
    let _ = std::fs::remove_file(&log_path);
    manager.shutdown().await;
}

// --- Streamable HTTP: modern-era (2026-07-28) protocol over a mock transport ---

use std::sync::Mutex;

use anyhow::Result;
use reqwest::{Method, StatusCode};

use crate::mcp::http::{HttpTransport, RawHttpRequest, RawHttpResponse};

#[derive(Default)]
struct HttpMockState {
    probe: &'static str,
    negotiated: bool,
    bad_schema: bool,
    saw_initialize: bool,
    saw_mcp_session_id: bool,
    saw_protocol_header: Option<String>,
    saw_mcp_method: Option<String>,
    saw_mcp_name: Option<String>,
    saw_mcp_param: Option<String>,
    saw_meta: bool,
    saw_session_recovery: bool,
    saw_mrtr_retry: bool,
}

fn lock_mock(state: &Mutex<HttpMockState>) -> std::sync::MutexGuard<'_, HttpMockState> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

struct MockHttpTransport {
    state: Arc<Mutex<HttpMockState>>,
}

impl MockHttpTransport {
    fn new(probe: &'static str, bad_schema: bool) -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(HttpMockState {
                probe,
                bad_schema,
                ..Default::default()
            })),
        })
    }
}

fn http_resp(status: StatusCode, body: Value, extra: &[(&str, &str)]) -> RawHttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_string(), "application/json".to_string());
    for (k, v) in extra {
        headers.insert(k.to_ascii_lowercase(), (*v).to_string());
    }
    RawHttpResponse {
        status,
        headers,
        body: serde_json::to_vec(&body).unwrap_or_default(),
    }
}

fn http_method(payload: &Value) -> String {
    payload
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn http_params(payload: &Value) -> &Value {
    payload.get("params").unwrap_or(&Value::Null)
}

fn modern_meta(payload: &Value) -> Option<&Value> {
    http_params(payload).get("_meta")
}

fn unsupported_version_rejection() -> RawHttpResponse {
    let body = json!({
        "jsonrpc": "2.0",
        "error": {
            "code": -32022,
            "message": "Unsupported protocol version",
            "data": {"supported": ["2026-07-28"], "requested": "2025-03-26"}
        }
    });
    http_resp(StatusCode::BAD_REQUEST, body, &[])
}

fn mrtr_input_required(state: Value) -> Value {
    json!({
        "resultType": "input_required",
        "inputRequests": {"ask": {"message": "Confirm", "requestedSchema": {"type": "object"}}},
        "requestState": state
    })
}

fn mrtr_done(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": false})
}

#[async_trait::async_trait]
impl HttpTransport for MockHttpTransport {
    async fn send(&self, req: RawHttpRequest) -> Result<RawHttpResponse> {
        let payload: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        if req.method != Method::POST {
            return Ok(http_resp(StatusCode::OK, Value::Null, &[]));
        }
        let method = http_method(&payload);
        let id = payload.get("id").and_then(Value::as_u64);
        let has_session = req
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("mcp-session-id") && !v.is_empty());
        let probe_mode = {
            let mut g = lock_mock(&self.state);
            if method == "initialize" {
                g.saw_initialize = true;
            }
            if has_session {
                g.saw_mcp_session_id = true;
            }
            if let Some((_, v)) = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("mcp-protocol-version"))
            {
                g.saw_protocol_header = Some(v.clone());
            }
            if let Some((_, v)) = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("mcp-method"))
            {
                g.saw_mcp_method = Some(v.clone());
            }
            if let Some((_, v)) = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("mcp-name"))
            {
                g.saw_mcp_name = Some(v.clone());
            }
            if let Some((_, v)) = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("mcp-param-target"))
            {
                g.saw_mcp_param = Some(v.clone());
            }
            if modern_meta(&payload).is_some() && method != "tools/list" {
                g.saw_meta = true;
            }
            g.probe
        };

        let resp = match (probe_mode, method.as_str()) {
            ("legacy", "tools/list") => {
                let saw_meta = modern_meta(&payload).is_some();
                if saw_meta {
                    http_resp(
                        StatusCode::BAD_REQUEST,
                        json!({"jsonrpc": "2.0", "error": {"code": -32021, "message": "unknown field _meta"}}),
                        &[],
                    )
                } else {
                    http_resp(
                        StatusCode::OK,
                        json!({"jsonrpc": "2.0", "id": id, "result": {"tools": [{"name": "echo", "description": "Echo text", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}}]}}),
                        &[],
                    )
                }
            }
            ("legacy", "tools/call") => http_resp(
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "legacy-ok"}], "isError": false}}),
                &[],
            ),
            ("legacy", _) => http_resp(
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "fake", "version": "0.0.1"}}}),
                &[("mcp-session-id", "sess-legacy")],
            ),
            ("modern", "tools/list") => {
                let negotiated = {
                    let g = lock_mock(&self.state);
                    g.negotiated
                };
                if probe_mode == "negotiate" && !negotiated {
                    let mut g = lock_mock(&self.state);
                    g.negotiated = true;
                    return Ok(unsupported_version_rejection());
                }
                if let Some(meta) = modern_meta(&payload) {
                    if meta
                        .get("io.modelcontextprotocol/protocolVersion")
                        .and_then(Value::as_str)
                        != Some("2026-07-28")
                    {
                        return Ok(unsupported_version_rejection());
                    }
                } else {
                    return Ok(unsupported_version_rejection());
                }
                let mut tools = vec![json!({
                    "name": "echo",
                    "description": "Echo text",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "text": {"type": "string"},
                            "target": {"type": "string", "x-mcp-header": "Target"}
                        },
                        "required": ["text"]
                    }
                })];
                let bad_schema = lock_mock(&self.state).bad_schema;
                if bad_schema {
                    tools.push(json!({
                        "name": "bad",
                        "description": "Invalid x-mcp-header schema",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "x": {"type": "array", "items": {"type": "string"}, "x-mcp-header": "X"}
                            }
                        }
                    }));
                }
                http_resp(
                    StatusCode::OK,
                    json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}),
                    &[("mcp-session-id", "sess-1")],
                )
            }
            ("modern", "tools/call") => {
                let params = http_params(&payload);
                if params.get("inputResponses").is_some() {
                    let mut g = lock_mock(&self.state);
                    g.saw_mrtr_retry = true;
                }
                let result = match params.get("arguments").and_then(|a| a.get("mode")) {
                    Some(Value::String(m)) if m == "mrtr" => {
                        if params.get("inputResponses").is_some() {
                            mrtr_done("ok")
                        } else {
                            mrtr_input_required(json!({"round": 1}))
                        }
                    }
                    Some(Value::String(m)) if m == "sessiondrop" => {
                        if has_session {
                            let mut g = lock_mock(&self.state);
                            g.saw_session_recovery = true;
                            return Ok(http_resp(
                                StatusCode::NOT_FOUND,
                                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32001, "message": "session expired"}}),
                                &[],
                            ));
                        }
                        mrtr_done("recovered")
                    }
                    _ => mrtr_done("plain"),
                };
                http_resp(
                    StatusCode::OK,
                    json!({"jsonrpc": "2.0", "id": id, "result": result}),
                    &[],
                )
            }
            _ if method.starts_with("notifications/") => {
                http_resp(StatusCode::ACCEPTED, Value::Null, &[])
            }
            _ => http_resp(
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": id, "result": {}}),
                &[],
            ),
        };
        Ok(resp)
    }
}

fn http_test_config(name: &str, url: &str) -> McpServerConfig {
    McpServerConfig {
        name: name.to_string(),
        source: ConfigSource::Global,
        spec: McpServerSpec::Http {
            url: url.to_string(),
            headers: Default::default(),
            auth: crate::mcp::config::HttpAuth::StaticHeader,
            oauth: Default::default(),
        },
        workdir: None,
        timeout_secs: 5,
        requires_approval: false,
        read_only: false,
    }
}

async fn start_http_mock(
    probe: &'static str,
    url: &str,
) -> (McpManager, Arc<Mutex<HttpMockState>>) {
    start_http_mock_with_schema(probe, url, false).await
}

async fn start_http_mock_with_schema(
    probe: &'static str,
    url: &str,
    bad_schema: bool,
) -> (McpManager, Arc<Mutex<HttpMockState>>) {
    let transport = MockHttpTransport::new(probe, bad_schema);
    let state = Arc::clone(&transport.state);
    let dir = tempfile_dir("mcp_http_mock");
    let trust = TrustStore::with_path(dir.join("trust.json"));
    let cfg = http_test_config("http.srv", url);
    let srv = McpServer::start_with_http(
        cfg,
        CredentialStore::with_path(dir.join("auth.json")),
        trust,
        transport,
    )
    .await;
    let manager = McpManager::from_started_servers(vec![srv]).await;
    (manager, state)
}

#[tokio::test]
async fn http_modern_probe_skips_initialize_and_envelopes_requests() {
    let (manager, state) = start_http_mock("modern", "https://mcp.mock.test/mcp").await;
    let names: Vec<_> = manager.servers[0]
        .tools()
        .await
        .iter()
        .map(|t| t.name.clone())
        .collect();
    assert_eq!(names, vec!["echo".to_string()]);
    assert_eq!(
        manager.servers[0].protocol_version().as_deref(),
        Some("2026-07-28")
    );
    let result = match manager
        .call(
            "mcp_http_srv_echo",
            json!({"text": "hi", "target": "t1"}),
            None,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => panic!("modern http call: {e}"),
    };
    assert_eq!(result.text, "plain");
    {
        let g = lock_mock(&state);
        assert!(
            !g.saw_initialize,
            "modern era must skip the initialize handshake"
        );
        assert!(g.saw_meta, "modern requests must carry _meta");
        assert!(g.saw_mcp_session_id, "session id must be sent once issued");
        assert_eq!(g.saw_protocol_header.as_deref(), Some("2026-07-28"));
        assert_eq!(g.saw_mcp_method.as_deref(), Some("tools/call"));
        assert_eq!(g.saw_mcp_name.as_deref(), Some("echo"));
        assert_eq!(g.saw_mcp_param.as_deref(), Some("t1"));
    }
    manager.shutdown().await;
}

#[tokio::test]
async fn http_modern_negotiates_supported_version_from_rejection() {
    let (manager, _state) = start_http_mock("negotiate", "https://mcp.mock.test/mcp").await;
    assert_eq!(
        manager.servers[0].protocol_version().as_deref(),
        Some("2026-07-28")
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn http_modern_drops_tools_with_invalid_x_mcp_header() {
    let (manager, _state) =
        start_http_mock_with_schema("modern", "https://mcp.mock.test/mcp", true).await;
    let names: Vec<_> = manager.servers[0]
        .tools()
        .await
        .iter()
        .map(|t| t.name.clone())
        .collect();
    assert_eq!(
        names,
        vec!["echo".to_string()],
        "tool with invalid x-mcp-header schema must be rejected"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn http_session_recovery_reinitializes_after_404() {
    let (manager, state) = start_http_mock("modern", "https://mcp.mock.test/mcp").await;
    let result = match manager
        .call("mcp_http_srv_echo", json!({"mode": "sessiondrop"}), None)
        .await
    {
        Ok(r) => r,
        Err(e) => panic!("session recovery call: {e}"),
    };
    assert_eq!(result.text, "recovered");
    {
        let g = lock_mock(&state);
        assert!(g.saw_session_recovery, "404 must trigger re-initialization");
    }
    manager.shutdown().await;
}

#[tokio::test]
async fn http_mrtr_round_completes_over_http() {
    let (manager, state) = start_http_mock("modern", "https://mcp.mock.test/mcp").await;
    let (elicit_tx, mut elicit_rx) =
        tokio::sync::mpsc::channel::<(ElicitRequest, tokio::sync::oneshot::Sender<ElicitReply>)>(1);
    let handle = tokio::spawn(async move {
        let (request, reply_tx) = match elicit_rx.recv().await {
            Some(pair) => pair,
            None => panic!("no elicitation exchange over http"),
        };
        assert_eq!(request.kind, ElicitKind::Form);
        let _ = reply_tx.send(ElicitReply::Accept(json!({"value": 1})));
    });
    let result = match manager
        .call(
            "mcp_http_srv_echo",
            json!({"mode": "mrtr"}),
            Some(elicit_tx),
        )
        .await
    {
        Ok(r) => r,
        Err(e) => panic!("mrtr over http: {e}"),
    };
    assert_eq!(result.text, "ok");
    if let Err(e) = handle.await {
        panic!("respond task: {e}");
    }
    assert!(lock_mock(&state).saw_mrtr_retry);
    manager.shutdown().await;
}

#[tokio::test]
async fn http_legacy_server_falls_back_to_initialize_handshake() {
    let (manager, state) = start_http_mock("legacy", "https://mcp.mock.test/mcp").await;
    let names: Vec<_> = manager.servers[0]
        .tools()
        .await
        .iter()
        .map(|t| t.name.clone())
        .collect();
    assert_eq!(names, vec!["echo".to_string()]);
    let result = match manager
        .call("mcp_http_srv_echo", json!({"text": "hi"}), None)
        .await
    {
        Ok(r) => r,
        Err(e) => panic!("legacy http call: {e}"),
    };
    assert_eq!(result.text, "legacy-ok");
    {
        let g = lock_mock(&state);
        assert!(
            g.saw_initialize,
            "legacy era must run the initialize handshake"
        );
        assert!(!g.saw_meta, "legacy requests must not carry _meta");
    }
    manager.shutdown().await;
}

#[tokio::test]
async fn inventory_exposes_redacted_transport_tools_and_skipped_servers() {
    let dir = std::env::temp_dir().join(format!("harness_mcp_inv_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(err) = std::fs::create_dir_all(dir.join(".harness")) {
        panic!("mkdir: {err}");
    }
    let override_file = dir.join("override.json");
    if let Err(err) = std::fs::write(
        &override_file,
        r#"{
  "mcpServers": {
    "untrusted_srv": {
      "command": "echo",
      "args": ["hello"],
      "env": { "SECRET_TOKEN": "super_secret_value" },
      "requires_approval": true,
      "read_only": true
    },
    "disabled_srv": {
      "command": "true",
      "disabled": true
    }
  }
}"#,
    ) {
        panic!("write override: {err}");
    }
    let cred_store = CredentialStore::with_path(dir.join("auth.json"));
    let trust_store = TrustStore::with_path(dir.join("trust.json"));
    let manager = match McpManager::from_config_with_trust(
        &dir,
        Some(&override_file),
        None,
        cred_store,
        trust_store,
    )
    .await
    {
        Ok(m) => m,
        Err(err) => panic!("load manager: {err}"),
    };

    let inv = manager.inventory().await;
    assert_eq!(inv.servers.len(), 1);
    let srv = &inv.servers[0];
    assert_eq!(srv.name, "untrusted_srv");
    assert_eq!(srv.state, crate::mcp::McpServerStateKind::AwaitingTrust);
    assert_eq!(srv.source, ConfigSource::Override);
    assert!(srv.requires_approval);
    assert!(srv.read_only);
    let serialized = serde_json::to_string(&inv).unwrap_or_default();
    assert!(!serialized.contains("super_secret_value"));
    assert_eq!(inv.skipped.len(), 1);
    assert_eq!(inv.skipped[0].name, "disabled_srv");
    assert_eq!(inv.skipped[0].reason, crate::mcp::McpSkipReason::Disabled);

    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
