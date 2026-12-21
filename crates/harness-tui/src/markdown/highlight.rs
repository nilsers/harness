use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::theme::Palette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LangKind {
    Diff,
    HashComment(&'static [&'static str]),
    SlashComment(&'static [&'static str]),
    Plain,
}

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while",
];

const PYTHON_KEYWORDS: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "False", "finally", "for", "from", "global", "if", "import", "in", "is",
    "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True", "try", "while",
    "with", "yield",
];

const SHELL_KEYWORDS: &[&str] = &[
    "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function", "if", "in",
    "local", "return", "then", "until", "while",
];

const JS_TS_KEYWORDS: &[&str] = &[
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "default",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "import",
    "in",
    "interface",
    "let",
    "new",
    "null",
    "of",
    "return",
    "static",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
];

const GO_KEYWORDS: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "false",
    "for",
    "func",
    "go",
    "if",
    "import",
    "interface",
    "map",
    "nil",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "true",
    "type",
    "var",
];

const JSON_KEYWORDS: &[&str] = &["true", "false", "null"];

pub fn classify_lang(lang: &str) -> LangKind {
    match lang.trim().to_ascii_lowercase().as_str() {
        "diff" | "patch" => LangKind::Diff,
        "rust" | "rs" => LangKind::SlashComment(RUST_KEYWORDS),
        "python" | "py" | "python3" => LangKind::HashComment(PYTHON_KEYWORDS),
        "bash" | "sh" | "zsh" | "shell" => LangKind::HashComment(SHELL_KEYWORDS),
        "js" | "jsx" | "ts" | "tsx" | "javascript" | "typescript" => {
            LangKind::SlashComment(JS_TS_KEYWORDS)
        }
        "go" | "golang" => LangKind::SlashComment(GO_KEYWORDS),
        "json" | "jsonc" => LangKind::SlashComment(JSON_KEYWORDS),
        "toml" | "yaml" | "yml" => LangKind::HashComment(JSON_KEYWORDS),
        _ => LangKind::Plain,
    }
}

pub fn lang_badge_color(lang: &str, palette: &Palette) -> Color {
    match lang.trim().to_ascii_lowercase().as_str() {
        "rust" | "rs" => palette.red,
        "python" | "py" | "python3" | "js" | "jsx" | "javascript" => palette.yellow,
        "bash" | "sh" | "zsh" | "shell" => palette.green,
        "ts" | "tsx" | "typescript" | "go" | "golang" | "c" | "h" | "cpp" | "cc" | "cxx"
        | "hpp" | "c++" | "sql" | "lua" => palette.blue,
        "diff" | "patch" => palette.magenta,
        _ => palette.cyan,
    }
}

pub fn highlight_code_line_with_kind(
    line: &str,
    kind: LangKind,
    palette: &Palette,
    bg: Option<Color>,
) -> Vec<Span<'static>> {
    let mut spans = match kind {
        LangKind::Diff => vec![highlight_diff_line_with_bg(line, palette, bg)],
        LangKind::Plain => vec![Span::styled(
            line.to_string(),
            apply_bg(Style::default().fg(palette.yellow), bg),
        )],
        LangKind::HashComment(keywords) => highlight_tokens(line, "#", keywords, palette, bg),
        LangKind::SlashComment(keywords) => highlight_tokens(line, "//", keywords, palette, bg),
    };
    if let Some(bg_color) = bg {
        for span in &mut spans {
            if span.style.bg.is_none() {
                span.style = span.style.bg(bg_color);
            }
        }
    }
    spans
}

fn apply_bg(style: Style, bg: Option<Color>) -> Style {
    match bg {
        Some(c) => style.bg(c),
        None => style,
    }
}

pub(crate) fn highlight_diff_line(line: &str, palette: &Palette) -> Span<'static> {
    highlight_diff_line_with_bg(line, palette, None)
}

