#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use ratatui::layout::Rect;

use crate::theme::Theme;
use harness_agent::agent::{Agent, AgentEvent, AgentHandle, CancelToken, ExecutionMode};
use harness_agent::config::Config;
use harness_agent::tool::{ToolKind, ToolOutput, ToolRoute};

use super::events::{handle_agent_event, is_complete_slash_command};
use super::CopyTarget;
use crate::state::QueuedPrompt;
use crate::state::{MouseSelection, PendingApproval, ScrollState, UiState};
use harness_agent::session::TranscriptItem;

fn test_config() -> Config {
    Config {
        no_stream: true,
        ..Config::default()
    }
}

pub(crate) use super::test_support::MockProvider;

#[test]
fn extracts_last_assistant_tool_and_full_transcript() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    assert!(app.extract_copy_text(CopyTarget::LastAssistant).is_none());

    app.transcript
        .push(TranscriptItem::User("run 2+2".to_string()));
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolRoute::Builtin(ToolKind::ExecuteCode),
        command: "print(4)".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "4\n".to_string(),
            stderr: String::new(),

            promoted_job_id: None,
        },
        summary: None,
        duration_ms: None,
        images: Vec::new(),
    });
    app.transcript
        .push(TranscriptItem::Assistant("The result is 4.".to_string()));

    let (lbl, txt) = app.extract_copy_text(CopyTarget::LastAssistant).unwrap();
    assert_eq!(lbl, "last assistant response");
    assert_eq!(txt, "The result is 4.");

    let (lbl, txt) = app.extract_copy_text(CopyTarget::LastTool).unwrap();
    assert_eq!(lbl, "last tool output");
    assert_eq!(txt, "4\n");

    let (lbl, txt) = app.extract_copy_text(CopyTarget::All).unwrap();
    assert_eq!(lbl, "full transcript");
    assert!(txt.contains("You:\nrun 2+2"));
    assert!(txt.contains("The result is 4."));
}

#[test]
fn extracts_single_and_multiline_mouse_selection() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.transcript_area = Rect::new(1, 2, 10, 2);
    app.visible_cells = vec![
        "Hello rust".chars().map(|c| c.to_string()).collect(),
        "World 1234".chars().map(|c| c.to_string()).collect(),
    ];

    let sel_rev = MouseSelection {
        anchor: (10, 2),
        focus: (7, 2),
    };
    assert_eq!(app.extract_selection_text(sel_rev), "rust");

    let sel_multi = MouseSelection {
        anchor: (7, 2),
        focus: (5, 3),
    };
    assert_eq!(app.extract_selection_text(sel_multi), "rust\nWorld");
}

#[test]
fn manual_scroll_is_preserved_across_agent_events() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.max_scroll = 50;

    app.scroll_up(3);
    app.scroll_up(3);
    assert_eq!(app.scroll_state, ScrollState::Manual(44));

    let mut active_task = None;
    handle_agent_event(
        &mut app,
        AgentEvent::AssistantDelta("working...".to_string()),
        &mut active_task,
    );
    handle_agent_event(&mut app, AgentEvent::AssistantMessageDone, &mut active_task);
    handle_agent_event(
        &mut app,
        AgentEvent::Executing {
            kind: ToolRoute::Builtin(ToolKind::Bash),
            command: "echo hi".to_string(),
            call_id: "call_1".to_string(),
        },
        &mut active_task,
    );
    handle_agent_event(
        &mut app,
        AgentEvent::ToolResult {
            kind: ToolRoute::Builtin(ToolKind::Bash),
            command: "echo hi".to_string(),
            call_id: "call_1".to_string(),
            output: ToolOutput {
                exit_code: Some(0),
                timed_out: false,
                stdout: "hi\n".to_string(),
                stderr: String::new(),

                promoted_job_id: None,
            },
            summary: None,
            images: Vec::new(),
        },
        &mut active_task,
    );
    handle_agent_event(
        &mut app,
        AgentEvent::Error("transient error".to_string()),
        &mut active_task,
    );
    handle_agent_event(&mut app, AgentEvent::TurnFinished, &mut active_task);

    assert_eq!(app.scroll_state, ScrollState::Manual(44));

    app.scroll_down(3);
    assert_eq!(app.scroll_state, ScrollState::Manual(47));
    app.scroll_down(10);
    assert_eq!(app.scroll_state, ScrollState::FollowBottom);
}

#[test]
fn scroll_up_when_nothing_to_scroll_keeps_follow_bottom() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.max_scroll = 0;

    app.scroll_up(3);
    assert_eq!(app.scroll_state, ScrollState::FollowBottom);
}

#[test]
fn toggling_plan_mode_from_auto_enters_plan() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    assert_eq!(app.mode, ExecutionMode::Auto);
    assert_eq!(app.pre_plan_mode, ExecutionMode::Auto);

    app.toggle_plan_mode();
    assert_eq!(app.mode, ExecutionMode::Plan);
    assert_eq!(app.pre_plan_mode, ExecutionMode::Auto);

    app.toggle_plan_mode();
    assert_eq!(app.mode, ExecutionMode::Auto);
}

#[test]
fn toggling_plan_mode_from_confirm_enters_plan_and_restores() {
    let mode = ExecutionMode::Confirm;
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    assert_eq!(app.mode, ExecutionMode::Confirm);

    app.toggle_plan_mode();
    assert_eq!(app.mode, ExecutionMode::Plan);
    assert_eq!(app.pre_plan_mode, ExecutionMode::Confirm);

    app.toggle_plan_mode();
    assert_eq!(app.mode, ExecutionMode::Confirm);
}

#[test]
fn toggle_auto_approve_from_plan_exits_to_auto() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.enter_plan_mode();
    assert_eq!(app.mode, ExecutionMode::Plan);

    app.toggle_auto_approve();
    assert_eq!(app.mode, ExecutionMode::Auto);
}

#[test]
fn toggle_auto_approve_from_plan_then_confirm_exits_to_confirm() {
    let mode = ExecutionMode::Confirm;
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.enter_plan_mode();
    assert_eq!(app.mode, ExecutionMode::Plan);
    assert_eq!(app.pre_plan_mode, ExecutionMode::Confirm);

    app.toggle_auto_approve();
    assert_eq!(app.mode, ExecutionMode::Confirm);
}

#[test]
fn extracts_last_code_block_and_strips_selection_gutters() {
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.push(TranscriptItem::Assistant(
        "First:\n```python\nx = 1\n```\nSecond:\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```"
            .to_string(),
    ));
    let (lbl, code) = app.extract_copy_text(CopyTarget::LastCodeBlock).unwrap();
    assert_eq!(lbl, "last code block");
    assert_eq!(code, "fn main() {\n    println!(\"hi\");\n}");

    app.transcript_area = Rect::new(1, 2, 16, 2);
    app.visible_cells = vec![
        "  │ let a = 1;  ".chars().map(|c| c.to_string()).collect(),
        "│ let b = 2;    ".chars().map(|c| c.to_string()).collect(),
    ];
    let sel = MouseSelection {
        anchor: (1, 2),
        focus: (16, 3),
    };
    assert_eq!(app.extract_selection_text(sel), "let a = 1;\nlet b = 2;");
}

#[test]
fn readline_editing_and_paste_normalization_work_on_utf8() {
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.insert_str("héllo world\r\nsecond");
    assert_eq!(app.input, "héllo world\nsecond");

    let mut input = crate::state::InputState::from_app(&app);
    input.delete_word_back();
    input.apply_to(&mut app);
    assert_eq!(app.input, "héllo world\n");

    input.move_word_left();
    input.kill_to_end();
    input.apply_to(&mut app);
    assert_eq!(app.input, "héllo ");

    input.kill_to_start();
    input.apply_to(&mut app);
    assert_eq!(app.input, "");
    assert_eq!(app.cursor, 0);
}

#[test]
fn compaction_and_reasoning_events_populate_transcript_and_unread_flag() {
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.max_scroll = 20;
    app.scroll_up(5);
    assert!(!app.unread_below);

    let mut active_task = None;
    handle_agent_event(
        &mut app,
        AgentEvent::ReasoningDelta("thinking step".to_string()),
        &mut active_task,
    );
    handle_agent_event(
        &mut app,
        AgentEvent::AssistantDelta("answer".to_string()),
        &mut active_task,
    );
    handle_agent_event(&mut app, AgentEvent::AssistantMessageDone, &mut active_task);
    handle_agent_event(
        &mut app,
        AgentEvent::ContextCompacted {
            before: 20,
            after: 5,
        },
        &mut active_task,
    );

    assert!(app.unread_below);
    assert!(app.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::Reasoning { text, .. } if text == "thinking step"
    )));
    assert!(app.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::Compacted {
            before: 20,
            after: 5
        }
    )));
}

