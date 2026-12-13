use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use crate::agent::ExecutionMode;
use crate::theme::Palette;
use crate::tui::App;

use super::format::truncate_preview;
use super::{badge_style, muted_style};

pub(super) fn render_welcome_card(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let mode_desc = match app.mode {
        ExecutionMode::Auto => ("AUTO", palette.green, "commands execute without prompting"),
        ExecutionMode::Confirm => ("CONFIRM", palette.yellow, "prompts before each command"),
        ExecutionMode::Plan => ("PLAN", palette.blue, "read-only exploration mode"),
    };
    let backend_label = if app.is_mlx {
        format!("Local MLX · {}", app.model)
    } else {
        app.model.clone()
    };

    let mut lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(" HARNESS ", badge_style(palette.cyan)),
            Span::styled(
                "  Interactive Coding Agent",
                Style::default().add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::styled("  Model     ", muted_style()),
            Span::styled(backend_label, Style::default().add_modifier(Modifier::BOLD)),
        ]),
        Line::from(vec![
            Span::styled("  Workdir   ", muted_style()),
            Span::raw(app.workdir_display.clone()),
        ]),
        Line::from(vec![
            Span::styled("  Mode      ", muted_style()),
            Span::styled(format!(" {} ", mode_desc.0), badge_style(mode_desc.1)),
            Span::styled(format!("  {}", mode_desc.2), muted_style()),
        ]),
        Line::from(vec![
            Span::styled("  Tools     ", muted_style()),
            Span::styled("bash", Style::default().fg(palette.yellow)),
            Span::styled(" (files & processes) · ", muted_style()),
            Span::styled("execute_code", Style::default().fg(palette.yellow)),
            Span::styled(" (stateful Python 3 REPL)", muted_style()),
        ]),
        Line::raw(""),
        Line::from(Span::styled(
            "  Quick Shortcuts",
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                " / ",
                Style::default()
                    .fg(palette.cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("Browse commands    ", muted_style()),
            Span::styled(
                " Shift+Tab ",
                Style::default()
                    .fg(palette.cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("Plan Mode    ", muted_style()),
            Span::styled(
                " Ctrl+S ",
                Style::default()
                    .fg(palette.cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("Sessions", muted_style()),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                " Ctrl+A ",
                Style::default()
                    .fg(palette.cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("Toggle Auto/Confirm  ", muted_style()),
            Span::styled(
                " Ctrl+F ",
                Style::default()
                    .fg(palette.cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("Search    ", muted_style()),
            Span::styled(
                " Ctrl+P ",
                Style::default()
                    .fg(palette.cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("System Prompt", muted_style()),
        ]),
    ];

    if let Some(ref store) = app.session_store {
        if let Ok(recent) = store.list() {
            if !recent.is_empty() {
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled(
                    "  Recent Sessions (Ctrl+S to resume)",
                    Style::default()
                        .fg(palette.cyan)
                        .add_modifier(Modifier::BOLD),
                )));
                for s in recent.iter().take(3) {
                    let short = s.id.rsplit('-').next().unwrap_or(&s.id);
                    let title = if s.title == "Untitled session" {
                        "(no title)"
                    } else {
                        &s.title
                    };
                    lines.push(Line::from(vec![
                        Span::styled(format!("  • #{short}  "), muted_style()),
                        Span::raw(truncate_preview(title, 48)),
                    ]));
                }
            }
        }
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}
