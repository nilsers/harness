#![allow(clippy::unwrap_used, clippy::expect_used)]

use ratatui::style::Modifier;
use ratatui::text::Line;

use crate::theme::Palette;

use super::{render_markdown, IconMode};

fn line_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[test]
fn renders_headings_h1_through_h6_and_setext_with_icons_and_bands() {
    let palette = Palette::dark();
    let md =
        "# H1\n## H2\n### H3\n#### H4\n##### H5\n###### H6\n\nSetext One\n===\n\nSetext Two\n---";

    let nerd = render_markdown(md, 80, &palette, IconMode::Nerd);
    assert_ne!(palette.heading_bg[0], ratatui::style::Color::Reset);
    assert_eq!(line_text(&nerd[0]), " 󰲡 H1");
    assert_eq!(nerd[0].style.bg, Some(palette.heading_bg[0]));
    assert_eq!(nerd[0].spans[2].style.fg, Some(palette.heading_fg[0]));
    assert_eq!(nerd[0].spans[2].style.bg, Some(palette.heading_bg[0]));
    assert!(nerd[0].spans[2].style.add_modifier.contains(Modifier::BOLD));

    assert_eq!(line_text(&nerd[1]), "  󰲣 H2");
    assert_ne!(palette.heading_bg[1], ratatui::style::Color::Reset);
    assert_eq!(nerd[1].style.bg, Some(palette.heading_bg[1]));
    assert_eq!(line_text(&nerd[2]), "   󰲥 H3");
    assert_eq!(line_text(&nerd[3]), "    󰲧 H4");
    assert_eq!(line_text(&nerd[4]), "     󰲩 H5");
    assert_eq!(line_text(&nerd[5]), "      󰲫 H6");
    assert_ne!(palette.heading_bg[5], ratatui::style::Color::Reset);
    assert_eq!(nerd[5].style.bg, Some(palette.heading_bg[5]));

    assert_eq!(line_text(&nerd[7]), " 󰲡 Setext One");
    assert_eq!(nerd[7].style.bg, Some(palette.heading_bg[0]));
    assert_eq!(line_text(&nerd[9]), "  󰲣 Setext Two");
    assert_eq!(nerd[9].style.bg, Some(palette.heading_bg[1]));

    let light = Palette::light();
    let uni = render_markdown("# Main\n## Sub\n###### Six", 80, &light, IconMode::Unicode);
    assert_ne!(light.heading_bg[0], ratatui::style::Color::Reset);
    assert_eq!(line_text(&uni[0]), " ◈ Main");
    assert_eq!(uni[0].style.bg, Some(light.heading_bg[0]));
    assert_eq!(line_text(&uni[1]), "  ◆ Sub");
    assert_eq!(uni[1].style.bg, Some(light.heading_bg[1]));
    assert_eq!(line_text(&uni[2]), "      · Six");
    assert_eq!(uni[2].style.bg, Some(light.heading_bg[5]));
}

#[test]
fn thematic_break_does_not_misfire_as_setext_after_blank_or_list() {
    let palette = Palette::ansi();
    let md = "- list item\n---\n\n---";
    let lines = render_markdown(md, 20, &palette, IconMode::Unicode);
    assert_eq!(line_text(&lines[0]), "● list item");
    assert_eq!(line_text(&lines[1]), "─".repeat(20));
    assert_eq!(line_text(&lines[3]), "─".repeat(20));
}

#[test]
fn renders_bold_italic_and_inline_code_pills_including_multi_backticks() {
    let palette = Palette::ansi();
    let lines = render_markdown(
        "Use **bold**, *italic*, `foo()`, and ``a ` b`` here.",
        80,
        &palette,
        IconMode::Nerd,
    );
    assert_eq!(lines.len(), 1);
    assert_eq!(
        line_text(&lines[0]),
        "Use bold, italic, foo(), and a ` b here."
    );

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
    assert_eq!(code_span.style.bg, Some(palette.inline_code_bg));

    let multi_code = lines[0]
        .spans
        .iter()
        .find(|s| s.content == "a ` b")
        .unwrap();
    assert_eq!(multi_code.style.bg, Some(palette.inline_code_bg));
}

