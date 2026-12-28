#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::tool::ToolOutput;

use super::filters::{
    apply_filter, filter_cargo_test, filter_go_test, filter_pytest, filter_rustc_diagnostics,
    filter_summary_only, BuiltinFilter, FilterSpec,
};
use super::runner::run_component;
use super::{parse_simple_harness_run_component, ComponentRegistry};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_tmpdir(prefix: &str) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "harness_components_test_{prefix}_{}_{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn summary_only_filter_pass_hides_output_and_fail_keeps_full_output() {
    let noisy = "x".repeat(50_000);
    let pass = ToolOutput {
        exit_code: Some(0),
        timed_out: false,
        stdout: format!("{noisy}\nPASS npm test\n"),
        stderr: String::new(),

        promoted_job_id: None,
    };
    let res = filter_summary_only(&pass, None);
    assert_eq!(res.llm_text, "exit_code: 0\nPASS\n");
    assert!(!res.llm_text.contains(&noisy));
    assert_eq!(res.summary.as_deref(), Some("PASS"));
    assert!(res.raw_log_path.is_none());

    let fail = ToolOutput {
        exit_code: Some(1),
        timed_out: false,
        stdout: noisy,
        stderr: String::new(),

        promoted_job_id: None,
    };
    let res = filter_summary_only(&fail, None);
    assert!(res.llm_text.contains("exit_code: 1"));
    assert!(res
        .summary
        .as_deref()
        .is_some_and(|m| m.starts_with("FAIL (")));

    let reg = ComponentRegistry::default();
    assert_eq!(
        reg.match_filter_for_command("cargo nextest run"),
        Some(FilterSpec::Builtin {
            name: BuiltinFilter::SummaryOnly
        })
    );
    assert_eq!(
        reg.match_filter_for_command("cd x && npm test"),
        Some(FilterSpec::Builtin {
            name: BuiltinFilter::SummaryOnly
        })
    );
    assert_eq!(
        reg.match_filter_for_command("npm run test -- --verbose"),
        Some(FilterSpec::Builtin {
            name: BuiltinFilter::SummaryOnly
        })
    );
}

#[test]
fn cargo_test_filter_summarizes_multi_suite_pass() {
    let raw = ToolOutput {
        exit_code: Some(0),
        timed_out: false,
        stdout: "\
running 10 tests
test a::one ... ok
test a::two ... ok
test result: ok. 10 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.12s

running 3 tests
test b::one ... ok
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s
"
        .to_string(),
        stderr: "   Compiling harness v0.1.0\n    Finished `test` profile\n".to_string(),

        promoted_job_id: None,
    };

    let filtered = filter_cargo_test("cargo test", &raw);
    assert!(filtered.llm_text.contains("exit_code: 0"));
    assert!(filtered
        .llm_text
        .contains("[cargo-test] PASS: 13 passed, 0 failed, 1 ignored (2 suite(s))"));
    assert!(!filtered.llm_text.contains("test a::one"));
    assert!(!filtered.llm_text.contains("Compiling harness"));
    assert!(filtered.raw_log_path.is_none());
}

#[test]
fn cargo_test_filter_preserves_full_failure_errors_only() {
    let raw = ToolOutput {
        exit_code: Some(101),
        timed_out: false,
        stdout: "\
running 3 tests
test ok_one ... ok
test ok_two ... ok
test bad_case ... FAILED

failures:

---- bad_case stdout ----
thread 'bad_case' panicked at src/lib.rs:42:5:
assertion `left == right` failed: UTF-8 café 🚀
  left: 1
 right: 2

failures:
    bad_case

test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.05s
"
        .to_string(),
        stderr: "   Compiling harness v0.1.0\n".to_string(),

        promoted_job_id: None,
    };

    let filtered = filter_cargo_test("cargo test", &raw);
    assert!(filtered.llm_text.contains("exit_code: 101"));
    assert!(filtered
        .llm_text
        .contains("[cargo-test] FAIL: 2 passed, 1 failed, 0 ignored (1 suite(s))"));
    assert!(filtered.llm_text.contains("---- bad_case stdout ----"));
    assert!(filtered.llm_text.contains("UTF-8 café 🚀"));
    assert!(filtered.llm_text.contains("left: 1"));
    assert!(filtered.llm_text.contains("[full output:"));
    assert!(!filtered.llm_text.contains("test ok_one"));
    assert!(!filtered.llm_text.contains("test ok_two"));
    if let Some(path) = filtered.raw_log_path {
        assert!(path.exists());
        let _ = fs::remove_file(path);
    }
}

