use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::tool::{truncate_output, ToolOutput};

static LOG_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Built-in output filters for common software-building tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuiltinFilter {
    CargoTest,
    RustcDiagnostics,
    Pytest,
    GoTest,
}

/// Filter specification attached to a component or matched against a `bash` command.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum FilterSpec {
    /// Pass raw output through unchanged (standard `ToolOutput::format_for_llm`).
    #[default]
    None,
    /// Use one of the built-in Rust filters.
    Builtin { name: BuiltinFilter },
    /// On exit code 0, return a single summary line; on failure, return full output.
    SummaryOnly {
        #[serde(default)]
        on_pass: Option<String>,
    },
    /// Run a user-supplied executable script (JSON on stdin -> filtered text or JSON on stdout).
    Script {
        path: PathBuf,
        #[serde(default = "default_script_timeout_secs")]
        timeout_secs: u64,
    },
}

fn default_script_timeout_secs() -> u64 {
    3
}

/// Result of applying an output filter to raw tool execution output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilteredOutput {
    /// Compact output intended for the LLM `tool` message.
    pub llm_text: String,
    /// Optional one-line summary badge (useful for CLI/TUI).
    pub summary: Option<String>,
    /// Optional path where full raw output was saved for inspection.
    pub raw_log_path: Option<PathBuf>,
}

/// JSON payload written to an external filter script's stdin.
#[derive(Debug, Serialize)]
struct ScriptFilterInput<'a> {
    command: &'a str,
    exit_code: Option<i32>,
    timed_out: bool,
    stdout: &'a str,
    stderr: &'a str,
}

/// Optional JSON payload parsed from an external filter script's stdout.
#[derive(Debug, Deserialize)]
struct ScriptFilterOutput {
    llm_text: String,
    #[serde(default)]
    summary: Option<String>,
}

/// Applies `spec` to `raw` output and caps `llm_text` to `max_output_bytes`.
pub async fn apply_filter(
    spec: &FilterSpec,
    command: &str,
    raw: &ToolOutput,
    max_output_bytes: usize,
    workdir: &Path,
) -> FilteredOutput {
    let mut filtered = match spec {
        FilterSpec::None => fallback_raw(raw, max_output_bytes),
        FilterSpec::Builtin { name } => match name {
            BuiltinFilter::CargoTest => filter_cargo_test(command, raw),
            BuiltinFilter::RustcDiagnostics => filter_rustc_diagnostics(command, raw),
            BuiltinFilter::Pytest => filter_pytest(command, raw),
            BuiltinFilter::GoTest => filter_go_test(command, raw),
        },
        FilterSpec::SummaryOnly { on_pass } => filter_summary_only(raw, on_pass.as_deref()),
        FilterSpec::Script { path, timeout_secs } => {
            match run_script_filter(path, *timeout_secs, command, raw, workdir).await {
                Some(res) => res,
                None => fallback_raw(raw, max_output_bytes),
            }
        }
    };

    if filtered.llm_text.len() > max_output_bytes {
        filtered.llm_text = truncate_output(&filtered.llm_text, max_output_bytes);
    }
    filtered
}

fn fallback_raw(raw: &ToolOutput, max_output_bytes: usize) -> FilteredOutput {
    let truncated = ToolOutput {
        exit_code: raw.exit_code,
        timed_out: raw.timed_out,
        stdout: truncate_output(&raw.stdout, max_output_bytes),
        stderr: truncate_output(&raw.stderr, max_output_bytes),
    };
    FilteredOutput {
        llm_text: truncated.format_for_llm(),
        summary: None,
        raw_log_path: None,
    }
}

fn format_status_header(raw: &ToolOutput) -> String {
    if raw.timed_out {
        "status: timed_out".to_string()
    } else {
        let code = raw
            .exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "terminated_by_signal".to_string());
        format!("exit_code: {code}")
    }
}

fn is_success(raw: &ToolOutput) -> bool {
    !raw.timed_out && raw.exit_code == Some(0)
}

fn save_raw_log(label: &str, command: &str, raw: &ToolOutput) -> Option<PathBuf> {
    if raw.stdout.is_empty() && raw.stderr.is_empty() {
        return None;
    }
    let dir = std::env::temp_dir().join("harness-logs");
    std::fs::create_dir_all(&dir).ok()?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let seq = LOG_COUNTER.fetch_add(1, Ordering::Relaxed);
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
    let path = dir.join(format!("{ts}-{seq}-{safe_label}.log"));
    let mut content = format!("$ {command}\n{}\n", format_status_header(raw));
    if !raw.stdout.is_empty() {
        content.push_str("--- stdout ---\n");
        content.push_str(&raw.stdout);
        if !raw.stdout.ends_with('\n') {
            content.push('\n');
        }
    }
    if !raw.stderr.is_empty() {
        content.push_str("--- stderr ---\n");
        content.push_str(&raw.stderr);
        if !raw.stderr.ends_with('\n') {
            content.push('\n');
        }
    }
    std::fs::write(&path, content).ok()?;
    Some(path)
}