#[test]
fn slash_command_autocomplete_matches_prefix() {
    let matches = super::matching_slash_commands("/co");
    let names: Vec<&str> = matches.iter().map(|s| s.name).collect();
    assert_eq!(names, vec!["/context", "/compact", "/copy"]);

    assert!(super::matching_slash_commands("/copy code").is_empty());
    assert!(super::matching_slash_commands("hello").is_empty());
}

#[test]
fn complete_slash_command_detection_routes_args_aliases_and_unknown() {
    assert!(is_complete_slash_command("/stats"));
    assert!(is_complete_slash_command("/copy code"));
    assert!(is_complete_slash_command("/model gpt-4o"));
    assert!(is_complete_slash_command("/effort high"));
    assert!(is_complete_slash_command("/skills my-skill do work"));
    assert!(is_complete_slash_command("/exec"));
    assert!(is_complete_slash_command("/exit"));
    assert!(is_complete_slash_command("/unknown"));
    assert!(!is_complete_slash_command("/"));
    assert!(!is_complete_slash_command("/usr/bin/env"));
}

#[test]
fn toggle_auto_approve_never_enters_yolo() {
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.toggle_auto_approve();
    assert_eq!(app.mode, ExecutionMode::Confirm);
    app.toggle_auto_approve();
    assert_eq!(app.mode, ExecutionMode::Auto);
    app.mode = ExecutionMode::Yolo;
    app.toggle_auto_approve();
    assert_eq!(app.mode, ExecutionMode::Confirm);
}

#[tokio::test]
async fn high_risk_approval_blocks_enter_and_accepts_y_or_ctrl_c() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tokio::sync::oneshot;

    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Confirm,
        Theme::Ansi,
    );
    let (reply_tx, mut reply_rx) = oneshot::channel();
    app.pending_approval = Some(PendingApproval {
        kind: harness_agent::tool::ToolRoute::Builtin(harness_agent::tool::ToolKind::Bash),
        command: "rm -rf /tmp/test".to_string(),
        timeout_secs: 30,
        warning: Some("Destructive delete".to_string()),
        background: None,
        reply: reply_tx,
    });
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(MockProvider);
    let cfg = test_config();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Confirm), tx.clone());
    let mut active_task = None;

    // Enter must NOT approve a high-risk command.
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(app.pending_approval.is_some());
    assert!(reply_rx.try_recv().is_err());

    // Ctrl+C must decline it.
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(app.pending_approval.is_none());
    assert_eq!(
        reply_rx.try_recv().ok(),
        Some(harness_agent::agent::ApprovalDecision::Decline)
    );
}

#[tokio::test]
async fn ctrl_j_and_shift_enter_insert_newline_plain_enter_sends_multiline_prompt() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::AgentStatus;

    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        mode,
        Theme::Ansi,
    );

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(MockProvider);
    let mut cfg = test_config();
    cfg.max_turns = Some(2);
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Auto), tx.clone());
    let mut active_task = None;

    super::handle_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    super::handle_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    super::handle_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert_eq!(app.input, "h\nt");

    super::handle_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert_eq!(app.input, "h\nt\n");

    super::handle_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(app.input.is_empty());
    assert!(matches!(app.status, AgentStatus::Thinking));
    if let Some(task) = active_task.take() {
        task.abort();
    }
}

#[tokio::test]
async fn plain_editing_reducer_preserves_utf8_input() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(MockProvider);
    let cfg = test_config();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Auto), tx.clone());
    let mut active_task = None;

    for character in ['a', '🚀', 'é'] {
        super::handle_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
            &agent,
            &tx,
            &mut active_task,
        )
        .await;
    }
    assert_eq!(app.input, "a🚀é");
    super::handle_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    super::handle_key_event(
        &mut app,
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert_eq!(app.input, "aé");
    assert_eq!(app.cursor, 1);
    if let Some(task) = active_task.take() {
        task.abort();
    }
}

#[test]
fn parses_file_paths_from_tool_headlines() {
    let bash = ToolRoute::Builtin(ToolKind::Bash);
    let cases: &[(&str, Option<(&str, bool)>)] = &[
        ("cat src/main.rs", Some(("src/main.rs", false))),
        ("head -n 20 README.md", Some(("README.md", false))),
        ("sed -n '1,10p' Cargo.toml", Some(("Cargo.toml", false))),
        ("nl -ba notes.txt", Some(("notes.txt", false))),
        ("ls src", Some(("src", false))),
        ("ls ./", Some(("./", true))),
        ("cat .env", Some((".env", false))),
        ("cat file.txt | head", None),
        ("git status", None),
        ("echo hi", None),
        ("cargo test", None),
        ("rg -n foo src", None),
    ];
    for (command, expected) in cases {
        let parsed = crate::ui::parse_tool_path(&bash, command);
        let got = parsed.as_ref().map(|p| (p.raw.as_str(), p.is_dir));
        assert_eq!(got, *expected, "command: {command}");
    }
}

#[test]
fn expands_relative_and_home_paths_against_workdir() {
    let workdir = std::path::Path::new("/tmp/project");
    let rel = crate::ui::ToolPath {
        raw: "src/main.rs".to_string(),
        is_dir: false,
    };
    assert_eq!(
        rel.expanded(workdir),
        std::path::PathBuf::from("/tmp/project/src/main.rs")
    );

    let abs = crate::ui::ToolPath {
        raw: "/etc/hosts".to_string(),
        is_dir: false,
    };
    assert_eq!(
        abs.expanded(workdir),
        std::path::PathBuf::from("/etc/hosts")
    );

    let dot = crate::ui::ToolPath {
        raw: ".".to_string(),
        is_dir: true,
    };
    assert_eq!(
        dot.expanded(workdir),
        std::path::PathBuf::from("/tmp/project")
    );
}

#[test]
fn resolves_and_copies_path_for_tool_result_cell() {
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp/project".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolRoute::Builtin(ToolKind::Bash),
        command: "cat src/main.rs".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "fn main() {}\n".to_string(),
            stderr: String::new(),

            promoted_job_id: None,
        },
        summary: None,
        duration_ms: None,
        images: Vec::new(),
    });
    assert!(app.resolve_cell_path(0).is_some());

    app.transcript
        .push(TranscriptItem::Assistant("no path here".to_string()));
    assert!(app.resolve_cell_path(1).is_none());
}

#[tokio::test]
async fn tui_intercepts_pasted_oauth_callback_without_leaking_code_to_agent_or_history() {
    use super::events::{dispatch_user_prompt, handle_agent_event};
    use crate::state::PendingMcpAuth;
    use tokio::sync::{mpsc, oneshot};

    let mut app = UiState::new(
        "m".to_string(),
        "/tmp/project".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let (paste_tx, mut paste_rx) = mpsc::unbounded_channel::<String>();
    let (cancel_tx, _cancel_rx) = oneshot::channel::<()>();
    app.pending_mcp_auth = Some(PendingMcpAuth {
        attempt_id: 1,
        server_name: "remote".to_string(),
        paste_tx: Some(paste_tx),
        cancel_tx: Some(cancel_tx),
    });

    let client = Arc::new(MockProvider);
    let cfg = Config::default();
    let (event_tx, _event_rx) = mpsc::unbounded_channel();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, app.mode), event_tx.clone());
    let mut active_task = None;

    let callback_url = "http://127.0.0.1:51234/callback?code=super_secret_code&state=st_123";
    dispatch_user_prompt(
        &mut app,
        callback_url.to_string(),
        Vec::new(),
        &agent,
        &event_tx,
        &mut active_task,
    )
    .await;

    assert!(
        active_task.is_none(),
        "pasted OAuth callback must not trigger an LLM turn"
    );
    assert!(
        app.history.is_empty(),
        "secret authorization code must not enter input history"
    );
    assert_eq!(paste_rx.recv().await.as_deref(), Some(callback_url));

    handle_agent_event(
        &mut app,
        harness_agent::agent::AgentEvent::McpAuthFinished {
            attempt_id: 1,
            name: "remote".to_string(),
            result: Ok(3),
        },
        &mut active_task,
    );
    assert!(app.pending_mcp_auth.is_none());
    assert!(app.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::System(s) if s.contains("Signed in to MCP server 'remote' (3 tools available)")
    )));
}