#[test]
fn preserves_snake_case_identifiers() {
    let palette = Palette::ansi();
    let lines = render_markdown("Call execute_code_tool now.", 80, &palette, IconMode::Nerd);
    assert_eq!(line_text(&lines[0]), "Call execute_code_tool now.");
    assert!(lines[0]
        .spans
        .iter()
        .all(|s| !s.style.add_modifier.contains(Modifier::ITALIC)));
}

#[test]
fn renders_shaded_code_blocks_with_thin_caps_nested_fences_and_empty_lines() {
    let palette = Palette::dark();
    assert_ne!(palette.code_bg, ratatui::style::Color::Reset);
    let md = "````markdown\n```rust\nlet x = 1;\n```\n\n````\n~~~python\nprint('hi')\n~~~\n\n```\nplain\n```";
    let lines = render_markdown(md, 40, &palette, IconMode::Nerd);

    // First block: 4-backtick fence containing 3-backtick inner fence and an empty line
    assert!(line_text(&lines[0]).starts_with("   markdown "));
    assert!(!line_text(&lines[0]).contains('█'));
    assert_eq!(lines[0].width(), 40);
    assert_eq!(lines[0].style.bg, Some(palette.code_bg));
    assert_eq!(lines[0].spans[0].style.bg, Some(palette.code_bg));
    assert_eq!(lines[0].spans[1].style.bg, Some(palette.code_bg));
    assert_eq!(line_text(&lines[1]), "  ```rust");
    assert_eq!(lines[1].style.bg, Some(palette.code_bg));
    assert_eq!(line_text(&lines[2]), "  let x = 1;");
    assert_eq!(line_text(&lines[3]), "  ```");
    assert_eq!(line_text(&lines[4]), "  ");
    assert_eq!(lines[4].spans[0].style.bg, Some(palette.code_bg));
    assert_eq!(line_text(&lines[5]), "▀".repeat(40));
    assert_eq!(lines[5].spans[0].style.fg, Some(palette.code_bg));

    // No box walls or line numbers anywhere
    for line in &lines {
        assert!(!line_text(line).contains('│'));
    }

    // Second block: ~~~python
    assert!(line_text(&lines[6]).starts_with("   python "));
    assert_eq!(lines[6].style.bg, Some(palette.code_bg));
    assert_eq!(line_text(&lines[7]), "  print('hi')");
    assert_eq!(line_text(&lines[8]), "▀".repeat(40));

    // Third block: unlabeled fence uses half-block top/bottom caps
    assert_eq!(line_text(&lines[10]), "▄".repeat(40));
    assert_eq!(lines[10].spans[0].style.fg, Some(palette.code_bg));
    assert_eq!(line_text(&lines[11]), "  plain");
    assert_eq!(line_text(&lines[12]), "▀".repeat(40));

    // Unclosed streaming block omits bottom cap
    let streaming = render_markdown("```rust\nlet a = 1;", 30, &palette, IconMode::Unicode);
    assert_eq!(streaming.len(), 2);
    assert!(line_text(&streaming[0]).starts_with("  rust "));
    assert_eq!(streaming[0].style.bg, Some(palette.code_bg));
    assert_eq!(line_text(&streaming[1]), "  let a = 1;");
}

#[test]
fn ansi_theme_code_blocks_use_dim_rules_instead_of_solid_blocks() {
    let palette = Palette::ansi();
    let md = "```sh\ngit status\n```\n\n```\nplain\n```";
    let lines = render_markdown(md, 40, &palette, IconMode::Nerd);

    assert!(line_text(&lines[0]).starts_with("   sh ─"));
    assert_eq!(lines[0].width(), 40);
    assert!(lines[0].spans[1].style.add_modifier.contains(Modifier::DIM));
    assert_eq!(lines[0].spans[1].style.fg, None);
    assert_eq!(lines[1].style.bg, None);
    assert_eq!(line_text(&lines[2]), "─".repeat(40));
    assert!(lines[2].spans[0].style.add_modifier.contains(Modifier::DIM));
    assert_eq!(line_text(&lines[4]), "─".repeat(40));
    assert_eq!(line_text(&lines[6]), "─".repeat(40));

    for line in &lines {
        let txt = line_text(line);
        assert!(
            !txt.contains('█') && !txt.contains('▄') && !txt.contains('▀'),
            "ansi code block should not emit solid block caps: {txt:?}"
        );
    }
}

