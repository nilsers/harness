use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::watch;

use crate::tool::ToolDefinition;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub text: String,
    pub is_error: bool,
}

impl Outcome {
    pub fn ok(text: impl Into<String>) -> Self { Self { text: text.into(), is_error: false } }
    pub fn err(text: impl Into<String>) -> Self { Self { text: text.into(), is_error: true } }
}

pub struct ToolCtx {
    pub workdir: PathBuf,
    pub cancel: watch::Receiver<bool>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn definition(&self) -> ToolDefinition;
    async fn call(&self, args: Value, ctx: &ToolCtx) -> Result<Outcome, String>;
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new(tools: Vec<Arc<dyn Tool>>) -> Self { Self { tools } }
    pub fn tools(&self) -> &[Arc<dyn Tool>] { &self.tools }
    pub fn definitions(&self) -> Vec<ToolDefinition> { self.tools.iter().map(|tool| tool.definition()).collect() }
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> { self.tools.iter().find(|tool| tool.name() == name).cloned() }

    pub async fn call(&self, name: &str, args: Value, ctx: &ToolCtx) -> Result<Outcome, String> {
        let tool = self.get(name).ok_or_else(|| format!("unknown tool: {name}"))?;
        tool.call(args, ctx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::ToolDefinition;

    struct Echo;

    #[async_trait]
    impl Tool for Echo {
        fn name(&self) -> &'static str { "echo" }
        fn definition(&self) -> ToolDefinition { ToolDefinition { name: "echo".to_string(), description: "echo".to_string(), parameters: serde_json::json!({}) } }
        async fn call(&self, args: Value, _ctx: &ToolCtx) -> Result<Outcome, String> { Ok(Outcome::ok(args["text"].as_str().unwrap_or(""))) }
    }

    #[tokio::test]
    async fn registry_dispatches_and_rejects_unknown_tools() {
        let registry = ToolRegistry::new(vec![Arc::new(Echo)]);
        let (_tx, rx) = watch::channel(false);
        let ctx = ToolCtx { workdir: PathBuf::from("/tmp"), cancel: rx, timeout: Duration::from_secs(1), max_output_bytes: 100 };
        assert!(registry.call("echo", serde_json::json!({"text":"ok"}), &ctx).await.is_ok());
        assert_eq!(result.text, "ok");
        assert!(registry.call("missing", Value::Null, &ctx).await.is_err());
    }
}
