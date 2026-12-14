use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme::Palette;

use super::icons::IconMode;
use super::inline::parse_inline_spans;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ColumnAlign {
    Default,
    Left,
    Center,
    Right,
}

pub(super) fn is_table_row(trimmed: &str) -> bool {
    trimmed.contains('|')
}

pub(super) fn is_table_separator(trimmed: &str) -> bool {
    if !trimmed.contains('|') && !trimmed.contains('-') {
        return false;
    }
    let cells = split_table_row(trimmed);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let c = cell.trim();
            !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':') && c.contains('-')
        })
}

pub(super) fn parse_table_alignments(trimmed: &str) -> Vec<ColumnAlign> {
    split_table_row(trimmed)
        .into_iter()
        .map(|cell| {
            let c = cell.trim();
            let left = c.starts_with(':');
            let right = c.ends_with(':');
            match (left, right) {
                (true, true) => ColumnAlign::Center,
                (true, false) => ColumnAlign::Left,
                (false, true) => ColumnAlign::Right,
                (false, false) => ColumnAlign::Default,
            }
        })
        .collect()
}

pub(super) fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);

    let mut cells = Vec::new();
    let mut current = String::new();
    let mut in_code = false;
    let mut chars = inner.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                current.push('|');
                chars.next();
            }
            '`' => {
                in_code = !in_code;
                current.push(c);
            }
            '|' if !in_code => {
                cells.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(c),
        }
    }
    cells.push(current.trim().to_string());
    cells
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_table(
    lines: &mut Vec<Line<'static>>,
    header: &[String],
    alignments: &[ColumnAlign],
    body: &[Vec<String>],
    max_width: u16,
    palette: &Palette,
    icons: IconMode,
) {
    let num_cols = header
        .len()
        .max(alignments.len())
        .max(body.iter().map(Vec::len).max().unwrap_or(0));
    if num_cols == 0 {
        return;
    }

    let header_style = Style::default()
        .fg(palette.cyan)
        .add_modifier(Modifier::BOLD);
    let border_style = Style::default().add_modifier(Modifier::DIM);

    let parsed_header: Vec<Vec<Span<'static>>> = (0..num_cols)
        .map(|c| {
            let text = header.get(c).map(String::as_str).unwrap_or("");
            parse_inline_spans(text, header_style, palette, icons)
        })
        .collect();

    let parsed_body: Vec<Vec<Vec<Span<'static>>>> = body
        .iter()
        .map(|row| {
            (0..num_cols)
                .map(|c| {
                    let text = row.get(c).map(String::as_str).unwrap_or("");
                    parse_inline_spans(text, Style::default(), palette, icons)
                })
                .collect()
        })
        .collect();

    let mut col_widths: Vec<usize> = vec![1; num_cols];
    for (c, spans) in parsed_header.iter().enumerate() {
        col_widths[c] = col_widths[c].max(spans_display_width(spans));
    }
    for row in &parsed_body {
        for (c, spans) in row.iter().enumerate() {
            col_widths[c] = col_widths[c].max(spans_display_width(spans));
        }
    }

    if max_width > 0 {
        clamp_column_widths(&mut col_widths, max_width as usize);
    }

    let make_border = |left: &str, mid: &str, right: &str| -> Line<'static> {
        let mut s = String::from(left);
        for (idx, &w) in col_widths.iter().enumerate() {
            s.push_str(&"─".repeat(w + 2));
            if idx + 1 < num_cols {
                s.push_str(mid);
            }
        }
        s.push_str(right);
        Line::from(Span::styled(s, border_style))
    };

    let make_header_separator = || -> Line<'static> {
        let mut s = String::from("├");
        for (idx, &w) in col_widths.iter().enumerate() {
            let align = alignments.get(idx).copied().unwrap_or(ColumnAlign::Default);
            match align {
                ColumnAlign::Left => {
                    s.push('━');
                    s.push_str(&"─".repeat(w + 1));
                }
                ColumnAlign::Right => {
                    s.push_str(&"─".repeat(w + 1));
                    s.push('━');
                }
                ColumnAlign::Center => {
                    s.push('━');
                    s.push_str(&"─".repeat(w));
                    s.push('━');
                }
                ColumnAlign::Default => {
                    s.push_str(&"─".repeat(w + 2));
                }
            }
            if idx + 1 < num_cols {
                s.push('┼');
            }
        }
        s.push('┤');
        Line::from(Span::styled(s, border_style))
    };

    let make_row = |cells: &[Vec<Span<'static>>]| -> Line<'static> {
        let mut row_spans: Vec<Span<'static>> = vec![Span::styled("│", border_style)];
        for (c, cell_spans) in cells.iter().enumerate() {
            let truncated = truncate_spans(cell_spans, col_widths[c]);
            let cell_w = spans_display_width(&truncated);
            let pad = col_widths[c].saturating_sub(cell_w);
            let align = alignments.get(c).copied().unwrap_or(ColumnAlign::Default);
            let (pad_left, pad_right) = match align {
                ColumnAlign::Default | ColumnAlign::Left => (0, pad),
                ColumnAlign::Right => (pad, 0),
                ColumnAlign::Center => (pad / 2, pad - pad / 2),
            };

            row_spans.push(Span::raw(" ".repeat(1 + pad_left)));
            row_spans.extend(truncated);
            row_spans.push(Span::raw(" ".repeat(1 + pad_right)));
            row_spans.push(Span::styled("│", border_style));
        }
        Line::from(row_spans)
    };

    lines.push(make_border("┌", "┬", "┐"));
    lines.push(make_row(&parsed_header));
    lines.push(make_header_separator());
    for row in &parsed_body {
        lines.push(make_row(row));
    }
    lines.push(make_border("└", "┴", "┘"));
}

