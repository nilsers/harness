#![allow(clippy::unwrap_used, clippy::expect_used)]

use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;
use tokio::sync::oneshot;

use crate::state::{ActiveGoal, QueuedPrompt};
use crate::state::{
    AgentStatus, ModelSelection, MouseSelection, PendingApproval, ScrollState, UiState, VimMode,
};
use crate::theme::{Palette, Theme};
use harness_agent::agent::ExecutionMode;
use harness_agent::session::TranscriptItem;
use harness_agent::tool::{ToolKind, ToolOutput, ToolRoute};

use super::draw;

fn draw_checked(
    terminal: &mut Terminal<TestBackend>,
    app: &mut UiState,
    palette: &Palette,
) -> Result<(), std::io::Error> {
    draw(terminal, app, palette)?;
    Ok(())
}

fn make_terminal(w: u16, h: u16) -> Option<Terminal<TestBackend>> {
    Terminal::new(TestBackend::new(w, h)).ok()
}

fn buffer_to_string(terminal: &Terminal<TestBackend>) -> String {
    let buf = terminal.backend().buffer();
    let mut s = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            s.push_str(buf[(x, y)].symbol());
        }
        s.push('\n');
    }
    s
}

fn draw_to_string(
    terminal: &mut Terminal<TestBackend>,
    app: &mut UiState,
    palette: &Palette,
) -> String {
    match draw(terminal, app, palette) {
        Ok(()) => buffer_to_string(terminal),
        Err(_) => String::new(),
    }
}

#[test]
fn topbar_shows_only_custom_title_and_vim_mode() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.turn_count = 7;
    let Some(mut terminal) = make_terminal(90, 20) else {
        panic!("failed to create test terminal");
    };
    let hidden = draw_to_string(&mut terminal, &mut app, &Palette::ansi());
    assert!(!hidden.contains("harness v"), "hidden top bar:\n{hidden}");
    assert!(!hidden.contains("turn 7"), "turn count:\n{hidden}");

    app.session.title = "  Ship rendering  ".to_string();
    app.vim_mode = Some(VimMode::Normal);
    let shown = draw_to_string(&mut terminal, &mut app, &Palette::ansi());
    assert!(shown
        .lines()
        .next()
        .unwrap_or("")
        .contains("Ship rendering"));
    assert!(shown.lines().next().unwrap_or("").contains("NORMAL"));
    assert!(!shown.contains("harness v"));
    assert!(!shown.contains("turn 7"));

    app.session.title = harness_agent::session::Session::DEFAULT_TITLE.to_string();
    app.vim_mode = Some(VimMode::Insert);
    let insert = draw_to_string(&mut terminal, &mut app, &Palette::ansi());
    assert!(insert.lines().next().unwrap_or("").contains("INSERT"));
    assert!(!insert
        .lines()
        .next()
        .unwrap_or("")
        .contains("Untitled session"));
}

#[test]
fn footer_is_compact_and_keeps_summary_with_shortcuts() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.context_tokens = 25_000;
    app.context_window = 100_000;
    app.active_jobs = 2;
    app.active_goal = Some(ActiveGoal {
        objective: "Test compact footer".to_string(),
        iteration: 2,
        max_iterations: None,
    });
    app.debug_mode = true;
    app.session_cost = 1.25;
    app.reasoning_effort = Some(harness_agent::config::ReasoningEffort::High);
    app.is_mlx = true;

    let Some(mut terminal) = make_terminal(100, 20) else {
        panic!("failed to create test terminal");
    };
    let rendered = draw_to_string(&mut terminal, &mut app, &Palette::ansi());
    let lines: Vec<&str> = rendered.lines().collect();
    let last = lines.len() - 1;
    let footer = lines[last - 1];
    assert!(footer.contains("(auto)") && footer.contains("25%") && footer.contains("100k"));
    assert!(footer.contains("gpt-4o • high"));
    assert!(!footer.contains("tmp/test") && !footer.contains("main"));
    assert!(!footer.contains("debug") && !footer.contains("$") && !footer.contains("mlx"));
    assert!(!footer.contains("chars") && !footer.contains("tok") && !footer.contains("~5"));

    app.active_jobs = 0;
    app.active_goal = None;
    app.model_selection = Some(ModelSelection::new(
        vec!["gpt-4o".to_string()],
        "gpt-4o".to_string(),
    ));
    let modal = draw_to_string(&mut terminal, &mut app, &Palette::ansi());
    assert!(modal.lines().rev().nth(1).unwrap_or("").contains("(auto)"));
    assert!(modal.lines().last().unwrap_or("").contains("Select Model"));

    app.model_selection = None;
    let normal = draw_to_string(&mut terminal, &mut app, &Palette::ansi());
    let lines: Vec<&str> = normal.lines().collect();
    let last = lines.len() - 1;
    assert!(lines[last - 1].contains("(auto)"));
    assert_eq!(lines[last].trim(), "");
}

#[test]
fn input_meta_omits_character_and_token_estimates() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "one\ntwo\nthree".to_string();
    app.cursor = 12;
    let Some(mut terminal) = make_terminal(90, 20) else {
        panic!("failed to create test terminal");
    };
    let rendered = draw_to_string(&mut terminal, &mut app, &Palette::ansi());
    assert!(!rendered.contains("chars") && !rendered.contains("~3 tok"));
    assert!(rendered.contains("Ln 3/3"));
}

#[test]
fn renders_idle_transcript_and_tool_output() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.transcript
        .push(TranscriptItem::User("echo hi".to_string()));
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolRoute::Builtin(ToolKind::ExecuteCode),
        command: "echo hi".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "hi\n".to_string(),
            stderr: String::new(),

            promoted_job_id: None,
        },
        summary: None,
        duration_ms: None,
        images: Vec::new(),
    });
    app.transcript
        .push(TranscriptItem::Assistant("Printed hi.".to_string()));

    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("gpt-4o"));
    assert!(rendered.contains("(auto)"));
    assert!(rendered.contains("execute_code"));
    assert!(rendered.contains('✓'));
    assert!(rendered.contains("Printed hi."));
}

#[test]
fn renders_yolo_mode_footer_tag() {
    let mode = ExecutionMode::Yolo;
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        mode,
        Theme::Ansi,
    );

    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("(yolo)"));
}

#[test]
fn renders_plan_mode_header_and_input() {
    let mode = ExecutionMode::Plan;
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.status = AgentStatus::Idle;

    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("HARNESS"));
    assert!(rendered.contains("PLAN"));
    assert!(rendered.contains("plan>"));
}

#[test]
fn renders_approval_modal_when_pending() {
    let mode = ExecutionMode::Confirm;
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    let (tx, _rx) = oneshot::channel();
    app.status = AgentStatus::AwaitingApproval;
    app.pending_approval = Some(PendingApproval {
        kind: ToolRoute::Builtin(ToolKind::Bash),
        command: "rm -rf /tmp/demo".to_string(),
        timeout_secs: 30,
        warning: Some("Destructive recursive delete (`rm -rf`) detected".to_string()),
        background: None,
        reply: tx,
    });

    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Approve bash?"));
    assert!(rendered.contains("HIGH RISK"));
    assert!(rendered.contains("rm -rf /tmp/demo"));
    assert!(rendered.contains("Approve All"));
}

#[test]
fn renders_mlx_badge_and_live_streaming_output() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "mlx-community/Qwen2.5-Coder-7B".to_string(),
        "/tmp/test".to_string(),
        true,
        mode,
        Theme::Ansi,
    );
    app.reasoning_effort = Some(harness_agent::config::ReasoningEffort::High);
    app.status = AgentStatus::Streaming;
    app.streaming_content = "Generating code".to_string();

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    let footer_line = rendered.lines().rev().nth(1).unwrap_or("");
    assert!(footer_line.contains("mlx-community/Qwen2.5-Coder-7B"));
    assert!(!footer_line.contains("Streaming..."));
    assert!(rendered.contains("Streaming..."));
    assert!(rendered.contains("Generating code▌"));
}

#[test]
fn highlights_selected_transcript_cells_and_populates_visible_cells() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.transcript.clear();
    app.transcript
        .push(TranscriptItem::Assistant("Select me".to_string()));
    app.selection = Some(MouseSelection {
        anchor: (0, 0),
        focus: (5, 0),
    });

    let backend = TestBackend::new(60, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    assert_eq!(app.extract_selection_text(app.selection.unwrap()), "Select");
    let cell = &terminal.backend().buffer()[(1, 0)];
    assert!(cell.modifier.contains(Modifier::REVERSED));
    assert_eq!(cell.bg, Color::Reset);
}

#[test]
fn auto_scroll_shows_end_of_word_wrapped_response() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.transcript.clear();

    let mut response = String::new();
    for i in 0..8 {
        response.push_str(&format!(
            "Paragraph {i}: extraordinarily long_identifier_name_here supercalifragilistic \
             another_very_long_word_boundary_test internationalization.\n\n"
        ));
    }
    response.push_str("FINAL_TAIL_MARKER_VISIBLE");
    app.transcript.push(TranscriptItem::Assistant(response));

    let backend = TestBackend::new(40, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains("FINAL_TAIL_MARKER_VISIBLE"),
        "Expected bottom of wrapped response to be visible:\n{rendered}"
    );
}

