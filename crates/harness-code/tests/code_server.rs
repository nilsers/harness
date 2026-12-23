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
