use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme::Palette;

use super::inline::parse_inline_spans;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ColumnAlign {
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
                (false, true) => ColumnAlign::Right,
                _ => ColumnAlign::Left,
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

pub(super) fn render_table(
    lines: &mut Vec<Line<'static>>,
    header: &[String],
    alignments: &[ColumnAlign],
    body: &[Vec<String>],
    palette: &Palette,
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
            parse_inline_spans(text, header_style, palette)
        })
        .collect();

    let parsed_body: Vec<Vec<Vec<Span<'static>>>> = body
        .iter()
        .map(|row| {
            (0..num_cols)
                .map(|c| {
                    let text = row.get(c).map(String::as_str).unwrap_or("");
                    parse_inline_spans(text, Style::default(), palette)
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

    let make_row = |cells: &[Vec<Span<'static>>]| -> Line<'static> {
        let mut row_spans: Vec<Span<'static>> = vec![Span::styled("│", border_style)];
        for (c, cell_spans) in cells.iter().enumerate() {
            let cell_w = spans_display_width(cell_spans);
            let pad = col_widths[c].saturating_sub(cell_w);
            let align = alignments.get(c).copied().unwrap_or(ColumnAlign::Left);
            let (pad_left, pad_right) = match align {
                ColumnAlign::Left => (0, pad),
                ColumnAlign::Right => (pad, 0),
                ColumnAlign::Center => (pad / 2, pad - pad / 2),
            };

            row_spans.push(Span::raw(" ".repeat(1 + pad_left)));
            row_spans.extend(cell_spans.iter().cloned());
            row_spans.push(Span::raw(" ".repeat(1 + pad_right)));
            row_spans.push(Span::styled("│", border_style));
        }
        Line::from(row_spans)
    };

    lines.push(make_border("┌", "┬", "┐"));
    lines.push(make_row(&parsed_header));
    lines.push(make_border("├", "┼", "┤"));
    for row in &parsed_body {
        lines.push(make_row(row));
    }
    lines.push(make_border("└", "┴", "┘"));
}

fn spans_display_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}
