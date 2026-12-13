use ratatui::style::Modifier;
use ratatui::text::Line;

use crate::theme::Palette;

use super::render_markdown;

/// Strip OSC 8 hyperlink escape sequences to get visible text only.
fn strip_osc8(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    let n = bytes.len();
    while i < n {
        if bytes[i] == b'\x1b'
            && i + 1 < n
            && bytes[i + 1] == b']'
            && i + 4 < n
            && bytes[i + 2] == b'8'
            && bytes[i + 3] == b';'
            && bytes[i + 4] == b';'
        {
            // Found start of OSC 8: ESC ] 8 ; ;
            let mut j = i + 5;
            // Skip URL until ESC \
            while j + 1 < n && !(bytes[j] == b'\x1b' && bytes[j + 1] == b'\\') {
                j += 1;
            }
            if j + 1 >= n {
                result.push('\x1b');
                i += 1;
                continue;
            }
            j += 2; // Skip past ESC \
            let text_start = j;
            // Collect visible text until closing ESC ] 8 ; ; ESC \
            let mut text_end = j;
            while text_end + 4 < n {
                if bytes[text_end] == b'\x1b'
                    && bytes[text_end + 1] == b']'
                    && bytes[text_end + 2] == b'8'
                    && bytes[text_end + 3] == b';'
                    && bytes[text_end + 4] == b';'
                {
                    // Check for final ESC \
                    let close_pos = text_end + 5;
                    if close_pos + 1 < n
                        && bytes[close_pos] == b'\x1b'
                        && bytes[close_pos + 1] == b'\\'
                    {
                        break;
                    }
                }
                text_end += 1;
            }
            // Append visible text
            if text_end > text_start {
                if let Ok(visible) = std::str::from_utf8(&bytes[text_start..text_end]) {
                    result.push_str(visible);
                }
            }
            i = text_end;
        } else {
            // Safely advance by one character
            let ch = s[i..].chars().next().unwrap();
            result.push(ch);
            i += ch.len_utf8();
        }
    }
    result
}

fn line_text(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|s| strip_osc8(s.content.as_ref()))
        .collect()
}

#[test]
fn renders_headings_without_hash_markers() {
    let palette = Palette::ansi();
    let lines = render_markdown("# Main Title\n## Section\n### Sub", 80, &palette);
    assert_eq!(lines.len(), 3);
    assert_eq!(line_text(&lines[0]), "Main Title");
    assert!(lines[0].spans[0]
        .style
        .add_modifier
        .contains(Modifier::BOLD));
    assert_eq!(line_text(&lines[1]), "Section");
    assert_eq!(line_text(&lines[2]), "Sub");
}

#[test]
fn renders_bold_italic_and_inline_code_with_styles() {
    let palette = Palette::ansi();
    let lines = render_markdown("Use **bold**, *italic*, and `foo()` here.", 80, &palette);
    assert_eq!(lines.len(), 1);
    assert_eq!(line_text(&lines[0]), "Use bold, italic, and foo() here.");

    let bold_span = lines[0].spans.iter().find(|s| s.content == "bold").unwrap();
    assert!(bold_span.style.add_modifier.contains(Modifier::BOLD));

    let italic_span = lines[0]
        .spans
        .iter()
        .find(|s| s.content == "italic")
        .unwrap();
    assert!(italic_span.style.add_modifier.contains(Modifier::ITALIC));

    let code_span = lines[0]
        .spans
        .iter()
        .find(|s| s.content == "foo()")
        .unwrap();
    assert_eq!(code_span.style.fg, Some(palette.magenta));
}

#[test]
fn preserves_snake_case_identifiers() {
    let palette = Palette::ansi();
    let lines = render_markdown("Call execute_code_tool now.", 80, &palette);
    assert_eq!(line_text(&lines[0]), "Call execute_code_tool now.");
    assert!(lines[0]
        .spans
        .iter()
        .all(|s| !s.style.add_modifier.contains(Modifier::ITALIC)));
}

