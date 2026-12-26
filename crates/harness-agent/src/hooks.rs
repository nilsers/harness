#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::while_let_on_iterator
)]
//! User-configured lifecycle hooks (`~/.harness/hooks.json`), never loaded
//!
//! Events fire at agent lifecycle points: `SessionStart` when the agent
//! starts, `PreToolUse` before every tool execution (bash, execute_code,
//! MCP), `PostToolUse` after each completes, and `Stop` when the assistant
//! finishes a reply with no pending tool calls. Each hook is a shell command
//! that receives a JSON event object on stdin.
//!
//! `PreToolUse` is the only blocking event and follows a two-level exit
//! convention: exit code 2 blocks the tool call and the hook's stderr (or
//! stdout) is returned to the model as the reason; any other non-zero exit
//! is a warning that is logged but never stops execution. Observational
//! events never fail a turn.
//!
//! ```json
//! {
//!   "hooks": {
//!     "SessionStart": [{"command": "~/.harness/hooks/notify.sh"}],
//!     "PreToolUse":  [{"command": "~/.harness/hooks/check.sh", "timeout_s": 10}],
//!     "PostToolUse": ["~/.harness/hooks/log.sh"],
//!     "Stop":        ["~/.harness/hooks/notify.sh"]
//!   }
//! }
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub const DEFAULT_HOOK_TIMEOUT_SECS: u64 = 15;
pub const MAX_HOOK_TIMEOUT_SECS: u64 = 120;
pub const MIN_HOOK_TIMEOUT_SECS: u64 = 1;
const MAX_HOOK_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_REASON_CHARS: usize = 1000;

/// Exit code that makes a `PreToolUse` hook block the tool call.
const BLOCK_EXIT_CODE: i32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookEvent {
    SessionStart,
    PreToolUse {
        tool_name: String,
        tool_input: String,
    },
    PostToolUse {
        tool_name: String,
        tool_input: String,
        tool_response: String,
        exit_code: Option<i32>,
        duration_ms: u64,
    },
    Stop {
        last_assistant_message: String,
    },
}

impl HookEvent {
    fn name(&self) -> &'static str {
        match self {
            HookEvent::SessionStart => "SessionStart",
            HookEvent::PreToolUse { .. } => "PreToolUse",
            HookEvent::PostToolUse { .. } => "PostToolUse",
            HookEvent::Stop { .. } => "Stop",
        }
    }

    fn payload(&self, session_id: &str, workdir: &Path) -> serde_json::Value {
        let mut event = serde_json::Map::new();
        event.insert("hook_event_name".into(), serde_json::json!(self.name()));
        event.insert("session_id".into(), serde_json::json!(session_id));
        event.insert(
            "cwd".into(),
            serde_json::json!(workdir.display().to_string()),
        );
        match self {
            HookEvent::SessionStart => {}
            HookEvent::PreToolUse {
                tool_name,
                tool_input,
            } => {
                event.insert("tool_name".into(), serde_json::json!(tool_name));
                event.insert("tool_input".into(), parse_json_or_string(tool_input));
            }
            HookEvent::PostToolUse {
                tool_name,
                tool_input,
                tool_response,
                exit_code,
                duration_ms,
            } => {
                event.insert("tool_name".into(), serde_json::json!(tool_name));
                event.insert("tool_input".into(), parse_json_or_string(tool_input));
                event.insert("tool_response".into(), parse_json_or_string(tool_response));
                event.insert("exit_code".into(), serde_json::json!(exit_code));
                event.insert("duration_ms".into(), serde_json::json!(duration_ms));
            }
            HookEvent::Stop {
                last_assistant_message,
            } => {
                event.insert(
                    "last_assistant_message".into(),
                    serde_json::json!(last_assistant_message),
                );
            }
        }
        serde_json::Value::Object(event)
    }
}

fn parse_json_or_string(raw: &str) -> serde_json::Value {
    serde_json::from_str(raw).unwrap_or_else(|_| serde_json::Value::String(raw.to_string()))
}

/// What a hook process did.
enum HookOutcome {
    Timeout,
    SpawnFailed(String),
    Exit {
        code: i32,
        stdout: String,
        stderr: String,
    },
}

#[derive(Debug, Clone)]
pub struct HookSpec {
    pub command: String,
    pub timeout_secs: u64,
}

