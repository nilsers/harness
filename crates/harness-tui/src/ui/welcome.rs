use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use crate::state::UiState;
use crate::theme::Palette;
use harness_agent::agent::ExecutionMode;

use super::format::truncate_preview;
use super::{badge_style, muted_style};

pub(super) fn render_welcome_card(frame: &mut Frame, area: Rect, app: &UiState, palette: &Palette) {
    let mode_desc = match app.mode {
        ExecutionMode::Auto => ("AUTO", palette.green, "commands execute without prompting"),
        ExecutionMode::Confirm => ("CONFIRM", palette.yellow, "prompts before each command"),
        ExecutionMode::Plan => ("PLAN", palette.blue, "read-only exploration mode"),
        ExecutionMode::Yolo => (
            "YOLO",
            palette.red,
            "no guardrails — all commands run automatically",
        ),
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
            Span::styled(format!(" v{}", env!("CARGO_PKG_VERSION")), muted_style()),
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
    ];

    if let Some(mcp) = app.mcp.as_ref() {
        let summary = mcp.summary_sync();
        if summary.total_servers > 0 {
            let mut spans = vec![Span::styled("  MCP       ", muted_style())];
            if summary.down_servers == 0
                && summary.needs_sign_in_servers.is_empty()
                && summary.needs_trust_servers.is_empty()
            {
                let srv_word = if summary.up_servers == 1 {
                    "server"
                } else {
                    "servers"
                };
                let tool_word = if summary.total_tools == 1 {
                    "tool"
                } else {
                    "tools"
                };
                spans.push(Span::styled(
                    format!("{} {srv_word} up", summary.up_servers),
                    Style::default().fg(palette.green),
                ));
                spans.push(Span::styled(
                    format!(" · {} {tool_word} (/mcp)", summary.total_tools),
                    muted_style(),
                ));
            } else {
                let mut need_sep = false;
                if summary.up_servers > 0 {
                    spans.push(Span::styled(
                        format!("{} up", summary.up_servers),
                        Style::default().fg(palette.green),
                    ));
                    need_sep = true;
                }
                if !summary.needs_sign_in_servers.is_empty() {
                    if need_sep {
                        spans.push(Span::styled(" · ", muted_style()));
                    }
                    let hint = if summary.needs_sign_in_servers.len() == 1 {
                        format!(
                            "1 needs sign-in (/mcp login {})",
                            summary.needs_sign_in_servers[0]
                        )
                    } else {
                        format!(
                            "{} need sign-in (/mcp)",
                            summary.needs_sign_in_servers.len()
                        )
                    };
                    spans.push(Span::styled(hint, Style::default().fg(palette.yellow)));
                    need_sep = true;
                }
                if !summary.needs_trust_servers.is_empty() {
                    if need_sep {
                        spans.push(Span::styled(" · ", muted_style()));
                    }
                    let hint = if summary.needs_trust_servers.len() == 1 {
                        format!(
                            "1 awaits trust (/mcp trust {})",
                            summary.needs_trust_servers[0]
                        )
                    } else {
                        format!("{} await trust (/mcp)", summary.needs_trust_servers.len())
                    };
                    spans.push(Span::styled(hint, Style::default().fg(palette.yellow)));
                    need_sep = true;
                }
                if summary.down_servers > 0 {
                    if need_sep {
                        spans.push(Span::styled(" · ", muted_style()));
                    }
                    let failed_names: Vec<&str> = summary
                        .failed_servers
                        .iter()
                        .map(|(n, _)| n.as_str())
                        .collect();
                    spans.push(Span::styled(
                        format!(
                            "{} failed ({})",
                            summary.down_servers,
                            truncate_preview(&failed_names.join(", "), 28)
                        ),
                        Style::default().fg(palette.red),
                    ));
                }
            }
            lines.push(Line::from(spans));
        }
    }

    lines.extend([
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
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                " @ ",
                Style::default()
                    .fg(palette.cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("Mention files      ", muted_style()),
            Span::styled(
                " ? ",
                Style::default()
                    .fg(palette.cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("Help & commands", muted_style()),
        ]),
    ]);

    if !app.recent_sessions.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "  Recent Sessions (Ctrl+S to resume)",
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )));
        for s in app.recent_sessions.iter().take(3) {
            let short = s.id.rsplit('-').next().unwrap_or(&s.id);
            let title = if s.title == harness_agent::session::Session::DEFAULT_TITLE {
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

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}
