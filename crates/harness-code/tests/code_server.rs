#![forbid(unsafe_code)]

use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn stdio_server_lists_and_calls_outline() -> Result<(), Box<dyn std::error::Error>> {
    let directory =
        std::env::temp_dir().join(format!("harness-code-server-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory)?;
    std::fs::write(
        directory.join("sample.rs"),
        "pub fn hello() -> u32 { 42 }\n",
    )?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_harness-code-server"))
        .env("HARNESS_WORKDIR", &directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("server stdin was not piped")?;
    let messages = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"outline","arguments":{"path":"sample.rs","limit":10}}}"#,
    ];
    for message in messages {
        writeln!(stdin, "{message}")?;
        stdin.flush()?;
    }
    drop(stdin);
    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "server failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.contains("\"name\":\"outline\""),
        "missing outline tool: {stdout}"
    );
    let response: serde_json::Value = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value["id"] == 3)
        .ok_or("outline response was missing")?;
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .ok_or("text content was missing")?;
    let outline: serde_json::Value = serde_json::from_str(text)?;
    assert_eq!(outline["items"][0]["name"], "hello");
    let _ = std::fs::remove_dir_all(directory);
    Ok(())
}

#[tokio::test]
async fn manager_discovers_and_calls_code_server() -> Result<(), Box<dyn std::error::Error>> {
    use harness_mcp::config::{ConfigSource, McpServerConfig, McpServerSpec};
    use harness_mcp::McpManager;

    let directory =
        std::env::temp_dir().join(format!("harness-code-manager-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory)?;
    std::fs::write(
        directory.join("sample.rs"),
        "pub fn hello() -> u32 { 42 }\n",
    )?;
    let config = McpServerConfig {
        name: "code-intelligence".to_string(),
        source: ConfigSource::Global,
        spec: McpServerSpec::Stdio {
            command: env!("CARGO_BIN_EXE_harness-code-server").to_string(),
            args: vec![],
            env: Default::default(),
        },
        workdir: Some(directory.clone()),
        timeout_secs: 10,
        requires_approval: false,
        read_only: true,
    };
    let manager = McpManager::from_configs(vec![config]).await;
    let hits = manager.search_tools("outline", 10).await;
    let outline = hits
        .iter()
        .find(|hit| hit.tool == "outline")
        .ok_or("outline was not discovered")?;
    let result = manager
        .call(
            &outline.wire_name,
            serde_json::json!({"path": "sample.rs", "limit": 10}),
            None,
        )
        .await?;
    assert!(!result.is_error);
    assert!(
        result.text.contains("hello"),
        "unexpected outline: {}",
        result.text
    );
    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(directory);
    Ok(())
}

#[test]
fn stdio_server_supports_graph_tools_and_recoverable_miss_guidance(
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = std::env::temp_dir().join(format!(
        "harness-code-server-graph-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory)?;
    std::fs::write(
        directory.join("sample.rs"),
        "pub fn leaf() -> u32 { 42 }\npub fn mid() -> u32 { leaf() + 1 }\npub fn top() -> u32 { mid() }\n",
    )?;

    let mut child = Command::new(env!("CARGO_BIN_EXE_harness-code-server"))
        .env("HARNESS_WORKDIR", &directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("server stdin was not piped")?;
    let messages = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"callers","arguments":{"target":"leaf","limit":10}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"callees","arguments":{"target":"mid","limit":10}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"impact","arguments":{"target":"leaf","depth":3,"limit":10}}}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"explore","arguments":{"query":"how does top reach leaf","max_lines":120,"depth":1}}}"#,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"show","arguments":{"path":"sample.rs","symbol":"missing_fn"}}}"#,
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"outline","arguments":{"path":"nonexistent.rs"}}}"#,
        r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"outline","arguments":{"path":"../etc/passwd"}}}"#,
    ];
    for message in messages {
        writeln!(stdin, "{message}")?;
        stdin.flush()?;
    }
    drop(stdin);
    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "server failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    let responses: Vec<serde_json::Value> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect();
    let by_id = |id: u64| -> Result<&serde_json::Value, Box<dyn std::error::Error>> {
        responses
            .iter()
            .find(|v| v["id"] == id)
            .ok_or_else(|| format!("missing response id={id}").into())
    };

    let init_text = by_id(1)?.to_string();
    assert!(
        init_text.contains("Start with `explore`"),
        "initialize response missing server instructions: {init_text}"
    );

    let list_text = by_id(2)?.to_string();
    for tool_name in ["callers", "callees", "impact", "explore"] {
        assert!(
            list_text.contains(&format!("\"name\":\"{tool_name}\"")),
            "tools/list missing {tool_name}: {list_text}"
        );
    }
    assert!(
        list_text.contains("PRIMARY TOOL"),
        "tools/list missing PRIMARY TOOL guidance: {list_text}"
    );

    let parse_payload = |id: u64| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let resp = by_id(id)?;
        assert_ne!(
            resp["result"]["isError"].as_bool(),
            Some(true),
            "expected non-error response for id={id}: {resp}"
        );
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .ok_or("missing text content")?;
        Ok(serde_json::from_str(text)?)
    };

    let callers = parse_payload(3)?;
    assert_eq!(callers["callers"][0]["symbol"], "mid");

    let callees = parse_payload(4)?;
    assert_eq!(callees["callees"][0]["symbol"], "leaf");

    let impact = parse_payload(5)?;
    assert_eq!(impact["affected"].as_array().map(Vec::len), Some(2));

    let explore = parse_payload(6)?;
    assert!(
        explore["files"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "explore returned no files: {explore}"
    );

    // Recoverable symbol miss returns success-shaped guidance with available_symbols.
    let missing_sym = parse_payload(7)?;
    assert_eq!(missing_sym["ok"], false);
    assert_eq!(missing_sym["reason"], "symbol_not_found");
    assert!(
        missing_sym["available_symbols"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|v| v == "leaf")),
        "missing available_symbols: {missing_sym}"
    );

    // Recoverable file miss returns success-shaped guidance.
    let missing_file = parse_payload(8)?;
    assert_eq!(missing_file["ok"], false);
    assert_eq!(missing_file["reason"], "file_not_found");

    // Path traversal remains a hard MCP error (isError: true).
    let traversal = by_id(9)?;
    assert_eq!(
        traversal["result"]["isError"].as_bool(),
        Some(true),
        "path traversal must stay isError=true: {traversal}"
    );

    let _ = std::fs::remove_dir_all(directory);
    Ok(())
}
