#![allow(clippy::unwrap_used, clippy::expect_used)]

//! User-configured lifecycle hooks (`~/.harness/hooks.json`), never loaded
//! from the working directory. Each hook is a shell command that receives a
//! JSON event object on stdin; `pre_bash` hooks can block a command by
//! exiting non-zero (their stderr or stdout becomes the refusal reason),
//! while other hooks are observational and never fail a turn.
//!
//! ```json
//! {
//!   "hooks": {
//!     "pre_bash":  [{"command": "~/.harness/hooks/check.sh", "timeout_s": 10}],
//!     "post_bash": ["~/.harness/hooks/log.sh"],
//!     "post_turn": ["~/.harness/hooks/notify.sh"]
//!   }
//! }
//! ```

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

#[derive(Debug, Clone)]
pub struct HookSpec {
    pub command: String,
    pub timeout_secs: u64,
}

#[derive(Debug, Clone)]
pub enum HookEvent {
    PreBash {
        command: String,
    },
    PostBash {
        command: String,
        exit_code: Option<i32>,
        duration_ms: u64,
        failed: bool,
    },
    PostTurn {
        text: String,
    },
}

impl HookEvent {
    fn name(&self) -> &'static str {
        match self {
            HookEvent::PreBash { .. } => "pre_bash",
            HookEvent::PostBash { .. } => "post_bash",
            HookEvent::PostTurn { .. } => "post_turn",
        }
    }

    fn payload(&self, workdir: &Path) -> serde_json::Value {
        match self {
            HookEvent::PreBash { command } => serde_json::json!({
                "event": "pre_bash",
                "command": command,
                "cwd": workdir.display().to_string(),
            }),
            HookEvent::PostBash {
                command,
                exit_code,
                duration_ms,
                failed,
            } => serde_json::json!({
                "event": "post_bash",
                "command": command,
                "cwd": workdir.display().to_string(),
                "exit_code": exit_code,
                "duration_ms": duration_ms,
                "failed": failed,
            }),
            HookEvent::PostTurn { text } => serde_json::json!({
                "event": "post_turn",
                "cwd": workdir.display().to_string(),
                "text": text,
            }),
        }
    }

    fn blocking(&self) -> bool {
        matches!(self, HookEvent::PreBash { .. })
    }
}

#[derive(Debug, Clone, Default)]
pub struct HookRegistry {
    specs: Vec<(&'static str, Vec<HookSpec>)>,
}

impl HookRegistry {
    /// Load hooks from the user's home directory only; project-local
    /// configuration is intentionally ignored so repositories cannot inject
    /// commands into the agent.
    pub fn load() -> Self {
        let path = hooks_config_path();
        let raw = std::fs::read(&path).ok();
        let parsed: HooksConfig = raw
            .as_ref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .unwrap_or_default();
        let mut specs = Vec::new();
        for event in ["pre_bash", "post_bash", "post_turn"] {
            if let Some(list) = parsed.hooks.as_ref().and_then(|h| h.get(event)) {
                let normalized = normalize_specs(list);
                if !normalized.is_empty() {
                    specs.push((event, normalized));
                }
            }
        }
        Self { specs }
    }

    /// Run all hooks configured for the event. For `pre_bash` the first
    /// non-zero exit returns its refusal reason; other hooks are observational.
    pub async fn run_event(&self, event: &HookEvent, workdir: &Path) -> Option<String> {
        let name = event.name();
        let (_name, list) = self.specs.iter().find(|(n, _)| *n == name)?;
        if list.is_empty() {
            return None;
        }
        let body = event.payload(workdir).to_string();
        let mut reason: Option<String> = None;
        for spec in list {
            match run_hook(spec, &body, workdir).await {
                HookOutcome::Timeout => {
                    if event.blocking() {
                        reason = Some(format!("hook timed out after {}s", spec.timeout_secs));
                        break;
                    }
                }
                HookOutcome::SpawnFailed(err) => {
                    if event.blocking() {
                        reason = Some(format!("hook could not run ({err})"));
                        break;
                    }
                }
                HookOutcome::Exit {
                    code,
                    stdout,
                    stderr,
                } => {
                    if event.blocking() {
                        reason = Some(refusal_reason(code, &stdout, &stderr));
                        break;
                    }
                }
            }
        }
        reason
    }
}

enum HookOutcome {
    Timeout,
    SpawnFailed(String),
    Exit {
        code: i32,
        stdout: String,
        stderr: String,
    },
}

async fn run_hook(spec: &HookSpec, body: &str, workdir: &Path) -> HookOutcome {
    let mut child = match Command::new("sh")
        .arg("-c")
        .arg(&spec.command)
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(err) => return HookOutcome::SpawnFailed(err.to_string()),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(body.as_bytes()).await;
    }
    let timeout = Duration::from_secs(spec.timeout_secs.max(MIN_HOOK_TIMEOUT_SECS));
    let outcome = tokio::time::timeout(timeout, async {
        let out = child.wait_with_output().await;
        match out {
            Ok(output) => HookOutcome::Exit {
                code: output.status.code().unwrap_or(-1),
                stdout: bounded_string(&output.stdout),
                stderr: bounded_string(&output.stderr),
            },
            Err(err) => HookOutcome::SpawnFailed(err.to_string()),
        }
    })
    .await;
    match outcome {
        Ok(outcome) => outcome,
        Err(_) => HookOutcome::Timeout,
    }
}

