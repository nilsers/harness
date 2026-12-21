mod callout;
mod highlight;
mod icons;
mod inline;
mod table;
#[cfg(test)]
mod tests;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme::Palette;
use callout::{parse_callout_header, CalloutTone};
pub(crate) use highlight::highlight_diff_line;
use highlight::{classify_lang, highlight_code_line_with_kind, lang_badge_color};
pub use highlight::{highlight_input_code_line, LangKind};
pub use icons::IconMode;
use icons::{bullet_icon, checkbox_icon, heading_icon, lang_icon, CheckboxKind};
use inline::parse_inline_spans;
use table::{
    is_table_row, is_table_separator, parse_table_alignments, render_table, split_table_row,
};

pub fn render_markdown(
    text: &str,
    width: u16,
    palette: &Palette,
    icons: IconMode,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut active_fence: Option<(char, usize)> = None;
    let mut code_block_lang = String::new();
    let mut code_block_info = String::new();
    let mut code_block_lines: Vec<String> = Vec::new();
    let mut active_callout: Option<(usize, CalloutTone)> = None;

    let raw_lines: Vec<&str> = text.lines().collect();
    let mut idx = 0;

    while idx < raw_lines.len() {
        let line_text = raw_lines[idx];
        let trimmed_start = line_text.trim_start();

        if let Some((fence_ch, fence_len)) = active_fence {
            if is_closing_fence(trimmed_start, fence_ch, fence_len) {
                flush_code_block(
                    &mut lines,
                    &code_block_lang,
                    &code_block_info,
                    &code_block_lines,
                    true,
                    width,
                    palette,
                    icons,
                );
                code_block_lines.clear();
                code_block_lang.clear();
                code_block_info.clear();
                active_fence = None;
            } else {
                code_block_lines.push(line_text.to_string());
            }
            idx += 1;
            continue;
        }

        if let Some((fence_ch, fence_len, lang, lang_info)) = parse_opening_fence(trimmed_start) {
            active_callout = None;
            active_fence = Some((fence_ch, fence_len));
            code_block_lang = lang.to_string();
            code_block_info = lang_info.to_string();
            idx += 1;
            continue;
        }

        if idx + 1 < raw_lines.len()
            && is_table_row(trimmed_start)
            && is_table_separator(raw_lines[idx + 1].trim())
        {
            active_callout = None;
            let header_cells = split_table_row(trimmed_start);
            let alignments = parse_table_alignments(raw_lines[idx + 1].trim());
            idx += 2;
            let mut body_rows: Vec<Vec<String>> = Vec::new();
            while idx < raw_lines.len() {
                let row_trimmed = raw_lines[idx].trim();
                if row_trimmed.is_empty() || !is_table_row(row_trimmed) {
                    break;
                }
                body_rows.push(split_table_row(row_trimmed));
                idx += 1;
            }
            render_table(
                &mut lines,
                &header_cells,
                &alignments,
                &body_rows,
                width,
                palette,
                icons,
            );
            continue;
        }

        let trimmed = trimmed_start.trim_end();
        if trimmed.is_empty() {
            active_callout = None;
            lines.push(Line::raw(""));
            idx += 1;
            continue;
        }

        if let Some((level, rest)) = parse_atx_heading(trimmed) {
            active_callout = None;
            lines.push(render_heading(level, rest, palette, icons));
            idx += 1;
            continue;
        }

        if is_horizontal_rule(trimmed) {
            active_callout = None;
            let rule_len = (width as usize).max(1);
            lines.push(Line::from(Span::styled(
                "─".repeat(rule_len),
                Style::default().add_modifier(Modifier::DIM),
            )));
            idx += 1;
            continue;
        }

        let indent_cols = leading_indent_cols(line_text);
        let spaces = " ".repeat(indent_cols);

        if let Some((depth, content)) = parse_blockquote_line(trimmed_start) {
            if let Some((spec, custom_title)) = parse_callout_header(content) {
                active_callout = Some((depth, spec.tone));
                let color = spec.tone.color(palette);
                let title = custom_title.unwrap_or(spec.default_title);
                let mut spans = build_quote_bars(&spaces, depth, Some((depth, color)), palette);
                spans.push(Span::styled(
                    format!("{}{title}", spec.icon(icons)),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ));
                lines.push(Line::from(spans));
            } else {
                let callout_override = active_callout.and_then(|(c_depth, tone)| {
                    if depth >= c_depth {
                        Some((c_depth, tone.color(palette)))
                    } else {
                        None
                    }
                });
                if callout_override.is_none() {
                    active_callout = None;
                }
                let mut spans = build_quote_bars(&spaces, depth, callout_override, palette);
                if !content.is_empty() {
                    let quote_style = Style::default().add_modifier(Modifier::ITALIC);
                    spans.extend(parse_inline_spans(content, quote_style, palette, icons));
                }
                lines.push(Line::from(spans));
            }
            idx += 1;
            continue;
        }

        active_callout = None;

        if let Some(content) = trimmed_start
            .strip_prefix("- ")
            .or_else(|| trimmed_start.strip_prefix("* "))
            .or_else(|| trimmed_start.strip_prefix("+ "))
        {
            if let Some((cb_kind, cb_rest)) = parse_task_checkbox(content) {
                let (cb_style, text_style) = checkbox_styles(cb_kind, palette);
                let mut spans = vec![
                    Span::raw(spaces),
                    Span::styled(checkbox_icon(cb_kind, icons), cb_style),
                ];
                spans.extend(parse_inline_spans(cb_rest, text_style, palette, icons));
                lines.push(Line::from(spans));
            } else {
                let depth = indent_cols / 2;
                let mut spans = vec![Span::styled(
                    format!("{spaces}{} ", bullet_icon(depth)),
                    Style::default().fg(palette.cyan),
                )];
                spans.extend(parse_inline_spans(
                    content,
                    Style::default(),
                    palette,
                    icons,
                ));
                lines.push(Line::from(spans));
            }
            idx += 1;
            continue;
        }

        if let Some((num, marker, content)) = split_ordered_list(trimmed_start) {
            let mut spans = vec![Span::styled(
                format!("{spaces}{num}{marker} "),
                Style::default().fg(palette.magenta),
            )];
            spans.extend(parse_inline_spans(
                content,
                Style::default(),
                palette,
                icons,
            ));
            lines.push(Line::from(spans));
            idx += 1;
            continue;
        }

        // Plain paragraph line: check if the next line is a Setext heading underline (=== or ---).
        if idx + 1 < raw_lines.len() {
            if let Some(level) = parse_setext_underline(raw_lines[idx + 1]) {
                lines.push(render_heading(level, trimmed, palette, icons));
                idx += 2;
                continue;
            }
        }

        let mut spans = Vec::new();
        if !spaces.is_empty() {
            spans.push(Span::raw(spaces));
        }
        spans.extend(parse_inline_spans(
            trimmed_start,
            Style::default(),
            palette,
            icons,
        ));
        lines.push(Line::from(spans));
        idx += 1;
    }

    if active_fence.is_some() {
        flush_code_block(
            &mut lines,
            &code_block_lang,
            &code_block_info,
            &code_block_lines,
            false,
            width,
            palette,
            icons,
        );
    }

    lines
}

