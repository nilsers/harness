use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::Client;
use std::collections::{BTreeMap, VecDeque};
use std::sync::RwLock;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

use crate::debug_log;

use crate::sse::SseAccumulator;
use crate::{
    ChatCompletionRequest, ChatCompletionResponse, ContentPart, Message, MessageContent,
    ModelEntry, ModelsResponse, ReasoningEffort, StreamChunk, StreamOptions, ToolDefinition,
};

const HTTP_CONNECT_TIMEOUT_SECS: u64 = 15;
const HTTP_READ_TIMEOUT_SECS: u64 = 120;
const MODELS_FETCH_TIMEOUT_SECS: u64 = 15;

const MAX_PROVIDER_ATTEMPTS: usize = 4;
const RETRY_BASE_DELAY_SECS: u64 = 1;
const RETRY_MAX_DELAY_SECS: u64 = 30;

pub fn is_retryable_status(status: u16) -> bool {
    status == 408 || status == 409 || status == 429 || status >= 500
}

pub fn next_delay(attempt: usize, retry_after: Option<Duration>) -> Duration {
    let base =
        RETRY_BASE_DELAY_SECS.saturating_mul(2u64.saturating_pow(attempt.saturating_sub(1) as u32));
    let capped = Duration::from_secs(base.min(RETRY_MAX_DELAY_SECS));
    if let Some(after) = retry_after {
        return Duration::min(after, Duration::from_secs(RETRY_MAX_DELAY_SECS));
    }
    let jitter = Duration::from_millis((capped.as_millis() as u64 % 256).saturating_sub(128));
    capped - jitter.min(capped)
}

pub fn parse_retry_after(value: Option<&str>) -> Option<Duration> {
    let value = value?.trim();
    value.parse::<u64>().ok().map(Duration::from_secs)
}

pub async fn wait_retry_delay(cancel: &mut crate::CancelToken, delay: Duration) -> bool {
    if *cancel.borrow() {
        return false;
    }
    tokio::select! {
        biased;
        _ = crate::wait_until_cancelled(cancel) => false,
        _ = tokio::time::sleep(delay) => true,
    }
}

fn cancelled_stream() -> crate::ProviderStream {
    Box::pin(futures_util::stream::once(async {
        Ok(crate::ProviderEvent::Done(crate::StopReason::Cancelled))
    }))
}

enum InitialPost {
    Response(reqwest::Response),
    Cancelled,
    Retryable(crate::ProviderError),
    Fatal(crate::ProviderError),
}

async fn send_initial_post(
    client: &OpenAiClient,
    payload: &ChatCompletionRequest<'_>,
    url: &str,
    cancel: &mut crate::CancelToken,
) -> InitialPost {
    let resp = tokio::select! {
        biased;
        _ = crate::wait_until_cancelled(cancel) => return InitialPost::Cancelled,
        res = client.post_completions(payload).send() => res,
    };
    let resp = match resp {
        Ok(resp) => resp,
        Err(err) => {
            if err.is_timeout() || err.is_connect() || err.is_request() {
                return InitialPost::Retryable(crate::ProviderError::Request(format!(
                    "HTTP request to {url} failed: {err}"
                )));
            }
            return InitialPost::Fatal(crate::ProviderError::Request(format!(
                "HTTP request to {url} failed: {err}"
            )));
        }
    };
    let status = resp.status();
    if status.is_success() {
        return InitialPost::Response(resp);
    }
    let retry_after = parse_retry_after(
        resp.headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
    );
    let body = tokio::select! {
        biased;
        _ = crate::wait_until_cancelled(cancel) => return InitialPost::Cancelled,
        body = resp.text() => body.unwrap_or_default(),
    };
    let err = crate::ProviderError::Http {
        status: status.as_u16(),
        retry_after,
        body,
    };
    if is_retryable_status(status.as_u16()) {
        InitialPost::Retryable(err)
    } else {
        InitialPost::Fatal(err)
    }
}

struct ModelConfig {
    model: String,
    reasoning_efforts_by_model: BTreeMap<String, Option<ReasoningEffort>>,
}