#[test]
fn auto_scroll_shows_end_of_wide_unicode_wrapped_response() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.transcript.clear();

    let mut response = String::new();
    for i in 0..6 {
        response.push_str(&format!(
            "行{i}: 日本語の長い文章と 🚀🚀🚀 絵文字と long_english_identifier_token です。\n"
        ));
    }
    response.push_str("UNICODE_END_OK");
    app.transcript.push(TranscriptItem::Assistant(response));

    let backend = TestBackend::new(32, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains("UNICODE_END_OK"),
        "Expected bottom of Unicode wrapped response to be visible:\n{rendered}"
    );
}

#[test]
fn manual_scroll_stays_pinned_when_new_items_arrive() {
    let mode = ExecutionMode::Auto;
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.transcript.clear();
    app.transcript
        .push(TranscriptItem::User("TOP_SENTINEL_LINE".to_string()));
    for i in 0..20 {
        app.transcript
            .push(TranscriptItem::Assistant(format!("Message {i}")));
    }

    let backend = TestBackend::new(80, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    assert!(app.max_scroll > 0);

    app.scroll_state = ScrollState::Manual(0);
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("TOP_SENTINEL_LINE"));

    app.transcript
        .push(TranscriptItem::Assistant("NEW_BOTTOM_MESSAGE".to_string()));
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered_after = buffer_to_string(&terminal);
    assert!(
        rendered_after.contains("TOP_SENTINEL_LINE"),
        "Expected manual scroll position to stay pinned at top:\n{rendered_after}"
    );
    assert!(!rendered_after.contains("NEW_BOTTOM_MESSAGE"));
    assert_eq!(app.scroll_state, ScrollState::Manual(0));
}

#[test]
fn uses_only_terminal_theme_colors() {
    let mode = ExecutionMode::Confirm;
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        true,
        mode,
        Theme::Ansi,
    );
    app.transcript
        .push(TranscriptItem::User("Check theme".to_string()));
    app.transcript.push(TranscriptItem::Assistant(
        "# Heading\n\nUse `inline()` and:\n```rust\nfn main() {}\n```\n> quote\n".to_string(),
    ));
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolRoute::Builtin(ToolKind::Bash),
        command: "echo hi".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "hi\n".to_string(),
            stderr: "warn\n".to_string(),

            promoted_job_id: None,
        },
        summary: None,
        duration_ms: None,
        images: Vec::new(),
    });
    app.selection = Some(MouseSelection {
        anchor: (2, 3),
        focus: (10, 3),
    });

    let backend = TestBackend::new(90, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    let palette = Palette::ansi();
    draw(&mut terminal, &mut app, &palette).unwrap();

    let buf = terminal.backend().buffer();
    for cell in buf.content() {
        assert!(
            cell.fg == palette.code_bg
                || !matches!(
                    cell.fg,
                    Color::Rgb(_, _, _) | Color::Indexed(_) | Color::White | Color::Black
                ),
            "Unexpected hardcoded fg color: {:?}",
            cell.fg
        );
        assert!(
            cell.bg == Color::Reset
                || palette.is_band_bg(cell.bg)
                || cell.bg == palette.inline_code_bg,
            "Expected default or palette band background, got: {:?}",
            cell.bg
        );
    }
}

#[test]
fn renders_typed_input_and_positions_cursor() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "hello world".to_string();
    app.cursor = app.input.chars().count();

    let backend = TestBackend::new(60, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains(" hello world"),
        "Expected typed input to be visible in input box:\n{rendered}"
    );
    let cursor = terminal.get_cursor_position().unwrap();
    assert_eq!(cursor.x, 1 + 11);
    assert_eq!(cursor.y, 8);
}

#[test]
fn renders_wrapped_long_input_around_cursor() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "abcdefghijklmnopqrstuvwxyz".to_string();
    app.cursor = app.input.chars().count();

    let backend = TestBackend::new(20, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains(" abcdefghijklmnopqrs") && rendered.contains("tuvwxyz"),
        "Expected wrapped long input to stay visible:\n{rendered}"
    );
    let cursor = terminal.get_cursor_position().unwrap();
    assert_eq!(cursor.x, 1 + 7);
    assert_eq!(cursor.y, 8);
}

#[test]
fn renders_non_ascii_input_without_clipping_or_panic() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "héllo 世界".to_string();
    app.cursor = app.input.chars().count();

    let backend = TestBackend::new(60, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains(" héllo") && rendered.contains('世') && rendered.contains('界'),
        "Expected UTF-8 input to be visible:\n{rendered}"
    );
}

#[test]
fn status_is_hidden_when_idle_and_removed_from_header() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.status = AgentStatus::Idle;

    let backend = TestBackend::new(90, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(!rendered.contains("Idle"));
}

#[test]
fn renders_thinking_status_in_conversation() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.status = AgentStatus::Thinking;

    let backend = TestBackend::new(90, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    let footer_line = rendered.lines().last().unwrap_or("");
    assert!(!footer_line.contains("Thinking..."));
    assert!(rendered.contains("Thinking..."));
}

#[test]
fn renders_executing_status_in_conversation_with_utf8_preview() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.status = AgentStatus::Executing(
        ToolRoute::Builtin(ToolKind::Bash),
        "echo 'héllo 世界'\necho second_line".to_string(),
    );

    let backend = TestBackend::new(90, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    let footer_line = rendered.lines().last().unwrap_or("");
    assert!(!footer_line.contains("bash:"));
    assert!(
        rendered.contains("bash: echo 'héllo")
            && rendered.contains('世')
            && rendered.contains('界')
            && rendered.contains('…'),
        "Expected executing status with UTF-8 preview in conversation:\n{rendered}"
    );
    assert!(!rendered.contains("second_line"));
}

#[test]
fn renders_awaiting_approval_status_in_conversation() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Confirm,
        Theme::Ansi,
    );
    app.status = AgentStatus::AwaitingApproval;

    let backend = TestBackend::new(90, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    let footer_line = rendered.lines().last().unwrap_or("");
    assert!(!footer_line.contains("Awaiting Approval"));
    assert!(rendered.contains("? Awaiting Approval"));
}

#[test]
fn collapses_and_expands_long_tool_output_and_reasoning() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.clear();
    app.transcript.push(TranscriptItem::Reasoning {
        text: "Step 1\nStep 2\nStep 3".to_string(),
        duration_ms: Some(2_300),
    });
    let long_stdout = (1..=20)
        .map(|i| format!("line_{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolRoute::Builtin(ToolKind::Bash),
        command: "seq 20".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: long_stdout,
            stderr: String::new(),

            promoted_job_id: None,
        },
        summary: None,
        duration_ms: Some(1_500),
        images: Vec::new(),
    });

    let backend = TestBackend::new(90, 40);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let collapsed = buffer_to_string(&terminal);
    assert!(collapsed.contains("▸ Thought (2.3s) · 20 chars (~5 tok)"));
    assert!(!collapsed.contains("Step 2"));
    assert!(collapsed.contains('✓'));
    assert!(collapsed.contains("1.5s"));
    assert!(collapsed.contains("line_1"));
    assert!(collapsed.contains("+19 more lines · ↕ Ctrl+O or click to expand"));
    assert!(!collapsed.contains("line_10"));

    app.expand_details = true;
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let expanded = buffer_to_string(&terminal);
    assert!(expanded.contains("▾ Thought (2.3s)"));
    assert!(expanded.contains("Step 2"));
    assert!(expanded.contains("line_10"));
}

#[test]
fn renders_queue_banner_context_meter_compaction_and_unread_pill() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.context_window = 100_000;
    app.compact_tokens = 80_000;
    app.total_tokens = 75_000;
    app.queued_messages
        .push_back(QueuedPrompt::text("follow up prompt"));
    app.transcript.clear();
    for i in 0..12 {
        app.transcript
            .push(TranscriptItem::Assistant(format!("Paragraph {i}")));
    }
    app.transcript.push(TranscriptItem::Compacted {
        before: 24,
        after: 6,
    });
    app.scroll_state = ScrollState::Manual(0);
    app.unread_below = true;

    let backend = TestBackend::new(90, 18);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("75%/100k"), "footer:\n{rendered}");
    assert!(rendered.contains("QUEUED (1)"), "queue:\n{rendered}");
    assert!(rendered.contains("follow up prompt"), "queue:\n{rendered}");
    assert!(
        rendered.contains("↓ New output (End)"),
        "unread pill:\n{rendered}"
    );

    app.scroll_to_bottom();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let bottom = buffer_to_string(&terminal);
    assert!(
        bottom.contains("Context compacted: 24 → 6 messages"),
        "compaction divider:\n{bottom}"
    );
    assert!(!bottom.contains("↓ New output"));
}

