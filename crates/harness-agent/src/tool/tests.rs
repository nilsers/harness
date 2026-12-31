#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use super::{
    execute_bash, execute_code, sanitize_terminal_output, tool_definitions, tool_definitions_for,
    truncate_output, PythonSession, ToolOutput,
};

#[tokio::test]
async fn executes_bash_command() {
    let dir = PathBuf::from(".");
    let output = execute_bash("echo hello_bash", &dir, 10, 4096)
        .await
        .unwrap();
    assert_eq!(output.exit_code, Some(0));
    assert!(!output.timed_out);
    assert_eq!(output.stdout.trim(), "hello_bash");
}

#[tokio::test]
async fn executes_successful_python_code() {
    let dir = PathBuf::from(".");
    let output = execute_code("print('hello_harness')", &dir, 10, 4096)
        .await
        .unwrap();
    assert_eq!(output.exit_code, Some(0));
    assert!(!output.timed_out);
    assert_eq!(output.stdout.trim(), "hello_harness");
    assert!(output.stderr.is_empty());
}

#[tokio::test]
async fn captures_stderr_and_nonzero_exit_code() {
    let dir = PathBuf::from(".");
    let output = execute_code(
        "import sys; print('err_msg', file=sys.stderr); sys.exit(42)",
        &dir,
        10,
        4096,
    )
    .await
    .expect("bash run");
    assert_eq!(output.exit_code, Some(42));
    assert!(!output.timed_out);
    assert_eq!(output.stderr.trim(), "err_msg");
}

#[tokio::test]
async fn enforces_timeout_and_kills_process() {
    let dir = PathBuf::from(".");
    let output = execute_code("import time; time.sleep(5)", &dir, 1, 4096)
        .await
        .unwrap();
    assert!(output.timed_out);
    assert_eq!(output.exit_code, None);
}

#[tokio::test]
async fn python_session_persists_state_and_recovers_after_timeout() {
    let mut session = PythonSession::new(PathBuf::from("."));

    let r1 = session.execute("x = 21", 10, 4096).await.unwrap();
    assert_eq!(r1.exit_code, Some(0));

    let r2 = session.execute("print(x * 2)", 10, 4096).await.unwrap();
    assert_eq!(r2.exit_code, Some(0));
    assert_eq!(r2.stdout.trim(), "42");

    let r3 = session
        .execute("import time; time.sleep(5)", 1, 4096)
        .await
        .unwrap();
    assert!(r3.timed_out);

    let r4 = session.execute("print('fresh')", 10, 4096).await.unwrap();
    assert_eq!(r4.exit_code, Some(0));
    assert_eq!(r4.stdout.trim(), "fresh");
}

#[test]
fn truncates_large_output_preserving_head_and_tail() {
    let input = format!("{}{}", "A".repeat(200), "Z".repeat(200));
    let truncated = truncate_output(&input, 100);
    assert!(truncated.starts_with("AAAA"));
    assert!(truncated.ends_with("ZZZZ"));
    assert!(truncated.contains("[truncated 300 bytes;"));
    assert!(truncated.contains("sed -n"));
}

#[test]
fn tool_definitions_expose_bash_execute_code_and_skill() {
    let defs = tool_definitions();
    assert_eq!(defs.len(), 5);
    assert_eq!(defs[0].function.name, "bash");
    assert_eq!(defs[0].function.parameters["required"][0], "command");
    assert_eq!(defs[1].function.name, "execute_code");
    assert_eq!(defs[1].function.parameters["required"][0], "code");
    assert!(defs[1]
        .function
        .description
        .contains("h.code.explore(query)"));
    assert!(defs[1]
        .function
        .description
        .contains("h.code.impact(target)"));
    assert_eq!(defs[2].function.name, "skill");
    assert_eq!(defs[2].function.parameters["required"][0], "skill_id");
    assert_eq!(defs[3].function.name, "tool_search");
    assert_eq!(defs[4].function.name, "tasks");
    assert_eq!(defs[4].function.parameters["required"][0], "action");

    let no_tasks = tool_definitions_for(false);
    assert_eq!(no_tasks.len(), 4);
    assert!(!no_tasks.iter().any(|d| d.function.name == "tasks"));
}