fn bounded_string(bytes: &[u8]) -> String {
    let take = bytes.len().min(MAX_HOOK_OUTPUT_BYTES);
    String::from_utf8_lossy(&bytes[..take]).trim().to_string()
}

fn refusal_reason(code: i32, stdout: &str, stderr: &str) -> String {
    if !stderr.is_empty() {
        return stderr.chars().take(1000).collect();
    }
    if !stdout.is_empty() {
        return stdout.chars().take(1000).collect();
    }
    format!("hook exited with status {code}")
}

#[derive(Debug, Default, Deserialize)]
struct HooksConfig {
    #[serde(default)]
    hooks: Option<HookMap>,
}

type HookMap = std::collections::BTreeMap<String, serde_json::Value>;

#[derive(Debug, Deserialize)]
struct HookEntry {
    #[serde(default)]
    command: String,
    #[serde(default)]
    timeout_s: Option<f64>,
}

fn normalize_specs(value: &serde_json::Value) -> Vec<HookSpec> {
    let items: Vec<serde_json::Value> = match value {
        serde_json::Value::String(s) if !s.trim().is_empty() => vec![serde_json::json!(s)],
        serde_json::Value::Array(list) => list.clone(),
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for item in items {
        let entry: HookEntry = match serde_json::from_value(item) {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let command = entry.command.trim().to_string();
        if command.is_empty() {
            continue;
        }
        let timeout_secs = entry
            .timeout_s
            .map(|t| {
                let secs = t.round() as u64;
                secs.clamp(MIN_HOOK_TIMEOUT_SECS, MAX_HOOK_TIMEOUT_SECS)
            })
            .unwrap_or(DEFAULT_HOOK_TIMEOUT_SECS);
        out.push(HookSpec {
            command,
            timeout_secs,
        });
    }
    out
}

fn hooks_config_path() -> PathBuf {
    home_dir().join(".harness").join("hooks.json")
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("harness-hook-{tag}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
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
    fn refusal_reason_prefers_stderr() {
        assert_eq!(refusal_reason(1, "out", "err"), "err");
        assert_eq!(refusal_reason(1, "out", ""), "out");
        assert_eq!(refusal_reason(2, "", ""), "hook exited with status 2");
    }

    #[tokio::test]
    async fn blocking_pre_bash_hook_can_refuse() {
        let tmp = tmp_dir("refuse");
        let script = tmp.join("check.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\ncat > /dev/null\necho 'blocked by policy' >&2\nexit 3\n",
        )
        .unwrap();
        let registry = HookRegistry {
            specs: vec![(
                "pre_bash",
                vec![HookSpec {
                    command: format!("sh {}", script.display()),
                    timeout_secs: 5,
                }],
            )],
        };
        let event = HookEvent::PreBash {
            command: "rm -rf /".to_string(),
        };
        let reason = registry.run_event(&event, &tmp).await;
        assert_eq!(reason.as_deref(), Some("blocked by policy"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn observational_hooks_never_fail_turns() {
        let tmp = tmp_dir("observe");
        let script = tmp.join("log.sh");
        std::fs::write(&script, "#!/bin/sh\ncat > /dev/null\nexit 7\n").unwrap();
        let registry = HookRegistry {
            specs: vec![(
                "post_bash",
                vec![HookSpec {
                    command: format!("sh {}", script.display()),
                    timeout_secs: 5,
                }],
            )],
        };
        let event = HookEvent::PostBash {
            command: "true".to_string(),
            exit_code: Some(0),
            duration_ms: 5,
            failed: false,
        };
        assert!(registry.run_event(&event, &tmp).await.is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