#[test]
fn renders_lists_links_and_fenced_code_blocks() {
    let palette = Palette::ansi();
    let md = "- **First** item\n1. Second [docs](https://example.com)\n```python\nprint('hi')\n```";
    let lines = render_markdown(md, 80, &palette);
    assert_eq!(line_text(&lines[0]), "- First item");
    assert_eq!(line_text(&lines[1]), "1. Second docs (https://example.com)");
    assert!(line_text(&lines[2]).starts_with("┌─ [python] ────"));
    assert_eq!(line_text(&lines[3]), "│ print('hi')");
    assert!(line_text(&lines[4]).starts_with("└────"));
    assert_eq!(lines[2].width(), lines[4].width());
}

#[test]
fn renders_multiline_code_block_with_line_numbers_and_dynamic_width() {
    let palette = Palette::ansi();
    let md = "```rust\nlet a = 1;\nlet b = 2;\n```";
    let lines = render_markdown(md, 40, &palette);
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0].width(), 40);
    assert_eq!(lines[3].width(), 40);
    assert_eq!(line_text(&lines[1]), "│ 1 │ let a = 1;");
    assert_eq!(line_text(&lines[2]), "│ 2 │ let b = 2;");
}

#[test]
fn handles_utf8_boundaries_safely() {
    let palette = Palette::ansi();
    let lines = render_markdown("Héllo **wörld** 🚀 `λx.x`", 80, &palette);
    assert_eq!(line_text(&lines[0]), "Héllo wörld 🚀 λx.x");
}

#[test]
fn renders_gfm_table_with_box_borders_and_unicode_alignment() {
    let palette = Palette::ansi();
    let md = "\
| Feature | TUI | Web |
|---|:---:|---:|
| Stream | ✅ | ❌ |
| **Bold** `code` | ok | 100% |";
    let lines = render_markdown(md, 80, &palette);
    assert_eq!(lines.len(), 6);
    assert!(line_text(&lines[0]).starts_with('┌'));
    assert!(line_text(&lines[1]).contains("Feature"));
    assert!(line_text(&lines[2]).starts_with('├'));
    assert!(line_text(&lines[3]).contains("✅"));
    assert!(line_text(&lines[4]).contains("Bold code"));
    assert!(line_text(&lines[5]).starts_with('└'));
    let expected_w = lines[0].width();
    for line in &lines {
        assert_eq!(line.width(), expected_w);
    }
}

#[test]
fn highlights_diff_and_rust_code_blocks() {
    let palette = Palette::ansi();
    let md = "```diff\n@@ -1,2 +1,2 @@\n-old line\n+new line\n```\n\n```rust\nfn main() {\n    let s = \"hi\"; // comment\n}\n```";
    let lines = render_markdown(md, 80, &palette);

    let find_span = |needle: &str| {
        lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.as_ref() == needle)
            .cloned()
    };

    assert_eq!(
        find_span("+new line").unwrap().style.fg,
        Some(palette.green)
    );
    assert_eq!(find_span("-old line").unwrap().style.fg, Some(palette.red));
    assert_eq!(
        find_span("@@ -1,2 +1,2 @@").unwrap().style.fg,
        Some(palette.cyan)
    );
    assert_eq!(find_span("fn").unwrap().style.fg, Some(palette.magenta));
    assert_eq!(find_span("\"hi\"").unwrap().style.fg, Some(palette.green));
}

#[test]
fn link_parser_does_not_swallow_preceding_brackets_or_embed_osc8() {
    let palette = Palette::ansi();
    let lines = render_markdown("- [x] see [docs](https://example.com)", 80, &palette);
    let rendered = line_text(&lines[0]);
    assert!(rendered.contains("[x] see docs (https://example.com)"));
    assert!(!rendered.contains('\x1b'));
}
