#![forbid(unsafe_code)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{json, Value};

struct MockLlm {
    requests: Arc<Mutex<Vec<Value>>>,
    calls: Arc<AtomicUsize>,
    addr: std::net::SocketAddr,
    shutdown: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

fn tool_call_response(id: &str, name: &str, arguments: Value) -> Value {
    json!({
        "id": format!("chatcmpl-{id}"),
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {"name": name, "arguments": arguments.to_string()},
                }],
            },
            "finish_reason": "tool_calls",
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 10, "total_tokens": 20},
    })
}

fn text_response(text: &str) -> Value {
    json!({
        "id": "chatcmpl-text",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 10, "total_tokens": 20},
    })
}

impl MockLlm {
    fn start() -> Result<Self, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let handle = {
            let requests = Arc::clone(&requests);
            let calls = Arc::clone(&calls);
            let shutdown = Arc::clone(&shutdown);
            thread::spawn(move || {
                listener.set_nonblocking(true).ok();
                // Each connection gets its own thread: the client may open
                // a second connection while one is still being served.
                while !shutdown.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let requests = Arc::clone(&requests);
                            let calls = Arc::clone(&calls);
                            thread::spawn(move || handle_connection(stream, requests, calls));
                        }
                        Err(_) => thread::sleep(std::time::Duration::from_millis(5)),
                    }
                }
            })
        };
        Ok(Self {
            requests,
            calls,
            addr,
            shutdown,
            handle: Some(handle),
        })
    }

    fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }
}

fn handle_connection(
    mut stream: std::net::TcpStream,
    requests: Arc<Mutex<Vec<Value>>>,
    calls: Arc<AtomicUsize>,
) {
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .ok();
    while serve_one(&mut stream, &requests, &calls) {}
}

fn serve_one(
    stream: &mut std::net::TcpStream,
    requests: &Arc<Mutex<Vec<Value>>>,
    calls: &Arc<AtomicUsize>,
) -> bool {
    // Read exactly Content-Length bytes of body. Breaking on the header
    // separator alone drops a body that arrived in the same segment.
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut content_length = 0usize;
    while content_length == 0 || buf.len() < body_start(&buf) + content_length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if content_length == 0 {
                    if let Some(len) = parse_content_length(&buf) {
                        content_length = len;
                    }
                }
            }
        }
    }
    if buf.windows(4).all(|w| w != b"\r\n\r\n") {
        return false;
    }
    let start = body_start(&buf);
    let body: Value = serde_json::from_slice(&buf[start..]).unwrap_or_else(|_| json!({}));
    if let Ok(mut guard) = requests.lock() {
        guard.push(body.clone());
    }
    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
    // Summarizer calls carry no tools.
    let resp = if body.get("tools").is_none() {
        text_response("Checkpoint: earlier steps summarized.")
    } else {
        match n {
            1 => tool_call_response(
                "e2e-1",
                "bash",
                json!({"command": "printf 'hello\\n' > greeting.txt"}),
            ),
            2 => tool_call_response("e2e-2", "bash", json!({"command": "cat greeting.txt"})),
            _ => text_response("[!SUMMARY] Wrote greeting.txt and verified its contents."),
        }
    };
    let Ok(payload) = serde_json::to_string(&resp) else {
        return false;
    };
    // Keep-alive, not Connection: close: reqwest pools connections, and
    // racing a pooled-but-closed socket surfaces as an intermittent
    // "HTTP request failed" on the next call.
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
        payload.len(),
        payload
    );
    true
}

fn body_start(buf: &[u8]) -> usize {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(0)
}

fn parse_content_length(buf: &[u8]) -> Option<usize> {
    let headers = std::str::from_utf8(&buf[..body_start(buf)]).ok()?;
    headers.lines().find_map(|line| {
        let lower = line.to_ascii_lowercase();
        lower
            .strip_prefix("content-length:")
            .and_then(|v| v.trim().parse().ok())
    })
}