#[test]
fn renders_slash_command_autocomplete_popover() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "/co".to_string();
    app.cursor = 3;

    let backend = TestBackend::new(90, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Commands (Tab to complete)"));
    assert!(rendered.contains("/compact"));
    assert!(rendered.contains("/copy"));
}

#[test]
fn renders_explicit_multiline_input_and_positions_cursor() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "line one\nline two".to_string();
    app.cursor = app.input.chars().count();

    let backend = TestBackend::new(50, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains(" line one"));
    assert!(rendered.contains("line two"));
    let cursor = terminal.get_cursor_position().unwrap();
    assert_eq!(cursor.x, 1 + 8);
    assert_eq!(cursor.y, 12);
}

#[test]
fn transcript_cache_reuses_committed_and_streaming_renders() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.clear();
    app.transcript
        .push(TranscriptItem::User("hello".to_string()));
    app.transcript
        .push(TranscriptItem::Assistant("first **response**".to_string()));

    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 2);
    assert_eq!(app.transcript_cache.streaming_renders, 0);

    app.input.push('x');
    app.cursor = 1;
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 2);

    app.status = AgentStatus::Streaming;
    app.streaming_content = "streaming **chunk**".to_string();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 2);
    assert_eq!(app.transcript_cache.streaming_renders, 1);

    app.spinner_tick = 1;
    app.input.push('y');
    app.cursor = 2;
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 2);
    assert_eq!(app.transcript_cache.streaming_renders, 1);

    app.transcript
        .push(TranscriptItem::Assistant("second response".to_string()));
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 3);

    app.expand_details = true;
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 6);

    let mut wider = Terminal::new(TestBackend::new(100, 20)).unwrap();
    draw(&mut wider, &mut app, &Palette::ansi()).unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 9);

    draw(&mut wider, &mut app, &Palette::dark()).unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 12);

    app.transcript = vec![
        TranscriptItem::User("replaced".to_string()),
        TranscriptItem::Assistant("fresh_one".to_string()),
        TranscriptItem::Assistant("fresh_two".to_string()),
    ];
    app.streaming_content.clear();
    app.status = AgentStatus::Idle;
    draw(&mut wider, &mut app, &Palette::dark()).unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 15);
    let rendered = buffer_to_string(&wider);
    assert!(rendered.contains("fresh_two"));
    assert!(!rendered.contains("second response"));
}

#[test]
fn skips_visible_cells_snapshot_when_selection_inactive() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.clear();
    app.transcript
        .push(TranscriptItem::Assistant("Select me".to_string()));

    let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    assert!(!app.visible_cells.is_empty());
    assert!(app.url_hits.is_empty());

    app.selection = Some(MouseSelection {
        anchor: (0, 0),
        focus: (5, 0),
    });
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    assert!(!app.visible_cells.is_empty());
    assert_eq!(app.extract_selection_text(app.selection.unwrap()), "Select");

    app.selection = None;
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    assert!(!app.visible_cells.is_empty());
}

#[test]
fn viewport_slicing_renders_committed_and_long_streaming_across_scroll_positions() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.clear();
    app.transcript
        .push(TranscriptItem::User("TOP_COMMITTED".to_string()));
    for i in 0..10 {
        app.transcript
            .push(TranscriptItem::Assistant(format!("Committed item {i}")));
    }
    app.status = AgentStatus::Streaming;
    app.streaming_content = (0..12)
        .map(|i| format!("Stream line {i}"))
        .collect::<Vec<_>>()
        .join("\n");

    let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();

    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let bottom = buffer_to_string(&terminal);
    assert!(bottom.contains("Stream line 11▌"), "bottom:\n{bottom}");
    assert!(bottom.contains("Streaming..."), "bottom:\n{bottom}");

    app.scroll_state = ScrollState::Manual(0);
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let top = buffer_to_string(&terminal);
    assert!(top.contains("TOP_COMMITTED"), "top:\n{top}");
    assert!(!top.contains("Stream line 11"));
}

#[test]
fn renders_role_avatars_timestamps_streaming_reasoning_and_error_box() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.clear();
    app.transcript_timestamps.clear();
    app.transcript
        .push(TranscriptItem::User("Check status".to_string()));
    app.transcript_timestamps.push(14 * 3600 + 32 * 60); // 14:32 UTC
    app.transcript.push(TranscriptItem::Error(
        "Connection refused to local server".to_string(),
    ));
    app.transcript_timestamps.push(14 * 3600 + 33 * 60);
    app.status = AgentStatus::Streaming;
    app.streaming_reasoning = "Checking the connection error".to_string();
    app.streaming_content = "Here is the final answer.".to_string();

    let mut terminal = Terminal::new(TestBackend::new(90, 26)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered = buffer_to_string(&terminal);

    assert!(rendered.contains("Check status") && rendered.contains("[14:32 UTC]"));
    assert!(rendered.contains("⚠ ERROR"));
    assert!(rendered.contains("Connection refused"));
    assert!(rendered.contains("Try: Verify your LLM server"));
    assert!(rendered.contains("Checking the connection error"));
    assert!(rendered.contains("Here is the final answer.▌"));
}

#[test]
fn renders_session_sidebar_and_context_aware_footer() {
    use crate::state::SessionSelection;
    use harness_agent::session::SessionSummary;
    use std::path::PathBuf;

    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Plan,
        Theme::Ansi,
    );
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let plan_rendered = buffer_to_string(&terminal);
    assert!(plan_rendered.contains("plan>"));
    assert!(plan_rendered.contains("(plan)"));
    assert!(plan_rendered.contains("/execute"));

    let sessions = vec![
        SessionSummary {
            id: "1700000000-ab12".to_string(),
            title: "Refactor parser".to_string(),
            updated_at: 1700000000,
            model: "gpt-4o".to_string(),
            workdir: PathBuf::from("/tmp/test"),
            message_count: 14,
            total_tokens: 12_400,
        },
        SessionSummary {
            id: "1700000000-cd34".to_string(),
            title: "Fix tests".to_string(),
            updated_at: 1700000000,
            model: "gpt-4o".to_string(),
            workdir: PathBuf::from("/tmp/test"),
            message_count: 4,
            total_tokens: 800,
        },
    ];
    app.session_sidebar = Some(SessionSelection::new(
        sessions,
        "1700000000-cd34".to_string(),
    ));

    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let sidebar_rendered = buffer_to_string(&terminal);
    assert!(sidebar_rendered.contains("Sessions (Ctrl+S)"));
    assert!(sidebar_rendered.contains("#ab12"));
    assert!(sidebar_rendered.contains("Refactor parser"));
    assert!(sidebar_rendered.contains("14 msgs · 12k tok"));
}

#[test]
fn renders_responsive_narrow_header_preserving_mode_and_percentage() {
    let mut app = UiState::new(
        "gpt-4o-mini-2025".to_string(),
        "/Users/dev/very/long/workspace/project".to_string(),
        false,
        ExecutionMode::Confirm,
        Theme::Ansi,
    );
    app.total_tokens = 80_000;
    app.context_window = 100_000;
    app.compact_tokens = 80_000;

    let mut terminal = Terminal::new(TestBackend::new(48, 12)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered = buffer_to_string(&terminal);
    let footer = rendered.lines().rev().nth(1).unwrap_or("");
    assert!(footer.contains("(confirm)"), "narrow footer:\n{footer}");
    assert!(footer.contains("80%/100k"), "narrow footer:\n{footer}");
}

#[test]
fn renders_welcome_card_when_transcript_is_empty() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/project".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Interactive Coding Agent"));
    assert!(rendered.contains(&format!("v{}", env!("CARGO_PKG_VERSION"))));
    assert!(rendered.contains("Quick Shortcuts"));
    assert!(rendered.contains("Message Harness…"));
}

#[test]
fn renders_multiline_line_indicator_and_vertical_cursor_navigation() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "line one\nline two\nline three".to_string();
    app.cursor = app.input.chars().count();

    let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Ln 3/3"), "rendered:\n{rendered}");

    assert!(app.move_cursor_vertical(-1));
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered2 = buffer_to_string(&terminal);
    assert!(rendered2.contains("Ln 2/3"), "rendered:\n{rendered2}");

    assert!(app.move_cursor_vertical(-1));
    assert!(!app.move_cursor_vertical(-1));
}

