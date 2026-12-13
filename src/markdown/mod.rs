mod highlight;
mod inline;
mod table;
#[cfg(test)]
mod tests;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme::Palette;
use highlight::highlight_code_line;
pub(crate) use highlight::highlight_diff_line;
use inline::parse_inline_spans;
use table::{
    is_table_row, is_table_separator, parse_table_alignments, render_table, split_table_row,
};

/// Renders Markdown text into styled `ratatui` `Line<'static>`s.
/// Supports headings, bold, italic, strikethrough, inline code, links,
/// fenced code blocks, unordered/ordered lists, blockquotes, and horizontal rules.
pub fn render_markdown(text: &str, width: u16, palette: &Palette) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut in_code_block = false;
    let mut code_block_lang = String::new();
    let mut code_block_lines: Vec<String> = Vec::new();

    let raw_lines: Vec<&str> = text.lines().collect();
    let mut idx = 0;

    while idx < raw_lines.len() {
        let line_text = raw_lines[idx];
        let trimmed_start = line_text.trim_start();

        // Fenced code blocks (```lang ... ```)
        if let Some(after_fence) = trimmed_start.strip_prefix("```") {
            if in_code_block {
                flush_code_block(
                    &mut lines,
                    &code_block_lang,
                    &code_block_lines,
                    true,
                    width,
                    palette,
                );
                code_block_lines.clear();
                code_block_lang.clear();
                in_code_block = false;
            } else {
                in_code_block = true;
                code_block_lang = after_fence.trim().to_string();
            }
            idx += 1;
            continue;
        }

        if in_code_block {
            code_block_lines.push(line_text.to_string());
            idx += 1;
            continue;
        }

        // GFM pipe tables (header row + separator row + 0..N body rows)
        if idx + 1 < raw_lines.len()
            && is_table_row(trimmed_start)
            && is_table_separator(raw_lines[idx + 1].trim())
        {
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
            render_table(&mut lines, &header_cells, &alignments, &body_rows, palette);
            continue;
        }

        idx += 1;

        let trimmed = trimmed_start.trim_end();
        if trimmed.is_empty() {
            lines.push(Line::raw(""));
            continue;
        }

        let indent_len = line_text.len() - trimmed_start.len();
        let spaces = " ".repeat(indent_len);

        // Horizontal rule (---, ***, ___)
        if is_horizontal_rule(trimmed) {
            let rule_len = (width as usize).clamp(16, 60);
            lines.push(Line::from(Span::styled(
                "─".repeat(rule_len),
                Style::default().add_modifier(Modifier::DIM),
            )));
            continue;
        }

        // Headings (# .. ####)
        if let Some(rest) = trimmed_start
            .strip_prefix("#### ")
            .or_else(|| trimmed_start.strip_prefix("### "))
            .or_else(|| trimmed_start.strip_prefix("## "))
        {
            let style = Style::default()
                .fg(palette.yellow)
                .add_modifier(Modifier::BOLD);
            lines.push(Line::from(parse_inline_spans(rest, style, palette)));
            continue;
        }
        if let Some(rest) = trimmed_start.strip_prefix("# ") {
            let style = Style::default()
                .fg(palette.yellow)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
            lines.push(Line::from(parse_inline_spans(rest, style, palette)));
            continue;
        }

        // Blockquote (> ...)
        if let Some(content) = trimmed_start.strip_prefix("> ") {
            let mut spans = vec![Span::styled(
                format!("{spaces}▎ "),
                Style::default().add_modifier(Modifier::DIM),
            )];
            let quote_style = Style::default().add_modifier(Modifier::DIM | Modifier::ITALIC);
            spans.extend(parse_inline_spans(content, quote_style, palette));
            lines.push(Line::from(spans));
            continue;
        }

        // Unordered list (- , * , + )
        if let Some(content) = trimmed_start
            .strip_prefix("- ")
            .or_else(|| trimmed_start.strip_prefix("* "))
            .or_else(|| trimmed_start.strip_prefix("+ "))
        {
            let mut spans = vec![Span::styled(
                format!("{spaces}- "),
                Style::default().fg(palette.magenta),
            )];
            spans.extend(parse_inline_spans(content, Style::default(), palette));
            lines.push(Line::from(spans));
            continue;
        }

        // Ordered list (1. , 2. , ...)
        if let Some((num, content)) = split_ordered_list(trimmed_start) {
            let mut spans = vec![Span::styled(
                format!("{spaces}{num}. "),
                Style::default().fg(palette.magenta),
            )];
            spans.extend(parse_inline_spans(content, Style::default(), palette));
            lines.push(Line::from(spans));
            continue;
        }

        // Regular paragraph line with inline markdown
        let mut spans = Vec::new();
        if !spaces.is_empty() {
            spans.push(Span::raw(spaces));
        }
        spans.extend(parse_inline_spans(trimmed_start, Style::default(), palette));
        lines.push(Line::from(spans));
    }

    // Flush unclosed code block (common during live streaming)
    if in_code_block {
        flush_code_block(
            &mut lines,
            &code_block_lang,
            &code_block_lines,
            false,
            width,
            palette,
        );
    }

    lines
}

fn flush_code_block(
    lines: &mut Vec<Line<'static>>,
    lang: &str,
    code_lines: &[String],
    closed: bool,
    width: u16,
    palette: &Palette,
) {
    let label = if lang.is_empty() { "code" } else { lang };
    let chrome_style = Style::default().add_modifier(Modifier::DIM);
    let box_width = (width as usize).clamp(20, 76);
    // "┌─ [" (4) + label + "] " (2)
    let header_used = 6 + label.chars().count();
    let top_dashes = box_width.saturating_sub(header_used).max(4);
    lines.push(Line::from(vec![
        Span::styled("┌─ ", chrome_style),
        Span::styled(
            format!("[{label}]"),
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {}", "─".repeat(top_dashes)), chrome_style),
    ]));

    let show_line_nums = code_lines.len() >= 2;
    let num_width = code_lines.len().to_string().len();
    for (idx, code_line) in code_lines.iter().enumerate() {
        let mut spans = if show_line_nums {
            vec![Span::styled(
                format!("│ {:>width$} │ ", idx + 1, width = num_width),
                chrome_style,
            )]
        } else {
            vec![Span::styled("│ ", chrome_style)]
        };
        spans.extend(highlight_code_line(code_line, lang, palette));
        lines.push(Line::from(spans));
    }

    if closed {
        let bottom_dashes = box_width.saturating_sub(1).max(4);
        lines.push(Line::from(Span::styled(
            format!("└{}", "─".repeat(bottom_dashes)),
            chrome_style,
        )));
    }
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let chars: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    chars.len() >= 3 && matches!(chars[0], '-' | '*' | '_') && chars.iter().all(|&c| c == chars[0])
}

fn split_ordered_list(s: &str) -> Option<(&str, &str)> {
    let dot_pos = s.find(". ")?;
    if dot_pos == 0 {
        return None;
    }
    let prefix = &s[..dot_pos];
    if prefix.chars().all(|c| c.is_ascii_digit()) {
        Some((prefix, &s[dot_pos + 2..]))
    } else {
        None
    }
}
