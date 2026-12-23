mod plan_mode;
mod risk;
#[cfg(test)]
mod tests;
mod workspace;

use std::path::Path;

use crate::tool::ToolKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandRisk {
    Safe,
    HighRisk { reason: &'static str },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanModeDecision {
    AllowReadOnly,
    BlockMutation { reason: String },
}

pub fn classify_command_risk(kind: ToolKind, payload: &str, workdir: &Path) -> CommandRisk {
    match kind {
        ToolKind::Bash => risk::classify_bash_risk(payload, workdir),
        ToolKind::Skill | ToolKind::Tasks | ToolKind::ToolSearch => CommandRisk::Safe,
        ToolKind::ExecuteCode => risk::classify_python_risk(payload, workdir),
    }
}

pub fn classify_plan_mode_command(kind: ToolKind, payload: &str) -> PlanModeDecision {
    let lower = payload.to_ascii_lowercase();

    let risk = match kind {
        ToolKind::Bash => risk::classify_bash_risk(payload, Path::new(".")),
        ToolKind::Skill | ToolKind::Tasks | ToolKind::ToolSearch => CommandRisk::Safe,
        ToolKind::ExecuteCode => risk::classify_python_risk(payload, Path::new(".")),
    };
    if let CommandRisk::HighRisk { reason } = risk {
        return PlanModeDecision::BlockMutation {
            reason: format!("Blocked in Plan Mode: {reason}"),
        };
    }

    if kind == ToolKind::ExecuteCode {
        return PlanModeDecision::BlockMutation {
            reason: "execute_code is disabled in Plan Mode. Use read-only bash commands (rg, cat, ls, git, etc.) to inspect the codebase.".to_string(),
        };
    }

    if matches!(
        kind,
        ToolKind::Skill | ToolKind::Tasks | ToolKind::ToolSearch
    ) {
        return PlanModeDecision::AllowReadOnly;
    }

    plan_mode::classify_bash_plan_mode(&lower)
}

pub use harness_code::process::{is_sensitive_env_var, sensitive_env_vars_to_scrub};
