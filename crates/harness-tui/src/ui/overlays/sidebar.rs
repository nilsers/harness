//! Session sidebar (Ctrl+S) rendered as a panel or modal.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::state::SessionSelection;
use crate::theme::Palette;
use harness_agent::session::{format_relative_age, Session};

use super::shared::render_vertical_scrollbar;
use crate::ui::{badge_style, format_compact_tokens, muted_style};

pub(in crate::ui) fn render_session_sidebar(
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

    let show_filter = sel.filter.is_shown();
    let show_confirm = sel.confirm_delete.is_some();
    let top_h = u16::from(show_filter) + u16::from(show_confirm);
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(top_h), Constraint::Min(1)])
        .split(inner);

    if top_h > 0 {
        let mut top_lines = Vec::new();
        if show_filter {
            let cursor = if sel.filter.active { "▌" } else { "" };
            top_lines.push(Line::from(vec![
                Span::styled(
                    "/",
                    Style::default()
                        .fg(palette.cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("{}{cursor}", sel.filter.text)),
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
        let msg = if sel.filter.text.is_empty() {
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
            let title_raw = if summary.title == Session::DEFAULT_TITLE {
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
