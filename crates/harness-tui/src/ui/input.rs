//! Input editor rendering: prefix badge, visual line wrapping, fenced-code
//! highlighting, and the framed input box with cursor placement.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::state::{AgentStatus, UiState};
use crate::theme::Palette;
use harness_agent::agent::ExecutionMode;

use super::muted_style;

pub struct InputView<'a> {
    pub input: &'a str,
    pub cursor: usize,
    pub mode: ExecutionMode,
    pub status: AgentStatus,
    pub rename: bool,
    pub blocking_modal: bool,
    pub session_sidebar: bool,
    pub search_active: bool,
}

impl<'a> InputView<'a> {
    pub fn from_state(app: &'a UiState) -> Self {
        Self {
            input: &app.input,
            cursor: app.cursor,
            mode: app.mode,
            status: app.status.clone(),
            rename: app.rename_mode.is_some(),
            blocking_modal: app.has_blocking_modal(),
            session_sidebar: app.session_sidebar.is_some(),
            search_active: app.search.active,
        }
    }
}

pub(super) fn input_prefix(app: &InputView) -> &'static str {
    if app.rename {
        " rename> "
    } else if matches!(app.mode, ExecutionMode::Plan) && matches!(app.status, AgentStatus::Idle) {
        " plan> "
    } else {
        " "
    }
}

pub(crate) fn compute_visual_input_lines(input: &str, width: usize) -> Vec<(String, usize, usize)> {
    let width = width.max(1);
    let mut rows: Vec<(String, usize, usize)> = Vec::new();
    let mut current = String::new();
    let mut row_start = 0usize;
    let mut row_width = 0usize;
    let mut char_idx = 0usize;

    for ch in input.chars() {
        if ch == '\n' {
            rows.push((std::mem::take(&mut current), row_start, char_idx));
            char_idx += 1;
            row_start = char_idx;
            row_width = 0;
        } else {
            let ch_w = Span::raw(ch.to_string()).width();
            if row_width > 0 && row_width + ch_w > width {
                rows.push((std::mem::take(&mut current), row_start, char_idx));
                row_start = char_idx;
                row_width = 0;
            }
            current.push(ch);
            row_width += ch_w;
            char_idx += 1;
        }
    }
    rows.push((current, row_start, char_idx));
    rows
}

/// Walk the input text and mark which lines sit inside a fenced code block,
/// along with the active language tag. Returns one entry per logical line.
fn classify_input_fences(input: &str) -> Vec<(bool, String)> {
    let mut in_fence = false;
    let mut lang = String::new();
    let mut out = Vec::new();
    for line in input.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if in_fence {
                in_fence = false;
                lang.clear();
                out.push((true, String::new()));
            } else {
                in_fence = true;
                lang = trimmed.trim_start_matches('`').trim().to_string();
                out.push((true, String::new()));
            }
            continue;
        }
        out.push((in_fence, lang.clone()));
    }
    out
}

