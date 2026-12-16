mod client;
#[cfg(test)]
mod proptest;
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
#[cfg(test)]
pub use types::{
    ChatCompletionRequest, Choice, CompletionTokensDetails, FunctionCall, ModelsResponse,
};
pub use types::{
    ChatCompletionResponse, FunctionDefinition, Message, ModelEntry, StreamChunk, ToolCall,
    ToolDefinition, Usage,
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
