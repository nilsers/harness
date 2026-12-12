use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
};
use ratatui::Frame;
use std::time::Instant;

use crate::markdown::render_markdown;
use crate::theme::Palette;
use crate::tool::ToolKind;
use crate::tui::{AgentStatus, App, ScrollState, TranscriptItem};

use super::{badge_style, muted_style, SPINNER_FRAMES};

const COLLAPSE_TOOL_THRESHOLD: usize = 12;
const COLLAPSE_TOOL_HEAD: usize = 6;
const COLLAPSE_TOOL_TAIL: usize = 4;

pub(super) fn render_transcript(frame: &mut Frame, area: Rect, app: &mut App, palette: &Palette) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(muted_style());
    let inner = block.inner(area);
    let mut lines = build_transcript_lines(
        &app.transcript,
        Some(inner.width),
        app.expand_details,
        palette,
    );
    append_streaming_lines(
        &mut lines,
        &app.streaming_reasoning,
        &app.streaming_content,
        inner.width,
        palette,
    );
    append_status_lines(
        &mut lines,
        &app.status,
        app.status_started_at,
        app.spinner_tick,
        palette,
    );
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total_lines = paragraph
        .line_count(inner.width.max(1))
        .min(u16::MAX as usize) as u16;

    let visible_height = inner.height;
    let max_scroll = total_lines.saturating_sub(visible_height);

    app.max_scroll = max_scroll;
    app.transcript_viewport_height = visible_height;
    let scroll_offset = match app.scroll_state {
        ScrollState::FollowBottom => {
            app.unread_below = false;
            max_scroll
        }
        ScrollState::Manual(offset) => {
            let clamped = offset.min(max_scroll);
            app.scroll_state = ScrollState::Manual(clamped);
            clamped
        }
    };

    let scrolled = paragraph.block(block).scroll((scroll_offset, 0));
    frame.render_widget(scrolled, area);

    // Snapshot visible transcript cells for mouse selection copying, and paint active highlight.
    app.transcript_area = inner;
    let buf = frame.buffer_mut();
    let mut visible_cells = Vec::with_capacity(inner.height as usize);
    let sel_style = Style::default().add_modifier(Modifier::REVERSED);
    for y in inner.y..inner.y + inner.height {
        let mut row_cells = Vec::with_capacity(inner.width as usize);
        for x in inner.x..inner.x + inner.width {
            let cell = &mut buf[(x, y)];
            row_cells.push(if cell.skip {
                String::new()
            } else {
                cell.symbol().to_string()
            });
            if let Some(sel) = app.selection {
                if sel.anchor != sel.focus && sel.contains(x, y) {
                    cell.set_style(sel_style);
                }
            }
        }
        visible_cells.push(row_cells);
    }
    app.visible_cells = visible_cells;

    if max_scroll > 0 {
        let mut scrollbar_state =
            ScrollbarState::new(max_scroll as usize).position(scroll_offset as usize);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None);
        frame.render_stateful_widget(scrollbar, area, &mut scrollbar_state);

        // Floating "Jump to bottom" indicator when scrolled up.
        if matches!(app.scroll_state, ScrollState::Manual(_))
            && inner.width >= 20
            && inner.height >= 2
        {
            let (label, style) = if app.unread_below {
                (" ↓ New output (End) ", badge_style(palette.cyan))
            } else {
                (
                    " ↓ Bottom (End) ",
                    muted_style().add_modifier(Modifier::REVERSED),
                )
            };
            let pill_w = (label.chars().count() as u16).min(inner.width);
            let pill_area = Rect {
                x: inner.x + inner.width.saturating_sub(pill_w),
                y: inner.y + inner.height.saturating_sub(1),
                width: pill_w,
                height: 1,
            };
            frame.render_widget(Clear, pill_area);
            frame.render_widget(Paragraph::new(Span::styled(label, style)), pill_area);
        }
    }
}

fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn build_transcript_lines(
    items: &[TranscriptItem],
    transcript_width: Option<u16>,
    expand_details: bool,
    palette: &Palette,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let rule_width = (transcript_width.unwrap_or(60) as usize)
        .saturating_sub(2)
        .clamp(12, 64);

    for (item_idx, item) in items.iter().enumerate() {
        match item {
            TranscriptItem::User(text) => {
                if item_idx > 0 {
                    lines.push(Line::from(Span::styled(
                        "─".repeat(rule_width),
                        muted_style(),
                    )));
                }
                lines.push(Line::from(Span::styled(
                    "You",
                    Style::default()
                        .fg(palette.cyan)
                        .add_modifier(Modifier::BOLD),
                )));
                for l in text.lines() {
                    lines.push(Line::from(format!("  {l}")));
                }
                lines.push(Line::raw(""));
            }
            TranscriptItem::Assistant(text) => {
                lines.push(Line::from(Span::styled(
                    "Assistant",
                    Style::default()
                        .fg(palette.green)
                        .add_modifier(Modifier::BOLD),
                )));
                let md_width = transcript_width.unwrap_or(80).saturating_sub(4);
                for mut md_line in render_markdown(text, md_width, palette) {
                    md_line.spans.insert(0, Span::raw("  "));
                    lines.push(md_line);
                }
                lines.push(Line::raw(""));
            }
            TranscriptItem::Reasoning { text, duration_ms } => {
                let line_count = text.lines().count().max(1);
                let dur_suffix = duration_ms
                    .map(|ms| format!(" ({})", format_duration_ms(ms)))
                    .unwrap_or_default();
                if expand_details {
                    lines.push(Line::from(Span::styled(
                        format!("▾ Thought{dur_suffix} — Ctrl+E to collapse"),
                        muted_style().add_modifier(Modifier::ITALIC),
                    )));
                    for l in text.lines() {
                        lines.push(Line::from(Span::styled(
                            format!("  │ {l}"),
                            muted_style().add_modifier(Modifier::ITALIC),
                        )));
                    }
                } else {
                    lines.push(Line::from(Span::styled(
                        format!("▸ Thought{dur_suffix} · {line_count} lines (Ctrl+E to expand)"),
                        muted_style().add_modifier(Modifier::ITALIC),
                    )));
                }
                lines.push(Line::raw(""));
            }
            TranscriptItem::ToolResult {
                kind,
                command,
                output,
                duration_ms,
            } => {
                let badge = if output.timed_out {
                    Span::styled(" TIMED OUT ", badge_style(palette.red))
                } else if output.exit_code == Some(0) {
                    Span::styled(" exit 0 ", badge_style(palette.green))
                } else {
                    let code = output
                        .exit_code
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "signal".to_string());
                    Span::styled(format!(" exit {code} "), badge_style(palette.red))
                };

                let mut header_spans = vec![
                    Span::styled(
                        format!("{} ", kind.name()),
                        Style::default()
                            .fg(palette.yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                    badge,
                ];
                if let Some(ms) = duration_ms {
                    header_spans.push(Span::styled(
                        format!(" · {}", format_duration_ms(*ms)),
                        muted_style(),
                    ));
                }
                lines.push(Line::from(header_spans));
                for (idx, cmd_line) in command.lines().enumerate() {
                    let prefix = match (kind, idx) {
                        (ToolKind::Bash, 0) => "  $ ",
                        (ToolKind::Bash, _) => "    ",
                        (ToolKind::ExecuteCode, 0) => "  >>> ",
                        (ToolKind::ExecuteCode, _) => "  ... ",
                    };
                    lines.push(Line::from(Span::styled(
                        format!("{prefix}{cmd_line}"),
                        Style::default().fg(palette.yellow),
                    )));
                }

                let mut output_rows: Vec<(bool, &str)> = Vec::new();
                for l in output.stdout.lines() {
                    output_rows.push((false, l));
                }
                for l in output.stderr.lines() {
                    output_rows.push((true, l));
                }

                if output_rows.is_empty() {
                    lines.push(Line::from(Span::styled("  │ (no output)", muted_style())));
                } else if !expand_details && output_rows.len() > COLLAPSE_TOOL_THRESHOLD {
                    let omitted = output_rows.len() - COLLAPSE_TOOL_HEAD - COLLAPSE_TOOL_TAIL;
                    for &(is_err, l) in &output_rows[..COLLAPSE_TOOL_HEAD] {
                        let style = if is_err {
                            Style::default().fg(palette.red)
                        } else {
                            muted_style()
                        };
                        lines.push(Line::from(Span::styled(format!("  │ {l}"), style)));
                    }
                    lines.push(Line::from(Span::styled(
                        format!("  │ … ({omitted} more lines — Ctrl+E to expand)"),
                        Style::default()
                            .fg(palette.cyan)
                            .add_modifier(Modifier::DIM | Modifier::ITALIC),
                    )));
                    for &(is_err, l) in &output_rows[output_rows.len() - COLLAPSE_TOOL_TAIL..] {
                        let style = if is_err {
                            Style::default().fg(palette.red)
                        } else {
                            muted_style()
                        };
                        lines.push(Line::from(Span::styled(format!("  │ {l}"), style)));
                    }
                } else {
                    for (is_err, l) in output_rows {
                        let style = if is_err {
                            Style::default().fg(palette.red)
                        } else {
                            muted_style()
                        };
                        lines.push(Line::from(Span::styled(format!("  │ {l}"), style)));
                    }
                }
                lines.push(Line::raw(""));
            }
            TranscriptItem::ToolDeclined { kind, command } => {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{} ", kind.name()),
                        Style::default()
                            .fg(palette.yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" DECLINED ", badge_style(palette.yellow)),
                ]));
                let prefix = match kind {
                    ToolKind::Bash => "  $ ",
                    ToolKind::ExecuteCode => "  >>> ",
                };
                lines.push(Line::from(Span::styled(
                    format!("{prefix}{command}"),
                    muted_style(),
                )));
                lines.push(Line::raw(""));
            }
            TranscriptItem::ToolBlocked {
                kind,
                command,
                reason,
            } => {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{} ", kind.name()),
                        Style::default()
                            .fg(palette.yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" BLOCKED (PLAN) ", badge_style(palette.blue)),
                ]));
                let prefix = match kind {
                    ToolKind::Bash => "  $ ",
                    ToolKind::ExecuteCode => "  >>> ",
                };
                lines.push(Line::from(Span::styled(
                    format!("{prefix}{command}"),
                    Style::default().fg(palette.blue),
                )));
                lines.push(Line::from(Span::styled(
                    format!("    Reason: {reason}"),
                    Style::default()
                        .fg(palette.blue)
                        .add_modifier(Modifier::DIM),
                )));
                lines.push(Line::raw(""));
            }
            TranscriptItem::Compacted { before, after } => {
                lines.push(Line::from(Span::styled(
                    format!("── Context compacted: {before} → {after} messages ──"),
                    Style::default()
                        .fg(palette.magenta)
                        .add_modifier(Modifier::DIM),
                )));
                lines.push(Line::raw(""));
            }
            TranscriptItem::System(text) => {
                for l in text.lines() {
                    lines.push(Line::from(Span::styled(l.to_string(), muted_style())));
                }
                lines.push(Line::raw(""));
            }
            TranscriptItem::Error(text) => {
                lines.push(Line::from(Span::styled(
                    "Error",
                    Style::default()
                        .fg(palette.red)
                        .add_modifier(Modifier::BOLD),
                )));
                for l in text.lines() {
                    lines.push(Line::from(Span::styled(
                        format!("  {l}"),
                        Style::default().fg(palette.red),
                    )));
                }
                lines.push(Line::raw(""));
            }
        }
    }

    lines
}

