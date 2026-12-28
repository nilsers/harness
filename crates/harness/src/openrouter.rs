use anyhow::{anyhow, Context, Result};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

const AUTHORIZE_URL: &str = "https://openrouter.ai/auth";
const EXCHANGE_URL: &str = "https://openrouter.ai/api/v1/auth/keys";
const VALIDATION_URL: &str = "https://openrouter.ai/api/v1/auth/key";
const CALLBACK_PATH: &str = "/callback";
const PREFERRED_CALLBACK_PORT: u16 = 54549;
const HTTP_CONNECT_TIMEOUT_SECS: u64 = 15;
const HTTP_REQUEST_TIMEOUT_SECS: u64 = 30;
const CALLBACK_READ_TIMEOUT_SECS: u64 = 5;
const MAX_CALLBACK_HEADER_BYTES: usize = 16 * 1024;
const CREDENTIAL_RELATIVE_PATH: &str = ".harness/credentials/openrouter.key";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
struct Endpoints {
    authorize_url: String,
    exchange_url: String,
    validation_url: String,
}

impl Endpoints {
    fn production() -> Self {
        Self {
            authorize_url: AUTHORIZE_URL.to_string(),
            exchange_url: EXCHANGE_URL.to_string(),
            validation_url: VALIDATION_URL.to_string(),
        }
    }
}

enum AuthorizationEvent {
    Code(String),
    ExistingKey(String),
    Error,
}

impl fmt::Debug for AuthorizationEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Code(_) => f.write_str("Code(<redacted>)"),
            Self::ExistingKey(_) => f.write_str("ExistingKey(<redacted>)"),
            Self::Error => f.write_str("Error"),
        }
    }
}

/// Resolves OpenRouter credentials without reading process-global state.
///
/// The arguments are, in order, an explicitly supplied CLI key, the
/// OpenRouter environment key, the stored key, and the generic OpenAI key.
pub fn resolve_openrouter_api_key(
    explicit: Option<&str>,
    openrouter_env: Option<&str>,
    stored: Option<&str>,
    openai_env: Option<&str>,
) -> Option<String> {
    [explicit, openrouter_env, stored, openai_env]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(str::to_string)
}

pub struct OpenRouterCredentialStore {
    path: PathBuf,
}

impl OpenRouterCredentialStore {
    pub fn global() -> Result<Self> {
        let home = home_dir().ok_or_else(|| {
            anyhow!("HOME or USERPROFILE is not set; cannot locate OpenRouter credentials")
        })?;
        Ok(Self::with_path(home.join(CREDENTIAL_RELATIVE_PATH)))
    }

    pub fn with_path(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<Option<String>> {
        let raw = match fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to read OpenRouter credentials {}",
                        self.path.display()
                    )
                })
            }
        };
        let key = raw.trim();
        if key.is_empty() {
            Ok(None)
        } else {
            Ok(Some(key.to_string()))
        }
    }

    /// Loads the global key when a home directory exists. Missing home
    /// directories disable only this lookup; other I/O failures remain errors.
    pub fn load_global() -> Result<Option<String>> {
        if home_dir().is_none() {
            return Ok(None);
        }
        Self::global()?.load()
    }

    pub fn save(&self, key: &str) -> Result<()> {
        let key = key.trim();
        if key.is_empty() {
            return Err(anyhow!("refusing to save an empty OpenRouter API key"));
        }
        let parent = self.path.parent().ok_or_else(|| {
            anyhow!(
                "OpenRouter credential path {} has no parent directory",
                self.path.display()
            )
        })?;
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create OpenRouter credential directory {}",
                parent.display()
            )
        })?;
        set_dir_mode_0700(parent)?;

        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let file_name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("openrouter.key");
        let temporary = self
            .path
            .with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary).with_context(|| {
            format!(
                "failed to create temporary OpenRouter credential file {}",
                temporary.display()
            )
        })?;

        let result = (|| -> Result<()> {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))
                    .with_context(|| {
                        format!(
                            "failed to secure temporary OpenRouter credential file {}",
                            temporary.display()
                        )
                    })?;
                let mode = file
                    .metadata()
                    .with_context(|| {
                        format!(
                            "failed to inspect temporary OpenRouter credential file {}",
                            temporary.display()
                        )
                    })?
                    .permissions()
                    .mode()
                    & 0o777;
                if mode != 0o600 {
                    return Err(anyhow!(
                        "temporary OpenRouter credential file has mode {mode:o}, expected 600"
                    ));
                }
            }
            file.write_all(key.as_bytes()).with_context(|| {
                format!(
                    "failed to write temporary OpenRouter credential file {}",
                    temporary.display()
                )
            })?;
            file.sync_all().with_context(|| {
                format!(
                    "failed to fsync temporary OpenRouter credential file {}",
                    temporary.display()
                )
            })?;
            drop(file);
            fs::rename(&temporary, &self.path).with_context(|| {
                format!(
                    "failed to atomically replace OpenRouter credentials {}",
                    self.path.display()
                )
            })?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
}

