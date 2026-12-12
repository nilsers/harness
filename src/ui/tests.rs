use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;
use tokio::sync::oneshot;

use crate::agent::ExecutionMode;
use crate::theme::{Palette, Theme};
use crate::tool::{ToolKind, ToolOutput};
use crate::tui::{AgentStatus, App, MouseSelection, PendingApproval, ScrollState, TranscriptItem};

use super::render;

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

#[test]
fn renders_idle_transcript_and_tool_output() {
    let mode = ExecutionMode::Auto;
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.transcript
        .push(TranscriptItem::User("echo hi".to_string()));
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolKind::ExecuteCode,
        command: "echo hi".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "hi\n".to_string(),
            stderr: String::new(),
        },
    });
    app.transcript
        .push(TranscriptItem::Assistant("Printed hi.".to_string()));

    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("HARNESS"));
    assert!(rendered.contains("gpt-4o"));
    assert!(rendered.contains("AUTO"));
    assert!(rendered.contains("execute_code"));
    assert!(rendered.contains("exit 0"));
    assert!(rendered.contains("Printed hi."));
}

#[test]
fn renders_plan_mode_header_and_input() {
    let mode = ExecutionMode::Plan;
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.status = AgentStatus::Idle;

    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("HARNESS"));
    assert!(rendered.contains("PLAN"));
    assert!(rendered.contains("plan>"));
}

#[test]
fn renders_approval_modal_when_pending() {
    let mode = ExecutionMode::Confirm;
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    let (tx, _rx) = oneshot::channel();
    app.status = AgentStatus::AwaitingApproval;
    app.pending_approval = Some(PendingApproval {
        kind: ToolKind::Bash,
        command: "rm -rf /tmp/demo".to_string(),
        timeout_secs: 30,
        warning: Some("Destructive recursive delete (`rm -rf`) detected".to_string()),
        reply: tx,
    });

    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Approve bash?"));
    assert!(rendered.contains("HIGH RISK"));
    assert!(rendered.contains("rm -rf /tmp/demo"));
    assert!(rendered.contains("Approve All"));
}

#[test]
fn renders_mlx_badge_and_live_streaming_output() {
    let mode = ExecutionMode::Auto;
    let mut app = App::new(
        "mlx-community/Qwen2.5-Coder-7B".to_string(),
        "/tmp/test".to_string(),
        true,
        mode,
        Theme::Ansi,
    );
    app.reasoning_effort = Some(crate::config::ReasoningEffort::High);
    app.status = AgentStatus::Streaming;
    app.streaming_content = "Generating code".to_string();

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("MLX"));
    assert!(rendered.contains("R:high"));
    assert!(rendered.contains("Streaming..."));
    assert!(rendered.contains("Generating code▌"));
}

#[test]
fn highlights_selected_transcript_cells_and_populates_visible_cells() {
    let mode = ExecutionMode::Auto;
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        mode,
        Theme::Ansi,
    );
    app.transcript.clear();
    app.transcript
        .push(TranscriptItem::Assistant("Select me".to_string()));
    // Transcript inner area starts at (x=1, y=2); "Assistant" is y=2, "  Select me" is y=3.
    app.selection = Some(MouseSelection {
        anchor: (3, 3),
        focus: (8, 3),
    });

    let backend = TestBackend::new(60, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    assert_eq!(app.extract_selection_text(app.selection.unwrap()), "Select");
    let cell = &terminal.backend().buffer()[(3, 3)];
    assert!(cell.modifier.contains(Modifier::REVERSED));
    assert_eq!(cell.bg, Color::Reset);
}

#[test]
fn auto_scroll_shows_end_of_word_wrapped_response() {
    let mode = ExecutionMode::Auto;
    let mut app = App::new(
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains("FINAL_TAIL_MARKER_VISIBLE"),
        "Expected bottom of wrapped response to be visible:\n{rendered}"
    );
}

#[test]
fn auto_scroll_shows_end_of_wide_unicode_wrapped_response() {
    let mode = ExecutionMode::Auto;
    let mut app = App::new(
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains("UNICODE_END_OK"),
        "Expected bottom of Unicode wrapped response to be visible:\n{rendered}"
    );
}

#[test]
fn manual_scroll_stays_pinned_when_new_items_arrive() {
    let mode = ExecutionMode::Auto;
    let mut app = App::new(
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    assert!(app.max_scroll > 0);

    // User scrolls all the way to the top.
    app.scroll_state = ScrollState::Manual(0);
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("TOP_SENTINEL_LINE"));

    // New output arrives while the agent is working.
    app.transcript
        .push(TranscriptItem::Assistant("NEW_BOTTOM_MESSAGE".to_string()));
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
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
    let mut app = App::new(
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
        kind: ToolKind::Bash,
        command: "echo hi".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "hi\n".to_string(),
            stderr: "warn\n".to_string(),
        },
    });
    app.selection = Some(MouseSelection {
        anchor: (2, 3),
        focus: (10, 3),
    });

    let backend = TestBackend::new(90, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let buf = terminal.backend().buffer();
    for cell in buf.content() {
        assert!(
            !matches!(
                cell.fg,
                Color::Rgb(_, _, _) | Color::Indexed(_) | Color::White | Color::Black
            ),
            "Unexpected hardcoded fg color: {:?}",
            cell.fg
        );
        assert!(
            !matches!(cell.bg, Color::Rgb(_, _, _) | Color::Indexed(_)),
            "Unexpected hardcoded bg color: {:?}",
            cell.bg
        );
        assert_eq!(
            cell.bg,
            Color::Reset,
            "Expected default terminal background, got: {:?}",
            cell.bg
        );
    }
}

#[test]
fn renders_typed_input_and_positions_cursor() {
    let mut app = App::new(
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains("> hello world"),
        "Expected typed input to be visible in input box:\n{rendered}"
    );
    // Input box inner area starts at x=1, prefix "> " is 2 cols, "hello world" is 11 chars.
    let cursor = terminal.get_cursor_position().unwrap();
    assert_eq!(cursor.x, 1 + 2 + 11);
    // Layout: header(1) + transcript(7) + input(3: border y=8, inner y=9, border y=10) + footer(1: y=11).
    assert_eq!(cursor.y, 9);
}

#[test]
fn renders_horizontally_scrolled_long_input_around_cursor() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "abcdefghijklmnopqrstuvwxyz".to_string();
    app.cursor = app.input.chars().count();

    // Width 20 -> inner width 18 -> prefix "> " takes 2 -> 16 columns available for text.
    let backend = TestBackend::new(20, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains("> lmnopqrstuvwxyz"),
        "Expected tail of long input to stay visible:\n{rendered}"
    );
    let cursor = terminal.get_cursor_position().unwrap();
    assert_eq!(cursor.x, 1 + 2 + 15);
    assert_eq!(cursor.y, 9);
}

#[test]
fn renders_non_ascii_input_without_clipping_or_panic() {
    let mut app = App::new(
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains("> héllo") && rendered.contains('世') && rendered.contains('界'),
        "Expected UTF-8 input to be visible:\n{rendered}"
    );
}