struct EndpointConfig {
    base_url: String,
    api_key: Option<String>,
}

pub struct OpenAiClient {
    http: Client,
    endpoint: RwLock<EndpointConfig>,
    initial_model: String,
    initial_reasoning_effort: Option<ReasoningEffort>,
    model_config: RwLock<ModelConfig>,
    model_context_windows: RwLock<BTreeMap<String, u64>>,
    model_reasoning_efforts: RwLock<BTreeMap<String, Vec<ReasoningEffort>>>,
}

impl OpenAiClient {
    pub fn new(
        base_url: String,
        api_key: Option<String>,
        model: String,
        reasoning_effort: Option<ReasoningEffort>,
    ) -> Self {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
            .read_timeout(Duration::from_secs(HTTP_READ_TIMEOUT_SECS))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            endpoint: RwLock::new(EndpointConfig {
                base_url: base_url.trim().trim_end_matches('/').to_string(),
                api_key,
            }),
            initial_model: model.clone(),
            initial_reasoning_effort: reasoning_effort,
            model_config: RwLock::new(ModelConfig {
                model,
                reasoning_efforts_by_model: BTreeMap::new(),
            }),
            model_context_windows: RwLock::new(BTreeMap::new()),
            model_reasoning_efforts: RwLock::new(BTreeMap::new()),
        }
    }

    fn snapshot_endpoint(&self) -> (String, Option<String>) {
        let guard = self.endpoint.read().unwrap_or_else(|e| e.into_inner());
        (guard.base_url.clone(), guard.api_key.clone())
    }

    pub fn seed_reasoning_effort_prefs(&self, entries: BTreeMap<String, Option<ReasoningEffort>>) {
        let mut guard = self.model_config.write().unwrap_or_else(|e| e.into_inner());
        guard.reasoning_efforts_by_model.extend(entries);
    }

    pub fn snapshot_model_and_effort(&self) -> (String, Option<ReasoningEffort>) {
        let guard = self.model_config.read().unwrap_or_else(|e| e.into_inner());
        let effort = guard
            .reasoning_efforts_by_model
            .get(guard.model.trim())
            .copied()
            .unwrap_or_else(|| {
                (guard.model.trim() == self.initial_model.trim())
                    .then_some(self.initial_reasoning_effort)
                    .flatten()
            });
        (guard.model.clone(), effort)
    }

    pub fn seed_reported_reasoning_efforts(&self, entries: &[ModelEntry]) {
        let mut guard = self
            .model_reasoning_efforts
            .write()
            .unwrap_or_else(|e| e.into_inner());
        for entry in entries {
            if let Some(efforts) = entry.reported_reasoning_efforts() {
                guard.insert(entry.id.clone(), efforts);
            }
        }
    }

    pub fn seed_reported_context_windows(&self, entries: &[ModelEntry]) {
        let mut guard = self
            .model_context_windows
            .write()
            .unwrap_or_else(|e| e.into_inner());
        for entry in entries {
            if let Some(ctx) = entry.reported_context_window() {
                guard.insert(entry.id.clone(), ctx);
            }
        }
    }

    pub async fn fetch_model_entries(
        base_url: &str,
        api_key: Option<&str>,
    ) -> Result<Vec<ModelEntry>> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
            .timeout(Duration::from_secs(MODELS_FETCH_TIMEOUT_SECS))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self::fetch_model_entries_with_client(&http, base_url, api_key).await
    }

    async fn fetch_model_entries_with_client(
        http: &Client,
        base_url: &str,
        api_key: Option<&str>,
    ) -> Result<Vec<ModelEntry>> {
        let url = format!("{}/models", base_url.trim_end_matches('/'));
        let mut req = http
            .get(&url)
            .timeout(Duration::from_secs(MODELS_FETCH_TIMEOUT_SECS));
        if let Some(key) = api_key {
            if !key.is_empty() {
                req = req.bearer_auth(key);
            }
        }

        let started = Instant::now();
        debug_log::log("llm.models", &format!("GET {url}"));

        let resp = req.send().await.with_context(|| {
            format!(
                "Could not reach inference server at {url}. \
                 Is your local oMLX / MLX server running on port 8000?"
            )
        })?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .context("Failed to read /models response body")?;

        debug_log::log_block(
            "llm.models",
            &format!(
                "status={status} elapsed={}ms",
                started.elapsed().as_millis()
            ),
            &body,
        );

        if !status.is_success() {
            return Err(anyhow!("GET {url} failed ({status}): {body}"));
        }

        let parsed: ModelsResponse = serde_json::from_str(&body)
            .with_context(|| format!("Failed to parse /models response: {body}"))?;

        let mut entries = parsed.data;
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        entries.dedup_by(|a, b| a.id == b.id);
        Ok(entries)
    }

    pub async fn fetch_first_model_entry(
        base_url: &str,
        api_key: Option<&str>,
    ) -> Result<(String, Vec<ModelEntry>)> {
        let entries = Self::fetch_model_entries(base_url, api_key).await?;
        let first = entries.first().map(|m| m.id.clone()).ok_or_else(|| {
            anyhow!(
                "Server at {}/models returned an empty model list.",
                base_url.trim_end_matches('/')
            )
        })?;
        Ok((first, entries))
    }

    pub fn current_model(&self) -> String {
        self.model_config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .model
            .clone()
    }

    pub async fn provider_stream(
        &self,
        request: crate::CanonicalRequest,
    ) -> Result<crate::ProviderStream, crate::ProviderError> {
        let (_tx, cancel) = watch::channel(false);
        self.provider_stream_with_cancel(request, cancel).await
    }

    pub async fn provider_stream_with_cancel(
        &self,
        request: crate::CanonicalRequest,
        mut cancel: crate::CancelToken,
    ) -> Result<crate::ProviderStream, crate::ProviderError> {
        if *cancel.borrow() {
            return Ok(Box::pin(futures_util::stream::once(async {
                Ok(crate::ProviderEvent::Done(crate::StopReason::Cancelled))
            })));
        }

        let (base_url, _) = self.snapshot_endpoint();
        let url = format!("{base_url}/chat/completions");
        let prepared = crate::sanitize::prepare_outbound_messages(&request.messages);
        let (fallback_model, fallback_effort) = self.snapshot_model_and_effort();
        let (model, reasoning_effort) = if request.model.trim().is_empty() {
            (fallback_model, request.reasoning_effort.or(fallback_effort))
        } else {
            (request.model, request.reasoning_effort)
        };
        let payload = ChatCompletionRequest {
            model,
            messages: &prepared,
            tools: &request.tools,
            stream: Some(true),
            stream_options: Some(StreamOptions {
                include_usage: true,
            }),
            reasoning_effort,
        };

        let started = Instant::now();
        if debug_log::is_enabled() {
            let json_body = redact_request_json_for_debug(&payload);
            debug_log::log_block(
                "llm.request",
                &format!(
                    "POST {url} (stream=true, model={}, messages={}, tools={})",
                    payload.model,
                    payload.messages.len(),
                    payload.tools.len()
                ),
                &json_body,
            );
        }

        let mut attempts_remaining = MAX_PROVIDER_ATTEMPTS;
        let resp = loop {
            match send_initial_post(self, &payload, &url, &mut cancel).await {
                InitialPost::Response(resp) => break resp,
                InitialPost::Cancelled => return Ok(cancelled_stream()),
                InitialPost::Fatal(err) => return Err(err),
                InitialPost::Retryable(err) => {
                    let attempt = attempts_remaining;
                    attempts_remaining -= 1;
                    if attempts_remaining == 0 {
                        return Err(err);
                    }
                    let retry_after = match &err {
                        crate::ProviderError::Http { retry_after, .. } => *retry_after,
                        _ => None,
                    };
                    let delay = next_delay(attempt, retry_after);
                    debug_log::log(
                        "llm.retry",
                        &format!(
                            "retrying POST {url} after {err:#} delay={}ms attempts_left={}",
                            delay.as_millis(),
                            attempts_remaining
                        ),
                    );
                    if !wait_retry_delay(&mut cancel, delay).await {
                        return Ok(cancelled_stream());
                    }
                }
            }
        };

        let status = resp.status();
        let is_json = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|ct| ct.contains("application/json"))
            .unwrap_or(false);

        if is_json {
            let body = tokio::select! {
                biased;
                _ = crate::wait_until_cancelled(&mut cancel) => {
                    return Ok(Box::pin(futures_util::stream::once(async {
                        Ok(crate::ProviderEvent::Done(crate::StopReason::Cancelled))
                    })));
                }
                res = resp.text() => {
                    res.map_err(|err| {
                        crate::ProviderError::Request(format!("Failed to read JSON body: {err}"))
                    })?
                }
            };
            debug_log::log_block(
                "llm.response",
                &format!(
                    "status={status} (non-stream JSON fallback) elapsed={}ms bytes={}",
                    started.elapsed().as_millis(),
                    body.len()
                ),
                &body,
            );
            let parsed: ChatCompletionResponse = serde_json::from_str(&body).map_err(|err| {
                crate::ProviderError::InvalidEvent(format!(
                    "Failed to parse ChatCompletionResponse: {err}: {body}"
                ))
            })?;
            let mut events = Vec::new();
            let mut has_tool_calls = false;
            if let Some(choice) = parsed.choices.first() {
                let text = choice.message.text_lossy();
                if !text.is_empty() {
                    events.push(Ok(crate::ProviderEvent::TextDelta(text.into_owned())));
                }
                if let Some(calls) = &choice.message.tool_calls {
                    has_tool_calls = !calls.is_empty();
                    for call in calls {
                        events.push(Ok(crate::ProviderEvent::ToolCallStart {
                            id: call.id.clone(),
                            name: call.function.name.clone(),
                        }));
                        if !call.function.arguments.is_empty() {
                            events.push(Ok(crate::ProviderEvent::ToolCallArgsDelta {
                                id: call.id.clone(),
                                delta: call.function.arguments.clone(),
                            }));
                        }
                    }
                }
            }
            if let Some(usage) = parsed.usage {
                events.push(Ok(crate::ProviderEvent::Usage(usage)));
            }
            let stop_reason = if has_tool_calls {
                crate::StopReason::ToolCalls
            } else {
                crate::StopReason::EndTurn
            };
            events.push(Ok(crate::ProviderEvent::Done(stop_reason)));
            return Ok(Box::pin(futures_util::stream::iter(events)));
        }

        struct SseStreamState<S> {
            byte_stream: S,
            cancel: crate::CancelToken,
            raw_buf: Vec<u8>,
            acc: Option<SseAccumulator>,
            pending: VecDeque<Result<crate::ProviderEvent, crate::ProviderError>>,
            finished: bool,
            started: Instant,
            status: reqwest::StatusCode,
        }

        let state = SseStreamState {
            byte_stream: resp.bytes_stream(),
            cancel,
            raw_buf: Vec::new(),
            acc: Some(SseAccumulator::new()),
            pending: VecDeque::new(),
            finished: false,
            started,
            status,
        };

        let stream = futures_util::stream::unfold(state, |mut st| async move {
            loop {
                if let Some(item) = st.pending.pop_front() {
                    return Some((item, st));
                }
                if st.finished {
                    return None;
                }
                if *st.cancel.borrow() {
                    st.finished = true;
                    return Some((
                        Ok(crate::ProviderEvent::Done(crate::StopReason::Cancelled)),
                        st,
                    ));
                }

                let next_chunk = tokio::select! {
                    biased;
                    _ = crate::wait_until_cancelled(&mut st.cancel) => {
                        st.finished = true;
                        return Some((
                            Ok(crate::ProviderEvent::Done(crate::StopReason::Cancelled)),
                            st,
                        ));
                    }
                    item = st.byte_stream.next() => item,
                };

                match next_chunk {
                    Some(Ok(bytes)) => {
                        st.raw_buf.extend_from_slice(&bytes);
                        let mut cursor = 0;
                        let mut parse_error: Option<crate::ProviderError> = None;
                        while let Some(rel_nl) =
                            st.raw_buf[cursor..].iter().position(|&b| b == b'\n')
                        {
                            let line_end = cursor + rel_nl;
                            let line = String::from_utf8_lossy(&st.raw_buf[cursor..line_end]);
                            if debug_log::is_enabled() && !line.trim().is_empty() {
                                debug_log::log("llm.sse", line.trim_end());
                            }
                            if let Some(acc) = st.acc.as_mut() {
                                match acc.feed_line_events(&line) {
                                    Ok(events) => {
                                        for event in events {
                                            st.pending.push_back(Ok(event));
                                        }
                                        if acc.is_done() {
                                            cursor = line_end + 1;
                                            break;
                                        }
                                    }
                                    Err(err) => {
                                        parse_error = Some(crate::ProviderError::InvalidEvent(
                                            err.to_string(),
                                        ));
                                        break;
                                    }
                                }
                            }
                            cursor = line_end + 1;
                        }
                        if cursor > 0 {
                            st.raw_buf.drain(..cursor);
                        }
                        if let Some(err) = parse_error {
                            st.finished = true;
                            st.pending.push_back(Err(err));
                        } else if st.acc.as_ref().is_some_and(SseAccumulator::is_done) {
                            st.finished = true;
                            st.raw_buf.clear();
                            if let Some(acc) = st.acc.take() {
                                let stop_reason = acc.stop_reason();
                                let usage = acc.usage();
                                let assembled = acc.finish();
                                if debug_log::is_enabled() {
                                    let assembled_json = serde_json::to_string_pretty(&assembled)
                                        .unwrap_or_default();
                                    debug_log::log_block(
                                        "llm.response",
                                        &format!(
                                            "status={} (SSE assembled) elapsed={}ms",
                                            st.status,
                                            st.started.elapsed().as_millis()
                                        ),
                                        &assembled_json,
                                    );
                                }
                                if let Some(usage) = usage {
                                    st.pending.push_back(Ok(crate::ProviderEvent::Usage(usage)));
                                }
                                st.pending
                                    .push_back(Ok(crate::ProviderEvent::Done(stop_reason)));
                            }
                        }
                    }
                    Some(Err(err)) => {
                        st.finished = true;
                        st.pending
                            .push_back(Err(crate::ProviderError::Request(format!(
                                "Error reading SSE stream chunk: {err}"
                            ))));
                    }
                    None => {
                        st.finished = true;
                        if !st.raw_buf.is_empty() {
                            let line = String::from_utf8_lossy(&st.raw_buf);
                            if !line.trim().is_empty() {
                                if debug_log::is_enabled() {
                                    debug_log::log("llm.sse", line.trim_end());
                                }
                                if let Some(acc) = st.acc.as_mut() {
                                    match acc.feed_line_events(&line) {
                                        Ok(events) => {
                                            for event in events {
                                                st.pending.push_back(Ok(event));
                                            }
                                        }
                                        Err(err) => {
                                            st.pending.push_back(Err(
                                                crate::ProviderError::InvalidEvent(err.to_string()),
                                            ));
                                            continue;
                                        }
                                    }
                                }
                            }
                            st.raw_buf.clear();
                        }
                        if let Some(acc) = st.acc.take() {
                            let stop_reason = acc.stop_reason();
                            let usage = acc.usage();
                            let assembled = acc.finish();
                            if debug_log::is_enabled() {
                                let assembled_json =
                                    serde_json::to_string_pretty(&assembled).unwrap_or_default();
                                debug_log::log_block(
                                    "llm.response",
                                    &format!(
                                        "status={} (SSE assembled) elapsed={}ms",
                                        st.status,
                                        st.started.elapsed().as_millis()
                                    ),
                                    &assembled_json,
                                );
                            }
                            if let Some(usage) = usage {
                                st.pending.push_back(Ok(crate::ProviderEvent::Usage(usage)));
                            }
                            st.pending
                                .push_back(Ok(crate::ProviderEvent::Done(stop_reason)));
                        }
                    }
                }
            }
        });

        Ok(Box::pin(stream))
    }

    fn post_completions(&self, payload: &ChatCompletionRequest<'_>) -> reqwest::RequestBuilder {
        let (base_url, api_key) = self.snapshot_endpoint();
        let url = format!("{base_url}/chat/completions");
        let mut req = self.http.post(url).json(payload);
        if let Some(ref key) = api_key {
            if !key.is_empty() {
                req = req.bearer_auth(key);
            }
        }
        req
    }
}

