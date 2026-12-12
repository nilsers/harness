use std::path::PathBuf;

use super::{execute_bash, execute_code, tool_definitions, truncate_output, PythonSession};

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
    .unwrap();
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

    // Timeout kills worker; next call spawns a fresh worker cleanly.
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
    assert!(truncated.contains("[truncated 300 bytes]"));
}

#[test]
fn tool_definitions_expose_bash_and_execute_code() {
    let defs = tool_definitions();
    assert_eq!(defs.len(), 2);
    assert_eq!(defs[0].function.name, "bash");
    assert_eq!(defs[0].function.parameters["required"][0], "command");
    assert_eq!(defs[1].function.name, "execute_code");
    assert_eq!(defs[1].function.parameters["required"][0], "code");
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
    .unwrap();
    assert_eq!(output.exit_code, Some(0));
    assert!(output.stdout.starts_with("HHHH"));
    assert!(output.stdout.contains("[truncated "));
    assert!(output.stdout.trim_end().ends_with("TTTT"));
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
    assert!(output.stdout.trim_end().ends_with("TTTT"));
}
