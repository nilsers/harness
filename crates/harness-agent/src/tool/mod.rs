pub mod ipc;
pub mod jobs;
#[cfg(test)]
mod proptest;
mod python;
pub(super) mod subprocess;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) fn async_env_mutex() -> &'static tokio::sync::Mutex<()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    &LOCK
}

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::llm::{FunctionDefinition, ToolDefinition};
use crate::session::unix_now;

pub use jobs::JobRegistry;
pub use python::PythonSession;
#[cfg(test)]
pub use subprocess::execute_bash;
#[cfg(test)]
pub use subprocess::execute_code;
pub use subprocess::{execute_bash_with_options, BashExecOptions};

/// Returns the largest index `<= max_bytes` that is a valid UTF-8 char boundary.
pub(crate) fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

pub const BASH_TOOL_NAME: &str = "bash";
pub const PYTHON_TOOL_NAME: &str = "execute_code";
pub const SKILL_TOOL_NAME: &str = "skill";
pub const TASKS_TOOL_NAME: &str = "tasks";
pub const TOOL_SEARCH_TOOL_NAME: &str = "tool_search";
pub use crate::config::DEFAULT_TIMEOUT_SECS;
pub use harness_code::process::MAX_TIMEOUT_SECS;
pub const SHELL_FOREGROUND_DEFAULT_SECS: u64 = 120;
pub const SHELL_FOREGROUND_CAP_SECS: u64 = 600;
pub const WEB_FETCH_DEFAULT_SECS: u64 = 30;
pub const WEB_FETCH_CAP_SECS: u64 = 120;
pub fn resolve_shell_foreground_timeout(requested: Option<u64>) -> u64 {
    match requested {
        None | Some(0) => SHELL_FOREGROUND_DEFAULT_SECS,
        Some(v) => v.min(SHELL_FOREGROUND_CAP_SECS),
    }
}
pub fn resolve_background_job_timeout(requested: Option<u64>) -> Option<u64> {
    match requested {
        None | Some(0) => None,
        Some(v) => Some(v),
    }
}
pub fn resolve_web_fetch_timeout(requested: Option<u64>) -> Result<u64, &'static str> {
    match requested {
        None => Ok(WEB_FETCH_DEFAULT_SECS),
        Some(0) => Err("timeout must be > 0"),
        Some(v) => Ok(v.min(WEB_FETCH_CAP_SECS)),
    }
}
#[cfg(test)]
mod timeout_tests {
    use super::*;
    #[test]
    fn shell_default_cap_zero() {
        assert_eq!(resolve_shell_foreground_timeout(None), 120);
        assert_eq!(resolve_shell_foreground_timeout(Some(0)), 120);
        assert_eq!(resolve_shell_foreground_timeout(Some(10_000)), 600);
    }
    #[test]
    fn bg_zero_no_deadline() {
        assert_eq!(resolve_background_job_timeout(Some(0)), None);
        assert_eq!(resolve_background_job_timeout(Some(45)), Some(45));
    }
    #[test]
    fn web_default_cap_zero_rejected() {
        assert_eq!(resolve_web_fetch_timeout(None), Ok(30));
        assert_eq!(resolve_web_fetch_timeout(Some(999)), Ok(120));
        assert!(resolve_web_fetch_timeout(Some(0)).is_err());
    }
}
pub const MAX_SPILL_BYTES: usize = 10 * 1024 * 1024;

/// Extract a spill log path already embedded in a truncated/offloaded tool output.
pub fn extract_existing_spill_path(content: &str) -> Option<&str> {
    if let Some(after) = content.split("offloaded to ").nth(1) {
        let path = after.split(" (").next()?.trim();
        if !path.is_empty() {
            return Some(path);
        }
    }
    for marker in ["; full output: ", "[full output: "] {
        if let Some(after) = content.split(marker).nth(1) {
            let path = after.split(']').next()?.trim();
            if !path.is_empty() {
                return Some(path);
            }
        }
    }
    None
}

static SPILL_LOG_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn spill_log_dir() -> PathBuf {
    std::env::temp_dir().join("harness-logs")
}

