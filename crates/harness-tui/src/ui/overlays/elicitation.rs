use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::theme::Palette;
use crate::ui::badge_style;
use harness_agent::mcp::types::{ElicitKind, ElicitRequest};

use super::shared::{centered_rect, render_vertical_scrollbar};

pub(in crate::ui) fn render_elicitation_modal(
    frame: &mut Frame,
    area: Rect,
    server: &str,
    tool: &str,
    request: &ElicitRequest,
    scroll: u16,
    palette: &Palette,
) {
    let popup = centered_rect(76, 52, area);
    frame.render_widget(Clear, popup);

    let border_color = match request.kind {
        ElicitKind::Form | ElicitKind::Deprecated => palette.yellow,
        ElicitKind::Url => palette.cyan,
    };
    let title = match request.kind {
        ElicitKind::Form => " MCP server needs input ",
        ElicitKind::Url => " MCP server requests approval ",
        ElicitKind::Deprecated => " Unsupported MCP request ",
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(border_color)
                .add_modifier(Modifier::BOLD),
        )
        .title(title);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(2), Constraint::Length(2)])
        .split(inner);

    let mut lines = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(" SERVER ", badge_style(palette.cyan)),
        Span::raw(server.to_string()),
        Span::raw(" "),
        Span::styled(" TOOL ", badge_style(palette.cyan)),
        Span::raw(tool.to_string()),
    ]));
    lines.push(Line::raw(""));
    if let Some(message) = &request.message {
        lines.extend(message.lines().map(|l| Line::raw(l.to_string())));
        lines.push(Line::raw(""));
    }
    match request.kind {
        ElicitKind::Url => {
            if let Some(url) = &request.url {
                lines.push(Line::from(Span::styled(
                    url.as_str(),
                    Style::default()
                        .fg(palette.yellow)
                        .add_modifier(Modifier::BOLD),
                )));
                lines.push(Line::raw(""));
            }
            lines.push(Line::raw(
                "Approve to open this URL in your browser. The tool stays",
            ));
            lines.push(Line::raw("waiting until the server accepts or cancels."));
        }
        ElicitKind::Form => {
            lines.push(Line::raw("Enter a JSON value for the requested schema:"));
            if let Some(schema) = &request.schema {
                lines.push(Line::raw(""));
                let pretty =
                    serde_json::to_string_pretty(schema).unwrap_or_else(|_| schema.to_string());
                for l in pretty.lines() {
                    lines.push(Line::from(format!("  {l}")));
                }
            }
        }
        ElicitKind::Deprecated => {
            lines.push(Line::raw(
                "The server sent a request type this client does not support.",
            ));
        }
    }

    let body_paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total_body_rows = body_paragraph.line_count(sections[0].width.max(1));
    let max_scroll = total_body_rows.saturating_sub(sections[0].height as usize);
    let clamped_scroll = (scroll as usize).min(max_scroll) as u16;
    frame.render_widget(body_paragraph.scroll((clamped_scroll, 0)), sections[0]);

    if max_scroll > 0 {
        render_vertical_scrollbar(frame, sections[0], max_scroll, clamped_scroll as usize);
    }

    let sep = "  ";
    let actions = match request.kind {
        ElicitKind::Url => vec![
            Line::raw(""),
            Line::from(vec![
                Span::styled(" [y/Enter] Approve ", badge_style(palette.green)),
                Span::raw(sep),
                Span::styled(" [n/Esc] Cancel ", badge_style(palette.red)),
            ]),
        ],
        ElicitKind::Form => vec![
            Line::raw(""),
            Line::from(vec![
                Span::styled(" [Enter] submit JSON ", badge_style(palette.green)),
                Span::raw(sep),
                Span::styled(" [n/Esc] decline ", badge_style(palette.red)),
            ]),
        ],
        ElicitKind::Deprecated => vec![
            Line::raw(""),
            Line::from(Span::styled(
                " [Enter/Esc] decline ",
                badge_style(palette.red),
            )),
        ],
    };
    frame.render_widget(Paragraph::new(actions), sections[1]);
}