fn clamp_column_widths(col_widths: &mut [usize], max_width: usize) {
    let num_cols = col_widths.len();
    let overhead = num_cols * 3 + 1;
    let avail = max_width.saturating_sub(overhead);
    if avail < num_cols {
        for w in col_widths.iter_mut() {
            *w = 1;
        }
        return;
    }

    let mut total: usize = col_widths.iter().sum();
    while total > avail {
        let Some((widest_idx, &widest)) = col_widths.iter().enumerate().max_by_key(|&(_, &w)| w)
        else {
            break;
        };
        if widest <= 1 {
            break;
        }
        col_widths[widest_idx] -= 1;
        total -= 1;
    }
}

fn truncate_spans(spans: &[Span<'static>], max_w: usize) -> Vec<Span<'static>> {
    if spans_display_width(spans) <= max_w {
        return spans.to_vec();
    }
    if max_w == 0 {
        return Vec::new();
    }
    if max_w == 1 {
        let style = spans.first().map(|s| s.style).unwrap_or_default();
        return vec![Span::styled("…", style)];
    }

    let budget = max_w - 1;
    let mut used = 0usize;
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut last_style = Style::default();

    for span in spans {
        last_style = span.style;
        let sw = span.width();
        if used + sw <= budget {
            out.push(span.clone());
            used += sw;
            continue;
        }

        let remaining = budget.saturating_sub(used);
        if remaining > 0 {
            let mut slice_end = 0usize;
            let mut acc_w = 0usize;
            for (byte_idx, ch) in span.content.char_indices() {
                let cw = Span::raw(ch.to_string()).width();
                if acc_w + cw > remaining {
                    break;
                }
                acc_w += cw;
                slice_end = byte_idx + ch.len_utf8();
            }
            if slice_end > 0 {
                out.push(Span::styled(
                    span.content[..slice_end].to_string(),
                    span.style,
                ));
            }
        }
        break;
    }

    out.push(Span::styled("…", last_style));
    out
}

fn spans_display_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}
