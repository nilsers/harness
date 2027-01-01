#![forbid(unsafe_code)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{json, Value};

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

struct MockLlm {
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    chat_calls: Arc<AtomicUsize>,
    model_calls: Arc<AtomicUsize>,
    models_response: Arc<Mutex<Value>>,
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
        let chat_calls = Arc::new(AtomicUsize::new(0));
        let model_calls = Arc::new(AtomicUsize::new(0));
        let models_response = Arc::new(Mutex::new(json!({
            "data": [{"id": "z-model"}, {"id": "a-model"}]
        })));
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let handle = {
            let requests = Arc::clone(&requests);
            let chat_calls = Arc::clone(&chat_calls);
            let model_calls = Arc::clone(&model_calls);
            let models_response = Arc::clone(&models_response);
            let shutdown = Arc::clone(&shutdown);
            thread::spawn(move || {
                listener.set_nonblocking(true).ok();
                // Each connection gets its own thread: the client may open
                // a second connection while one is still being served.
                while !shutdown.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let requests = Arc::clone(&requests);
                            let chat_calls = Arc::clone(&chat_calls);
                            let model_calls = Arc::clone(&model_calls);
                            let models_response = Arc::clone(&models_response);
                            thread::spawn(move || {
                                handle_connection(
                                    stream,
                                    requests,
                                    chat_calls,
                                    model_calls,
                                    models_response,
                                )
                            });
                        }
                        Err(_) => thread::sleep(std::time::Duration::from_millis(5)),
                    }
                }
            })
        };
        Ok(Self {
            requests,
            chat_calls,
            model_calls,
            models_response,
            addr,
            shutdown,
            handle: Some(handle),
        })
    }

    fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    fn set_models_response(&self, response: Value) {
        *self
            .models_response
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = response;
    }
}

fn handle_connection(
    mut stream: std::net::TcpStream,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    chat_calls: Arc<AtomicUsize>,
    model_calls: Arc<AtomicUsize>,
    models_response: Arc<Mutex<Value>>,
) {
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .ok();
    while serve_one(
        &mut stream,
        &requests,
        &chat_calls,
        &model_calls,
        &models_response,
    ) {}
}

fn serve_one(
    stream: &mut std::net::TcpStream,
    requests: &Arc<Mutex<Vec<RecordedRequest>>>,
    chat_calls: &Arc<AtomicUsize>,
    model_calls: &Arc<AtomicUsize>,
    models_response: &Arc<Mutex<Value>>,
) -> bool {
    // Read exactly Content-Length bytes of body. Breaking on the header
    // separator alone drops a body that arrived in the same segment.
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n")
        || buf.len() < body_start(&buf) + parse_content_length(&buf).unwrap_or(0)
    {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    if buf.windows(4).all(|w| w != b"\r\n\r\n") {
        return false;
    }
    let start = body_start(&buf);
    let content_length = parse_content_length(&buf).unwrap_or(0);
    let head = std::str::from_utf8(&buf[..start]).unwrap_or("");
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next().unwrap_or("").split_whitespace();
    let method = request_line.next().unwrap_or("").to_string();
    let path = request_line.next().unwrap_or("").to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.to_ascii_lowercase(), value.trim().to_string()))
        })
        .collect();
    let body: Value =
        serde_json::from_slice(&buf[start..start + content_length]).unwrap_or_else(|_| json!({}));
    let is_models = method == "GET" && path.split('?').next() == Some("/v1/models");
    let is_chat = method == "POST" && path.split('?').next() == Some("/v1/chat/completions");
    if let Ok(mut guard) = requests.lock() {
        guard.push(RecordedRequest {
            method,
            path,
            headers,
            body: body.clone(),
        });
    }
    if is_models {
        model_calls.fetch_add(1, Ordering::SeqCst);
        let response = models_response
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_| json!({"data": []}));
        return write_json_response(stream, "200 OK", &response);
    }
    if !is_chat {
        return write_json_response(stream, "404 Not Found", &json!({"error": "not found"}));
    }
    let n = chat_calls.fetch_add(1, Ordering::SeqCst) + 1;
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
    write_json_response(stream, "200 OK", &resp)
}