#[test]
fn renders_toast_search_bar_per_item_expand_and_live_tool_tail() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.push(TranscriptItem::Reasoning {
        text: "first secret thought".to_string(),
        duration_ms: Some(120),
    });
    app.transcript.push(TranscriptItem::Reasoning {
        text: "second hidden thought".to_string(),
        duration_ms: Some(240),
    });
    app.toggle_item_expanded(0);
    app.show_toast("Copied selection", crate::state::ToastLevel::Success);
    app.status =
        AgentStatus::Executing(ToolRoute::Builtin(ToolKind::Bash), "cargo test".to_string());
    app.push_live_tool_chunk("running 3 tests\ntest alpha ... ok\n");

    let mut terminal = Terminal::new(TestBackend::new(90, 22)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains("first secret thought"),
        "first expanded:\n{rendered}"
    );
    assert!(
        !rendered.contains("second hidden thought"),
        "second collapsed:\n{rendered}"
    );
    assert!(rendered.contains("Copied selection"), "toast:\n{rendered}");
    assert!(
        rendered.contains("test alpha ... ok"),
        "live tail:\n{rendered}"
    );

    app.search.active = true;
    app.search.query = "secret".to_string();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let searched = buffer_to_string(&terminal);
    assert!(searched.contains("FIND"), "search bar:\n{searched}");
    assert!(searched.contains("(1/1)"), "match count:\n{searched}");
}

#[test]
fn renders_scrollable_system_prompt_modal_and_narrow_sidebar_fallback() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.system_prompt_text = (0..40)
        .map(|i| format!("System instruction line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.show_system_prompt_modal = true;
    app.system_prompt_scroll = 25;

    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("System Prompt (Ctrl+P)"));
    assert!(
        rendered.contains("System instruction line 26"),
        "scrolled:\n{rendered}"
    );
    assert!(rendered.contains("[Esc] Close"));

    app.show_system_prompt_modal = false;
    app.session_sidebar = Some(crate::state::SessionSelection::new(
        vec![harness_agent::session::SessionSummary {
            id: "1700000000-ab12".to_string(),
            title: "Narrow test".to_string(),
            updated_at: 1700000000,
            model: "gpt-4o".to_string(),
            workdir: std::path::PathBuf::from("/tmp/test"),
            message_count: 2,
            total_tokens: 500,
        }],
        "1700000000-other".to_string(),
    ));
    let mut narrow = Terminal::new(TestBackend::new(52, 16)).unwrap();
    draw(&mut narrow, &mut app, &Palette::ansi()).unwrap();
    let narrow_rendered = buffer_to_string(&narrow);
    assert!(
        narrow_rendered.contains("Resume Session"),
        "fallback modal:\n{narrow_rendered}"
    );
    assert!(narrow_rendered.contains("Narrow test"));
}

#[test]
fn renders_model_selection_modal_with_active_marker_and_filtering() {
    let mut app = UiState::new(
        "qwen3-coder".to_string(),
        "/tmp/test".to_string(),
        true,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let sel = ModelSelection::new(
        vec![
            "gpt-4o".to_string(),
            "qwen3-coder".to_string(),
            "llama-3.3-70b".to_string(),
        ],
        "qwen3-coder".to_string(),
    );
    assert_eq!(sel.selected_index, 1);
    app.model_selection = Some(sel);

    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Select Model (3)"), "modal:\n{rendered}");
    assert!(
        rendered.contains("qwen3-coder  (active)"),
        "active:\n{rendered}"
    );
    assert!(rendered.contains("llama-3.3-70b"));

    if let Some(ref mut ms) = app.model_selection {
        ms.filter.active = true;
        ms.filter.text = "llama".to_string();
        ms.clamp_selection();
    }
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let filtered = buffer_to_string(&terminal);
    assert!(
        filtered.contains("Select Model (1)"),
        "filtered:\n{filtered}"
    );
    assert!(filtered.contains("FILTER  llama"));
    assert!(filtered.contains("llama-3.3-70b"));
    assert!(!filtered.contains("gpt-4o"));
}

#[test]
fn renders_provider_selection_modal_with_user_first_and_provider_model_title() -> anyhow::Result<()>
{
    use crate::state::ProviderSelection;
    use harness_agent::providers::ProvidersConfig;

    let mut app = UiState::new(
        "qwen3-coder".to_string(),
        "/tmp/test".to_string(),
        true,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let cfg = ProvidersConfig::parse(
        r#"{
            "providers": {
                "splash": { "base_url": "http://127.0.0.1:8000/v1", "mlx": true },
                "openrouter": { "base_url": "https://openrouter.ai/api/v1", "api_key_env": "OPENROUTER_API_KEY" }
            }
        }"#,
    )?;
    let sel = ProviderSelection::from_config(&cfg, "http://127.0.0.1:8000/v1", true);
    let active_provider = sel
        .providers
        .get(sel.selected_index)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("missing selected provider"))?;
    assert_eq!(active_provider.name, "splash");
    assert!(active_provider.is_active);
    app.provider_selection = Some(sel);

    let mut terminal = Terminal::new(TestBackend::new(90, 20))?;
    draw(&mut terminal, &mut app, &Palette::ansi())?;
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Select Provider ("), "modal:\n{rendered}");
    assert!(rendered.contains("splash"), "splash:\n{rendered}");
    assert!(rendered.contains("(active)"), "active:\n{rendered}");
    assert!(rendered.contains("openrouter"), "openrouter:\n{rendered}");

    // Step 2: model selection shows provider name in title and Esc: Back.
    app.provider_selection = None;
    let mut model_sel =
        ModelSelection::new(vec!["anthropic/claude-sonnet-4".to_string()], String::new());
    model_sel.provider = Some(active_provider);
    app.model_selection = Some(model_sel);
    draw(&mut terminal, &mut app, &Palette::ansi())?;
    let step2 = buffer_to_string(&terminal);
    assert!(
        step2.contains("Select Model · splash (1)"),
        "step2:\n{step2}"
    );
    assert!(step2.contains("Back"), "step2 footer:\n{step2}");
    Ok(())
}

#[test]
fn effort_selection_filters_options_by_supported_efforts() {
    use harness_agent::config::ReasoningEffort;
    let sel = crate::state::EffortSelection::with_supported(
        Some(ReasoningEffort::High),
        &[
            None,
            Some(ReasoningEffort::Low),
            Some(ReasoningEffort::High),
        ],
    );
    assert_eq!(
        sel.options
            .iter()
            .map(|(effort, _, _)| *effort)
            .collect::<Vec<_>>(),
        vec![
            None,
            Some(ReasoningEffort::Low),
            Some(ReasoningEffort::High)
        ]
    );
    assert_eq!(sel.selected_index, 2);
    let unsupported = crate::state::EffortSelection::with_supported(
        Some(ReasoningEffort::XHigh),
        &[None, Some(ReasoningEffort::Low)],
    );
    assert_eq!(unsupported.selected_index, 0);
}

#[test]
fn renders_effort_selection_modal_with_preselected_active_level() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.reasoning_effort = Some(harness_agent::config::ReasoningEffort::Medium);
    let sel = crate::state::EffortSelection::with_supported(
        app.reasoning_effort,
        &[
            None,
            Some(harness_agent::config::ReasoningEffort::None),
            Some(harness_agent::config::ReasoningEffort::Minimal),
            Some(harness_agent::config::ReasoningEffort::Low),
            Some(harness_agent::config::ReasoningEffort::Medium),
            Some(harness_agent::config::ReasoningEffort::High),
        ],
    );
    assert_eq!(sel.options.len(), 6); // xhigh excluded: unsupported by this model
    assert_eq!(sel.selected_index, 4); // default, none, minimal, low, medium
    app.effort_selection = Some(sel);

    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Reasoning Effort"), "modal:\n{rendered}");
    assert!(rendered.contains("medium"), "medium:\n{rendered}");
    assert!(
        !rendered.contains("xhigh"),
        "xhigh must be hidden:\n{rendered}"
    );
    assert!(rendered.contains("(active)"), "active:\n{rendered}");
    assert!(rendered.contains("Set Effort"), "footer:\n{rendered}");
}

#[test]
fn user_message_band_has_contiguous_padding_without_phantom_wrap_gap() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.push(TranscriptItem::User(
        "what is this project about?".to_string(),
    ));
    app.transcript_timestamps.push(8 * 3600 + 4 * 60); // 08:04

    let palette = Palette::ansi();
    let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
    draw(&mut terminal, &mut app, &palette).unwrap();

    let buf = terminal.backend().buffer();
    for y in 1..4u16 {
        for x in 0..80u16 {
            assert_eq!(
                buf[(x, y)].bg,
                palette.user_bg,
                "expected shaded user band at ({x}, {y})"
            );
        }
    }
    assert_eq!(buf[(0, 4)].bg, Color::Reset);
}