#[tokio::test]
async fn vim_mode_toggle_normal_motions_and_insert_transitions() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::VimMode as PubVimMode;
    use crate::state::VimMode;

    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    assert!(app.vim_mode.is_none());

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(MockProvider);
    let mut cfg = test_config();
    cfg.max_turns = Some(2);
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Auto), tx.clone());
    let mut active_task = None;

    macro_rules! send {
        ($code:expr) => {
            super::handle_key_event(
                &mut app,
                KeyEvent::new($code, KeyModifiers::NONE),
                &agent,
                &tx,
                &mut active_task,
            )
            .await
        };
    }

    send!(KeyCode::Char('v'));
    assert_eq!(app.input, "v");
    assert!(app.vim_mode.is_none());
    app.input.clear();
    app.cursor = 0;

    app.vim_mode = Some(VimMode::Insert);
    send!(KeyCode::Char('a'));
    assert_eq!(app.input, "a");
    assert_eq!(app.vim_mode, Some(PubVimMode::Insert));

    send!(KeyCode::Char('b'));
    assert_eq!(app.input, "ab");

    send!(KeyCode::Esc);
    assert_eq!(app.vim_mode, Some(VimMode::Normal));

    send!(KeyCode::Char('h'));
    assert_eq!(app.cursor, 1);
    send!(KeyCode::Char('0'));
    assert_eq!(app.cursor, 0);
    send!(KeyCode::Char('$'));
    assert_eq!(app.cursor, 2);
    send!(KeyCode::Char('h'));
    assert_eq!(app.cursor, 1);
    send!(KeyCode::Char('x'));
    assert_eq!(app.input, "a");
    assert_eq!(app.cursor, 1);

    send!(KeyCode::Char('i'));
    assert_eq!(app.vim_mode, Some(VimMode::Insert));
    send!(KeyCode::Char('Z'));
    assert_eq!(app.input, "aZ");
    assert_eq!(app.cursor, 2);

    send!(KeyCode::Esc);
    send!(KeyCode::Char('d'));
    send!(KeyCode::Char('d'));
    assert_eq!(app.input, "");

    send!(KeyCode::Char('o'));
    assert_eq!(app.vim_mode, Some(VimMode::Insert));
    assert_eq!(app.input, "\n");
    assert_eq!(app.cursor, 1);
}

#[tokio::test]
async fn vim_normal_j_k_scroll_transcript() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use crate::state::VimMode;

    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.vim_mode = Some(VimMode::Normal);
    app.max_scroll = 20;
    app.transcript_viewport_height = 10;
    app.scroll_state = ScrollState::FollowBottom;

    let key = |code: KeyCode| KeyEvent::new(code, KeyModifiers::NONE);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(MockProvider);
    let mut cfg = test_config();
    cfg.max_turns = Some(2);
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Auto), tx.clone());
    let mut active_task = None;

    // k scrolls up from FollowBottom to Manual(19)
    super::handle_key_event(
        &mut app,
        key(KeyCode::Char('k')),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    match app.scroll_state {
        ScrollState::Manual(offset) => assert_eq!(offset, 19),
        other => panic!("expected Manual(19), got {other:?}"),
    }

    // j scrolls back down toward bottom (FollowBottom)
    super::handle_key_event(
        &mut app,
        key(KeyCode::Char('j')),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert_eq!(app.scroll_state, ScrollState::FollowBottom);

    // Single g does not scroll yet; second g (gg) jumps to top (Manual(0))
    super::handle_key_event(
        &mut app,
        key(KeyCode::Char('g')),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert_eq!(app.scroll_state, ScrollState::FollowBottom);
    super::handle_key_event(
        &mut app,
        key(KeyCode::Char('g')),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    match app.scroll_state {
        ScrollState::Manual(offset) => assert_eq!(offset, 0),
        other => panic!("expected Manual(0), got {other:?}"),
    }

    // G jumps back to bottom
    super::handle_key_event(
        &mut app,
        key(KeyCode::Char('G')),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert_eq!(app.scroll_state, ScrollState::FollowBottom);
}

fn run_hint_subprocess(test_name: &str) -> String {
    let Ok(exe) = std::env::current_exe() else {
        return String::new();
    };
    let Ok(output) = std::process::Command::new(exe)
        .arg("--exact")
        .args([test_name])
        .env("RUST_TEST_NOCAPTURE", "1")
        .output()
    else {
        return String::new();
    };
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn resume_hint_prints_resume_command_for_active_session() {
    let stdout = run_hint_subprocess("tui::tests::resume_hint_stdout_capture");
    assert!(stdout.contains("Resume this session with: harness --resume"));
}

#[test]
fn resume_hint_stdout_capture() {
    super::print_resume_hint("1234-abcd", true);
}

#[test]
fn resume_hint_skipped_without_conversation() {
    let stdout = run_hint_subprocess("tui::tests::resume_hint_silent_without_conversation");
    assert!(!stdout.contains("Resume this session with:"));
}

#[test]
fn resume_hint_silent_without_conversation() {
    super::print_resume_hint("1234-abcd", false);
}

#[tokio::test]
async fn cmd_c_copies_mouse_selection() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript_area = Rect::new(0, 0, 10, 2);
    app.visible_cells = vec![
        "Hello rust".chars().map(|c| c.to_string()).collect(),
        "World 1234".chars().map(|c| c.to_string()).collect(),
    ];
    app.selection = Some(MouseSelection {
        anchor: (10, 0),
        focus: (7, 0),
    });

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(MockProvider);
    let cfg = test_config();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Auto), tx.clone());
    let mut active_task = None;

    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::SUPER),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;

    let toast = app.toast_stack.last().expect("toast shown");
    assert!(toast.message.contains("selection"));
    assert!(app.selection.is_none());
}

#[tokio::test]
async fn double_esc_cancels_running_turn() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(MockProvider);
    let cfg = test_config();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Auto), tx.clone());

    let cancel = CancelToken::new();
    let cancel_watch = cancel.clone();
    let tx_watch = tx.clone();
    tokio::spawn(async move {
        cancel_watch.cancelled().await;
        let _ = tx_watch.send(AgentEvent::TurnFinished);
    });
    let mut active_task = Some(super::events::ActiveTask::Turn {
        cancel,
        track_snapshot: false,
    });
    app.set_status(crate::state::AgentStatus::Thinking);

    // First Esc arms the double-press; the turn keeps running.
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(app.last_esc_at.is_some());
    assert!(active_task.is_some());
    assert!(matches!(app.status, crate::state::AgentStatus::Thinking));
    assert!(app
        .toast_stack
        .iter()
        .any(|t| t.message.contains("Press Esc again")));

    // Second Esc within the window cancels the turn.
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(app.last_esc_at.is_none());
    assert!(matches!(app.status, crate::state::AgentStatus::Idle));

    // The repair task finishes the turn.
    let mut done = false;
    let mut finished = false;
    for _ in 0..50 {
        match rx.try_recv() {
            Ok(AgentEvent::AssistantMessageDone) => done = true,
            Ok(AgentEvent::TurnFinished) => finished = true,
            Ok(_) => {}
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(_) => break,
        }
        if done && finished {
            break;
        }
    }
    assert!(done);
    assert!(finished);
}

#[tokio::test]
async fn stale_first_esc_does_not_cancel() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(MockProvider);
    let cfg = test_config();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Auto), tx.clone());
    // A turn is running, so Esc arming applies; a stale first press re-arms
    // instead of cancelling.
    let cancel = CancelToken::new();
    let mut active_task = Some(super::events::ActiveTask::Turn {
        cancel,
        track_snapshot: false,
    });

    app.last_esc_at = Some(
        std::time::Instant::now()
            - super::events::cancel::ESC_DOUBLE_PRESS_WINDOW
            - std::time::Duration::from_millis(50),
    );

    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(app.last_esc_at.is_some());
    assert!(active_task.is_some());
    assert!(app
        .toast_stack
        .iter()
        .any(|t| t.message.contains("Press Esc again")));
}

#[tokio::test]
async fn single_esc_while_idle_pops_queued_message_without_cancel() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = String::new();
    app.queued_messages.push_back(QueuedPrompt::text("queued"));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(MockProvider);
    let cfg = test_config();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Auto), tx.clone());
    let mut active_task = None;

    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    // Idle Esc keeps its old behavior: pop the queued message, never cancel.
    assert!(app.last_esc_at.is_none());
    assert_eq!(app.input, "queued");
    assert!(app.toast_stack.is_empty());
}

