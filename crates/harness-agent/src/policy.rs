use serde_json::Value;

use crate::guardrails::{
    classify_command_risk, classify_plan_mode_command, CommandRisk, PlanModeDecision,
};
use crate::tool::ToolKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Risk {
    Safe,
    High { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionMode {
    Auto,
    Confirm,
    Plan,
    Yolo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approve,
    Decline,
}

pub struct Policy {
    pub mode: ExecutionMode,
    pub workdir: std::path::PathBuf,
}

impl Policy {
    pub fn new(mode: ExecutionMode, workdir: impl Into<std::path::PathBuf>) -> Self {
        Self {
            mode,
            workdir: workdir.into(),
        }
    }

    pub fn risk_for_tool(&self, tool: &dyn crate::registry::Tool, args: &Value) -> Risk {
        tool.risk(args, &self.workdir)
    }

    pub fn plan_decision_for_tool(
        &self,
        tool: &dyn crate::registry::Tool,
        args: &Value,
    ) -> PlanModeDecision {
        tool.plan_decision(args)
    }

    pub fn risk(&self, tool: ToolKind, args: &Value) -> Risk {
        let payload = args.to_string();
        match classify_command_risk(tool, &payload, &self.workdir) {
            CommandRisk::Safe => Risk::Safe,
            CommandRisk::HighRisk { reason } => Risk::High {
                reason: reason.to_string(),
            },
        }
    }

    pub fn decision(&self, risk: &Risk) -> Option<ApprovalDecision> {
        match self.mode {
            ExecutionMode::Yolo => Some(ApprovalDecision::Approve),
            ExecutionMode::Auto if matches!(risk, Risk::Safe) => Some(ApprovalDecision::Approve),
            ExecutionMode::Plan => None,
            _ => None,
        }
    }

    pub fn plan_decision(&self, tool: ToolKind, args: &Value) -> PlanModeDecision {
        classify_plan_mode_command(tool, &args.to_string())
    }

    pub fn is_plan(&self) -> bool {
        self.mode == ExecutionMode::Plan
    }
    pub fn is_yolo(&self) -> bool {
        self.mode == ExecutionMode::Yolo
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_mode_rejects_writes() {
        let policy = Policy::new(ExecutionMode::Plan, std::path::Path::new("/tmp"));
        let args = serde_json::json!({"command": "rm -rf /tmp/example"});
        assert!(matches!(
            policy.plan_decision(ToolKind::Bash, &args),
            PlanModeDecision::BlockMutation { .. }
        ));
    }

    #[test]
    fn auto_approves_only_safe_commands() {
        let policy = Policy::new(ExecutionMode::Auto, std::path::Path::new("/tmp"));
        let safe = serde_json::json!({"command": "printf ok"});
        let risky = serde_json::json!({"command": "sudo rm -rf /tmp/example"});
        assert_eq!(
            policy.decision(&policy.risk(ToolKind::Bash, &safe)),
            Some(ApprovalDecision::Approve)
        );
        assert_eq!(policy.decision(&policy.risk(ToolKind::Bash, &risky)), None);
    }
}