#[test]
fn renders_callouts_with_bare_continuation_and_nested_blockquotes() {
    let palette = Palette::ansi();
    let md =
        "> [!WARNING]+ Watch Out\n> Line one\n>\n> Line two\n\n> Outer\n> > Nested\n>> Compact";
    let lines = render_markdown(md, 80, &palette, IconMode::Unicode);

    assert_eq!(line_text(&lines[0]), "▋ ⚠ Watch Out");
    assert_eq!(lines[0].spans[0].style.fg, Some(palette.yellow));
    assert_eq!(lines[0].spans[1].style.fg, Some(palette.yellow));
    assert!(lines[0].spans[1]
        .style
        .add_modifier
        .contains(Modifier::BOLD));

    // Body and bare '>' continuation inherit warning color
    assert_eq!(line_text(&lines[1]), "▋ Line one");
    assert_eq!(lines[1].spans[0].style.fg, Some(palette.yellow));
    assert_eq!(line_text(&lines[2]), "▋ ");
    assert_eq!(lines[2].spans[0].style.fg, Some(palette.yellow));
    assert_eq!(line_text(&lines[3]), "▋ Line two");
    assert_eq!(lines[3].spans[0].style.fg, Some(palette.yellow));

    // Blank line resets callout; normal blockquotes use depth cycle
    assert_eq!(line_text(&lines[5]), "▋ Outer");
    assert_eq!(lines[5].spans[0].style.fg, Some(palette.cyan));
    assert_eq!(line_text(&lines[6]), "▋ ▋ Nested");
    assert_eq!(lines[6].spans[0].style.fg, Some(palette.cyan));
    assert_eq!(lines[6].spans[1].style.fg, Some(palette.blue));
    assert_eq!(line_text(&lines[7]), "▋ ▋ Compact");
}

#[test]
fn renders_new_callout_kinds_with_individual_titles_and_aligned_tones() {
    let palette = Palette::ansi();
    let md = "> [!HINT]\n\n> [!ATTENTION]\n\n> [!SUMMARY]\n\n> [!TLDR]\n\n> [!CHECK]\n\n> [!DONE]\n\n> [!HELP]\n\n> [!FAQ]\n\n> [!FAIL]\n\n> [!MISSING]\n\n> [!ERROR]\n\n> [!CITE]\n\n> [!TIP]\n\n> [!IMPORTANT]\n\n> [!EXAMPLE]\n\n> [!ABSTRACT]";
    let lines = render_markdown(md, 80, &palette, IconMode::Unicode);

    let titles: Vec<String> = lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .skip(1)
                .map(|s| s.content.trim())
                .filter(|t| !t.is_empty())
                .collect::<String>()
        })
        .collect();

    for (needle, expected) in [
        ("Hint", "✦ Hint"),
        ("Attention", "⚠ Attention"),
        ("Summary", "▤ Summary"),
        ("Tldr", "▤ Tldr"),
        ("Check", "✓ Check"),
        ("Done", "✓ Done"),
        ("Help", "? Help"),
        ("Faq", "? Faq"),
        ("Fail", "✗ Fail"),
        ("Missing", "✗ Missing"),
        ("Error", "⚡ Error"),
        ("Cite", "❝ Cite"),
        ("Tip", "✦ Tip"),
        ("Important", "★ Important"),
        ("Example", "▸ Example"),
        ("Abstract", "▤ Abstract"),
    ] {
        let _ = needle;
        assert!(
            titles.contains(&expected.to_string()),
            "missing title {expected:?}, got {titles:?}"
        );
    }

    let title_color = |needle: &str| -> Option<ratatui::style::Color> {
        lines
            .iter()
            .find(|l| line_text(l).contains(needle))
            .and_then(|l| l.spans.get(1))
            .and_then(|s| s.style.fg)
    };
    assert_eq!(title_color("✦ Hint"), Some(palette.green));
    assert_eq!(title_color("⚠ Attention"), Some(palette.yellow));
    assert_eq!(title_color("▤ Summary"), Some(palette.blue));
    assert_eq!(title_color("✦ Tip"), Some(palette.green));
    assert_eq!(title_color("★ Important"), Some(palette.cyan));
    assert_eq!(title_color("▸ Example"), Some(palette.cyan));
}