#[async_trait]
impl crate::Provider for OpenAiClient {
    fn model_name(&self) -> Option<String> {
        Some(self.current_model())
    }

    fn reasoning_effort(&self) -> Option<ReasoningEffort> {
        self.snapshot_model_and_effort().1
    }

    fn set_reasoning_effort(&self, effort: Option<ReasoningEffort>) {
        let mut guard = self.model_config.write().unwrap_or_else(|e| e.into_inner());
        let key = guard.model.trim().to_string();
        if key.is_empty() {
            return;
        }
        guard.reasoning_efforts_by_model.insert(key, effort);
    }

    fn set_model(&self, model: String) {
        self.model_config
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .model = model;
    }

    fn set_endpoint(&self, base_url: String, api_key: Option<String>) {
        let mut guard = self.endpoint.write().unwrap_or_else(|e| e.into_inner());
        guard.base_url = base_url.trim().trim_end_matches('/').to_string();
        guard.api_key = api_key;
    }

    fn reported_reasoning_efforts(&self, model: &str) -> Option<Vec<ReasoningEffort>> {
        self.model_reasoning_efforts
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(model)
            .cloned()
    }

    fn reported_context_window(&self, model: &str) -> Option<u64> {
        self.model_context_windows
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(model)
            .copied()
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        let (base_url, api_key) = self.snapshot_endpoint();
        self.list_models_for_endpoint(&base_url, api_key.as_deref())
            .await
    }

