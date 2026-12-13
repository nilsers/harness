mod overlays;
#[cfg(test)]
mod tests;
mod transcript;

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::agent::ExecutionMode;
use crate::theme::Palette;
use crate::tui::{matching_slash_commands, AgentStatus, App, ToastLevel};

use overlays::{
    render_approval_modal, render_effort_selection, render_model_selection,
    render_session_selection, render_session_sidebar, render_slash_autocomplete,
    render_system_prompt_modal,
};
use transcript::render_transcript;

pub const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

const MAX_INPUT_VISIBLE_LINES: usize = 6;

pub fn render(frame: &mut Frame, app: &mut App, palette: &Palette) {
    let area = frame.area();
    let prefix = input_prefix(app);
    let inner_input_width = area
        .width
        .saturating_sub(2)
        .saturating_sub(prefix.len() as u16)
        .max(1) as usize;
    app.last_input_width = inner_input_width;
    let visual_input_lines = compute_visual_input_lines(&app.input, inner_input_width).len();
    let input_height = (visual_input_lines.clamp(1, MAX_INPUT_VISIBLE_LINES) as u16) + 2;
    let queue_height = if app.queued_messages.is_empty() { 0 } else { 1 };
    let search_height = if app.search.active { 1 } else { 0 };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),             // Header
            Constraint::Min(5),                // Transcript
            Constraint::Length(search_height), // Search bar (Ctrl+F)
            Constraint::Length(queue_height),  // Queued follow-up banner
            Constraint::Length(input_height),  // Multi-line input box
            Constraint::Length(1),             // Footer hints
        ])
        .split(area);

    render_header(frame, chunks[0], app, palette);

    app.sidebar_area = None;
    app.sidebar_item_rects.clear();
    let sidebar_as_modal = app.session_sidebar.is_some() && chunks[1].width < 60;
    let transcript_rect = if app.session_sidebar.is_some() && !sidebar_as_modal {
        let split = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(30), Constraint::Length(36)])
            .split(chunks[1]);
        render_transcript(frame, split[0], app, palette);
        app.sidebar_area = Some(split[1]);
        if let Some(ref mut sidebar) = app.session_sidebar {
            let rects = render_session_sidebar(frame, split[1], sidebar, palette);
            app.sidebar_item_rects = rects;
        }
        split[0]
    } else {
        render_transcript(frame, chunks[1], app, palette);
        chunks[1]
    };

    if search_height > 0 {
        render_search_bar(frame, chunks[2], app, palette);
    }
    if queue_height > 0 {
        render_queue_banner(frame, chunks[3], app, palette);
    }
    render_input(frame, chunks[4], app, palette);
    render_footer(frame, chunks[5], app, palette);

    if app.pending_approval.is_none()
        && app.session_selection.is_none()
        && app.model_selection.is_none()
        && app.effort_selection.is_none()
        && !app.show_system_prompt_modal
        && !app.search.active
        && app.rename_mode.is_none()
    {
        let matches = matching_slash_commands(&app.input);
        if !matches.is_empty() {
            let anchor = if queue_height > 0 {
                chunks[3]
            } else {
                chunks[4]
            };
            render_slash_autocomplete(frame, anchor, &matches, app.slash_selected, palette);
        }
    }

    if let Some(ref toast) = app.toast {
        if app.pending_approval.is_none()
            && app.session_selection.is_none()
            && app.model_selection.is_none()
            && app.effort_selection.is_none()
            && !app.show_system_prompt_modal
        {
            render_toast(
                frame,
                transcript_rect,
                &toast.message,
                toast.level,
                app.jump_pill_area.is_some(),
                palette,
            );
        }
    }

    if let Some(ref sel) = app.effort_selection {
        render_effort_selection(frame, area, sel, palette);
    }
    if let Some(ref mut sel) = app.model_selection {
        render_model_selection(frame, area, sel, palette);
    }
    if let Some(ref mut sel) = app.session_selection {
        render_session_selection(frame, area, sel, palette);
    } else if sidebar_as_modal {
        if let Some(ref mut sel) = app.session_sidebar {
            render_session_selection(frame, area, sel, palette);
        }
    }
    if let Some(ref approval) = app.pending_approval {
        render_approval_modal(
            frame,
            area,
            approval.kind,
            &approval.command,
            approval.timeout_secs,
            approval.warning.as_deref(),
            app.approval_scroll,
            palette,
        );
    }
    if app.show_system_prompt_modal {
        render_system_prompt_modal(frame, area, app, palette);
    }
}