#[test]
fn renders_depth_cycled_bullets_and_inline_task_checkboxes() {
    let palette = Palette::ansi();
    let md = "\
- level 0
  - level 1
    - level 2
      - level 3
\t- tab level 2
- [ ] todo
- [x] done
- [-] progress
- [~] cancelled
- [!] important";
    let lines = render_markdown(md, 80, &palette, IconMode::Unicode);
    assert_eq!(line_text(&lines[0]), "● level 0");
    assert_eq!(line_text(&lines[1]), "  ○ level 1");
    assert_eq!(line_text(&lines[2]), "    ◆ level 2");
    assert_eq!(line_text(&lines[3]), "      ◇ level 3");
    assert_eq!(line_text(&lines[4]), "    ◆ tab level 2");
    assert_eq!(line_text(&lines[5]), "☐ todo");
    assert_eq!(line_text(&lines[6]), "☑ done");
    assert_eq!(lines[6].spans[1].style.fg, Some(palette.green));
    assert_eq!(line_text(&lines[7]), "◷ progress");
    assert_eq!(lines[7].spans[1].style.fg, Some(palette.yellow));
    assert_eq!(line_text(&lines[8]), "☒ cancelled");
    assert_eq!(lines[8].spans[1].style.fg, Some(palette.red));
    assert_eq!(line_text(&lines[9]), "⚠ important");
}

#[test]
fn renders_contextual_links_images_and_wikilinks() {
    let palette = Palette::ansi();
    let md = "Web [docs](https://example.com), mail [me](mailto:a@b.com), img ![logo](a.png), wiki [[Home|Start]].";
    let nerd = render_markdown(md, 100, &palette, IconMode::Nerd);
    assert_eq!(
        line_text(&nerd[0]),
        "Web 󰖟 docs (https://example.com), mail 󰀓 me (mailto:a@b.com), img 󰥶 logo, wiki 󱗖 Start."
    );

    let uni = render_markdown(md, 100, &palette, IconMode::Unicode);
    assert_eq!(
        line_text(&uni[0]),
        "Web ↗ docs (https://example.com), mail ✉ me (mailto:a@b.com), img ▣ logo, wiki ⟦Start⟧."
    );

    // Redundant label == url omits duplicate (url)
    let same = render_markdown(
        "[https://example.com](https://example.com)",
        80,
        &palette,
        IconMode::Unicode,
    );
    assert_eq!(line_text(&same[0]), "↗ https://example.com");
}

#[test]
fn handles_utf8_boundaries_safely() {
    let palette = Palette::ansi();
    let lines = render_markdown("Héllo **wörld** 🚀 `λx.x`", 80, &palette, IconMode::Nerd);
    assert_eq!(line_text(&lines[0]), "Héllo wörld 🚀 λx.x");
}

#[test]
fn renders_gfm_table_with_alignment_markers_and_width_clamping() {
    let palette = Palette::ansi();
    let md = "\
| Feature | Left | Center | Right |
|---|:---|:---:|---:|
| Stream | ok | ✅ | ❌ |
| **Bold** `code` | alpha | ok | 100% |";
    let lines = render_markdown(md, 80, &palette, IconMode::Unicode);
    assert_eq!(lines.len(), 6);
    assert!(line_text(&lines[0]).starts_with('┌'));
    assert!(line_text(&lines[1]).contains("Feature"));
    let sep = line_text(&lines[2]);
    assert!(sep.starts_with("├───────────┼━"), "sep={sep}");
    assert!(sep.contains("┼━──────━┼"), "sep={sep}");
    assert!(sep.ends_with("━┤"), "sep={sep}");
    let expected_w = lines[0].width();
    for line in &lines {
        assert_eq!(line.width(), expected_w);
    }

    // Narrow width clamps wide columns without exceeding max_width
    let wide = "\
| ColumnOne | ColumnTwo |
|:---|---:|
| This is a very long value indeed | Another very long cell value |";
    let clamped = render_markdown(wide, 28, &palette, IconMode::Unicode);
    for line in &clamped {
        assert!(
            line.width() <= 28,
            "line exceeded 28 cols (got {}): {}",
            line.width(),
            line_text(line)
        );
    }
    assert!(!clamped.iter().any(|l| line_text(l).contains('…')));
    let wrapped = clamped.iter().map(|l| line_text(l)).collect::<Vec<_>>();
    assert!(
        wrapped.iter().any(|l| l.contains("This is a v")),
        "expected wrapped content, got {wrapped:?}"
    );
    assert!(
        wrapped.iter().any(|l| l.contains("lue indeed")),
        "expected overflow segment on later line, got {wrapped:?}"
    );
}

