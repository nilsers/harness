//! MCP server browser modal: list and server/tool detail views.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use harness_agent::mcp::{McpServerDetail, McpServerStateKind};

use crate::state::{McpModalView, McpSelection};
use crate::theme::Palette;

use super::shared::{centered_rect, nav_footer, render_vertical_scrollbar};
use crate::ui::format::truncate_preview;
use crate::ui::{badge_style, muted_style};

pub(in crate::ui) fn render_mcp_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &mut McpSelection,
    palette: &Palette,
) {
    sel.clamp_selection();
    let servers: Vec<McpServerDetail> = sel.filtered_servers().into_iter().cloned().collect();

    match sel.view {
        McpModalView::List => render_mcp_list(frame, area, sel, &servers, palette),
        McpModalView::Detail { scroll } => {
            let detail = servers.get(sel.selected_index);
            render_mcp_detail(frame, area, sel, scroll, detail, palette);
        }
    }
}

fn state_color(state: McpServerStateKind, palette: &Palette) -> Color {
    match state {
        McpServerStateKind::Up => palette.green,
        McpServerStateKind::NeedsSignIn | McpServerStateKind::AwaitingTrust => palette.yellow,
        McpServerStateKind::Down | _ => palette.red,
    }
}

fn list_title(sel: &McpSelection, filtered_len: usize) -> String {
    let total = sel.inventory.servers.len();
    if !sel.filter.text.is_empty() {
        return format!(" MCP Servers ({filtered_len}/{total}) ");
    }
    if total == 0 {
        return " MCP Servers (0) ".to_string();
    }
    let up = sel.inventory.count_by_state(McpServerStateKind::Up);
    let tools = sel.inventory.total_tools();
    let mut parts = vec![format!("{up}/{total} up")];
    let sign_in = sel
        .inventory
        .count_by_state(McpServerStateKind::NeedsSignIn);
    let trust = sel
        .inventory
        .count_by_state(McpServerStateKind::AwaitingTrust);
    let down = sel.inventory.count_by_state(McpServerStateKind::Down);
    if sign_in > 0 {
        parts.push(format!("{sign_in} sign-in"));
    }
    if trust > 0 {
        parts.push(format!("{trust} trust"));
    }
    if down > 0 {
        parts.push(format!("{down} down"));
    }
    if tools > 0 {
        parts.push(format!("{tools} tools"));
    }
    format!(" MCP Servers ({}) ", parts.join(" · "))
}

