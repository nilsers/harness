#![forbid(unsafe_code)]

use async_trait::async_trait;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Message {
    System {
        text: String,
    },
    User {
        text: String,
        images: Vec<String>,
    },
    Assistant {
        text: Option<String>,
        tool_calls: Vec<ToolCall>,
    },
    Tool {
        call_id: String,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalRequest {
    pub messages: Vec<Message>,
    pub tools: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProviderEvent {
    TextDelta(String),
    ReasoningDelta(String),
    ToolCallStart { id: String, name: String },
    ToolCallArgsDelta(String),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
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
    #[error("provider returned invalid event: {0}")]
    InvalidEvent(String),
}

pub type CancelToken = watch::Receiver<bool>;

#[async_trait]
pub trait Provider: Send + Sync {
    fn name(&self) -> &'static str;
    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError>;
    async fn stream(
        &self,
        request: CanonicalRequest,
        cancel: CancelToken,
    ) -> Result<impl Stream<Item = Result<ProviderEvent, ProviderError>> + Send, ProviderError>;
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
        async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
            Ok(vec![])
        }
        async fn stream(
            &self,
            _request: CanonicalRequest,
            _cancel: CancelToken,
        ) -> Result<impl Stream<Item = Result<ProviderEvent, ProviderError>> + Send, ProviderError>
        {
            Ok(stream::iter([
                Ok(ProviderEvent::TextDelta("hello".to_string())),
                Ok(ProviderEvent::Done(StopReason::EndTurn)),
            ]))
        }
    }

    #[tokio::test]
    async fn mock_provider_streams_canonical_events() {
        let (_tx, rx) = watch::channel(false);
        let stream = MockProvider
            .stream(
                CanonicalRequest {
                    messages: vec![],
                    tools: vec![],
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
