use ratatui::layout::{Constraint, Direction, Layout, Rect};

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
};
use ratatui::Frame;

use crate::session::format_relative_age;
use crate::theme::Palette;
use crate::tool::ToolKind;
use crate::tui::{
    App, EffortSelection, ModelSelection, SessionSelection, SkillModalView, SkillSelection,
    SlashCommandSpec, UpgradeSelection, UpgradeSelectionState, EFFORT_OPTIONS,
};

use super::{badge_style, format_compact_tokens, muted_style};

pub(super) fn render_effort_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &EffortSelection,
    palette: &Palette,
) {
    let popup_w = 60u16.min(area.width.saturating_sub(4)).max(24);
    let popup_h = (EFFORT_OPTIONS.len() as u16 + 4).min(area.height);
    let popup = Rect {
        x: area.x + area.width.saturating_sub(popup_w) / 2,
        y: area.y + area.height.saturating_sub(popup_h) / 2,
        width: popup_w,
        height: popup_h,
    };
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(palette.blue)
                .add_modifier(Modifier::BOLD),
        )
        .title(" Reasoning Effort ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);

    let mut lines = Vec::with_capacity(EFFORT_OPTIONS.len());
    for (idx, (effort, name, desc)) in EFFORT_OPTIONS.iter().enumerate() {
        let is_selected = idx == sel.selected_index;
        let is_current = *effort == sel.current_effort;
        let marker = if is_selected {
            "▸"
        } else if is_current {
            "*"
        } else {
            " "
        };
        let active_tag = if is_current { " (active)" } else { "" };
        if is_selected {
            lines.push(Line::from(Span::styled(
                format!("{marker} {:<8} {desc}{active_tag}", name),
                badge_style(palette.blue),
            )));
        } else {
            let name_style = if is_current {
                Style::default()
                    .fg(palette.green)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().add_modifier(Modifier::BOLD)
            };
            lines.push(Line::from(vec![
                Span::styled(format!("{marker} {:<8} ", name), name_style),
                Span::styled(format!("{desc}{active_tag}"), muted_style()),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(lines), sections[0]);

    let footer = Line::from(vec![
        Span::styled(" j/k ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Nav  ", muted_style()),
        Span::styled(" Enter ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Select  ", muted_style()),
        Span::styled(" Esc ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Close", muted_style()),
    ]);
    frame.render_widget(Paragraph::new(footer), sections[1]);
}

pub(super) fn render_model_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &mut ModelSelection,
    palette: &Palette,
) {
    let popup = centered_rect(72, 58, area);
    frame.render_widget(Clear, popup);

    let filtered: Vec<String> = sel
        .filtered_models()
        .into_iter()
        .map(str::to_string)
        .collect();
    if filtered.is_empty() {
        sel.selected_index = 0;
        sel.scroll_offset = 0;
    } else if sel.selected_index >= filtered.len() {
        sel.selected_index = filtered.len() - 1;
    }

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )
        .title(format!(" Select Model ({}) ", filtered.len()));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let show_filter = sel.filter_active || !sel.filter.is_empty();
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(u16::from(show_filter)),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    if show_filter {
        let cursor = if sel.filter_active { "▌" } else { "" };
        let filter_line = Line::from(vec![
            Span::styled(" FILTER ", badge_style(palette.cyan)),
            Span::raw(format!(" {}{cursor}", sel.filter)),
        ]);
        frame.render_widget(Paragraph::new(filter_line), sections[0]);
    }

    let visible_rows = sections[1].height.max(1) as usize;
    if sel.selected_index < sel.scroll_offset {
        sel.scroll_offset = sel.selected_index;
    } else if sel.selected_index >= sel.scroll_offset + visible_rows {
        sel.scroll_offset = sel.selected_index + 1 - visible_rows;
    }

    let mut lines = Vec::new();
    if filtered.is_empty() {
        let msg = if sel.filter.is_empty() {
            "  (no models available)"
        } else {
            "  (no models match filter)"
        };
        lines.push(Line::from(Span::styled(msg, muted_style())));
    } else {
        for (idx, model_id) in filtered
            .iter()
            .enumerate()
            .skip(sel.scroll_offset)
            .take(visible_rows)
        {
            let is_current = model_id == &sel.current_model;
            let is_selected = idx == sel.selected_index;
            let marker = if is_selected {
                "▸"
            } else if is_current {
                "*"
            } else {
                " "
            };
            let suffix = if is_current { "  (active)" } else { "" };
            let ctx_badge = sel
                .context_window_for(model_id)
                .map(|w| format!("  [{}]", format_compact_tokens(w)))
                .unwrap_or_default();
            let style = if is_selected {
                badge_style(palette.cyan)
            } else if is_current {
                Style::default()
                    .fg(palette.green)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let row = if is_selected {
                Line::from(Span::styled(
                    format!("{marker} {model_id}{suffix}{ctx_badge}"),
                    style,
                ))
            } else {
                Line::from(vec![
                    Span::styled(format!("{marker} {model_id}{suffix}"), style),
                    Span::styled(ctx_badge, muted_style()),
                ])
            };
            lines.push(row);
        }
    }
    frame.render_widget(Paragraph::new(lines), sections[1]);

    if filtered.len() > visible_rows {
        let max_s = filtered.len().saturating_sub(visible_rows);
        render_vertical_scrollbar(frame, sections[1], max_s, sel.scroll_offset.min(max_s));
    }

    let footer = Line::from(vec![
        Span::styled(" j/k ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Nav  ", muted_style()),
        Span::styled(" Enter ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Select  ", muted_style()),
        Span::styled(" / ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Filter  ", muted_style()),
        Span::styled(" Esc ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Close", muted_style()),
    ]);
    frame.render_widget(Paragraph::new(footer), sections[2]);
}

pub(super) fn render_session_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &mut SessionSelection,
    palette: &Palette,
) {
    let popup = centered_rect(82, 60, area);
    frame.render_widget(Clear, popup);

    let filtered: Vec<_> = sel.filtered_sessions().into_iter().cloned().collect();
    if filtered.is_empty() {
        sel.selected_index = 0;
        sel.scroll_offset = 0;
    } else if sel.selected_index >= filtered.len() {
        sel.selected_index = filtered.len() - 1;
    }

    let border_style = if !filtered.is_empty() {
        Style::default()
            .fg(palette.cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        muted_style()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(" Resume Session ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let show_filter = sel.filter_active || !sel.filter.is_empty();
    let show_confirm = sel.confirm_delete.is_some();
    let top_h = u16::from(show_filter) + u16::from(show_confirm);
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(top_h),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    if top_h > 0 {
        let mut top_lines = Vec::new();
        if show_filter {
            let cursor = if sel.filter_active { "▌" } else { "" };
            top_lines.push(Line::from(vec![
                Span::styled(" FILTER ", badge_style(palette.cyan)),
                Span::raw(format!(" {}{cursor}", sel.filter)),
            ]));
        }
        if let Some(ref del_id) = sel.confirm_delete {
            let short = del_id.rsplit('-').next().unwrap_or(del_id);
            top_lines.push(Line::from(vec![
                Span::styled(" DELETE ", badge_style(palette.red)),
                Span::styled(
                    format!(" Delete session #{short}? [y/d] Confirm · [any] Cancel"),
                    Style::default()
                        .fg(palette.red)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
        }
        frame.render_widget(Paragraph::new(top_lines), sections[0]);
    }

    let visible_rows = sections[1].height.max(1) as usize;
    if sel.selected_index < sel.scroll_offset {
        sel.scroll_offset = sel.selected_index;
    } else if sel.selected_index >= sel.scroll_offset + visible_rows {
        sel.scroll_offset = sel.selected_index + 1 - visible_rows;
    }

    let mut lines = Vec::new();
    if filtered.is_empty() {
        let msg = if sel.filter.is_empty() {
            "  (no saved sessions)"
        } else {
            "  (no sessions match filter)"
        };
        lines.push(Line::from(Span::styled(msg, muted_style())));
    } else {
        for (idx, summary) in filtered
            .iter()
            .enumerate()
            .skip(sel.scroll_offset)
            .take(visible_rows)
        {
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
            let line = if sections[1].width >= 60 {
                format!(
                    "{marker} {short_id}  ({age}, {} msgs, {})  {}",
                    summary.message_count, summary.model, title
                )
            } else {
                format!("{marker} {short_id}  {title} ({age})")
            };
            lines.push(Line::from(Span::styled(line, style)));
        }
    }
    frame.render_widget(Paragraph::new(lines), sections[1]);

    if filtered.len() > visible_rows {
        let max_s = filtered.len().saturating_sub(visible_rows);
        render_vertical_scrollbar(frame, sections[1], max_s, sel.scroll_offset.min(max_s));
    }

    let footer = Line::from(vec![
        Span::styled(" j/k ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Nav  ", muted_style()),
        Span::styled(" Enter ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Resume  ", muted_style()),
        Span::styled(" / ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Filter  ", muted_style()),
        Span::styled(" r ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Rename  ", muted_style()),
        Span::styled(" d ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Delete  ", muted_style()),
        Span::styled(" Esc ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Close", muted_style()),
    ]);
    frame.render_widget(Paragraph::new(footer), sections[2]);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_approval_modal(
    frame: &mut Frame,
    area: Rect,
    kind: ToolKind,
    command: &str,
    timeout_secs: u64,
    warning: Option<&str>,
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
        .title(format!(" Approve {}? ", kind.name()));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(2), Constraint::Length(2)])
        .split(inner);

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

    let body_paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total_body_rows = body_paragraph.line_count(sections[0].width.max(1));
    let max_scroll = total_body_rows.saturating_sub(sections[0].height as usize);
    let clamped_scroll = (scroll as usize).min(max_scroll) as u16;
    frame.render_widget(body_paragraph.scroll((clamped_scroll, 0)), sections[0]);

    if max_scroll > 0 {
        render_vertical_scrollbar(frame, sections[0], max_scroll, clamped_scroll as usize);
    }

    let actions = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled(" [y/Enter] Approve ", badge_style(palette.green)),
            Span::raw("  "),
            Span::styled(" [n/Esc] Decline ", badge_style(palette.red)),
            Span::raw("  "),
            Span::styled(" [a] Approve All ", badge_style(palette.cyan)),
        ]),
    ];
    frame.render_widget(Paragraph::new(actions), sections[1]);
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
    sel: &mut SessionSelection,
    palette: &Palette,
) -> Vec<(Rect, usize)> {
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.cyan))
        .title(" Sessions (Ctrl+S) ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let filtered: Vec<_> = sel.filtered_sessions().into_iter().cloned().collect();
    if filtered.is_empty() {
        sel.selected_index = 0;
        sel.scroll_offset = 0;
    } else if sel.selected_index >= filtered.len() {
        sel.selected_index = filtered.len() - 1;
    }

    let show_filter = sel.filter_active || !sel.filter.is_empty();
    let show_confirm = sel.confirm_delete.is_some();
    let top_h = u16::from(show_filter) + u16::from(show_confirm);
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(top_h), Constraint::Min(1)])
        .split(inner);

    if top_h > 0 {
        let mut top_lines = Vec::new();
        if show_filter {
            let cursor = if sel.filter_active { "▌" } else { "" };
            top_lines.push(Line::from(vec![
                Span::styled(
                    "/",
                    Style::default()
                        .fg(palette.cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("{}{cursor}", sel.filter)),
            ]));
        }
        if let Some(ref del_id) = sel.confirm_delete {
            let short = del_id.rsplit('-').next().unwrap_or(del_id);
            top_lines.push(Line::from(Span::styled(
                format!("Delete #{short}? [y/d]"),
                Style::default()
                    .fg(palette.red)
                    .add_modifier(Modifier::BOLD),
            )));
        }
        frame.render_widget(Paragraph::new(top_lines), sections[0]);
    }

    let inner_w = sections[1].width as usize;
    let cards_per_view = (sections[1].height as usize / 3).max(1);
    if sel.selected_index < sel.scroll_offset {
        sel.scroll_offset = sel.selected_index;
    } else if sel.selected_index >= sel.scroll_offset + cards_per_view {
        sel.scroll_offset = sel.selected_index + 1 - cards_per_view;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut item_rects: Vec<(Rect, usize)> = Vec::new();

    if filtered.is_empty() {
        let msg = if sel.filter.is_empty() {
            "  (no saved sessions)"
        } else {
            "  (no matches)"
        };
        lines.push(Line::from(Span::styled(msg, muted_style())));
    } else {
        for (slot, (idx, summary)) in filtered
            .iter()
            .enumerate()
            .skip(sel.scroll_offset)
            .take(cards_per_view)
            .enumerate()
        {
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

            let card_y = sections[1].y.saturating_add((slot * 3) as u16);
            let card_h = 3u16.min(
                sections[1]
                    .y
                    .saturating_add(sections[1].height)
                    .saturating_sub(card_y),
            );
            if card_h > 0 {
                item_rects.push((
                    Rect {
                        x: sections[1].x,
                        y: card_y,
                        width: sections[1].width,
                        height: card_h,
                    },
                    idx,
                ));
            }
        }
    }

    frame.render_widget(Paragraph::new(lines), sections[1]);

    if filtered.len() > cards_per_view {
        let max_s = filtered.len().saturating_sub(cards_per_view);
        render_vertical_scrollbar(frame, sections[1], max_s, sel.scroll_offset.min(max_s));
    }

    item_rects
}

fn render_vertical_scrollbar(frame: &mut Frame, area: Rect, max_scroll: usize, position: usize) {
    let mut sb_state = ScrollbarState::new(max_scroll).position(position);
    let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None);
    frame.render_stateful_widget(scrollbar, area, &mut sb_state);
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

pub(super) fn render_system_prompt_modal(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    palette: &Palette,
) {
    let popup = centered_rect(80, 76, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )
        .title(" System Prompt (Ctrl+P) ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(7),
            Constraint::Min(3),
            Constraint::Length(2),
        ])
        .split(inner);

    let used = app.active_context_tokens();
    let window = if app.context_window > 0 {
        app.context_window
    } else {
        app.compact_tokens
    };
    let remaining = window.saturating_sub(used);
    let compact_info = if app.compact_tokens > 0 {
        format_compact_tokens(app.compact_tokens)
    } else {
        "off".to_string()
    };
    let header_lines = vec![
        Line::from(Span::styled(
            " System Prompt Token Breakdown ",
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::raw(format!(
            "  System prompt:  {} tok",
            format_compact_tokens(app.system_prompt_tokens)
        )),
        Line::raw(format!(
            "  Conversation:   {} tok",
            format_compact_tokens(used.saturating_sub(app.system_prompt_tokens))
        )),
        Line::raw(format!(
            "  Context window: {} tok ({}) · Auto-compact: {} · Remaining: {}",
            format_compact_tokens(window),
            app.context_source,
            compact_info,
            format_compact_tokens(remaining)
        )),
        Line::from(Span::styled(
            "  Includes base system prompt + AGENTS.md (Plan Mode adds runtime addendum).",
            muted_style(),
        )),
        Line::from(Span::styled(
            "─".repeat(inner.width as usize),
            muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(header_lines), sections[0]);

    let prompt_lines: Vec<Line<'static>> = if app.system_prompt_text.is_empty() {
        vec![Line::from(Span::styled(
            "  (no system prompt loaded)",
            muted_style(),
        ))]
    } else {
        app.system_prompt_text
            .lines()
            .map(|l| Line::raw(format!("  {l}")))
            .collect()
    };

    let body = Paragraph::new(prompt_lines).wrap(Wrap { trim: false });
    let total_rows = body.line_count(sections[1].width.max(1));
    let max_scroll = total_rows.saturating_sub(sections[1].height as usize);
    let clamped_scroll = (app.system_prompt_scroll as usize).min(max_scroll) as u16;
    frame.render_widget(body.scroll((clamped_scroll, 0)), sections[1]);

    if max_scroll > 0 {
        render_vertical_scrollbar(frame, sections[1], max_scroll, clamped_scroll as usize);
    }

    let scroll_hint = if max_scroll > 0 {
        format!(
            "  [j/k PgUp/Dn] Scroll ({}/{})  ",
            clamped_scroll, max_scroll
        )
    } else {
        "  ".to_string()
    };
    let footer = vec![
        Line::from(Span::styled(
            "─".repeat(inner.width as usize),
            muted_style(),
        )),
        Line::from(vec![
            Span::styled(scroll_hint, muted_style()),
            Span::styled("[Esc] Close", Style::default().add_modifier(Modifier::BOLD)),
        ]),
    ];
    frame.render_widget(Paragraph::new(footer), sections[2]);
}

pub(super) fn render_skill_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &mut SkillSelection,
    palette: &Palette,
) {
    let popup = centered_rect(80, 64, area);
    frame.render_widget(Clear, popup);

    // Clamp selection
    let filtered_len = sel.filtered_skills().len();
    if filtered_len == 0 {
        sel.selected_index = 0;
        sel.scroll_offset = 0;
    } else if sel.selected_index >= filtered_len {
        sel.selected_index = filtered_len - 1;
    }

    // Collect owned skill info to avoid borrow conflicts
    let skill_info: Vec<SkillInfo> = sel
        .filtered_skills()
        .iter()
        .map(|s| SkillInfo {
            name: s.name.clone(),
            description: s.description.clone(),
            body: s.body.clone(),
            scope: s.scope,
            origin: s.origin,
            resource_dirs: s.resource_dirs.clone(),
            skill_md_path: s.skill_md_path.clone(),
            base_dir: s.base_dir.clone(),
        })
        .collect();

    match sel.view {
        SkillModalView::List => render_skill_list(frame, area, sel, &skill_info, palette),
        SkillModalView::Detail { scroll } => {
            let detail_skill = skill_info.get(sel.selected_index);
            render_skill_detail(frame, area, sel, scroll, detail_skill, palette);
        }
    }
}

#[derive(Clone)]
struct SkillInfo {
    name: String,
    description: String,
    body: String,
    scope: crate::skills::SkillScope,
    origin: crate::skills::SkillOrigin,
    resource_dirs: Vec<String>,
    skill_md_path: std::path::PathBuf,
    #[expect(dead_code)]
    base_dir: std::path::PathBuf,
}

fn render_skill_list(
    frame: &mut Frame,
    area: Rect,
    sel: &mut SkillSelection,
    skills: &[SkillInfo],
    palette: &Palette,
) {
    let popup = centered_rect(80, 64, area);
    frame.render_widget(Clear, popup);

    let total = sel.skills.len();
    let filtered_count = skills.len();
    let title = if sel.filter.is_empty() {
        format!(" Skills ({total}) ")
    } else {
        format!(" Skills ({filtered_count}/{total}) ")
    };

    let border_style = if !skills.is_empty() {
        Style::default()
            .fg(palette.cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        muted_style()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(title);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let show_filter = sel.filter_active || !sel.filter.is_empty();
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(u16::from(show_filter)),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    if show_filter {
        let cursor = if sel.filter_active { "▌" } else { "" };
        let filter_line = Line::from(vec![
            Span::styled(" FILTER ", badge_style(palette.cyan)),
            Span::raw(format!(" {}{cursor}", sel.filter)),
        ]);
        frame.render_widget(Paragraph::new(filter_line), sections[0]);
    }

    let visible_rows = sections[1].height.max(1) as usize;
    if sel.selected_index < sel.scroll_offset {
        sel.scroll_offset = sel.selected_index;
    } else if sel.selected_index >= sel.scroll_offset + visible_rows {
        sel.scroll_offset = sel.selected_index + 1 - visible_rows;
    }

    let mut lines = Vec::new();
    if skills.is_empty() {
        let msg = if sel.filter.is_empty() {
            "  (no skills found)"
        } else {
            "  (no skills match filter)"
        };
        lines.push(Line::from(Span::styled(msg, muted_style())));
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "  Create skills at:",
            muted_style(),
        )));
        lines.push(Line::from(Span::styled(
            "    ~/.harness/skills/<name>/SKILL.md",
            muted_style(),
        )));
        lines.push(Line::from(Span::styled(
            "    ~/.agents/skills/<name>/SKILL.md",
            muted_style(),
        )));
        lines.push(Line::from(Span::styled(
            "    .harness/skills/<name>/SKILL.md",
            muted_style(),
        )));
        lines.push(Line::from(Span::styled(
            "    .agents/skills/<name>/SKILL.md",
            muted_style(),
        )));
    } else {
        for (idx, info) in skills
            .iter()
            .enumerate()
            .skip(sel.scroll_offset)
            .take(visible_rows)
        {
            let marker = if idx == sel.selected_index {
                "▸"
            } else {
                " "
            };
            let scope_label = match info.scope {
                crate::skills::SkillScope::Project => "[project]",
                crate::skills::SkillScope::User => "[user]",
            };
            let scope_style = match info.scope {
                crate::skills::SkillScope::Project => Style::default().fg(palette.green),
                crate::skills::SkillScope::User => Style::default().fg(palette.blue),
            };
            let name_style = if idx == sel.selected_index {
                badge_style(palette.cyan)
            } else {
                Style::default()
            };

            let desc = if sections[1].width >= 40 {
                let max_desc = (sections[1].width as usize)
                    .saturating_sub(marker.len() + 1 + scope_label.len() + 2 + 2);
                let truncated: String = info.description.chars().take(max_desc).collect();
                if info.description.chars().count() > max_desc {
                    format!("{truncated}…")
                } else {
                    truncated
                }
            } else {
                info.name.clone()
            };

            let line = if idx == sel.selected_index {
                Line::from(Span::styled(
                    format!("{marker} {} {} {}", info.name, scope_label, desc),
                    name_style,
                ))
            } else {
                Line::from(vec![
                    Span::styled(format!("{marker} {} ", info.name), name_style),
                    Span::styled(scope_label, scope_style),
                    Span::raw(" "),
                    Span::styled(desc, muted_style()),
                ])
            };
            lines.push(line);
        }
    }

    frame.render_widget(Paragraph::new(lines), sections[1]);

    if skills.len() > visible_rows {
        let max_s = skills.len().saturating_sub(visible_rows);
        render_vertical_scrollbar(frame, sections[1], max_s, sel.scroll_offset.min(max_s));
    }

    let footer = Line::from(vec![
        Span::styled(" j/k ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Nav  ", muted_style()),
        Span::styled(" Enter ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Use  ", muted_style()),
        Span::styled(" v/Space ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Details  ", muted_style()),
        Span::styled(" / ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Filter  ", muted_style()),
        Span::styled(" r ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Reload  ", muted_style()),
        Span::styled(" Esc ", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("Close", muted_style()),
    ]);
    frame.render_widget(Paragraph::new(footer), sections[2]);
}

fn render_skill_detail(
    frame: &mut Frame,
    area: Rect,
    _sel: &mut SkillSelection,
    scroll: u16,
    skill: Option<&SkillInfo>,
    palette: &Palette,
) {
    let popup = centered_rect(82, 74, area);
    frame.render_widget(Clear, popup);

    let title = match skill {
        Some(s) => format!(" Skill: {} [{}] ", s.name, s.scope.as_str()),
        None => " Skill Details ".to_string(),
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(palette.cyan)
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

    if let Some(s) = skill {
        let scope_label = match s.scope {
            crate::skills::SkillScope::Project => "project",
            crate::skills::SkillScope::User => "user",
        };
        let origin_label = s.origin.dir_label();
        let path_display = crate::ui::shorten_home(&s.skill_md_path.display().to_string());
        let resources = if s.resource_dirs.is_empty() {
            String::from("—")
        } else {
            s.resource_dirs.join(", ")
        };

        let meta_lines = vec![
            Line::from(vec![
                Span::styled(" Scope: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(scope_label, muted_style()),
                Span::raw("  "),
                Span::styled(" Origin: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(origin_label, muted_style()),
            ]),
            Line::from(vec![
                Span::styled(" Path: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(path_display, muted_style()),
            ]),
            Line::from(vec![
                Span::styled(
                    " Resources: ",
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(resources, muted_style()),
            ]),
        ];
        frame.render_widget(Paragraph::new(meta_lines), sections[0]);
    } else {
        frame.render_widget(
            Paragraph::new(vec![Line::from(Span::styled(
                "  (no skill selected)",
                muted_style(),
            ))]),
            sections[0],
        );
    }

    let body_lines: Vec<Line<'static>> = skill
        .map(|s| {
            s.body
                .lines()
                .map(|l| Line::raw(format!("  {l}")))
                .collect()
        })
        .unwrap_or_default();

    let body = Paragraph::new(body_lines).wrap(Wrap { trim: false });
    let total_rows = body.line_count(sections[1].width.max(1));
    let max_scroll = total_rows.saturating_sub(sections[1].height as usize);
    let clamped_scroll = (scroll as usize).min(max_scroll) as u16;
    frame.render_widget(body.scroll((clamped_scroll, 0)), sections[1]);

    if max_scroll > 0 {
        render_vertical_scrollbar(frame, sections[1], max_scroll, clamped_scroll as usize);
    }

    let footer = Line::from(vec![
        Span::styled(" [Enter] Use Skill ", badge_style(palette.green)),
        Span::raw("  "),
        Span::styled(
            " [j/k PgUp/Dn] Scroll ",
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled("[Esc] Back", Style::default().add_modifier(Modifier::BOLD)),
    ]);
    frame.render_widget(Paragraph::new(footer), sections[2]);
}
pub(super) fn render_upgrade_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &UpgradeSelection,
    palette: &Palette,
) {
    let popup_w = 52u16.min(area.width.saturating_sub(4)).max(28);
    let popup_h = match sel.state {
        UpgradeSelectionState::Available { .. } => 8,
        UpgradeSelectionState::Running => 4,
    };
    let popup = Rect {
        x: area.x + area.width.saturating_sub(popup_w) / 2,
        y: area.y + area.height.saturating_sub(popup_h) / 2,
        width: popup_w,
        height: popup_h,
    };
    frame.render_widget(Clear, popup);

    let block = Block::default().borders(Borders::ALL).border_style(
        Style::default()
            .fg(palette.green)
            .add_modifier(Modifier::BOLD),
    );

    match sel.state {
        UpgradeSelectionState::Available {
            ref current_version,
            ref latest_version,
        } => {
            let block = block.title(" Update Available ");
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let sections = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(1)])
                .split(inner);

            let lines = vec![
                Line::from(vec![
                    Span::styled("  Current:  v", muted_style()),
                    Span::styled(current_version, Style::default().fg(palette.yellow)),
                ]),
                Line::from(vec![
                    Span::styled("  Latest:   v", muted_style()),
                    Span::styled(latest_version, Style::default().fg(palette.green)),
                ]),
                Line::raw(""),
                Line::from(vec![
                    Span::styled("  ", muted_style()),
                    Span::styled("Press Enter to upgrade", badge_style(palette.green)),
                ]),
            ];
            frame.render_widget(Paragraph::new(lines), sections[0]);

            let footer = Line::from(vec![
                Span::styled(" Esc ", Style::default().add_modifier(Modifier::BOLD)),
                Span::styled("Close", muted_style()),
            ]);
            frame.render_widget(Paragraph::new(footer), sections[1]);
        }
        UpgradeSelectionState::Running => {
            let block = block.title(" Upgrading ");
            let inner = block.inner(popup);
            frame.render_widget(block, popup);

            let sections = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1)])
                .split(inner);

            let lines = vec![
                Line::from(vec![Span::styled(
                    "  Downloading and installing…",
                    muted_style(),
                )]),
                Line::raw(""),
                Line::from(vec![
                    Span::styled("  ", muted_style()),
                    Span::styled(
                        "Do not close the terminal",
                        Style::default().fg(palette.yellow),
                    ),
                ]),
            ];
            frame.render_widget(Paragraph::new(lines), sections[0]);
        }
    }
}
