use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::session::format_relative_age;
use crate::theme::Palette;
use crate::tool::ToolKind;
use crate::tui::{App, SessionSelection, SlashCommandSpec};

use super::{badge_style, format_compact_tokens, muted_style};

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

pub(super) fn render_slash_autocomplete(
    frame: &mut Frame,
    input_area: Rect,
    matches: &[&SlashCommandSpec],
    selected_idx: usize,
    palette: &Palette,
) {
    if matches.is_empty() || input_area.y < 3 || input_area.width < 20 {
        return;
    }
    let max_visible = (input_area.y.saturating_sub(2) as usize)
        .min(7)
        .min(matches.len());
    if max_visible == 0 {
        return;
    }
    let selected = selected_idx.min(matches.len() - 1);
    let start = if selected >= max_visible {
        selected + 1 - max_visible
    } else {
        0
    };
    let end = (start + max_visible).min(matches.len());

    let height = (max_visible as u16) + 2;
    let width = input_area.width.min(72);
    let popup = Rect {
        x: input_area.x,
        y: input_area.y.saturating_sub(height),
        width,
        height,
    };

    frame.render_widget(Clear, popup);

    let mut lines = Vec::with_capacity(max_visible);
    for (offset, spec) in matches[start..end].iter().enumerate() {
        let is_selected = start + offset == selected;
        let cmd_col = if spec.args.is_empty() {
            spec.name.to_string()
        } else {
            format!("{} {}", spec.name, spec.args)
        };
        if is_selected {
            lines.push(Line::from(Span::styled(
                format!(" > {:<22} {}", cmd_col, spec.description),
                badge_style(palette.cyan),
            )));
        } else {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("   {:<22} ", cmd_col),
                    Style::default()
                        .fg(palette.cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(spec.description, muted_style()),
            ]));
        }
    }

    let modal = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(palette.cyan))
            .title(" Commands (Tab to complete) "),
    );
    frame.render_widget(modal, popup);
}

pub(super) fn render_session_sidebar(
    frame: &mut Frame,
    area: Rect,
    sel: &SessionSelection,
    palette: &Palette,
) {
    frame.render_widget(Clear, area);
    let inner_w = area.width.saturating_sub(2) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();

    if sel.sessions.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no saved sessions)",
            muted_style(),
        )));
    } else {
        for (idx, summary) in sel.sessions.iter().enumerate() {
            let is_selected = idx == sel.selected_index;
            let is_current = summary.id == sel.current_session_id;
            let marker = if is_selected {
                "▸"
            } else if is_current {
                "*"
            } else {
                " "
            };
            let short_id = summary.id.rsplit('-').next().unwrap_or(&summary.id);
            let age = format_relative_age(summary.updated_at);
            let tok = format_compact_tokens(summary.total_tokens);
            let title_raw = if summary.title == "Untitled session" {
                "(no title)"
            } else {
                &summary.title
            };
            let max_title = inner_w.saturating_sub(4).max(8);
            let title: String = if title_raw.chars().count() > max_title {
                let head: String = title_raw
                    .chars()
                    .take(max_title.saturating_sub(1))
                    .collect();
                format!("{head}…")
            } else {
                title_raw.to_string()
            };

            let header_text = format!("{marker} #{short_id} · {age}");
            let header_style = if is_selected {
                badge_style(palette.cyan)
            } else if is_current {
                Style::default()
                    .fg(palette.green)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().add_modifier(Modifier::BOLD)
            };
            lines.push(Line::from(Span::styled(header_text, header_style)));
            lines.push(Line::from(Span::styled(
                format!("   {title}"),
                if is_selected {
                    Style::default().fg(palette.cyan)
                } else {
                    Style::default()
                },
            )));
            lines.push(Line::from(Span::styled(
                format!("   {} msgs · {tok} tok", summary.message_count),
                muted_style(),
            )));
        }
    }

    let sidebar = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(palette.cyan))
            .title(" Sessions (Ctrl+S) "),
    );
    frame.render_widget(sidebar, area);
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

/// Renders a modal showing the system prompt text, token breakdown, and
/// plan-mode note.
pub(super) fn render_system_prompt_modal(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    palette: &Palette,
) {
    let popup = centered_rect(78, 72, area);
    frame.render_widget(Clear, popup);

    let mut lines = Vec::new();

    // Token breakdown header
    lines.push(Line::from(Span::styled(
        " System Prompt Token Breakdown ",
        Style::default()
            .fg(palette.cyan)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::raw(""));

    let remaining = app.compact_tokens.saturating_sub(app.total_tokens);
    let breakdown = vec![
        format!(
            "  System prompt:  {} tok",
            format_compact_tokens(app.system_prompt_tokens)
        ),
        format!(
            "  Conversation:   {} tok",
            format_compact_tokens(app.total_tokens.saturating_sub(app.system_prompt_tokens))
        ),
        format!(
            "  Context limit:  {} tok",
            format_compact_tokens(app.compact_tokens)
        ),
        format!("  Remaining:      {} tok", format_compact_tokens(remaining)),
    ];
    for part in breakdown {
        lines.push(Line::raw(part));
    }
    lines.push(Line::raw(""));

    // Separator
    lines.push(Line::raw(
        "─".repeat(popup.width.saturating_sub(2) as usize),
    ));
    lines.push(Line::raw(""));

    // System prompt text (truncated if needed)
    let prompt_text = &app.system_prompt_text;
    let max_lines = (popup.height as usize).saturating_sub(6); // reserve header/footer
    let max_lines = max_lines.max(3);

    if prompt_text.is_empty() {
        lines.push(Line::raw("  (no system prompt loaded)"));
    } else {
        let total_lines = prompt_text.lines().count();
        let show_all = total_lines <= max_lines;
        let display_lines = if show_all {
            total_lines
        } else {
            max_lines.saturating_sub(1) // leave room for "..."
        };

        for line in prompt_text.lines().take(display_lines) {
            // Truncate long lines to popup width
            let max_chars = (popup.width as usize).saturating_sub(4);
            let truncated = if line.chars().count() > max_chars {
                let head: String = line.chars().take(max_chars.saturating_sub(1)).collect();
                format!("{head}…")
            } else {
                line.to_string()
            };
            lines.push(Line::raw(format!("  {truncated}")));
        }

        if !show_all {
            lines.push(Line::raw(format!(
                "  … ({} more lines, total: {})",
                total_lines.saturating_sub(display_lines),
                total_lines
            )));
        }
    }

    lines.push(Line::raw(""));

    // Plan mode note
    lines.push(Line::raw(
        "  Note: This includes the base system prompt and AGENTS.md.",
    ));
    lines.push(Line::raw(
        "  Plan mode may add additional instructions at runtime.",
    ));
    lines.push(Line::raw(""));
    lines.push(Line::raw("  [Esc] Close"));

    let modal = Paragraph::new(lines).wrap(Wrap { trim: false }).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(
                Style::default()
                    .fg(palette.cyan)
                    .add_modifier(Modifier::BOLD),
            )
            .title(" System Prompt (Ctrl+P) "),
    );

    frame.render_widget(modal, popup);
}