#[test]
fn cargo_test_filter_zero_suite_pass_includes_stdout_and_log_path() {
    let raw = ToolOutput {
        exit_code: Some(0),
        timed_out: false,
        stdout: "warning: build failed, waiting for other jobs to finish...\n".to_string(),
        stderr: "   Compiling harness v0.1.0\n    Finished `dev` profile\n".to_string(),

        promoted_job_id: None,
    };

    let filtered = filter_cargo_test("cargo test --lib", &raw);
    assert!(filtered.llm_text.contains("PASS: 0 tests run"));
    assert!(filtered.llm_text.contains("warning: build failed"));
    assert!(filtered.llm_text.contains("[full output:"));
    assert!(filtered.raw_log_path.is_some());
    if let Some(path) = filtered.raw_log_path {
        assert!(path.exists());
        let _ = fs::remove_file(path);
    }
}

#[test]
fn cargo_test_filter_failure_without_failure_blocks_keeps_full_output() {
    let raw = ToolOutput {
        exit_code: Some(101),
        timed_out: false,
        stdout: "running 1 test\nthread 'a' panicked at src/lib.rs:1:1:\nboom\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n".to_string(),
        stderr: String::new(),

    promoted_job_id: None,
};

    let filtered = filter_cargo_test("cargo test --lib a", &raw);
    assert!(filtered.llm_text.contains("[cargo-test] FAIL"));
    assert!(filtered.llm_text.contains("panicked at"));
    if let Some(path) = filtered.raw_log_path {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn cargo_test_filter_falls_back_to_compiler_errors_when_build_fails() {
    let raw = ToolOutput {
        exit_code: Some(101),
        timed_out: false,
        stdout: String::new(),
        stderr: "\
   Compiling harness v0.1.0
error[E0425]: cannot find value `missing` in this scope
 --> src/main.rs:10:5
  |
10 |     missing
  |     ^^^^^^^ not found in this scope

error: could not compile `harness` (bin \"harness\") due to 1 previous error
"
        .to_string(),

        promoted_job_id: None,
    };

    let filtered = filter_cargo_test("cargo test", &raw);
    assert!(filtered.llm_text.contains("[rustc] FAIL: 2 error(s)"));
    assert!(filtered.llm_text.contains("error[E0425]"));
    assert!(!filtered.llm_text.contains("Compiling harness"));
    if let Some(path) = filtered.raw_log_path {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn clean_pass_filters_include_raw_log_path_when_summary_is_sparse() {
    let rustc = ToolOutput {
        exit_code: Some(0),
        timed_out: false,
        stdout: String::new(),
        stderr: "   Compiling harness v0.1.0\n    Finished `dev` profile\n".to_string(),

        promoted_job_id: None,
    };
    let filtered = filter_rustc_diagnostics("cargo clippy", &rustc);
    assert!(filtered.llm_text.contains("[rustc] PASS: clean"));
    assert!(filtered.raw_log_path.is_some());
    if let Some(path) = filtered.raw_log_path {
        let _ = fs::remove_file(path);
    }

    let pytest = ToolOutput {
        exit_code: Some(0),
        timed_out: false,
        stdout: "no tests ran in 0.01s\n".to_string(),
        stderr: String::new(),

        promoted_job_id: None,
    };
    let filtered = filter_pytest("pytest", &pytest);
    assert!(filtered.llm_text.contains("[pytest] PASS"));
    assert!(filtered.raw_log_path.is_some());
    if let Some(path) = filtered.raw_log_path {
        let _ = fs::remove_file(path);
    }

    let go = ToolOutput {
        exit_code: Some(0),
        timed_out: false,
        stdout: "?   pkg [no test files]\n".to_string(),
        stderr: String::new(),

        promoted_job_id: None,
    };
    let filtered = filter_go_test("go test ./...", &go);
    assert!(filtered.llm_text.contains("[go-test] PASS"));
    assert!(filtered.raw_log_path.is_some());
    if let Some(path) = filtered.raw_log_path {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn rustc_diagnostics_filter_clean_pass_and_fail() {
    let pass = ToolOutput {
        exit_code: Some(0),
        timed_out: false,
        stdout: String::new(),
        stderr: "    Checking harness v0.1.0\n    Finished `dev` profile\n".to_string(),

        promoted_job_id: None,
    };
    let res = filter_rustc_diagnostics("cargo clippy", &pass);
    assert!(res.llm_text.contains("[rustc] PASS: clean (0 warnings)"));

    let fail = ToolOutput {
        exit_code: Some(101),
        timed_out: false,
        stdout: String::new(),
        stderr: "    Checking harness v0.1.0\nerror: unused variable `x`\n".to_string(),

        promoted_job_id: None,
    };
    let res_fail = filter_rustc_diagnostics("cargo clippy", &fail);
    assert!(res_fail.llm_text.contains("error: unused variable `x`"));
    assert!(!res_fail.llm_text.contains("Checking harness"));
    if let Some(path) = res_fail.raw_log_path {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn pytest_filter_pass_and_fail() {
    let pass = ToolOutput {
        exit_code: Some(0),
        timed_out: false,
        stdout: "tests/test_a.py ....\n================ 4 passed in 0.10s ================\n"
            .to_string(),
        stderr: String::new(),

        promoted_job_id: None,
    };
    let res = filter_pytest("pytest", &pass);
    assert!(res.llm_text.contains("[pytest] PASS: 4 passed in 0.10s"));
    assert!(!res.llm_text.contains("tests/test_a.py"));

    let fail = ToolOutput {
        exit_code: Some(1),
        timed_out: false,
        stdout: "\
tests/test_a.py .F
=================================== FAILURES ===================================
__________________________________ test_fail ___________________________________
    def test_fail():
>       assert 1 == 2
E       assert 1 == 2
=========================== 1 failed, 1 passed in 0.12s ===========================
"
        .to_string(),
        stderr: String::new(),

        promoted_job_id: None,
    };
    let res_fail = filter_pytest("pytest", &fail);
    assert!(res_fail
        .llm_text
        .contains("[pytest] FAIL: 1 failed, 1 passed in 0.12s"));
    assert!(res_fail.llm_text.contains("assert 1 == 2"));
    if let Some(path) = res_fail.raw_log_path {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn go_test_filter_pass_and_fail() {
    let pass = ToolOutput {
        exit_code: Some(0),
        timed_out: false,
        stdout: "ok  \texample.com/pkg/a\t0.01s\nok  \texample.com/pkg/b\t0.02s\n".to_string(),
        stderr: String::new(),

        promoted_job_id: None,
    };
    let res = filter_go_test("go test ./...", &pass);
    assert!(res
        .llm_text
        .contains("[go-test] PASS: 2 package(s) passed, 0 failed"));

    let fail = ToolOutput {
        exit_code: Some(1),
        timed_out: false,
        stdout: "\
=== RUN   TestGood
--- PASS: TestGood (0.00s)
=== RUN   TestBad
--- FAIL: TestBad (0.00s)
    bad_test.go:12: expected 42, got 0
FAIL\texample.com/pkg/a\t0.01s
"
        .to_string(),
        stderr: String::new(),

        promoted_job_id: None,
    };
    let res_fail = filter_go_test("go test ./...", &fail);
    assert!(res_fail.llm_text.contains("--- FAIL: TestBad"));
    assert!(res_fail.llm_text.contains("expected 42, got 0"));
    assert!(!res_fail.llm_text.contains("TestGood"));
    if let Some(path) = res_fail.raw_log_path {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn layered_registry_overrides_and_discovers_bin_scripts() {
    let root = unique_tmpdir("layered");
    let global_dir = root.join("global");
    let project_dir = root.join("project");
    fs::create_dir_all(global_dir.join("bin")).unwrap();
    fs::create_dir_all(project_dir.join("bin")).unwrap();

    fs::write(
        global_dir.join("components.json"),
        r#"{
            "components": {
                "test": {
                    "description": "Global test",
                    "command": "echo global",
                    "read_only": true
                },
                "global-only": {
                    "description": "Only in global",
                    "command": "echo g"
                }
            }
        }"#,
    )
    .unwrap();

    fs::write(
        project_dir.join("components.json"),
        r#"{
            "components": {
                "test": {
                    "description": "Project test",
                    "command": "echo project",
                    "read_only": true
                }
            }
        }"#,
    )
    .unwrap();

    let script_path = project_dir.join("bin").join("my-tool");
    fs::write(
        &script_path,
        "#!/usr/bin/env bash\n# description: Custom project tool\necho hi\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let reg = ComponentRegistry::load_from_paths(Some(&global_dir), Some(&project_dir));
    assert_eq!(reg.get("test").unwrap().description, "Project test");
    assert_eq!(
        reg.get("global-only").unwrap().description,
        "Only in global"
    );
    assert_eq!(
        reg.get("my-tool").unwrap().description,
        "Custom project tool"
    );
    assert!(reg.is_read_only_component("test"));
    assert!(!reg.is_read_only_component("my-tool"));
    assert_eq!(reg.extra_path_dirs()[0], project_dir.join("bin"));
    assert_eq!(reg.extra_path_dirs()[1], global_dir.join("bin"));

    let prompt = reg.format_prompt_section().unwrap();
    assert!(prompt.contains("`test` [read-only]: Project test"));
    assert!(prompt.contains("`my-tool`: Custom project tool"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn command_filter_matching_and_raw_opt_out() {
    let reg = ComponentRegistry::default();
    assert_eq!(
        reg.match_filter_for_command("cargo test --lib"),
        Some(FilterSpec::Builtin {
            name: BuiltinFilter::CargoTest
        })
    );
    assert_eq!(
        reg.match_filter_for_command("RUST_BACKTRACE=1 cargo test"),
        Some(FilterSpec::Builtin {
            name: BuiltinFilter::CargoTest
        })
    );
    assert_eq!(
        reg.match_filter_for_command("HARNESS_RAW=1 cargo test"),
        None
    );
    assert_eq!(reg.match_filter_for_command("cargo test | rg FAILED"), None);
    assert_eq!(reg.match_filter_for_command("harness run test"), None);
    assert_eq!(
        reg.match_filter_for_command("cargo nextest run"),
        Some(FilterSpec::Builtin {
            name: BuiltinFilter::SummaryOnly
        })
    );
    assert_eq!(
        reg.match_filter_for_command("npm test"),
        Some(FilterSpec::Builtin {
            name: BuiltinFilter::SummaryOnly
        })
    );
    assert_eq!(reg.match_filter_for_command("HARNESS_RAW=1 npm test"), None);
    assert_eq!(
        reg.match_filter_for_command("npx vitest run"),
        Some(FilterSpec::Builtin {
            name: BuiltinFilter::SummaryOnly
        })
    );
    assert_eq!(
        reg.match_filter_for_command("npx jest"),
        Some(FilterSpec::Builtin {
            name: BuiltinFilter::SummaryOnly
        })
    );
    assert_eq!(
        reg.match_filter_for_command("npx rspec"),
        Some(FilterSpec::Builtin {
            name: BuiltinFilter::SummaryOnly
        })
    );
    assert_eq!(reg.match_filter_for_command("npx create-vite"), None);

    // Verbose/debug flags should opt out of automatic filtering.
    assert_eq!(
        reg.match_filter_for_command("cargo test -- --nocapture"),
        None
    );
    assert_eq!(
        reg.match_filter_for_command("cargo test -- --show-output"),
        None
    );
    assert_eq!(reg.match_filter_for_command("pytest -s"), None);
    assert_eq!(reg.match_filter_for_command("pytest -sv tests/"), None);
    assert_eq!(reg.match_filter_for_command("pytest --capture=no"), None);
    assert_eq!(reg.match_filter_for_command("go test -v ./..."), None);

    // Chained commands should only auto-filter when preceding steps are pure `cd`.
    assert_eq!(
        reg.match_filter_for_command("cd crates/foo && cargo test"),
        Some(FilterSpec::Builtin {
            name: BuiltinFilter::CargoTest
        })
    );
    assert_eq!(
        reg.match_filter_for_command("echo setup && cargo test"),
        None
    );
    assert_eq!(reg.match_filter_for_command("cargo fmt; cargo test"), None);
    assert_eq!(reg.match_filter_for_command("cargo test || true"), None);
}

#[test]
fn rustc_diagnostics_filter_preserves_warnings_on_pass_and_handles_ansi() {
    let pass_with_warnings = ToolOutput {
        exit_code: Some(0),
        timed_out: false,
        stdout: String::new(),
        stderr: concat!(
            "\x1b[1;32m    Checking\x1b[0m harness v0.1.0\n",
            "\x1b[1;33mwarning\x1b[0m: unused variable: `foo`\n",
            " --> src/lib.rs:12:9\n",
            "\x1b[1;32m    Finished\x1b[0m `dev` profile\n",
        )
        .to_string(),

        promoted_job_id: None,
    };
    let res = filter_rustc_diagnostics("cargo check", &pass_with_warnings);
    assert!(res.llm_text.contains("[rustc] PASS: 1 warning(s)"));
    assert!(res.llm_text.contains("warning: unused variable: `foo`"));
    assert!(res.llm_text.contains("src/lib.rs:12:9"));
    assert!(!res.llm_text.contains("Checking harness"));
    assert!(!res.llm_text.contains('\x1b'));
    assert!(res.llm_text.contains("[full output:"));
    if let Some(path) = res.raw_log_path {
        assert!(path.exists());
        let _ = fs::remove_file(path);
    }

    let fail_ansi = ToolOutput {
        exit_code: Some(101),
        timed_out: false,
        stdout: String::new(),
        stderr: concat!(
            "\x1b[1;32m    Checking\x1b[0m harness v0.1.0\n",
            "\x1b[1;31merror[E0425]\x1b[0m: cannot find value `x`\n",
        )
        .to_string(),

        promoted_job_id: None,
    };
    let res_fail = filter_rustc_diagnostics("cargo clippy", &fail_ansi);
    assert!(res_fail
        .llm_text
        .contains("[rustc] FAIL: 1 error(s), 0 warning(s)"));
    assert!(res_fail
        .llm_text
        .contains("error[E0425]: cannot find value `x`"));
    assert!(!res_fail.llm_text.contains('\x1b'));
    if let Some(path) = res_fail.raw_log_path {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn parse_simple_harness_run_for_plan_mode() {
    assert_eq!(
        parse_simple_harness_run_component("harness run test"),
        Some("test")
    );
    assert_eq!(
        parse_simple_harness_run_component("harness run --raw check"),
        Some("check")
    );
    assert_eq!(
        parse_simple_harness_run_component("harness run test && rm -rf /"),
        None
    );
    assert_eq!(
        parse_simple_harness_run_component("harness run test > out.txt"),
        None
    );
    assert_eq!(parse_simple_harness_run_component("cargo test"), None);
}

#[tokio::test]
async fn script_filter_supports_json_plain_text_and_fallback() {
    let root = unique_tmpdir("script_filter");

    let json_script = root.join("json_filter.sh");
    fs::write(
        &json_script,
        "#!/usr/bin/env bash\ncat >/dev/null\necho '{\"llm_text\": \"CUSTOM PASS\", \"summary\": \"ok\"}'\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&json_script, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let raw = ToolOutput {
        exit_code: Some(0),
        timed_out: false,
        stdout: "verbose output".to_string(),
        stderr: String::new(),

        promoted_job_id: None,
    };
    let out = apply_filter(
        &FilterSpec::Script {
            path: json_script,
            timeout_secs: 3,
        },
        "custom-cmd",
        &raw,
        4096,
        &root,
    )
    .await;
    assert_eq!(out.llm_text, "CUSTOM PASS");
    assert_eq!(out.summary.as_deref(), Some("ok"));

    let fallback = apply_filter(
        &FilterSpec::Script {
            path: root.join("does_not_exist.sh"),
            timeout_secs: 3,
        },
        "custom-cmd",
        &raw,
        4096,
        &root,
    )
    .await;
    assert!(fallback.llm_text.contains("verbose output"));

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn run_component_executes_depends_and_detects_cycles() {
    let root = unique_tmpdir("runner");
    let proj = root.join(".harness");
    fs::create_dir_all(&proj).unwrap();
    fs::write(
        proj.join("components.json"),
        r#"{
            "components": {
                "step1": {
                    "description": "First step",
                    "command": "echo one",
                    "filter": { "type": "summary-only", "on_pass": "STEP1 OK" },
                    "read_only": true
                },
                "step2": {
                    "description": "Second step",
                    "command": "echo two",
                    "read_only": true
                },
                "all": {
                    "description": "Both",
                    "depends": ["step1", "step2"],
                    "read_only": true
                },
                "cycle_a": {
                    "depends": ["cycle_b"],
                    "read_only": true
                },
                "cycle_b": {
                    "depends": ["cycle_a"],
                    "read_only": true
                }
            }
        }"#,
    )
    .unwrap();

    let reg = ComponentRegistry::load_from_paths(None, Some(&proj));
    assert!(reg.is_read_only_component("all"));
    assert!(!reg.is_read_only_component("cycle_a"));

    let res = run_component(&reg, "all", &[], false, &root, 10, 32_768)
        .await
        .unwrap();
    assert_eq!(res.exit_code, 0);
    assert!(res.output.contains("STEP1 OK"));
    assert!(res.output.contains("two"));

    let err = run_component(&reg, "cycle_a", &[], false, &root, 10, 32_768)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Cyclic"));

    let _ = fs::remove_dir_all(&root);
}

fn io_ok<T>(res: std::io::Result<T>) -> T {
    match res {
        Ok(v) => v,
        Err(e) => panic!("{e}"),
    }
}

fn run_ok(
    res: anyhow::Result<super::runner::ComponentRunResult>,
) -> super::runner::ComponentRunResult {
    match res {
        Ok(v) => v,
        Err(e) => panic!("run_component failed: {e}"),
    }
}

#[tokio::test]
async fn harness_run_component_with_default_filter_still_filters_known_test_commands() {
    let root = unique_tmpdir("runner-filter");
    let proj = root.join(".harness");
    io_ok(fs::create_dir_all(&proj));
    io_ok(fs::write(
        proj.join("components.json"),
        r#"{
            "components": {
                "pass": {
                    "description": "Passes",
                    "command": "npx vitest run",
                    "read_only": true
                },
                "fail": {
                    "description": "Fails",
                    "command": "HARNESS_FAKE_FAIL=1 npx vitest run",
                    "read_only": true
                }
            }
        }"#,
    ));

    let bin_dir = proj.join("bin");
    io_ok(fs::create_dir_all(&bin_dir));
    let npx_path = bin_dir.join("npx");
    io_ok(fs::write(
        &npx_path,
        "#!/bin/sh\nif [ -n \"$HARNESS_FAKE_FAIL\" ]; then echo 'test result: FAILED. 0 passed; 1 failed' >&2; exit 1; fi\necho noise >&2\nexit 0\n",
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        io_ok(fs::set_permissions(
            &npx_path,
            fs::Permissions::from_mode(0o755),
        ));
    }

    let reg = ComponentRegistry::load_from_paths(None, Some(&proj));

    let pass = run_ok(run_component(&reg, "pass", &[], false, &root, 10, 32_768).await);
    assert_eq!(pass.exit_code, 0);
    assert_eq!(pass.output, "exit_code: 0\nPASS\n");

    let fail = run_ok(run_component(&reg, "fail", &[], false, &root, 10, 32_768).await);
    assert_eq!(fail.exit_code, 1);
    assert!(fail.output.starts_with("exit_code: 1"));
    assert!(fail.output.contains("FAIL"));
    assert!(fail.output.contains("test result: FAILED"));

    let raw = run_ok(run_component(&reg, "fail", &[], true, &root, 10, 32_768).await);
    assert_eq!(raw.exit_code, 1);
    assert!(raw.output.contains("test result: FAILED"));
    assert!(!raw.output.contains("FAIL ("));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn timeout_for_command_resolves_harness_run_depends_prefixes_and_cycles() {
    let root = unique_tmpdir("timeout-resolve");
    let proj = root.join(".harness");
    io_ok(fs::create_dir_all(&proj));
    io_ok(fs::write(
        proj.join("components.json"),
        r#"{
            "components": {
                "fmt": {
                    "command": "cargo fmt --check",
                    "read_only": true
                },
                "test": {
                    "command": "cargo test",
                    "match_prefixes": ["cargo test"],
                    "read_only": true,
                    "timeout_secs": 420
                },
                "verify": {
                    "command": "./scripts/check.sh",
                    "read_only": true,
                    "timeout_secs": 600
                },
                "check": {
                    "depends": ["fmt", "test"],
                    "read_only": true
                },
                "cycle_a": {
                    "depends": ["cycle_b"]
                },
                "cycle_b": {
                    "depends": ["cycle_a"]
                }
            }
        }"#,
    ));

    let reg = ComponentRegistry::load_from_paths(None, Some(&proj));
    assert_eq!(
        reg.timeout_for_command("harness run verify", 300),
        Some(600)
    );
    assert_eq!(
        reg.timeout_for_command("harness run --raw verify", 300),
        Some(600)
    );
    assert_eq!(reg.timeout_for_command("harness run check", 300), Some(720));
    assert_eq!(
        reg.timeout_for_command("RUST_LOG=debug cargo test --workspace", 300),
        Some(420)
    );
    assert_eq!(reg.timeout_for_command("harness run cycle_a", 300), None);
    assert_eq!(reg.timeout_for_command("echo hi", 300), None);

    let _ = fs::remove_dir_all(&root);
}