fn set_dir_mode_0700(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = fs::metadata(dir).with_context(|| {
            format!(
                "failed to inspect OpenRouter credential directory {}",
                dir.display()
            )
        })?;
        let mut permissions = metadata.permissions();
        if permissions.mode() & 0o777 != 0o700 {
            permissions.set_mode(0o700);
            fs::set_permissions(dir, permissions).with_context(|| {
                format!(
                    "failed to secure OpenRouter credential directory {}",
                    dir.display()
                )
            })?;
        }
        let mode = fs::metadata(dir)
            .with_context(|| {
                format!(
                    "failed to verify OpenRouter credential directory {}",
                    dir.display()
                )
            })?
            .permissions()
            .mode()
            & 0o777;
        if mode != 0o700 {
            return Err(anyhow!(
                "OpenRouter credential directory {} has mode {mode:o}, expected 700",
                dir.display()
            ));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Runs the production OpenRouter login and returns the saved credential path.
pub async fn login(
    no_browser: bool,
    timeout: Duration,
    paste_rx: mpsc::UnboundedReceiver<String>,
    progress_tx: Option<mpsc::UnboundedSender<String>>,
) -> Result<PathBuf> {
    let store = OpenRouterCredentialStore::global()?;
    login_with_endpoints(
        &Endpoints::production(),
        &store,
        no_browser,
        timeout.max(Duration::from_secs(5)),
        paste_rx,
        progress_tx,
    )
    .await?;
    Ok(store.path().to_path_buf())
}

async fn login_with_endpoints(
    endpoints: &Endpoints,
    store: &OpenRouterCredentialStore,
    no_browser: bool,
    timeout: Duration,
    paste_rx: mpsc::UnboundedReceiver<String>,
    progress_tx: Option<mpsc::UnboundedSender<String>>,
) -> Result<()> {
    login_with_endpoints_and_port(
        endpoints,
        store,
        no_browser,
        timeout,
        PREFERRED_CALLBACK_PORT,
        paste_rx,
        progress_tx,
    )
    .await
}

async fn login_with_endpoints_and_port(
    endpoints: &Endpoints,
    store: &OpenRouterCredentialStore,
    no_browser: bool,
    timeout: Duration,
    preferred_callback_port: u16,
    paste_rx: mpsc::UnboundedReceiver<String>,
    progress_tx: Option<mpsc::UnboundedSender<String>>,
) -> Result<()> {
    let verifier = harness_agent::crypto::generate_pkce_verifier()
        .context("failed to generate OpenRouter PKCE verifier")?;
    let listener = bind_callback_listener_on(preferred_callback_port).await;
    let callback_port = listener
        .as_ref()
        .map(|(_, port)| *port)
        .unwrap_or(PREFERRED_CALLBACK_PORT);
    let callback_url = format!("http://localhost:{callback_port}{CALLBACK_PATH}");
    let authorize_url = build_authorize_url(endpoints, &callback_url, &verifier)?;

    send_progress(
        &progress_tx,
        format!("Open this URL to sign in to OpenRouter:\n{authorize_url}"),
    );
    send_progress(
        &progress_tx,
        "Waiting for the browser callback, or paste the redirect URL/code (an existing sk-or- key is also accepted).".to_string(),
    );
    if !no_browser && !harness_agent::browser::is_remote_terminal_session() {
        let _ = harness_agent::browser::try_open_browser(&authorize_url);
    }

    let http = Client::builder()
        .connect_timeout(Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
        .timeout(Duration::from_secs(HTTP_REQUEST_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("failed to build OpenRouter HTTP client")?;
    let (callback_tx, callback_rx) = mpsc::unbounded_channel();
    let callback_task =
        listener.map(|(listener, _)| tokio::spawn(run_callback_listener(listener, callback_tx)));
    let callback_active = callback_task.is_some();
    let result = wait_for_authorization(
        callback_rx,
        callback_active,
        paste_rx,
        timeout.max(Duration::from_secs(5)),
        &progress_tx,
    )
    .await;
    if let Some(task) = callback_task {
        task.abort();
        let _ = task.await;
    }

    let key = match result? {
        AuthorizationEvent::Code(code) => exchange_code(&http, endpoints, &code, &verifier).await?,
        AuthorizationEvent::ExistingKey(key) => {
            validate_existing_key(&http, endpoints, &key).await?
        }
        AuthorizationEvent::Error => {
            return Err(anyhow!("OpenRouter authorization failed"));
        }
    };
    store.save(&key)
}

fn send_progress(progress_tx: &Option<mpsc::UnboundedSender<String>>, message: String) {
    if let Some(progress_tx) = progress_tx {
        let _ = progress_tx.send(message);
    }
}

fn build_authorize_url(
    endpoints: &Endpoints,
    callback_url: &str,
    verifier: &str,
) -> Result<String> {
    let mut url =
        Url::parse(&endpoints.authorize_url).context("invalid OpenRouter authorization URL")?;
    url.set_query(None);
    url.query_pairs_mut()
        .append_pair("callback_url", callback_url)
        .append_pair(
            "code_challenge",
            &harness_agent::crypto::pkce_s256_challenge(verifier),
        )
        .append_pair("code_challenge_method", "S256");
    Ok(url.to_string())
}

async fn bind_callback_listener_on(preferred_port: u16) -> Option<(TcpListener, u16)> {
    for port in [preferred_port, 0] {
        if let Ok(listener) = TcpListener::bind(("localhost", port)).await {
            if let Ok(address) = listener.local_addr() {
                return Some((listener, address.port()));
            }
        }
    }
    None
}

async fn wait_for_authorization(
    mut callback_rx: mpsc::UnboundedReceiver<AuthorizationEvent>,
    mut callback_active: bool,
    mut paste_rx: mpsc::UnboundedReceiver<String>,
    timeout: Duration,
    progress_tx: &Option<mpsc::UnboundedSender<String>>,
) -> Result<AuthorizationEvent> {
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut paste_active = true;
    loop {
        tokio::select! {
            _ = &mut deadline => {
                return Err(anyhow!("timed out waiting for OpenRouter authorization"));
            }
            event = callback_rx.recv(), if callback_active => {
                match event {
                    Some(event) => return Ok(event),
                    None => {
                        callback_active = false;
                    }
                }
            }
            line = paste_rx.recv(), if paste_active => {
                match line {
                    Some(line) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if trimmed.starts_with("sk-or-") {
                            return Ok(AuthorizationEvent::ExistingKey(trimmed.to_string()));
                        }
                        match parse_code_input(trimmed) {
                            Some(Ok(code)) => return Ok(AuthorizationEvent::Code(code)),
                            Some(Err(_)) => return Ok(AuthorizationEvent::Error),
                            None => {
                                send_progress(progress_tx, "No authorization code found; paste the complete redirect URL or code.".to_string());
                            }
                        }
                    }
                    None => {
                        paste_active = false;
                    }
                }
            }
        }
    }
}

fn parse_code_input(input: &str) -> Option<Result<String>> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    let leading_scheme = input.find(':').is_some_and(|index| {
        let prefix = &input[..index];
        !prefix.is_empty()
            && !prefix
                .chars()
                .any(|character| matches!(character, '/' | '?' | '&' | '='))
    });
    if leading_scheme || input.starts_with("//") {
        let Ok(url) = Url::parse(input) else {
            return None;
        };
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return None;
        }
        return url.query().and_then(parse_query);
    }
    if let Some((_, query)) = input.split_once('?') {
        return parse_query(query);
    }
    if input.starts_with('?') || input.contains('=') {
        return parse_query(input.trim_start_matches('?'));
    }
    Some(Ok(input.to_string()))
}

fn parse_query(query: &str) -> Option<Result<String>> {
    let url = Url::parse(&format!("http://localhost{CALLBACK_PATH}?{query}")).ok()?;
    let mut code = None;
    let mut failed = false;
    for (name, value) in url.query_pairs() {
        match name.as_ref() {
            "error" | "error_description" => failed = true,
            "code" if !value.trim().is_empty() => code = Some(value.into_owned()),
            _ => {}
        }
    }
    if failed {
        Some(Err(anyhow!("OpenRouter authorization failed")))
    } else {
        code.map(Ok)
    }
}

async fn run_callback_listener(
    listener: TcpListener,
    callback_tx: mpsc::UnboundedSender<AuthorizationEvent>,
) {
    let mut connections = JoinSet::new();
    while let Ok((stream, _)) = listener.accept().await {
        let callback_tx = callback_tx.clone();
        let _ = connections.spawn(handle_callback(stream, callback_tx));
    }
}

async fn handle_callback(
    mut stream: TcpStream,
    callback_tx: mpsc::UnboundedSender<AuthorizationEvent>,
) {
    let Some(request) = read_callback_request(&mut stream).await else {
        let _ =
            write_callback_response(&mut stream, "400 Bad Request", "Invalid callback request.")
                .await;
        return;
    };
    let request_line = request.split("\r\n").next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method != "GET" {
        let _ =
            write_callback_response(&mut stream, "405 Method Not Allowed", "Method not allowed.")
                .await;
        return;
    }
    let url = if target.starts_with("http://") || target.starts_with("https://") {
        Url::parse(target)
    } else {
        Url::parse(&format!("http://localhost{target}"))
    };
    let Ok(url) = url else {
        let _ =
            write_callback_response(&mut stream, "400 Bad Request", "Invalid callback URL.").await;
        return;
    };
    if url.path() != CALLBACK_PATH {
        let _ = write_callback_response(&mut stream, "404 Not Found", "Not found.").await;
        return;
    }
    match url.query().and_then(parse_query) {
        Some(Ok(code)) => {
            let _ = write_callback_response(
                &mut stream,
                "200 OK",
                "OpenRouter authorization received. Return to Harness.",
            )
            .await;
            let _ = callback_tx.send(AuthorizationEvent::Code(code));
        }
        Some(Err(_)) => {
            let _ =
                write_callback_response(&mut stream, "400 Bad Request", "Authorization failed.")
                    .await;
            let _ = callback_tx.send(AuthorizationEvent::Error);
        }
        None => {
            let _ = write_callback_response(
                &mut stream,
                "400 Bad Request",
                "Missing authorization code.",
            )
            .await;
        }
    }
}

async fn read_callback_request(stream: &mut TcpStream) -> Option<String> {
    let mut bytes = Vec::new();
    let read_result =
        tokio::time::timeout(Duration::from_secs(CALLBACK_READ_TIMEOUT_SECS), async {
            loop {
                if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                    return Some(());
                }
                if bytes.len() >= MAX_CALLBACK_HEADER_BYTES {
                    return None;
                }
                let mut chunk = [0u8; 1024];
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => return None,
                    Ok(count) => bytes.extend_from_slice(&chunk[..count]),
                }
            }
        })
        .await;
    match read_result {
        Ok(Some(())) => std::str::from_utf8(&bytes).ok().map(str::to_string),
        _ => None,
    }
}

