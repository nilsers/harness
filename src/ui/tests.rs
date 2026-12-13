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
        summary: None,
        duration_ms: None,
    });
    app.transcript
        .push(TranscriptItem::Assistant("Printed hi.".to_string()));

    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("gpt-4o"));
    assert!(rendered.contains("(auto)"));
    assert!(rendered.contains("execute_code"));
    assert!(rendered.contains('✓'));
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
    let footer_line = rendered.lines().last().unwrap_or("");
    assert!(footer_line.contains("mlx-community/Qwen2.5-Coder-7B"));
    assert!(footer_line.contains("high"));
    assert!(!footer_line.contains("Streaming..."));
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
    // Borderless transcript starts at (x=0, y=0); "Select me" is on y=0.
    app.selection = Some(MouseSelection {
        anchor: (0, 0),
        focus: (5, 0),
    });

    let backend = TestBackend::new(60, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    assert_eq!(app.extract_selection_text(app.selection.unwrap()), "Select");
    let cell = &terminal.backend().buffer()[(1, 0)];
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
        summary: None,
        duration_ms: None,
    });
    app.selection = Some(MouseSelection {
        anchor: (2, 3),
        focus: (10, 3),
    });

    let backend = TestBackend::new(90, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    let palette = Palette::ansi();
    terminal.draw(|f| render(f, &mut app, &palette)).unwrap();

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
            cell.bg == Color::Reset
                || cell.bg == palette.user_bg
                || cell.bg == palette.tool_ok_bg
                || cell.bg == palette.tool_err_bg,
            "Expected default or palette band background, got: {:?}",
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
        rendered.contains(" hello world"),
        "Expected typed input to be visible in input box:\n{rendered}"
    );
    // Open-sided input: prefix " " is 1 col, "hello world" is 11 chars.
    let cursor = terminal.get_cursor_position().unwrap();
    assert_eq!(cursor.x, 1 + 11);
    // Layout: transcript(7) + input(3: top rule y=7, inner y=8, bottom rule y=9) + footer(2: y=10..=11).
    assert_eq!(cursor.y, 8);
}

#[test]
fn renders_wrapped_long_input_around_cursor() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "abcdefghijklmnopqrstuvwxyz".to_string();
    app.cursor = app.input.chars().count();

    // Width 20 -> open-sided -> prefix " " takes 1 -> 19 columns available for text.
    // 26 chars wrap into 2 visual lines: "abcdefghijklmnopqrs" (19) and "tuvwxyz" (7).
    let backend = TestBackend::new(20, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains(" abcdefghijklmnopqrs") && rendered.contains("tuvwxyz"),
        "Expected wrapped long input to stay visible:\n{rendered}"
    );
    let cursor = terminal.get_cursor_position().unwrap();
    assert_eq!(cursor.x, 1 + 7);
    // Input height is 4 (top rule y=6, line 0 y=7, line 1 y=8, bottom rule y=9), footer y=10..=11.
    assert_eq!(cursor.y, 8);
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
        rendered.contains(" héllo") && rendered.contains('世') && rendered.contains('界'),
        "Expected UTF-8 input to be visible:\n{rendered}"
    );
}

#[test]
fn status_is_hidden_when_idle_and_removed_from_header() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.status = AgentStatus::Idle;

    let backend = TestBackend::new(90, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(!rendered.contains("Idle"));
}

#[test]
fn renders_thinking_status_in_conversation() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.status = AgentStatus::Thinking;

    let backend = TestBackend::new(90, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    let footer_line = rendered.lines().last().unwrap_or("");
    assert!(!footer_line.contains("Thinking..."));
    assert!(rendered.contains("Thinking..."));
}

#[test]
fn renders_executing_status_in_conversation_with_utf8_preview() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.status = AgentStatus::Executing(
        ToolKind::Bash,
        "echo 'héllo 世界'\necho second_line".to_string(),
    );

    let backend = TestBackend::new(90, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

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
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Confirm,
        Theme::Ansi,
    );
    app.status = AgentStatus::AwaitingApproval;

    let backend = TestBackend::new(90, 16);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    let footer_line = rendered.lines().last().unwrap_or("");
    assert!(!footer_line.contains("Awaiting Approval"));
    assert!(rendered.contains("? Awaiting Approval"));
}