#[test]
fn filtered_tool_result_renders_summary_collapsed_and_raw_when_expanded() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolRoute::Builtin(ToolKind::Bash),
        command: "cargo test 2>&1".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout:
                "Compiling ring v0.17.14\ntest a ... ok\ntest result: ok. 104 passed; 0 failed\n"
                    .to_string(),
            stderr: String::new(),

            promoted_job_id: None,
        },
        summary: Some(
            "[cargo-test] PASS: 104 passed, 0 failed, 0 ignored (1 suite(s))".to_string(),
        ),
        duration_ms: Some(5_000),
        images: Vec::new(),
    });

    let backend = TestBackend::new(90, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let collapsed = buffer_to_string(&terminal);
    assert!(
        collapsed.contains("[cargo-test] PASS: 104 passed, 0 failed, 0 ignored (1 suite(s))"),
        "collapsed:\n{collapsed}"
    );
    assert!(collapsed.contains("3 raw lines"), "collapsed:\n{collapsed}");
    assert!(
        !collapsed.contains("Compiling ring"),
        "collapsed should hide raw compiler noise:\n{collapsed}"
    );

    app.expand_details = true;
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let expanded = buffer_to_string(&terminal);
    assert!(
        expanded.contains("Compiling ring v0.17.14"),
        "expanded:\n{expanded}"
    );
    assert!(
        expanded.contains("test result: ok. 104 passed"),
        "expanded:\n{expanded}"
    );
}

#[test]
fn debug_command_appears_in_slash_autocomplete() {
    assert!(crate::slash_commands::matching_slash_commands("/de")
        .iter()
        .any(|c| c.name == "/debug"));
}

#[test]
fn read_tool_command_renders_compact_shaded_band_with_line_range() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.session.title = "t".to_string();
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolRoute::Builtin(ToolKind::Bash),
        command: "sed -n '1,60p' src/main.rs".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "fn main() {}\n// line 2\n".to_string(),
            stderr: String::new(),

            promoted_job_id: None,
        },
        summary: None,
        duration_ms: Some(120),
        images: Vec::new(),
    });

    let palette = Palette::dark();
    let mut terminal = Terminal::new(TestBackend::new(90, 14)).unwrap();
    draw(&mut terminal, &mut app, &palette).unwrap();
    let collapsed = buffer_to_string(&terminal);
    assert!(
        collapsed.contains("read  src/main.rs:1-60"),
        "expected compact read headline:\n{collapsed}"
    );
    assert!(
        !collapsed.contains("fn main()"),
        "collapsed read band should hide file body:\n{collapsed}"
    );
    let buf = terminal.backend().buffer();
    assert_ne!(palette.tool_ok_bg, palette.user_bg);
    for y in 1..5u16 {
        for x in 0..90u16 {
            assert_eq!(
                buf[(x, y)].bg,
                palette.tool_ok_bg,
                "cell ({x}, {y}) should use tool_ok_bg"
            );
        }
    }
    assert_eq!(buf[(0, 5)].bg, Color::Reset);

    app.expand_details = true;
    draw(&mut terminal, &mut app, &palette).unwrap();
    let expanded = buffer_to_string(&terminal);
    assert!(
        expanded.contains("fn main()"),
        "expanded read band should show file body:\n{expanded}"
    );
}

#[test]
fn assistant_paragraphs_align_flush_left_without_leading_space() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.session.title = "t".to_string();
    app.transcript.push(TranscriptItem::Assistant(
        "The system prompt is built in src/config.rs and wraps cleanly across multiple rows without indent."
            .to_string(),
    ));

    let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered = buffer_to_string(&terminal);
    let first_line = rendered.lines().nth(1).unwrap_or("");
    assert!(
        first_line.starts_with("The system prompt"),
        "expected flush-left start with no leading space, got: {first_line:?}"
    );
}

#[test]
fn leading_cd_prefix_is_stripped_in_tool_band_headline() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolRoute::Builtin(ToolKind::Bash),
        command: "cd /Users/dev/workspace/harness && git diff src/theme.rs".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "diff --git a/src/theme.rs b/src/theme.rs\n".to_string(),
            stderr: String::new(),

            promoted_job_id: None,
        },
        summary: None,
        duration_ms: Some(15),
        images: Vec::new(),
    });

    let mut terminal = Terminal::new(TestBackend::new(90, 14)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains("git  diff src/theme.rs"),
        "expected leading cd to be stripped:\n{rendered}"
    );
}

#[test]
fn footer_and_model_picker_reflect_model_specific_context_windows() {
    let mut small_mlx = UiState::new(
        "custom-local-model".to_string(),
        "/tmp/test".to_string(),
        true,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    assert_eq!(small_mlx.context_window, 32_768);
    assert_eq!(small_mlx.compact_tokens, 26_214);
    small_mlx.context_tokens = 16_384;

    let mut terminal = Terminal::new(TestBackend::new(90, 14)).unwrap();
    draw(&mut terminal, &mut small_mlx, &Palette::ansi()).unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains("50%/32k"),
        "expected 32k MLX context window gauge:\n{rendered}"
    );

    // Model picker renders context window badges for each model
    small_mlx.model_selection = Some(ModelSelection::new(
        vec![
            "gpt-4.1-1m".to_string(),
            "gpt-4o-128k".to_string(),
            "llama-3-8b-8k".to_string(),
        ],
        "gpt-4o-128k".to_string(),
    ));
    draw(&mut terminal, &mut small_mlx, &Palette::ansi()).unwrap();
    let modal = buffer_to_string(&terminal);
    assert!(modal.contains("[1.0M]"), "expected 1.0M badge:\n{modal}");
    assert!(modal.contains("[128k]"), "expected 128k badge:\n{modal}");
    assert!(modal.contains("[8.2k]"), "expected 8.2k badge:\n{modal}");
}

#[test]
fn markdown_bands_extend_full_width_while_preserving_caps_pills_and_search() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Dark,
    );
    app.session.title = "t".to_string();
    app.icon_mode = crate::markdown::IconMode::Unicode;
    app.transcript.push(TranscriptItem::Assistant(
        "# Heading with `code`\n```rust\nlet x = 1;\n```".to_string(),
    ));
    app.search.active = true;
    app.search.query = " ".to_string();

    let palette = Palette::dark();
    assert_ne!(palette.heading_bg[0], Color::Reset);
    assert_ne!(palette.inline_code_bg, Color::Reset);
    assert_ne!(palette.code_bg, Color::Reset);
    let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
    draw(&mut terminal, &mut app, &palette).unwrap();

    let buf = terminal.backend().buffer();
    // Row 1 is the H1 heading: col 0 matched search (" ") -> yellow reversed badge,
    // inline code pill keeps inline_code_bg, trailing empty cells get heading_bg[0].
    assert_eq!(buf[(0, 1)].fg, palette.yellow);
    assert!(buf[(0, 1)]
        .modifier
        .contains(ratatui::style::Modifier::REVERSED));
    assert_eq!(buf[(59, 1)].bg, palette.heading_bg[0]);
    let has_inline_bg = (0..60u16).any(|x| buf[(x, 1)].bg == palette.inline_code_bg);
    assert!(
        has_inline_bg,
        "inline code pill inside heading should keep inline_code_bg"
    );

    // Row 2 is the labeled rust code header: shaded with code_bg without `█` glyphs
    assert_eq!(buf[(59, 2)].bg, palette.code_bg);
    assert!(
        (0..60u16).all(|x| buf[(x, 2)].symbol() != "█"),
        "labeled code header should use code_bg spaces instead of █ glyphs"
    );

    // Row 3 is the code line: trailing cells extend full width with code_bg
    assert_eq!(buf[(59, 3)].bg, palette.code_bg);

    // Row 4 is the bottom half-block cap: `▀` cells must keep Color::Reset bg and code_bg fg
    let Some(cap_x) = (0..60u16).find(|&x| buf[(x, 4)].symbol() == "▀") else {
        panic!("expected ▀ half-block bottom cap on row 4");
    };
    assert_eq!(buf[(cap_x, 4)].fg, palette.code_bg);
    assert_eq!(
        buf[(cap_x, 4)].bg,
        Color::Reset,
        "half-block cap should not be clobbered by extend_band_backgrounds"
    );
}

#[test]
fn headings_extend_full_width_for_dark_and_light_even_with_block_glyphs() {
    for theme in [Theme::Dark, Theme::Light] {
        let palette = crate::theme::palette_for(theme);
        let mut app = UiState::new(
            "gpt-4o".to_string(),
            "/tmp/test".to_string(),
            false,
            ExecutionMode::Auto,
            theme,
        );
        app.session.title = "t".to_string();
        app.icon_mode = crate::markdown::IconMode::Nerd;
        app.transcript.push(TranscriptItem::Assistant(
            "# H1 █ block\n## Last 8 releases (v1.8.0 → v1.1.0)\n### H3\n#### H4\n##### H5\n###### H6"
                .to_string(),
        ));

        let Ok(mut terminal) = Terminal::new(TestBackend::new(64, 16)) else {
            panic!("failed to create test terminal");
        };
        if let Err(err) = draw(&mut terminal, &mut app, &palette) {
            panic!("failed to draw terminal: {err}");
        }
        let buf = terminal.backend().buffer();
        for level in 0..6u16 {
            let y = 1 + level;
            let expected_bg = palette.heading_bg[level as usize];
            assert_ne!(expected_bg, Color::Reset);
            for x in 0..64u16 {
                assert_eq!(
                    buf[(x, y)].bg,
                    expected_bg,
                    "theme={theme} heading level {} cell ({x}, {y}) missing heading_bg",
                    level + 1
                );
            }
        }
    }
}

