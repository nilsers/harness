use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::watch;

use crate::guardrails::{
    classify_command_risk, classify_plan_mode_command, CommandRisk, PlanModeDecision,
};
use crate::llm::ToolDefinition;
use crate::policy::Risk;
use crate::tool::{
    bash_tool_definition, execute_code_tool_definition, skill_tool_definition,
    tasks_tool_definition, tool_search_tool_definition,
};
use crate::tool::{
    execute_bash_with_options, BashArgs, BashExecOptions, ExecuteCodeArgs, PythonSession,
    BASH_TOOL_NAME, MAX_TIMEOUT_SECS, PYTHON_TOOL_NAME, SKILL_TOOL_NAME, TASKS_TOOL_NAME,
    TOOL_SEARCH_TOOL_NAME,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub text: String,
    pub is_error: bool,
}

impl Outcome {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }
    pub fn err(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }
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
    fn risk(&self, args: &Value, workdir: &std::path::Path) -> Risk;
    fn plan_decision(&self, args: &Value) -> PlanModeDecision;
    async fn call(&self, args: Value, ctx: &ToolCtx) -> Result<Outcome, String>;
}

fn risk_from_command_risk(r: CommandRisk) -> Risk {
    match r {
        CommandRisk::Safe => Risk::Safe,
        CommandRisk::HighRisk { reason } => Risk::High {
            reason: reason.to_string(),
        },
    }
}

pub struct BashTool;

#[async_trait]
impl Tool for BashTool {
    fn name(&self) -> &'static str {
        BASH_TOOL_NAME
    }
    fn definition(&self) -> ToolDefinition {
        bash_tool_definition()
    }
    fn risk(&self, args: &Value, workdir: &std::path::Path) -> Risk {
        risk_from_command_risk(classify_command_risk(
            crate::tool::ToolKind::Bash,
            &args.to_string(),
            workdir,
        ))
    }
    fn plan_decision(&self, args: &Value) -> PlanModeDecision {
        classify_plan_mode_command(crate::tool::ToolKind::Bash, &args.to_string())
    }
    async fn call(&self, args: Value, ctx: &ToolCtx) -> Result<Outcome, String> {
        let parsed: BashArgs =
            serde_json::from_value(args).map_err(|e| format!("invalid bash arguments: {e}"))?;
        let timeout = parsed
            .timeout_secs
            .unwrap_or(ctx.timeout.as_secs())
            .clamp(1, MAX_TIMEOUT_SECS);
        let output = execute_bash_with_options(
            &parsed.command,
            &ctx.workdir,
            BashExecOptions {
                timeout_secs: timeout,
                max_output_bytes: ctx.max_output_bytes,
                extra_path_dirs: Vec::new(),
                chunk_tx: None,
                jobs_dir: None,
                kill_process_group_on_drop: true,
                promote_on_timeout: false,
                cancel: None,
            },
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
        Ok(Outcome {
            text: output.format_for_llm(),
            is_error: output.exit_code.is_some_and(|c| c != 0) || output.timed_out,
        })
    }
}

pub struct ExecuteCodeTool {
    session: Mutex<PythonSession>,
}

impl ExecuteCodeTool {
    pub fn new(workdir: PathBuf) -> Self {
        Self {
            session: Mutex::new(PythonSession::new(workdir)),
        }
    }
}

#[async_trait]
impl Tool for ExecuteCodeTool {
    fn name(&self) -> &'static str {
        PYTHON_TOOL_NAME
    }
    fn definition(&self) -> ToolDefinition {
        execute_code_tool_definition()
    }
    fn risk(&self, args: &Value, workdir: &std::path::Path) -> Risk {
        risk_from_command_risk(classify_command_risk(
            crate::tool::ToolKind::ExecuteCode,
            &args.to_string(),
            workdir,
        ))
    }
    fn plan_decision(&self, args: &Value) -> PlanModeDecision {
        classify_plan_mode_command(crate::tool::ToolKind::ExecuteCode, &args.to_string())
    }
    async fn call(&self, args: Value, ctx: &ToolCtx) -> Result<Outcome, String> {
        let parsed: ExecuteCodeArgs = serde_json::from_value(args)
            .map_err(|e| format!("invalid execute_code arguments: {e}"))?;
        let timeout = parsed
            .timeout_secs
            .unwrap_or(ctx.timeout.as_secs())
            .clamp(1, MAX_TIMEOUT_SECS);
        let mut guard = self.session.lock().await;
        let output = guard
            .execute(&parsed.code, timeout, ctx.max_output_bytes)
            .await
            .map_err(|e| format!("{e:#}"))?;
        Ok(Outcome {
            text: output.format_for_llm(),
            is_error: output.exit_code.is_some_and(|c| c != 0) || output.timed_out,
        })
    }
}

pub struct SkillTool;

#[async_trait]
impl Tool for SkillTool {
    fn name(&self) -> &'static str {
        SKILL_TOOL_NAME
    }
    fn definition(&self) -> ToolDefinition {
        skill_tool_definition()
    }
    fn risk(&self, _args: &Value, _workdir: &std::path::Path) -> Risk {
        Risk::Safe
    }
    fn plan_decision(&self, _args: &Value) -> PlanModeDecision {
        PlanModeDecision::AllowReadOnly
    }
    async fn call(&self, _args: Value, _ctx: &ToolCtx) -> Result<Outcome, String> {
        Err("skill tool is handled by the agent (skill registry access)".to_string())
    }
}

pub struct TasksTool;