#[test]
fn collapses_and_expands_long_tool_output_and_reasoning() {
    let mut app = App::new(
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
        kind: ToolKind::Bash,
        command: "seq 20".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: long_stdout,
            stderr: String::new(),
        },
        summary: None,
        duration_ms: Some(1_500),
    });

    let backend = TestBackend::new(90, 40);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let collapsed = buffer_to_string(&terminal);
    assert!(collapsed.contains("▸ Thought (2.3s) · 20 chars (~5 tok)"));
    assert!(!collapsed.contains("Step 2"));
    assert!(collapsed.contains('✓'));
    assert!(collapsed.contains("1.5s"));
    assert!(collapsed.contains("line_1"));
    assert!(collapsed.contains("+19 more lines · ↕ Ctrl+E to expand"));
    assert!(!collapsed.contains("line_10"));

    app.expand_details = true;
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let expanded = buffer_to_string(&terminal);
    assert!(expanded.contains("▾ Thought (2.3s)"));
    assert!(expanded.contains("Step 2"));
    assert!(expanded.contains("line_10"));
}

#[test]
fn renders_queue_banner_context_meter_compaction_and_unread_pill() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.compact_tokens = 100_000;
    app.total_tokens = 75_000;
    app.queued_messages
        .push_back("follow up prompt".to_string());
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("75%/100k"), "footer:\n{rendered}");
    assert!(rendered.contains("QUEUED (1)"), "queue:\n{rendered}");
    assert!(rendered.contains("follow up prompt"), "queue:\n{rendered}");
    assert!(
        rendered.contains("↓ New output (End)"),
        "unread pill:\n{rendered}"
    );

    app.scroll_to_bottom();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let bottom = buffer_to_string(&terminal);
    assert!(
        bottom.contains("Context compacted: 24 → 6 messages"),
        "compaction divider:\n{bottom}"
    );
    assert!(!bottom.contains("↓ New output"));
}

#[test]
fn renders_slash_command_autocomplete_popover() {
    let mut app = App::new(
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Commands (Tab to complete)"));
    assert!(rendered.contains("/compact"));
    assert!(rendered.contains("/copy"));
}

#[test]
fn renders_explicit_multiline_input_and_positions_cursor() {
    let mut app = App::new(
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();

    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains(" line one"));
    assert!(rendered.contains("line two"));
    let cursor = terminal.get_cursor_position().unwrap();
    // 2 lines -> open-sided input height 4 (y=10..=13), line 1 is y=12, "line two" is 8 chars after " " (x=1).
    assert_eq!(cursor.x, 1 + 8);
    assert_eq!(cursor.y, 12);
}

#[test]
fn transcript_cache_reuses_committed_and_streaming_renders() {
    let mut app = App::new(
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 2);
    assert_eq!(app.transcript_cache.streaming_renders, 0);

    // Typing / redrawing while idle reuses cached committed lines without re-parsing.
    app.input.push('x');
    app.cursor = 1;
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 2);

    // Streaming only parses the streaming buffer, not committed items.
    app.status = AgentStatus::Streaming;
    app.streaming_content = "streaming **chunk**".to_string();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 2);
    assert_eq!(app.transcript_cache.streaming_renders, 1);

    // Spinner tick / keystroke while streaming content is unchanged reuses streaming cache too.
    app.spinner_tick = 1;
    app.input.push('y');
    app.cursor = 2;
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 2);
    assert_eq!(app.transcript_cache.streaming_renders, 1);

    // Pushing a new committed item renders only that 1 new item.
    app.transcript
        .push(TranscriptItem::Assistant("second response".to_string()));
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 3);

    // Toggling expand_details invalidates and rebuilds all 3 items.
    app.expand_details = true;
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 6);

    // Resizing width invalidates and rebuilds all 3 items.
    let mut wider = Terminal::new(TestBackend::new(100, 20)).unwrap();
    wider
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 9);

    // Changing palette invalidates and rebuilds all 3 items.
    wider
        .draw(|f| render(f, &mut app, &Palette::dark()))
        .unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 12);

    // Replacing transcript with same length invalidates and renders the new content.
    app.transcript = vec![
        TranscriptItem::User("replaced".to_string()),
        TranscriptItem::Assistant("fresh_one".to_string()),
        TranscriptItem::Assistant("fresh_two".to_string()),
    ];
    app.streaming_content.clear();
    app.status = AgentStatus::Idle;
    wider
        .draw(|f| render(f, &mut app, &Palette::dark()))
        .unwrap();
    assert_eq!(app.transcript_cache.items_rendered, 15);
    let rendered = buffer_to_string(&wider);
    assert!(rendered.contains("fresh_two"));
    assert!(!rendered.contains("second response"));
}

