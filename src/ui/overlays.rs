use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::session::format_relative_age;
use crate::theme::Palette;
use crate::tool::ToolKind;
use crate::tui::SessionSelection;

use super::{badge_style, muted_style};

pub(super) fn render_session_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &SessionSelection,
    palette: &Palette,
) {
    let popup = centered_rect(80, 50, area);
    frame.render_widget(Clear, popup);

    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled(
        " Select a session (Up/Down to navigate, Enter to resume, Esc to cancel):",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::raw(""));

    for (idx, summary) in sel.sessions.iter().enumerate() {
        let marker = if summary.id == sel.current_session_id {
            "*"
        } else if idx == sel.selected_index {
            ">"
        } else {
            " "
        };
        let style = if idx == sel.selected_index {
            badge_style(palette.yellow)
        } else if summary.id == sel.current_session_id {
            Style::default().fg(palette.green)
        } else {
            Style::default()
        };

        let age = format_relative_age(summary.updated_at);
        let short_id = summary.id.rsplit('-').next().unwrap_or(&summary.id);
        let title = if summary.title == "Untitled session" {
            "(no title)".to_string()
        } else {
            summary.title.clone()
        };
        let line = format!(
            "{marker} {short_id}  ({age}, {} msgs, {})  {}",
            summary.message_count, summary.model, title
        );
        lines.push(Line::from(Span::styled(line, style)));
    }

    if sel.sessions.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no saved sessions)",
            muted_style(),
        )));
    }

    let border_style = if sel.selected_index < sel.sessions.len() {
        Style::default()
            .fg(palette.cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        muted_style()
    };
    let modal = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title(" Resume Session "),
    );

    frame.render_widget(modal, popup);
}

pub(super) fn render_approval_modal(
    frame: &mut Frame,
    area: Rect,
    kind: ToolKind,
    command: &str,
    timeout_secs: u64,
    warning: Option<&str>,
    palette: &Palette,
) {
    let popup = centered_rect(76, 45, area);
    frame.render_widget(Clear, popup);

    let action_desc = match kind {
        ToolKind::Bash => "execute a bash command",
        ToolKind::ExecuteCode => "execute Python code",
    };
    let mut lines = Vec::new();
    if let Some(warn) = warning {
        lines.push(Line::from(vec![
            Span::styled(" HIGH RISK ", badge_style(palette.red)),
            Span::raw(" "),
            Span::styled(
                warn.to_string(),
                Style::default()
                    .fg(palette.red)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::raw(""));
    }
    lines.push(Line::from(format!(
        "The agent wants to {action_desc} (timeout: {timeout_secs}s):"
    )));
    lines.push(Line::raw(""));
    for l in command.lines() {
        let prefix = match kind {
            ToolKind::Bash => "  $ ",
            ToolKind::ExecuteCode => "  ",
        };
        lines.push(Line::from(Span::styled(
            format!("{prefix}{l}"),
            Style::default()
                .fg(palette.yellow)
                .add_modifier(Modifier::BOLD),
        )));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(" [y/Enter] Approve ", badge_style(palette.green)),
        Span::raw("  "),
        Span::styled(" [n/Esc] Decline ", badge_style(palette.red)),
        Span::raw("  "),
        Span::styled(" [a] Approve All ", badge_style(palette.cyan)),
    ]));

    let border_color = if warning.is_some() {
        palette.red
    } else {
        palette.yellow
    };
    let modal = Paragraph::new(lines).wrap(Wrap { trim: false }).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(
                Style::default()
                    .fg(border_color)
                    .add_modifier(Modifier::BOLD),
            )
            .title(format!(" Approve {}? ", kind.name())),
    );

    frame.render_widget(modal, popup);
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}
