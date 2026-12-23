//! Tool approval modal.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::theme::Palette;
use harness_agent::tool::{ToolKind, ToolRoute};

use super::shared::{centered_rect, render_vertical_scrollbar};
use crate::ui::badge_style;

#[allow(clippy::too_many_arguments)]
pub(in crate::ui) fn render_approval_modal(
    frame: &mut Frame,
    area: Rect,
    kind: ToolRoute,
    command: &str,
    timeout_secs: u64,
    warning: Option<&str>,
    background: Option<u64>,
    scroll: u16,
    palette: &Palette,
) {
    let popup = centered_rect(76, 52, area);
    frame.render_widget(Clear, popup);

    let border_color = if warning.is_some() {
        palette.red
    } else {
        palette.yellow
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(border_color)
                .add_modifier(Modifier::BOLD),
        )
        .title(format!(" Approve {}? ", kind.display_name()));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(2), Constraint::Length(2)])
        .split(inner);

    let action_desc = match kind {
        ToolRoute::Builtin(ToolKind::Bash) => "execute a bash command",
        ToolRoute::Builtin(ToolKind::ExecuteCode) => "execute Python code",
        ToolRoute::Builtin(ToolKind::Skill) => "load a skill",
        ToolRoute::Builtin(ToolKind::Tasks) => "update session tasks",
        ToolRoute::Builtin(ToolKind::ToolSearch) => "search MCP tools",
        ToolRoute::Mcp { .. } => "call an MCP tool",
    };
    let mut lines = Vec::new();
    if let Some(job_timeout) = background {
        lines.push(Line::from(vec![
            Span::styled(" BACKGROUND ", badge_style(palette.cyan)),
            Span::raw(format!(
                " job timeout {job_timeout}s; run detached and inspect later"
            )),
        ]));
        lines.push(Line::raw(""));
    }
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
            ToolRoute::Builtin(ToolKind::Bash) => "  $ ",
            ToolRoute::Builtin(ToolKind::ExecuteCode)
            | ToolRoute::Builtin(ToolKind::Skill)
            | ToolRoute::Builtin(ToolKind::Tasks)
            | ToolRoute::Builtin(ToolKind::ToolSearch)
            | ToolRoute::Mcp { .. } => "  ",
        };
        lines.push(Line::from(Span::styled(
            format!("{prefix}{l}"),
            Style::default()
                .fg(palette.yellow)
                .add_modifier(Modifier::BOLD),
        )));
    }

    let body_paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total_body_rows = body_paragraph.line_count(sections[0].width.max(1));
    let max_scroll = total_body_rows.saturating_sub(sections[0].height as usize);
    let clamped_scroll = (scroll as usize).min(max_scroll) as u16;
    frame.render_widget(body_paragraph.scroll((clamped_scroll, 0)), sections[0]);

    if max_scroll > 0 {
        render_vertical_scrollbar(frame, sections[0], max_scroll, clamped_scroll as usize);
    }

    let narrow = sections[1].width < 52;
    let approve_label = match (warning.is_some(), narrow) {
        (true, true) => " [y] OK ",
        (true, false) => " [y] Approve ",
        (false, true) => " [y/↵] OK ",
        (false, false) => " [y/Enter] Approve ",
    };
    let decline_label = if narrow {
        " [n] No "
    } else {
        " [n/Esc] Decline "
    };
    let all_label = if narrow {
        " [a] All "
    } else {
        " [a] Approve All "
    };
    let sep = if narrow { " " } else { "  " };
    let actions = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled(approve_label, badge_style(palette.green)),
            Span::raw(sep),
            Span::styled(decline_label, badge_style(palette.red)),
            Span::raw(sep),
            Span::styled(all_label, badge_style(palette.cyan)),
        ]),
    ];
    frame.render_widget(Paragraph::new(actions), sections[1]);
}