fn render_heading(level: usize, rest: &str, palette: &Palette, icons: IconMode) -> Line<'static> {
    let idx = level.saturating_sub(1).min(5);
    let fg = palette.heading_fg[idx];
    let bg = palette.heading_bg[idx];
    let style = Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD);
    let indent = " ".repeat(level);
    let mut spans = vec![
        Span::styled(indent, style),
        Span::styled(heading_icon(level, icons), style),
    ];
    spans.extend(parse_inline_spans(rest, style, palette, icons));
    Line::from(spans).style(Style::default().bg(bg))
}

#[allow(clippy::too_many_arguments)]
fn flush_code_block(
    lines: &mut Vec<Line<'static>>,
    lang: &str,
    lang_info: &str,
    code_lines: &[String],
    closed: bool,
    width: u16,
    palette: &Palette,
    icons: IconMode,
) {
    let full_width = (width as usize).max(1);
    let has_code_bg = palette.code_bg != Color::Reset;
    let code_bg_style = if has_code_bg {
        Style::default().bg(palette.code_bg)
    } else {
        Style::default()
    };
    let disable_bg = !has_code_bg || classify_lang(lang) == LangKind::Diff;
    let bg_style = if disable_bg {
        Style::default()
    } else {
        code_bg_style
    };
    let cap_style = if has_code_bg {
        Style::default().fg(palette.code_bg)
    } else {
        Style::default().add_modifier(Modifier::DIM)
    };

    if !lang.is_empty() {
        let icon = lang_icon(lang, icons);
        let header_text = if lang_info.is_empty() {
            format!("  {icon}{lang} ")
        } else {
            format!("  {icon}{lang} {lang_info} ")
        };
        let mut badge_style = Style::default()
            .fg(lang_badge_color(lang, palette))
            .add_modifier(Modifier::BOLD);
        if has_code_bg {
            badge_style = badge_style.bg(palette.code_bg);
        }
        let badge_span = Span::styled(header_text, badge_style);
        let badge_w = badge_span.width();
        let mut top_spans = vec![badge_span];
        if full_width > badge_w {
            if has_code_bg {
                top_spans.push(Span::styled(
                    " ".repeat(full_width - badge_w),
                    code_bg_style,
                ));
            } else {
                top_spans.push(Span::styled("─".repeat(full_width - badge_w), cap_style));
            }
        }
        lines.push(Line::from(top_spans).style(code_bg_style));
    } else if has_code_bg {
        lines.push(Line::from(Span::styled("▄".repeat(full_width), cap_style)));
    } else {
        lines.push(Line::from(Span::styled("─".repeat(full_width), cap_style)));
    }

    let lang_kind = classify_lang(lang);
    for code_line in code_lines {
        let mut spans = vec![Span::styled("  ", bg_style)];
        spans.extend(highlight_code_line_with_kind(
            code_line,
            lang_kind,
            palette,
            if disable_bg {
                None
            } else {
                Some(palette.code_bg)
            },
        ));
        lines.push(Line::from(spans).style(bg_style));
    }

    if closed {
        let bottom_char = if has_code_bg { "▀" } else { "─" };
        lines.push(Line::from(Span::styled(
            bottom_char.repeat(full_width),
            cap_style,
        )));
    }
}