impl HookSpec {
    fn from_entry(entry: &HookEntry) -> Option<Self> {
        let command = entry.command.trim();
        if command.is_empty() {
            return None;
        }
        let timeout_secs = entry
            .timeout_s
            .map(|t| {
                let secs = t.round() as u64;
                secs.clamp(MIN_HOOK_TIMEOUT_SECS, MAX_HOOK_TIMEOUT_SECS)
            })
            .unwrap_or(DEFAULT_HOOK_TIMEOUT_SECS);
        Some(HookSpec {
            command: command.to_string(),
            timeout_secs,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct HookRegistry {
    specs: BTreeMap<&'static str, Vec<HookSpec>>,
    session_id: String,
}

impl HookRegistry {
    pub fn load() -> Self {
        let path = hooks_config_path();
        let raw = std::fs::read(&path).ok();
        let parsed: HooksConfig = raw
            .as_ref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .unwrap_or_default();
        let mut specs: BTreeMap<&'static str, Vec<HookSpec>> = BTreeMap::new();
        for name in EVENT_NAMES {
            if let Some(list) = parsed.hooks.as_ref().and_then(|h| h.get(name)) {
                let normalized = normalize_specs(list);
                if !normalized.is_empty() {
                    specs.insert(name, normalized);
                }
            }
        }
        Self {
            specs,
            session_id: new_session_id(),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }

    /// Run the hook for `event`. For `PreToolUse` the first hook exiting
    /// with code 2 blocks the call with its output as the reason; every
    /// other outcome is a warning that is logged and never fails a turn.
    pub async fn run_event(&self, event: &HookEvent, workdir: &Path) -> Option<String> {
        let list = self.specs.get(event.name())?;
        if list.is_empty() {
            return None;
        }
        let body = event.payload(&self.session_id, workdir).to_string();
        let can_block = matches!(event, HookEvent::PreToolUse { .. });
        for spec in list {
            let outcome = run_hook(spec, &body, workdir).await;
            match classify(&outcome, spec.timeout_secs) {
                HookVerdict::Ok => {}
                HookVerdict::Warn(reason) => warn(event.name(), &reason),
                HookVerdict::Block(reason) => {
                    if can_block {
                        return Some(reason);
                    }
                    warn(event.name(), &reason);
                }
            }
        }
        None
    }
}

enum HookVerdict {
    Ok,
    /// Logged and ignored; never blocks.
    Warn(String),
    /// Only produced for blocking events.
    Block(String),
}

fn classify(outcome: &HookOutcome, timeout_secs: u64) -> HookVerdict {
    match outcome {
        HookOutcome::Timeout => HookVerdict::Warn(format!("hook timed out after {timeout_secs}s")),
        HookOutcome::SpawnFailed(err) => HookVerdict::Warn(format!("hook could not run ({err})")),
        HookOutcome::Exit {
            code,
            stdout,
            stderr,
        } => match *code {
            0 => HookVerdict::Ok,
            BLOCK_EXIT_CODE => HookVerdict::Block(refusal_reason(*code, stdout, stderr)),
            other => HookVerdict::Warn(format!("hook exited with status {other}")),
        },
    }
}

fn warn(event: &str, reason: &str) {
    crate::debug_log::log("hook.warning", &format!("event={event} reason={reason}"));
}

async fn run_hook(spec: &HookSpec, body: &str, workdir: &Path) -> HookOutcome {
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(&spec.command)
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return HookOutcome::SpawnFailed(err.to_string()),
    };
    let mut pg_guard = harness_code::process::ProcessGroupKillGuard::new(child.id());
    let mut stdin = child.stdin.take();
    let body_bytes = body.as_bytes().to_vec();
    let timeout = Duration::from_secs(spec.timeout_secs.max(MIN_HOOK_TIMEOUT_SECS));

    let run_fut = async {
        if let Some(mut pipe) = stdin.take() {
            let _ = pipe.write_all(&body_bytes).await;
            let _ = pipe.shutdown().await;
            drop(pipe);
        }
        child.wait_with_output().await
    };

    match tokio::time::timeout(timeout, run_fut).await {
        Ok(Ok(output)) => {
            pg_guard.disarm();
            HookOutcome::Exit {
                code: output.status.code().unwrap_or(-1),
                stdout: bounded_string(&output.stdout),
                stderr: bounded_string(&output.stderr),
            }
        }
        Ok(Err(err)) => {
            pg_guard.disarm();
            HookOutcome::SpawnFailed(err.to_string())
        }
        Err(_) => {
            // Dropping `pg_guard` synchronously kills the entire process group
            // including any grandchildren spawned by the shell hook.
            drop(pg_guard);
            HookOutcome::Timeout
        }
    }
}

fn bounded_string(bytes: &[u8]) -> String {
    let take = bytes.len().min(MAX_HOOK_OUTPUT_BYTES);
    String::from_utf8_lossy(&bytes[..take]).trim().to_string()
}

fn refusal_reason(code: i32, stdout: &str, stderr: &str) -> String {
    let source = if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        return format!("hook exited with status {code}");
    };
    let mut chars = source.chars().take(MAX_REASON_CHARS);
    let mut out = String::new();
    while let Some(c) = chars.next() {
        out.push(c);
    }
    out
}

const EVENT_NAMES: [&str; 4] = ["SessionStart", "PreToolUse", "PostToolUse", "Stop"];

fn hooks_config_path() -> PathBuf {
    home_dir().join(".harness").join("hooks.json")
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn new_session_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:016x}", nanos ^ (std::process::id() as u128))
}

#[derive(Debug, Default, Deserialize)]
struct HooksConfig {
    #[serde(default)]
    hooks: Option<HookMap>,
}

type HookMap = BTreeMap<String, serde_json::Value>;

#[derive(Debug, Deserialize)]
struct HookEntry {
    #[serde(default)]
    command: String,
    #[serde(default)]
    timeout_s: Option<f64>,
}

fn normalize_specs(value: &serde_json::Value) -> Vec<HookSpec> {
    let items: Vec<serde_json::Value> = match value {
        serde_json::Value::String(s) if !s.trim().is_empty() => {
            vec![serde_json::Value::String(s.clone())]
        }
        serde_json::Value::Array(list) => list.clone(),
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for item in items {
        if let Some(cmd) = item.as_str() {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() {
                out.push(HookSpec {
                    command: trimmed.to_string(),
                    timeout_secs: DEFAULT_HOOK_TIMEOUT_SECS,
                });
            }
            continue;
        }
        let entry: HookEntry = match serde_json::from_value(item) {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        if let Some(spec) = HookSpec::from_entry(&entry) {
            out.push(spec);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("harness-hook-{tag}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn registry(event: &'static str, command: String) -> HookRegistry {
        HookRegistry {
            specs: BTreeMap::from([(
                event,
                vec![HookSpec {
                    command,
                    timeout_secs: 5,
                }],
            )]),
            session_id: "test-session".into(),
        }
    }

    fn script(dir: &Path, name: &str, body: &str) -> String {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        format!("sh {}", path.display())
    }

    #[test]
    fn normalize_specs_clamps_timeout_and_drops_invalid() {
        let value = serde_json::json!([
            {"command": "echo hi", "timeout_s": 5},
            {"command": "  ", "timeout_s": 5},
            {"command": "echo x", "timeout_s": 10000},
            {"command": "echo y", "timeout_s": "bad"},
            {"command": "echo z"}
        ]);
        let specs = normalize_specs(&value);
        assert_eq!(specs.len(), 3);
        assert_eq!(specs[0].command, "echo hi");
        assert_eq!(specs[0].timeout_secs, 5);
        assert_eq!(specs[1].timeout_secs, MAX_HOOK_TIMEOUT_SECS);
        assert_eq!(specs[2].command, "echo z");
        assert_eq!(specs[2].timeout_secs, DEFAULT_HOOK_TIMEOUT_SECS);
    }

    #[test]
    fn refusal_reason_prefers_stderr_and_truncates() {
        assert_eq!(refusal_reason(2, "out", "err"), "err");
        assert_eq!(refusal_reason(2, "out", ""), "out");
        assert_eq!(refusal_reason(2, "", ""), "hook exited with status 2");
        let long = "x".repeat(MAX_REASON_CHARS + 500);
        assert_eq!(
            refusal_reason(2, &long, "").chars().count(),
            MAX_REASON_CHARS
        );
    }

    #[test]
    fn classify_maps_exit_codes() {
        let ok = HookOutcome::Exit {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
        };
        assert!(matches!(classify(&ok, 5), HookVerdict::Ok));
        let block = HookOutcome::Exit {
            code: 2,
            stdout: String::new(),
            stderr: "nope".into(),
        };
        assert!(
            matches!(classify(&block, 5), HookVerdict::Block(refusal) if refusal == "nope"),
            "exit 2 must block"
        );
        let warn = HookOutcome::Exit {
            code: 1,
            stdout: String::new(),
            stderr: String::new(),
        };
        assert!(
            matches!(classify(&warn, 5), HookVerdict::Warn(refusal) if refusal == "hook exited with status 1"),
            "exit 1 must only warn"
        );
        assert!(matches!(
            classify(&HookOutcome::Timeout, 5),
            HookVerdict::Warn(_)
        ));
        assert!(matches!(
            classify(&HookOutcome::SpawnFailed("no sh".into()), 5),
            HookVerdict::Warn(_)
        ));
    }

    #[test]
    fn payload_is_valid_json_with_event_fields() {
        let dir = tmp_dir("payload");
        let event = HookEvent::PreToolUse {
            tool_name: "bash".into(),
            tool_input: r#"{"command": "ls", "timeout_secs": 30}"#.into(),
        };
        let payload = event.payload("sid", &dir);
        assert_eq!(payload["hook_event_name"], "PreToolUse");
        assert_eq!(payload["session_id"], "sid");
        assert_eq!(payload["tool_name"], "bash");
        assert_eq!(payload["tool_input"]["command"], "ls");
        let raw = HookEvent::PreToolUse {
            tool_name: "bash".into(),
            tool_input: "not json".into(),
        };
        let payload = raw.payload("sid", &dir);
        assert_eq!(payload["tool_input"], "not json");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pre_tool_use_exit_2_blocks_with_stderr_reason() {
        let tmp = tmp_dir("block");
        let path = script(
            &tmp,
            "check.sh",
            "#!/bin/sh\ncat > /dev/null\necho 'blocked by policy' >&2\nexit 2\n",
        );
        let reg = registry("PreToolUse", path);
        let event = HookEvent::PreToolUse {
            tool_name: "bash".into(),
            tool_input: r#"{"command": "rm -rf /"}"#.into(),
        };
        let reason = reg.run_event(&event, &tmp).await;
        assert_eq!(reason.as_deref(), Some("blocked by policy"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn pre_tool_use_exit_1_warns_and_allows() {
        let tmp = tmp_dir("warn");
        let path = script(&tmp, "check.sh", "#!/bin/sh\ncat > /dev/null\nexit 1\n");
        let reg = registry("PreToolUse", path);
        let event = HookEvent::PreToolUse {
            tool_name: "bash".into(),
            tool_input: "{}".into(),
        };
        assert!(reg.run_event(&event, &tmp).await.is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn observational_hooks_never_block() {
        let tmp = tmp_dir("observe");
        let path = script(&tmp, "log.sh", "#!/bin/sh\ncat > /dev/null\nexit 7\n");
        let reg = registry("PostToolUse", path);
        let event = HookEvent::PostToolUse {
            tool_name: "bash".into(),
            tool_input: "{}".into(),
            tool_response: "ok".into(),
            exit_code: Some(0),
            duration_ms: 5,
        };
        assert!(reg.run_event(&event, &tmp).await.is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn hook_receives_event_on_stdin() {
        let tmp = tmp_dir("stdin");
        let out = tmp.join("seen.json");
        let path = script(
            &tmp,
            "capture.sh",
            &format!("#!/bin/sh\ncat > {}\n", out.display()),
        );
        let reg = registry("SessionStart", path);
        reg.run_event(&HookEvent::SessionStart, &tmp).await;
        let seen: serde_json::Value = std::fs::read_to_string(&out)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        assert_eq!(seen["hook_event_name"], "SessionStart");
        assert_eq!(seen["session_id"], "test-session");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn string_shorthand_hooks_parse_and_observational_exit_2_does_not_short_circuit() {
        let specs = normalize_specs(&serde_json::json!(["echo one", {"command": "echo two"}]));
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].command, "echo one");
        assert_eq!(specs[1].command, "echo two");

        let tmp = tmp_dir("obs_exit2");
        let marker = tmp.join("second_ran");
        let first = script(&tmp, "first.sh", "#!/bin/sh\ncat > /dev/null\nexit 2\n");
        let second = script(
            &tmp,
            "second.sh",
            &format!("#!/bin/sh\ncat > /dev/null\ntouch {}\n", marker.display()),
        );
        let reg = HookRegistry {
            specs: BTreeMap::from([(
                "PostToolUse",
                vec![
                    HookSpec {
                        command: first,
                        timeout_secs: 5,
                    },
                    HookSpec {
                        command: second,
                        timeout_secs: 5,
                    },
                ],
            )]),
            session_id: "sid".into(),
        };
        let event = HookEvent::PostToolUse {
            tool_name: "bash".into(),
            tool_input: "{}".into(),
            tool_response: "ok".into(),
            exit_code: Some(0),
            duration_ms: 1,
        };
        assert!(reg.run_event(&event, &tmp).await.is_none());
        assert!(
            marker.exists(),
            "second observational hook must still run when first exits 2"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
