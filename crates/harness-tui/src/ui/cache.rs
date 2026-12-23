use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};
use std::collections::BTreeMap;

use crate::markdown::IconMode;
use crate::state::{ExpansionOverride, TranscriptCache};
use crate::theme::Palette;
use harness_agent::session::TranscriptItem;

use super::streaming::append_streaming_lines;
use super::transcript_item::{
    append_transcript_item, is_read_tool_command, COLLAPSE_TOOL_THRESHOLD,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscriptRow {
    pub item_idx: Option<usize>,
    pub line_offset: usize,
}

pub(super) fn wrapped_line_height(line: &Line<'static>, wrap_width: u16) -> usize {
    if wrap_width == 0 || line.width() <= wrap_width as usize {
        return 1;
    }
    Paragraph::new(line.clone())
        .wrap(Wrap { trim: false })
        .line_count(wrap_width)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn update_committed_cache(
    cache: &mut TranscriptCache,
    items: &[TranscriptItem],
    timestamps: &[u64],
    width: u16,
    expand_details: bool,
    expanded_overrides: &BTreeMap<usize, ExpansionOverride>,
    palette: &Palette,
    icon_mode: IconMode,
) {
    let invalid = cache.palette != Some(*palette)
        || cache.icon_mode != Some(icon_mode)
        || cache.width != width
        || cache.expand_details != expand_details
        || cache.expanded_overrides != *expanded_overrides
        || items.len() < cache.rendered_count
        || cache.prefix_heights.len() != cache.lines.len() + 1
        || (cache.rendered_count > 0
            && (items.first() != cache.first_item.as_ref()
                || items.get(cache.rendered_count - 1) != cache.last_item.as_ref()));

    if invalid {
        cache.reset_committed(
            width,
            expand_details,
            expanded_overrides,
            *palette,
            icon_mode,
        );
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
        let item_expanded = match expanded_overrides.get(&item_idx) {
            Some(ExpansionOverride::Expanded) => true,
            Some(ExpansionOverride::Collapsed) => false,
            None => expand_details,
        };
        let is_collapsible = match item {
            TranscriptItem::Reasoning { .. } => true,
            TranscriptItem::ToolResult {
                kind,
                command,
                output,
                summary,
                ..
            } => {
                let total_lines = output.stdout.lines().count() + output.stderr.lines().count();
                let is_read_ok = !output.timed_out
                    && output.exit_code == Some(0)
                    && is_read_tool_command(kind, command);
                ((summary.is_some() || is_read_ok) && total_lines > 0)
                    || total_lines > COLLAPSE_TOOL_THRESHOLD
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
            icon_mode,
        );
        for (line_offset, _) in cache.lines[prev_len..].iter().enumerate() {
            cache.line_items.push((item_idx, line_offset));
        }
        for line in &cache.lines[prev_len..] {
            running_height += wrapped_line_height(line, wrap_width);
            cache.prefix_heights.push(running_height);
        }
        #[cfg(test)]
        {
            cache.items_rendered += 1;
        }
    }

    cache.generation = cache.generation.wrapping_add(1);
    cache.rendered_count = items.len();
    cache.first_item = items.first().cloned();
    cache.last_item = items.last().cloned();
}

pub(super) fn update_streaming_cache(
    cache: &mut TranscriptCache,
    reasoning: &str,
    content: &str,
    width: u16,
    palette: &Palette,
    icon_mode: IconMode,
) {
    if reasoning.is_empty() && content.is_empty() {
        if !cache.streaming_lines.is_empty()
            || !cache.streaming_reasoning.is_empty()
            || !cache.streaming_content.is_empty()
            || cache.streaming_prefix_heights.is_empty()
        {
            cache.clear_streaming(width, *palette, icon_mode);
        }
        return;
    }

    let up_to_date = cache.streaming_palette == Some(*palette)
        && cache.streaming_icon_mode == Some(icon_mode)
        && cache.streaming_width == width
        && cache.streaming_reasoning == reasoning
        && cache.streaming_content == content
        && cache.streaming_prefix_heights.len() == cache.streaming_lines.len() + 1;

    if up_to_date {
        return;
    }

    cache.streaming_width = width;
    cache.streaming_palette = Some(*palette);
    cache.streaming_icon_mode = Some(icon_mode);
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
        icon_mode,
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

pub(super) fn slice_visible_lines(
    cache: &TranscriptCache,
    status_lines: Vec<Line<'static>>,
    committed_rows: usize,
    streaming_rows: usize,
    status_rows: usize,
    view_start: usize,
    view_end: usize,
) -> (Vec<Line<'static>>, Vec<TranscriptRow>, u16) {
    if view_start >= view_end {
        return (Vec::new(), Vec::new(), 0);
    }

    let mut visible_lines: Vec<Line<'static>> = Vec::new();
    let mut rows: Vec<TranscriptRow> = Vec::new();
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
        for (idx, line) in cache.lines[s..e].iter().enumerate() {
            visible_lines.push(line.clone());
            let (item_idx, line_offset) = cache
                .line_items
                .get(s + idx)
                .copied()
                .unwrap_or((usize::MAX, idx));
            rows.push(TranscriptRow {
                item_idx: Some(item_idx),
                line_offset,
            });
        }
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
        for (idx, line) in cache.streaming_lines[s..e].iter().enumerate() {
            visible_lines.push(line.clone());
            rows.push(TranscriptRow {
                item_idx: None,
                line_offset: idx,
            });
        }
    }

    if status_rows > 0 && view_end > streaming_end {
        if !started {
            local_scroll = view_start.saturating_sub(streaming_end);
        }
        for line in status_lines {
            visible_lines.push(line);
            rows.push(TranscriptRow {
                item_idx: None,
                line_offset: 0,
            });
        }
    }

    (
        visible_lines,
        rows,
        local_scroll.min(u16::MAX as usize) as u16,
    )
}
