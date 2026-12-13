use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap};
use ratatui::Frame;
use std::collections::{BTreeSet, VecDeque};
use std::time::Instant;

use crate::agent::ExecutionMode;
use crate::markdown::{highlight_diff_line, render_markdown};
use crate::session::format_hhmm;
use crate::theme::Palette;
use crate::tool::ToolKind;
use crate::tui::{AgentStatus, App, ScrollState, TranscriptCache, TranscriptItem};

use super::{badge_style, muted_style, SPINNER_FRAMES};

const COLLAPSE_TOOL_THRESHOLD: usize = 12;

pub(super) fn render_transcript(frame: &mut Frame, area: Rect, app: &mut App, palette: &Palette) {
    let inner = area;
    let wrap_width = inner.width.max(1);
    app.jump_pill_area = None;
    app.collapsible_header_rows.clear();

    // Dedicated empty-state welcome card when no conversation has started yet.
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
    );
    update_streaming_cache(
        &mut app.transcript_cache,
        &app.streaming_reasoning,
        &app.streaming_content,
        inner.width,
        palette,
    );

    // Recompute search match rows when search is active.
    if app.search.active && !app.search.query.is_empty() {
        let needle = app.search.query.to_ascii_lowercase();
        let mut rows = Vec::new();
        for (idx, line) in app.transcript_cache.lines.iter().enumerate() {
            let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            if plain.to_ascii_lowercase().contains(&needle) {
                rows.push(app.transcript_cache.prefix_heights[idx]);
            }
        }
        app.search.match_rows = rows;
        if app.search.current_match >= app.search.match_rows.len() {
            app.search.current_match = 0;
        }
    } else if !app.search.match_rows.is_empty() {
        app.search.match_rows.clear();
        app.search.current_match = 0;
    }

    let mut status_lines = Vec::new();
    append_status_lines(
        &mut status_lines,
        &app.status,
        app.status_started_at,
        app.spinner_tick,
        &app.live_tool_output,
        &app.live_tool_partial,
        palette,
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
    let total_lines = (committed_rows + streaming_rows + status_rows).min(u16::MAX as usize) as u16;

    let visible_height = inner.height;
    let max_scroll = total_lines.saturating_sub(visible_height);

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

    let view_start = scroll_offset as usize;
    let view_end = view_start + visible_height as usize;

    // Record screen Y positions of visible collapsible headers for click-to-toggle.
    for &(visual_row, item_idx) in &app.transcript_cache.collapsible_rows {
        if visual_row >= view_start && visual_row < view_end {
            let screen_y = inner.y + (visual_row - view_start) as u16;
            app.collapsible_header_rows.push((screen_y, item_idx));
        }
    }

    let (mut visible_lines, local_scroll) = slice_visible_lines(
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

    let scrolled = Paragraph::new(visible_lines)
        .wrap(Wrap { trim: false })
        .scroll((local_scroll, 0));
    frame.render_widget(scrolled, area);

    // Extend user-message band background edge-to-edge across the full transcript width
    // without relying on trailing-space padding that can trigger extra wrapped rows.
    {
        let buf = frame.buffer_mut();
        for y in inner.y..inner.y + inner.height {
            if inner.width > 0 && buf[(inner.x, y)].bg == palette.user_bg {
                for x in inner.x..inner.x + inner.width {
                    buf[(x, y)].set_bg(palette.user_bg);
                }
            }
        }
    }

    // Snapshot visible transcript cells only when mouse selection is active.
    app.transcript_area = inner;
    if let Some(sel) = app.selection {
        let buf = frame.buffer_mut();
        let mut visible_cells = Vec::with_capacity(inner.height as usize);
        let sel_style = Style::default().add_modifier(Modifier::REVERSED);
        for y in inner.y..inner.y + inner.height {
            let mut row_cells = Vec::with_capacity(inner.width as usize);
            for x in inner.x..inner.x + inner.width {
                let cell = &mut buf[(x, y)];
                row_cells.push(if cell.skip {
                    String::new()
                } else {
                    cell.symbol().to_string()
                });
                if sel.anchor != sel.focus && sel.contains(x, y) {
                    cell.set_style(sel_style);
                }
            }
            visible_cells.push(row_cells);
        }
        app.visible_cells = visible_cells;
    } else if !app.visible_cells.is_empty() {
        app.visible_cells.clear();
    }

    if max_scroll > 0 {
        let mut scrollbar_state =
            ScrollbarState::new(max_scroll as usize).position(scroll_offset as usize);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None);
        frame.render_stateful_widget(scrollbar, area, &mut scrollbar_state);

        // Floating "Jump to bottom" indicator when scrolled up.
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

fn render_welcome_card(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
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

fn highlight_line_matches(line: &mut Line<'static>, needle_lower: &str, hl_style: Style) {
    if needle_lower.is_empty() {
        return;
    }
    let mut new_spans: Vec<Span<'static>> = Vec::with_capacity(line.spans.len());
    for span in std::mem::take(&mut line.spans) {
        let text = span.content.as_ref();
        let lower = text.to_ascii_lowercase();
        if !lower.contains(needle_lower) {
            new_spans.push(span);
            continue;
        }
        let base_style = span.style;
        let mut cursor = 0usize;
        while let Some(rel) = lower[cursor..].find(needle_lower) {
            let start = cursor + rel;
            let end = start + needle_lower.len();
            if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
                break;
            }
            if start > cursor {
                new_spans.push(Span::styled(text[cursor..start].to_string(), base_style));
            }
            new_spans.push(Span::styled(text[start..end].to_string(), hl_style));
            cursor = end;
        }
        if cursor < text.len() && text.is_char_boundary(cursor) {
            new_spans.push(Span::styled(text[cursor..].to_string(), base_style));
        }
    }
    line.spans = new_spans;
}

fn wrapped_line_height(line: &Line<'static>, wrap_width: u16) -> usize {
    Paragraph::new(vec![line.clone()])
        .wrap(Wrap { trim: false })
        .line_count(wrap_width)
}

fn update_committed_cache(
    cache: &mut TranscriptCache,
    items: &[TranscriptItem],
    timestamps: &[u64],
    width: u16,
    expand_details: bool,
    expanded_overrides: &BTreeSet<usize>,
    palette: &Palette,
) {
    let invalid = cache.palette != Some(*palette)
        || cache.width != width
        || cache.expand_details != expand_details
        || cache.expanded_overrides != *expanded_overrides
        || items.len() < cache.rendered_count
        || cache.prefix_heights.len() != cache.lines.len() + 1
        || (cache.rendered_count > 0
            && (items.first() != cache.first_item.as_ref()
                || items.get(cache.rendered_count - 1) != cache.last_item.as_ref()));

    if invalid {
        cache.reset_committed(width, expand_details, expanded_overrides, *palette);
    }

    if cache.rendered_count == items.len() {
        return;
    }

    let wrap_width = width.max(1);
    let rule_width = (width as usize).saturating_sub(2).clamp(12, 64);
    let start_idx = cache.rendered_count;
    let mut running_height = *cache.prefix_heights.last().unwrap_or(&0);

    for (offset, item) in items[start_idx..].iter().enumerate() {
        let item_idx = start_idx + offset;
        let prev_len = cache.lines.len();
        let item_expanded = expand_details ^ expanded_overrides.contains(&item_idx);
        let is_collapsible = match item {
            TranscriptItem::Reasoning { .. } => true,
            TranscriptItem::ToolResult {
                output, summary, ..
            } => {
                let total_lines = output.stdout.lines().count() + output.stderr.lines().count();
                (summary.is_some() && total_lines > 0) || total_lines > COLLAPSE_TOOL_THRESHOLD
            }
            _ => false,
        };
        if is_collapsible {
            cache.collapsible_rows.push((running_height, item_idx));
        }
        append_transcript_item(
            &mut cache.lines,
            item_idx,
            item,
            timestamps.get(item_idx).copied(),
            width,
            rule_width,
            item_expanded,
            palette,
        );
        for line in &cache.lines[prev_len..] {
            running_height += wrapped_line_height(line, wrap_width);
            cache.prefix_heights.push(running_height);
        }
        #[cfg(test)]
        {
            cache.items_rendered += 1;
        }
    }

    cache.rendered_count = items.len();
    cache.first_item = items.first().cloned();
    cache.last_item = items.last().cloned();
}

fn update_streaming_cache(
    cache: &mut TranscriptCache,
    reasoning: &str,
    content: &str,
    width: u16,
    palette: &Palette,
) {
    if reasoning.is_empty() && content.is_empty() {
        if !cache.streaming_lines.is_empty()
            || !cache.streaming_reasoning.is_empty()
            || !cache.streaming_content.is_empty()
            || cache.streaming_prefix_heights.is_empty()
        {
            cache.clear_streaming(width, *palette);
        }
        return;
    }

    let up_to_date = cache.streaming_palette == Some(*palette)
        && cache.streaming_width == width
        && cache.streaming_reasoning == reasoning
        && cache.streaming_content == content
        && cache.streaming_prefix_heights.len() == cache.streaming_lines.len() + 1;

    if up_to_date {
        return;
    }

    cache.streaming_width = width;
    cache.streaming_palette = Some(*palette);
    cache.streaming_reasoning.clear();
    cache.streaming_reasoning.push_str(reasoning);
    cache.streaming_content.clear();
    cache.streaming_content.push_str(content);
    cache.streaming_lines.clear();
    cache.streaming_prefix_heights.clear();
    cache.streaming_prefix_heights.push(0);

    append_streaming_lines(
        &mut cache.streaming_lines,
        reasoning,
        content,
        width,
        palette,
    );

    let wrap_width = width.max(1);
    let mut running_height = 0;
    for line in &cache.streaming_lines {
        running_height += wrapped_line_height(line, wrap_width);
        cache.streaming_prefix_heights.push(running_height);
    }

    #[cfg(test)]
    {
        cache.streaming_renders += 1;
    }
}

fn slice_visible_lines(
    cache: &TranscriptCache,
    status_lines: Vec<Line<'static>>,
    committed_rows: usize,
    streaming_rows: usize,
    status_rows: usize,
    view_start: usize,
    view_end: usize,
) -> (Vec<Line<'static>>, u16) {
    if view_start >= view_end {
        return (Vec::new(), 0);
    }

    let mut visible_lines: Vec<Line<'static>> = Vec::new();
    let mut local_scroll: usize = 0;
    let mut started = false;

    if committed_rows > 0 && view_start < committed_rows {
        let s = cache
            .prefix_heights
            .partition_point(|&h| h <= view_start)
            .saturating_sub(1);
        let e = cache
            .prefix_heights
            .partition_point(|&h| h < view_end)
            .min(cache.lines.len());
        local_scroll = view_start - cache.prefix_heights[s];
        started = true;
        visible_lines.extend_from_slice(&cache.lines[s..e]);
    }

    let streaming_end = committed_rows + streaming_rows;
    if streaming_rows > 0 && view_start < streaming_end && view_end > committed_rows {
        let seg_start = view_start.saturating_sub(committed_rows);
        let seg_end = view_end.saturating_sub(committed_rows);
        let s = if started {
            0
        } else {
            cache
                .streaming_prefix_heights
                .partition_point(|&h| h <= seg_start)
                .saturating_sub(1)
        };
        let e = cache
            .streaming_prefix_heights
            .partition_point(|&h| h < seg_end)
            .min(cache.streaming_lines.len());
        if !started {
            local_scroll = seg_start - cache.streaming_prefix_heights[s];
            started = true;
        }
        visible_lines.extend_from_slice(&cache.streaming_lines[s..e]);
    }

    if status_rows > 0 && view_end > streaming_end {
        if !started {
            local_scroll = view_start.saturating_sub(streaming_end);
        }
        visible_lines.extend(status_lines);
    }

    (visible_lines, local_scroll.min(u16::MAX as usize) as u16)
}

fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

fn suggest_error_remediation(err: &str) -> Option<&'static str> {
    let lower = err.to_ascii_lowercase();
    if lower.contains("session") {
        Some("Check ~/.harness/sessions/ permissions and disk space")
    } else if lower.contains("401")
        || lower.contains("403")
        || lower.contains("unauthorized")
        || lower.contains("api key")
    {
        Some("Check your API key environment variable (e.g. OPENAI_API_KEY)")
    } else if lower.contains("429") || lower.contains("rate limit") {
        Some("Wait a moment and retry, or switch to a lower-rate model")
    } else if lower.contains("connection")
        || lower.contains("refused")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("dns")
    {
        Some("Verify your LLM server is running and check --base-url")
    } else if lower.contains("plan mode") {
        Some("Run /plan <task> or press Shift+Tab to enter Plan Mode")
    } else if lower.contains("unknown command") {
        Some("Type / to browse available slash commands or run /help")
    } else if lower.contains("clipboard") {
        Some("Ensure pbcopy (macOS) or wl-copy/xclip (Linux) is installed")
    } else if lower.contains("git") {
        Some("Run `git status` to inspect repository state")
    } else {
        None
    }
}

fn push_timestamp_span(spans: &mut Vec<Span<'static>>, ts: Option<u64>) {
    if let Some(secs) = ts.filter(|&s| s > 0) {
        spans.push(Span::styled(
            format!("  [{}]", format_hhmm(secs)),
            muted_style(),
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn append_transcript_item(
    lines: &mut Vec<Line<'static>>,
    _item_idx: usize,
    item: &TranscriptItem,
    timestamp: Option<u64>,
    transcript_width: u16,
    rule_width: usize,
    expand_details: bool,
    palette: &Palette,
) {
    match item {
        TranscriptItem::User(text) => {
            let band_style = Style::default().bg(palette.user_bg);
            let width = (transcript_width as usize).max(1);
            let pad_line = Line::from(Span::styled("\u{00A0}", band_style)).style(band_style);
            let ts_label = timestamp
                .filter(|&s| s > 0)
                .map(|s| format!("[{}]", format_hhmm(s)))
                .unwrap_or_default();

            let user_lines: Vec<&str> = if text.is_empty() {
                vec![""]
            } else {
                text.lines().collect()
            };
            lines.push(pad_line.clone());
            for (idx, l) in user_lines.iter().enumerate() {
                let left = format!("  {l}");
                let left_w = Span::raw(left.as_str()).width();
                // Reserve 2 right-padding cols so `[HH:MM]` sits cleanly inside the right edge
                // without trailing spaces that could wrap onto an extra line.
                let right_margin = 2usize;
                if idx == 0
                    && !ts_label.is_empty()
                    && left_w + ts_label.len() + right_margin + 2 <= width
                {
                    let pad = width.saturating_sub(left_w + ts_label.len() + right_margin);
                    lines.push(
                        Line::from(vec![
                            Span::styled(left, band_style),
                            Span::styled(" ".repeat(pad), band_style),
                            Span::styled(ts_label.clone(), band_style.add_modifier(Modifier::DIM)),
                        ])
                        .style(band_style),
                    );
                } else {
                    lines.push(Line::from(Span::styled(left, band_style)).style(band_style));
                }
            }
            lines.push(pad_line);
            lines.push(Line::raw(""));
        }
        TranscriptItem::Assistant(text) => {
            let md_width = transcript_width.saturating_sub(2);
            for mut md_line in render_markdown(text, md_width, palette) {
                md_line.spans.insert(0, Span::raw(" "));
                lines.push(md_line);
            }
            lines.push(Line::raw(""));
        }
        TranscriptItem::Reasoning { text, duration_ms } => {
            let char_count = text.chars().count();
            let est_tokens = (char_count / 4).max(1);
            let dur_suffix = duration_ms
                .map(|ms| format!(" ({})", format_duration_ms(ms)))
                .unwrap_or_default();
            if expand_details {
                lines.push(Line::from(Span::styled(
                    format!(" ▾ Thought{dur_suffix} · ~{est_tokens} tok — Ctrl+E to collapse"),
                    muted_style().add_modifier(Modifier::ITALIC),
                )));
                for l in text.lines() {
                    lines.push(Line::from(Span::styled(
                        format!(" {l}"),
                        muted_style().add_modifier(Modifier::ITALIC),
                    )));
                }
            } else {
                lines.push(Line::from(Span::styled(
                    format!(
                        " ▸ Thought{dur_suffix} · {char_count} chars (~{est_tokens} tok) — Ctrl+E to expand"
                    ),
                    muted_style().add_modifier(Modifier::ITALIC),
                )));
            }
            lines.push(Line::raw(""));
        }
        TranscriptItem::ToolResult {
            kind,
            command,
            output,
            summary,
            duration_ms,
        } => {
            let status_span = if output.timed_out {
                Span::styled(" TIMED OUT ", badge_style(palette.red))
            } else if output.exit_code == Some(0) {
                Span::styled("✓", Style::default().fg(palette.green))
            } else {
                let code = output
                    .exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".to_string());
                Span::styled(
                    format!("✗ exit {code}"),
                    Style::default()
                        .fg(palette.red)
                        .add_modifier(Modifier::BOLD),
                )
            };

            let mut header_spans = vec![
                Span::raw(" "),
                status_span,
                Span::styled(
                    format!(" {}", kind.name()),
                    Style::default()
                        .fg(palette.yellow)
                        .add_modifier(Modifier::BOLD),
                ),
            ];
            if let Some(ms) = duration_ms {
                header_spans.push(Span::styled(
                    format!(" · {}", format_duration_ms(*ms)),
                    muted_style(),
                ));
            }
            push_timestamp_span(&mut header_spans, timestamp);
            lines.push(Line::from(header_spans));
            for (idx, cmd_line) in command.lines().enumerate() {
                let prefix = match (kind, idx) {
                    (ToolKind::Bash, 0) => "  $ ",
                    (ToolKind::Bash, _) => "    ",
                    (ToolKind::ExecuteCode, 0) => "  >>> ",
                    (ToolKind::ExecuteCode, _) => "  ... ",
                };
                lines.push(Line::from(Span::styled(
                    format!("{prefix}{cmd_line}"),
                    Style::default().fg(palette.yellow),
                )));
            }

            let mut output_rows: Vec<(bool, &str)> = Vec::new();
            for l in output.stdout.lines() {
                output_rows.push((false, l));
            }
            for l in output.stderr.lines() {
                output_rows.push((true, l));
            }

            if !expand_details {
                if let Some(summary_text) = summary.as_deref() {
                    let summary_style = if !output.timed_out && output.exit_code == Some(0) {
                        Style::default().fg(palette.green)
                    } else {
                        Style::default().fg(palette.red)
                    };
                    lines.push(Line::from(Span::styled(
                        format!("  │ {summary_text}"),
                        summary_style,
                    )));
                    if !output_rows.is_empty() {
                        let count = output_rows.len();
                        lines.push(Line::from(Span::styled(
                            format!("  │ … ({count} raw lines · ↕ Ctrl+E to expand)"),
                            Style::default()
                                .fg(palette.cyan)
                                .add_modifier(Modifier::DIM | Modifier::ITALIC),
                        )));
                    }
                    lines.push(Line::raw(""));
                    return;
                }
            }

            if output_rows.is_empty() {
                lines.push(Line::from(Span::styled("  │ (no output)", muted_style())));
            } else if !expand_details && output_rows.len() > COLLAPSE_TOOL_THRESHOLD {
                let (first_is_err, first_line) = output_rows
                    .iter()
                    .copied()
                    .find(|(_, l)| !l.trim().is_empty())
                    .unwrap_or(output_rows[0]);
                let preview_budget = (transcript_width as usize).saturating_sub(10).clamp(20, 72);
                let preview = truncate_preview(first_line, preview_budget);
                let remaining = output_rows.len().saturating_sub(1);
                let preview_style = if first_is_err {
                    Style::default().fg(palette.red)
                } else {
                    muted_style()
                };
                lines.push(Line::from(Span::styled(
                    format!("  │ {preview}"),
                    preview_style,
                )));
                lines.push(Line::from(Span::styled(
                    format!("  │ … (+{remaining} more lines · ↕ Ctrl+E to expand)"),
                    Style::default()
                        .fg(palette.cyan)
                        .add_modifier(Modifier::DIM | Modifier::ITALIC),
                )));
            } else {
                let looks_like_diff = command.contains("diff")
                    || output_rows
                        .iter()
                        .any(|(_, l)| l.starts_with("@@ ") || l.starts_with("diff --git "));
                for (is_err, l) in output_rows {
                    if is_err {
                        lines.push(Line::from(Span::styled(
                            format!("  │ {l}"),
                            Style::default().fg(palette.red),
                        )));
                    } else if looks_like_diff {
                        lines.push(Line::from(vec![
                            Span::styled("  │ ", muted_style()),
                            highlight_diff_line(l, palette),
                        ]));
                    } else {
                        lines.push(Line::from(Span::styled(format!("  │ {l}"), muted_style())));
                    }
                }
            }
            lines.push(Line::raw(""));
        }
        TranscriptItem::ToolDeclined { kind, command } => {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{} ", kind.name()),
                    Style::default()
                        .fg(palette.yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" DECLINED ", badge_style(palette.yellow)),
            ]));
            let prefix = match kind {
                ToolKind::Bash => "  $ ",
                ToolKind::ExecuteCode => "  >>> ",
            };
            lines.push(Line::from(Span::styled(
                format!("{prefix}{command}"),
                muted_style(),
            )));
            lines.push(Line::raw(""));
        }
        TranscriptItem::ToolBlocked {
            kind,
            command,
            reason,
        } => {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{} ", kind.name()),
                    Style::default()
                        .fg(palette.yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" BLOCKED (PLAN) ", badge_style(palette.blue)),
            ]));
            let prefix = match kind {
                ToolKind::Bash => "  $ ",
                ToolKind::ExecuteCode => "  >>> ",
            };
            lines.push(Line::from(Span::styled(
                format!("{prefix}{command}"),
                Style::default().fg(palette.blue),
            )));
            lines.push(Line::from(Span::styled(
                format!("    Reason: {reason}"),
                Style::default()
                    .fg(palette.blue)
                    .add_modifier(Modifier::DIM),
            )));
            lines.push(Line::raw(""));
        }
        TranscriptItem::Compacted { before, after } => {
            lines.push(Line::from(Span::styled(
                format!("── Context compacted: {before} → {after} messages ──"),
                Style::default()
                    .fg(palette.magenta)
                    .add_modifier(Modifier::DIM),
            )));
            lines.push(Line::raw(""));
        }
        TranscriptItem::System(text) => {
            for (idx, l) in text.lines().enumerate() {
                let prefix = if idx == 0 { "⚡ " } else { "   " };
                lines.push(Line::from(Span::styled(
                    format!("{prefix}{l}"),
                    muted_style(),
                )));
            }
            lines.push(Line::raw(""));
        }
        TranscriptItem::Error(text) => {
            let border_style = Style::default().fg(palette.red);
            let box_rule = "─".repeat(rule_width.saturating_sub(14).clamp(4, 48));
            lines.push(Line::from(vec![
                Span::styled("┌─ ", border_style),
                Span::styled(" ⚠ ERROR ", badge_style(palette.red)),
                Span::styled(format!(" {box_rule}"), border_style),
            ]));
            for l in text.lines() {
                lines.push(Line::from(vec![
                    Span::styled("│ ", border_style),
                    Span::styled(
                        l.to_string(),
                        Style::default()
                            .fg(palette.red)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]));
            }
            if let Some(hint) = suggest_error_remediation(text) {
                lines.push(Line::from(vec![
                    Span::styled("│ ", border_style),
                    Span::styled(
                        format!("💡 Try: {hint}"),
                        Style::default()
                            .fg(palette.cyan)
                            .add_modifier(Modifier::ITALIC),
                    ),
                ]));
            }
            lines.push(Line::from(Span::styled(
                format!("└{}", "─".repeat(rule_width.min(48))),
                border_style,
            )));
            lines.push(Line::raw(""));
        }
    }
}

