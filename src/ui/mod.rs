mod overlays;
#[cfg(test)]
mod tests;
mod transcript;

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::agent::ExecutionMode;
use crate::theme::Palette;
use crate::tui::{AgentStatus, App};

use overlays::{render_approval_modal, render_session_selection};
use transcript::render_transcript;

pub const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn render(frame: &mut Frame, app: &mut App, palette: &Palette) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Header
            Constraint::Min(5),    // Transcript
            Constraint::Length(3), // Input box
            Constraint::Length(1), // Footer hints
        ])
        .split(area);

    render_header(frame, chunks[0], app, palette);
    render_transcript(frame, chunks[1], app, palette);
    render_input(frame, chunks[2], app, palette);
    render_footer(frame, chunks[3], app);

    if let Some(ref sel) = app.session_selection {
        render_session_selection(frame, area, sel, palette);
    }
    if let Some(ref approval) = app.pending_approval {
        render_approval_modal(
            frame,
            area,
            approval.kind,
            &approval.command,
            approval.timeout_secs,
            approval.warning.as_deref(),
            palette,
        );
    }
}

pub(super) fn badge_style(color: Color) -> Style {
    Style::default()
        .fg(color)
        .add_modifier(Modifier::REVERSED | Modifier::BOLD)
}

pub(super) fn muted_style() -> Style {
    Style::default().add_modifier(Modifier::DIM)
}

fn render_header(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let mode_span = match app.mode {
        ExecutionMode::Auto => Span::styled(" AUTO ", badge_style(palette.green)),
        ExecutionMode::Confirm => Span::styled(" CONFIRM ", badge_style(palette.yellow)),
        ExecutionMode::Plan => Span::styled(" PLAN ", badge_style(palette.blue)),
    };

    let spinner = SPINNER_FRAMES[app.spinner_tick % SPINNER_FRAMES.len()];
    let status_span = match &app.status {
        AgentStatus::Idle => Span::styled(" Idle ", Style::default().fg(palette.green)),
        AgentStatus::Thinking => Span::styled(
            format!(" {spinner} Thinking... "),
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        ),
        AgentStatus::Streaming => Span::styled(
            format!(" {spinner} Streaming... "),
            Style::default()
                .fg(palette.green)
                .add_modifier(Modifier::BOLD),
        ),
        AgentStatus::AwaitingApproval => Span::styled(
            " ? Awaiting Approval ",
            Style::default()
                .fg(palette.yellow)
                .add_modifier(Modifier::BOLD),
        ),
        AgentStatus::Executing(kind, cmd) => {
            let preview: String = cmd.chars().take(24).collect();
            Span::styled(
                format!(" {spinner} {}: {preview} ", kind.name()),
                Style::default()
                    .fg(palette.magenta)
                    .add_modifier(Modifier::BOLD),
            )
        }
    };

    let tokens_span = if app.total_tokens > 0 {
        Span::styled(format!(" | tokens: {} ", app.total_tokens), muted_style())
    } else {
        Span::raw("")
    };

    let mut spans = vec![Span::styled(" HARNESS ", badge_style(palette.cyan))];
    if app.is_mlx {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(" MLX ", badge_style(palette.magenta)));
    }
    if let Some(effort) = app.reasoning_effort {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            format!(" R:{} ", effort.as_str()),
            badge_style(palette.blue),
        ));
    }
    if let Some(ref goal) = app.active_goal {
        let preview: String = goal.objective.chars().take(24).collect();
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            format!(
                " GOAL {}/{}: {} ",
                goal.iteration, goal.max_iterations, preview
            ),
            badge_style(palette.yellow),
        ));
    }
    let short_id = app.session.id.rsplit('-').next().unwrap_or(&app.session.id);

    spans.extend([
        Span::raw(" "),
        Span::styled(&app.model, Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(format!(" #{short_id}"), muted_style()),
        Span::styled(" | ", muted_style()),
        Span::styled(&app.workdir_display, muted_style()),
        Span::raw(" "),
        mode_span,
        status_span,
        tokens_span,
    ]);
    let header = Line::from(spans);

    frame.render_widget(Paragraph::new(header), area);
}

fn render_input(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let is_idle = matches!(app.status, AgentStatus::Idle);
    let border_style = if is_idle {
        match app.mode {
            ExecutionMode::Plan => Style::default()
                .fg(palette.blue)
                .add_modifier(Modifier::BOLD),
            _ => Style::default().fg(palette.cyan),
        }
    } else {
        muted_style()
    };
    let title = if is_idle {
        match app.mode {
            ExecutionMode::Plan => {
                " Plan Mode (read-only — /execute to implement, Shift+Tab to exit) "
            }
            _ => " Input (Enter to send, /help for commands) ",
        }
    } else {
        " Input (agent busy — Ctrl+C to cancel) "
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(title);

    let inner = block.inner(area);
    let prefix = if matches!(app.mode, ExecutionMode::Plan) && is_idle {
        "plan> "
    } else {
        "> "
    };
    let prefix_style = if matches!(app.mode, ExecutionMode::Plan) && is_idle {
        Style::default()
            .fg(palette.blue)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    let available = inner.width.saturating_sub(prefix.len() as u16) as usize;

    // Horizontal scroll window so long single-line inputs stay visible around the cursor.
    let chars: Vec<char> = app.input.chars().collect();
    let cursor = app.cursor.min(chars.len());
    let start = if available == 0 || cursor < available {
        0
    } else {
        cursor + 1 - available
    };
    let cursor_pos = (cursor.saturating_sub(start) as u16).min(inner.width.saturating_sub(1));
    let text: String = chars[start..].iter().collect();

    let input = Paragraph::new(Span::styled(text, Style::default())).scroll((0, cursor_pos));

    frame.render_widget(block, area);
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(prefix.len() as u16), Constraint::Min(1)])
        .split(inner);

    frame.render_widget(
        Paragraph::new(Span::styled(prefix, prefix_style)),
        chunks[0],
    );
    frame.render_widget(input, chunks[1]);
}

fn render_footer(frame: &mut Frame, area: Rect, app: &App) {
    let is_idle = matches!(app.status, AgentStatus::Idle);

    let hints = if is_idle {
        match app.mode {
            ExecutionMode::Plan => {
                " Enter: Plan | Shift+Tab: Exit Plan | /execute: Implement | PgUp/PgDn: Scroll | /help "
            }
            _ => {
                " Enter: Send | Shift+Tab: Plan | Ctrl+A: Auto | Ctrl+Y: Copy | /help | Ctrl+D: Quit "
            }
        }
    } else {
        " Ctrl+C: Cancel Turn  |  Ctrl+D: Quit  |  PgUp/PgDn: Scroll  |  Ctrl+A: Toggle Auto "
    };

    frame.render_widget(Paragraph::new(hints).style(muted_style()), area);
}