#[test]
fn skips_visible_cells_snapshot_when_selection_inactive() {
    let mut app = App::new(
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    assert!(app.visible_cells.is_empty());

    // Activating selection populates visible_cells (borderless transcript starts at y=0, "Select me").
    app.selection = Some(MouseSelection {
        anchor: (0, 0),
        focus: (5, 0),
    });
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    assert!(!app.visible_cells.is_empty());
    assert_eq!(app.extract_selection_text(app.selection.unwrap()), "Select");

    // Clearing selection clears visible_cells on next frame.
    app.selection = None;
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    assert!(app.visible_cells.is_empty());
}

#[test]
fn viewport_slicing_renders_committed_and_long_streaming_across_scroll_positions() {
    let mut app = App::new(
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

    // FollowBottom should show the tail of the streaming content and status line.
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let bottom = buffer_to_string(&terminal);
    assert!(bottom.contains("Stream line 11▌"), "bottom:\n{bottom}");
    assert!(bottom.contains("Streaming..."), "bottom:\n{bottom}");

    // Manual(0) should show the very top of the committed transcript.
    app.scroll_state = ScrollState::Manual(0);
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let top = buffer_to_string(&terminal);
    assert!(top.contains("TOP_COMMITTED"), "top:\n{top}");
    assert!(!top.contains("Stream line 11"));
}

#[test]
fn renders_role_avatars_timestamps_streaming_reasoning_and_error_box() {
    let mut app = App::new(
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let rendered = buffer_to_string(&terminal);

    assert!(rendered.contains("Check status") && rendered.contains("[14:32]"));
    assert!(rendered.contains("⚠ ERROR"));
    assert!(rendered.contains("Connection refused"));
    assert!(rendered.contains("Try: Verify your LLM server"));
    assert!(rendered.contains("Checking the connection error"));
    assert!(rendered.contains("Here is the final answer.▌"));
}

#[test]
fn renders_session_sidebar_and_context_aware_footer() {
    use crate::session::SessionSummary;
    use crate::tui::SessionSelection;
    use std::path::PathBuf;

    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Plan,
        Theme::Ansi,
    );
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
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

    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let sidebar_rendered = buffer_to_string(&terminal);
    assert!(sidebar_rendered.contains("Sessions (Ctrl+S)"));
    assert!(sidebar_rendered.contains("#ab12"));
    assert!(sidebar_rendered.contains("Refactor parser"));
    assert!(sidebar_rendered.contains("14 msgs · 12k tok"));
    assert!(sidebar_rendered.contains("Filter"));
    assert!(sidebar_rendered.contains("Rename"));
    assert!(sidebar_rendered.contains("Delete"));
}

#[test]
fn renders_responsive_narrow_header_preserving_mode_and_percentage() {
    let mut app = App::new(
        "gpt-4o-mini-2025".to_string(),
        "/Users/dev/very/long/workspace/project".to_string(),
        false,
        ExecutionMode::Confirm,
        Theme::Ansi,
    );
    app.total_tokens = 80_000;
    app.compact_tokens = 100_000;

    let mut terminal = Terminal::new(TestBackend::new(48, 12)).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let rendered = buffer_to_string(&terminal);
    let footer = rendered.lines().last().unwrap_or("");
    assert!(footer.contains("(confirm)"), "narrow footer:\n{footer}");
    assert!(footer.contains("80%/100k"), "narrow footer:\n{footer}");
}

#[test]
fn renders_welcome_card_when_transcript_is_empty() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/project".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Interactive Coding Agent"));
    assert!(rendered.contains("Quick Shortcuts"));
    assert!(rendered.contains("Message Harness…"));
}

