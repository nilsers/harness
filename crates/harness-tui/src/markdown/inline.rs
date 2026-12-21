#![allow(clippy::unwrap_used, clippy::expect_used)]

use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use crate::theme::Palette;

use super::icons::{footnote_icon, link_icon, IconMode, LinkIconKind};

pub(super) fn parse_inline_spans(
    text: &str,
    base_style: Style,
    palette: &Palette,
    icons: IconMode,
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

        if rest.starts_with('`') {
            let tick_count = rest.bytes().take_while(|&b| b == b'`').count();
            if let Some(end_rel) = find_closing_backticks(&rest[tick_count..], tick_count) {
                flush_plain(&mut plain, &mut spans);
                let mut code = &rest[tick_count..tick_count + end_rel];
                if code.len() >= 2
                    && code.starts_with(' ')
                    && code.ends_with(' ')
                    && !code.bytes().all(|b| b == b' ')
                {
                    code = &code[1..code.len() - 1];
                }
                spans.push(Span::styled(
                    code.to_string(),
                    base_style.fg(palette.magenta).bg(palette.inline_code_bg),
                ));
                i += tick_count + end_rel + tick_count;
                continue;
            }
            plain.push_str(&rest[..tick_count]);
            i += tick_count;
            continue;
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
                        icons,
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
                        icons,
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
                        icons,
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
                            icons,
                        ));
                        i = after_idx;
                        continue;
                    }
                }
            }
        }

        if let Some(after_open) = rest.strip_prefix("![") {
            if let Some(close_bracket) = after_open.find("](") {
                let alt = &after_open[..close_bracket];
                if !alt.contains('[') && !alt.contains(']') {
                    let after_mid = &after_open[close_bracket + 2..];
                    if let Some(close_paren) = after_mid.find(')') {
                        flush_plain(&mut plain, &mut spans);
                        let url = &after_mid[..close_paren];
                        let display = if !alt.is_empty() {
                            alt
                        } else if !url.is_empty() {
                            url
                        } else {
                            "image"
                        };
                        let icon = link_icon(LinkIconKind::Image, icons);
                        let link_style = base_style
                            .fg(palette.blue)
                            .add_modifier(Modifier::UNDERLINED);
                        spans.push(Span::styled(format!("{icon}{display}"), link_style));
                        i += 2 + close_bracket + 2 + close_paren + 1;
                        continue;
                    }
                }
            }
        }

        if let Some(after_open) = rest.strip_prefix("[[") {
            if let Some(close_rel) = after_open.find("]]") {
                let inner = &after_open[..close_rel];
                if !inner.is_empty() && !inner.contains('[') && !inner.contains(']') {
                    flush_plain(&mut plain, &mut spans);
                    let display = match inner.split_once('|') {
                        Some((_, alias)) if !alias.trim().is_empty() => alias.trim(),
                        Some((page, _)) => page.trim(),
                        None => inner.trim(),
                    };
                    let formatted = match icons {
                        IconMode::Nerd => {
                            format!("{}{display}", link_icon(LinkIconKind::Wiki, icons))
                        }
                        IconMode::Unicode => format!("⟦{display}⟧"),
                    };
                    spans.push(Span::styled(
                        formatted,
                        base_style
                            .fg(palette.cyan)
                            .add_modifier(Modifier::UNDERLINED),
                    ));
                    i += 2 + close_rel + 2;
                    continue;
                }
            }
        }

        if let Some(after_open) = rest.strip_prefix('[') {
            if let Some(close_bracket) = after_open.find("](") {
                let label = &after_open[..close_bracket];
                if !label.contains('[') && !label.contains(']') {
                    let after_mid = &after_open[close_bracket + 2..];
                    if let Some(close_paren) = after_mid.find(')') {
                        flush_plain(&mut plain, &mut spans);
                        let url = &after_mid[..close_paren];
                        let icon_kind = classify_url(url);
                        let icon = link_icon(icon_kind, icons);
                        let link_style = base_style
                            .fg(palette.blue)
                            .add_modifier(Modifier::UNDERLINED);
                        spans.push(Span::styled(format!("{icon}{label}"), link_style));
                        if !url.is_empty() && url != label {
                            spans.push(Span::styled(
                                format!(" ({url})"),
                                base_style.add_modifier(Modifier::DIM),
                            ));
                        }
                        i += 1 + close_bracket + 2 + close_paren + 1;
                        continue;
                    }
                }
            }
        }

        if rest.starts_with('<') {
            if let Some(close_rel) = rest.find('>') {
                let inner = &rest[1..close_rel];
                if !inner.is_empty()
                    && !inner.contains('<')
                    && !inner.contains(char::is_whitespace)
                    && !inner.contains('[')
                {
                    if let Some(kind) = autolink_kind(inner) {
                        flush_plain(&mut plain, &mut spans);
                        let icon = link_icon(kind, icons);
                        let link_style = base_style
                            .fg(palette.blue)
                            .add_modifier(Modifier::UNDERLINED);
                        spans.push(Span::styled(format!("{icon}{inner}"), link_style));
                        i += close_rel + 1;
                        continue;
                    }
                }
            }
        }

        if rest.starts_with("[^") && rest.len() > 3 {
            if let Some(close_bracket) = rest.find(']') {
                let label = &rest[2..close_bracket];
                let valid = !label.is_empty()
                    && !label.contains('[')
                    && !label.contains(']')
                    && !label.contains(char::is_whitespace);
                if valid {
                    flush_plain(&mut plain, &mut spans);
                    let footnote_style = base_style.fg(palette.cyan).add_modifier(Modifier::BOLD);
                    spans.push(Span::styled(
                        format!("{}{}", footnote_icon(icons), to_superscript(label)),
                        footnote_style,
                    ));
                    i += close_bracket + 1;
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

fn find_closing_backticks(s: &str, expected: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            if i - start == expected {
                return Some(start);
            }
        } else {
            i += 1;
        }
    }
    None
}

fn classify_url(url: &str) -> LinkIconKind {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("mailto:") {
        LinkIconKind::Email
    } else if lower.starts_with("http://") || lower.starts_with("https://") {
        LinkIconKind::Web
    } else {
        LinkIconKind::Hyperlink
    }
}

fn autolink_kind(inner: &str) -> Option<LinkIconKind> {
    let lower = inner.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(LinkIconKind::Web)
    } else if is_email(inner) {
        Some(LinkIconKind::Email)
    } else {
        None
    }
}