pub fn next_spill_log_path(label: &str) -> Option<PathBuf> {
    let dir = spill_log_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let ts = unix_now();
    let pid = std::process::id();
    let seq = SPILL_LOG_COUNTER.fetch_add(1, Ordering::Relaxed);
    let safe_label: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    Some(dir.join(format!("{ts}-{pid}-{seq}-{safe_label}.log")))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolKind {
    Bash,
    Skill,
    Tasks,
    ToolSearch,
    #[default]
    ExecuteCode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum ToolRoute {
    Builtin(ToolKind),
    Mcp {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        wire_name: String,
        server: String,
        tool: String,
    },
}

#[derive(Deserialize)]
enum ToolRouteTagged {
    Builtin(ToolKind),
    Mcp {
        #[serde(default)]
        wire_name: String,
        server: String,
        tool: String,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ToolRouteCompat {
    Legacy(ToolKind),
    Tagged(ToolRouteTagged),
}

impl<'de> Deserialize<'de> for ToolRoute {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match ToolRouteCompat::deserialize(deserializer)? {
            ToolRouteCompat::Legacy(kind) => Ok(ToolRoute::Builtin(kind)),
            ToolRouteCompat::Tagged(ToolRouteTagged::Builtin(kind)) => Ok(ToolRoute::Builtin(kind)),
            ToolRouteCompat::Tagged(ToolRouteTagged::Mcp {
                wire_name,
                server,
                tool,
            }) => Ok(ToolRoute::Mcp {
                wire_name,
                server,
                tool,
            }),
        }
    }
}

impl Default for ToolRoute {
    fn default() -> Self {
        ToolRoute::Builtin(ToolKind::default())
    }
}

impl ToolRoute {
    pub fn mcp(
        wire_name: impl Into<String>,
        server: impl Into<String>,
        tool: impl Into<String>,
    ) -> Self {
        ToolRoute::Mcp {
            wire_name: wire_name.into(),
            server: server.into(),
            tool: tool.into(),
        }
    }

    pub fn display_name(&self) -> String {
        match self {
            ToolRoute::Builtin(kind) => kind.name().to_string(),
            ToolRoute::Mcp {
                wire_name,
                server,
                tool,
            } => {
                if wire_name.is_empty() {
                    format!("mcp_{server}_{tool}")
                } else {
                    wire_name.clone()
                }
            }
        }
    }

    pub fn human_label(&self) -> String {
        match self {
            ToolRoute::Builtin(kind) => kind.name().to_string(),
            ToolRoute::Mcp { server, tool, .. } => format!("{server} · {tool}"),
        }
    }

    pub fn builtin_kind(&self) -> Option<ToolKind> {
        match self {
            ToolRoute::Builtin(kind) => Some(*kind),
            ToolRoute::Mcp { .. } => None,
        }
    }
}

impl ToolKind {
    pub fn name(self) -> &'static str {
        match self {
            ToolKind::Bash => BASH_TOOL_NAME,
            ToolKind::Skill => SKILL_TOOL_NAME,
            ToolKind::Tasks => TASKS_TOOL_NAME,
            ToolKind::ToolSearch => TOOL_SEARCH_TOOL_NAME,
            ToolKind::ExecuteCode => PYTHON_TOOL_NAME,
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            BASH_TOOL_NAME => Some(ToolKind::Bash),
            SKILL_TOOL_NAME => Some(ToolKind::Skill),
            TASKS_TOOL_NAME => Some(ToolKind::Tasks),
            TOOL_SEARCH_TOOL_NAME => Some(ToolKind::ToolSearch),
            PYTHON_TOOL_NAME => Some(ToolKind::ExecuteCode),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskAction {
    Plan,
    Add,
    Start,
    Done,
    Skip,
    Fail,
    List,
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct TasksArgs {
    pub action: TaskAction,
    #[serde(default)]
    pub steps: Option<Vec<String>>,
    #[serde(default)]
    pub id: Option<usize>,
    #[serde(default)]
    pub next_id: Option<usize>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BashArgs {
    #[serde(alias = "code")]
    pub command: String,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub background: bool,
    #[serde(default)]
    pub job_timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ExecuteCodeArgs {
    #[serde(alias = "command")]
    pub code: String,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ToolSearchArgs {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default = "default_tool_search_limit")]
    pub limit: usize,
}

fn default_tool_search_limit() -> usize {
    20
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SkillArgs {
    pub skill_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    #[serde(default)]
    pub promoted_job_id: Option<u64>,
}

impl ToolOutput {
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
        let stdout = sanitize_terminal_output(&self.stdout);
        let stderr = sanitize_terminal_output(&self.stderr);
        if !stdout.is_empty() {
            out.push_str("--- stdout ---\n");
            out.push_str(&stdout);
            if !stdout.ends_with('\n') {
                out.push('\n');
            }
        }
        if !stderr.is_empty() {
            out.push_str("--- stderr ---\n");
            out.push_str(&stderr);
            if !stderr.ends_with('\n') {
                out.push('\n');
            }
        }
        if stdout.is_empty() && stderr.is_empty() {
            out.push_str("(no output)\n");
        }
        out
    }
}

pub fn format_timeout_hint(kind: ToolKind, requested_timeout_secs: u64) -> String {
    let effective = requested_timeout_secs.clamp(1, MAX_TIMEOUT_SECS);
    let clamped = requested_timeout_secs > MAX_TIMEOUT_SECS;
    match kind {
        ToolKind::Bash => {
            if clamped {
                format!(
                    "[timed out after {effective}s (requested {requested_timeout_secs}s, clamped to max {MAX_TIMEOUT_SECS}s); set background: true for commands exceeding {MAX_TIMEOUT_SECS}s]"
                )
            } else if effective >= MAX_TIMEOUT_SECS {
                format!(
                    "[timed out after {effective}s (max foreground timeout); set background: true for longer commands]"
                )
            } else {
                format!(
                    "[timed out after {effective}s; re-run with timeout_secs up to {MAX_TIMEOUT_SECS} or set background: true for longer commands]"
                )
            }
        }
        ToolKind::ExecuteCode => {
            if clamped {
                format!(
                    "[timed out after {effective}s (requested {requested_timeout_secs}s, clamped to max {MAX_TIMEOUT_SECS}s; Python session reset); use bash with background: true for commands exceeding {MAX_TIMEOUT_SECS}s]"
                )
            } else if effective >= MAX_TIMEOUT_SECS {
                format!(
                    "[timed out after {effective}s (max timeout; Python session reset); use bash with background: true for longer commands]"
                )
            } else {
                format!(
                    "[timed out after {effective}s (Python session reset); re-run with timeout_secs up to {MAX_TIMEOUT_SECS}, or use bash with background: true for longer commands]"
                )
            }
        }
        _ => format!("[timed out after {effective}s]"),
    }
}

pub fn inject_timeout_hint(
    formatted: String,
    kind: ToolKind,
    requested_timeout_secs: u64,
) -> String {
    let hint = format_timeout_hint(kind, requested_timeout_secs);
    if let Some(rest) = formatted.strip_prefix("status: timed_out\n") {
        format!("status: timed_out\n{hint}\n{rest}")
    } else if formatted == "status: timed_out" {
        format!("status: timed_out\n{hint}\n")
    } else if formatted.is_empty() {
        format!("{hint}\n")
    } else {
        format!("{hint}\n{formatted}")
    }
}

pub fn tool_definitions() -> Vec<ToolDefinition> {
    tool_definitions_for(true)
}

pub fn tool_definitions_for(tasks_enabled: bool) -> Vec<ToolDefinition> {
    let mut defs = vec![
        bash_tool_definition(),
        execute_code_tool_definition(),
        skill_tool_definition(),
        tool_search_tool_definition(),
    ];
    if tasks_enabled {
        defs.push(tasks_tool_definition());
    }
    defs
}

pub fn tool_search_tool_definition() -> ToolDefinition {
    ToolDefinition {
        kind: "function".to_string(),
        function: FunctionDefinition {
            name: TOOL_SEARCH_TOOL_NAME.to_string(),
            description: "Search connected MCP tools and inspect their schemas. Returns matching tool names, descriptions, and input schemas.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Text to match against server, tool, or description."},
                    "name": {"type": "string", "description": "Exact MCP wire name to inspect."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20}
                },
                "anyOf": [{"required": ["query"]}, {"required": ["name"]}]
            }),
        },
    }
}

pub fn tasks_tool_definition() -> ToolDefinition {
    ToolDefinition {
        kind: "function".to_string(),
        function: FunctionDefinition {
            name: TASKS_TOOL_NAME.to_string(),
            description: "Manage a durable per-session checklist stored outside context in \
                          ~/.harness/tasks/<session-id>.md. Use `plan` once to set steps, \
                          `start` to begin a step, `done` (with optional `next_id`) to finish and \
                          advance in one call, `skip` or `fail` with an optional `note`, `add` to \
                          append steps, `list` to view all steps, and `clear` when done to reset."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["plan", "add", "start", "done", "skip", "fail", "list", "clear"],
                        "description": "Task operation to perform."
                    },
                    "steps": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Step titles for `plan` or `add`."
                    },
                    "id": {
                        "type": "integer",
                        "description": "Task ID for `start`, `done`, `skip`, or `fail`."
                    },
                    "next_id": {
                        "type": "integer",
                        "description": "Optional next task ID to mark in-progress on `done` or `skip`."
                    },
                    "note": {
                        "type": "string",
                        "description": "Optional single-line note for `skip` or `fail`."
                    }
                },
                "required": ["action"]
            }),
        },
    }
}