fn render_mcp_list(
    frame: &mut Frame,
    area: Rect,
    sel: &mut McpSelection,
    servers: &[McpServerDetail],
    palette: &Palette,
) {
    let popup = centered_rect(84, 68, area);
    frame.render_widget(Clear, popup);

    let border_style = if !servers.is_empty() {
        Style::default()
            .fg(palette.cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        muted_style()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(list_title(sel, servers.len()));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let show_filter = sel.filter.is_shown();
    let show_auth_banner = sel.active_sign_in.is_some();
    let show_skipped = !sel.inventory.skipped.is_empty();
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(u16::from(show_filter)),
            Constraint::Length(u16::from(show_auth_banner)),
            Constraint::Min(1),
            Constraint::Length(u16::from(show_skipped)),
            Constraint::Length(1),
        ])
        .split(inner);

    if show_filter {
        let cursor = if sel.filter.active { "▌" } else { "" };
        let filter_line = Line::from(vec![
            Span::styled(" FILTER ", badge_style(palette.cyan)),
            Span::raw(format!(" {}{cursor}", sel.filter.text)),
        ]);
        frame.render_widget(Paragraph::new(filter_line), sections[0]);
    }

    if let Some(ref name) = sel.active_sign_in {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(
                    " Active sign-in: '{name}' (paste redirect URL in chat or run `/mcp cancel`)"
                ),
                Style::default().fg(palette.yellow),
            ))),
            sections[1],
        );
    }

    let visible_rows = sections[2].height.max(1) as usize;
    if sel.selected_index < sel.scroll_offset {
        sel.scroll_offset = sel.selected_index;
    } else if sel.selected_index >= sel.scroll_offset + visible_rows {
        sel.scroll_offset = sel.selected_index + 1 - visible_rows;
    }

    let mut lines = Vec::new();
    if servers.is_empty() {
        let msg = if sel.filter.text.is_empty() {
            "  (no active MCP servers configured)"
        } else {
            "  (no MCP servers match filter)"
        };
        lines.push(Line::from(Span::styled(msg, muted_style())));
        if sel.filter.text.is_empty() {
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                "  Configure MCP servers in:",
                muted_style(),
            )));
            lines.push(Line::from(Span::styled(
                "    ~/.harness/mcp.json  (global, trusted by default)",
                muted_style(),
            )));
            lines.push(Line::from(Span::styled(
                "    .harness/mcp.json    (project, requires /mcp trust)",
                muted_style(),
            )));
        }
    } else {
        for (idx, srv) in servers
            .iter()
            .enumerate()
            .skip(sel.scroll_offset)
            .take(visible_rows)
        {
            let selected = idx == sel.selected_index;
            let marker = if selected { "▸" } else { " " };
            let badge_text = format!("[{}]", srv.state.label());
            let name_style = if selected {
                badge_style(palette.cyan)
            } else {
                Style::default().add_modifier(Modifier::BOLD)
            };
            let status_style = Style::default()
                .fg(state_color(srv.state, palette))
                .add_modifier(Modifier::BOLD);

            let mut meta_parts = vec![srv.source.as_str().to_string(), srv.transport_label()];
            if srv.state == McpServerStateKind::Up {
                meta_parts.push(format!("{} tools", srv.tools.len()));
                if !srv.resources.is_empty() {
                    meta_parts.push(format!("{} res", srv.resources.len()));
                }
                if !srv.prompts.is_empty() {
                    meta_parts.push(format!("{} prompts", srv.prompts.len()));
                }
            }
            for flag in srv.flags() {
                meta_parts.push(flag.to_string());
            }
            let meta_full = meta_parts.join(" · ");
            let used_w = Span::raw(marker).width()
                + 1
                + Span::raw(srv.name.as_str()).width()
                + 2
                + Span::raw(badge_text.as_str()).width()
                + 2;
            let avail_w = (sections[2].width as usize).saturating_sub(used_w);
            let meta_display = if avail_w >= 8 {
                truncate_preview(&meta_full, avail_w)
            } else {
                String::new()
            };

            lines.push(Line::from(vec![
                Span::styled(format!("{marker} {} ", srv.name), name_style),
                Span::styled(format!(" {badge_text}"), status_style),
                Span::raw("  "),
                Span::styled(meta_display, muted_style()),
            ]));
        }
    }

    frame.render_widget(Paragraph::new(lines), sections[2]);

    if servers.len() > visible_rows {
        let max_s = servers.len().saturating_sub(visible_rows);
        render_vertical_scrollbar(frame, sections[2], max_s, sel.scroll_offset.min(max_s));
    }

    if show_skipped {
        let skipped_items: Vec<String> = sel
            .inventory
            .skipped
            .iter()
            .map(|s| format!("{} ({})", s.name, s.reason.as_str()))
            .collect();
        let skipped_text = format!(
            " Skipped ({}): {}",
            sel.inventory.skipped.len(),
            skipped_items.join(", ")
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncate_preview(&skipped_text, sections[3].width as usize),
                muted_style(),
            ))),
            sections[3],
        );
    }

    frame.render_widget(
        Paragraph::new(nav_footer(&[
            ("j/k", "Nav"),
            ("Enter/v", "Inspect"),
            ("/", "Filter"),
            ("l", "Login/Out"),
            ("t", "Trust"),
            ("r", "Reconnect"),
            ("R", "Refresh"),
            ("Esc", "Close"),
        ])),
        sections[4],
    );
}