impl Drop for MockLlm {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn unique_dir(tag: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!(
        "harness-e2e-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[test]
fn headless_goal_runs_bash_tools_and_completes() -> Result<(), Box<dyn std::error::Error>> {
    let workdir = unique_dir("goal")?;
    let home = unique_dir("home")?;
    let mock = MockLlm::start()?;

    let output = Command::new(env!("CARGO_BIN_EXE_harness"))
        .args([
            "--goal",
            "Create greeting.txt containing hello and verify it",
            "--json",
            "--yolo",
            "--no-stream",
            "--workdir",
            workdir.to_str().ok_or("workdir is not valid UTF-8")?,
            "--base-url",
            &mock.base_url(),
            "--model",
            "mock-model",
            "--api-key",
            "mock-key",
            "--no-tasks",
            "--max-goal-iterations",
            "10",
            "--timeout",
            "30",
        ])
        .env("HOME", &home)
        .env_remove("OPENAI_BASE_URL")
        .env_remove("OPENAI_MODEL")
        .env_remove("OPENAI_API_KEY")
        .env_remove("HARNESS_YOLO")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "headless goal failed: status={} stdout={stdout} stderr={stderr}",
        output.status
    );

    let events: Vec<Value> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let types: Vec<&str> = events.iter().filter_map(|e| e["type"].as_str()).collect();
    assert!(
        types.contains(&"goal_started"),
        "no goal_started: {types:?}"
    );
    assert!(
        types.contains(&"executing"),
        "no executing events: {types:?}"
    );
    let completed = events
        .iter()
        .find(|e| e["type"] == "goal_completed")
        .ok_or("goal_completed event")?;
    assert!(
        completed["summary"]
            .as_str()
            .unwrap_or("")
            .contains("greeting.txt"),
        "unexpected summary: {completed}"
    );
    assert!(
        !types.contains(&"goal_blocked"),
        "unexpected goal_blocked: {types:?}"
    );

    assert_eq!(
        std::fs::read_to_string(workdir.join("greeting.txt"))?,
        "hello\n"
    );
    // The mock must have seen at least the two tool-call requests and the
    // final text request; the harness must not have looped.
    assert!(mock.calls.load(Ordering::SeqCst) >= 3);
    assert!(mock.calls.load(Ordering::SeqCst) <= 5);
    let all_mock_model = mock
        .requests
        .lock()
        .map(|guard| guard.iter().all(|r| r["model"] == "mock-model"))
        .unwrap_or(false);
    assert!(all_mock_model, "requests must use the requested model");

    let _ = std::fs::remove_dir_all(&workdir);
    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}

#[test]
fn headless_goal_without_api_key_exits_before_running() -> Result<(), Box<dyn std::error::Error>> {
    let workdir = unique_dir("nokey")?;
    let home = unique_dir("home")?;
    let output = Command::new(env!("CARGO_BIN_EXE_harness"))
        .args([
            "--goal",
            "anything",
            "--json",
            "--yolo",
            "--no-stream",
            "--workdir",
            workdir.to_str().ok_or("workdir is not valid UTF-8")?,
            "--base-url",
            "https://api.openai.com/v1",
            "--model",
            "mock-model",
        ])
        .env("HOME", &home)
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .env_remove("OPENAI_MODEL")
        // The binary loads ./.env at startup; run from an empty cwd so a
        // developer's real key cannot mask the missing-key path.
        .current_dir(&workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Missing API key"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::remove_dir_all(&workdir);
    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}

fn run_with_invalid_expectations(
    goal: bool,
    pack: Option<&str>,
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    let workdir = unique_dir(if goal {
        "invalid-pack-goal"
    } else {
        "invalid-pack-tui"
    })?;
    let home = unique_dir("invalid-pack-home")?;
    let pack_path = workdir.join("expectations.json");
    if let Some(contents) = pack {
        std::fs::write(&pack_path, contents)?;
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
    if goal {
        command.args(["--goal", "anything", "--json"]);
    }
    let output = command
        .args([
            "--expectations",
            pack_path.to_str().ok_or("pack path is not valid UTF-8")?,
            "--workdir",
            workdir.to_str().ok_or("workdir is not valid UTF-8")?,
            "--base-url",
            "http://127.0.0.1:9/v1",
            "--model",
            "mock-model",
            "--api-key",
            "mock-key",
        ])
        .env("HOME", &home)
        .current_dir(&workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    let _ = std::fs::remove_dir_all(&workdir);
    let _ = std::fs::remove_dir_all(&home);
    Ok(output)
}

#[test]
fn invalid_expectations_fail_before_interactive_or_goal_startup(
) -> Result<(), Box<dyn std::error::Error>> {
    for goal in [false, true] {
        for pack in [
            Some("{not json"),
            Some(
                r#"{"version":1,"expectations":[{"id":"duplicate","trigger":{"tool":"bash","argument_contains":"edit","result":"any"},"require":{"tool":"bash","argument_contains":"test","result":"any"},"reminder":"r","max_reminders":1},{"id":"duplicate","trigger":{"tool":"bash","argument_contains":"edit","result":"any"},"require":{"tool":"bash","argument_contains":"test","result":"any"},"reminder":"r","max_reminders":1}]}"#,
            ),
            None,
        ] {
            let output = run_with_invalid_expectations(goal, pack)?;
            assert!(!output.status.success(), "goal={goal} pack={pack:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("expectations"),
                "goal={goal} stderr={stderr}"
            );
            assert!(
                !stderr.contains("provider request failed"),
                "goal={goal} stderr={stderr}"
            );
            assert!(
                !stderr.contains("Missing API key"),
                "goal={goal} stderr={stderr}"
            );
        }
    }
    Ok(())
}