fn temp_test_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "harness_tui_{}_{}_{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    if std::fs::create_dir_all(&dir).is_err() {
        panic!("create temp dir {}", dir.display());
    }
    dir
}

#[test]
fn theme_cmd_auto_clears_saved_pref_and_selects_tinted_theme() {
    let dir = temp_test_dir("theme_auto");
    let store = harness_agent::prefs::PrefsStore::at_path(dir.join("prefs.json"));

    let mut app = UiState::new(
        "m".to_string(),
        dir.display().to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.prefs_store = Some(store);

    super::commands::misc_cmds::theme_cmd(&mut app, "ansi");
    assert_eq!(app.theme, Theme::Ansi);
    let saved = app.prefs_store.as_ref().and_then(|s| s.load().ok());
    assert_eq!(saved.and_then(|p| p.theme), Some(Theme::Ansi));

    super::commands::misc_cmds::theme_cmd(&mut app, "auto");
    assert!(
        matches!(app.theme, Theme::Dark | Theme::Light),
        "expected auto theme to resolve to dark or light, got {:?}",
        app.theme
    );
    let cleared = app.prefs_store.as_ref().and_then(|s| s.load().ok());
    assert_eq!(cleared.and_then(|p| p.theme), None);
    assert!(
        app.transcript
            .iter()
            .any(|item| matches!(item, TranscriptItem::System(text) if text.contains("Theme set to auto ("))),
        "transcript: {:?}",
        app.transcript
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn job_finished_updates_badge_without_transcript_line() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    let mut active_task = None;
    handle_agent_event(
        &mut app,
        AgentEvent::Executing {
            kind: ToolRoute::Builtin(ToolKind::Bash),
            command: "[background] sleep 1".to_string(),
            call_id: "call_bg".to_string(),
        },
        &mut active_task,
    );
    assert_eq!(app.active_jobs, 1);

    handle_agent_event(
        &mut app,
        AgentEvent::JobFinished {
            id: 1,
            exit_code: Some(0),
            command: "sleep 1".to_string(),
        },
        &mut active_task,
    );

    assert_eq!(app.active_jobs, 0);
    assert!(
        !app.transcript.iter().any(
            |item| matches!(item, TranscriptItem::System(text) if text.contains("finished (exit"))
        ),
        "job completion should not add a transcript line, got: {:?}",
        app.transcript
    );
}

type BangSetup = (
    UiState,
    AgentHandle,
    tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
);

fn bang_test_setup(mode: ExecutionMode) -> BangSetup {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(MockProvider);
    let cfg = test_config();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, mode), tx.clone());
    let app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    (app, agent, tx, rx)
}

fn type_enter(app: &mut UiState, text: &str) {
    for ch in text.chars() {
        app.insert_char(ch);
    }
}

#[tokio::test]
async fn model_command_with_argument_is_not_sent_as_prompt() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(MockProvider);
    let agent = AgentHandle::spawn(
        Agent::new(client, &test_config(), ExecutionMode::Auto),
        tx.clone(),
    );
    let mut active_task = None;

    type_enter(&mut app, "/model gpt-5");
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;

    assert_eq!(app.model, "gpt-5");
    assert!(active_task.is_none());
    assert!(rx.try_recv().is_err());
    assert!(!app.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::User(text) if text == "/model gpt-5"
    )));
}

#[tokio::test]
async fn effort_selection_survives_model_switches_and_persists_per_model() {
    let dir = temp_test_dir("effort_models");
    let store = harness_agent::prefs::PrefsStore::at_path(dir.join("prefs.json"));
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        dir.display().to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.prefs_store = Some(store.clone());

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(harness_agent::llm::OpenAiClient::new(
        "https://api.openai.com/v1".to_string(),
        None,
        "gpt-4o".to_string(),
        None,
    ));
    let cfg = {
        let mut cfg = test_config();
        cfg.model = Some("gpt-4o".to_string());
        cfg
    };
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, ExecutionMode::Auto), tx.clone());
    let mut active_task = None;

    super::commands::handle_slash_command(&mut app, "/effort high", &agent, &tx, &mut active_task)
        .await;
    assert_eq!(
        app.reasoning_effort,
        Some(harness_agent::config::ReasoningEffort::High)
    );
    let prefs = store
        .load()
        .unwrap_or_else(|err| panic!("failed to load prefs: {err}"));
    assert_eq!(
        prefs.reasoning_effort_pref_for("gpt-4o"),
        Some(Some(harness_agent::config::ReasoningEffort::High))
    );

    super::commands::handle_slash_command(&mut app, "/model gpt-5", &agent, &tx, &mut active_task)
        .await;
    assert_eq!(app.model, "gpt-5");
    assert_eq!(app.reasoning_effort, None);
    assert_eq!(agent.snapshot().reasoning_effort, None);

    super::commands::handle_slash_command(&mut app, "/effort low", &agent, &tx, &mut active_task)
        .await;
    assert_eq!(
        app.reasoning_effort,
        Some(harness_agent::config::ReasoningEffort::Low)
    );

    super::commands::handle_slash_command(&mut app, "/model gpt-4o", &agent, &tx, &mut active_task)
        .await;
    assert_eq!(
        app.reasoning_effort,
        Some(harness_agent::config::ReasoningEffort::High)
    );

    let prefs = store
        .load()
        .unwrap_or_else(|err| panic!("failed to load prefs: {err}"));
    assert_eq!(
        prefs.reasoning_effort_pref_for("gpt-4o"),
        Some(Some(harness_agent::config::ReasoningEffort::High))
    );
    assert_eq!(
        prefs.reasoning_effort_pref_for("gpt-5"),
        Some(Some(harness_agent::config::ReasoningEffort::Low))
    );
    assert_eq!(prefs.model.as_deref(), Some("gpt-4o"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn bang_shell_success_injects_and_persists_transcript() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (mut app, agent, tx, mut rx) = bang_test_setup(ExecutionMode::Auto);
    let mut active_task: Option<super::events::ActiveTask> = None;
    type_enter(&mut app, "!echo hello-bang");
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(active_task.is_some());
    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev,
        AgentEvent::UserShellDone { success: true, .. }
    ));
    if let AgentEvent::UserShellDone {
        task_gen,
        command,
        output,
        success,
        duration_ms,
    } = ev
    {
        assert_eq!(command, "echo hello-bang");
        assert!(success);
        assert!(output.stdout.contains("hello-bang"));
        assert!(
            super::events::handle_user_shell_done(
                &mut app,
                super::events::UserShellResult {
                    task_gen,
                    command,
                    output,
                    success,
                    duration_ms,
                },
                &agent,
                &mut active_task
            )
            .await
        );
    }
    assert!(active_task.is_none());
    assert!(matches!(app.status, crate::state::AgentStatus::Idle));
    assert!(app.session_dirty);
    assert!(app
        .transcript
        .iter()
        .any(|i| matches!(i, TranscriptItem::User(s) if s == "!echo hello-bang")));
    assert!(app.transcript.iter().any(
        |i| matches!(i, TranscriptItem::ToolResult { command, .. } if command == "echo hello-bang")
    ));
    let msgs = agent.snapshot().messages;
    assert!(msgs
        .last()
        .unwrap()
        .text()
        .unwrap_or("")
        .contains("$ echo hello-bang"));
}

#[tokio::test]
async fn bang_shell_failure_transcript_only_no_injection() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (mut app, agent, tx, mut rx) = bang_test_setup(ExecutionMode::Auto);
    let mut active_task: Option<super::events::ActiveTask> = None;
    type_enter(&mut app, "!exit 3");
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    if let AgentEvent::UserShellDone {
        task_gen,
        command,
        output,
        success,
        duration_ms,
    } = ev
    {
        assert!(!success);
        assert_eq!(output.exit_code, Some(3));
        super::events::handle_user_shell_done(
            &mut app,
            super::events::UserShellResult {
                task_gen,
                command,
                output,
                success,
                duration_ms,
            },
            &agent,
            &mut active_task,
        )
        .await;
    }
    assert!(active_task.is_none());
    assert_eq!(agent.snapshot().messages.len(), 1);
}

