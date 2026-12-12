mod plan_mode;
mod risk;
#[cfg(test)]
mod tests;

use crate::tool::ToolKind;

/// Risk classification for a tool invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandRisk {
    Safe,
    HighRisk { reason: &'static str },
}

/// Decision for Plan Mode command classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanModeDecision {
    AllowReadOnly,
    BlockMutation { reason: String },
}

/// Inspects a `bash` command or `execute_code` Python snippet for high-risk or destructive
/// patterns that should always require explicit user confirmation, even in auto-approve mode.
pub fn classify_command_risk(kind: ToolKind, payload: &str) -> CommandRisk {
    let lower = payload.to_ascii_lowercase();

    match kind {
        ToolKind::Bash => risk::classify_bash_risk(&lower),
        ToolKind::ExecuteCode => risk::classify_python_risk(&lower),
    }
}

/// Classifies a command for Plan Mode enforcement.
/// Returns `AllowReadOnly` for safe read-only commands, `BlockMutation` otherwise.
pub fn classify_plan_mode_command(kind: ToolKind, payload: &str) -> PlanModeDecision {
    let lower = payload.to_ascii_lowercase();

    // High-risk check first (fail-closed): if the command is high-risk, block it.
    if let CommandRisk::HighRisk { reason } = classify_command_risk(kind, payload) {
        return PlanModeDecision::BlockMutation {
            reason: format!("Blocked in Plan Mode: {reason}"),
        };
    }

    // `execute_code` is always blocked in Plan Mode.
    if kind == ToolKind::ExecuteCode {
        return PlanModeDecision::BlockMutation {
            reason: "execute_code is disabled in Plan Mode. Use read-only bash commands (rg, cat, ls, git, etc.) to inspect the codebase.".to_string(),
        };
    }

    // For bash, check against the read-only allowlist.
    plan_mode::classify_bash_plan_mode(&lower)
}

/// Returns `true` if an environment variable name looks like a secret/credential
/// and should be scrubbed from tool child processes.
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

/// Returns the list of currently set sensitive environment variable names to remove
/// when spawning a child process.
pub fn sensitive_env_vars_to_scrub() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|name| is_sensitive_env_var(name))
        .collect()
}