fn is_email(inner: &str) -> bool {
    let Some((local, domain)) = inner.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return false;
    }
    let Some((label, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    !label.is_empty() && tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic())
}

fn to_superscript(label: &str) -> String {
    let mut out = String::new();
    for ch in label.chars() {
        match ch {
            '0'..='9' => out.push(match ch {
                '0' => '⁰',
                '1' => '¹',
                '2' => '²',
                '3' => '³',
                '4' => '⁴',
                '5' => '⁵',
                '6' => '⁶',
                '7' => '⁷',
                '8' => '⁸',
                '9' => '⁹',
                _ => '·',
            }),
            'a'..='z' => out.push(match ch {
                'a' => 'ᵃ',
                'b' => 'ᵇ',
                'c' => 'ᶜ',
                'd' => 'ᵈ',
                'e' => 'ᵉ',
                'f' => 'ᶠ',
                'g' => 'ᵍ',
                'h' => 'ʰ',
                'i' => 'ⁱ',
                'j' => 'ʲ',
                'k' => 'ᵏ',
                'l' => 'ˡ',
                'm' => 'ᵐ',
                'n' => 'ⁿ',
                'o' => 'ᵒ',
                'p' => 'ᵖ',
                'r' => 'ʳ',
                's' => 'ˢ',
                't' => 'ᵗ',
                'u' => 'ᵘ',
                'v' => 'ᵛ',
                'w' => 'ʷ',
                'x' => 'ˣ',
                'y' => 'ʸ',
                'z' => 'ᶻ',
                _ => '·',
            }),
            'A'..='Z' => out.push('·'),
            _ => out.push('·'),
        }
    }
    out
}