pub fn bash_tool_definition() -> ToolDefinition {
    ToolDefinition {
        kind: "function".to_string(),
        function: FunctionDefinition {
            name: BASH_TOOL_NAME.to_string(),
            description: "Execute a shell command via `bash -c`. Use for files, git, searching, \
                          builds, tests, and managing processes. Returns exit code, stdout, \
                          stderr, and whether execution timed out. For long-running commands set \
                          `background: true` to start a detached job and get its id immediately; \
                          then inspect it with `harness jobs list|log <id>|wait <id>|kill <id>`. \
                          Guidelines: prefer `rg` over `grep` for codebase search; use \
                          `sed -n 'A,Bp'` to page through large files instead of `cat`; prefer \
                          `git apply` or heredocs for file edits over ad-hoc rewriting."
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
                        "description": format!(
                            "Optional execution timeout in seconds (default {DEFAULT_TIMEOUT_SECS}, max {MAX_TIMEOUT_SECS})."
                        )
                    },
                    "background": {
                        "type": "boolean",
                        "default": false,
                        "description": "Start the command as a detached background job and return immediately with its job id, pid, and log path. Use `harness jobs wait <id> --timeout N` to block until it finishes."
                    },
                    "job_timeout_secs": {
                        "type": "integer",
                        "description": "Optional wall-clock timeout for a background job (default 3600, max 86400). Ignored unless `background` is true."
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
                          imports persist across calls until reset or timeout). Preloaded `h.code` \
                          provides one-shot structural code intelligence: call \
                          `h.code.explore(query)` FIRST for flows/architecture (returns call paths \
                          + verbatim slices in one call) or `h.code.impact(target)` FIRST for \
                          blast radius; also `callers`, `callees`, `show('path:symbol')`, \
                          `references`, `definition`, `outline`, `search` (inspect `.data` or \
                          `.summary()`, and do not re-read returned files via bash). Also use for \
                          computation, data processing, structured transforms, and \
                          `h.attach_image(path)` to inspect an image visually. Guidelines: batch \
                          related queries in one Python call instead of splitting across turns."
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
                        "description": format!(
                            "Optional execution timeout in seconds (default {DEFAULT_TIMEOUT_SECS}, max {MAX_TIMEOUT_SECS})."
                        )
                    }
                },
                "required": ["code"]
            }),
        },
    }
}