#[test]
fn differentiates_header_and_body_table_border_highlights() {
    let palette = Palette::ansi();
    let md = "| A | B |\n|---|---|\n| c | d |";
    let lines = render_markdown(md, 30, &palette, IconMode::Unicode);
    let top = &lines[0];
    let bottom = &lines[lines.len() - 1];
    let header_row = &lines[1];
    let body_row = &lines[3];
    let is_head_style = |style: ratatui::style::Style| {
        style.fg == Some(palette.cyan) && style.add_modifier.contains(ratatui::style::Modifier::DIM)
    };
    let is_row_style = |style: ratatui::style::Style| {
        style.fg.is_none() && style.add_modifier.contains(ratatui::style::Modifier::DIM)
    };
    assert!(is_head_style(top.spans[0].style), "top border head style");
    assert!(
        is_head_style(header_row.spans[0].style),
        "header pipe head style"
    );
    assert!(
        is_row_style(bottom.spans[0].style),
        "bottom border row style"
    );
    assert!(is_row_style(body_row.spans[0].style), "body pipe row style");
}

#[test]
fn highlights_diff_and_rust_code_blocks_on_code_bg() {
    let palette = Palette::dark();
    assert_ne!(palette.code_bg, ratatui::style::Color::Reset);
    let md = "```diff\n@@ -1,2 +1,2 @@\n-old line\n+new line\n```\n\n```rust\nfn main() {\n    let s = \"hi\"; // comment\n}\n```";
    let lines = render_markdown(md, 80, &palette, IconMode::Nerd);

    let find_span = |needle: &str| {
        lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.as_ref() == needle)
            .cloned()
    };

    let added = find_span("+new line").unwrap();
    assert_eq!(added.style.fg, Some(palette.green));
    assert_eq!(added.style.bg, None, "diff blocks must not fill code_bg");
    assert_eq!(find_span("-old line").unwrap().style.fg, Some(palette.red));
    assert_eq!(
        find_span("@@ -1,2 +1,2 @@").unwrap().style.fg,
        Some(palette.cyan)
    );
    let fn_span = find_span("fn").unwrap();
    assert_eq!(fn_span.style.fg, Some(palette.magenta));
    assert_eq!(fn_span.style.bg, Some(palette.code_bg));
    assert_eq!(find_span("\"hi\"").unwrap().style.fg, Some(palette.green));
    assert_eq!(
        find_span("// comment").unwrap().style.fg,
        Some(palette.code_muted_fg)
    );
}

#[test]
fn link_parser_does_not_swallow_preceding_brackets_or_embed_osc8() {
    let palette = Palette::ansi();
    let lines = render_markdown(
        "- [x] see [docs](https://example.com)",
        80,
        &palette,
        IconMode::Unicode,
    );
    let rendered = line_text(&lines[0]);
    assert_eq!(rendered, "☑ see ↗ docs (https://example.com)");
    assert!(!rendered.contains('\x1b'));
}

#[test]
fn renders_language_info_after_language_token_on_header_line() {
    let palette = Palette::dark();
    let lines = render_markdown(
        "```rust,no_run title=\"main.rs\"\nfn main() {}",
        60,
        &palette,
        IconMode::Unicode,
    );
    assert!(line_text(&lines[0]).starts_with("  rust,no_run title=\"main.rs\" "));
    assert_eq!(lines[0].width(), 60);
    assert_eq!(lines[0].style.bg, Some(palette.code_bg));
}

#[test]
fn accepts_single_character_setext_underlines() {
    let palette = Palette::ansi();
    let lines = render_markdown("Title\n=\n\nSub\n-", 40, &palette, IconMode::Unicode);
    assert_eq!(line_text(&lines[0]), " ◈ Title");
    assert_eq!(line_text(&lines[2]), "  ◆ Sub");
}