fn append_streaming_lines(
    lines: &mut Vec<Line<'static>>,
    reasoning: &str,
    content: &str,
    width: u16,
    palette: &Palette,
) {
    if reasoning.is_empty() && content.is_empty() {
        return;
    }
    if !reasoning.is_empty() {
        for l in reasoning.lines() {
            lines.push(Line::from(Span::styled(
                format!(" {l}"),
                muted_style().add_modifier(Modifier::ITALIC),
            )));
        }
        if !content.is_empty() {
            lines.push(Line::raw(""));
        }
    }
    if !content.is_empty() {
        let mut md_lines = render_markdown(content, width.saturating_sub(2), palette);
        if content.ends_with('\n') || md_lines.is_empty() {
            md_lines.push(Line::raw(""));
        }
        let last_idx = md_lines.len().saturating_sub(1);
        for (idx, mut md_line) in md_lines.into_iter().enumerate() {
            md_line.spans.insert(0, Span::raw(" "));
            if idx == last_idx {
                md_line
                    .spans
                    .push(Span::styled("▌", Style::default().fg(palette.cyan)));
            }
            lines.push(md_line);
        }
    } else {
        lines.push(Line::from(Span::styled(
            " ▌",
            Style::default().fg(palette.cyan),
        )));
    }
    lines.push(Line::raw(""));
}

