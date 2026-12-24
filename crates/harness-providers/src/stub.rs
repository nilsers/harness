use anyhow::Result;
use async_trait::async_trait;

use crate::{
    CancelToken, CanonicalRequest, ChatCompletionResponse, Message, Provider, ProviderError,
    ProviderEvent, ProviderStream, StopReason, ToolDefinition,
};

pub struct StubProvider {
    name: &'static str,
    response: String,
}

impl StubProvider {
    pub fn new(name: &'static str, response: impl Into<String>) -> Self {
        Self {
            name,
            response: response.into(),
        }
    }
}

#[async_trait]
impl Provider for StubProvider {
    fn name(&self) -> &'static str {
        self.name
    }
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<ChatCompletionResponse> {
        Ok(ChatCompletionResponse {
            choices: Vec::new(),
            usage: None,
        })
    }
    async fn stream(
        &self,
        _request: CanonicalRequest,
        _cancel: CancelToken,
    ) -> Result<ProviderStream, ProviderError> {
        Ok(Box::pin(futures_util::stream::iter([
            Ok(ProviderEvent::TextDelta(self.response.clone())),
            Ok(ProviderEvent::Done(StopReason::EndTurn)),
        ])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::watch;

    #[tokio::test]
    async fn stub_provider_emits_scripted_events_without_agent_changes() {
        let (_tx, rx) = watch::channel(false);
        let stream = StubProvider::new("stub", "hello stub")
            .stream(
                CanonicalRequest {
                    model: "stub".to_string(),
                    messages: vec![],
                    tools: vec![],
                    reasoning_effort: None,
                },
                rx,
            )
            .await
            .expect("stub stream");
        let mut stream = stream;
        use futures_util::StreamExt;
        assert!(matches!(
            stream.next().await,
            Some(Ok(ProviderEvent::TextDelta(text))) if text == "hello stub"
        ));
        assert!(matches!(
            stream.next().await,
            Some(Ok(ProviderEvent::Done(StopReason::EndTurn)))
        ));
        assert!(stream.next().await.is_none());
    }
}
