use super::*;
use serde_json::{json, Value};
use std::io::{Read as StdRead, Write as StdWrite};
use std::net::TcpListener as StdTcpListener;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use tokio::io::{AsyncReadExt as TokioRead, AsyncWriteExt as TokioWrite};
use tokio::task::JoinHandle;

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

type TestResult<T = ()> = Result<T>;

fn required<T>(value: Option<T>, message: &'static str) -> Result<T> {
    value.ok_or_else(|| anyhow!(message))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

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

struct MockAuthServer {
    addr: std::net::SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    shutdown: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockAuthServer {
    fn start(status: u16, response_body: &'static str) -> TestResult<Self> {
        Self::start_with_headers(status, response_body, String::new())
    }

    fn start_with_headers(
        status: u16,
        response_body: &'static str,
        extra_headers: String,
    ) -> TestResult<Self> {
        let listener = StdTcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_requests = Arc::clone(&requests);
        let thread_shutdown = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            if listener.set_nonblocking(true).is_err() {
                return;
            }
            while !thread_shutdown.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .is_err()
                        {
                            continue;
                        }
                        let Some(request) = read_recorded_request(&mut stream) else {
                            continue;
                        };
                        lock(&thread_requests).push(request);
                        let reason = match status {
                            200 => "OK",
                            302 => "Found",
                            400 => "Bad Request",
                            401 => "Unauthorized",
                            500 => "Internal Server Error",
                            _ => "Status",
                        };
                        let response = format!(
                            "HTTP/1.1 {status} {reason}\r\n{extra_headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                            response_body.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            addr,
            requests,
            shutdown,
            handle: Some(handle),
        })
    }

    fn endpoints(&self) -> Endpoints {
        let base = format!("http://{}/api/v1", self.addr);
        Endpoints {
            authorize_url: AUTHORIZE_URL.to_string(),
            exchange_url: format!("{base}/auth/keys"),
            validation_url: format!("{base}/auth/key"),
        }
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        lock(&self.requests).clone()
    }
}

impl Drop for MockAuthServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn request_content_length(buf: &[u8], start: usize) -> usize {
    std::str::from_utf8(&buf[..start])
        .ok()
        .and_then(|head| {
            head.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().ok())?
            })
        })
        .unwrap_or(0)
}

fn read_recorded_request(stream: &mut std::net::TcpStream) -> Option<RecordedRequest> {
    let mut buf = Vec::new();
    loop {
        if let Some(start) = header_end(&buf) {
            let content_length = request_content_length(&buf, start);
            if buf.len() >= start + content_length {
                let head = std::str::from_utf8(&buf[..start]).ok()?;
                let mut lines = head.split("\r\n");
                let mut request_line = lines.next()?.split_whitespace();
                let method = request_line.next()?.to_string();
                let path = request_line.next()?.to_string();
                let headers = lines
                    .filter_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        Some((name.to_ascii_lowercase(), value.trim().to_string()))
                    })
                    .collect();
                let body = serde_json::from_slice(&buf[start..start + content_length])
                    .unwrap_or_else(|_| json!({}));
                return Some(RecordedRequest {
                    method,
                    path,
                    headers,
                    body,
                });
            }
        }
        if buf.len() > 1024 * 1024 {
            return None;
        }
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(count) => buf.extend_from_slice(&chunk[..count]),
        }
    }
}

fn temp_dir(tag: &str) -> TestResult<PathBuf> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "harness-openrouter-{tag}-{}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

async fn run_manual(
    server: &MockAuthServer,
    store: &OpenRouterCredentialStore,
    input: &str,
) -> TestResult {
    let endpoints = server.endpoints();
    let (paste_tx, paste_rx) = mpsc::unbounded_channel();
    paste_tx
        .send(input.to_string())
        .map_err(|_| anyhow!("manual input channel closed"))?;
    login_with_endpoints_and_port(
        &endpoints,
        store,
        true,
        Duration::from_secs(5),
        0,
        paste_rx,
        None,
    )
    .await
}

