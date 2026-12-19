#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use serde_json::{json, Value};

use super::client::McpServer;
use super::config::{server_fingerprint, ConfigSource, McpServerConfig, McpServerSpec};
use super::oauth::{CredentialStore, TrustStore};
use super::{sanitize_mcp_tool_name, McpManager, McpPrompt, McpResource, MAX_OPENAI_TOOL_NAME_LEN};
use crate::mcp::types::{ElicitKind, ElicitReply, ElicitRequest};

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