fn filter_summary_only(raw: &ToolOutput, on_pass: Option<&str>) -> FilteredOutput {
    if is_success(raw) {
        let msg = on_pass.unwrap_or("PASS").to_string();
        FilteredOutput {
            llm_text: format!("exit_code: 0\n{msg}\n"),
            summary: Some(msg),
            raw_log_path: None,
        }
    } else {
        FilteredOutput {
            llm_text: raw.format_for_llm(),
            summary: Some(format!("FAIL ({})", format_status_header(raw))),
            raw_log_path: None,
        }
    }
}

/// Parses `cargo test` output (including multi-binary suites and doc-tests).
/// On pass: emits only aggregate counts.
/// On fail: emits aggregate counts + full failure blocks (or compiler errors if compilation failed).
pub fn filter_cargo_test(command: &str, raw: &ToolOutput) -> FilteredOutput {
    let mut total_passed: u64 = 0;
    let mut total_failed: u64 = 0;
    let mut total_ignored: u64 = 0;
    let mut suites: u64 = 0;

    for line in raw.stdout.lines().chain(raw.stderr.lines()) {
        if let Some((p, f, i)) = parse_cargo_test_result_line(line) {
            total_passed += p;
            total_failed += f;
            total_ignored += i;
            suites += 1;
        }
    }

    if is_success(raw) && suites > 0 && total_failed == 0 {
        let summary = format!(
            "[cargo-test] PASS: {total_passed} passed, 0 failed, {total_ignored} ignored ({suites} suite(s))"
        );
        return FilteredOutput {
            llm_text: format!("exit_code: 0\n{summary}\n"),
            summary: Some(summary),
            raw_log_path: None,
        };
    }

    // Compilation failure or panic before any test result lines were printed.
    if suites == 0 {
        if is_success(raw) {
            let summary = "[cargo-test] PASS: 0 tests run".to_string();
            return FilteredOutput {
                llm_text: format!("exit_code: 0\n{summary}\n"),
                summary: Some(summary),
                raw_log_path: None,
            };
        }
        return filter_rustc_diagnostics(command, raw);
    }

    // One or more test failures (or timeout/signal after some suites finished).
    let status = format_status_header(raw);
    let summary = format!(
        "[cargo-test] FAIL: {total_passed} passed, {total_failed} failed, {total_ignored} ignored ({suites} suite(s))"
    );
    let failure_blocks = extract_cargo_test_failures(&raw.stdout);
    let raw_log_path = save_raw_log("cargo-test", command, raw);

    let mut out = format!("{status}\n{summary}\n");
    if !failure_blocks.is_empty() {
        out.push_str("\n--- failures ---\n");
        out.push_str(&failure_blocks);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    } else {
        // Fallback: include non-noise lines from stderr/stdout if failure blocks weren't found.
        let diag = extract_rustc_diagnostics(&raw.stderr);
        if !diag.is_empty() {
            out.push_str("\n--- errors ---\n");
            out.push_str(&diag);
            if !out.ends_with('\n') {
                out.push('\n');
            }
        } else if !raw.stdout.is_empty() {
            out.push_str("\n--- stdout ---\n");
            out.push_str(&raw.stdout);
            if !out.ends_with('\n') {
                out.push('\n');
            }
        }
    }
    if let Some(ref path) = raw_log_path {
        out.push_str(&format!("[full output: {}]\n", path.display()));
    }

    FilteredOutput {
        llm_text: out,
        summary: Some(summary),
        raw_log_path,
    }
}

/// Parses a line like:
/// `test result: ok. 92 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.08s`
fn parse_cargo_test_result_line(line: &str) -> Option<(u64, u64, u64)> {
    let trimmed = line.trim();
    if !trimmed.starts_with("test result:") {
        return None;
    }
    let after_dot = trimmed.split_once('.')?.1;
    let mut passed = None;
    let mut failed = None;
    let mut ignored = 0;

    for part in after_dot.split(';') {
        let mut tokens = part.split_whitespace();
        let Some(num_str) = tokens.next() else {
            continue;
        };
        let Ok(num) = num_str.parse::<u64>() else {
            continue;
        };
        match tokens.next() {
            Some("passed") => passed = Some(num),
            Some("failed") => failed = Some(num),
            Some("ignored") => ignored = num,
            _ => {}
        }
    }

    Some((passed?, failed?, ignored))
}