#[test]
fn transcript_cache_invalidates_committed_and_streaming_on_icon_mode_change() {
    assert!(crate::slash_commands::matching_slash_commands("/ic")
        .iter()
        .any(|c| c.name == "/icons"));

    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.icon_mode = crate::markdown::IconMode::Nerd;
    app.transcript
        .push(TranscriptItem::Assistant("# Committed".to_string()));
    app.streaming_content = "## Streaming".to_string();

    let palette = Palette::ansi();
    let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
    draw(&mut terminal, &mut app, &palette).unwrap();
    let nerd_view = buffer_to_string(&terminal);
    assert!(nerd_view.contains("󰲡 Committed"), "nerd:\n{nerd_view}");
    assert!(nerd_view.contains("󰲣 Streaming"), "nerd:\n{nerd_view}");

    app.icon_mode = crate::markdown::IconMode::Unicode;
    draw(&mut terminal, &mut app, &palette).unwrap();
    let uni_view = buffer_to_string(&terminal);
    assert!(uni_view.contains("◈ Committed"), "unicode:\n{uni_view}");
    assert!(uni_view.contains("◆ Streaming"), "unicode:\n{uni_view}");
}

#[test]
fn skill_detail_modal_renders_markdown_with_heading_bands() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Dark,
    );
    app.icon_mode = crate::markdown::IconMode::Unicode;
    let skill = harness_agent::skills::SkillSpec {
        name: "demo".to_string(),
        description: "Demo skill".to_string(),
        body: "# Overview\n\n> [!NOTE]\n> Rendered markdown".to_string(),
        scope: harness_agent::skills::SkillScope::Project,
        origin: harness_agent::skills::SkillOrigin::Harness,
        resource_dirs: Vec::new(),
        skill_md_path: std::path::PathBuf::from("/tmp/SKILL.md"),
        base_dir: std::path::PathBuf::from("/tmp"),
        disable_model_invocation: false,
    };
    let mut sel = crate::state::SkillSelection::new(vec![skill]);
    sel.view = crate::state::SkillModalView::Detail { scroll: 0 };
    app.skill_selection = Some(sel);

    let palette = Palette::dark();
    assert_ne!(palette.heading_bg[0], Color::Reset);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    draw(&mut terminal, &mut app, &palette).unwrap();
    let view = buffer_to_string(&terminal);
    assert!(view.contains("◈ Overview"), "modal:\n{view}");
    assert!(view.contains("ℹ Note"), "modal:\n{view}");

    let buf = terminal.backend().buffer();
    let has_heading_band =
        (0..24u16).any(|y| (0..80u16).any(|x| buf[(x, y)].bg == palette.heading_bg[0]));
    assert!(
        has_heading_band,
        "expected H1 heading band inside /skills detail modal"
    );
}

#[test]
fn transcript_row_map_attributes_visible_rows_to_tool_items() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.clear();
    app.transcript
        .push(TranscriptItem::User("hello".to_string()));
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

    let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    assert!(!app.transcript_row_map.is_empty());
    let mut tool_rows = Vec::new();
    for (row, entry) in app.transcript_row_map.iter().enumerate() {
        let in_area = app
            .transcript_item_at(0, app.transcript_area.y + row as u16)
            .is_some();
        if in_area && matches!(entry, Some((1, _))) {
            tool_rows.push(row);
        }
    }
    assert!(!tool_rows.is_empty(), "expected tool rows in map");
    let row = tool_rows[0] as u16;
    assert!(app
        .transcript_item_at(0, app.transcript_area.y + row)
        .is_some());
    assert!(app.resolve_cell_path(1).is_some());
}

#[test]
fn renders_mention_autocomplete_popup() {
    let mode = ExecutionMode::Auto;
    let dir = std::env::temp_dir().join(format!("harness-ui-mention-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src").join("main.rs"), "fn main() {}\n").unwrap();

    let mut app = UiState::new(
        "gpt-4o".to_string(),
        dir.to_string_lossy().to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.input = "@src/ma".to_string();
    app.cursor = app.input.chars().count();
    app.mention_cache = Some(("src/ma".to_string(), vec![dir.join("src").join("main.rs")]));
    app.mention_selected = 0;

    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Files (Tab to complete)"));
    assert!(rendered.contains("src/main.rs"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn records_url_hits_for_rendered_transcript_rows() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.clear();
    app.transcript.push(TranscriptItem::Assistant(
        "read https://example.com/docs please".to_string(),
    ));

    let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    assert_eq!(app.url_hits.len(), 1);
    let hit = &app.url_hits[0];
    assert_eq!(hit.url, "https://example.com/docs");

    let area = app.transcript_area;
    let hit_col = area.x + hit.start as u16 + 5;
    assert!(app.open_url_at(hit_col, area.y + hit.row as u16));
    assert!(!app.open_url_at(area.x, area.y));
}

#[test]
fn markdown_link_shows_url_and_records_hit() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.clear();
    app.transcript.push(TranscriptItem::Assistant(
        "docs [here](https://example.com/guide) now".to_string(),
    ));

    let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
    draw(&mut terminal, &mut app, &Palette::ansi()).unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("https://example.com/guide"));
    assert_eq!(app.url_hits.len(), 1);
    assert_eq!(app.url_hits[0].url, "https://example.com/guide");
}

#[test]
fn renders_help_overlay_with_keybindings() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.show_help_modal = true;

    let mut terminal = make_terminal(90, 30);
    let Some(ref mut terminal) = terminal else {
        return;
    };
    if draw_checked(terminal, &mut app, &Palette::ansi()).is_err() {
        return;
    }

    let rendered = buffer_to_string(terminal);
    assert!(rendered.contains("Keybindings (?)"));
    assert!(rendered.contains("Ctrl+F"));
    assert!(rendered.contains("Search transcript"));
    assert!(rendered.contains("[? Esc q] Close"));
    assert!(app.has_blocking_modal());
}

#[test]
fn stacks_multiple_toasts_bottom_up() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.show_toast("first", crate::state::ToastLevel::Info);
    app.show_toast("second", crate::state::ToastLevel::Success);

    assert_eq!(app.toast_stack.len(), 2);
    assert!(app.toast.is_some());
    assert_eq!(
        app.toast.as_ref().map(|t| t.message.as_str()),
        Some("second")
    );

    let mut terminal = make_terminal(90, 16);
    let Some(ref mut terminal) = terminal else {
        return;
    };
    if draw_checked(terminal, &mut app, &Palette::ansi()).is_err() {
        return;
    }

    let rendered = buffer_to_string(terminal);
    assert!(rendered.contains("first"), "older toast:\n{rendered}");
    assert!(rendered.contains("second"), "newer toast:\n{rendered}");
}

#[test]
fn highlights_fenced_code_in_input() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "```\nfn main() {}\n```".to_string();
    app.cursor = app.input.chars().count();

    let mut terminal = make_terminal(90, 14);
    let Some(ref mut terminal) = terminal else {
        return;
    };
    if draw_checked(terminal, &mut app, &Palette::ansi()).is_err() {
        return;
    }

    let rendered = buffer_to_string(terminal);
    assert!(rendered.contains("fn main() {}"));
}

#[test]
fn streaming_status_shows_token_rate() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.status = AgentStatus::Streaming;
    app.status_started_at = Some(std::time::Instant::now());
    app.stream_started_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
    app.stream_start_tokens = 0;
    app.completion_tokens = 200;

    let mut terminal = make_terminal(90, 14);
    let Some(ref mut terminal) = terminal else {
        return;
    };
    if draw_checked(terminal, &mut app, &Palette::ansi()).is_err() {
        return;
    }

    let rendered = buffer_to_string(terminal);
    assert!(rendered.contains("tok/s"), "stream rate:\n{rendered}");
}

#[test]
fn narrow_terminal_shrinks_sidebar() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.session_sidebar = Some(crate::state::SessionSelection::new(
        vec![harness_agent::session::SessionSummary {
            id: "1700000000-ab12".to_string(),
            title: "Wide sidebar test".to_string(),
            updated_at: 1700000000,
            model: "gpt-4o".to_string(),
            workdir: std::path::PathBuf::from("/tmp/test"),
            message_count: 2,
            total_tokens: 500,
        }],
        "1700000000-current".to_string(),
    ));

    let mut terminal = make_terminal(100, 20);
    let Some(ref mut terminal) = terminal else {
        return;
    };
    if draw_checked(terminal, &mut app, &Palette::ansi()).is_err() {
        return;
    }
    let wide = buffer_to_string(terminal);
    assert!(wide.contains("Wide sidebar test"), "wide sidebar:\n{wide}");

    let narrow_width = app.transcript_area.width;
    assert!(
        narrow_width <= 100 - 28,
        "sidebar should be 28 wide on narrow terminals: {}",
        app.transcript_area.width
    );

    let mut wide = match Terminal::new(TestBackend::new(130, 20)) {
        Ok(t) => t,
        Err(_) => return,
    };
    if draw_checked(&mut wide, &mut app, &Palette::ansi()).is_err() {
        return;
    }
    assert_eq!(
        app.transcript_area.width,
        130 - 36,
        "sidebar should be 36 wide on wide terminals"
    );
}

