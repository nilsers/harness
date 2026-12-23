mod client;
#[cfg(test)]
mod proptest;
pub(crate) mod sanitize;
pub mod sse;
#[cfg(test)]
mod tests;
pub mod types;

pub use client::OpenAiClient;
#[cfg(test)]
pub use sse::SseAccumulator;
pub use types::{
    ChatCompletionRequest, ChatCompletionResponse, Choice, CompletionTokensDetails, ContentPart,
    FunctionCall, FunctionDefinition, ImageDetail, ImageUrl, Message, MessageContent, MessageRole,
    ModelEntry, ModelsResponse, PromptTokensDetails, StreamChunk, ToolCall, ToolDefinition, Usage,
};

pub use harness_providers::Provider as LlmClient;