#[async_trait]
impl Tool for TasksTool {
    fn name(&self) -> &'static str {
        TASKS_TOOL_NAME
    }
    fn definition(&self) -> ToolDefinition {
        tasks_tool_definition()
    }
    fn risk(&self, _args: &Value, _workdir: &std::path::Path) -> Risk {
        Risk::Safe
    }
    fn plan_decision(&self, _args: &Value) -> PlanModeDecision {
        PlanModeDecision::AllowReadOnly
    }
    async fn call(&self, _args: Value, _ctx: &ToolCtx) -> Result<Outcome, String> {
        Err("tasks tool is handled by the agent (task store access)".to_string())
    }
}

pub struct ToolSearchTool;

#[async_trait]
impl Tool for ToolSearchTool {
    fn name(&self) -> &'static str {
        TOOL_SEARCH_TOOL_NAME
    }
    fn definition(&self) -> ToolDefinition {
        tool_search_tool_definition()
    }
    fn risk(&self, _args: &Value, _workdir: &std::path::Path) -> Risk {
        Risk::Safe
    }
    fn plan_decision(&self, _args: &Value) -> PlanModeDecision {
        PlanModeDecision::AllowReadOnly
    }
    async fn call(&self, _args: Value, _ctx: &ToolCtx) -> Result<Outcome, String> {
        Err("tool_search is handled by the agent (MCP discovery access)".to_string())
    }
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new(tools: Vec<Arc<dyn Tool>>) -> Self {
        Self { tools }
    }

    pub fn with_builtins(workdir: PathBuf, tasks_enabled: bool) -> Self {
        let mut tools: Vec<Arc<dyn Tool>> = vec![
            Arc::new(BashTool),
            Arc::new(ExecuteCodeTool::new(workdir)),
            Arc::new(SkillTool),
            Arc::new(ToolSearchTool),
        ];
        if tasks_enabled {
            tools.push(Arc::new(TasksTool));
        }
        Self { tools }
    }

    pub fn tools(&self) -> &[Arc<dyn Tool>] {
        &self.tools
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools.iter().map(|tool| tool.definition()).collect()
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.iter().find(|tool| tool.name() == name).cloned()
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<ToolDefinition> {
        let q = query.to_ascii_lowercase();
        let mut hits: Vec<ToolDefinition> = self
            .tools
            .iter()
            .map(|t| t.definition())
            .filter(|d| {
                d.function.name.to_ascii_lowercase().contains(&q)
                    || d.function.description.to_ascii_lowercase().contains(&q)
            })
            .collect();
        hits.truncate(limit.max(1));
        hits
    }

    pub async fn call(&self, name: &str, args: Value, ctx: &ToolCtx) -> Result<Outcome, String> {
        let tool = self
            .get(name)
            .ok_or_else(|| format!("unknown tool: {name}"))?;
        tool.call(args, ctx).await
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::llm::ToolDefinition;

    struct Echo;

    #[async_trait]
    impl Tool for Echo {
        fn name(&self) -> &'static str {
            "echo"
        }
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                kind: "function".to_string(),
                function: crate::llm::FunctionDefinition {
                    name: "echo".to_string(),
                    description: "echo".to_string(),
                    parameters: serde_json::json!({}),
                },
            }
        }
        fn risk(&self, _args: &Value, _workdir: &std::path::Path) -> Risk {
            Risk::Safe
        }
        fn plan_decision(&self, _args: &Value) -> PlanModeDecision {
            PlanModeDecision::AllowReadOnly
        }
        async fn call(&self, args: Value, _ctx: &ToolCtx) -> Result<Outcome, String> {
            Ok(Outcome::ok(args["text"].as_str().unwrap_or("")))
        }
    }

    #[tokio::test]
    async fn registry_dispatches_and_rejects_unknown_tools() {
        let registry = ToolRegistry::new(vec![Arc::new(Echo)]);
        let (_tx, rx) = watch::channel(false);
        let ctx = ToolCtx {
            workdir: PathBuf::from("/tmp"),
            cancel: rx,
            timeout: Duration::from_secs(1),
            max_output_bytes: 100,
        };
        let result = registry
            .call("echo", serde_json::json!({"text": "ok"}), &ctx)
            .await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap().text, "ok");
        assert!(registry.call("missing", Value::Null, &ctx).await.is_err());
    }

    #[test]
    fn registry_search_matches_name_and_description() {
        let registry = ToolRegistry::new(vec![Arc::new(Echo)]);
        assert_eq!(registry.search("ech", 10).len(), 1);
        assert!(registry.search("nope", 10).is_empty());
    }

    #[test]
    fn builtin_registry_includes_tool_search() {
        let registry = ToolRegistry::with_builtins(PathBuf::from("/tmp"), false);
        assert!(registry.get(TOOL_SEARCH_TOOL_NAME).is_some());
        assert!(registry.get(TASKS_TOOL_NAME).is_none());
        let with_tasks = ToolRegistry::with_builtins(PathBuf::from("/tmp"), true);
        assert!(with_tasks.get(TASKS_TOOL_NAME).is_some());
    }

    #[test]
    fn bash_risk_classification_is_preserved() {
        let bash = BashTool;
        assert!(matches!(
            bash.risk(
                &serde_json::json!({"command": "sudo rm -rf /tmp/x"}),
                PathBuf::from("/tmp").as_path()
            ),
            Risk::High { .. }
        ));
        assert_eq!(
            bash.risk(
                &serde_json::json!({"command": "printf ok"}),
                PathBuf::from("/tmp").as_path()
            ),
            Risk::Safe
        );
    }
}
