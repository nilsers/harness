//! Keybinding cheat-sheet overlay (opened with `?`).

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::slash_commands::SLASH_COMMANDS;
use crate::state::UiState;
use crate::theme::Palette;

use super::shared::{centered_rect, render_vertical_scrollbar};
use crate::ui::muted_style;

/// Grouped keybinding sections: (section title, &[(key, description)]).
const KEYBINDING_SECTIONS: &[(&str, &[(&str, &str)])] = &[
    (
        "Global",
        &[
            ("?", "Open this cheat sheet (when input is empty)"),
            ("Ctrl+F", "Search transcript"),
            ("Shift+Tab", "Toggle Plan Mode"),
            ("Ctrl+A", "Toggle Auto / Confirm mode"),
            ("Ctrl+P", "Show system prompt & token breakdown"),
            ("Ctrl+T", "Toggle session task checklist drawer"),
            ("Ctrl+C", "Cancel running turn / clear input"),
            ("Esc Esc", "Cancel running turn"),
            ("Ctrl+D", "Quit harness"),
        ],
    ),
    (
        "Input",
        &[
            ("Enter", "Send message (queues while busy)"),
            (
                "!cmd",
                "Run a local shell command; output is injected into context",
            ),
            ("Ctrl+J / Shift+Enter", "Insert newline in input"),
            ("Ctrl+V", "Paste image or Finder file from clipboard"),
            ("/", "Browse slash commands (Tab completes)"),
            (
                "@",
                "Mention a file path (Tab/Enter completes, single Esc dismisses)",
            ),
            ("Up / Down", "Navigate input history (preserves draft)"),
            (
                "Ctrl+W / Ctrl+U / Ctrl+K",
                "Delete word / to start / to end",
            ),
            ("Alt+B / Alt+F", "Move word left / right"),
            ("Esc", "Pop last queued message back into input"),
        ],
    ),
    (
        "Transcript",
        &[
            ("Ctrl+E", "Expand/collapse all thoughts & tool outputs"),
            ("Ctrl+O", "Toggle latest collapsible block"),
            ("Click", "Toggle a collapsible block / open URL"),
            ("Double-click", "Copy a file path from a tool block"),
            ("Drag + Ctrl+Y", "Copy selected transcript text"),
            ("Drag + Cmd+C", "Copy selected transcript text"),
            ("Ctrl+Y", "Copy last response / output"),
            ("PgUp / PgDn", "Scroll half a page"),
            ("Home / End", "Scroll to top / bottom (input empty)"),
            ("Ctrl+Home / Ctrl+End", "Scroll to top / bottom"),
        ],
    ),
    (
        "Vim Normal Mode (/vim on)",
        &[
            (
                "Esc / i / a / I / A",
                "Switch between Normal and Insert mode",
            ),
            ("h / l / w / b / e", "Move left / right / word motions"),
            ("0 / $", "Start / end of current line"),
            (
                "o / O / x / dd",
                "Open line below/above / delete char / delete line",
            ),
            ("j / k / gg / G", "Scroll down / up / top / bottom"),
        ],
    ),
    (
        "Sessions",
        &[
            ("Ctrl+S", "Toggle recent sessions sidebar"),
            ("j / k / Enter", "Navigate and resume a session"),
            ("/ / r / d", "Filter / rename / delete in sessions picker"),
        ],
    ),
];

pub(in crate::ui) fn render_help_overlay(
    frame: &mut Frame,
    area: Rect,
    app: &mut UiState,
    palette: &Palette,
) {
    let popup = centered_rect(76, 84, area);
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

    let mut lines: Vec<Line<'static>> = Vec::new();
    for (idx, (heading, rows)) in KEYBINDING_SECTIONS.iter().enumerate() {
        if idx > 0 {
            lines.push(Line::raw(""));
        }
        lines.push(Line::from(Span::styled(
            format!("  {heading}"),
            Style::default()
                .fg(palette.yellow)
                .add_modifier(Modifier::BOLD),
        )));
        for (key, desc) in *rows {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("    {key:<24}"),
                    Style::default()
                        .fg(palette.cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(*desc, muted_style()),
            ]));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "  Slash Commands",
        Style::default()
            .fg(palette.yellow)
            .add_modifier(Modifier::BOLD),
    )));
    for spec in SLASH_COMMANDS {
        let usage = if spec.args.is_empty() {
            spec.name.to_string()
        } else {
            format!("{} {}", spec.name, spec.args)
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!("    {usage:<28}"),
                Style::default()
                    .fg(palette.cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(spec.description, muted_style()),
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
            "  [j/k PgUp/Dn Home/End] Scroll · [? Esc q] Close",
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
        let total: usize = KEYBINDING_SECTIONS.iter().map(|(_, rows)| rows.len()).sum();
        assert!(total >= 15);
        for (heading, rows) in KEYBINDING_SECTIONS {
            assert!(!heading.is_empty());
            for (key, desc) in *rows {
                assert!(!key.is_empty());
                assert!(!desc.is_empty());
            }
        }
    }
}
