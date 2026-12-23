use harness_agent::llm::MessageRole;
pub(crate) struct MockLlmClient;

#[async_trait::async_trait]
impl harness_agent::llm::LlmClient for MockLlmClient {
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