#[test]
fn renders_multiline_line_indicator_and_vertical_cursor_navigation() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.input = "line one\nline two\nline three".to_string();
    app.cursor = app.input.chars().count();

    let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Ln 3/3"), "rendered:\n{rendered}");

    assert!(app.move_cursor_vertical(-1));
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let rendered2 = buffer_to_string(&terminal);
    assert!(rendered2.contains("Ln 2/3"), "rendered:\n{rendered2}");

    assert!(app.move_cursor_vertical(-1));
    assert!(!app.move_cursor_vertical(-1));
}

#[test]
fn renders_toast_search_bar_per_item_expand_and_live_tool_tail() {
    let mut app = App::new(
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
    app.show_toast("Copied selection", crate::tui::ToastLevel::Success);
    app.status = AgentStatus::Executing(ToolKind::Bash, "cargo test".to_string());
    app.push_live_tool_chunk("running 3 tests\ntest alpha ... ok\n");

    let mut terminal = Terminal::new(TestBackend::new(90, 22)).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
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

    // Search bar matches committed transcript.
    app.search.active = true;
    app.search.query = "secret".to_string();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let searched = buffer_to_string(&terminal);
    assert!(searched.contains("FIND"), "search bar:\n{searched}");
    assert!(searched.contains("(1/1)"), "match count:\n{searched}");
}

#[test]
fn renders_scrollable_system_prompt_modal_and_narrow_sidebar_fallback() {
    let mut app = App::new(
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("System Prompt (Ctrl+P)"));
    assert!(
        rendered.contains("System instruction line 26"),
        "scrolled:\n{rendered}"
    );
    assert!(rendered.contains("[Esc] Close"));

    // Narrow terminal falls back to centered session modal when sidebar is toggled.
    app.show_system_prompt_modal = false;
    app.session_sidebar = Some(crate::tui::SessionSelection::new(
        vec![crate::session::SessionSummary {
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
    narrow
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let narrow_rendered = buffer_to_string(&narrow);
    assert!(
        narrow_rendered.contains("Resume Session"),
        "fallback modal:\n{narrow_rendered}"
    );
    assert!(narrow_rendered.contains("Narrow test"));
}

#[test]
fn renders_model_selection_modal_with_active_marker_and_filtering() {
    let mut app = App::new(
        "qwen3-coder".to_string(),
        "/tmp/test".to_string(),
        true,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    let sel = crate::tui::ModelSelection::new(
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
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Select Model (3)"), "modal:\n{rendered}");
    assert!(
        rendered.contains("qwen3-coder  (active)"),
        "active:\n{rendered}"
    );
    assert!(rendered.contains("llama-3.3-70b"));

    if let Some(ref mut ms) = app.model_selection {
        ms.filter_active = true;
        ms.filter = "llama".to_string();
        ms.clamp_selection();
    }
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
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
fn renders_effort_selection_modal_with_preselected_active_level() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.reasoning_effort = Some(crate::config::ReasoningEffort::Medium);
    let sel = crate::tui::EffortSelection::new(app.reasoning_effort);
    assert_eq!(sel.selected_index, 4); // default, none, minimal, low, medium
    app.effort_selection = Some(sel);

    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(rendered.contains("Reasoning Effort"), "modal:\n{rendered}");
    assert!(rendered.contains("medium"), "medium:\n{rendered}");
    assert!(rendered.contains("(active)"), "active:\n{rendered}");
    assert!(rendered.contains("Set Effort"), "footer:\n{rendered}");
}

#[test]
fn user_message_band_has_contiguous_padding_without_phantom_wrap_gap() {
    let mut app = App::new(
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
    terminal.draw(|f| render(f, &mut app, &palette)).unwrap();

    let buf = terminal.backend().buffer();
    // Rows 0, 1, 2 must all be contiguously shaded with user_bg across all 80 cols.
    for y in 0..3u16 {
        for x in 0..80u16 {
            assert_eq!(
                buf[(x, y)].bg,
                palette.user_bg,
                "expected shaded user band at ({x}, {y})"
            );
        }
    }
    // Row 3 is the unshaded blank separator after the user band.
    assert_eq!(buf[(0, 3)].bg, Color::Reset);
}

#[test]
fn filtered_tool_result_renders_summary_collapsed_and_raw_when_expanded() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolKind::Bash,
        command: "cargo test 2>&1".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout:
                "Compiling ring v0.17.14\ntest a ... ok\ntest result: ok. 104 passed; 0 failed\n"
                    .to_string(),
            stderr: String::new(),
        },
        summary: Some(
            "[cargo-test] PASS: 104 passed, 0 failed, 0 ignored (1 suite(s))".to_string(),
        ),
        duration_ms: Some(5_000),
    });

    let backend = TestBackend::new(90, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    // Collapsed: shows 1-line summary + raw line count hint, hides `Compiling ring`
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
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

    // Expanded: shows full raw output
    app.expand_details = true;
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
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
fn debug_mode_badge_renders_in_status_footer_and_slash_autocomplete() {
    assert!(crate::tui::matching_slash_commands("/de")
        .iter()
        .any(|c| c.name == "/debug"));

    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.debug_mode = true;

    let mut terminal = Terminal::new(TestBackend::new(90, 14)).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains("(auto) (debug)"),
        "expected debug mode tag in footer:\n{rendered}"
    );
}

#[test]
fn read_tool_command_renders_compact_shaded_band_with_line_range() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolKind::Bash,
        command: "sed -n '1,60p' src/main.rs".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "fn main() {}\n// line 2\n".to_string(),
            stderr: String::new(),
        },
        summary: None,
        duration_ms: Some(120),
    });

    let palette = Palette::ansi();
    let mut terminal = Terminal::new(TestBackend::new(90, 14)).unwrap();
    terminal.draw(|f| render(f, &mut app, &palette)).unwrap();
    let collapsed = buffer_to_string(&terminal);
    assert!(
        collapsed.contains("read  src/main.rs:1-60"),
        "expected compact read headline:\n{collapsed}"
    );
    assert!(
        !collapsed.contains("fn main()"),
        "collapsed read band should hide file body:\n{collapsed}"
    );
    // Shaded tool band background (distinct from user_bg) edge-to-edge across all 90 cols.
    let buf = terminal.backend().buffer();
    assert_ne!(palette.tool_ok_bg, palette.user_bg);
    for y in 0..3u16 {
        for x in 0..90u16 {
            assert_eq!(
                buf[(x, y)].bg,
                palette.tool_ok_bg,
                "cell ({x}, {y}) should use tool_ok_bg"
            );
        }
    }
    assert_eq!(buf[(0, 3)].bg, Color::Reset);

    // Expanding shows the file contents.
    app.expand_details = true;
    terminal.draw(|f| render(f, &mut app, &palette)).unwrap();
    let expanded = buffer_to_string(&terminal);
    assert!(
        expanded.contains("fn main()"),
        "expanded read band should show file body:\n{expanded}"
    );
}

#[test]
fn assistant_paragraphs_align_flush_left_without_leading_space() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.push(TranscriptItem::Assistant(
        "The system prompt is built in src/config.rs and wraps cleanly across multiple rows without indent."
            .to_string(),
    ));

    let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let rendered = buffer_to_string(&terminal);
    let first_line = rendered.lines().next().unwrap_or("");
    assert!(
        first_line.starts_with("The system prompt"),
        "expected flush-left start with no leading space, got: {first_line:?}"
    );
}

#[test]
fn leading_cd_prefix_is_stripped_in_tool_band_headline() {
    let mut app = App::new(
        "gpt-4o".to_string(),
        "/tmp/test".to_string(),
        false,
        ExecutionMode::Auto,
        Theme::Ansi,
    );
    app.transcript.push(TranscriptItem::ToolResult {
        kind: ToolKind::Bash,
        command: "cd /Users/nisse/workspace/harness && git diff src/theme.rs".to_string(),
        output: ToolOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "diff --git a/src/theme.rs b/src/theme.rs\n".to_string(),
            stderr: String::new(),
        },
        summary: None,
        duration_ms: Some(15),
    });

    let mut terminal = Terminal::new(TestBackend::new(90, 14)).unwrap();
    terminal
        .draw(|f| render(f, &mut app, &Palette::ansi()))
        .unwrap();
    let rendered = buffer_to_string(&terminal);
    assert!(
        rendered.contains("git  diff src/theme.rs"),
        "expected leading cd to be stripped:\n{rendered}"
    );
}