#[tokio::test]
async fn bounded_pipe_read_truncates_large_bash_output() {
    let dir = PathBuf::from(".");
    let output = execute_bash(
        "python3 -c \"print('H' * 500 + 'M' * 2000 + 'T' * 500)\"",
        &dir,
        10,
        200,
    )
    .await
    .expect("bash run");
    assert_eq!(output.exit_code, Some(0));
    assert!(output.stdout.starts_with("HHHH"));
    assert!(output.stdout.contains("[truncated "));
    assert!(output.stdout.contains("full output: "));
    assert!(output.stdout.trim_end().ends_with("TTTT"));

    let spill_path = extract_spill_path(&output.stdout).expect("expected spill path in output");
    let full = fs::read_to_string(&spill_path).expect("spill file should exist");
    assert!(full.contains(&"M".repeat(2000)));
    let _ = fs::remove_file(spill_path);
}

#[tokio::test]
async fn python_session_bounds_large_output() {
    let mut session = PythonSession::new(PathBuf::from("."));
    let output = session
        .execute("print('H' * 400 + 'M' * 2000 + 'T' * 400)", 10, 200)
        .await
        .unwrap();
    assert_eq!(output.exit_code, Some(0));
    assert!(output.stdout.starts_with("HHHH"));
    assert!(output.stdout.contains("[truncated "));
    assert!(output.stdout.contains("full output: "));
    assert!(output.stdout.trim_end().ends_with("TTTT"));

    let spill_path = extract_spill_path(&output.stdout).expect("expected spill path in output");
    let full = fs::read_to_string(&spill_path).expect("spill file should exist");
    assert!(full.contains(&"M".repeat(2000)));
    let _ = fs::remove_file(spill_path);
}

fn extract_spill_path(text: &str) -> Option<PathBuf> {
    let after = text.split("full output: ").nth(1)?;
    let path_str = after.split(']').next()?.trim();
    Some(PathBuf::from(path_str))
}

#[test]
fn sanitizes_ansi_escapes_and_cr_progress_with_utf8() {
    let input = concat!(
        "\x1b[1;32mCompiling\x1b[0m café 🚀\r\n",
        "Downloading 10%\rDownloading 50%\rDownloading 100%\n",
        "\x1b]8;;https://example.com\x07link\x1b]8;;\x07\n",
        "bad esc \x1b(é still valid\n",
    );
    let cleaned = sanitize_terminal_output(input);
    assert_eq!(
        cleaned,
        "Compiling café 🚀\nDownloading 100%\nlink\nbad esc é still valid\n"
    );
}

#[test]
fn format_for_llm_sanitizes_ansi_and_progress_bars() {
    let out = ToolOutput {
        exit_code: Some(0),
        timed_out: false,
        stdout: "step 1\rstep 2\n\x1b[32mok\x1b[0m\n".to_string(),
        stderr: "\x1b[33mwarn\x1b[0m\n".to_string(),
        promoted_job_id: None,
    };
    let formatted = out.format_for_llm();
    assert!(formatted.contains("step 2\nok\n"));
    assert!(!formatted.contains("step 1"));
    assert!(!formatted.contains('\x1b'));
    assert!(formatted.contains("warn\n"));
}

fn unwrap_tool_result(result: anyhow::Result<super::ToolOutput>) -> super::ToolOutput {
    match result {
        Ok(output) => output,
        Err(err) => panic!("tool call failed: {err:#}"),
    }
}

struct CodeHost {
    workspace: harness_code::CodeWorkspace,
}

