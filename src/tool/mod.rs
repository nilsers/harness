mod python;
mod subprocess;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::llm::{FunctionDefinition, ToolDefinition};

pub use python::PythonSession;
#[cfg(test)]
pub use subprocess::execute_bash;
#[cfg(test)]
pub use subprocess::execute_code;
pub use subprocess::{execute_bash_with_options, BashExecOptions};

pub const BASH_TOOL_NAME: &str = "bash";
pub const PYTHON_TOOL_NAME: &str = "execute_code";
pub const MAX_TIMEOUT_SECS: u64 = 300;

/// Discriminant for the two harness tools (`bash` vs `execute_code`).
/// Defaults to `ExecuteCode` so older saved sessions deserialize cleanly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolKind {
    Bash,
    #[default]
    ExecuteCode,
}

impl ToolKind {
    pub fn name(self) -> &'static str {
        match self {
            ToolKind::Bash => BASH_TOOL_NAME,
            ToolKind::ExecuteCode => PYTHON_TOOL_NAME,
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            BASH_TOOL_NAME => Some(ToolKind::Bash),
            PYTHON_TOOL_NAME => Some(ToolKind::ExecuteCode),
            _ => None,
        }
    }
}

/// Arguments accepted by the `bash` tool.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BashArgs {
    #[serde(alias = "code")]
    pub command: String,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Arguments accepted by the `execute_code` (Python 3) tool.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ExecuteCodeArgs {
    #[serde(alias = "command")]
    pub code: String,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Structured output returned from executing a tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
}

impl ToolOutput {
    /// Formats the execution result for the LLM `tool` message.
    pub fn format_for_llm(&self) -> String {
        let mut out = String::new();
        if self.timed_out {
            out.push_str("status: timed_out\n");
        } else {
            let code = self
                .exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "terminated_by_signal".to_string());
            out.push_str(&format!("exit_code: {code}\n"));
        }
        if !self.stdout.is_empty() {
            out.push_str("--- stdout ---\n");
            out.push_str(&self.stdout);
            if !self.stdout.ends_with('\n') {
                out.push('\n');
            }
        }
        if !self.stderr.is_empty() {
            out.push_str("--- stderr ---\n");
            out.push_str(&self.stderr);
            if !self.stderr.ends_with('\n') {
                out.push('\n');
            }
        }
        if self.stdout.is_empty() && self.stderr.is_empty() {
            out.push_str("(no output)\n");
        }
        out
    }
}

/// Returns the OpenAI function-calling schemas for both harness tools (`bash` + `execute_code`).
pub fn tool_definitions() -> Vec<ToolDefinition> {
    vec![bash_tool_definition(), execute_code_tool_definition()]
}

pub fn bash_tool_definition() -> ToolDefinition {
    ToolDefinition {
        kind: "function".to_string(),
        function: FunctionDefinition {
            name: BASH_TOOL_NAME.to_string(),
            description: "Execute a shell command via `bash -c`. Use for files, git, searching, \
                          builds, tests, and managing processes. Returns exit code, stdout, \
                          stderr, and whether execution timed out."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "The bash command to execute."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "description": "Optional execution timeout in seconds (default 30, max 300)."
                    }
                },
                "required": ["command"]
            }),
        },
    }
}

pub fn execute_code_tool_definition() -> ToolDefinition {
    ToolDefinition {
        kind: "function".to_string(),
        function: FunctionDefinition {
            name: PYTHON_TOOL_NAME.to_string(),
            description: "Execute Python 3 code in a persistent stateful session (variables and \
                          imports persist across calls until reset or timeout). Use for \
                          computation, data processing, structured transforms, and programmatic logic."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "description": "The Python 3 code to execute."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "description": "Optional execution timeout in seconds (default 30, max 300)."
                    }
                },
                "required": ["code"]
            }),
        },
    }
}

/// Truncates `text` to at most `max_bytes` using head + tail preservation on valid UTF-8 boundaries.
pub fn truncate_output(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    if max_bytes < 64 {
        let mut end = max_bytes.min(text.len());
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_string();
    }

    let head_budget = max_bytes / 2;
    let tail_budget = max_bytes - head_budget;

    let mut head_end = head_budget.min(text.len());
    while head_end > 0 && !text.is_char_boundary(head_end) {
        head_end -= 1;
    }

    let mut tail_start = text.len().saturating_sub(tail_budget);
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }

    let omitted = tail_start.saturating_sub(head_end);
    format!(
        "{}\n... [truncated {} bytes] ...\n{}",
        &text[..head_end],
        omitted,
        &text[tail_start..]
    )
}