pub fn skill_tool_definition() -> ToolDefinition {
    ToolDefinition {
        kind: "function".to_string(),
        function: FunctionDefinition {
            name: SKILL_TOOL_NAME.to_string(),
            description: "Load a skill by its exact ID from the available-skills list. \
                          Returns the skill instructions and resource paths. Use when a task \
                          matches a skill description. Skills marked disable-model-invocation \
                          are not advertised; use the explicit /skills command for those."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "skill_id": {
                        "type": "string",
                        "description": "The exact skill ID from the available-skills list."
                    }
                },
                "required": ["skill_id"]
            }),
        },
    }
}

pub fn truncate_output(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    if max_bytes < 64 {
        let end = floor_char_boundary(text, max_bytes);
        return text[..end].to_string();
    }

    let head_budget = max_bytes / 2;
    let tail_budget = max_bytes - head_budget;

    let head_end = floor_char_boundary(text, head_budget);

    let mut tail_start = floor_char_boundary(text, text.len() - tail_budget.min(text.len()));
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }

    let omitted = tail_start.saturating_sub(head_end);
    format!(
        "{}\n... [truncated {} bytes; re-run with narrower output to retrieve the rest, \
e.g. `sed -n 'A,Bp' <file>`, or pipe through `head`/`tail`] ...\n{}",
        &text[..head_end],
        omitted,
        &text[tail_start..]
    )
}