#[async_trait::async_trait]
impl super::ipc::HostIpcHandler for CodeHost {
    async fn handle(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        let action = method
            .strip_prefix("code.")
            .ok_or_else(|| anyhow::anyhow!("unknown method"))?;
        match action {
            "status" => Ok(serde_json::to_value(self.workspace.status())?),
            "outline" => {
                let file = params["file"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing file"))?;
                let limit = params["limit"].as_u64().unwrap_or(200) as usize;
                Ok(serde_json::to_value(self.workspace.outline(file, limit)?)?)
            }
            "callers" => {
                let target = params["target"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing target"))?;
                let limit = params["limit"].as_u64().unwrap_or(50) as usize;
                Ok(serde_json::to_value(
                    self.workspace.callers(target, limit)?,
                )?)
            }
            "callees" => {
                let target = params["target"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing target"))?;
                let limit = params["limit"].as_u64().unwrap_or(50) as usize;
                Ok(serde_json::to_value(
                    self.workspace.callees(target, limit)?,
                )?)
            }
            "impact" => {
                let target = params["target"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing target"))?;
                let depth = params["depth"].as_u64().unwrap_or(3) as usize;
                let limit = params["limit"].as_u64().unwrap_or(50) as usize;
                Ok(serde_json::to_value(
                    self.workspace.impact(target, depth, limit)?,
                )?)
            }
            "explore" => {
                let query = params["query"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing query"))?;
                let max_lines = params["max_lines"].as_u64().unwrap_or(240) as usize;
                let depth = params["depth"].as_u64().unwrap_or(1) as usize;
                Ok(serde_json::to_value(
                    self.workspace.explore(query, max_lines, depth)?,
                )?)
            }
            _ => Err(anyhow::anyhow!("unsupported code action")),
        }
    }
}

fn code_session() -> PythonSession {
    let mut session = PythonSession::new(PathBuf::from("../../crates/harness-agent"));
    session.set_host_handler(std::sync::Arc::new(CodeHost {
        workspace: harness_code::CodeWorkspace::new("../../crates/harness-agent"),
    }));
    session
}

#[tokio::test]
async fn preloads_h_code_namespace() {
    let mut session = code_session();
    let output = unwrap_tool_result(
        session
        .execute(
            "r = h.code.status(); print(r.summary().splitlines()[0]); print(h.help('code').splitlines()[0])",
            30,
            4096,
        )
        .await
    );
    assert!(
        output.stdout.contains("code status: OK"),
        "stdout: {}",
        output.stdout
    );
    assert!(
        output.stdout.contains("h.code"),
        "stdout: {}",
        output.stdout
    );
}

#[tokio::test]
async fn h_code_outline_returns_structured_items() {
    let mut session = code_session();
    let output = unwrap_tool_result(
        session
        .execute(
            "r = h.code.outline('src/tool/harness_api.py', limit=5); \nprint(r.ok); \nprint(len(r.items) > 0); \nprint(r.items[0]['kind'] if r.items else 'none'); \nprint(r.summary().splitlines()[0])",
            30,
            4096,
        )
        .await
    );
    let lines: Vec<&str> = output.stdout.lines().collect();
    assert_eq!(
        lines.first().copied(),
        Some("True"),
        "stdout: {}",
        output.stdout
    );
    assert_eq!(
        lines.get(1).copied(),
        Some("True"),
        "stdout: {}",
        output.stdout
    );
    assert!(
        output.stdout.contains("code outline: OK"),
        "stdout: {}",
        output.stdout
    );
}

#[tokio::test]
async fn h_and_harness_can_be_imported_as_modules() {
    let mut session = PythonSession::new(PathBuf::from("."));
    let output = unwrap_tool_result(
        session
            .execute(
                "orig = h\nimport h\nimport harness\nfrom h import help as h_help\nprint(h is orig, harness is orig, callable(h_help))",
                30,
                4096,
            )
            .await,
    );
    assert_eq!(output.exit_code, Some(0), "stderr: {}", output.stderr);
    assert_eq!(output.stdout.trim(), "True True True");
}

#[tokio::test]
async fn h_help_covers_code_topics() {
    let mut session = PythonSession::new(PathBuf::from("."));
    let output = unwrap_tool_result(
        session
        .execute(
            "print('code' in h.help('code')); print('CodeResult' in h.help('CodeResult')); print('code' in h.help())",
            30,
            4096,
        )
        .await
    );
    assert!(output.stdout.contains("True"), "stdout: {}", output.stdout);
    assert!(
        !output.stdout.contains("False"),
        "stdout: {}",
        output.stdout
    );
}

#[tokio::test]
async fn h_code_graph_and_explore_methods_work_over_ipc() {
    let mut session = code_session();
    let output = unwrap_tool_result(
        session
            .execute(
                concat!(
                    "c = h.code.callers('extract_query_terms', limit=5)\n",
                    "e = h.code.explore('AgentHostHandler handle_code', max_lines=60, depth=1)\n",
                    "i = h.code.impact('parse_show_target', depth=2, limit=5)\n",
                    "print(c.ok, e.ok, i.ok)\n",
                    "print('explore' in h.help('code'))\n",
                    "print(e.summary(max_items=5).splitlines()[0])\n",
                ),
                30,
                4096,
            )
            .await,
    );
    let lines: Vec<&str> = output.stdout.lines().collect();
    assert_eq!(
        lines.first().copied(),
        Some("True True True"),
        "stdout: {}",
        output.stdout
    );
    assert_eq!(
        lines.get(1).copied(),
        Some("True"),
        "stdout: {}",
        output.stdout
    );
    assert!(
        output.stdout.contains("code explore: OK"),
        "stdout: {}",
        output.stdout
    );
}

#[test]
fn tool_definitions_advertise_default_and_max_timeouts() {
    let defs = tool_definitions();
    let bash_desc = defs[0].function.parameters["properties"]["timeout_secs"]["description"]
        .as_str()
        .unwrap_or_default();
    assert!(
        bash_desc.contains("default 300") && bash_desc.contains("max 900"),
        "bash timeout description: {bash_desc}"
    );
    let py_desc = defs[1].function.parameters["properties"]["timeout_secs"]["description"]
        .as_str()
        .unwrap_or_default();
    assert!(
        py_desc.contains("default 300") && py_desc.contains("max 900"),
        "execute_code timeout description: {py_desc}"
    );
}

#[test]
fn timeout_hints_report_effective_limit_clamp_and_recovery() {
    use super::{format_timeout_hint, inject_timeout_hint, ToolKind, MAX_TIMEOUT_SECS};

    let bash_default = format_timeout_hint(ToolKind::Bash, 300);
    assert!(bash_default.contains("after 300s"), "{bash_default}");
    assert!(
        bash_default.contains(&format!("timeout_secs up to {MAX_TIMEOUT_SECS}")),
        "{bash_default}"
    );
    assert!(bash_default.contains("background: true"), "{bash_default}");

    let bash_max = format_timeout_hint(ToolKind::Bash, MAX_TIMEOUT_SECS);
    assert!(
        bash_max.contains(&format!(
            "after {MAX_TIMEOUT_SECS}s (max foreground timeout)"
        )),
        "{bash_max}"
    );
    assert!(bash_max.contains("background: true"), "{bash_max}");

    let bash_clamped = format_timeout_hint(ToolKind::Bash, 1_500);
    assert!(
        bash_clamped.contains(&format!(
            "after {MAX_TIMEOUT_SECS}s (requested 1500s, clamped to max {MAX_TIMEOUT_SECS}s)"
        )),
        "{bash_clamped}"
    );

    let py_hint = format_timeout_hint(ToolKind::ExecuteCode, 60);
    assert!(py_hint.contains("Python session reset"), "{py_hint}");
    assert!(
        py_hint.contains(&format!("timeout_secs up to {MAX_TIMEOUT_SECS}")),
        "{py_hint}"
    );

    let injected = inject_timeout_hint(
        "status: timed_out\n--- stdout ---\npartial\n".to_string(),
        ToolKind::Bash,
        120,
    );
    let mut lines = injected.lines();
    assert_eq!(lines.next(), Some("status: timed_out"));
    assert!(
        lines.next().is_some_and(|l| l.contains("after 120s")),
        "{injected}"
    );
    assert!(injected.contains("partial"), "{injected}");
}

#[tokio::test]
async fn harness_api_uses_300s_default_and_900s_max_timeouts() {
    let mut session = PythonSession::new(PathBuf::from("."));
    let output = unwrap_tool_result(
        session
            .execute(
                "import inspect\n\
                 print(h.DEFAULT_TIMEOUT_SECS, h.MAX_TIMEOUT_SECS)\n\
                 print(inspect.signature(h.run_tests).parameters['timeout'].default)\n\
                 print(inspect.signature(h.clippy).parameters['timeout'].default)\n\
                 print(inspect.signature(h.verify).parameters['timeout'].default)\n\
                 print('1..=900' in h.help('run_tests'))",
                30,
                4096,
            )
            .await,
    );
    let lines: Vec<&str> = output.stdout.lines().collect();
    assert_eq!(
        lines,
        vec!["300 900", "300", "300", "300", "True"],
        "stdout: {} stderr: {}",
        output.stdout,
        output.stderr
    );
}

#[tokio::test]
async fn shell_foreground_timeout_promotes_to_background() {
    let dir = std::env::temp_dir().join(format!("harness_promote_{}", std::process::id()));
    if std::fs::create_dir_all(&dir).is_err() {
        panic!("create test dir")
    }
    let jobs_dir = dir.join("jobs");
    let out = super::execute_bash_with_options(
        "sleep 30",
        &dir,
        super::BashExecOptions {
            timeout_secs: 1,
            max_output_bytes: 4096,
            extra_path_dirs: vec![],
            chunk_tx: None,
            jobs_dir: Some(jobs_dir.clone()),
            kill_process_group_on_drop: false,
            promote_on_timeout: true,
            cancel: None,
        },
    )
    .await
    .unwrap_or_else(|_| panic!("bash run"));
    assert!(out.timed_out);
    let Some(id) = out.promoted_job_id else {
        panic!("promoted job id missing")
    };
    let meta = super::jobs::load_meta_in(&jobs_dir, id);
    assert!(
        matches!(meta, Some(ref m) if m.state.is_running()),
        "promoted job still running: {meta:?}"
    );
    let Some(pid) = meta.as_ref().and_then(|m| match m.state {
        super::jobs::JobState::Running { pid } => Some(pid),
        _ => None,
    }) else {
        panic!("promoted pid missing")
    };
    assert!(super::jobs::meta::pid_alive(pid));
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn extract_existing_spill_path_recognizes_all_markers() {
    assert_eq!(
        super::extract_existing_spill_path(
            "head\n... [truncated 100 chars; full output: /tmp/harness-logs/py.log] ...\ntail"
        ),
        Some("/tmp/harness-logs/py.log")
    );
    assert_eq!(
        super::extract_existing_spill_path(
            "head\n... [truncated 100 bytes; full output: /tmp/harness-logs/bash.log] ...\ntail"
        ),
        Some("/tmp/harness-logs/bash.log")
    );
    assert_eq!(
        super::extract_existing_spill_path("truncated\n[full output: /tmp/harness-logs/alt.log]\n"),
        Some("/tmp/harness-logs/alt.log")
    );
    assert_eq!(
        super::extract_existing_spill_path(
            "head\n... [tool output offloaded to /tmp/harness-logs/inline.log (999 bytes, 10 lines)]"
        ),
        Some("/tmp/harness-logs/inline.log")
    );
    assert_eq!(super::extract_existing_spill_path("plain output"), None);
}