fn authorize_url_from_progress(message: &str) -> TestResult<Url> {
    let authorize = required(
        message
            .lines()
            .find(|line| line.starts_with("http://") || line.starts_with("https://")),
        "missing authorize URL in progress output",
    )?;
    Ok(Url::parse(authorize)?)
}

fn query_value(url: &Url, name: &str) -> TestResult<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
        .ok_or_else(|| anyhow!("missing query parameter {name}"))
}

fn callback_url_from_progress(message: &str) -> TestResult<Url> {
    let authorize = authorize_url_from_progress(message)?;
    Ok(Url::parse(&query_value(&authorize, "callback_url")?)?)
}

async fn next_progress(receiver: &mut mpsc::UnboundedReceiver<String>) -> TestResult<String> {
    let message = tokio::time::timeout(Duration::from_secs(2), receiver.recv()).await?;
    required(message, "progress channel closed")
}

async fn await_flow(flow: JoinHandle<Result<()>>) -> TestResult {
    let result = tokio::time::timeout(Duration::from_secs(5), flow).await??;
    result
}

async fn await_flow_error(flow: JoinHandle<Result<()>>) -> TestResult<anyhow::Error> {
    let result = tokio::time::timeout(Duration::from_secs(5), flow).await??;
    match result {
        Ok(()) => Err(anyhow!("expected OpenRouter login to fail")),
        Err(err) => Ok(err),
    }
}