    async fn list_models_for_endpoint(
        &self,
        base_url: &str,
        api_key: Option<&str>,
    ) -> Result<Vec<String>> {
        let entries = Self::fetch_model_entries_with_client(&self.http, base_url, api_key).await?;
        self.seed_reported_context_windows(&entries);
        self.seed_reported_reasoning_efforts(&entries);
        Ok(entries.into_iter().map(|e| e.id).collect())
    }

    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<ChatCompletionResponse> {
        let (base_url, _) = self.snapshot_endpoint();
        let url = format!("{base_url}/chat/completions");
        let prepared = crate::sanitize::prepare_outbound_messages(messages);
        let (model, reasoning_effort) = self.snapshot_model_and_effort();
        let payload = ChatCompletionRequest {
            model,
            messages: &prepared,
            tools,
            stream: None,
            stream_options: None,
            reasoning_effort,
        };

        let started = Instant::now();
        if debug_log::is_enabled() {
            let json_body = redact_request_json_for_debug(&payload);
            debug_log::log_block(
                "llm.request",
                &format!(
                    "POST {url} (stream=false, model={}, messages={}, tools={})",
                    payload.model,
                    payload.messages.len(),
                    payload.tools.len()
                ),
                &json_body,
            );
        }

        let mut attempts_remaining = MAX_PROVIDER_ATTEMPTS;
        let resp = loop {
            let resp = self
                .post_completions(&payload)
                .send()
                .await
                .with_context(|| format!("HTTP request to {url} failed"))?;
            let status = resp.status();
            if status.is_success() {
                break resp;
            }
            let retry_after = parse_retry_after(
                resp.headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()),
            );
            let body = resp.text().await.context("Failed to read response body")?;
            debug_log::log_block(
                "llm.error",
                &format!(
                    "status={status} elapsed={}ms",
                    started.elapsed().as_millis()
                ),
                &body,
            );
            if !is_retryable_status(status.as_u16()) || attempts_remaining <= 1 {
                return Err(anyhow!("API error ({status}): {body}"));
            }
            let attempt = attempts_remaining;
            attempts_remaining -= 1;
            let delay = next_delay(attempt, retry_after);
            debug_log::log(
                "llm.retry",
                &format!(
                    "retrying POST {url} after status {status} delay={}ms attempts_left={}",
                    delay.as_millis(),
                    attempts_remaining
                ),
            );
            tokio::time::sleep(delay).await;
        };