#[tokio::test]
async fn bang_blocked_in_plan_mode_and_when_busy() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (mut app, agent, tx, _rx) = bang_test_setup(ExecutionMode::Plan);
    let mut active_task: Option<super::events::ActiveTask> = None;
    type_enter(&mut app, "!ls");
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(active_task.is_none());
    assert!(app.queued_messages.is_empty());
    assert!(app
        .transcript
        .iter()
        .any(|i| matches!(i, TranscriptItem::System(s) if s.contains("Plan Mode"))));

    let (mut app2, agent2, tx2, _rx2) = bang_test_setup(ExecutionMode::Auto);
    let mut active_task2 = Some(super::events::ActiveTask::Turn {
        cancel: CancelToken::new(),
        track_snapshot: false,
    });
    type_enter(&mut app2, "!ls");
    super::test_support::handle_key_event_for_test(
        &mut app2,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent2,
        &tx2,
        &mut active_task2,
    )
    .await;
    assert!(app2.queued_messages.is_empty());
    assert!(app2.toast_stack.iter().any(|t| t.message.contains("Wait")));
}

#[tokio::test]
async fn bang_cancel_mid_shell_aborts_without_turn_events() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (mut app, agent, tx, mut rx) = bang_test_setup(ExecutionMode::Auto);
    let mut active_task: Option<super::events::ActiveTask> = None;
    type_enter(&mut app, "!sleep 30");
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(active_task.is_some());
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(active_task.is_none());
    assert!(matches!(app.status, crate::state::AgentStatus::Idle));
    // No UserShellDone / TurnFinished should arrive.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(rx.try_recv().is_err());
    assert_eq!(agent.snapshot().messages.len(), 1);
}

#[tokio::test]
async fn skills_command_push_resets_history_index() {
    use tokio::sync::mpsc;

    let tmp = std::env::temp_dir().join(format!(
        "harness_skills_history_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or_default()
    ));
    let skill_dir = tmp.join(".harness").join("skills").join("demo");
    match std::fs::create_dir_all(&skill_dir) {
        Ok(()) => {}
        Err(e) => panic!("create skill dir: {e}"),
    }
    match std::fs::write(skill_dir.join("SKILL.md"), "# Demo skill body\n") {
        Ok(()) => {}
        Err(e) => panic!("write SKILL.md: {e}"),
    }

    let mut app = UiState::new(
        "m".to_string(),
        tmp.to_string_lossy().to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.history.push("first prompt".to_string());
    app.history_idx = Some(0);

    let client = Arc::new(MockProvider);
    let cfg = Config::default();
    let (event_tx, _event_rx) = mpsc::unbounded_channel();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, app.mode), event_tx.clone());
    let mut active_task = None;

    super::commands::skills_cmd_for_test(&mut app, &agent, &event_tx, &mut active_task, "demo")
        .await;

    assert!(
        app.history.contains(&"/skills demo".to_string()),
        "skill invocation should be pushed to history"
    );
    assert_eq!(
        app.history_idx, None,
        "pushing to history must reset the navigation index"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn form_elicitation_enter_submits_typed_json() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tokio::sync::{mpsc, oneshot};

    use harness_agent::mcp::types::{ElicitKind, ElicitReply, ElicitRequest};

    let mut app = UiState::new(
        "m".to_string(),
        "/tmp/project".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let (reply_tx, mut reply_rx) = oneshot::channel::<ElicitReply>();
    app.pending_elicitation = Some(crate::state::PendingElicitation {
        server: "srv".to_string(),
        tool: "form_tool".to_string(),
        request: ElicitRequest {
            kind: ElicitKind::Form,
            message: None,
            schema: None,
            url: None,
        },
        reply: reply_tx,
    });
    app.input = "{\"a\":1}".to_string();
    app.cursor = app.input.chars().count();

    let client = Arc::new(MockProvider);
    let cfg = Config::default();
    let (event_tx, _event_rx) = mpsc::unbounded_channel();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, app.mode), event_tx.clone());
    let mut active_task = None;

    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &event_tx,
        &mut active_task,
    )
    .await;

    let reply = match reply_rx.try_recv() {
        Ok(reply) => reply,
        Err(err) => panic!("Enter should submit the form immediately: {err}"),
    };
    match reply {
        ElicitReply::Accept(value) => assert_eq!(value, serde_json::json!({"a": 1})),
        other => panic!("expected Accept, got {other:?}"),
    }
    assert!(app.pending_elicitation.is_none());
    assert_eq!(app.input, "");
    assert!(active_task.is_none());
}

#[tokio::test]
async fn ctrl_t_and_mouse_click_after_scroll_toggle_tasks_drawer_without_selection() {
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use tokio::sync::mpsc;

    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/project".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    for i in 0..40 {
        app.transcript
            .push(TranscriptItem::User(format!("msg {i}")));
    }
    app.scroll_state = ScrollState::Manual(5);
    app.tasks = harness_agent::tasks::TaskList {
        items: vec![harness_agent::tasks::TaskItem {
            id: 1,
            title: "Verify bar click".to_string(),
            status: harness_agent::tasks::TaskStatus::InProgress,
            note: None,
        }],
        next_id: 2,
    };

    let mut term = match Terminal::new(TestBackend::new(80, 24)) {
        Ok(t) => t,
        Err(e) => panic!("terminal: {e}"),
    };
    if let Err(e) = crate::ui::draw(&mut term, &mut app, &crate::theme::Palette::ansi()) {
        panic!("draw: {e}");
    }
    let Some(bar_rect) = app.tasks_bar_area else {
        panic!("expected visible tasks_bar_area");
    };

    let client = Arc::new(MockProvider);
    let cfg = Config::default();
    let (event_tx, _event_rx) = mpsc::unbounded_channel();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, app.mode), event_tx.clone());
    let mut active_task = None;

    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
        &agent,
        &event_tx,
        &mut active_task,
    )
    .await;
    assert!(app.show_tasks_drawer);

    // Re-render with drawer open and scrolled transcript, then click the updated visible bar rect
    if let Err(e) = crate::ui::draw(&mut term, &mut app, &crate::theme::Palette::ansi()) {
        panic!("draw open: {e}");
    }
    let Some(updated_bar) = app.tasks_bar_area else {
        panic!("expected updated tasks_bar_area");
    };
    assert_eq!(bar_rect.y, updated_bar.y);
    super::events::handle_mouse_event(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: updated_bar.x + 2,
            row: updated_bar.y,
            modifiers: KeyModifiers::NONE,
        },
        &agent,
        &active_task,
    )
    .await;
    assert!(!app.show_tasks_drawer);
    assert!(app.selection.is_none());
}

