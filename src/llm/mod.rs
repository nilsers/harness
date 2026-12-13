mod client;
mod sse;
#[cfg(test)]
mod tests;
mod types;

use anyhow::Result;
use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::config::ReasoningEffort;

pub use client::OpenAiClient;
#[cfg(test)]
pub use sse::SseAccumulator;
#[cfg(test)]
pub use types::{ChatCompletionRequest, ModelsResponse};
pub use types::{
    ChatCompletionResponse, FunctionDefinition, Message, StreamChunk, ToolDefinition, Usage,
};

#[async_trait]
pub trait LlmClient: Send + Sync {
    fn reasoning_effort(&self) -> Option<ReasoningEffort> {
        None
    }

    /// Updates the reasoning effort level for subsequent requests (`None` = server default).
    fn set_reasoning_effort(&self, _effort: Option<ReasoningEffort>) {}

    /// Updates the active model name for subsequent requests.
    fn set_model(&self, _model: String) {}

    /// Fetches available model IDs from the configured endpoint.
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
        if let Some(text) = resp
            .choices
            .first()
            .and_then(|c| c.message.content.as_ref())
        {
            if !text.is_empty() {
                let _ = chunks.send(StreamChunk::TextDelta(text.clone()));
            }
        }
        Ok(resp)
    }
}
