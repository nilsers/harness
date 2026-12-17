//! Keybinding cheat-sheet overlay (opened with `?`).

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::theme::Palette;
use crate::tui::App;

use super::shared::{centered_rect, render_vertical_scrollbar};
use crate::ui::muted_style;

/// Static keybinding rows: (key, description).
const KEYBINDINGS: &[(&str, &str)] = &[
    ("Enter", "Send message (queues while busy)"),
    ("Ctrl+J / Shift+Enter", "Insert newline in input"),
    ("/", "Browse slash commands (Tab completes)"),
    ("@", "Mention a file path"),
    ("?", "Open this cheat sheet"),
    ("Ctrl+F", "Search transcript"),
    ("Ctrl+E", "Expand/collapse all thoughts & tool outputs"),
    ("Ctrl+O", "Toggle latest collapsible block"),
    ("Click", "Toggle a collapsible block"),
    ("Double-click", "Copy a file path from a tool block"),
    ("Drag + Ctrl+Y", "Copy selected transcript text"),
    ("Ctrl+Y", "Copy last response / output"),
    ("PgUp / PgDn", "Scroll half a page"),
    ("Home / End", "Scroll to top / bottom (input empty)"),
    ("Ctrl+Home / Ctrl+End", "Scroll to top / bottom"),
    ("Ctrl+S", "Toggle sessions sidebar"),
    ("Shift+Tab", "Toggle Plan Mode"),
    ("Ctrl+A", "Toggle auto-approve"),
    ("Ctrl+P", "Show system prompt & token breakdown"),
    (
        "Ctrl+W / Ctrl+U / Ctrl+K",
        "Delete word / to start / to end",
    ),
    ("Alt+B / Alt+F", "Move word left / right"),
    ("Ctrl+C", "Cancel the running turn"),
    ("Ctrl+D", "Quit"),
];

pub(in crate::ui) fn render_help_overlay(
    frame: &mut Frame,
    area: Rect,
    app: &mut App,
    palette: &Palette,
) {
    let popup = centered_rect(72, 80, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )
        .title(" Keybindings (?) ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(1)])
        .split(inner);

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(KEYBINDINGS.len());
    for (key, desc) in KEYBINDINGS {
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {key:<24}"),
                Style::default()
                    .fg(palette.cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(*desc, muted_style()),
        ]));
    }
    let body = Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: false });
    let total_rows = body.line_count(sections[0].width.max(1));
    let max_scroll = total_rows.saturating_sub(sections[0].height as usize);
    app.help_max_scroll = max_scroll.min(u16::MAX as usize) as u16;
    let scroll = (app.help_scroll as usize).min(max_scroll) as u16;
    app.help_scroll = scroll;
    frame.render_widget(body.scroll((scroll, 0)), sections[0]);
    if max_scroll > 0 {
        render_vertical_scrollbar(frame, sections[0], max_scroll, scroll as usize);
    }

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "  [j/k PgUp/Dn] Scroll · [? Esc q] Close",
            muted_style(),
        ))),
        sections[1],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keybinding_rows_are_non_empty() {
        assert!(KEYBINDINGS.len() >= 10);
        for (key, desc) in KEYBINDINGS {
            assert!(!key.is_empty());
            assert!(!desc.is_empty());
        }
    }
}
