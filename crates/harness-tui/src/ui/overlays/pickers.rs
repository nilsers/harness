//! Picker modals: effort, model, session, and upgrade selection.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::state::{
    selection_window, EffortSelection, ModelSelection, ProviderSelection, SessionSelection,
    UpgradeSelection,
};
use crate::theme::Palette;
use harness_agent::session::{format_date, Session};

use super::shared::{centered_rect, nav_footer, render_vertical_scrollbar};
use crate::ui::{badge_style, format_compact_tokens, muted_style};

pub(in crate::ui) fn render_effort_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &EffortSelection,
    palette: &Palette,
) {
    let popup_w = 60u16.min(area.width.saturating_sub(4)).max(24);
    let popup_h = (sel.options.len() as u16 + 4).min(area.height);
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

    let mut lines = Vec::with_capacity(sel.options.len());
    for (idx, (effort, name, desc)) in sel.options.iter().enumerate() {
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

    frame.render_widget(
        Paragraph::new(nav_footer(&[
            ("j/k", "Nav"),
            ("Enter", "Select"),
            ("Esc", "Close"),
        ])),
        sections[1],
    );
}

pub(in crate::ui) fn render_provider_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &ProviderSelection,
    palette: &Palette,
) {
    let popup = centered_rect(72, 54, area);
    frame.render_widget(Clear, popup);

    let filtered = sel.filtered_providers();
    let selected_index = if filtered.is_empty() {
        0
    } else {
        sel.selected_index.min(filtered.len() - 1)
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )
        .title(format!(" Select Provider ({}) ", filtered.len()));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let show_filter = sel.filter.is_shown();
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(u16::from(show_filter)),
            Constraint::Min(1),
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

    let visible_rows = sections[1].height.max(1) as usize;
    let (selected_index, scroll_offset) =
        selection_window(selected_index, sel.scroll_offset, visible_rows);

    let mut lines = Vec::new();
    if filtered.is_empty() {
        let msg = if sel.filter.text.is_empty() {
            "  (no providers configured)"
        } else {
            "  (no providers match filter)"
        };
        lines.push(Line::from(Span::styled(msg, muted_style())));
    } else {
        for (idx, provider) in filtered
            .iter()
            .enumerate()
            .skip(scroll_offset)
            .take(visible_rows)
        {
            let is_selected = idx == selected_index;
            let marker = if is_selected {
                "▸"
            } else if provider.is_active {
                "*"
            } else {
                " "
            };
            let active_tag = if provider.is_active { "  (active)" } else { "" };
            let meta = format!(
                "  {}  [{}]{active_tag}",
                provider.base_url, provider.source_label
            );
            let style = if is_selected {
                badge_style(palette.cyan)
            } else if provider.is_active {
                Style::default()
                    .fg(palette.green)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let row = if is_selected {
                Line::from(Span::styled(
                    format!("{marker} {}{meta}", provider.name),
                    style,
                ))
            } else {
                Line::from(vec![
                    Span::styled(format!("{marker} {}", provider.name), style),
                    Span::styled(meta, muted_style()),
                ])
            };
            lines.push(row);
        }
    }
    frame.render_widget(Paragraph::new(lines), sections[1]);

    if filtered.len() > visible_rows {
        let max_s = filtered.len().saturating_sub(visible_rows);
        render_vertical_scrollbar(frame, sections[1], max_s, scroll_offset.min(max_s));
    }

    frame.render_widget(
        Paragraph::new(nav_footer(&[
            (" j/k ", "Nav"),
            (" Enter ", "Models"),
            (" / ", "Filter"),
            (" Esc ", "Close"),
        ])),
        sections[2],
    );
}

pub(in crate::ui) fn render_model_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &ModelSelection,
    palette: &Palette,
) {
    let popup = centered_rect(72, 58, area);
    frame.render_widget(Clear, popup);

    let filtered: Vec<String> = sel
        .filtered_models()
        .into_iter()
        .map(str::to_string)
        .collect();
    let selected_index = if filtered.is_empty() {
        0
    } else {
        sel.selected_index.min(filtered.len() - 1)
    };

    let title = match sel.provider.as_ref() {
        Some(p) => format!(" Select Model · {} ({}) ", p.name, filtered.len()),
        None => format!(" Select Model ({}) ", filtered.len()),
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

    let show_filter = sel.filter.is_shown();
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(u16::from(show_filter)),
            Constraint::Min(1),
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

    let visible_rows = sections[1].height.max(1) as usize;
    let (selected_index, scroll_offset) =
        selection_window(selected_index, sel.scroll_offset, visible_rows);

    let mut lines = Vec::new();
    if filtered.is_empty() {
        let msg = if sel.filter.text.is_empty() {
            "  (no models available)"
        } else {
            "  (no models match filter)"
        };
        lines.push(Line::from(Span::styled(msg, muted_style())));
    } else {
        for (idx, model_id) in filtered
            .iter()
            .enumerate()
            .skip(scroll_offset)
            .take(visible_rows)
        {
            let is_current = model_id == &sel.current_model;
            let is_selected = idx == selected_index;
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
        render_vertical_scrollbar(frame, sections[1], max_s, scroll_offset.min(max_s));
    }

    let esc_label = if sel.provider.is_some() {
        "Back"
    } else {
        "Close"
    };
    frame.render_widget(
        Paragraph::new(nav_footer(&[
            (" j/k ", "Nav"),
            (" Enter ", "Select"),
            (" / ", "Filter"),
            (" Esc ", esc_label),
        ])),
        sections[2],
    );
}

pub(in crate::ui) fn render_session_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &SessionSelection,
    palette: &Palette,
) {
    let popup = centered_rect(82, 60, area);
    frame.render_widget(Clear, popup);

    let filtered: Vec<_> = sel.filtered_sessions().into_iter().cloned().collect();
    let selected_index = if filtered.is_empty() {
        0
    } else {
        sel.selected_index.min(filtered.len() - 1)
    };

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

    let show_filter = sel.filter.is_shown();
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
            let cursor = if sel.filter.active { "▌" } else { "" };
            top_lines.push(Line::from(vec![
                Span::styled(" FILTER ", badge_style(palette.cyan)),
                Span::raw(format!(" {}{cursor}", sel.filter.text)),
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
    let (selected_index, scroll_offset) =
        selection_window(selected_index, sel.scroll_offset, visible_rows);

    let mut lines = Vec::new();
    if filtered.is_empty() {
        let msg = if sel.filter.text.is_empty() {
            "  (no saved sessions)"
        } else {
            "  (no sessions match filter)"
        };
        lines.push(Line::from(Span::styled(msg, muted_style())));
    } else {
        for (idx, summary) in filtered
            .iter()
            .enumerate()
            .skip(scroll_offset)
            .take(visible_rows)
        {
            let marker = if summary.id == sel.current_session_id {
                "*"
            } else if idx == selected_index {
                ">"
            } else {
                " "
            };
            let style = if idx == selected_index {
                badge_style(palette.yellow)
            } else if summary.id == sel.current_session_id {
                Style::default().fg(palette.green)
            } else {
                Style::default()
            };

            let date = format_date(summary.updated_at);
            let short_id = summary.id.rsplit('-').next().unwrap_or(&summary.id);
            let title = if summary.title == Session::DEFAULT_TITLE {
                "(no title)".to_string()
            } else {
                summary.title.clone()
            };
            let line = format!("{marker} {short_id}  {date}  {title}");
            lines.push(Line::from(Span::styled(line, style)));
        }
    }
    frame.render_widget(Paragraph::new(lines), sections[1]);

    if filtered.len() > visible_rows {
        let max_s = filtered.len().saturating_sub(visible_rows);
        render_vertical_scrollbar(frame, sections[1], max_s, scroll_offset.min(max_s));
    }

    frame.render_widget(
        Paragraph::new(nav_footer(&[
            (" j/k ", "Nav"),
            (" Enter ", "Resume"),
            (" / ", "Filter"),
            (" r ", "Rename"),
            (" d ", "Delete"),
            (" Esc ", "Close"),
        ])),
        sections[2],
    );
}

#[allow(clippy::too_many_arguments)]
pub(in crate::ui) fn render_upgrade_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &UpgradeSelection,
    palette: &Palette,
) {
    let popup_w = 52u16.min(area.width.saturating_sub(4)).max(28);
    let popup_h = 8;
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
                .fg(palette.green)
                .add_modifier(Modifier::BOLD),
        )
        .title(" Update Available ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);

    let lines = vec![
        Line::from(vec![
            Span::styled("  Current:  v", muted_style()),
            Span::styled(&sel.current_version, Style::default().fg(palette.yellow)),
        ]),
        Line::from(vec![
            Span::styled("  Latest:   v", muted_style()),
            Span::styled(&sel.latest_version, Style::default().fg(palette.green)),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::styled("  ", muted_style()),
            Span::styled("Press Enter to upgrade", badge_style(palette.green)),
        ]),
    ];
    frame.render_widget(Paragraph::new(lines), sections[0]);

    frame.render_widget(
        Paragraph::new(nav_footer(&[(" Esc ", "Close")])),
        sections[1],
    );
}