fn write_json_response(stream: &mut std::net::TcpStream, status: &str, resp: &Value) -> bool {
    let Ok(payload) = serde_json::to_string(resp) else {
        return false;
    };
    // Keep-alive, not Connection: close: reqwest pools connections, and
    // racing a pooled-but-closed socket surfaces as an intermittent
    // "HTTP request failed" on the next call.
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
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

fn clear_provider_env(command: &mut Command) {
    for name in [
        "OPENAI_MODEL",
        "OPENAI_BASE_URL",
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
    ] {
        command.env_remove(name);
    }
}

fn openrouter_command(workdir: &Path, home: &Path, mock: &MockLlm) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
    let base_url = mock.base_url();
    command.args([
        "--openrouter",
        "--base-url",
        &base_url,
        "--goal",
        "Create greeting.txt containing hello and verify it",
        "--json",
        "--yolo",
        "--no-stream",
    ]);
    command.arg("--workdir").arg(workdir);
    command
        .args([
            "--no-tasks",
            "--max-goal-iterations",
            "10",
            "--timeout",
            "30",
        ])
        .env("HOME", home)
        .env_remove("HARNESS_YOLO")
        .current_dir(workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    clear_provider_env(&mut command);
    command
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
    assert!(mock.chat_calls.load(Ordering::SeqCst) >= 3);
    assert!(mock.chat_calls.load(Ordering::SeqCst) <= 5);
    let all_mock_model = mock
        .requests
        .lock()
        .map(|guard| guard.iter().all(|r| r.body["model"] == "mock-model"))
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

#[test]
fn openrouter_discovers_first_sorted_model_and_uses_environment_key(
) -> Result<(), Box<dyn std::error::Error>> {
    let workdir = unique_dir("openrouter-discovery")?;
    let home = unique_dir("openrouter-discovery-home")?;
    let mock = MockLlm::start()?;
    let output = openrouter_command(&workdir, &home, &mock)
        .env("OPENROUTER_API_KEY", "or-test-key")
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "OpenRouter discovery failed: status={} stdout={stdout} stderr={stderr}",
        output.status
    );
    assert_eq!(mock.model_calls.load(Ordering::SeqCst), 1);
    assert!(mock.chat_calls.load(Ordering::SeqCst) >= 1);
    let requests = mock
        .requests
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let model_request = requests
        .iter()
        .find(|request| request.method == "GET" && request.path == "/v1/models")
        .ok_or("missing GET /v1/models request")?;
    assert_eq!(
        model_request.header("authorization"),
        Some("Bearer or-test-key")
    );
    let chat_requests: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "POST" && request.path == "/v1/chat/completions")
        .collect();
    assert!(!chat_requests.is_empty());
    for request in chat_requests {
        assert_eq!(request.body["model"], "a-model");
        assert_eq!(request.header("authorization"), Some("Bearer or-test-key"));
    }
    drop(requests);
    let _ = std::fs::remove_dir_all(&workdir);
    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}

#[test]
fn openrouter_local_mock_still_requires_a_key_before_any_http(
) -> Result<(), Box<dyn std::error::Error>> {
    let workdir = unique_dir("openrouter-no-key")?;
    let home = unique_dir("openrouter-no-key-home")?;
    let mock = MockLlm::start()?;
    let output = openrouter_command(&workdir, &home, &mock).output()?;
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Missing API key"), "stderr={stderr}");
    assert!(
        stderr.contains("harness login openrouter"),
        "stderr={stderr}"
    );
    assert_eq!(mock.model_calls.load(Ordering::SeqCst), 0);
    assert_eq!(mock.chat_calls.load(Ordering::SeqCst), 0);
    assert!(mock
        .requests
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .is_empty());
    let _ = std::fs::remove_dir_all(&workdir);
    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}

#[test]
fn openrouter_empty_model_discovery_never_sends_chat() -> Result<(), Box<dyn std::error::Error>> {
    let workdir = unique_dir("openrouter-empty-models")?;
    let home = unique_dir("openrouter-empty-models-home")?;
    let mock = MockLlm::start()?;
    mock.set_models_response(json!({"data": []}));
    let output = openrouter_command(&workdir, &home, &mock)
        .env("OPENROUTER_API_KEY", "or-test-key")
        .output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("empty model list"), "stderr={stderr}");
    assert_eq!(mock.model_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock.chat_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        mock.requests
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .len(),
        1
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

#[test]
fn provider_profile_from_file_uses_base_url_model_and_api_key_env(
) -> Result<(), Box<dyn std::error::Error>> {
    let workdir = unique_dir("provider-profile")?;
    let home = unique_dir("provider-profile-home")?;
    let mock = MockLlm::start()?;
    let harness_dir = home.join(".harness");
    std::fs::create_dir_all(&harness_dir)?;
    std::fs::write(
        harness_dir.join("providers.json"),
        serde_json::to_string_pretty(&json!({
            "providers": {
                "custom-local": {
                    "base_url": mock.base_url(),
                    "model": "custom-local-model",
                    "api_key_env": "CUSTOM_PROVIDER_KEY"
                }
            }
        }))?,
    )?;

    let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
    clear_provider_env(&mut command);
    let output = command
        .args([
            "--provider",
            "custom-local",
            "--goal",
            "Create greeting.txt containing hello and verify it",
            "--json",
            "--yolo",
            "--no-stream",
            "--no-tasks",
            "--max-goal-iterations",
            "10",
            "--timeout",
            "30",
        ])
        .arg("--workdir")
        .arg(&workdir)
        .env("HOME", &home)
        .env("CUSTOM_PROVIDER_KEY", "custom-secret")
        .env_remove("HARNESS_YOLO")
        .current_dir(&workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "provider profile run failed: status={} stdout={stdout} stderr={stderr}",
        output.status
    );
    let requests = mock
        .requests
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let chat_requests: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "POST" && request.path == "/v1/chat/completions")
        .collect();
    assert!(!chat_requests.is_empty());
    for request in chat_requests {
        assert_eq!(request.body["model"], "custom-local-model");
        assert_eq!(
            request.header("authorization"),
            Some("Bearer custom-secret")
        );
    }
    drop(requests);
    let _ = std::fs::remove_dir_all(&workdir);
    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}