#[tokio::test]
async fn slash_tasks_commands_and_clear_vs_new_lifecycle() {
    use tokio::sync::mpsc;

    let dir = temp_test_dir("slash_tasks");
    let task_store = harness_agent::tasks::TaskStore::in_dir(dir.join("tasks"));
    let prefs_store = harness_agent::prefs::PrefsStore::at_path(dir.join("prefs.json"));

    let mut app = UiState::new(
        "gpt-4o".to_string(),
        dir.display().to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.prefs_store = Some(prefs_store.clone());

    let client = Arc::new(MockProvider);
    let cfg = test_config();
    let mut raw_agent = Agent::new(client, &cfg, app.mode);
    raw_agent.bind_task_session(app.session.id.clone(), Some(task_store.clone()));

    let mut seed_list = harness_agent::tasks::TaskList::default();
    let _ = seed_list.apply_action(harness_agent::tool::TasksArgs {
        action: harness_agent::tool::TaskAction::Plan,
        steps: Some(vec!["Persist task".to_string()]),
        id: None,
        next_id: None,
        note: None,
    });
    let _ = task_store.save_checked(&app.session.id, &seed_list, None);
    raw_agent.bind_task_session(app.session.id.clone(), Some(task_store.clone()));
    app.tasks = raw_agent.tasks().clone();

    let (tx, _rx) = mpsc::unbounded_channel();
    let agent = AgentHandle::spawn(raw_agent, tx.clone());
    let mut active_task = None;

    // /tasks show & hide
    super::commands::handle_slash_command(&mut app, "/tasks show", &agent, &tx, &mut active_task)
        .await;
    assert!(app.show_tasks_drawer);
    super::commands::handle_slash_command(&mut app, "/tasks hide", &agent, &tx, &mut active_task)
        .await;
    assert!(!app.show_tasks_drawer);

    // /tasks off persists preference & clears in-memory tasks without deleting .md
    super::commands::handle_slash_command(&mut app, "/tasks off", &agent, &tx, &mut active_task)
        .await;
    assert!(!app.tasks_enabled);
    assert!(app.tasks.is_empty());
    assert!(dir
        .join("tasks")
        .join(format!("{}.md", app.session.id))
        .exists());
    assert_eq!(
        prefs_store.load().ok().and_then(|p| p.tasks_enabled),
        Some(false)
    );

    // /tasks on restores preference and reloads .md
    super::commands::handle_slash_command(&mut app, "/tasks on", &agent, &tx, &mut active_task)
        .await;
    assert!(app.tasks_enabled);
    assert_eq!(app.tasks.total(), 1);
    assert_eq!(
        prefs_store.load().ok().and_then(|p| p.tasks_enabled),
        Some(true)
    );

    // /new preserves previous session's .md file
    let first_id = app.session.id.clone();
    super::commands::handle_slash_command(&mut app, "/new", &agent, &tx, &mut active_task).await;
    assert_ne!(app.session.id, first_id);
    assert!(dir.join("tasks").join(format!("{first_id}.md")).exists());

    // /clear deletes the current bound session's .md file
    let second_id = app.session.id.clone();
    let _ = task_store.save_checked(&second_id, &seed_list, None);
    agent
        .bind_task_session(second_id.clone(), Some(task_store.clone()))
        .await;
    assert!(dir.join("tasks").join(format!("{second_id}.md")).exists());
    super::commands::handle_slash_command(&mut app, "/clear", &agent, &tx, &mut active_task).await;
    assert!(!dir.join("tasks").join(format!("{second_id}.md")).exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn image_slash_commands_backspace_and_dropped_paste_work() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use harness_agent::image::{AttachmentStore, ImageFormat};

    let dir = std::env::temp_dir().join(format!(
        "harness_tui_img_test_{}_{:?}",
        std::process::id(),
        std::time::SystemTime::now()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let img_path = dir.join("sample.png");
    // Write a minimal valid 1x1 PNG (68 bytes).
    let png_1x1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    std::fs::write(&img_path, png_1x1).unwrap_or_else(|e| panic!("write png: {e}"));

    let mut app = UiState::new(
        "m".to_string(),
        dir.to_string_lossy().into_owned(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.attachment_store = Some(AttachmentStore::in_dir(dir.join("attachments")));
    let client = Arc::new(MockProvider);
    let cfg = test_config();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, app.mode), tx.clone());
    let mut active_task = None;

    // /image <path> attaches image
    let cmd = format!("/image {}", img_path.display());
    super::commands::handle_slash_command(&mut app, &cmd, &agent, &tx, &mut active_task).await;
    assert_eq!(app.pending_images.len(), 1);
    assert_eq!(app.pending_images[0].format, ImageFormat::Png);

    // Duplicate attachment is deduplicated
    super::commands::handle_slash_command(&mut app, &cmd, &agent, &tx, &mut active_task).await;
    assert_eq!(app.pending_images.len(), 1);

    // Backspace when input is empty pops pending image
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(app.pending_images.is_empty());

    // Dropped paste attaches only when input is empty
    assert!(super::events::try_attach_dropped_image_paste(
        &mut app,
        &img_path.to_string_lossy()
    ));
    assert_eq!(app.pending_images.len(), 1);

    app.input = "!cp ".to_string();
    assert!(!super::events::try_attach_dropped_image_paste(
        &mut app,
        &img_path.to_string_lossy()
    ));

    // /image clear empties attachments
    super::commands::handle_slash_command(&mut app, "/image clear", &agent, &tx, &mut active_task)
        .await;
    assert!(app.pending_images.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mcp_slash_commands_open_modal_navigate_filter_and_list() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tokio::sync::mpsc;

    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/project".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let client = Arc::new(MockProvider);
    let cfg = Config::default();
    let (tx, _rx) = mpsc::unbounded_channel();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, app.mode), tx.clone());
    let mut active_task = None;

    // `/mcp` opens interactive modal even with no servers configured
    super::commands::handle_slash_command(&mut app, "/mcp", &agent, &tx, &mut active_task).await;
    assert!(app.mcp_selection.is_some());
    assert!(app.has_blocking_modal());

    // Populate modal with sample inventory to test filtering, detail view, and Esc close
    if let Some(ref mut sel) = app.mcp_selection {
        let mut alpha = harness_agent::mcp::McpServerDetail::new(
            "alpha",
            harness_agent::mcp::McpServerStateKind::Up,
            harness_agent::mcp::ConfigSource::Global,
            harness_agent::mcp::McpTransportInfo::Stdio {
                command: "echo".to_string(),
                args: Vec::new(),
            },
        );
        alpha.protocol_version = Some("2025-03-26".to_string());
        let mut beta = harness_agent::mcp::McpServerDetail::new(
            "beta",
            harness_agent::mcp::McpServerStateKind::Down,
            harness_agent::mcp::ConfigSource::Project,
            harness_agent::mcp::McpTransportInfo::Stdio {
                command: "false".to_string(),
                args: Vec::new(),
            },
        );
        beta.status_detail = Some("boom".to_string());
        sel.inventory.servers.push(alpha);
        sel.inventory.servers.push(beta);
    }

    // `j` moves to beta, `Enter` opens Detail view, `Esc` returns to List, `Esc` closes modal
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert_eq!(
        app.mcp_selection.as_ref().map(|s| s.selected_index),
        Some(1)
    );

    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(matches!(
        app.mcp_selection.as_ref().map(|s| s.view),
        Some(crate::state::McpModalView::Detail { .. })
    ));

    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(matches!(
        app.mcp_selection.as_ref().map(|s| s.view),
        Some(crate::state::McpModalView::List)
    ));

    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(app.mcp_selection.is_none());

    // `/mcp list` pushes summary to transcript
    super::commands::handle_slash_command(&mut app, "/mcp list", &agent, &tx, &mut active_task)
        .await;
    assert!(app.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::System(s) if s.contains("No MCP servers configured")
    )));
}

#[test]
fn copy_to_clipboard_uses_osc52_for_remote_and_fallback() {
    let mut osc_buf = Vec::new();
    let mut local_called = false;
    let res = super::clipboard::copy_to_clipboard_with_osc52(
        "remote text",
        true,
        Some(&mut osc_buf),
        |_| {
            local_called = true;
            Ok(())
        },
    );
    assert!(res.is_ok());
    assert!(
        !local_called,
        "remote mode must prefer OSC 52 over local pbcopy/xclip"
    );
    assert_eq!(
        osc_buf,
        harness_agent::osc::format_osc52("remote text").into_bytes()
    );

    let mut osc_buf_local = Vec::new();
    let mut local_called = false;
    let res_local = super::clipboard::copy_to_clipboard_with_osc52(
        "local text",
        false,
        Some(&mut osc_buf_local),
        |_| {
            local_called = true;
            Ok(())
        },
    );
    assert!(res_local.is_ok());
    assert!(local_called);
    assert!(osc_buf_local.is_empty());

    let mut osc_buf_fallback = Vec::new();
    let res_fallback = super::clipboard::copy_to_clipboard_with_osc52(
        "fallback text",
        false,
        Some(&mut osc_buf_fallback),
        |_| Err(anyhow::anyhow!("no xclip")),
    );
    assert!(res_fallback.is_ok());
    assert_eq!(
        osc_buf_fallback,
        harness_agent::osc::format_osc52("fallback text").into_bytes()
    );
}

#[tokio::test]
async fn mouse_slash_command_toggles_capture_and_clears_selection() {
    use tokio::sync::mpsc;

    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/project".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let client = Arc::new(MockProvider);
    let cfg = Config::default();
    let (tx, _rx) = mpsc::unbounded_channel();
    let agent = AgentHandle::spawn(Agent::new(client, &cfg, app.mode), tx.clone());
    let mut active_task = None;
    assert!(app.mouse_capture);
    app.selection = Some(MouseSelection {
        anchor: (1, 1),
        focus: (4, 1),
    });

    super::commands::handle_slash_command(&mut app, "/mouse off", &agent, &tx, &mut active_task)
        .await;
    assert!(!app.mouse_capture);
    assert!(app.selection.is_none());

    super::commands::handle_slash_command(&mut app, "/mouse", &agent, &tx, &mut active_task).await;
    assert!(app.mouse_capture);

    super::commands::handle_slash_command(&mut app, "/mouse bogus", &agent, &tx, &mut active_task)
        .await;
    assert!(app.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::Error(msg) if msg.contains("Unknown argument 'bogus'")
    )));
}