pub fn truncate_output_with_spill(text: &str, max_bytes: usize, label: &str) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let spill_path = next_spill_log_path(label).and_then(|path| {
        let cap_end = floor_char_boundary(text, MAX_SPILL_BYTES);
        std::fs::write(&path, &text[..cap_end]).ok().map(|()| path)
    });
    if max_bytes < 64 {
        return truncate_output(text, max_bytes);
    }

    let head_budget = max_bytes / 2;
    let tail_budget = max_bytes - head_budget;

    let head_end = floor_char_boundary(text, head_budget);

    let mut tail_start = floor_char_boundary(text, text.len() - tail_budget.min(text.len()));
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }

    let omitted = tail_start.saturating_sub(head_end);
    if let Some(path) = spill_path {
        format!(
            "{}\n... [truncated {} bytes; full output: {}] ...\n{}",
            &text[..head_end],
            omitted,
            path.display(),
            &text[tail_start..]
        )
    } else {
        truncate_output(text, max_bytes)
    }
}

/// Strips ANSI escape sequences (CSI, OSC, and simple ESC codes) and collapses
/// carriage-return (`\r`) progress overwrites while preserving UTF-8 and `\n`.
pub fn sanitize_terminal_output(text: &str) -> Cow<'_, str> {
    if !text.contains('\x1b') && !text.contains('\r') {
        return Cow::Borrowed(text);
    }
    let no_ansi = strip_ansi_escapes(text);
    Cow::Owned(collapse_carriage_returns(&no_ansi))
}

fn strip_ansi_escapes(text: &str) -> String {
    if !text.contains('\x1b') {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    let mut copy_start = 0;

    while i < len {
        if bytes[i] != 0x1b {
            i += 1;
            continue;
        }
        out.push_str(&text[copy_start..i]);
        i += 1;
        if i >= len {
            copy_start = i;
            break;
        }
        match bytes[i] {
            b'[' => {
                // CSI: ESC [ params (0x30..=0x3F)* intermediates (0x20..=0x2F)* final (0x40..=0x7E)
                i += 1;
                while i < len && (0x20..=0x3F).contains(&bytes[i]) {
                    i += 1;
                }
                if i < len && (0x40..=0x7E).contains(&bytes[i]) {
                    i += 1;
                }
            }
            b']' => {
                // OSC: ESC ] ... (BEL or ESC \)
                i += 1;
                while i < len {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == 0x1b && i + 1 < len && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            }
            b'(' | b')' | b'*' | b'+' => {
                // Character set designation: ESC ( <ascii-byte>
                i += 1;
                if i < len && bytes[i].is_ascii() {
                    i += 1;
                }
            }
            b if (0x40..=0x7E).contains(&b) => {
                // 2-byte ESC sequence (e.g. ESC =, ESC >, ESC M)
                i += 1;
            }
            _ => {
                // Lone/unrecognized ESC: drop just the ESC byte
            }
        }
        copy_start = i;
    }

    if copy_start < len {
        out.push_str(&text[copy_start..]);
    }
    out
}

fn collapse_carriage_returns(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_string();
    }
    let normalized = text.replace("\r\n", "\n");
    if !normalized.contains('\r') {
        return normalized;
    }

    let mut out = String::with_capacity(normalized.len());
    for segment in normalized.split_inclusive('\n') {
        let (line, has_nl) = match segment.strip_suffix('\n') {
            Some(l) => (l, true),
            None => (segment, false),
        };
        if line.contains('\r') {
            let kept = line
                .rsplit('\r')
                .find(|part| !part.is_empty())
                .unwrap_or("");
            out.push_str(kept);
        } else {
            out.push_str(line);
        }
        if has_nl {
            out.push('\n');
        }
    }
    out
}