#[test]
fn provider_default_and_per_endpoint_model_memory_do_not_leak(
) -> Result<(), Box<dyn std::error::Error>> {
    let workdir = unique_dir("provider-default")?;
    let home = unique_dir("provider-default-home")?;
    let mock = MockLlm::start()?;
    let harness_dir = home.join(".harness");
    std::fs::create_dir_all(&harness_dir)?;
    std::fs::write(
        harness_dir.join("providers.json"),
        serde_json::to_string_pretty(&json!({
            "default": "local-mock",
            "providers": {
                "local-mock": {
                    "base_url": mock.base_url()
                }
            }
        }))?,
    )?;
    std::fs::write(
        harness_dir.join("prefs.json"),
        serde_json::to_string_pretty(&json!({
            "model": "anthropic/claude-sonnet-4",
            "models_by_base_url": {
                mock.base_url(): "local-remembered"
            }
        }))?,
    )?;

    let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
    clear_provider_env(&mut command);
    let output = command
        .args([
            "--goal",
            "Create greeting.txt containing hello and verify it",
            "--json",
            "--yolo",
            "--no-stream",
            "--no-tasks",
            "--max-goal-iterations",
            "10",
            "--timeout",
            "30",
        ])
        .arg("--workdir")
        .arg(&workdir)
        .env("HOME", &home)
        .env("OPENAI_API_KEY", "sk-should-not-leak-to-local")
        .env_remove("HARNESS_YOLO")
        .current_dir(&workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "default provider run failed: status={} stdout={stdout} stderr={stderr}",
        output.status
    );
    let requests = mock
        .requests
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let chat_requests: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "POST" && request.path == "/v1/chat/completions")
        .collect();
    assert!(!chat_requests.is_empty());
    for request in chat_requests {
        assert_eq!(request.body["model"], "local-remembered");
        assert_eq!(request.header("authorization"), None);
    }
    drop(requests);
    let _ = std::fs::remove_dir_all(&workdir);
    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}

#[test]
fn providers_subcommand_init_list_and_unknown_provider_error(
) -> Result<(), Box<dyn std::error::Error>> {
    let home = unique_dir("providers-cli-home")?;

    let init = Command::new(env!("CARGO_BIN_EXE_harness"))
        .args(["providers", "init"])
        .env("HOME", &home)
        .output()?;
    assert!(
        init.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    assert!(home.join(".harness/providers.json").exists());

    let list = Command::new(env!("CARGO_BIN_EXE_harness"))
        .args(["providers", "list"])
        .env("HOME", &home)
        .output()?;
    assert!(list.status.success());
    let list_stdout = String::from_utf8_lossy(&list.stdout);
    assert!(list_stdout.contains("openrouter"), "stdout={list_stdout}");
    assert!(list_stdout.contains("ollama"), "stdout={list_stdout}");
    assert!(list_stdout.contains("[user]"), "stdout={list_stdout}");

    let unknown = Command::new(env!("CARGO_BIN_EXE_harness"))
        .args(["--provider", "nonexistent"])
        .env("HOME", &home)
        .output()?;
    assert_eq!(unknown.status.code(), Some(2));
    let unknown_stderr = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        unknown_stderr.contains("unknown provider 'nonexistent'"),
        "stderr={unknown_stderr}"
    );
    assert!(
        unknown_stderr.contains("openrouter"),
        "stderr={unknown_stderr}"
    );

    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}