#[tokio::test]
async fn cancelling_background_shell_drains_queued_prompt_and_ignores_stale_done() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut app, agent, tx, _rx) = bang_test_setup(ExecutionMode::Auto);
    let mut active_task: Option<super::events::ActiveTask> = None;

    type_enter(&mut app, "!sleep 30");
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    let stale_gen = match active_task {
        Some(super::events::ActiveTask::Background { task_gen, .. }) => task_gen,
        _ => panic!("expected background active task"),
    };

    // Queue a prompt while the background shell is running.
    type_enter(&mut app, "follow up prompt");
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert_eq!(app.queued_messages.len(), 1);

    // Ctrl+C cancels the background shell; draining queued prompts starts the Turn immediately.
    let was_busy = active_task.is_some();
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(
        super::drain_queued_after_key(was_busy, &mut app, &agent, &tx, &mut active_task).await,
        "queued prompt must not be stranded after cancelling a background task"
    );
    assert!(app.queued_messages.is_empty());
    assert!(matches!(
        active_task,
        Some(super::events::ActiveTask::Turn { .. })
    ));

    // A delayed UserShellDone from the cancelled background task must not hijack the new Turn.
    let finished = super::events::handle_user_shell_done(
        &mut app,
        super::events::UserShellResult {
            task_gen: stale_gen,
            command: "sleep 30".to_string(),
            output: ToolOutput {
                exit_code: Some(0),
                timed_out: false,
                stdout: String::new(),
                stderr: String::new(),

                promoted_job_id: None,
            },
            success: true,
            duration_ms: 10,
        },
        &agent,
        &mut active_task,
    )
    .await;
    assert!(!finished);
    assert!(matches!(
        active_task,
        Some(super::events::ActiveTask::Turn { .. })
    ));

    if let Some(task) = active_task.take() {
        task.abort();
    }
}

#[tokio::test]
async fn overlapping_approvals_queue_without_dropping_and_turn_finished_clears_zombies() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tokio::sync::oneshot;

    let (mut app, agent, tx, _rx) = bang_test_setup(ExecutionMode::Confirm);
    let mut active_task = Some(super::events::ActiveTask::Turn {
        cancel: CancelToken::new(),
        track_snapshot: false,
    });
    app.show_help_modal = true;

    let (tx1, mut rx1) = oneshot::channel();
    let (tx2, mut rx2) = oneshot::channel();
    handle_agent_event(
        &mut app,
        AgentEvent::RequestApproval {
            kind: ToolRoute::Builtin(ToolKind::Bash),
            command: "echo one".to_string(),
            timeout_secs: 30,
            warning: None,
            background: None,
            reply: tx1,
        },
        &mut active_task,
    );
    assert!(
        !app.show_help_modal,
        "higher-priority approval must dismiss help overlay to keep render and key priority coherent"
    );
    handle_agent_event(
        &mut app,
        AgentEvent::RequestApproval {
            kind: ToolRoute::Builtin(ToolKind::Bash),
            command: "echo two".to_string(),
            timeout_secs: 30,
            warning: None,
            background: None,
            reply: tx2,
        },
        &mut active_task,
    );
    assert_eq!(app.approval_queue.len(), 1);
    assert!(rx1.try_recv().is_err());
    assert!(rx2.try_recv().is_err());

    // Approving first advances queue to second without dropping either sender.
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert_eq!(
        rx1.try_recv().ok(),
        Some(harness_agent::agent::ApprovalDecision::Approve)
    );
    assert!(app.pending_approval.is_some());
    assert!(app.approval_queue.is_empty());

    // TurnFinished clears any remaining approval modal and declines cleanly.
    assert!(handle_agent_event(
        &mut app,
        AgentEvent::TurnFinished,
        &mut active_task
    ));
    assert!(app.pending_approval.is_none());
    assert!(app.approval_queue.is_empty());
    assert!(matches!(app.status, crate::state::AgentStatus::Idle));
    assert_eq!(
        rx2.try_recv().ok(),
        Some(harness_agent::agent::ApprovalDecision::Decline)
    );
}

#[tokio::test]
async fn form_elicitation_accepts_typing_and_paste_including_j_k_n_keys() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use harness_agent::mcp::types::{ElicitKind, ElicitReply, ElicitRequest};
    use tokio::sync::oneshot;

    let (mut app, agent, tx, _rx) = bang_test_setup(ExecutionMode::Auto);
    let (reply_tx, mut reply_rx) = oneshot::channel::<ElicitReply>();
    app.pending_elicitation = Some(crate::state::PendingElicitation {
        server: "srv".to_string(),
        tool: "form_tool".to_string(),
        request: ElicitRequest {
            kind: ElicitKind::Form,
            message: None,
            schema: None,
            url: None,
        },
        reply: reply_tx,
    });
    let mut active_task = None;

    // Paste JSON prefix and type keys including 'j', 'k', 'n' without scrolling/cancelling.
    assert!(super::handle_paste_event(&mut app, "{\""));
    for ch in ['j', 'k', 'n', '"', ':', '1', '}'] {
        super::test_support::handle_key_event_for_test(
            &mut app,
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &agent,
            &tx,
            &mut active_task,
        )
        .await;
    }
    assert_eq!(app.input, "{\"jkn\":1}");
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    match reply_rx.try_recv() {
        Ok(ElicitReply::Accept(val)) => assert_eq!(val, serde_json::json!({"jkn": 1})),
        other => panic!("expected Accept, got {other:?}"),
    }
}

#[tokio::test]
async fn stale_auto_approve_does_not_overwrite_yolo_or_newer_mode_change() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tokio::sync::oneshot;

    let (mut app, agent, tx, _rx) = bang_test_setup(ExecutionMode::Confirm);
    app.agent = Some(agent.clone());
    let mut active_task = None;

    let (reply_tx, _reply_rx) = oneshot::channel();
    app.pending_approval = Some(PendingApproval {
        kind: ToolRoute::Builtin(ToolKind::Bash),
        command: "ls".to_string(),
        timeout_secs: 30,
        warning: None,
        background: None,
        reply: reply_tx,
    });

    // User chooses ApproveAll ('a'), then immediately switches to /yolo before AutoApproveChanged arrives.
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    super::commands::handle_slash_command(&mut app, "/yolo on", &agent, &tx, &mut active_task)
        .await;
    assert_eq!(app.mode, ExecutionMode::Yolo);

    handle_agent_event(
        &mut app,
        AgentEvent::AutoApproveChanged(true),
        &mut active_task,
    );
    assert_eq!(app.mode, ExecutionMode::Yolo);
}

#[tokio::test]
async fn manual_rename_sets_manual_title_source_and_resisting_generated_title() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let dir = temp_test_dir("manual_rename");
    let store = harness_agent::session::SessionStore::in_dir(dir.join("sessions"));
    let (mut app, agent, tx, _rx) = bang_test_setup(ExecutionMode::Auto);
    app.session_store = Some(store.clone());
    app.session_dirty = true;
    app.persist_session(agent.snapshot().log);

    app.rename_mode = Some(app.session.id.clone());
    app.input = "My Custom Name".to_string();
    app.cursor = app.input.chars().count();
    let mut active_task = None;
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert_eq!(app.session.title, "My Custom Name");
    assert_eq!(
        app.session.title_source,
        harness_agent::session::TitleSource::Manual
    );
    assert!(app.session.set_generated_title("Auto Title").is_none());
    assert_eq!(app.session.title, "My Custom Name");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn oauth_redirect_pasted_while_turn_active_is_intercepted_not_queued_and_stale_finish_ignored(
) {
    use crate::state::PendingMcpAuth;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tokio::sync::{mpsc, oneshot};

    let (mut app, agent, tx, _rx) = bang_test_setup(ExecutionMode::Auto);
    let (paste_tx, mut paste_rx) = mpsc::unbounded_channel::<String>();
    let (cancel_tx, _cancel_rx) = oneshot::channel::<()>();
    app.pending_mcp_auth = Some(PendingMcpAuth {
        attempt_id: 2,
        server_name: "remote".to_string(),
        paste_tx: Some(paste_tx),
        cancel_tx: Some(cancel_tx),
    });

    let mut active_task = Some(super::events::ActiveTask::Turn {
        cancel: CancelToken::new(),
        track_snapshot: false,
    });
    let url = "http://127.0.0.1:4242/callback?code=secret&state=s1";
    type_enter(&mut app, url);
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;
    assert!(
        app.queued_messages.is_empty(),
        "OAuth callback URL must not enter queued_messages while a turn is active"
    );
    assert_eq!(paste_rx.try_recv().ok().as_deref(), Some(url));

    // Stale McpAuthFinished from attempt 1 must not clear attempt 2.
    handle_agent_event(
        &mut app,
        AgentEvent::McpAuthFinished {
            attempt_id: 1,
            name: "remote".to_string(),
            result: Err("cancelled".to_string()),
        },
        &mut active_task,
    );
    assert!(app.pending_mcp_auth.is_some());
}