        let status = resp.status();
        let body = resp.text().await.context("Failed to read response body")?;

        debug_log::log_block(
            "llm.response",
            &format!(
                "status={status} elapsed={}ms bytes={}",
                started.elapsed().as_millis(),
                body.len()
            ),
            &body,
        );

        serde_json::from_str::<ChatCompletionResponse>(&body)
            .with_context(|| format!("Failed to parse ChatCompletionResponse: {body}"))
    }

    async fn stream(
        &self,
        request: crate::CanonicalRequest,
        cancel: crate::CancelToken,
    ) -> Result<crate::ProviderStream, crate::ProviderError> {
        self.provider_stream_with_cancel(request, cancel).await
    }

    async fn chat_completion_stream(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        chunks: mpsc::UnboundedSender<StreamChunk>,
    ) -> Result<ChatCompletionResponse> {
        let (base_url, _) = self.snapshot_endpoint();
        let url = format!("{base_url}/chat/completions");
        let prepared = crate::sanitize::prepare_outbound_messages(messages);
        let (model, reasoning_effort) = self.snapshot_model_and_effort();
        let payload = ChatCompletionRequest {
            model,
            messages: &prepared,
            tools,
            stream: Some(true),
            stream_options: Some(StreamOptions {
                include_usage: true,
            }),
            reasoning_effort,
        };

        let started = Instant::now();
        if debug_log::is_enabled() {
            let json_body = redact_request_json_for_debug(&payload);
            debug_log::log_block(
                "llm.request",
                &format!(
                    "POST {url} (stream=true, model={}, messages={}, tools={})",
                    payload.model,
                    payload.messages.len(),
                    payload.tools.len()
                ),
                &json_body,
            );
        }

        let resp = self
            .post_completions(&payload)
            .send()
            .await
            .with_context(|| format!("HTTP request to {url} failed"))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            debug_log::log_block(
                "llm.error",
                &format!(
                    "status={status} elapsed={}ms",
                    started.elapsed().as_millis()
                ),
                &body,
            );
            return Err(anyhow!("API error ({status}): {body}"));
        }

        let is_json = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|ct| ct.contains("application/json"))
            .unwrap_or(false);

        if is_json {
            let body = resp.text().await.context("Failed to read JSON body")?;
            debug_log::log_block(
                "llm.response",
                &format!(
                    "status={status} (non-stream JSON fallback) elapsed={}ms bytes={}",
                    started.elapsed().as_millis(),
                    body.len()
                ),
                &body,
            );
            let parsed: ChatCompletionResponse = serde_json::from_str(&body)
                .with_context(|| format!("Failed to parse ChatCompletionResponse: {body}"))?;
            if let Some(choice) = parsed.choices.first() {
                let text = choice.message.text_lossy();
                if !text.is_empty() {
                    let _ = chunks.send(StreamChunk::TextDelta(text.into_owned()));
                }
            }
            return Ok(parsed);
        }

        let mut acc = SseAccumulator::new();
        let mut raw_buf: Vec<u8> = Vec::new();
        let mut byte_stream = resp.bytes_stream();

        while let Some(item) = byte_stream.next().await {
            let bytes = item.context("Error reading SSE stream chunk")?;
            raw_buf.extend_from_slice(&bytes);

            let mut cursor = 0;
            while let Some(rel_nl) = raw_buf[cursor..].iter().position(|&b| b == b'\n') {
                let line_end = cursor + rel_nl;
                let line = String::from_utf8_lossy(&raw_buf[cursor..line_end]);
                if debug_log::is_enabled() && !line.trim().is_empty() {
                    debug_log::log("llm.sse", line.trim_end());
                }
                for delta in acc.feed_line(&line)? {
                    let _ = chunks.send(delta);
                }
                cursor = line_end + 1;
            }
            if cursor > 0 {
                raw_buf.drain(..cursor);
            }
        }

        if !raw_buf.is_empty() {
            let line = String::from_utf8_lossy(&raw_buf);
            if !line.trim().is_empty() {
                if debug_log::is_enabled() {
                    debug_log::log("llm.sse", line.trim_end());
                }
                for delta in acc.feed_line(&line)? {
                    let _ = chunks.send(delta);
                }
            }
        }

        let assembled = acc.finish();
        if debug_log::is_enabled() {
            let assembled_json = serde_json::to_string_pretty(&assembled).unwrap_or_default();
            debug_log::log_block(
                "llm.response",
                &format!(
                    "status={status} (SSE assembled) elapsed={}ms",
                    started.elapsed().as_millis()
                ),
                &assembled_json,
            );
        }
        Ok(assembled)
    }
}

