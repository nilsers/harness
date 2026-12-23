mod client;
#[cfg(test)]
mod proptest;
pub(crate) mod sanitize;
pub mod sse;
#[cfg(test)]
mod tests;
pub mod types;

use anyhow::Result;
use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::config::ReasoningEffort;

pub use client::OpenAiClient;
#[cfg(test)]
pub use sse::SseAccumulator;
pub use types::{
    ChatCompletionRequest, ChatCompletionResponse, Choice, CompletionTokensDetails, ContentPart,
    FunctionCall, FunctionDefinition, ImageDetail, ImageUrl, Message, MessageContent, MessageRole,
    ModelEntry, ModelsResponse, PromptTokensDetails, StreamChunk, ToolCall, ToolDefinition, Usage,
};

#[async_trait]
pub trait LlmClient: Send + Sync {
    fn model_name(&self) -> Option<String> {
        None
    }

    fn reasoning_effort(&self) -> Option<ReasoningEffort> {
        None
    }

    fn set_reasoning_effort(&self, _effort: Option<ReasoningEffort>) {}

    fn set_model(&self, _model: String) {}

    fn reported_context_window(&self, _model: &str) -> Option<u64> {
        None
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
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
        chunks: mpsc::UnboundedSender<StreamChunk>,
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
}
