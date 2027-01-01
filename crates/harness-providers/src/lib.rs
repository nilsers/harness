#![forbid(unsafe_code)]

pub mod debug_log;
pub mod sse;

pub use openai_compatible::OpenAiClient;
pub mod openai_compatible;
pub mod sanitize;
pub mod stub;

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use anyhow::Result;
use async_trait::async_trait;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

pub const ATTACHMENT_URI_PREFIX: &str = "harness-attachment://";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
}

impl ImageFormat {
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            "gif" => Some(Self::Gif),
            _ => None,
        }
    }

    pub fn from_mime(mime: &str) -> Option<Self> {
        let base = mime.split(';').next()?.trim().to_ascii_lowercase();
        match base.as_str() {
            "image/png" => Some(Self::Png),
            "image/jpeg" | "image/jpg" => Some(Self::Jpeg),
            "image/webp" => Some(Self::Webp),
            "image/gif" => Some(Self::Gif),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub id: String,
    pub format: ImageFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    pub byte_len: usize,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resize_note: Option<String>,
}

pub fn format_byte_size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{} KiB", bytes.div_ceil(1024))
    } else {
        format!("{bytes} B")
    }
}

impl ImageAttachment {
    pub fn attachment_uri(&self) -> String {
        match (self.width, self.height) {
            (Some(w), Some(h)) => format!(
                "{ATTACHMENT_URI_PREFIX}{}.{}?w={w}&h={h}",
                self.id,
                self.format.extension()
            ),
            _ => format!(
                "{ATTACHMENT_URI_PREFIX}{}.{}",
                self.id,
                self.format.extension()
            ),
        }
    }