pub fn redact_request_json_for_debug(payload: &ChatCompletionRequest<'_>) -> String {
    if !payload.messages.iter().any(Message::has_images) {
        return serde_json::to_string_pretty(payload).unwrap_or_default();
    }
    let redacted_messages: Vec<Message> = payload
        .messages
        .iter()
        .map(|msg| {
            let mut cloned = msg.clone();
            if let Some(MessageContent::Parts(parts)) = &mut cloned.content {
                for part in parts {
                    if let ContentPart::ImageUrl { image_url } = part {
                        if let Some((prefix, b64)) = image_url.url.split_once(";base64,") {
                            if prefix.starts_with("data:image/") {
                                image_url.url =
                                    format!("{prefix};base64,<redacted {} chars>", b64.len());
                            }
                        }
                    }
                }
            }
            cloned
        })
        .collect();
    let redacted = ChatCompletionRequest {
        model: payload.model.clone(),
        messages: &redacted_messages,
        tools: payload.tools,
        stream: payload.stream,
        stream_options: payload.stream_options.clone(),
        reasoning_effort: payload.reasoning_effort,
    };
    serde_json::to_string_pretty(&redacted).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_statuses_cover_rate_limit_and_server_errors() {
        assert!(is_retryable_status(408));
        assert!(is_retryable_status(409));
        assert!(is_retryable_status(429));
        assert!(is_retryable_status(500));
        assert!(is_retryable_status(502));
        assert!(is_retryable_status(503));
        assert!(!is_retryable_status(400));
        assert!(!is_retryable_status(401));
        assert!(!is_retryable_status(403));
        assert!(!is_retryable_status(404));
        assert!(!is_retryable_status(200));
    }

    #[test]
    fn next_delay_doubles_with_attempt_and_honors_retry_after() {
        let first = next_delay(1, None);
        let second = next_delay(2, None);
        let third = next_delay(3, None);
        assert!(first >= Duration::from_millis(872) && first <= Duration::from_secs(1));
        assert!(second >= Duration::from_millis(1872) && second <= Duration::from_secs(2));
        assert!(third >= Duration::from_millis(3872) && third <= Duration::from_secs(4));
        assert_eq!(
            next_delay(1, Some(Duration::from_secs(7))),
            Duration::from_secs(7)
        );
        assert_eq!(
            next_delay(1, Some(Duration::from_secs(600))),
            Duration::from_secs(RETRY_MAX_DELAY_SECS)
        );
        assert_eq!(
            next_delay(9, None),
            Duration::from_secs(RETRY_MAX_DELAY_SECS)
        );
    }

    #[test]
    fn parse_retry_after_accepts_seconds_only() {
        assert_eq!(parse_retry_after(Some("2")), Some(Duration::from_secs(2)));
        assert_eq!(parse_retry_after(Some(" 3 ")), Some(Duration::from_secs(3)));
        assert_eq!(parse_retry_after(Some("1.5")), None);
        assert_eq!(
            parse_retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT")),
            None
        );
        assert_eq!(parse_retry_after(None), None);
    }
}
