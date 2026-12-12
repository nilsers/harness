use ratatui::style::Modifier;
use ratatui::text::Line;

use crate::theme::Palette;

use super::render_markdown;

fn line_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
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
    assert_eq!(code_span.style.fg, Some(palette.yellow));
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
    assert_eq!(line_text(&lines[0]), "• First item");
    assert_eq!(line_text(&lines[1]), "1. Second docs (https://example.com)");
    assert_eq!(line_text(&lines[2]), "┌─ python");
    assert_eq!(line_text(&lines[3]), "│ print('hi')");
    assert_eq!(line_text(&lines[4]), "└─");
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
    // top, header, mid, 2 body rows, bottom = 6 lines
    assert_eq!(lines.len(), 6);
    assert!(line_text(&lines[0]).starts_with('┌'));
    assert!(line_text(&lines[1]).contains("Feature"));
    assert!(line_text(&lines[2]).starts_with('├'));
    assert!(line_text(&lines[3]).contains("✅"));
    assert!(line_text(&lines[4]).contains("Bold code"));
    assert!(line_text(&lines[5]).starts_with('└'));
    // All table rows should have identical display width
    let expected_w = lines[0].width();
    for line in &lines {
        assert_eq!(line.width(), expected_w);
    }
}
