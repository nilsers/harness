use std::path::PathBuf;

use serde_json::json;

use super::config::{McpServerConfig, McpServerSpec};
use super::McpManager;

fn test_config(name: &str, command: &str, args: &[&str]) -> McpServerConfig {
    McpServerConfig {
        name: name.to_string(),
        spec: McpServerSpec::Stdio {
            command: command.to_string(),
            args: args.iter().map(|s| s.to_string()).collect(),
            env: Default::default(),
        },
        timeout_secs: 5,
        requires_approval: false,
        read_only: false,
    }
}

const FAKE_SERVER: &str = r#"import sys, json

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fake", "version": "0.0.1"}}}
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "echo", "description": "Echo text", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}}]}}
    elif method == "tools/call":
        params = req.get("params", {})
        args = params.get("arguments", {})
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "echo:" + str(args.get("text", ""))}], "isError": False}}
    elif rid is not None:
        resp = {"jsonrpc": "2.0", "id": rid, "result": {}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

#[tokio::test]
async fn manager_starts_server_lists_and_calls_tools() {
    let script_dir = tempfile_dir("mcp_manager");
    let script = script_dir.join("server.py");
    std::fs::write(&script, FAKE_SERVER).unwrap();
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());

    let cfg = test_config("fake", &python, &[script.to_str().unwrap()]);
    let manager = McpManager::from_configs(vec![cfg]).await;

    let defs = manager.tool_definitions().await;
    assert_eq!(defs.len(), 1);
    assert_eq!(defs[0].function.name, "mcp_fake_echo");

    let info = manager.resolve("mcp_fake_echo").expect("tool indexed");
    assert_eq!(info.server, "fake");
    assert_eq!(info.tool, "echo");
    assert!(manager.resolve("mcp_missing").is_none());

    let result = manager
        .call("mcp_fake_echo", json!({"text": "hello"}))
        .await
        .expect("call ok");
    assert!(!result.is_error);
    assert_eq!(result.text, "echo:hello");

    let reports = manager.server_details().await;
    assert_eq!(reports.len(), 1);
    assert!(reports[0].status.starts_with("up"));
    assert_eq!(reports[0].tools, vec!["mcp_fake_echo".to_string()]);

    manager.shutdown().await;
}

#[tokio::test]
async fn failed_server_does_not_block_startup() {
    let cfg = test_config("broken", "/nonexistent-binary-xyz", &[]);
    let manager = McpManager::from_configs(vec![cfg]).await;
    assert!(manager.tool_definitions().await.is_empty());
    let reports = manager.server_details().await;
    assert_eq!(reports.len(), 1);
    assert!(reports[0].status.starts_with("down"));
    manager.shutdown().await;
}

fn tempfile_dir(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("harness_{name}_{}_{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
