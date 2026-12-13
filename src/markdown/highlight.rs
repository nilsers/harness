use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use crate::theme::Palette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LangKind {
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

fn classify_lang(lang: &str) -> LangKind {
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

/// Highlights a single line inside a fenced code block using the active palette.
pub(super) fn highlight_code_line(line: &str, lang: &str, palette: &Palette) -> Vec<Span<'static>> {
    match classify_lang(lang) {
        LangKind::Diff => vec![highlight_diff_line(line, palette)],
        LangKind::Plain => vec![Span::styled(
            line.to_string(),
            Style::default().fg(palette.yellow),
        )],
        LangKind::HashComment(keywords) => highlight_tokens(line, "#", keywords, palette),
        LangKind::SlashComment(keywords) => highlight_tokens(line, "//", keywords, palette),
    }
}

pub(crate) fn highlight_diff_line(line: &str, palette: &Palette) -> Span<'static> {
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
    } else {
        Style::default().add_modifier(Modifier::DIM)
    };
    Span::styled(line.to_string(), style)
}

fn highlight_tokens(
    line: &str,
    comment_prefix: &str,
    keywords: &[&str],
    palette: &Palette,
) -> Vec<Span<'static>> {
    if line.is_empty() {
        return vec![Span::raw("")];
    }

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut rest = line;
    let mut plain_buf = String::new();

    let flush_plain = |buf: &mut String, out: &mut Vec<Span<'static>>| {
        if !buf.is_empty() {
            out.push(Span::styled(
                std::mem::take(buf),
                Style::default().fg(palette.yellow),
            ));
        }
    };

    while !rest.is_empty() {
        if rest.starts_with(comment_prefix) {
            flush_plain(&mut plain_buf, &mut spans);
            spans.push(Span::styled(
                rest.to_string(),
                Style::default().add_modifier(Modifier::DIM | Modifier::ITALIC),
            ));
            break;
        }

        let Some(first) = rest.chars().next() else {
            break;
        };

        // String literal ("..." or '...')
        if first == '"' || first == '\'' {
            flush_plain(&mut plain_buf, &mut spans);
            let end = find_string_end(rest, first);
            spans.push(Span::styled(
                rest[..end].to_string(),
                Style::default().fg(palette.green),
            ));
            rest = &rest[end..];
            continue;
        }

        // Identifier / keyword
        if first.is_ascii_alphabetic() || first == '_' {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            let word = &rest[..end];
            if keywords.contains(&word) {
                flush_plain(&mut plain_buf, &mut spans);
                spans.push(Span::styled(
                    word.to_string(),
                    Style::default()
                        .fg(palette.magenta)
                        .add_modifier(Modifier::BOLD),
                ));
            } else {
                plain_buf.push_str(word);
            }
            rest = &rest[end..];
            continue;
        }

        // Numeric literal (only when not immediately preceded by identifier char)
        if first.is_ascii_digit() {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_'))
                .unwrap_or(rest.len());
            flush_plain(&mut plain_buf, &mut spans);
            spans.push(Span::styled(
                rest[..end].to_string(),
                Style::default().fg(palette.cyan),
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