fn highlight_diff_line_with_bg(line: &str, palette: &Palette, bg: Option<Color>) -> Span<'static> {
    let style = if line.starts_with("+++")
        || line.starts_with("---")
        || line.starts_with("diff ")
        || line.starts_with("index ")
    {
        Style::default()
            .fg(palette.blue)
            .add_modifier(Modifier::BOLD)
    } else if line.starts_with("@@") {
        Style::default().fg(palette.cyan)
    } else if line.starts_with('+') {
        Style::default().fg(palette.green)
    } else if line.starts_with('-') {
        Style::default().fg(palette.red)
    } else if bg.is_some() {
        Style::default()
            .fg(palette.code_muted_fg)
            .add_modifier(Modifier::DIM)
    } else {
        Style::default().add_modifier(Modifier::DIM)
    };
    Span::styled(line.to_string(), apply_bg(style, bg))
}

fn highlight_tokens(
    line: &str,
    comment_prefix: &str,
    keywords: &[&str],
    palette: &Palette,
    bg: Option<Color>,
) -> Vec<Span<'static>> {
    if line.is_empty() {
        return Vec::new();
    }

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut rest = line;
    let mut plain_buf = String::new();

    let flush_plain = |buf: &mut String, out: &mut Vec<Span<'static>>| {
        if !buf.is_empty() {
            out.push(Span::styled(
                std::mem::take(buf),
                apply_bg(Style::default().fg(palette.yellow), bg),
            ));
        }
    };

    while !rest.is_empty() {
        if rest.starts_with(comment_prefix) {
            flush_plain(&mut plain_buf, &mut spans);
            let comment_style = if bg.is_some() {
                Style::default()
                    .fg(palette.code_muted_fg)
                    .add_modifier(Modifier::DIM | Modifier::ITALIC)
            } else {
                Style::default().add_modifier(Modifier::DIM | Modifier::ITALIC)
            };
            spans.push(Span::styled(rest.to_string(), apply_bg(comment_style, bg)));
            break;
        }

        let Some(first) = rest.chars().next() else {
            break;
        };

        if first == '"' || first == '\'' {
            flush_plain(&mut plain_buf, &mut spans);
            let end = find_string_end(rest, first);
            spans.push(Span::styled(
                rest[..end].to_string(),
                apply_bg(Style::default().fg(palette.green), bg),
            ));
            rest = &rest[end..];
            continue;
        }

        if first.is_ascii_alphabetic() || first == '_' {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            let word = &rest[..end];
            if keywords.contains(&word) {
                flush_plain(&mut plain_buf, &mut spans);
                spans.push(Span::styled(
                    word.to_string(),
                    apply_bg(
                        Style::default()
                            .fg(palette.magenta)
                            .add_modifier(Modifier::BOLD),
                        bg,
                    ),
                ));
            } else {
                plain_buf.push_str(word);
            }
            rest = &rest[end..];
            continue;
        }

        if first.is_ascii_digit() {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_'))
                .unwrap_or(rest.len());
            flush_plain(&mut plain_buf, &mut spans);
            spans.push(Span::styled(
                rest[..end].to_string(),
                apply_bg(Style::default().fg(palette.cyan), bg),
            ));
            rest = &rest[end..];
            continue;
        }

        plain_buf.push(first);
        rest = &rest[first.len_utf8()..];
    }

    flush_plain(&mut plain_buf, &mut spans);
    spans
}

fn find_string_end(s: &str, quote: char) -> usize {
    let mut escaped = false;
    for (idx, ch) in s.char_indices().skip(1) {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == quote {
            return idx + ch.len_utf8();
        }
    }
    s.len()
}

/// Highlight one line of free-form input that lives inside a fenced code
/// block. Returns `None` when the line is not code (outside a fence), so the
/// caller can fall back to plain styling.
pub fn highlight_input_code_line(
    line: &str,
    lang: &str,
    palette: &Palette,
) -> Option<Vec<Span<'static>>> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("```") {
        return Some(vec![Span::styled(
            line.to_string(),
            Style::default()
                .fg(palette.magenta)
                .add_modifier(Modifier::BOLD),
        )]);
    }
    let kind = classify_lang(lang);
    Some(highlight_code_line_with_kind(line, kind, palette, None))
}
