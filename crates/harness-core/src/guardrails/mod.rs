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
        ToolKind::Skill | ToolKind::Tasks => CommandRisk::Safe,
        ToolKind::ExecuteCode => risk::classify_python_risk(payload, workdir),
    }
}

pub fn classify_plan_mode_command(kind: ToolKind, payload: &str) -> PlanModeDecision {
    let lower = payload.to_ascii_lowercase();

    let risk = match kind {
        ToolKind::Bash => risk::classify_bash_risk(payload, Path::new(".")),
        ToolKind::Skill | ToolKind::Tasks => CommandRisk::Safe,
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

    if matches!(kind, ToolKind::Skill | ToolKind::Tasks) {
        return PlanModeDecision::AllowReadOnly;
    }

    plan_mode::classify_bash_plan_mode(&lower)
}

pub fn is_sensitive_env_var(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    const EXACT: &[&str] = &[
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GITLAB_TOKEN",
        "NPM_TOKEN",
        "PYPI_TOKEN",
        "CARGO_REGISTRY_TOKEN",
        "DOCKER_PASSWORD",
        "DATABASE_URL",
    ];
    if EXACT.contains(&upper.as_str()) {
        return true;
    }
    const SUFFIXES: &[&str] = &[
        "_API_KEY",
        "_SECRET",
        "_SECRET_KEY",
        "_ACCESS_TOKEN",
        "_AUTH_TOKEN",
        "_TOKEN",
        "_PASSWORD",
        "_PRIVATE_KEY",
    ];
    SUFFIXES.iter().any(|suffix| upper.ends_with(suffix))
}

pub fn sensitive_env_vars_to_scrub() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|name| is_sensitive_env_var(name))
        .collect()
}