pub(super) fn badge_style(color: Color) -> Style {
    Style::default()
        .fg(color)
        .add_modifier(Modifier::REVERSED | Modifier::BOLD)
}

pub(super) fn muted_style() -> Style {
    Style::default().add_modifier(Modifier::DIM)
}

pub(super) fn format_compact_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 10_000 {
        format!("{}k", n / 1_000)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn format_progress_bar(pct: u64, width: usize) -> String {
    let filled = ((pct.min(100) as usize) * width + 50) / 100;
    let filled = filled.min(width);
    let empty = width - filled;
    format!("[{}{}]", "█".repeat(filled), "░".repeat(empty))
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|s| s.width()).sum()
}

fn render_header(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let total_w = area.width as usize;
    let mode_span = match app.mode {
        ExecutionMode::Auto => Span::styled(" AUTO ", badge_style(palette.green)),
        ExecutionMode::Confirm => Span::styled(" CONFIRM ", badge_style(palette.yellow)),
        ExecutionMode::Plan => Span::styled(" PLAN ", badge_style(palette.blue)),
    };

    // Build right-aligned telemetry (mode + context meter), adapting verbosity to width.
    let mut right_spans: Vec<Span<'_>> = vec![mode_span];
    if app.total_tokens > 0 {
        if let Some(pct) = app
            .total_tokens
            .saturating_mul(100)
            .checked_div(app.compact_tokens)
        {
            let pct = pct.min(999);
            let style = if pct > 95 {
                Style::default()
                    .fg(palette.red)
                    .add_modifier(Modifier::BOLD | Modifier::SLOW_BLINK)
            } else if pct >= 80 {
                Style::default()
                    .fg(palette.red)
                    .add_modifier(Modifier::BOLD)
            } else if pct >= 50 {
                Style::default().fg(palette.yellow)
            } else {
                Style::default().fg(palette.green)
            };
            let sys_label = if app.system_prompt_tokens > 0 && total_w >= 110 {
                format!(" sys:{}", format_compact_tokens(app.system_prompt_tokens))
            } else {
                String::new()
            };
            let meter_text = if total_w >= 88 {
                let bar = format_progress_bar(pct, 10);
                format!(
                    " | {bar} {pct}% ({}/{}){sys_label} ",
                    format_compact_tokens(app.total_tokens),
                    format_compact_tokens(app.compact_tokens),
                )
            } else if total_w >= 64 {
                let bar = format_progress_bar(pct, 6);
                format!(" | {bar} {pct}% ")
            } else {
                format!(" {pct}% ")
            };
            right_spans.push(Span::styled(meter_text, style));
        } else {
            right_spans.push(Span::styled(
                format!(" | {} tok ", format_compact_tokens(app.total_tokens)),
                muted_style(),
            ));
        }
    }

    let right_w = spans_width(&right_spans);
    let left_budget = total_w.saturating_sub(right_w + 1);

    let mut left_spans: Vec<Span<'static>> = Vec::new();
    let mut left_w = 0usize;
    let push_if_fits = |spans: &mut Vec<Span<'static>>,
                        used: &mut usize,
                        sp: Span<'static>,
                        budget: usize|
     -> bool {
        let w = sp.width();
        if *used + w <= budget {
            *used += w;
            spans.push(sp);
            true
        } else {
            false
        }
    };

    // High-priority badges
    let brand = if total_w >= 44 { " HARNESS " } else { " H " };
    let _ = push_if_fits(
        &mut left_spans,
        &mut left_w,
        Span::styled(brand, badge_style(palette.cyan)),
        left_budget,
    );
    if app.is_mlx {
        let _ = push_if_fits(&mut left_spans, &mut left_w, Span::raw(" "), left_budget);
        let _ = push_if_fits(
            &mut left_spans,
            &mut left_w,
            Span::styled(" MLX ", badge_style(palette.magenta)),
            left_budget,
        );
    }
    if let Some(effort) = app.reasoning_effort {
        let _ = push_if_fits(&mut left_spans, &mut left_w, Span::raw(" "), left_budget);
        let _ = push_if_fits(
            &mut left_spans,
            &mut left_w,
            Span::styled(
                format!(" R:{} ", effort.as_str()),
                badge_style(palette.blue),
            ),
            left_budget,
        );
    }
    if let Some(ref goal) = app.active_goal {
        let preview_cap = if total_w >= 100 { 24 } else { 12 };
        let preview: String = goal.objective.chars().take(preview_cap).collect();
        let _ = push_if_fits(&mut left_spans, &mut left_w, Span::raw(" "), left_budget);
        let _ = push_if_fits(
            &mut left_spans,
            &mut left_w,
            Span::styled(
                format!(
                    " GOAL {}/{}: {} ",
                    goal.iteration, goal.max_iterations, preview
                ),
                badge_style(palette.yellow),
            ),
            left_budget,
        );
    }

    // Model name (truncate gracefully if narrow)
    let model_rem = left_budget.saturating_sub(left_w + 1);
    if model_rem >= 4 {
        let model_display = if app.model.chars().count() > model_rem {
            let head: String = app
                .model
                .chars()
                .take(model_rem.saturating_sub(1))
                .collect();
            format!("{head}…")
        } else {
            app.model.clone()
        };
        let _ = push_if_fits(&mut left_spans, &mut left_w, Span::raw(" "), left_budget);
        let _ = push_if_fits(
            &mut left_spans,
            &mut left_w,
            Span::styled(model_display, Style::default().add_modifier(Modifier::BOLD)),
            left_budget,
        );
    }

    // Medium-priority: #short_id
    let short_id = app.session.id.rsplit('-').next().unwrap_or(&app.session.id);
    let _ = push_if_fits(
        &mut left_spans,
        &mut left_w,
        Span::styled(format!(" #{short_id}"), muted_style()),
        left_budget,
    );

    // Lower-priority: full workdir, or basename fallback on tighter widths
    let full_wd = format!(" | {}", app.workdir_display);
    if !push_if_fits(
        &mut left_spans,
        &mut left_w,
        Span::styled(full_wd, muted_style()),
        left_budget,
    ) {
        if let Some(base) = app.workdir_display.rsplit('/').find(|seg| !seg.is_empty()) {
            let short_wd = format!(" | …/{base}");
            let _ = push_if_fits(
                &mut left_spans,
                &mut left_w,
                Span::styled(short_wd, muted_style()),
                left_budget,
            );
        }
    }

    let gap = total_w.saturating_sub(left_w + right_w);
    let mut spans = left_spans;
    if gap > 0 {
        spans.push(Span::raw(" ".repeat(gap)));
    } else {
        spans.push(Span::raw(" "));
    }
    spans.extend(right_spans);

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_search_bar(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let total = app.search.match_rows.len();
    let counter = if app.search.query.is_empty() {
        String::new()
    } else if total == 0 {
        "  (no matches)".to_string()
    } else {
        format!("  ({}/{total})", app.search.current_match + 1)
    };
    let badge = Span::styled(" FIND ", badge_style(palette.cyan));
    let query_span = Span::raw(app.search.query.clone());
    let counter_style = if total == 0 && !app.search.query.is_empty() {
        Style::default().fg(palette.red)
    } else {
        muted_style()
    };
    let line = Line::from(vec![
        badge,
        Span::raw(" "),
        query_span,
        Span::styled(counter, counter_style),
        Span::styled("   Enter/↑↓ next·prev · Esc close", muted_style()),
    ]);
    frame.render_widget(Paragraph::new(line), area);

    let cursor_x = area
        .x
        .saturating_add(7)
        .saturating_add(app.search.query.chars().count() as u16)
        .min(area.x + area.width.saturating_sub(1));
    frame.set_cursor_position((cursor_x, area.y));
}

fn render_toast(
    frame: &mut Frame,
    transcript_area: Rect,
    message: &str,
    level: ToastLevel,
    jump_pill_visible: bool,
    palette: &Palette,
) {
    if transcript_area.width < 16 || transcript_area.height < 3 {
        return;
    }
    let color = match level {
        ToastLevel::Info => palette.cyan,
        ToastLevel::Success => palette.green,
        ToastLevel::Warning => palette.yellow,
    };
    let max_text = (transcript_area.width as usize).saturating_sub(6).max(8);
    let truncated = if message.chars().count() > max_text {
        let head: String = message.chars().take(max_text.saturating_sub(1)).collect();
        format!(" {head}… ")
    } else {
        format!(" {message} ")
    };
    let pill_w = (truncated.chars().count() as u16).min(transcript_area.width.saturating_sub(2));
    let bottom_offset = if jump_pill_visible { 3 } else { 2 };
    let y = transcript_area
        .y
        .saturating_add(transcript_area.height.saturating_sub(bottom_offset));
    let x = transcript_area
        .x
        .saturating_add(transcript_area.width.saturating_sub(pill_w + 1));
    let pill_area = Rect {
        x,
        y,
        width: pill_w,
        height: 1,
    };
    frame.render_widget(Clear, pill_area);
    frame.render_widget(
        Paragraph::new(Span::styled(truncated, badge_style(color))),
        pill_area,
    );
}

fn render_queue_banner(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let count = app.queued_messages.len();
    let first = app
        .queued_messages
        .front()
        .map(|s| s.lines().next().unwrap_or("").trim())
        .unwrap_or("");
    let preview: String = first.chars().take(48).collect();
    let ellipsis = if first.chars().count() > 48 {
        "…"
    } else {
        ""
    };
    let line = Line::from(vec![
        Span::styled(format!(" QUEUED ({count}) "), badge_style(palette.yellow)),
        Span::raw(" "),
        Span::styled(format!("{preview}{ellipsis}"), Style::default()),
        Span::styled("  (Esc to edit)", muted_style()),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn input_prefix(app: &App) -> &'static str {
    if app.rename_mode.is_some() {
        "rename> "
    } else if matches!(app.mode, ExecutionMode::Plan) && matches!(app.status, AgentStatus::Idle) {
        "plan> "
    } else {
        "> "
    }
}

/// Splits `input` into wrapped visual lines of at most `width` chars, preserving explicit `\n`.
/// Returns `(line_text, start_char_idx, end_char_idx)` for each visual row.
pub(crate) fn compute_visual_input_lines(input: &str, width: usize) -> Vec<(String, usize, usize)> {
    let width = width.max(1);
    let mut rows: Vec<(String, usize, usize)> = Vec::new();
    let mut current = String::new();
    let mut row_start = 0usize;
    let mut row_len = 0usize;
    let mut char_idx = 0usize;

    for ch in input.chars() {
        if ch == '\n' {
            rows.push((std::mem::take(&mut current), row_start, char_idx));
            char_idx += 1;
            row_start = char_idx;
            row_len = 0;
        } else {
            if row_len >= width {
                rows.push((std::mem::take(&mut current), row_start, char_idx));
                row_start = char_idx;
                row_len = 0;
            }
            current.push(ch);
            row_len += 1;
            char_idx += 1;
        }
    }
    rows.push((current, row_start, char_idx));
    rows
}

fn render_input(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let is_idle = matches!(app.status, AgentStatus::Idle);
    let border_style = if app.rename_mode.is_some() {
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
        .borders(Borders::ALL)
        .border_style(border_style);
    let inner = block.inner(area);
    let prefix = input_prefix(app);
    let prefix_style = if app.rename_mode.is_some() {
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

    let visual_lines = compute_visual_input_lines(&app.input, available);
    let total_chars = app.input.chars().count();
    let cursor = app.cursor.min(total_chars);

    // Locate cursor (row, col) among visual lines.
    let mut cursor_row = visual_lines.len().saturating_sub(1);
    let mut cursor_col = 0usize;
    for (idx, (_, start, end)) in visual_lines.iter().enumerate() {
        if cursor >= *start && cursor <= *end {
            cursor_row = idx;
            cursor_col = cursor - *start;
            // If cursor sits right at a soft-wrap boundary and there is a next wrapped row
            // starting at the same char index, place it on the start of the next row.
            if cursor_col == available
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
        let placeholder = if app.rename_mode.is_some() {
            "Enter new session title…"
        } else if !is_idle {
            "Queue follow-up message… (Enter to queue)"
        } else if matches!(app.mode, ExecutionMode::Plan) {
            "Ask to explore or plan… (/execute to implement)"
        } else {
            "Message Harness… (/ for commands, Shift+Enter for newline)"
        };
        let ph: String = placeholder.chars().take(available).collect();
        vec![Line::from(Span::styled(ph, muted_style()))]
    } else {
        visual_lines
            .iter()
            .skip(scroll_row)
            .take(visible_rows)
            .map(|(text, _, _)| Line::from(Span::raw(text.clone())))
            .collect()
    };

    let block = if visual_lines.len() > 1 {
        block.title_bottom(
            Line::from(Span::styled(
                format!(" Ln {}/{} ", cursor_row + 1, visual_lines.len()),
                muted_style(),
            ))
            .right_aligned(),
        )
    } else {
        block
    };

    let mut prefix_lines: Vec<Line<'static>> = Vec::with_capacity(visible_rows);
    if scroll_row == 0 {
        prefix_lines.push(Line::from(Span::styled(prefix, prefix_style)));
    } else {
        prefix_lines.push(Line::from(Span::styled("…", muted_style())));
    }

    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(prefix_lines), chunks[0]);
    frame.render_widget(Paragraph::new(visible_text), chunks[1]);

    if app.pending_approval.is_none()
        && app.session_selection.is_none()
        && app.session_sidebar.is_none()
        && app.model_selection.is_none()
        && app.effort_selection.is_none()
        && !app.show_system_prompt_modal
        && !app.search.active
        && chunks[1].width > 0
        && chunks[1].height > 0
    {
        let rel_row = (cursor_row.saturating_sub(scroll_row) as u16).min(chunks[1].height - 1);
        let rel_col = (cursor_col as u16).min(chunks[1].width - 1);
        frame.set_cursor_position((chunks[1].x + rel_col, chunks[1].y + rel_row));
    }
}

fn push_shortcut(
    spans: &mut Vec<Span<'static>>,
    key: &'static str,
    label: &'static str,
    accent: Option<Color>,
) {
    if !spans.is_empty() {
        spans.push(Span::raw("  "));
    }
    let key_style = match accent {
        Some(c) => badge_style(c),
        None => Style::default().add_modifier(Modifier::BOLD),
    };
    spans.push(Span::styled(key, key_style));
    spans.push(Span::styled(format!(" {label}"), muted_style()));
}

fn render_footer(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let details_label = if app.expand_details {
        "Collapse"
    } else {
        "Expand"
    };

    if app.effort_selection.is_some() {
        push_shortcut(&mut spans, " j/k ", "Navigate", Some(palette.blue));
        push_shortcut(&mut spans, " Enter ", "Set Effort", Some(palette.green));
        push_shortcut(&mut spans, " Esc ", "Close", None);
    } else if app.model_selection.is_some() {
        push_shortcut(&mut spans, " j/k ", "Navigate", Some(palette.cyan));
        push_shortcut(&mut spans, " Enter ", "Select Model", Some(palette.green));
        push_shortcut(&mut spans, " / ", "Filter", None);
        push_shortcut(&mut spans, " Esc ", "Close", None);
    } else if app.show_system_prompt_modal {
        push_shortcut(&mut spans, " j/k ", "Scroll", Some(palette.cyan));
        push_shortcut(&mut spans, " PgUp/Dn ", "Page", None);
        push_shortcut(&mut spans, " Esc ", "Close", None);
    } else if app.search.active {
        push_shortcut(&mut spans, " Enter/↓ ", "Next", Some(palette.cyan));
        push_shortcut(&mut spans, " Shift+Enter/↑ ", "Prev", None);
        push_shortcut(&mut spans, " Esc ", "Close Search", None);
    } else if app.session_sidebar.is_some() {
        push_shortcut(&mut spans, " j/k ", "Navigate", Some(palette.cyan));
        push_shortcut(&mut spans, " Enter ", "Resume", Some(palette.green));
        push_shortcut(&mut spans, " / ", "Filter", None);
        push_shortcut(&mut spans, " r ", "Rename", None);
        push_shortcut(&mut spans, " d ", "Delete", Some(palette.red));
        push_shortcut(&mut spans, " Esc ", "Close", None);
    } else if app.rename_mode.is_some() {
        push_shortcut(&mut spans, " Enter ", "Save Title", Some(palette.yellow));
        push_shortcut(&mut spans, " Esc ", "Cancel", None);
    } else if matches!(app.status, AgentStatus::AwaitingApproval) {
        push_shortcut(&mut spans, " y/Enter ", "Approve", Some(palette.green));
        push_shortcut(&mut spans, " n/Esc ", "Decline", Some(palette.red));
        push_shortcut(&mut spans, " a ", "Approve All", Some(palette.cyan));
        push_shortcut(&mut spans, " j/k ", "Scroll", None);
    } else if !matches!(app.status, AgentStatus::Idle) {
        push_shortcut(&mut spans, " Enter ", "Queue", Some(palette.yellow));
        push_shortcut(&mut spans, " Ctrl+C ", "Cancel", Some(palette.red));
        push_shortcut(&mut spans, " Ctrl+E ", details_label, None);
        push_shortcut(&mut spans, " Ctrl+S ", "Sessions", None);
        push_shortcut(&mut spans, " PgUp/Dn ", "Scroll", None);
    } else if matches!(app.mode, ExecutionMode::Plan) {
        push_shortcut(&mut spans, " /execute ", "Implement", Some(palette.blue));
        push_shortcut(&mut spans, " Shift+Tab ", "Exit Plan", Some(palette.cyan));
        push_shortcut(&mut spans, " Shift+Enter ", "Newline", None);
        push_shortcut(&mut spans, " Ctrl+S ", "Sessions", None);
        push_shortcut(&mut spans, " Ctrl+E ", details_label, None);
    } else {
        let mode_label = match app.mode {
            ExecutionMode::Auto => "Confirm",
            ExecutionMode::Confirm => "Auto",
            ExecutionMode::Plan => "Plan",
        };
        push_shortcut(&mut spans, " Enter ", "Send", Some(palette.cyan));
        push_shortcut(&mut spans, " Shift+Tab ", "Plan", None);
        push_shortcut(&mut spans, " Ctrl+A ", mode_label, None);
        push_shortcut(&mut spans, " Ctrl+S ", "Sessions", None);
        push_shortcut(&mut spans, " Ctrl+F ", "Find", None);
        push_shortcut(&mut spans, " Ctrl+E ", details_label, None);
        push_shortcut(&mut spans, " Ctrl+P ", "Prompt", None);
        push_shortcut(&mut spans, " Ctrl+Y ", "Copy", None);
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}