#[test]
fn truncate_preview_uses_display_width_for_wide_chars() {
    let full = "日本語のテキストです".repeat(6);
    let preview = crate::ui::format::truncate_preview_for_test(&full, 10);
    let width = ratatui::text::Span::raw(&preview).width();
    assert!(width <= 10, "preview width {width} exceeds 10: {preview}");
    assert!(preview.ends_with('…'));
}

fn approval_app() -> UiState {
    let (tx, _rx) = oneshot::channel();
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Confirm,
        Theme::Ansi,
    );
    app.status = AgentStatus::AwaitingApproval;
    app.pending_approval = Some(PendingApproval {
        kind: ToolRoute::Builtin(ToolKind::Bash),
        command: "echo hi".to_string(),
        timeout_secs: 30,
        warning: None,
        background: None,
        reply: tx,
    });
    app
}

#[test]
fn renders_overlays_at_extreme_terminal_sizes_without_panic() {
    let sizes = [
        (1u16, 1u16),
        (3, 1),
        (5, 1),
        (10, 2),
        (1, 2),
        (2, 2),
        (80, 1),
        (1, 40),
    ];
    for (w, h) in sizes {
        let mut app = approval_app();
        let mut terminal = match make_terminal(w, h) {
            Some(terminal) => terminal,
            None => panic!("terminal {w}x{h}"),
        };
        if draw_checked(&mut terminal, &mut app, &Palette::ansi()).is_err() {
            panic!("draw approval {w}x{h}");
        }

        let mut app = UiState::new(
            "gpt-4o".to_string(),
            "/tmp/test".to_string(),
            false,
            ExecutionMode::Auto,
            Theme::Ansi,
        );
        app.show_help_modal = true;
        let mut terminal = match make_terminal(w, h) {
            Some(terminal) => terminal,
            None => panic!("terminal {w}x{h}"),
        };
        if draw_checked(&mut terminal, &mut app, &Palette::ansi()).is_err() {
            panic!("draw help {w}x{h}");
        }

        let mut app = UiState::new(
            "gpt-4o".to_string(),
            "/tmp/test".to_string(),
            false,
            ExecutionMode::Auto,
            Theme::Ansi,
        );
        let mut inv = harness_agent::mcp::McpInventory::empty();
        inv.servers.push(harness_agent::mcp::McpServerDetail::new(
            "srv",
            harness_agent::mcp::McpServerStateKind::Down,
            harness_agent::mcp::ConfigSource::Project,
            harness_agent::mcp::McpTransportInfo::Stdio {
                command: "false".to_string(),
                args: Vec::new(),
            },
        ));
        app.mcp_selection = Some(crate::state::McpSelection::new(inv, None));
        let mut terminal = match make_terminal(w, h) {
            Some(terminal) => terminal,
            None => panic!("terminal {w}x{h}"),
        };
        if draw_checked(&mut terminal, &mut app, &Palette::ansi()).is_err() {
            panic!("draw mcp list {w}x{h}");
        }
        if let Some(ref mut sel) = app.mcp_selection {
            sel.view = crate::state::McpModalView::Detail { scroll: 0 };
        }
        if draw_checked(&mut terminal, &mut app, &Palette::ansi()).is_err() {
            panic!("draw mcp detail {w}x{h}");
        }
    }
}

#[test]
fn renders_transcript_scrollbar_with_scrolled_history() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    for i in 0..80 {
        app.transcript
            .push(TranscriptItem::User(format!("line {i}")));
    }
    app.scroll_state = ScrollState::Manual(5);

    let mut terminal = match make_terminal(40, 12) {
        Some(terminal) => terminal,
        None => panic!("terminal"),
    };
    if draw_checked(&mut terminal, &mut app, &Palette::ansi()).is_err() {
        panic!("draw");
    }
    let buf = terminal.backend().buffer();
    let mut has_scrollbar = false;
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let sym = buf[(x, y)].symbol();
            if sym == "█" || sym == "▀" || sym == "▄" {
                has_scrollbar = true;
            }
        }
    }
    assert!(has_scrollbar, "scrollbar missing when scrolled");
}

#[test]
fn renders_transcript_scrollbar_at_extreme_terminal_sizes_without_panic() {
    let sizes = [(1u16, 1u16), (3, 1), (10, 2), (80, 1), (1, 40)];
    for (w, h) in sizes {
        let mut app = UiState::new(
            "gpt-4o".to_string(),
            "/tmp/test".to_string(),
            false,
            ExecutionMode::Auto,
            Theme::Ansi,
        );
        for i in 0..80 {
            app.transcript
                .push(TranscriptItem::User(format!("line {i}")));
        }
        app.scroll_state = ScrollState::Manual(5);
        let mut terminal = match make_terminal(w, h) {
            Some(terminal) => terminal,
            None => panic!("terminal {w}x{h}"),
        };
        if draw_checked(&mut terminal, &mut app, &Palette::ansi()).is_err() {
            panic!("draw {w}x{h}");
        }
    }
}

#[test]
fn tasks_bar_hidden_when_empty_or_disabled_and_renders_when_populated() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let mut terminal = match make_terminal(80, 24) {
        Some(t) => t,
        None => panic!("terminal"),
    };
    let empty_rendered = draw_to_string(&mut terminal, &mut app, &Palette::ansi());
    assert!(!empty_rendered.contains("TASKS"));
    assert!(app.tasks_bar_area.is_none());

    app.tasks = harness_agent::tasks::TaskList {
        items: vec![
            harness_agent::tasks::TaskItem {
                id: 1,
                title: "Inspect code".to_string(),
                status: harness_agent::tasks::TaskStatus::Done,
                note: None,
            },
            harness_agent::tasks::TaskItem {
                id: 2,
                title: "Wire TUI bar".to_string(),
                status: harness_agent::tasks::TaskStatus::InProgress,
                note: None,
            },
        ],
        next_id: 3,
    };
    let rendered = draw_to_string(&mut terminal, &mut app, &Palette::ansi());
    assert!(rendered.contains("TASKS 1/2"), "bar missing:\n{rendered}");
    assert!(rendered.contains("#2 Wire TUI bar"));
    assert!(rendered.contains("1 left"));
    assert!(app.tasks_bar_area.is_some());

    app.tasks_enabled = false;
    let disabled_rendered = draw_to_string(&mut terminal, &mut app, &Palette::ansi());
    assert!(!disabled_rendered.contains("TASKS 1/2"));
    assert!(app.tasks_bar_area.is_none());
}

#[test]
fn tasks_drawer_suppresses_on_short_terminal_and_preserves_transcript_wrap_width() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.tasks = harness_agent::tasks::TaskList {
        items: (1..=6)
            .map(|id| harness_agent::tasks::TaskItem {
                id,
                title: format!("Task item {id}"),
                status: if id == 1 {
                    harness_agent::tasks::TaskStatus::InProgress
                } else {
                    harness_agent::tasks::TaskStatus::Pending
                },
                note: None,
            })
            .collect(),
        next_id: 7,
    };
    app.show_tasks_drawer = true;

    let mut tall = match make_terminal(80, 30) {
        Some(t) => t,
        None => panic!("tall terminal"),
    };
    app.show_tasks_drawer = false;
    let _ = draw_to_string(&mut tall, &mut app, &Palette::ansi());
    let closed_width = app.transcript_area.width;

    app.show_tasks_drawer = true;
    let open_rendered = draw_to_string(&mut tall, &mut app, &Palette::ansi());
    assert_eq!(app.transcript_area.width, closed_width);
    assert!(app.transcript_area.height >= 5);
    assert!(open_rendered.contains("Tasks (0/6 done · 6 left)"));

    // Very short terminal (40x11): drawer suppresses cleanly, transcript keeps >= 5 rows
    let mut short = match make_terminal(40, 11) {
        Some(t) => t,
        None => panic!("short terminal"),
    };
    let short_rendered = draw_to_string(&mut short, &mut app, &Palette::ansi());
    assert!(app.transcript_area.height >= 5);
    assert!(!short_rendered.contains("Tasks (0/6 done"));
}

#[test]
fn tasks_bar_truncates_narrow_utf8_titles_without_panic() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.tasks = harness_agent::tasks::TaskList {
        items: vec![harness_agent::tasks::TaskItem {
            id: 1,
            title: "🚀 Implement multi-byte UTF-8 checklist rendering αβγδ".to_string(),
            status: harness_agent::tasks::TaskStatus::InProgress,
            note: None,
        }],
        next_id: 2,
    };
    app.show_tasks_drawer = true;
    for w in [20u16, 28, 36] {
        let mut term = match make_terminal(w, 20) {
            Some(t) => t,
            None => panic!("term {w}"),
        };
        let rendered = draw_to_string(&mut term, &mut app, &Palette::ansi());
        assert!(rendered.contains("TASKS 0/1"));
    }
}