async fn send_callback(callback: &Url, target: &str) -> TestResult<String> {
    let port = required(callback.port(), "missing callback port")?;
    let mut stream = TcpStream::connect(("localhost", port)).await?;
    let request = format!("GET {target} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    Ok(String::from_utf8_lossy(&response).into_owned())
}

#[test]
fn authorize_url_has_exact_pkce_query() -> TestResult {
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let url = build_authorize_url(
        &Endpoints::production(),
        "http://localhost:54549/callback",
        verifier,
    )?;
    let parsed = Url::parse(&url)?;
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    assert_eq!(parsed.path(), "/auth");
    assert_eq!(pairs.len(), 3);
    assert_eq!(
        query_value(&parsed, "callback_url")?,
        "http://localhost:54549/callback"
    );
    assert_eq!(
        query_value(&parsed, "code_challenge")?,
        harness_agent::crypto::pkce_s256_challenge(verifier)
    );
    assert_eq!(query_value(&parsed, "code_challenge_method")?, "S256");
    assert!(!pairs.iter().any(|(name, _)| name == "state"));
    Ok(())
}

#[test]
fn code_input_accepts_raw_urls_and_queries() -> TestResult {
    for input in [
        "auth-code-123",
        "https://openrouter.ai/callback?code=auth-code-123",
        "/callback?code=auth-code-123",
        "/callback?code=auth-code-123&next=https://openrouter.ai",
        "?code=auth-code-123",
        "code=auth-code-123",
        "code=auth-code-123&next=https://openrouter.ai",
    ] {
        let code = required(parse_code_input(input), "missing parser result")??;
        assert_eq!(code, "auth-code-123", "input={input}");
    }
    assert!(parse_code_input("  ").is_none());
    assert!(parse_code_input("/callback?unrelated=value").is_none());
    assert!(required(
        parse_code_input("/callback?error=access_denied"),
        "missing parser result"
    )?
    .is_err());
    assert!(required(
        parse_code_input("/callback?error_description=denied"),
        "missing parser result"
    )?
    .is_err());
    for input in [
        "http://localhost:bad/callback?code=auth-code-123",
        "https://",
        "ftp://localhost/callback?code=auth-code-123",
        "//localhost/callback?code=auth-code-123",
    ] {
        assert!(parse_code_input(input).is_none(), "input={input}");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn credential_permission_errors_are_reported() -> TestResult {
    let dir = temp_dir("permission-error")?;
    let missing = dir.join("missing");
    assert!(set_dir_mode_0700(&missing).is_err());
    let _ = fs::remove_dir_all(dir);
    Ok(())
}

#[test]
fn key_resolver_honors_precedence_and_blank_values() {
    assert_eq!(
        resolve_openrouter_api_key(
            Some(" explicit "),
            Some("openrouter-env"),
            Some("stored"),
            Some("openai-env")
        )
        .as_deref(),
        Some("explicit")
    );
    assert_eq!(
        resolve_openrouter_api_key(None, Some(" openrouter-env "), Some("stored"), None).as_deref(),
        Some("openrouter-env")
    );
    assert_eq!(
        resolve_openrouter_api_key(None, Some(" "), Some(" stored "), Some("openai-env"))
            .as_deref(),
        Some("stored")
    );
    assert_eq!(
        resolve_openrouter_api_key(None, None, Some(""), Some(" openai-env ")).as_deref(),
        Some("openai-env")
    );
    assert_eq!(
        resolve_openrouter_api_key(Some(""), Some(" "), Some(""), Some("\t")),
        None
    );
}

#[tokio::test]
async fn manual_code_exchanges_exact_payload_and_saves_private_key() -> TestResult {
    let _guard = TEST_LOCK.lock().await;
    let server = MockAuthServer::start(200, "{\"key\":\"sk-or-v1-minted\"}")?;
    let dir = temp_dir("manual-code")?;
    let path = dir.join("credentials/openrouter.key");
    let store = OpenRouterCredentialStore::with_path(path.clone());
    let endpoints = server.endpoints();
    let (paste_tx, paste_rx) = mpsc::unbounded_channel();
    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
    let flow = tokio::spawn(async move {
        login_with_endpoints_and_port(
            &endpoints,
            &store,
            true,
            Duration::from_secs(5),
            0,
            paste_rx,
            Some(progress_tx),
        )
        .await
    });

    let progress = next_progress(&mut progress_rx).await?;
    let authorize = authorize_url_from_progress(&progress)?;
    let challenge = query_value(&authorize, "code_challenge")?;
    paste_tx
        .send("auth-code-123".to_string())
        .map_err(|_| anyhow!("manual input channel closed"))?;
    await_flow(flow).await?;

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let request = required(requests.first(), "missing exchange request")?;
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/api/v1/auth/keys");
    assert_eq!(request.header("authorization"), None);
    let object = required(request.body.as_object(), "exchange body is not an object")?;
    assert_eq!(object.len(), 3);
    assert_eq!(request.body["code"], "auth-code-123");
    assert_eq!(request.body["code_challenge_method"], "S256");
    let verifier = required(
        request.body["code_verifier"].as_str(),
        "missing code verifier",
    )?;
    assert_eq!(
        harness_agent::crypto::pkce_s256_challenge(verifier),
        challenge
    );
    assert_eq!(
        OpenRouterCredentialStore::with_path(path.clone())
            .load()?
            .as_deref(),
        Some("sk-or-v1-minted")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let parent = required(path.parent(), "missing credential parent")?;
        assert_eq!(fs::metadata(parent)?.permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    }
    assert!(!progress.contains("sk-or-v1-minted"));
    assert!(!progress.contains(verifier));
    let _ = fs::remove_dir_all(dir);
    Ok(())
}

#[tokio::test]
async fn existing_key_uses_validation_get_and_bearer_auth() -> TestResult {
    let _guard = TEST_LOCK.lock().await;
    let server = MockAuthServer::start(200, "{}")?;
    let dir = temp_dir("existing-key")?;
    let path = dir.join("credentials/openrouter.key");
    let store = OpenRouterCredentialStore::with_path(path.clone());
    run_manual(&server, &store, "sk-or-v1-pasted").await?;
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let request = required(requests.first(), "missing validation request")?;
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/api/v1/auth/key");
    assert_eq!(
        request.header("authorization"),
        Some("Bearer sk-or-v1-pasted")
    );
    assert_eq!(
        OpenRouterCredentialStore::with_path(path)
            .load()?
            .as_deref(),
        Some("sk-or-v1-pasted")
    );
    let _ = fs::remove_dir_all(dir);
    Ok(())
}

#[tokio::test]
async fn failed_validation_and_exchange_preserve_previous_key_and_redact_errors() -> TestResult {
    let _guard = TEST_LOCK.lock().await;
    for (status, input, expected_operation) in [
        (401, "sk-or-v1-new", "key validation"),
        (500, "auth-code-123", "code exchange"),
    ] {
        let server = MockAuthServer::start(status, "upstream-secret-body")?;
        let dir = temp_dir("failed-login")?;
        let path = dir.join("credentials/openrouter.key");
        let store = OpenRouterCredentialStore::with_path(path.clone());
        store.save("sk-or-v1-old")?;
        let error = match run_manual(&server, &store, input).await {
            Ok(()) => return Err(anyhow!("expected OpenRouter login to fail")),
            Err(err) => err,
        };
        let message = format!("{error:#}");
        assert!(message.contains(expected_operation), "{message}");
        assert!(message.contains(&status.to_string()), "{message}");
        assert!(!message.contains(input), "{message}");
        assert!(!message.contains("sk-or-v1-old"), "{message}");
        assert!(!message.contains("upstream-secret-body"), "{message}");
        assert_eq!(
            OpenRouterCredentialStore::with_path(path)
                .load()?
                .as_deref(),
            Some("sk-or-v1-old")
        );
        let _ = fs::remove_dir_all(dir);
    }
    Ok(())
}

#[tokio::test]
async fn auth_redirects_are_rejected_without_forwarding_secrets() -> TestResult {
    let _guard = TEST_LOCK.lock().await;
    for (input, path, operation) in [
        ("auth-code-123", "/api/v1/auth/keys", "code exchange"),
        ("sk-or-v1-new", "/api/v1/auth/key", "key validation"),
    ] {
        let target = MockAuthServer::start(200, "{\"key\":\"sk-or-v1-redirected\"}")?;
        let location = format!("Location: http://{}{}\r\n", target.addr, path);
        let source = MockAuthServer::start_with_headers(302, "redirect", location)?;
        let dir = temp_dir("redirect")?;
        let path = dir.join("credentials/openrouter.key");
        let store = OpenRouterCredentialStore::with_path(path.clone());
        store.save("sk-or-v1-old")?;
        let error = match run_manual(&source, &store, input).await {
            Ok(()) => return Err(anyhow!("expected redirected login to fail")),
            Err(err) => err,
        };
        let message = format!("{error:#}");
        assert!(message.contains(operation), "{message}");
        assert!(message.contains("302"), "{message}");
        assert!(!message.contains(input), "{message}");
        assert!(target.requests().is_empty());
        assert_eq!(
            OpenRouterCredentialStore::with_path(path)
                .load()?
                .as_deref(),
            Some("sk-or-v1-old")
        );
        let _ = fs::remove_dir_all(dir);
    }
    Ok(())
}

#[tokio::test]
async fn callback_delivers_code_and_ignores_unrelated_paths() -> TestResult {
    let _guard = TEST_LOCK.lock().await;
    let server = MockAuthServer::start(200, "{\"key\":\"sk-or-v1-callback\"}")?;
    let dir = temp_dir("callback")?;
    let path = dir.join("credentials/openrouter.key");
    let store = OpenRouterCredentialStore::with_path(path.clone());
    let endpoints = server.endpoints();
    let (_paste_tx, paste_rx) = mpsc::unbounded_channel();
    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
    let flow = tokio::spawn(async move {
        login_with_endpoints_and_port(
            &endpoints,
            &store,
            true,
            Duration::from_secs(5),
            0,
            paste_rx,
            Some(progress_tx),
        )
        .await
    });
    let progress = next_progress(&mut progress_rx).await?;
    let callback = callback_url_from_progress(&progress)?;
    let unrelated = send_callback(&callback, "/favicon.ico").await?;
    assert!(unrelated.contains("404 Not Found"));
    assert!(server.requests().is_empty());
    let target = format!("{}?code=auth-code-123", callback.path());
    let response = send_callback(&callback, &target).await?;
    assert!(response.contains("200 OK"));
    await_flow(flow).await?;
    assert_eq!(server.requests().len(), 1);
    assert_eq!(
        OpenRouterCredentialStore::with_path(path)
            .load()?
            .as_deref(),
        Some("sk-or-v1-callback")
    );
    let _ = fs::remove_dir_all(dir);
    Ok(())
}

#[tokio::test]
async fn callback_error_fails_without_writing_a_key() -> TestResult {
    let _guard = TEST_LOCK.lock().await;
    let server = MockAuthServer::start(200, "{\"key\":\"sk-or-v1-should-not-save\"}")?;
    let dir = temp_dir("callback-error")?;
    let path = dir.join("credentials/openrouter.key");
    let store = OpenRouterCredentialStore::with_path(path.clone());
    let endpoints = server.endpoints();
    let (_paste_tx, paste_rx) = mpsc::unbounded_channel();
    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
    let flow = tokio::spawn(async move {
        login_with_endpoints_and_port(
            &endpoints,
            &store,
            true,
            Duration::from_secs(5),
            0,
            paste_rx,
            Some(progress_tx),
        )
        .await
    });
    let progress = next_progress(&mut progress_rx).await?;
    let callback = callback_url_from_progress(&progress)?;
    let target = format!(
        "{}?error=access_denied&error_description=private-description",
        callback.path()
    );
    let response = send_callback(&callback, &target).await?;
    assert!(response.contains("400 Bad Request"));
    let error = await_flow_error(flow).await?;
    let message = format!("{error:#}");
    assert!(!message.contains("private-description"));
    assert!(!message.contains("sk-or-v1-should-not-save"));
    assert!(server.requests().is_empty());
    assert!(!path.exists());
    let _ = fs::remove_dir_all(dir);
    Ok(())
}

#[tokio::test]
async fn occupied_callback_port_falls_back_to_ephemeral_port() -> TestResult {
    let _guard = TEST_LOCK.lock().await;
    let occupied = StdTcpListener::bind(("localhost", 0))?;
    let port = occupied.local_addr()?.port();
    let _occupied_v4 = StdTcpListener::bind(("127.0.0.1", port)).ok();
    let _occupied_v6 = StdTcpListener::bind(("::1", port)).ok();
    let (listener, bound_port) = required(
        bind_callback_listener_on(port).await,
        "callback listener fallback failed",
    )?;
    assert_ne!(bound_port, port);
    assert!(bound_port != 0);
    drop(listener);
    Ok(())
}

#[tokio::test]
async fn timeout_and_empty_store_do_not_create_credentials() -> TestResult {
    let dir = temp_dir("timeout")?;
    let path = dir.join("credentials/openrouter.key");
    let store = OpenRouterCredentialStore::with_path(path.clone());
    assert_eq!(store.load()?, None);
    let (callback_tx, callback_rx) = mpsc::unbounded_channel();
    let (_paste_tx, paste_rx) = mpsc::unbounded_channel();
    let progress = None;
    let error = match wait_for_authorization(
        callback_rx,
        false,
        paste_rx,
        Duration::from_millis(20),
        &progress,
    )
    .await
    {
        Ok(_) => return Err(anyhow!("expected authorization timeout")),
        Err(err) => err,
    };
    assert!(format!("{error:#}").contains("timed out"));
    drop(callback_tx);
    assert!(!path.exists());
    let _ = fs::remove_dir_all(dir);
    Ok(())
}
