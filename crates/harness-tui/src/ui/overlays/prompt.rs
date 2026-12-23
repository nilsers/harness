//! Read-only system prompt viewer modal.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::state::UiState;
use crate::theme::Palette;

use super::shared::{centered_rect, render_vertical_scrollbar};
use crate::ui::{format_compact_tokens, muted_style};

pub(in crate::ui) fn render_system_prompt_modal(
    frame: &mut Frame,
    area: Rect,
    app: &UiState,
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