fn append_streaming_lines(
    lines: &mut Vec<Line<'static>>,
    reasoning: &str,
    content: &str,
    width: u16,
    palette: &Palette,
) {
    if reasoning.is_empty() && content.is_empty() {
        return;
    }
    lines.push(Line::from(Span::styled(
        "Assistant",
        Style::default()
            .fg(palette.green)
            .add_modifier(Modifier::BOLD),
    )));
    if !reasoning.is_empty() {
        for l in reasoning.lines() {
            lines.push(Line::from(Span::styled(
                format!("  [thinking] {l}"),
                muted_style().add_modifier(Modifier::ITALIC),
            )));
        }
    }
    if !content.is_empty() {
        let mut md_lines = render_markdown(content, width.saturating_sub(4), palette);
        if content.ends_with('\n') || md_lines.is_empty() {
            md_lines.push(Line::raw(""));
        }
        let last_idx = md_lines.len().saturating_sub(1);
        for (idx, mut md_line) in md_lines.into_iter().enumerate() {
            md_line.spans.insert(0, Span::raw("  "));
            if idx == last_idx {
                md_line
                    .spans
                    .push(Span::styled("▌", Style::default().fg(palette.cyan)));
            }
            lines.push(md_line);
        }
    } else {
        lines.push(Line::from(Span::styled(
            "  ▌",
            Style::default().fg(palette.cyan),
        )));
    }
    lines.push(Line::raw(""));
}

fn format_command_preview(cmd: &str, max_chars: usize) -> String {
    let mut lines = cmd.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or("");
    let has_more_lines = lines.next().is_some();
    let char_count = first.chars().count();
    if char_count > max_chars {
        let truncated: String = first.chars().take(max_chars).collect();
        format!("{truncated}…")
    } else if has_more_lines {
        format!("{first}…")
    } else {
        first.to_string()
    }
}

fn append_status_lines(
    lines: &mut Vec<Line<'static>>,
    status: &AgentStatus,
    started_at: Option<Instant>,
    spinner_tick: usize,
    palette: &Palette,
) {
    let spinner = SPINNER_FRAMES[spinner_tick % SPINNER_FRAMES.len()];
    let elapsed_suffix = started_at
        .map(|t| t.elapsed().as_millis() as u64)
        .filter(|&ms| ms >= 1_000)
        .map(|ms| format!(" ({})", format_duration_ms(ms)))
        .unwrap_or_default();
    let status_line = match status {
        AgentStatus::Idle => return,
        AgentStatus::Thinking => Line::from(Span::styled(
            format!("{spinner} Thinking...{elapsed_suffix}"),
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )),
        AgentStatus::Streaming => Line::from(Span::styled(
            format!("{spinner} Streaming...{elapsed_suffix}"),
            Style::default()
                .fg(palette.green)
                .add_modifier(Modifier::BOLD),
        )),
        AgentStatus::AwaitingApproval => Line::from(Span::styled(
            "? Awaiting Approval",
            Style::default()
                .fg(palette.yellow)
                .add_modifier(Modifier::BOLD),
        )),
        AgentStatus::Executing(kind, cmd) => {
            let preview = format_command_preview(cmd, 80);
            Line::from(vec![
                Span::styled(
                    format!("{spinner} {}{elapsed_suffix}: ", kind.name()),
                    Style::default()
                        .fg(palette.magenta)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(preview, Style::default().fg(palette.yellow)),
            ])
        }
    };
    lines.push(status_line);
}