fn parse_opening_fence(trimmed_start: &str) -> Option<(char, usize, &str, &str)> {
    let first = trimmed_start.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let fence_len = trimmed_start
        .bytes()
        .take_while(|&b| b == first as u8)
        .count();
    if fence_len < 3 {
        return None;
    }
    let info = trimmed_start[fence_len..].trim();
    if first == '`' && info.contains('`') {
        return None;
    }
    let mut parts = info.split_whitespace();
    let lang = parts.next().unwrap_or("");
    let rest = info[lang.len()..].trim();
    Some((first, fence_len, lang, rest))
}

fn is_closing_fence(trimmed_start: &str, fence_ch: char, min_len: usize) -> bool {
    let count = trimmed_start
        .bytes()
        .take_while(|&b| b == fence_ch as u8)
        .count();
    count >= min_len && trimmed_start[count..].trim().is_empty()
}

fn parse_atx_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &trimmed[hashes..];
    if !after.is_empty() && !after.starts_with(' ') && !after.starts_with('\t') {
        return None;
    }
    let mut content = after.trim();
    // Strip optional closing ATX hashes preceded by whitespace.
    let without_end_hashes = content.trim_end_matches('#');
    if without_end_hashes.len() < content.len()
        && (without_end_hashes.is_empty() || without_end_hashes.ends_with([' ', '\t']))
    {
        content = without_end_hashes.trim_end();
    }
    Some((hashes, content))
}

