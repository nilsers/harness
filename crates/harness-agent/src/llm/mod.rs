#[cfg(test)]
pub use harness_providers::sse::SseAccumulator;
pub use harness_providers::OpenAiClient;
pub use harness_providers::{
    CanonicalRequest, ChatCompletionRequest, ChatCompletionResponse, Choice,
    CompletionTokensDetails, ContentPart, FunctionCall, FunctionDefinition, ImageAttachment,
    ImageDetail, ImageFormat, ImageUrl, Message, MessageContent, MessageRole, ModelEntry,
    ModelsResponse, PromptTokensDetails, ProviderError, ProviderEvent, ReasoningEffort, StopReason,
    StreamChunk, StreamOptions, ToolCall, ToolDefinition, Usage,
};

pub(crate) mod sanitize {
    pub use harness_providers::sanitize::reframe_deep_tool_json;
}