    pub fn format_badge(&self) -> String {
        let dims = match (self.width, self.height) {
            (Some(w), Some(h)) => format!("{w}×{h} · "),
            _ => String::new(),
        };
        format!(
            "{} ({}{})",
            self.label,
            dims,
            format_byte_size(self.byte_len)
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolDefinition {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionDefinition,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FunctionDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionCall,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImageDetail {
    #[default]
    Auto,
    Low,
    High,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImageUrl {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<ImageDetail>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    ImageUrl { image_url: ImageUrl },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

impl MessageContent {
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            Self::Parts(_) => None,
        }
    }

    pub fn text_lossy(&self) -> Cow<'_, str> {
        match self {
            Self::Text(s) => Cow::Borrowed(s.as_str()),
            Self::Parts(parts) => {
                let mut out = String::new();
                for part in parts {
                    if let ContentPart::Text { text } = part {
                        if !text.is_empty() {
                            if !out.is_empty() {
                                out.push('\n');
                            }
                            out.push_str(text);
                        }
                    }
                }
                Cow::Owned(out)
            }
        }
    }

    pub fn image_count(&self) -> usize {
        match self {
            Self::Text(_) => 0,
            Self::Parts(parts) => parts
                .iter()
                .filter(|p| matches!(p, ContentPart::ImageUrl { .. }))
                .count(),
        }
    }

    pub fn has_images(&self) -> bool {
        self.image_count() > 0
    }

    pub fn strip_images(&mut self) {
        if let Self::Parts(parts) = self {
            let mut out = String::new();
            for part in parts.iter() {
                let piece = match part {
                    ContentPart::Text { text } if !text.is_empty() => text.as_str(),
                    ContentPart::Text { .. } => continue,
                    ContentPart::ImageUrl { .. } => "[attached image omitted]",
                };
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(piece);
            }
            *self = Self::Text(out);
        }
    }
}

impl From<String> for MessageContent {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<&str> for MessageContent {
    fn from(value: &str) -> Self {
        Self::Text(value.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}
impl MessageRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Message {
    pub role: MessageRole,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<MessageContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::System,
            content: Some(MessageContent::Text(content.into())),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::User,
            content: Some(MessageContent::Text(content.into())),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::Assistant,
            content: Some(MessageContent::Text(content.into())),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn user_with_images(text: &str, images: &[ImageAttachment]) -> Self {
        if images.is_empty() {
            return Self::user(text);
        }
        let mut parts = Vec::with_capacity(images.len() * 2 + 1);
        // Never emit empty text parts alongside images; some OpenAI-compatible
        // servers reject empty {type: "text", text: ""} items.
        if !text.trim().is_empty() {
            parts.push(ContentPart::Text {
                text: text.to_string(),
            });
        }
        for img in images {
            if let Some(ref note) = img.resize_note {
                parts.push(ContentPart::Text { text: note.clone() });
            }
            parts.push(ContentPart::ImageUrl {
                image_url: ImageUrl {
                    url: img.attachment_uri(),
                    detail: None,
                },
            });
        }
        Self {
            role: MessageRole::User,
            content: Some(MessageContent::Parts(parts)),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::Tool,
            content: Some(MessageContent::Text(content.into())),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
        }
    }

    pub fn text(&self) -> Option<&str> {
        self.content.as_ref().and_then(MessageContent::as_text)
    }

    pub fn text_lossy(&self) -> Cow<'_, str> {
        match &self.content {
            Some(c) => c.text_lossy(),
            None => Cow::Borrowed(""),
        }
    }

    pub fn has_images(&self) -> bool {
        self.content
            .as_ref()
            .is_some_and(MessageContent::has_images)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StreamOptions {
    pub include_usage: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatCompletionRequest<'a> {
    pub model: String,
    pub messages: &'a [Message],
    #[serde(skip_serializing_if = "<[ToolDefinition]>::is_empty")]
    pub tools: &'a [ToolDefinition],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_options: Option<StreamOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct CompletionTokensDetails {
    #[serde(default)]
    pub reasoning_tokens: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct PromptTokensDetails {
    #[serde(default)]
    pub cached_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_tokens_details: Option<CompletionTokensDetails>,
}

impl Usage {
    pub fn reasoning_tokens(&self) -> u64 {
        self.completion_tokens_details
            .map(|d| d.reasoning_tokens)
            .unwrap_or(0)
    }

    pub fn cached_tokens(&self) -> u64 {
        self.prompt_tokens_details
            .map(|d| d.cached_tokens)
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Choice {
    pub message: Message,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatCompletionResponse {
    pub choices: Vec<Choice>,
    #[serde(default)]
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq, Eq)]
pub struct ModelTopProvider {
    #[serde(default)]
    pub context_length: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq, Eq)]
pub struct ModelEntry {
    pub id: String,
    #[serde(default)]
    pub context_length: Option<u64>,
    #[serde(default)]
    pub max_model_len: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub max_context_length: Option<u64>,
    #[serde(default)]
    pub n_ctx: Option<u64>,
    #[serde(default)]
    pub top_provider: Option<ModelTopProvider>,
    #[serde(default)]
    pub reasoning: Option<ServerReasoning>,
    #[serde(default)]
    pub supported_reasoning_effort: Option<Vec<String>>,
    #[serde(default)]
    pub supported_reasoning_levels: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq, Eq)]
pub struct ServerReasoning {
    #[serde(default)]
    pub supported: bool,
    #[serde(default)]
    pub toggle: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_string_vec")]
    pub effort: Option<Vec<String>>,
    #[serde(default)]
    pub budget: Option<ServerReasoningBudget>,
}

fn deserialize_string_vec<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let values = Option::<Vec<Option<String>>>::deserialize(deserializer)?;
    Ok(values.map(|items| items.into_iter().flatten().collect()))
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq, Eq)]
pub struct ServerReasoningBudget {
    #[serde(default)]
    pub min: Option<u64>,
    #[serde(default)]
    pub max: Option<u64>,
}

impl ModelEntry {
    pub fn reported_reasoning_efforts(&self) -> Option<Vec<ReasoningEffort>> {
        let raw: Vec<Option<&str>> = self
            .supported_reasoning_effort
            .as_ref()
            .map(|values| values.iter().map(|value| Some(value.as_str())).collect())
            .or_else(|| {
                self.supported_reasoning_levels
                    .as_ref()
                    .map(|levels| levels.iter().map(|level| Some(level.as_str())).collect())
            })
            .or_else(|| {
                self.reasoning
                    .as_ref()
                    .and_then(|reasoning| reasoning.effort.as_ref())
                    .map(|values| values.iter().map(|value| Some(value.as_str())).collect())
            })?;
        let efforts: Vec<ReasoningEffort> = raw
            .into_iter()
            .flatten()
            .filter_map(|value| value.parse::<ReasoningEffort>().ok())
            .collect();
        if efforts.is_empty() {
            None
        } else {
            Some(efforts)
        }
    }

    pub fn reported_context_window(&self) -> Option<u64> {
        [
            self.max_model_len,
            self.context_length,
            self.context_window,
            self.max_context_length,
            self.n_ctx,
            self.top_provider.as_ref().and_then(|tp| tp.context_length),
        ]
        .into_iter()
        .flatten()
        .find(|&n| n > 0)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModelsResponse {
    pub data: Vec<ModelEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamChunk {
    TextDelta(String),
    ReasoningDelta(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
}

pub const ALL_REASONING_EFFORTS: &[ReasoningEffort] = &[
    ReasoningEffort::None,
    ReasoningEffort::Minimal,
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::XHigh,
];

impl ReasoningEffort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
        }
    }
}

pub fn effort_supported_by_model_id(model_id: &str) -> Option<&'static [ReasoningEffort]> {
    let id = model_id.to_ascii_lowercase();
    let stripped = id.strip_prefix("anthropic/").unwrap_or(&id);

    const GPT_XHIGH: &[ReasoningEffort] = &[
        ReasoningEffort::None,
        ReasoningEffort::Minimal,
        ReasoningEffort::Low,
        ReasoningEffort::Medium,
        ReasoningEffort::High,
        ReasoningEffort::XHigh,
    ];
    if [
        "gpt-5.2", "gpt-5.3", "gpt-5.4", "gpt-5.5", "gpt-5.6", "gpt-6",
    ]
    .iter()
    .any(|prefix| id.contains(prefix))
    {
        return Some(GPT_XHIGH);
    }

    const CLAUDE_XHIGH: &[ReasoningEffort] = &[
        ReasoningEffort::Low,
        ReasoningEffort::Medium,
        ReasoningEffort::High,
        ReasoningEffort::XHigh,
    ];
    if [
        "opus-4-7", "opus-4.7", "opus-4-8", "opus-4.8", "opus-5", "opus.5", "sonnet-5", "sonnet.5",
        "haiku-5", "haiku.5", "fable-5", "fable.5",
    ]
    .iter()
    .any(|fragment| stripped.contains(fragment))
    {
        return Some(CLAUDE_XHIGH);
    }

    const CLAUDE_ADAPTIVE: &[ReasoningEffort] = &[
        ReasoningEffort::Low,
        ReasoningEffort::Medium,
        ReasoningEffort::High,
    ];
    if [
        "opus-4-6",
        "opus-4.6",
        "sonnet-4-6",
        "sonnet-4.6",
        "opus-4",
        "opus.4",
        "sonnet-4",
        "sonnet.4",
        "haiku-4",
        "haiku.4",
    ]
    .iter()
    .any(|fragment| stripped.contains(fragment))
    {
        return Some(CLAUDE_ADAPTIVE);
    }

    const OPENAI_REASONING: &[ReasoningEffort] = &[
        ReasoningEffort::None,
        ReasoningEffort::Minimal,
        ReasoningEffort::Low,
        ReasoningEffort::Medium,
        ReasoningEffort::High,
    ];
    if id.contains("o1") || id.contains("o3") || id.contains("o4") || id.contains("gpt-5") {
        return Some(OPENAI_REASONING);
    }

    const QWEN_HIGH: &[ReasoningEffort] = &[ReasoningEffort::High];
    if id.contains("qwen3") || id.contains("qwen-3") {
        return Some(QWEN_HIGH);
    }

    None
}

pub fn supported_reasoning_efforts(
    model_id: &str,
    server_reported: Option<&[ReasoningEffort]>,
) -> Vec<Option<ReasoningEffort>> {
    let available = server_reported
        .map(<[ReasoningEffort]>::to_vec)
        .or_else(|| effort_supported_by_model_id(model_id).map(<[ReasoningEffort]>::to_vec))
        .unwrap_or_else(|| ALL_REASONING_EFFORTS.to_vec());
    let mut options = vec![None];
    for effort in ALL_REASONING_EFFORTS {
        if available.contains(effort) {
            options.push(Some(*effort));
        }
    }
    options
}

impl fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReasoningEffort {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "minimal" => Ok(Self::Minimal),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::XHigh),
            other => Err(format!(
                "Invalid reasoning effort '{other}'. Expected one of: none, minimal, low, medium, high, xhigh."
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDefinition>,
    pub reasoning_effort: Option<ReasoningEffort>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProviderEvent {
    TextDelta(String),
    ReasoningDelta(String),
    ToolCallStart { id: String, name: String },
    ToolCallArgsDelta { id: String, delta: String },
    Usage(Usage),
    Done(StopReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StopReason {
    #[default]
    EndTurn,
    ToolCalls,
    Length,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub id: String,
    pub context_window: Option<u64>,
    pub pricing: Option<f64>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("provider request failed: {0}")]
    Request(String),
    #[error("provider request failed: API error ({status}): {body}")]
    Http {
        status: u16,
        retry_after: Option<std::time::Duration>,
        body: String,
    },
    #[error("provider returned invalid event: {0}")]
    InvalidEvent(String),
}

pub type CancelToken = watch::Receiver<bool>;
pub type ProviderStream =
    std::pin::Pin<Box<dyn Stream<Item = Result<ProviderEvent, ProviderError>> + Send>>;

#[async_trait]
pub trait Provider: Send + Sync {
    fn name(&self) -> &'static str {
        "openai-compatible"
    }
    fn model_name(&self) -> Option<String> {
        None
    }
    fn reasoning_effort(&self) -> Option<ReasoningEffort> {
        None
    }
    fn set_reasoning_effort(&self, _effort: Option<ReasoningEffort>) {}
    fn set_model(&self, _model: String) {}
    fn set_endpoint(&self, _base_url: String, _api_key: Option<String>) {}
    fn reported_context_window(&self, _model: &str) -> Option<u64> {
        None
    }
    fn reported_reasoning_efforts(&self, _model: &str) -> Option<Vec<ReasoningEffort>> {
        None
    }
    fn supported_reasoning_efforts(&self, model: &str) -> Vec<Option<ReasoningEffort>> {
        crate::supported_reasoning_efforts(model, self.reported_reasoning_efforts(model).as_deref())
    }
    async fn list_models(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn list_models_for_endpoint(
        &self,
        _base_url: &str,
        _api_key: Option<&str>,
    ) -> Result<Vec<String>> {
        self.list_models().await
    }
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<ChatCompletionResponse>;
    async fn chat_completion_stream(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        chunks: tokio::sync::mpsc::UnboundedSender<StreamChunk>,
    ) -> Result<ChatCompletionResponse> {
        let resp = self.chat_completion(messages, tools).await?;
        if let Some(choice) = resp.choices.first() {
            let text = choice.message.text_lossy();
            if !text.is_empty() {
                let _ = chunks.send(StreamChunk::TextDelta(text.into_owned()));
            }
        }
        Ok(resp)
    }

    async fn stream(
        &self,
        request: CanonicalRequest,
        mut cancel: CancelToken,
    ) -> Result<ProviderStream, ProviderError> {
        if *cancel.borrow() {
            return Ok(Box::pin(futures_util::stream::once(async {
                Ok(ProviderEvent::Done(StopReason::Cancelled))
            })));
        }
        let response = tokio::select! {
            biased;
            _ = wait_until_cancelled(&mut cancel) => {
                return Ok(Box::pin(futures_util::stream::once(async {
                    Ok(ProviderEvent::Done(StopReason::Cancelled))
                })));
            }
            res = self.chat_completion(&request.messages, &request.tools) => {
                res.map_err(|error| ProviderError::Request(error.to_string()))?
            }
        };
        let mut events = Vec::new();
        let mut has_tool_calls = false;
        if let Some(choice) = response.choices.first() {
            let text = choice.message.text_lossy();
            if !text.is_empty() {
                events.push(Ok(ProviderEvent::TextDelta(text.into_owned())));
            }
            if let Some(calls) = &choice.message.tool_calls {
                has_tool_calls = !calls.is_empty();
                for call in calls {
                    events.push(Ok(ProviderEvent::ToolCallStart {
                        id: call.id.clone(),
                        name: call.function.name.clone(),
                    }));
                    if !call.function.arguments.is_empty() {
                        events.push(Ok(ProviderEvent::ToolCallArgsDelta {
                            id: call.id.clone(),
                            delta: call.function.arguments.clone(),
                        }));
                    }
                }
            }
        }
        if let Some(usage) = response.usage {
            events.push(Ok(ProviderEvent::Usage(usage)));
        }
        let stop_reason = if has_tool_calls {
            StopReason::ToolCalls
        } else {
            StopReason::EndTurn
        };
        events.push(Ok(ProviderEvent::Done(stop_reason)));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
}

pub(crate) async fn wait_until_cancelled(cancel: &mut CancelToken) {
    if *cancel.borrow() {
        return;
    }
    loop {
        if cancel.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        if *cancel.borrow() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    struct MockProvider;

    #[async_trait]
    impl Provider for MockProvider {
        fn name(&self) -> &'static str {
            "mock"
        }
        async fn list_models(&self) -> Result<Vec<String>> {
            Ok(vec![])
        }
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> Result<ChatCompletionResponse> {
            Ok(ChatCompletionResponse {
                choices: vec![],
                usage: None,
            })
        }
        async fn stream(
            &self,
            _request: CanonicalRequest,
            _cancel: CancelToken,
        ) -> Result<ProviderStream, ProviderError> {
            Ok(Box::pin(stream::iter([
                Ok(ProviderEvent::TextDelta("hello".to_string())),
                Ok(ProviderEvent::Done(StopReason::EndTurn)),
            ])))
        }
    }

    #[test]
    fn http_error_display_matches_legacy_api_error_format() {
        let err = ProviderError::Http {
            status: 400,
            retry_after: None,
            body: "bad request".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "provider request failed: API error (400): bad request"
        );
        assert_eq!(
            format!("{err:#}"),
            "provider request failed: API error (400): bad request"
        );
    }

    #[tokio::test]
    async fn mock_provider_streams_canonical_events() {
        let (_tx, rx) = watch::channel(false);
        let stream = MockProvider
            .stream(
                CanonicalRequest {
                    model: "mock".to_string(),
                    messages: vec![],
                    tools: vec![],
                    reasoning_effort: None,
                },
                rx,
            )
            .await;
        assert!(stream.is_ok());
        let mut events = match stream {
            Ok(events) => events,
            Err(error) => panic!("provider stream failed: {error}"),
        };
        use futures_util::StreamExt;
        assert!(
            matches!(events.next().await, Some(Ok(ProviderEvent::TextDelta(text))) if text == "hello")
        );
        assert!(matches!(
            events.next().await,
            Some(Ok(ProviderEvent::Done(StopReason::EndTurn)))
        ));
    }
}