async fn write_callback_response(stream: &mut TcpStream, status: &str, body: &str) -> Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}

#[derive(Serialize)]
struct ExchangeRequest<'a> {
    code: &'a str,
    code_verifier: &'a str,
    code_challenge_method: &'static str,
}

#[derive(Deserialize)]
struct ExchangeResponse {
    key: String,
}

async fn exchange_code(
    http: &Client,
    endpoints: &Endpoints,
    code: &str,
    verifier: &str,
) -> Result<String> {
    let response = http
        .post(&endpoints.exchange_url)
        .json(&ExchangeRequest {
            code,
            code_verifier: verifier,
            code_challenge_method: "S256",
        })
        .send()
        .await
        .map_err(|err| anyhow!("OpenRouter code exchange request failed: {err}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(anyhow!(
            "OpenRouter code exchange failed with HTTP {status}"
        ));
    }
    let payload = response
        .json::<ExchangeResponse>()
        .await
        .map_err(|_| anyhow!("OpenRouter code exchange returned invalid JSON"))?;
    let key = payload.key.trim();
    if key.is_empty() {
        return Err(anyhow!("OpenRouter code exchange returned an empty key"));
    }
    Ok(key.to_string())
}

async fn validate_existing_key(http: &Client, endpoints: &Endpoints, key: &str) -> Result<String> {
    let response = http
        .get(&endpoints.validation_url)
        .bearer_auth(key)
        .send()
        .await
        .map_err(|err| anyhow!("OpenRouter key validation request failed: {err}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(anyhow!(
            "OpenRouter key validation failed with HTTP {status}"
        ));
    }
    Ok(key.trim().to_string())
}

#[cfg(test)]
mod tests;
