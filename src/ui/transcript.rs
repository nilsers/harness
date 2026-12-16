use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap};
use ratatui::Frame;

use crate::theme::Palette;
use crate::tui::state::url::{find_urls, split_gutter, UrlHit};
use crate::tui::{AgentStatus, App, ScrollState};

use super::badge_style;
use super::cache::{
    slice_visible_lines, update_committed_cache, update_streaming_cache, wrapped_line_height,
};
use super::extend_band_backgrounds;
use super::muted_style;
use super::search::highlight_line_matches;
use super::status::{append_status_lines, StatusContext};
use super::welcome::render_welcome_card;
use crate::ui::TranscriptRow;

pub(super) fn render_transcript(frame: &mut Frame, area: Rect, app: &mut App, palette: &Palette) {
    let inner = area;
    let wrap_width = inner.width.max(1);
    app.jump_pill_area = None;
    app.collapsible_header_rows.clear();

    if app.transcript.is_empty()
        && app.streaming_content.is_empty()
        && app.streaming_reasoning.is_empty()
        && matches!(app.status, AgentStatus::Idle)
    {
        app.max_scroll = 0;
        app.transcript_viewport_height = inner.height;
        app.transcript_area = inner;
        app.search.match_rows.clear();
        render_welcome_card(frame, area, app, palette);
        return;
    }

    update_committed_cache(
        &mut app.transcript_cache,
        &app.transcript,
        &app.transcript_timestamps,
        inner.width,
        app.expand_details,
        &app.expanded_items,
        palette,
        app.icon_mode,
    );
    update_streaming_cache(
        &mut app.transcript_cache,
        &app.streaming_reasoning,
        &app.streaming_content,
        inner.width,
        palette,
        app.icon_mode,
    );

    if app.search.active && !app.search.query.is_empty() {
        let cache_gen = app.transcript_cache.generation;
        if app.search.last_query != app.search.query || app.search.last_cache_gen != cache_gen {
            let needle = app.search.query.to_ascii_lowercase();
            let mut rows = Vec::new();
            for (idx, line) in app.transcript_cache.lines.iter().enumerate() {
                let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                if plain.to_ascii_lowercase().contains(&needle) {
                    rows.push(app.transcript_cache.prefix_heights[idx]);
                }
            }
            app.search.match_rows = rows;
            app.search.last_query.clear();
            app.search.last_query.push_str(&app.search.query);
            app.search.last_cache_gen = cache_gen;
        }
        if app.search.current_match >= app.search.match_rows.len() {
            app.search.current_match = 0;
        }
    } else if !app.search.match_rows.is_empty() || !app.search.last_query.is_empty() {
        app.search.match_rows.clear();
        app.search.last_query.clear();
        app.search.current_match = 0;
    }

    let mut status_lines = Vec::new();
    append_status_lines(
        &mut status_lines,
        StatusContext {
            status: &app.status,
            started_at: app.status_started_at,
            spinner_tick: app.spinner_tick,
            live_tool_output: &app.live_tool_output,
            live_tool_partial: &app.live_tool_partial,
            palette,
            tokens_per_sec: app.stream_tokens_per_sec(),
        },
    );
    let status_rows: usize = status_lines
        .iter()
        .map(|l| wrapped_line_height(l, wrap_width))
        .sum();

    let committed_rows = *app.transcript_cache.prefix_heights.last().unwrap_or(&0);
    let streaming_rows = *app
        .transcript_cache
        .streaming_prefix_heights
        .last()
        .unwrap_or(&0);
    let total_lines = committed_rows + streaming_rows + status_rows;

    let visible_height = inner.height;
    let max_scroll = total_lines.saturating_sub(visible_height as usize);

    app.max_scroll = max_scroll;
    app.transcript_viewport_height = visible_height;
    let scroll_offset = match app.scroll_state {
        ScrollState::FollowBottom => {
            app.unread_below = false;
            max_scroll
        }
        ScrollState::Manual(offset) => {
            let clamped = offset.min(max_scroll);
            app.scroll_state = ScrollState::Manual(clamped);
            clamped
        }
    };

    let view_start = scroll_offset;
    let view_end = view_start + visible_height as usize;

    for &(visual_row, item_idx) in &app.transcript_cache.collapsible_rows {
        if visual_row >= view_start && visual_row < view_end {
            let screen_y = inner.y + (visual_row - view_start) as u16;
            app.collapsible_header_rows.push((screen_y, item_idx));
        }
    }

    let (mut visible_lines, visible_rows, local_scroll) = slice_visible_lines(
        &app.transcript_cache,
        status_lines,
        committed_rows,
        streaming_rows,
        status_rows,
        view_start,
        view_end,
    );

    if app.search.active && !app.search.query.is_empty() {
        let needle = app.search.query.to_ascii_lowercase();
        let hl_style = badge_style(palette.yellow);
        for line in &mut visible_lines {
            highlight_line_matches(line, &needle, hl_style);
        }
    }

    app.transcript_row_map.clear();
    let mut row_cursor = local_scroll as usize;
    let mut offset = 0usize;
    while row_cursor < view_end && offset < visible_lines.len() {
        let height = wrapped_line_height(&visible_lines[offset], wrap_width);
        let row = visible_rows.get(offset).copied().unwrap_or(TranscriptRow {
            item_idx: None,
            line_offset: 0,
        });
        for _ in 0..height {
            app.transcript_row_map
                .push(row.item_idx.map(|idx| (idx, row.line_offset)));
            row_cursor += 1;
        }
        offset += 1;
    }
    while app.transcript_row_map.len() < inner.height as usize {
        app.transcript_row_map.push(None);
    }

    let scrolled = Paragraph::new(visible_lines)
        .wrap(Wrap { trim: false })
        .scroll((local_scroll, 0));
    frame.render_widget(scrolled, area);

    extend_band_backgrounds(frame.buffer_mut(), inner, palette);

    app.transcript_area = inner;
    let buf = frame.buffer_mut();
    let mut visible_cells = Vec::with_capacity(inner.height as usize);
    for y in inner.y..inner.y + inner.height {
        let mut row_cells = Vec::with_capacity(inner.width as usize);
        for x in inner.x..inner.x + inner.width {
            let cell = &mut buf[(x, y)];
            row_cells.push(if cell.skip {
                String::new()
            } else {
                cell.symbol().to_string()
            });
        }
        visible_cells.push(row_cells);
    }
    if let Some(sel) = app.selection {
        let sel_style = Style::default().add_modifier(Modifier::REVERSED);
        if sel.anchor != sel.focus {
            for y in inner.y..inner.y + inner.height {
                for x in inner.x..inner.x + inner.width {
                    if sel.contains(x, y) {
                        buf[(x, y)].set_style(sel_style);
                    }
                }
            }
        }
    }
    app.visible_cells = visible_cells;
    app.url_hits = compute_url_hits(&app.visible_cells);

    if max_scroll > 0 {
        let mut scrollbar_state = ScrollbarState::new(max_scroll).position(scroll_offset);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None);
        frame.render_stateful_widget(scrollbar, inner, &mut scrollbar_state);

        if matches!(app.scroll_state, ScrollState::Manual(_))
            && inner.width >= 20
            && inner.height >= 2
        {
            let (label, style) = if app.unread_below {
                (" ↓ New output (End) ", badge_style(palette.cyan))
            } else {
                (
                    " ↓ Bottom (End) ",
                    muted_style().add_modifier(Modifier::REVERSED),
                )
            };
            let pill_w = (label.chars().count() as u16).min(inner.width);
            let pill_area = Rect {
                x: inner.x + inner.width.saturating_sub(pill_w),
                y: inner.y + inner.height.saturating_sub(1),
                width: pill_w,
                height: 1,
            };
            app.jump_pill_area = Some(pill_area);
            frame.render_widget(Clear, pill_area);
            frame.render_widget(Paragraph::new(Span::styled(label, style)), pill_area);
        }
    }
}

fn compute_url_hits(rows: &[Vec<String>]) -> Vec<UrlHit> {
    let mut hits = Vec::new();
    for (row_idx, cells) in rows.iter().enumerate() {
        let text: String = cells.concat();
        let (gutter, body) = split_gutter(&text);
        for m in find_urls(body) {
            hits.push(UrlHit {
                row: row_idx,
                start: gutter + m.start,
                end: gutter + m.end,
                url: m.url,
            });
        }
    }
    hits
}
