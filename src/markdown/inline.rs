use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use crate::theme::Palette;

pub(super) fn parse_inline_spans(
    text: &str,
    base_style: Style,
    palette: &Palette,
) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut plain = String::new();
    let bytes = text.as_bytes();
    let len = text.len();
    let mut i = 0;

    let flush_plain = |plain: &mut String, spans: &mut Vec<Span<'static>>| {
        if !plain.is_empty() {
            spans.push(Span::styled(std::mem::take(plain), base_style));
        }
    };

    while i < len {
        let rest = &text[i..];

        if let Some(after_tick) = rest.strip_prefix('`') {
            if let Some(end_rel) = after_tick.find('`') {
                flush_plain(&mut plain, &mut spans);
                let code = &after_tick[..end_rel];
                spans.push(Span::styled(
                    code.to_string(),
                    base_style.fg(palette.magenta),
                ));
                i += 1 + end_rel + 1;
                continue;
            }
        }

        if rest.starts_with("**") || rest.starts_with("__") {
            let delim = &rest[..2];
            if let Some(end_rel) = rest[2..].find(delim) {
                if end_rel > 0 {
                    flush_plain(&mut plain, &mut spans);
                    let inner = &rest[2..2 + end_rel];
                    spans.extend(parse_inline_spans(
                        inner,
                        base_style.add_modifier(Modifier::BOLD),
                        palette,
                    ));
                    i += 2 + end_rel + 2;
                    continue;
                }
            }
        }

        if let Some(after_tilde) = rest.strip_prefix("~~") {
            if let Some(end_rel) = after_tilde.find("~~") {
                if end_rel > 0 {
                    flush_plain(&mut plain, &mut spans);
                    let inner = &after_tilde[..end_rel];
                    spans.extend(parse_inline_spans(
                        inner,
                        base_style.add_modifier(Modifier::CROSSED_OUT),
                        palette,
                    ));
                    i += 2 + end_rel + 2;
                    continue;
                }
            }
        }

        if rest.starts_with('*') && !rest.starts_with("**") {
            if let Some(end_rel) = rest[1..].find('*') {
                let inner = &rest[1..1 + end_rel];
                if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                    flush_plain(&mut plain, &mut spans);
                    spans.extend(parse_inline_spans(
                        inner,
                        base_style.add_modifier(Modifier::ITALIC),
                        palette,
                    ));
                    i += 1 + end_rel + 1;
                    continue;
                }
            }
        }

        if rest.starts_with('_') && !rest.starts_with("__") {
            let prev_is_word = i > 0 && bytes[i - 1].is_ascii_alphanumeric();
            if !prev_is_word {
                if let Some(end_rel) = rest[1..].find('_') {
                    let after_idx = i + 1 + end_rel + 1;
                    let next_is_word = after_idx < len && bytes[after_idx].is_ascii_alphanumeric();
                    let inner = &rest[1..1 + end_rel];
                    if !next_is_word
                        && !inner.is_empty()
                        && !inner.starts_with(' ')
                        && !inner.ends_with(' ')
                    {
                        flush_plain(&mut plain, &mut spans);
                        spans.extend(parse_inline_spans(
                            inner,
                            base_style.add_modifier(Modifier::ITALIC),
                            palette,
                        ));
                        i = after_idx;
                        continue;
                    }
                }
            }
        }

        if let Some(after_open) = rest.strip_prefix('[') {
            if let Some(close_bracket) = after_open.find("](") {
                let after_mid = &after_open[close_bracket + 2..];
                if let Some(close_paren) = after_mid.find(')') {
                    flush_plain(&mut plain, &mut spans);
                    let label = &after_open[..close_bracket];
                    let url = &after_mid[..close_paren];
                    let link_style = base_style
                        .fg(palette.blue)
                        .add_modifier(Modifier::UNDERLINED);
                    // OSC 8 terminal hyperlink: clickable link
                    let url_escaped = url.replace(['\x1b', '\x5c'], "");
                    let link_text = if !url.is_empty() && url != label {
                        format!("{} ({})", label, url)
                    } else {
                        label.to_string()
                    };
                    let clickable =
                        format!("\x1b]8;;{}\x1b\\{}\x1b]8;;\x1b\\", url_escaped, link_text);
                    spans.push(Span::styled(clickable, link_style));
                    i += 1 + close_bracket + 2 + close_paren + 1;
                    continue;
                }
            }
        }

        let ch = rest.chars().next().unwrap();
        plain.push(ch);
        i += ch.len_utf8();
    }

    flush_plain(&mut plain, &mut spans);
    spans
}
