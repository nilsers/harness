use harness_agent::llm::MessageRole;
pub(crate) struct MockProvider;

#[async_trait::async_trait]
impl harness_providers::Provider for MockProvider {
    async fn stream(
        &self,
        _request: harness_providers::CanonicalRequest,
        _cancel: harness_providers::CancelToken,
    ) -> Result<harness_providers::ProviderStream, harness_providers::ProviderError> {
        Ok(Box::pin(futures_util::stream::iter([
            Ok(harness_providers::ProviderEvent::TextDelta(
                "ok".to_string(),
            )),
            Ok(harness_providers::ProviderEvent::Done(
                harness_providers::StopReason::EndTurn,
            )),
        ])))
    }

    async fn chat_completion(
        &self,
        _messages: &[harness_agent::llm::Message],
        _tools: &[harness_agent::llm::ToolDefinition],
    ) -> anyhow::Result<harness_agent::llm::ChatCompletionResponse> {
        Ok(harness_agent::llm::ChatCompletionResponse {
            choices: vec![harness_agent::llm::Choice {
                message: harness_agent::llm::Message {
                    role: MessageRole::Assistant,
                    content: Some(harness_agent::llm::MessageContent::Text("ok".to_string())),
                    tool_calls: None,
                    tool_call_id: None,
                },
            }],
            usage: Some(harness_agent::llm::Usage {
                prompt_tokens: 10,
                completion_tokens: 0,
                total_tokens: 10,
                ..Default::default()
            }),
        })
    }
}

#[cfg(test)]
pub(crate) fn refresh_mention_for_test(
    app: &mut crate::state::UiState,
) -> Option<crate::mention::MentionMatches> {
    super::events::refresh_mention(app)
}

#[cfg(test)]
pub(crate) async fn handle_key_event_for_test(
    app: &mut crate::state::UiState,
    key: crossterm::event::KeyEvent,
    agent: &harness_agent::agent::AgentHandle,
    tx: &tokio::sync::mpsc::UnboundedSender<harness_agent::agent::AgentEvent>,
    active_task: &mut Option<super::events::ActiveTask>,
) {
    super::events::handle_key_event(app, key, agent, tx, active_task).await;
}
