use ratatui::style::Style;
use ratatui::text::{Line, Span};

pub(super) fn highlight_line_matches(
    line: &mut Line<'static>,
    needle_lower: &str,
    hl_style: Style,
) {
    if needle_lower.is_empty() || line.spans.is_empty() {
        return;
    }

    let full_text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    let full_lower = full_text.to_ascii_lowercase();
    if !full_lower.contains(needle_lower) {
        return;
    }

    // Collect non-overlapping [start, end) byte ranges in `full_text`.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut search_from = 0usize;
    while let Some(rel) = full_lower[search_from..].find(needle_lower) {
        let start = search_from + rel;
        let end = start + needle_lower.len();
        if !full_text.is_char_boundary(start) || !full_text.is_char_boundary(end) {
            break;
        }
        ranges.push((start, end));
        search_from = end;
    }
    if ranges.is_empty() {
        return;
    }

    let mut new_spans: Vec<Span<'static>> = Vec::with_capacity(line.spans.len() + ranges.len());
    let mut span_offset = 0usize;
    let mut range_idx = 0usize;

    for span in std::mem::take(&mut line.spans) {
        let text = span.content.as_ref();
        let span_start = span_offset;
        let span_end = span_start + text.len();
        span_offset = span_end;

        while range_idx < ranges.len() && ranges[range_idx].1 <= span_start {
            range_idx += 1;
        }

        if range_idx >= ranges.len() || ranges[range_idx].0 >= span_end {
            new_spans.push(span);
            continue;
        }

        let base_style = span.style;
        let mut cursor = 0usize;
        let mut r = range_idx;
        while r < ranges.len() && ranges[r].0 < span_end {
            let local_start = ranges[r].0.saturating_sub(span_start);
            let local_end = ranges[r].1.min(span_end) - span_start;
            if text.is_char_boundary(local_start) && text.is_char_boundary(local_end) {
                if local_start > cursor {
                    new_spans.push(Span::styled(
                        text[cursor..local_start].to_string(),
                        base_style,
                    ));
                }
                if local_end > local_start {
                    new_spans.push(Span::styled(
                        text[local_start..local_end].to_string(),
                        hl_style,
                    ));
                }
                cursor = local_end;
            }
            if ranges[r].1 <= span_end {
                r += 1;
            } else {
                break;
            }
        }
        range_idx = r;
        if cursor < text.len() && text.is_char_boundary(cursor) {
            new_spans.push(Span::styled(text[cursor..].to_string(), base_style));
        }
    }

    line.spans = new_spans;
}