/// Extracts all `failures:` sections from `cargo test` stdout (both detailed failure stdout
/// blocks and the list of failed test names).
fn extract_cargo_test_failures(stdout: &str) -> String {
    let mut collected = String::new();
    let mut in_failures = false;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed == "failures:" {
            in_failures = true;
            if !collected.is_empty() && !collected.ends_with("\n\n") {
                collected.push('\n');
            }
            collected.push_str(line);
            collected.push('\n');
            continue;
        }
        if in_failures {
            if trimmed.starts_with("test result:") {
                in_failures = false;
                continue;
            }
            collected.push_str(line);
            collected.push('\n');
        }
    }

    collected.trim().to_string()
}

/// Filters `cargo clippy` / `cargo check` / `cargo build` / rustc compiler output.
/// Strips `Compiling`/`Checking`/`Finished` chatter; keeps full diagnostic blocks on failure.
pub fn filter_rustc_diagnostics(command: &str, raw: &ToolOutput) -> FilteredOutput {
    let warning_count = raw
        .stderr
        .lines()
        .filter(|l| l.starts_with("warning:") || l.starts_with("warning["))
        .count();

    if is_success(raw) {
        let summary = if warning_count == 0 {
            "[rustc] PASS: clean (0 warnings)".to_string()
        } else {
            format!("[rustc] PASS: {warning_count} warning(s)")
        };
        return FilteredOutput {
            llm_text: format!("exit_code: 0\n{summary}\n"),
            summary: Some(summary),
            raw_log_path: None,
        };
    }

    let status = format_status_header(raw);
    let diag = extract_rustc_diagnostics(&raw.stderr);
    let error_count = raw
        .stderr
        .lines()
        .filter(|l| l.starts_with("error:") || l.starts_with("error["))
        .count();
    let summary = format!("[rustc] FAIL: {error_count} error(s), {warning_count} warning(s)");
    let raw_log_path = save_raw_log("rustc", command, raw);

    let mut out = format!("{status}\n{summary}\n");
    if !diag.is_empty() {
        out.push_str("\n--- diagnostics ---\n");
        out.push_str(&diag);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    } else {
        out.push_str(&raw.format_for_llm());
    }
    if let Some(ref path) = raw_log_path {
        out.push_str(&format!("[full output: {}]\n", path.display()));
    }

    FilteredOutput {
        llm_text: out,
        summary: Some(summary),
        raw_log_path,
    }
}

fn extract_rustc_diagnostics(stderr: &str) -> String {
    let mut kept = Vec::new();
    for line in stderr.lines() {
        let trimmed = line.trim_start();
        let is_cargo_progress = [
            "Compiling ",
            "Checking ",
            "Downloading ",
            "Downloaded ",
            "Updating ",
            "Fresh ",
            "Blocking ",
            "Running ",
            "Finished ",
            "Doc-tests ",
        ]
        .iter()
        .any(|prefix| trimmed.starts_with(prefix));

        if !is_cargo_progress {
            kept.push(line);
        }
    }
    kept.join("\n").trim().to_string()
}

/// Filters `pytest` output: summary line on pass, summary + FAILURES/ERRORS sections on fail.
pub fn filter_pytest(command: &str, raw: &ToolOutput) -> FilteredOutput {
    let combined = if raw.stderr.is_empty() {
        raw.stdout.clone()
    } else if raw.stdout.is_empty() {
        raw.stderr.clone()
    } else {
        format!("{}\n{}", raw.stdout, raw.stderr)
    };

    let summary_line = combined
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| {
            (l.contains(" passed") || l.contains(" failed") || l.contains(" error"))
                && (l.starts_with('=') || l.ends_with('s') || l.ends_with(')'))
        })
        .map(|l| l.trim_matches('=').trim().to_string());

    if is_success(raw) {
        let summary = match summary_line {
            Some(s) => format!("[pytest] PASS: {s}"),
            None => "[pytest] PASS".to_string(),
        };
        return FilteredOutput {
            llm_text: format!("exit_code: 0\n{summary}\n"),
            summary: Some(summary),
            raw_log_path: None,
        };
    }

    let status = format_status_header(raw);
    let summary = match summary_line {
        Some(ref s) => format!("[pytest] FAIL: {s}"),
        None => "[pytest] FAIL".to_string(),
    };
    let failures = extract_pytest_failures(&combined);
    let raw_log_path = save_raw_log("pytest", command, raw);

    let mut out = format!("{status}\n{summary}\n");
    if !failures.is_empty() {
        out.push_str("\n--- failures ---\n");
        out.push_str(&failures);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    } else {
        out.push_str(&raw.format_for_llm());
    }
    if let Some(ref path) = raw_log_path {
        out.push_str(&format!("[full output: {}]\n", path.display()));
    }

    FilteredOutput {
        llm_text: out,
        summary: Some(summary),
        raw_log_path,
    }
}

