use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
};
use ratatui::Frame;

use crate::markdown::render_markdown;
use crate::theme::Palette;
use crate::tool::ToolKind;
use crate::tui::{App, ScrollState, TranscriptItem};

use super::{badge_style, muted_style};

pub(super) fn render_transcript(frame: &mut Frame, area: Rect, app: &mut App, palette: &Palette) {
    let title = match app.scroll_state {
        ScrollState::FollowBottom => " Conversation ",
        ScrollState::Manual(_) => " Conversation (scrolled — scroll down to follow) ",
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(muted_style())
        .title(title);

    let inner = block.inner(area);
    let mut lines = build_transcript_lines(&app.transcript, Some(inner.width), palette);
    append_streaming_lines(
        &mut lines,
        &app.streaming_reasoning,
        &app.streaming_content,
        inner.width,
        palette,
    );
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total_lines = paragraph
        .line_count(inner.width.max(1))
        .min(u16::MAX as usize) as u16;

    let visible_height = inner.height;
    let max_scroll = total_lines.saturating_sub(visible_height);

    app.max_scroll = max_scroll;
    let scroll_offset = match app.scroll_state {
        ScrollState::FollowBottom => max_scroll,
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
    }
}

fn build_transcript_lines(
    items: &[TranscriptItem],
    transcript_width: Option<u16>,
    palette: &Palette,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();

    for item in items {
        match item {
            TranscriptItem::User(text) => {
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
            TranscriptItem::ToolResult {
                kind,
                command,
                output,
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

                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{} ", kind.name()),
                        Style::default()
                            .fg(palette.yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                    badge,
                ]));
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
                if !output.stdout.is_empty() {
                    for l in output.stdout.lines() {
                        lines.push(Line::from(Span::styled(format!("  │ {l}"), muted_style())));
                    }
                }
                if !output.stderr.is_empty() {
                    for l in output.stderr.lines() {
                        lines.push(Line::from(Span::styled(
                            format!("  │ {l}"),
                            Style::default().fg(palette.red),
                        )));
                    }
                }
                if output.stdout.is_empty() && output.stderr.is_empty() {
                    lines.push(Line::from(Span::styled("  │ (no output)", muted_style())));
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
