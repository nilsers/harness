use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::markdown::{render_markdown, IconMode};
use crate::theme::Palette;

use super::muted_style;

pub(super) fn append_streaming_lines(
    lines: &mut Vec<Line<'static>>,
    reasoning: &str,
    content: &str,
    width: u16,
    palette: &Palette,
    icon_mode: IconMode,
) {
    if reasoning.is_empty() && content.is_empty() {
        return;
    }
    if !reasoning.is_empty() {
        for l in reasoning.lines() {
            lines.push(Line::from(Span::styled(
                format!(" {l}"),
                muted_style().add_modifier(Modifier::ITALIC),
            )));
        }
        if !content.is_empty() {
            lines.push(Line::raw(""));
        }
    }
    if !content.is_empty() {
        let mut md_lines = render_markdown(content, width.saturating_sub(1), palette, icon_mode);
        if content.ends_with('\n') || md_lines.is_empty() {
            md_lines.push(Line::raw(""));
        }
        let last_idx = md_lines.len().saturating_sub(1);
        for (idx, mut md_line) in md_lines.into_iter().enumerate() {
            if idx == last_idx {
                md_line
                    .spans
                    .push(Span::styled("▌", Style::default().fg(palette.cyan)));
            }
            lines.push(md_line);
        }
    } else {
        lines.push(Line::from(Span::styled(
            "▌",
            Style::default().fg(palette.cyan),
        )));
    }
    lines.push(Line::raw(""));
}