#[test]
fn renders_attachment_chip_bar_and_multimodal_transcript_badges() {
    use harness_agent::image::{ImageAttachment, ImageFormat};

    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let img = ImageAttachment {
        id: "deadbeef".to_string(),
        format: ImageFormat::Png,
        width: Some(1280),
        height: Some(800),
        byte_len: 145_408,
        label: "shot.png".to_string(),
        resize_note: None,
    };
    app.pending_images.push(img.clone());
    app.transcript.push(TranscriptItem::UserWithImages {
        text: "Check this layout".to_string(),
        images: vec![img.clone()],
    });
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolRoute::Mcp {
            wire_name: "mcp_pw_shot".to_string(),
            server: "pw".to_string(),
            tool: "shot".to_string(),
        },
        command: "{}".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "(see attached image)".to_string(),
            stderr: String::new(),

            promoted_job_id: None,
        },
        summary: None,
        duration_ms: None,
        images: vec![img],
    });

    let mut term = match make_terminal(90, 20) {
        Some(t) => t,
        None => panic!("terminal"),
    };
    let rendered = draw_to_string(&mut term, &mut app, &Palette::ansi());
    assert!(rendered.contains("IMAGES"));
    assert!(rendered.contains("shot.png (1280×800 · 142 KiB)"));
    assert!(rendered.contains("Check this layout"));
    assert!(rendered.contains("[image 1] shot.png"));
    assert!(rendered.contains("[image] shot.png"));
}

#[test]
fn renders_mcp_selection_modal_list_and_detail() {
    use crate::state::{McpModalView, McpSelection};
    use harness_agent::mcp::{
        ConfigSource, McpHttpAuthKind, McpInventory, McpPromptSummary, McpResourceSummary,
        McpServerDetail, McpServerStateKind, McpSkipReason, McpToolSummary, McpTransportInfo,
        SkippedMcpServer,
    };

    let mut playwright = McpServerDetail::new(
        "playwright",
        McpServerStateKind::Up,
        ConfigSource::Global,
        McpTransportInfo::Stdio {
            command: "npx".to_string(),
            args: vec!["@playwright/mcp".to_string()],
        },
    );
    playwright.read_only = true;
    playwright.protocol_version = Some("2025-03-26".to_string());
    playwright.tools = vec![McpToolSummary::new(
        "snap",
        "mcp_playwright_snap",
        "Capture 日本語 snapshot",
    )];
    playwright.resources = vec![McpResourceSummary::new(
        "console://logs",
        "logs",
        "Console logs",
        "text/plain",
    )];
    playwright.prompts = vec![McpPromptSummary::new(
        "debug",
        "Debug page",
        vec!["url".to_string()],
    )];

    let mut remote = McpServerDetail::new(
        "remote",
        McpServerStateKind::NeedsSignIn,
        ConfigSource::Project,
        McpTransportInfo::Http {
            url: "https://mcp.example.com/mcp".to_string(),
            auth: McpHttpAuthKind::OAuth,
        },
    );
    remote.status_detail = Some("OAuth needed".to_string());
    remote.requires_approval = true;

    let mut inv = McpInventory::empty();
    inv.servers = vec![playwright, remote];
    inv.skipped = vec![SkippedMcpServer::new(
        "legacy",
        ConfigSource::Global,
        McpSkipReason::Disabled,
    )];

    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/project".to_string(),
        false,
        ExecutionMode::Confirm,
        Theme::Ansi,
    );
    app.mcp_selection = Some(McpSelection::new(inv, Some("remote".to_string())));

    let mut term = match make_terminal(100, 26) {
        Some(t) => t,
        None => panic!("terminal"),
    };
    let list_rendered = draw_to_string(&mut term, &mut app, &Palette::ansi());
    assert!(list_rendered.contains("MCP Servers"));
    assert!(list_rendered.contains("playwright"));
    assert!(list_rendered.contains("[up]"));
    assert!(list_rendered.contains("remote"));
    assert!(list_rendered.contains("[needs sign-in]"));
    assert!(list_rendered.contains("Skipped (1): legacy (disabled)"));
    assert!(list_rendered.contains("Active sign-in: 'remote'"));

    if let Some(ref mut sel) = app.mcp_selection {
        sel.view = McpModalView::Detail { scroll: 0 };
    }
    let detail_rendered = draw_to_string(&mut term, &mut app, &Palette::ansi());
    assert!(detail_rendered.contains("MCP: playwright [up]"));
    assert!(detail_rendered.contains("Tools (1)"));
    assert!(
        detail_rendered.contains("Capture")
            && detail_rendered.contains(
                "日本語"
                    .chars()
                    .next()
                    .map(|c| c.to_string())
                    .unwrap_or_default()
                    .as_str()
            )
    );
    assert!(detail_rendered.contains("snapshot"));
    assert!(detail_rendered.contains("Resources (1)"));
    assert!(detail_rendered.contains("Prompts (1)"));
}

#[test]
fn renders_colorized_mcp_list_transcript_item() {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/project".to_string(),
        false,
        ExecutionMode::Confirm,
        Theme::Ansi,
    );
    app.transcript.push(TranscriptItem::System(
        "MCP servers (2 active: 1 up, 1 down · 3 tools)\n  srv_a  [up]  stdio (true) · global\n  srv_b  [down]  stdio (false) · project\n         Error: exit 1\n  Tip: use `/mcp` for interactive browser."
            .to_string(),
    ));

    let mut term = match make_terminal(96, 20) {
        Some(t) => t,
        None => panic!("terminal"),
    };
    let palette = Palette::ansi();
    let rendered = draw_to_string(&mut term, &mut app, &palette);
    assert!(rendered.contains("MCP servers (2 active"));
    assert!(rendered.contains("[up]"));
    assert!(rendered.contains("[down]"));

    let buf = term.backend().buffer();
    let mut saw_green_up = false;
    let mut saw_red_down = false;
    for y in 0..buf.area.height {
        let mut row_text = String::new();
        for x in 0..buf.area.width {
            row_text.push_str(buf[(x, y)].symbol());
        }
        if let Some(col) = row_text.find("[up]") {
            let cell_x = row_text[..col].chars().count() as u16;
            if buf[(cell_x, y)].fg == palette.green {
                saw_green_up = true;
            }
        }
        if let Some(col) = row_text.find("[down]") {
            let cell_x = row_text[..col].chars().count() as u16;
            if buf[(cell_x, y)].fg == palette.red {
                saw_red_down = true;
            }
        }
    }
    assert!(saw_green_up, "expected [up] styled green");
    assert!(saw_red_down, "expected [down] styled red");
}

#[test]
fn decisions_footer_pill_and_modal_render_entries() -> anyhow::Result<()> {
    let mut app = UiState::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let palette = Palette::ansi();
    let Some(mut term) = make_terminal(110, 28) else {
        panic!("terminal");
    };

    let empty_rendered = draw_to_string(&mut term, &mut app, &palette);
    assert!(
        !empty_rendered.contains("DECISIONS"),
        "empty log should not show footer pill:\n{empty_rendered}"
    );

    let tmp =
        std::env::temp_dir().join(format!("harness-ui-decisions-{}.jsonl", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut log = harness_agent::decisions::DecisionLog::open(&tmp)?;
    let mut first = harness_agent::decisions::DecisionEntry::new(
        "D-1",
        "Need append-only audit trail",
        "Use JSONL per session",
    )?;
    first.rationale = Some("Simple to inspect and stream".to_string());
    first.alternatives = vec![harness_agent::decisions::Alternative {
        name: "SQLite".to_string(),
        tradeoffs: "Heavier schema migrations".to_string(),
    }];
    first.risks = Some("No indexed queries".to_string());
    first.reversible = Some(true);
    log.append(&first)?;
    let _ = std::fs::remove_file(&tmp);

    app.decisions = log;
    let with_pill = draw_to_string(&mut term, &mut app, &palette);
    assert!(
        with_pill.contains("DECISIONS 1 (1 HITL)"),
        "expected HITL pill in footer:\n{with_pill}"
    );

    app.show_decisions_modal = true;
    assert!(app.has_blocking_modal());
    let modal = draw_to_string(&mut term, &mut app, &palette);
    assert!(modal.contains("Decision Log (Ctrl+L)"), "modal:\n{modal}");
    assert!(modal.contains("D-1"), "modal:\n{modal}");
    assert!(modal.contains("HITL"), "modal:\n{modal}");
    assert!(modal.contains("Use JSONL per session"), "modal:\n{modal}");
    assert!(modal.contains("SQLite"), "modal:\n{modal}");
    assert!(modal.contains("No indexed queries"), "modal:\n{modal}");
    Ok(())
}