fn render_mcp_detail(
    frame: &mut Frame,
    area: Rect,
    _sel: &mut McpSelection,
    scroll: u16,
    server: Option<&McpServerDetail>,
    palette: &Palette,
) {
    let popup = centered_rect(86, 76, area);
    frame.render_widget(Clear, popup);

    let (title, border_color) = match server {
        Some(s) => (
            format!(" MCP: {} [{}] ", s.name, s.state.label()),
            state_color(s.state, palette),
        ),
        None => (" MCP Server Details ".to_string(), palette.cyan),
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
        .constraints([
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    let Some(s) = server else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "  (no server selected)",
                muted_style(),
            ))),
            sections[0],
        );
        frame.render_widget(Paragraph::new(nav_footer(&[("Esc", "Back")])), sections[2]);
        return;
    };

    let proto = s.protocol_version.as_deref().unwrap_or("—");
    let flags = s.flags();
    let flags_str = if flags.is_empty() {
        "none".to_string()
    } else {
        flags.join(", ")
    };

    let action_line = match s.state {
        McpServerStateKind::Up => Line::from(vec![
            Span::styled(" Status: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(
                format!(
                    "Connected ({} tools, {} resources, {} prompts)",
                    s.tools.len(),
                    s.resources.len(),
                    s.prompts.len()
                ),
                Style::default().fg(palette.green),
            ),
        ]),
        McpServerStateKind::NeedsSignIn => Line::from(vec![
            Span::styled(" Action: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("Press 'l' or run `/mcp login {}` to sign in", s.name),
                Style::default().fg(palette.yellow),
            ),
        ]),
        McpServerStateKind::AwaitingTrust => Line::from(vec![
            Span::styled(" Action: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(
                format!(
                    "Press 't' or run `/mcp trust {}` to allow project server launch",
                    s.name
                ),
                Style::default().fg(palette.yellow),
            ),
        ]),
        McpServerStateKind::Down | _ => Line::from(vec![
            Span::styled(" Error: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(
                truncate_preview(
                    s.status_detail.as_deref().unwrap_or("unavailable"),
                    sections[0].width.saturating_sub(10) as usize,
                ),
                Style::default().fg(palette.red),
            ),
        ]),
    };

    let meta_lines = vec![
        Line::from(vec![
            Span::styled(" Source: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(s.source.as_str(), muted_style()),
            Span::styled("  Timeout: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(format!("{}s", s.timeout_secs), muted_style()),
            Span::styled(
                "  Protocol: ",
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(proto.to_string(), muted_style()),
            Span::styled("  Flags: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(flags_str, muted_style()),
        ]),
        Line::from(vec![
            Span::styled(
                " Transport: ",
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(s.transport_label(), muted_style()),
        ]),
        action_line,
    ];
    frame.render_widget(Paragraph::new(meta_lines), sections[0]);

    let mut body_lines: Vec<Line<'static>> = Vec::new();
    if s.state == McpServerStateKind::Down {
        if let Some(ref err) = s.status_detail {
            body_lines.push(Line::from(Span::styled(
                "Error Details",
                Style::default()
                    .fg(palette.red)
                    .add_modifier(Modifier::BOLD),
            )));
            for err_line in err.lines() {
                body_lines.push(Line::from(Span::styled(
                    format!("  {err_line}"),
                    Style::default().fg(palette.red),
                )));
            }
            body_lines.push(Line::raw(""));
        }
    }

    if !s.stderr_tail.is_empty() {
        body_lines.push(Line::from(Span::styled(
            "Recent stderr",
            Style::default()
                .fg(palette.yellow)
                .add_modifier(Modifier::BOLD),
        )));
        for line in &s.stderr_tail {
            body_lines.push(Line::from(Span::styled(format!("  {line}"), muted_style())));
        }
        body_lines.push(Line::raw(""));
    }

    body_lines.push(Line::from(Span::styled(
        format!("Tools ({})", s.tools.len()),
        Style::default()
            .fg(palette.cyan)
            .add_modifier(Modifier::BOLD),
    )));
    if s.tools.is_empty() {
        body_lines.push(Line::from(Span::styled("  (none)", muted_style())));
    } else {
        for tool in &s.tools {
            let mut spans = vec![Span::styled(
                format!("  {}", tool.name),
                Style::default().add_modifier(Modifier::BOLD),
            )];
            if tool.wire_name != tool.name {
                spans.push(Span::styled(
                    format!(" ({})", tool.wire_name),
                    muted_style(),
                ));
            }
            body_lines.push(Line::from(spans));
            if !tool.description.trim().is_empty() {
                body_lines.push(Line::from(Span::styled(
                    format!("    {}", tool.description.trim()),
                    muted_style(),
                )));
            }
        }
    }

    if !s.resources.is_empty() {
        body_lines.push(Line::raw(""));
        body_lines.push(Line::from(Span::styled(
            format!("Resources ({})", s.resources.len()),
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )));
        for res in &s.resources {
            let mime = if res.mime_type.is_empty() {
                String::new()
            } else {
                format!(" [{}]", res.mime_type)
            };
            body_lines.push(Line::from(vec![
                Span::styled(
                    format!("  {}", res.name),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" ({}){mime}", res.uri), muted_style()),
            ]));
            if !res.description.trim().is_empty() {
                body_lines.push(Line::from(Span::styled(
                    format!("    {}", res.description.trim()),
                    muted_style(),
                )));
            }
        }
    }

    if !s.prompts.is_empty() {
        body_lines.push(Line::raw(""));
        body_lines.push(Line::from(Span::styled(
            format!("Prompts ({})", s.prompts.len()),
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )));
        for p in &s.prompts {
            let args = if p.arguments.is_empty() {
                String::new()
            } else {
                format!(" (args: {})", p.arguments.join(", "))
            };
            body_lines.push(Line::from(vec![
                Span::styled(
                    format!("  {}", p.name),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(args, muted_style()),
            ]));
            if !p.description.trim().is_empty() {
                body_lines.push(Line::from(Span::styled(
                    format!("    {}", p.description.trim()),
                    muted_style(),
                )));
            }
        }
    }

    let body = Paragraph::new(body_lines).wrap(Wrap { trim: false });
    let total_rows = body.line_count(sections[1].width.max(1));
    let max_scroll = total_rows.saturating_sub(sections[1].height as usize);
    let clamped_scroll = (scroll as usize).min(max_scroll) as u16;
    frame.render_widget(body.scroll((clamped_scroll, 0)), sections[1]);

    if max_scroll > 0 {
        render_vertical_scrollbar(frame, sections[1], max_scroll, clamped_scroll as usize);
    }

    frame.render_widget(
        Paragraph::new(nav_footer(&[
            ("j/k PgUp/Dn", "Scroll"),
            ("l", "Login/Out"),
            ("t", "Trust"),
            ("r", "Reconnect"),
            ("R", "Refresh"),
            ("Esc", "Back"),
        ])),
        sections[2],
    );
}