pub(super) fn render_input(
    frame: &mut Frame,
    area: Rect,
    app: &InputView,
    visual_lines: &[(String, usize, usize)],
    palette: &Palette,
) {
    let is_idle = matches!(app.status, AgentStatus::Idle);
    let border_style = if app.rename {
        Style::default()
            .fg(palette.yellow)
            .add_modifier(Modifier::BOLD)
    } else if is_idle {
        match app.mode {
            ExecutionMode::Plan => Style::default()
                .fg(palette.blue)
                .add_modifier(Modifier::BOLD),
            _ => Style::default().fg(palette.cyan),
        }
    } else {
        muted_style()
    };

    let block = Block::default()
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(border_style);
    let inner = block.inner(area);
    let prefix = input_prefix(app);
    let prefix_style = if app.rename {
        Style::default()
            .fg(palette.yellow)
            .add_modifier(Modifier::BOLD)
    } else if matches!(app.mode, ExecutionMode::Plan) && is_idle {
        Style::default()
            .fg(palette.blue)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(prefix.len() as u16), Constraint::Min(1)])
        .split(inner);
    let available = chunks[1].width.max(1) as usize;
    let visible_rows = chunks[1].height.max(1) as usize;

    let total_chars = app.input.chars().count();
    let cursor = app.cursor.min(total_chars);

    let mut cursor_row = visual_lines.len().saturating_sub(1);
    let mut cursor_col = 0usize;
    for (idx, (row_text, start, end)) in visual_lines.iter().enumerate() {
        if cursor >= *start && cursor <= *end {
            cursor_row = idx;
            let prefix_chars = cursor - *start;
            let prefix_str: String = row_text.chars().take(prefix_chars).collect();
            cursor_col = Span::raw(prefix_str.as_str()).width();
            if cursor_col >= available
                && idx + 1 < visual_lines.len()
                && visual_lines[idx + 1].1 == cursor
            {
                cursor_row = idx + 1;
                cursor_col = 0;
            }
            break;
        }
    }

    let scroll_row = if cursor_row >= visible_rows {
        cursor_row + 1 - visible_rows
    } else {
        0
    };

    let visible_text: Vec<Line<'static>> = if app.input.is_empty() {
        let placeholder = if app.rename {
            "Enter new session title…"
        } else if !is_idle {
            "Queue follow-up message… (Enter to queue)"
        } else if matches!(app.mode, ExecutionMode::Plan) {
            "Ask to explore or plan… (/execute to implement)"
        } else {
            "Message Harness… (/ for commands, Ctrl+J or Shift+Enter newline, multi-line paste supported)"
        };
        let ph = super::format::truncate_preview(placeholder, available);
        vec![Line::from(Span::styled(ph, muted_style()))]
    } else {
        let fence_flags = classify_input_fences(app.input);
        // Each visual row's char range [start, end) maps to one logical line.
        let line_starts: Vec<usize> = {
            let mut starts = vec![0usize];
            let mut ci = 0usize;
            for ch in app.input.chars() {
                ci += 1;
                if ch == '\n' {
                    starts.push(ci);
                }
            }
            starts
        };
        visual_lines
            .iter()
            .skip(scroll_row)
            .take(visible_rows)
            .map(|(text, start, _)| {
                let logical_idx = line_starts
                    .partition_point(|&ls| ls <= *start)
                    .saturating_sub(1);
                let (in_code, lang) = fence_flags
                    .get(logical_idx)
                    .map_or((false, String::new()), |(c, l)| (*c, l.clone()));
                if in_code {
                    if let Some(spans) =
                        crate::markdown::highlight_input_code_line(text, &lang, palette)
                    {
                        return Line::from(spans);
                    }
                }
                Line::from(Span::raw(text.clone()))
            })
            .collect()
    };

    let mut block = block;
    if visual_lines.len() > 1 {
        block = block.title(
            Line::from(Span::styled(
                format!(" Ln {}/{} ", cursor_row + 1, visual_lines.len()),
                muted_style(),
            ))
            .right_aligned(),
        );
    }

    let mut prefix_lines: Vec<Line<'static>> = Vec::with_capacity(visible_rows);
    if scroll_row == 0 {
        prefix_lines.push(Line::from(Span::styled(prefix, prefix_style)));
    } else {
        prefix_lines.push(Line::from(Span::styled("…", muted_style())));
    }

    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(prefix_lines), chunks[0]);
    frame.render_widget(Paragraph::new(visible_text), chunks[1]);

    if !app.blocking_modal
        && !app.session_sidebar
        && !app.search_active
        && chunks[1].width > 0
        && chunks[1].height > 0
    {
        let rel_row = (cursor_row.saturating_sub(scroll_row) as u16).min(chunks[1].height - 1);
        let rel_col = (cursor_col as u16).min(chunks[1].width - 1);
        frame.set_cursor_position((chunks[1].x + rel_col, chunks[1].y + rel_row));
    }
}
