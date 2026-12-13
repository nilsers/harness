use ratatui::style::Style;
use ratatui::text::{Line, Span};

pub(super) fn highlight_line_matches(
    line: &mut Line<'static>,
    needle_lower: &str,
    hl_style: Style,
) {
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