#[test]
fn apply_loaded_session_and_relaunch_gate_enforce_clean_boundaries() {
    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.queued_messages.push_back(QueuedPrompt::text("old"));
    app.streaming_content = "partial".to_string();
    app.upgrade_pending = true;
    assert!(!super::can_relaunch_for_upgrade(&app, &None));

    let loaded =
        harness_agent::session::Session::new("m".to_string(), std::path::PathBuf::from("/tmp"));
    app.apply_loaded_session(loaded);
    assert!(app.queued_messages.is_empty());
    assert!(app.streaming_content.is_empty());
    assert!(!app.session_dirty);
    assert!(super::can_relaunch_for_upgrade(&app, &None));

    app.show_help_modal = true;
    assert!(!super::can_relaunch_for_upgrade(&app, &None));
}

#[tokio::test]
async fn undo_rejected_while_turn_active() {
    let (mut app, agent, tx, _rx) = bang_test_setup(ExecutionMode::Auto);
    let mut active_task = Some(super::events::ActiveTask::Turn {
        cancel: CancelToken::new(),
        track_snapshot: true,
    });
    super::commands::handle_slash_command(&mut app, "/undo", &agent, &tx, &mut active_task).await;
    assert!(app
        .toast_stack
        .iter()
        .any(|t| t.message.contains("Wait for current turn")));
}

#[tokio::test]
async fn oauth_redirect_is_swallowed_even_when_paste_rx_is_already_closed() {
    use crate::state::PendingMcpAuth;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tokio::sync::{mpsc, oneshot};

    let (mut app, agent, tx, _rx) = bang_test_setup(ExecutionMode::Auto);
    let (paste_tx, paste_rx) = mpsc::unbounded_channel::<String>();
    drop(paste_rx); // Simulate loopback listener already finishing and closing paste_rx.
    let (cancel_tx, _cancel_rx) = oneshot::channel::<()>();
    app.pending_mcp_auth = Some(PendingMcpAuth {
        attempt_id: 1,
        server_name: "remote".to_string(),
        paste_tx: Some(paste_tx),
        cancel_tx: Some(cancel_tx),
    });

    let mut active_task = None;
    let url = "http://127.0.0.1:4321/callback?code=top_secret_code&state=xyz";
    type_enter(&mut app, url);
    super::test_support::handle_key_event_for_test(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &agent,
        &tx,
        &mut active_task,
    )
    .await;

    assert!(active_task.is_none());
    assert!(app.queued_messages.is_empty());
    assert!(app.history.is_empty());
    assert!(
        !app.transcript
            .iter()
            .any(|i| matches!(i, TranscriptItem::User(s) if s.contains("top_secret_code"))),
        "secret authorization code must never leak into transcript or LLM even after paste_rx closes"
    );
}

#[test]
fn paste_respects_higher_priority_modals_over_picker_filter() {
    use tokio::sync::oneshot;

    let mut app = UiState::new(
        "m".to_string(),
        "/tmp".to_string(),
        false,
        ExecutionMode::Confirm,
        Theme::Ansi,
    );
    let mut sel = crate::state::ModelSelection::new(vec!["m".to_string()], "m".to_string());
    sel.filter.active = true;
    app.model_selection = Some(sel);

    let (tx, _rx) = oneshot::channel();
    app.pending_approval = Some(PendingApproval {
        kind: ToolRoute::Builtin(ToolKind::Bash),
        command: "ls".to_string(),
        timeout_secs: 30,
        warning: None,
        background: None,
        reply: tx,
    });
    assert!(!super::handle_paste_event(&mut app, "leaked"));
    assert_eq!(
        app.model_selection.as_ref().map(|s| s.filter.text.as_str()),
        Some(""),
        "paste must not leak into a background picker while an approval modal is open"
    );
}

#[test]
fn two_step_provider_and_model_picker_navigation() -> anyhow::Result<()> {
    use crate::state::{ModelSelection, ProviderSelection};
    use crate::tui::events::pickers::{
        handle_model_picker_key, handle_provider_picker_key, ModelPickerAction,
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use harness_agent::providers::ProvidersConfig;

    let cfg = ProvidersConfig::parse(
        r#"{
            "providers": {
                "omlx": { "base_url": "http://localhost:8000/v1", "mlx": true },
                "openrouter": { "base_url": "https://openrouter.ai/api/v1", "api_key_env": "OPENROUTER_API_KEY" }
            }
        }"#,
    )?;
    let mut provider_picker = Some(ProviderSelection::from_config(
        &cfg,
        "http://localhost:8000/v1",
        true,
    ));

    // Filter to openrouter and press Enter.
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    assert!(handle_provider_picker_key(&mut provider_picker, key(KeyCode::Char('/'))).is_none());
    for ch in "openrouter".chars() {
        assert!(handle_provider_picker_key(&mut provider_picker, key(KeyCode::Char(ch))).is_none());
    }
    assert!(handle_provider_picker_key(&mut provider_picker, key(KeyCode::Enter)).is_none());
    let chosen = handle_provider_picker_key(&mut provider_picker, key(KeyCode::Enter))
        .ok_or_else(|| anyhow::anyhow!("expected openrouter selection"))?;
    assert_eq!(chosen.name, "openrouter");
    assert!(provider_picker.is_none());

    // Step 2: Esc goes back to providers when a provider is attached.
    let mut model_sel =
        ModelSelection::new(vec!["anthropic/claude-sonnet-4".to_string()], String::new());
    model_sel.provider = Some(chosen.clone());
    let mut model_picker = Some(model_sel);
    assert_eq!(
        handle_model_picker_key(&mut model_picker, key(KeyCode::Esc)),
        ModelPickerAction::BackToProviders
    );
    assert!(model_picker.is_none());

    // Step 2: Enter returns both model and provider.
    let mut model_sel2 =
        ModelSelection::new(vec!["anthropic/claude-sonnet-4".to_string()], String::new());
    model_sel2.provider = Some(chosen.clone());
    let mut model_picker2 = Some(model_sel2);
    assert_eq!(
        handle_model_picker_key(&mut model_picker2, key(KeyCode::Enter)),
        ModelPickerAction::Select {
            model: "anthropic/claude-sonnet-4".to_string(),
            provider: Some(chosen),
        }
    );
    Ok(())
}

#[tokio::test]
async fn jobs_cmd_uses_raw_list_and_retains_settled_finished_jobs() {
    use harness_agent::tool::jobs::meta::{JobMeta, JobState};

    let dir = temp_test_dir("jobs_cmd_settle");
    let (mut app, agent, tx, _rx) = bang_test_setup(ExecutionMode::Auto);
    app.jobs_dir = Some(dir.clone());

    let meta = JobMeta {
        id: 7,
        pid: 999_999, // Dead PID; monitor writes Done(0) shortly after /jobs starts.
        command: "echo done".to_string(),
        started_at: 1,
        finished_at: None,
        timeout_secs: 60,
        timeout: false,
        state: JobState::Running { pid: 999_999 },
        log_path: dir.join("job-7.log").to_string_lossy().into_owned(),
    };
    let meta_path = dir.join("job-7.json");
    if let Ok(json) = serde_json::to_string_pretty(&meta) {
        let _ = std::fs::write(&meta_path, json);
    }

    let meta_path_bg = meta_path.clone();
    let writer = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let mut finished = meta;
        finished.state = JobState::Done { exit_code: Some(0) };
        finished.finished_at = Some(2);
        if let Ok(json) = serde_json::to_string_pretty(&finished) {
            let _ = std::fs::write(&meta_path_bg, json);
        }
    });

    let mut active_task = None;
    super::commands::handle_slash_command(&mut app, "/jobs", &agent, &tx, &mut active_task).await;
    let _ = writer.await;

    assert!(
        app.transcript.iter().any(|item| matches!(
            item,
            TranscriptItem::System(text) if text.contains("echo done") && text.contains("done (exit 0)")
        )),
        "expected /jobs to display settled exit 0 job instead of clobbering or dropping it, transcript: {:?}",
        app.transcript
    );
    let _ = std::fs::remove_dir_all(&dir);
}