fn format_command_preview(cmd: &str, max_chars: usize) -> String {
    let mut lines = cmd.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or("");
    let has_more_lines = lines.next().is_some();
    let char_count = first.chars().count();
    if char_count > max_chars {
        let truncated: String = first.chars().take(max_chars).collect();
        format!("{truncated}…")
    } else if has_more_lines {
        format!("{first}…")
    } else {
        first.to_string()
    }
}

fn append_status_lines(
    lines: &mut Vec<Line<'static>>,
    status: &AgentStatus,
    started_at: Option<Instant>,
    spinner_tick: usize,
    live_tool_output: &VecDeque<String>,
    live_tool_partial: &str,
    palette: &Palette,
) {
    let spinner = SPINNER_FRAMES[spinner_tick % SPINNER_FRAMES.len()];
    let elapsed_suffix = started_at
        .map(|t| t.elapsed().as_millis() as u64)
        .filter(|&ms| ms >= 1_000)
        .map(|ms| format!(" ({})", format_duration_ms(ms)))
        .unwrap_or_default();
    let status_line = match status {
        AgentStatus::Idle => return,
        AgentStatus::Thinking => Line::from(Span::styled(
            format!("{spinner} Thinking...{elapsed_suffix}"),
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )),
        AgentStatus::Streaming => Line::from(Span::styled(
            format!("{spinner} Streaming...{elapsed_suffix}"),
            Style::default()
                .fg(palette.green)
                .add_modifier(Modifier::BOLD),
        )),
        AgentStatus::AwaitingApproval => Line::from(Span::styled(
            "? Awaiting Approval",
            Style::default()
                .fg(palette.yellow)
                .add_modifier(Modifier::BOLD),
        )),
        AgentStatus::Executing(kind, cmd) => {
            let preview = format_command_preview(cmd, 80);
            Line::from(vec![
                Span::styled(
                    format!("{spinner} {}{elapsed_suffix}: ", kind.name()),
                    Style::default()
                        .fg(palette.magenta)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(preview, Style::default().fg(palette.yellow)),
            ])
        }
    };
    lines.push(status_line);

    if matches!(status, AgentStatus::Executing(_, _)) {
        for out_line in live_tool_output {
            lines.push(Line::from(Span::styled(
                format!("  │ {}", truncate_preview(out_line, 100)),
                muted_style(),
            )));
        }
        let partial_trimmed = live_tool_partial.trim_end_matches('\r');
        if !partial_trimmed.trim().is_empty() {
            lines.push(Line::from(Span::styled(
                format!("  │ {}", truncate_preview(partial_trimmed, 100)),
                muted_style(),
            )));
        }
    }
}