fn parse_setext_underline(line: &str) -> Option<usize> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| b == b'=') {
        Some(1)
    } else if trimmed.bytes().all(|b| b == b'-') {
        Some(2)
    } else {
        None
    }
}

fn parse_blockquote_line(trimmed_start: &str) -> Option<(usize, &str)> {
    if !trimmed_start.starts_with('>') {
        return None;
    }
    let mut depth = 0usize;
    let mut rest = trimmed_start;
    while let Some(after_gt) = rest.strip_prefix('>') {
        depth += 1;
        rest = after_gt.strip_prefix(' ').unwrap_or(after_gt);
    }
    Some((depth, rest))
}

fn build_quote_bars(
    spaces: &str,
    depth: usize,
    callout_override: Option<(usize, Color)>,
    palette: &Palette,
) -> Vec<Span<'static>> {
    let depth_colors = [
        palette.cyan,
        palette.blue,
        palette.magenta,
        palette.green,
        palette.yellow,
        palette.red,
    ];
    let mut spans = Vec::new();
    if !spaces.is_empty() {
        spans.push(Span::raw(spaces.to_string()));
    }
    for level in 1..=depth {
        let color = match callout_override {
            Some((c_depth, c_color)) if level == c_depth => c_color,
            _ => depth_colors[(level - 1) % depth_colors.len()],
        };
        spans.push(Span::styled("▋ ", Style::default().fg(color)));
    }
    spans
}

fn parse_task_checkbox(content: &str) -> Option<(CheckboxKind, &str)> {
    let after_open = content.strip_prefix('[')?;
    let bytes = after_open.as_bytes();
    if bytes.len() < 2 || bytes[1] != b']' {
        return None;
    }
    let rest = &after_open[2..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let kind = match bytes[0] {
        b' ' => CheckboxKind::Unchecked,
        b'x' | b'X' => CheckboxKind::Checked,
        b'-' => CheckboxKind::Todo,
        b'~' => CheckboxKind::Cancelled,
        b'!' => CheckboxKind::Important,
        _ => return None,
    };
    Some((kind, rest.trim_start()))
}

fn checkbox_styles(kind: CheckboxKind, palette: &Palette) -> (Style, Style) {
    match kind {
        CheckboxKind::Unchecked => (
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::DIM),
            Style::default(),
        ),
        CheckboxKind::Checked => (
            Style::default().fg(palette.green),
            Style::default().add_modifier(Modifier::DIM),
        ),
        CheckboxKind::Todo => (Style::default().fg(palette.yellow), Style::default()),
        CheckboxKind::Cancelled => (
            Style::default().fg(palette.red).add_modifier(Modifier::DIM),
            Style::default().add_modifier(Modifier::DIM | Modifier::CROSSED_OUT),
        ),
        CheckboxKind::Important => (
            Style::default()
                .fg(palette.yellow)
                .add_modifier(Modifier::BOLD),
            Style::default(),
        ),
    }
}

fn leading_indent_cols(line: &str) -> usize {
    let mut cols = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => cols += 1,
            '\t' => cols += 4,
            _ => break,
        }
    }
    cols
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let chars: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    chars.len() >= 3 && matches!(chars[0], '-' | '*' | '_') && chars.iter().all(|&c| c == chars[0])
}

fn split_ordered_list(s: &str) -> Option<(&str, &'static str, &str)> {
    if let Some((num, content)) = split_numbered_prefix(s, ". ") {
        return Some((num, ".", content));
    }
    let (num, content) = split_numbered_prefix(s, ") ")?;
    Some((num, ")", content))
}

fn split_numbered_prefix<'a>(s: &'a str, suffix: &str) -> Option<(&'a str, &'a str)> {
    let pos = s.find(suffix)?;
    if pos == 0 {
        return None;
    }
    let prefix = &s[..pos];
    if prefix.chars().all(|c| c.is_ascii_digit()) {
        Some((prefix, &s[pos + suffix.len()..]))
    } else {
        None
    }
}