fn extract_pytest_failures(output: &str) -> String {
    let mut kept = Vec::new();
    let mut capturing = false;

    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("===")
            && (trimmed.contains("FAILURES")
                || trimmed.contains("ERRORS")
                || trimmed.contains("short test summary info"))
        {
            capturing = true;
        }
        if capturing {
            kept.push(line);
        }
    }

    kept.join("\n").trim().to_string()
}

/// Filters `go test` output: package count summary on pass, failing test blocks on fail.
pub fn filter_go_test(command: &str, raw: &ToolOutput) -> FilteredOutput {
    let mut ok_pkgs = 0usize;
    let mut fail_pkgs = 0usize;

    for line in raw.stdout.lines() {
        if line.starts_with("ok\t") || line.starts_with("ok  \t") || line.starts_with("ok ") {
            ok_pkgs += 1;
        } else if line.starts_with("FAIL\t") || line.starts_with("FAIL ") {
            fail_pkgs += 1;
        }
    }

    if is_success(raw) && fail_pkgs == 0 {
        let summary = if ok_pkgs > 0 {
            format!("[go-test] PASS: {ok_pkgs} package(s) passed, 0 failed")
        } else {
            "[go-test] PASS".to_string()
        };
        return FilteredOutput {
            llm_text: format!("exit_code: 0\n{summary}\n"),
            summary: Some(summary),
            raw_log_path: None,
        };
    }

    let status = format_status_header(raw);
    let summary = format!("[go-test] FAIL: {ok_pkgs} package(s) passed, {fail_pkgs} failed");
    let failures = extract_go_test_failures(&raw.stdout);
    let raw_log_path = save_raw_log("go-test", command, raw);

    let mut out = format!("{status}\n{summary}\n");
    if !failures.is_empty() {
        out.push_str("\n--- failures ---\n");
        out.push_str(&failures);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    } else if !raw.stderr.is_empty() {
        out.push_str("\n--- stderr ---\n");
        out.push_str(&raw.stderr);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    } else {
        out.push_str(&raw.format_for_llm());
    }
    if let Some(ref path) = raw_log_path {
        out.push_str(&format!("[full output: {}]\n", path.display()));
    }

    FilteredOutput {
        llm_text: out,
        summary: Some(summary),
        raw_log_path,
    }
}

fn extract_go_test_failures(stdout: &str) -> String {
    let mut kept = Vec::new();
    let mut in_fail_block = false;

    for line in stdout.lines() {
        if line.starts_with("--- FAIL:") {
            in_fail_block = true;
            kept.push(line);
        } else if line.starts_with("FAIL\t") || line.starts_with("FAIL ") {
            in_fail_block = false;
            kept.push(line);
        } else if line.starts_with("=== RUN") || line.starts_with("--- PASS:") {
            in_fail_block = false;
        } else if in_fail_block {
            kept.push(line);
        }
    }

    kept.join("\n").trim().to_string()
}

/// Runs a user-defined filter script with JSON on stdin and reads filtered output from stdout.
/// Returns `None` on any error or timeout so callers gracefully fall back to raw output.
async fn run_script_filter(
    script_path: &Path,
    timeout_secs: u64,
    command: &str,
    raw: &ToolOutput,
    workdir: &Path,
) -> Option<FilteredOutput> {
    let resolved = if script_path.is_absolute() {
        script_path.to_path_buf()
    } else {
        workdir.join(script_path)
    };
    if !resolved.exists() {
        return None;
    }

    let payload = serde_json::to_vec(&ScriptFilterInput {
        command,
        exit_code: raw.exit_code,
        timed_out: raw.timed_out,
        stdout: &raw.stdout,
        stderr: &raw.stderr,
    })
    .ok()?;

    let mut cmd = Command::new(&resolved);
    cmd.current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let mut child = cmd.spawn().ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&payload).await;
        let _ = stdin.shutdown().await;
    }

    let clamped = timeout_secs.clamp(1, 30);
    let output = tokio::time::timeout(Duration::from_secs(clamped), child.wait_with_output())
        .await
        .ok()?
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout_str.is_empty() {
        return None;
    }

    if let Ok(parsed) = serde_json::from_str::<ScriptFilterOutput>(&stdout_str) {
        if parsed.llm_text.trim().is_empty() {
            return None;
        }
        return Some(FilteredOutput {
            llm_text: parsed.llm_text,
            summary: parsed.summary,
            raw_log_path: None,
        });
    }

    Some(FilteredOutput {
        llm_text: format!("{stdout_str}\n"),
        summary: stdout_str.lines().next().map(str::to_string),
        raw_log_path: None,
    })
}
