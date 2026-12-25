use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::Client;
use std::collections::BTreeMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::debug_log;

use crate::sse::SseAccumulator;
use crate::Provider;
use crate::{
    ChatCompletionRequest, ChatCompletionResponse, ContentPart, Message, MessageContent,
    ModelEntry, ModelsResponse, ReasoningEffort, StreamChunk, StreamOptions, ToolDefinition,
};

const HTTP_CONNECT_TIMEOUT_SECS: u64 = 15;
const HTTP_READ_TIMEOUT_SECS: u64 = 120;
const MODELS_FETCH_TIMEOUT_SECS: u64 = 15;

pub struct OpenAiClient {
    http: Client,
    base_url: String,
    api_key: Option<String>,
    model: RwLock<String>,
    initial_model: String,
    initial_reasoning_effort: Option<ReasoningEffort>,
    reasoning_efforts_by_model: RwLock<BTreeMap<String, Option<ReasoningEffort>>>,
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
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            initial_model: model.clone(),
            model: RwLock::new(model),
            initial_reasoning_effort: reasoning_effort,
            reasoning_efforts_by_model: RwLock::new(BTreeMap::new()),
            model_context_windows: RwLock::new(BTreeMap::new()),
            model_reasoning_efforts: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn seed_reasoning_effort_prefs(&self, entries: BTreeMap<String, Option<ReasoningEffort>>) {
        let mut guard = self
            .reasoning_efforts_by_model
            .write()
            .unwrap_or_else(|e| e.into_inner());
        guard.extend(entries);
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
        self.model.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub async fn provider_stream(
        &self,
        request: crate::CanonicalRequest,
    ) -> Result<crate::ProviderStream, crate::ProviderError> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let messages = request.messages.clone();
        let tools = request.tools.clone();
        let response = self
            .chat_completion_stream(&messages, &tools, tx)
            .await
            .map_err(|error| crate::ProviderError::Request(error.to_string()))?;
        let mut events = Vec::new();
        while let Some(chunk) = rx.recv().await {
            events.push(Ok(match chunk {
                StreamChunk::TextDelta(text) => crate::ProviderEvent::TextDelta(text),
                StreamChunk::ReasoningDelta(text) => crate::ProviderEvent::ReasoningDelta(text),
            }));
        }
        if let Some(choice) = response.choices.first() {
            if let Some(calls) = &choice.message.tool_calls {
                for call in calls {
                    events.push(Ok(crate::ProviderEvent::ToolCallStart {
                        id: call.id.clone(),
                        name: call.function.name.clone(),
                    }));
                    events.push(Ok(crate::ProviderEvent::ToolCallArgsDelta(
                        call.function.arguments.clone(),
                    )));
                }
            }
        }
        if let Some(usage) = response.usage {
            events.push(Ok(crate::ProviderEvent::Usage(usage)));
        }
        events.push(Ok(crate::ProviderEvent::Done(crate::StopReason::EndTurn)));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    fn post_completions(&self, payload: &ChatCompletionRequest<'_>) -> reqwest::RequestBuilder {
        let url = format!("{}/chat/completions", self.base_url);
        let mut req = self.http.post(url).json(payload);
        if let Some(ref key) = self.api_key {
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
        let model = self.current_model();
        self.reasoning_efforts_by_model
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(model.trim())
            .copied()
            .unwrap_or_else(|| {
                (model.trim() == self.initial_model.trim())
                    .then_some(self.initial_reasoning_effort)
                    .flatten()
            })
    }

    fn set_reasoning_effort(&self, effort: Option<ReasoningEffort>) {
        let model = self.current_model();
        let key = model.trim();
        if key.is_empty() {
            return;
        }
        self.reasoning_efforts_by_model
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), effort);
    }

    fn set_model(&self, model: String) {
        *self.model.write().unwrap_or_else(|e| e.into_inner()) = model;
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
        let entries = Self::fetch_model_entries_with_client(
            &self.http,
            &self.base_url,
            self.api_key.as_deref(),
        )
        .await?;
        self.seed_reported_context_windows(&entries);
        self.seed_reported_reasoning_efforts(&entries);
        Ok(entries.into_iter().map(|e| e.id).collect())
    }

    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<ChatCompletionResponse> {
        let url = format!("{}/chat/completions", self.base_url);
        let prepared = crate::sanitize::prepare_outbound_messages(messages);
        let payload = ChatCompletionRequest {
            model: self.current_model(),
            messages: &prepared,
            tools,
            stream: None,
            stream_options: None,
            reasoning_effort: self.reasoning_effort(),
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

        let resp = self
            .post_completions(&payload)
            .send()
            .await
            .with_context(|| format!("HTTP request to {url} failed"))?;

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

        if !status.is_success() {
            return Err(anyhow!("API error ({status}): {body}"));
        }

        serde_json::from_str::<ChatCompletionResponse>(&body)
            .with_context(|| format!("Failed to parse ChatCompletionResponse: {body}"))
    }

    async fn stream(
        &self,
        request: crate::CanonicalRequest,
        _cancel: crate::CancelToken,
    ) -> Result<crate::ProviderStream, crate::ProviderError> {
        self.provider_stream(request).await
    }

    async fn chat_completion_stream(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        chunks: mpsc::UnboundedSender<StreamChunk>,
    ) -> Result<ChatCompletionResponse> {
        let url = format!("{}/chat/completions", self.base_url);
        let prepared = crate::sanitize::prepare_outbound_messages(messages);
        let payload = ChatCompletionRequest {
            model: self.current_model(),
            messages: &prepared,
            tools,
            stream: Some(true),
            stream_options: Some(StreamOptions {
                include_usage: true,
            }),
            reasoning_effort: self.reasoning_effort(),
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