#[test]
fn cycles_six_quote_depths_with_six_colors() {
    let palette = Palette::ansi();
    let md = "> d1\n>> d2\n>>> d3\n>>>> d4\n>>>>> d5\n>>>>>> d6";
    let lines = render_markdown(md, 60, &palette, IconMode::Unicode);
    let expected = [
        palette.cyan,
        palette.blue,
        palette.magenta,
        palette.green,
        palette.yellow,
        palette.red,
    ];
    for (i, color) in expected.iter().enumerate() {
        let _ = lines[i].spans[0].clone();
        let colors: Vec<_> = lines[i]
            .spans
            .iter()
            .filter(|s| s.content.trim() == "▋")
            .map(|s| s.style.fg)
            .collect();
        assert_eq!(
            colors.last().copied().flatten(),
            Some(*color),
            "depth {} bars={:?}",
            i + 1,
            colors
        );
    }
    // Depth 7 wraps back to the first color.
    let wrapped = render_markdown(">>>>>>> d7", 60, &palette, IconMode::Unicode);
    assert_eq!(wrapped[0].spans[0].style.fg, Some(palette.cyan));
}

#[test]
fn parses_parenthesis_ordered_list_markers() {
    let palette = Palette::ansi();
    let lines = render_markdown(
        "1) first\n2) second\n3. third\n4x) not a list",
        60,
        &palette,
        IconMode::Unicode,
    );
    assert_eq!(line_text(&lines[0]), "1) first");
    assert_eq!(line_text(&lines[1]), "2) second");
    assert_eq!(line_text(&lines[2]), "3. third");
    assert_eq!(line_text(&lines[3]), "4x) not a list");
    assert_eq!(lines[0].spans[0].style.fg, Some(palette.magenta));
    assert_eq!(lines[1].spans[0].content.as_ref(), "2) ");
}

#[test]
fn renders_autolinks_with_icons_and_concealed_brackets() {
    let palette = Palette::ansi();
    let md =
        "Visit <https://example.com> or mail <user@example.com>, but <not a link> stays plain.";
    let nerd = render_markdown(md, 120, &palette, IconMode::Nerd);
    assert_eq!(
        line_text(&nerd[0]),
        "Visit 󰖟 https://example.com or mail 󰀓 user@example.com, but <not a link> stays plain."
    );
    let web_span = nerd[0]
        .spans
        .iter()
        .find(|s| s.content.contains("https://example.com"));
    assert!(web_span.is_some_and(|s| s.style.add_modifier.contains(Modifier::UNDERLINED)));

    let uni = render_markdown(md, 120, &palette, IconMode::Unicode);
    assert_eq!(
        line_text(&uni[0]),
        "Visit ↗ https://example.com or mail ✉ user@example.com, but <not a link> stays plain."
    );
}

#[test]
fn renders_footnote_references_with_icon_and_superscript() {
    let palette = Palette::ansi();
    let lines = render_markdown(
        "Some claim[^1] and a note[^note2] here.",
        80,
        &palette,
        IconMode::Nerd,
    );
    let rendered = line_text(&lines[0]);
    assert_eq!(rendered, "Some claim󰯔 ¹ and a note󰯔 ⁿᵒᵗᵉ² here.");
    let foot_span = lines[0].spans.iter().find(|s| s.content.contains('¹'));
    assert!(foot_span.is_some_and(|s| s.style.fg == Some(palette.cyan)));

    let uni = render_markdown("Ref[^42]", 40, &palette, IconMode::Unicode);
    assert_eq!(line_text(&uni[0]), "Ref¶ ⁴²");
}

#[test]
fn footnote_and_autolink_parsing_respects_utf8_boundaries() {
    let palette = Palette::ansi();
    let lines = render_markdown(
        "Café [^café] and <https://exämple.com>",
        80,
        &palette,
        IconMode::Nerd,
    );
    let rendered = line_text(&lines[0]);
    assert!(rendered.contains("Café"));
    assert!(rendered.contains("https://exämple.com"), "got {rendered:?}");
    assert!(
        !rendered.contains("<https://"),
        "brackets must be concealed"
    );
}
