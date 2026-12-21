mod cache;
mod format;
mod input;
pub(crate) mod overlays;
mod search;
mod status;
mod streaming;
#[cfg(test)]
mod tests;
mod transcript;
mod transcript_item;
mod welcome;

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::Frame;

use crate::theme::Palette;
use crate::tui::{matching_slash_commands, AgentStatus, App, ToastLevel};
use harness_core::agent::ExecutionMode;

pub use cache::TranscriptRow;
pub use format::suggest_error_remediation;
pub(crate) use input::compute_visual_input_lines;
use input::{input_prefix, render_input};
use overlays::{
    render_approval_modal, render_effort_selection, render_elicitation_modal, render_help_overlay,
    render_mention_autocomplete, render_model_selection, render_session_selection,
    render_session_sidebar, render_skill_selection, render_slash_autocomplete,
    render_system_prompt_modal, render_upgrade_selection,
};
use transcript::render_transcript;
pub use transcript_item::{is_read_tool_command, parse_tool_path, ToolPath};

pub const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

const MAX_INPUT_VISIBLE_LINES: usize = 6;

pub fn render(frame: &mut Frame, app: &mut App, palette: &Palette) {
    let area = frame.area();
    let prefix = input_prefix(app);
    let inner_input_width = area.width.saturating_sub(prefix.len() as u16).max(1) as usize;
    app.last_input_width = inner_input_width;
    let visual_input_lines = compute_visual_input_lines(&app.input, inner_input_width);
    let input_height = (visual_input_lines.len().clamp(1, MAX_INPUT_VISIBLE_LINES) as u16) + 2;
    let queue_height = if app.queued_messages.is_empty() { 0 } else { 1 };
    let search_height = if app.search.active { 1 } else { 0 };

    let topbar_height: u16 = 1;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(topbar_height), // Topbar (version)
            Constraint::Min(5),                // Borderless transcript
            Constraint::Length(search_height), // Search bar (Ctrl+F)
            Constraint::Length(queue_height),  // Queued follow-up banner
            Constraint::Length(input_height),  // Open-sided multi-line input
            Constraint::Length(2),             // Quiet 2-line status bar
        ])
        .split(area);

    app.sidebar_area = None;
    app.sidebar_item_rects.clear();
    let sidebar_as_modal = app.session_sidebar.is_some() && chunks[1].width < 60;
    let transcript_rect = if app.session_sidebar.is_some() && !sidebar_as_modal {
        let sidebar_width = if area.width < 110 { 28 } else { 36 };
        let split = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(30), Constraint::Length(sidebar_width)])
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
    render_input(frame, chunks[4], app, &visual_input_lines, palette);
    render_status_footer(frame, chunks[5], app, palette);
    render_topbar(frame, chunks[0], app, palette);

    if !app.has_blocking_modal() && !app.search.active && app.rename_mode.is_none() {
        let matches = matching_slash_commands(&app.input);
        if !matches.is_empty() {
            let anchor = if queue_height > 0 {
                chunks[3]
            } else {
                chunks[4]
            };
            render_slash_autocomplete(frame, anchor, &matches, app.slash_selected, palette);
        } else if !app.mention_dismissed {
            if let Some((_, candidates)) = &app.mention_cache {
                let mention = crate::tui::find_mention(&app.input, app.cursor);
                if mention.is_some() && !candidates.is_empty() {
                    let anchor = if queue_height > 0 {
                        chunks[3]
                    } else {
                        chunks[4]
                    };
                    render_mention_autocomplete(
                        frame,
                        anchor,
                        &app.workdir,
                        candidates,
                        app.mention_selected,
                        palette,
                    );
                }
            }
        }
    }

    if !app.toast_stack.is_empty() && !app.has_blocking_modal() {
        render_toast_stack(frame, transcript_rect, app, palette);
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
            approval.kind.clone(),
            &approval.command,
            approval.timeout_secs,
            approval.warning.as_deref(),
            approval.background,
            app.approval_scroll,
            palette,
        );
    }
    if let Some(ref elicitation) = app.pending_elicitation {
        render_elicitation_modal(
            frame,
            area,
            &elicitation.server,
            &elicitation.tool,
            &elicitation.request,
            app.approval_scroll,
            palette,
        );
    }
    if app.show_system_prompt_modal {
        render_system_prompt_modal(frame, area, app, palette);
    }
    if let Some(ref sel) = app.upgrade_selection {
        render_upgrade_selection(frame, area, sel, palette);
    }
    if let Some(ref mut sel) = app.skill_selection {
        render_skill_selection(frame, area, sel, palette, app.icon_mode);
    }
    if app.show_help_modal {
        render_help_overlay(frame, area, app, palette);
    }
}

pub(super) fn extend_band_backgrounds(buf: &mut Buffer, area: Rect, palette: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    for y in area.y..area.y + area.height {
        let mut is_cap_row = false;
        let mut row_bg: Option<Color> = None;
        for x in area.x..area.x + area.width {
            let cell = &buf[(x, y)];
            let sym = cell.symbol();
            if (sym == "▄" || sym == "▀") && cell.fg == palette.code_bg {
                is_cap_row = true;
                break;
            }
            if row_bg.is_none() && palette.is_band_bg(cell.bg) {
                row_bg = Some(cell.bg);
            }
        }
        if is_cap_row {
            continue;
        }
        if let Some(bg) = row_bg {
            for x in area.x..area.x + area.width {
                let cell = &mut buf[(x, y)];
                if cell.bg == Color::Reset {
                    cell.set_bg(bg);
                }
            }
        }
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

pub(crate) fn format_compact_tokens(n: u64) -> String {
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

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|s| s.width()).sum()
}

pub(super) fn shorten_home(path: &str) -> String {
    static HOME_DIR: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let home = HOME_DIR.get_or_init(|| {
        std::env::var_os("HOME")
            .and_then(|h| h.into_string().ok())
            .filter(|h| !h.is_empty())
    });
    if let Some(home) = home.as_deref() {
        if path == home {
            return "~".to_string();
        }
        if let Some(rest) = path.strip_prefix(home) {
            if rest.starts_with('/') {
                return format!("~{rest}");
            }
        }
    }
    path.to_string()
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
        .saturating_add(Span::raw(app.search.query.as_str()).width() as u16)
        .min(area.x + area.width.saturating_sub(1));
    frame.set_cursor_position((cursor_x, area.y));
}

fn render_toast_stack(frame: &mut Frame, transcript_area: Rect, app: &App, palette: &Palette) {
    let jump_pill_visible = app.unread_below || app.jump_pill_area.is_some();
    let count = app.toast_stack.len();
    for (idx, toast) in app.toast_stack.iter().enumerate() {
        let offset_from_bottom = count - idx; // 1 = newest (lowest)
        render_toast(
            frame,
            transcript_area,
            &toast.message,
            toast.level,
            jump_pill_visible,
            palette,
            offset_from_bottom,
        );
    }
}

fn render_toast(
    frame: &mut Frame,
    transcript_area: Rect,
    message: &str,
    level: ToastLevel,
    jump_pill_visible: bool,
    palette: &Palette,
    offset_from_bottom: usize,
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
    let preview = format::truncate_preview(message, max_text);
    let truncated = format!(" {preview} ");
    let pill_w =
        (Span::raw(truncated.as_str()).width() as u16).min(transcript_area.width.saturating_sub(2));
    let base_offset: u16 = if jump_pill_visible { 3 } else { 2 };
    let bottom_offset = base_offset.saturating_add(offset_from_bottom.saturating_sub(1) as u16);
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

fn render_topbar(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let version = env!("CARGO_PKG_VERSION");
    let mut spans = vec![
        Span::styled(format!(" harness v{version} "), badge_style(palette.cyan)),
        Span::styled(
            format!(" turn {} ", app.turn_count),
            badge_style(palette.green),
        ),
    ];
    if let Some(mode) = app.vim_mode {
        let (label, color) = match mode {
            crate::tui::VimMode::Normal => ("NORMAL", palette.yellow),
            crate::tui::VimMode::Insert => ("INSERT", palette.green),
        };
        spans.push(Span::styled(format!(" -- {label} -- "), badge_style(color)));
    }
    let title = app.session.title.trim();
    if !title.is_empty() && title != harness_core::session::Session::DEFAULT_TITLE {
        let used_w = spans_width(&spans);
        let avail = (area.width as usize).saturating_sub(used_w + 3);
        if avail >= 8 {
            let shown = format::truncate_preview(title, avail);
            spans.push(Span::raw("  "));
            spans.push(Span::styled(shown, muted_style()));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(std::mem::take(&mut spans))), area);
}

fn render_status_footer(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let total_w = area.width as usize;
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(area);

    let short_wd = shorten_home(&app.workdir_display);
    let branch_part = app
        .git_branch
        .as_deref()
        .map(|b| format!(" ({b})"))
        .unwrap_or_default();
    let jobs_span = (app.active_jobs > 0).then(|| {
        Span::styled(
            format!(
                " {} job{} ",
                app.active_jobs,
                if app.active_jobs == 1 { "" } else { "s" }
            ),
            badge_style(palette.green),
        )
    });
    let goal_span = app.active_goal.as_ref().map(|goal| {
        let preview_cap = if total_w >= 90 { 28 } else { 14 };
        let preview: String = goal.objective.chars().take(preview_cap).collect();
        Span::styled(
            format!(
                " GOAL {}{}: {} ",
                goal.iteration,
                goal.max_iterations
                    .map(|m| format!("/{m}"))
                    .unwrap_or_default(),
                preview
            ),
            badge_style(palette.yellow),
        )
    });
    let reserved = jobs_span.as_ref().map(|s| s.width() + 1).unwrap_or(0)
        + goal_span.as_ref().map(|s| s.width() + 2).unwrap_or(0);
    let left_raw = format!("{short_wd}{branch_part}");
    let left_budget = total_w.saturating_sub(reserved + 2);
    let left_line1 = if left_budget >= 6 {
        format!(" {}", format::truncate_preview(&left_raw, left_budget))
    } else {
        format!(" {left_raw}")
    };

    let mut line1_spans: Vec<Span<'static>> = vec![Span::styled(left_line1, muted_style())];
    if let Some(js) = jobs_span {
        line1_spans.push(Span::raw(" "));
        line1_spans.push(js);
    }
    if let Some(gs) = goal_span {
        let left_w = spans_width(&line1_spans);
        let right_w = gs.width();
        let gap = total_w.saturating_sub(left_w + right_w + 1);
        if gap > 0 {
            line1_spans.push(Span::raw(" ".repeat(gap)));
        } else {
            line1_spans.push(Span::raw(" "));
        }
        line1_spans.push(gs);
    }
    frame.render_widget(Paragraph::new(Line::from(line1_spans)), rows[0]);

    let mut modal_spans: Vec<Span<'static>> = Vec::new();
    if app.effort_selection.is_some() {
        push_shortcut(&mut modal_spans, " j/k ", "Navigate", Some(palette.blue));
        push_shortcut(
            &mut modal_spans,
            " Enter ",
            "Set Effort",
            Some(palette.green),
        );
        push_shortcut(&mut modal_spans, " Esc ", "Close", None);
    } else if app.model_selection.is_some() {
        push_shortcut(&mut modal_spans, " j/k ", "Navigate", Some(palette.cyan));
        push_shortcut(
            &mut modal_spans,
            " Enter ",
            "Select Model",
            Some(palette.green),
        );
        push_shortcut(&mut modal_spans, " / ", "Filter", None);
        push_shortcut(&mut modal_spans, " Esc ", "Close", None);
    } else if app.show_system_prompt_modal {
        push_shortcut(&mut modal_spans, " j/k ", "Scroll", Some(palette.cyan));
        push_shortcut(&mut modal_spans, " PgUp/Dn ", "Page", None);
        push_shortcut(&mut modal_spans, " Esc ", "Close", None);
    } else if app.search.active {
        push_shortcut(&mut modal_spans, " Enter/↓ ", "Next", Some(palette.cyan));
        push_shortcut(&mut modal_spans, " Shift+Enter/↑ ", "Prev", None);
        push_shortcut(&mut modal_spans, " Esc ", "Close Search", None);
    } else if app.session_selection.is_some() || app.session_sidebar.is_some() {
        push_shortcut(&mut modal_spans, " j/k ", "Navigate", Some(palette.cyan));
        push_shortcut(&mut modal_spans, " Enter ", "Resume", Some(palette.green));
        push_shortcut(&mut modal_spans, " / ", "Filter", None);
        push_shortcut(&mut modal_spans, " r ", "Rename", None);
        push_shortcut(&mut modal_spans, " d ", "Delete", Some(palette.red));
        push_shortcut(&mut modal_spans, " Esc ", "Close", None);
    } else if app.skill_selection.is_some() {
        push_shortcut(&mut modal_spans, " j/k ", "Navigate", Some(palette.cyan));
        push_shortcut(&mut modal_spans, " Enter ", "Select", Some(palette.green));
        push_shortcut(&mut modal_spans, " Tab ", "Details", None);
        push_shortcut(&mut modal_spans, " / ", "Filter", None);
        push_shortcut(&mut modal_spans, " r ", "Reload", None);
        push_shortcut(&mut modal_spans, " Esc ", "Close", None);
    } else if app.upgrade_selection.is_some() {
        push_shortcut(&mut modal_spans, " Enter ", "Upgrade", Some(palette.green));
        push_shortcut(&mut modal_spans, " Esc ", "Dismiss", None);
    } else if app.show_help_modal {
        push_shortcut(&mut modal_spans, " j/k ", "Scroll", Some(palette.cyan));
        push_shortcut(&mut modal_spans, " PgUp/Dn ", "Page", None);
        push_shortcut(&mut modal_spans, " Home/End ", "Top/Bot", None);
        push_shortcut(&mut modal_spans, " Esc/? ", "Close", None);
    } else if app.rename_mode.is_some() {
        push_shortcut(
            &mut modal_spans,
            " Enter ",
            "Save Title",
            Some(palette.yellow),
        );
        push_shortcut(&mut modal_spans, " Esc ", "Cancel", None);
    } else if matches!(app.status, AgentStatus::AwaitingApproval) {
        let approve_key = if app
            .pending_approval
            .as_ref()
            .is_some_and(|p| p.warning.is_some())
        {
            " y "
        } else {
            " y/Enter "
        };
        push_shortcut(
            &mut modal_spans,
            approve_key,
            "Approve",
            Some(palette.green),
        );
        push_shortcut(&mut modal_spans, " n/Esc ", "Decline", Some(palette.red));
        push_shortcut(&mut modal_spans, " a ", "Approve All", Some(palette.cyan));
        push_shortcut(&mut modal_spans, " j/k ", "Scroll", None);
    }

    if !modal_spans.is_empty() {
        modal_spans.insert(0, Span::raw(" "));
        frame.render_widget(Paragraph::new(Line::from(modal_spans)), rows[1]);
        return;
    }

    let mode_tag = match app.mode {
        ExecutionMode::Auto => "(auto)",
        ExecutionMode::Confirm => "(confirm)",
        ExecutionMode::Plan => "(plan)",
        ExecutionMode::Yolo => "(yolo)",
    };
    let mode_style = match app.mode {
        ExecutionMode::Plan => Style::default().fg(palette.blue),
        ExecutionMode::Confirm => Style::default().fg(palette.yellow),
        ExecutionMode::Yolo => Style::default().fg(palette.red),
        ExecutionMode::Auto => muted_style(),
    };

    let mut left_spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    let used_context = app.active_context_tokens();
    if used_context > 0 || app.total_tokens > 0 {
        if app.prompt_tokens > 0 || app.completion_tokens > 0 {
            left_spans.push(Span::styled(
                format!(
                    "↑{} ↓{} ",
                    format_compact_tokens(app.prompt_tokens),
                    format_compact_tokens(app.completion_tokens)
                ),
                muted_style(),
            ));
        }
        if app.session_cost > 0.0 {
            left_spans.push(Span::styled(
                format!("{} ", harness_core::pricing::format_cost(app.session_cost)),
                muted_style(),
            ));
        }
        let window_limit = if app.context_window > 0 {
            app.context_window
        } else {
            app.compact_tokens
        };
        if window_limit > 0 {
            let pct_f = (used_context as f64 / window_limit as f64) * 100.0;
            let pct_str = if pct_f < 10.0 {
                format!("{pct_f:.1}%")
            } else {
                format!("{:.0}%", pct_f.min(999.0))
            };
            let near_compact = app.compact_tokens > 0
                && used_context.saturating_mul(100) >= app.compact_tokens.saturating_mul(90);
            let pct_style = if pct_f >= 75.0 || near_compact {
                Style::default()
                    .fg(palette.red)
                    .add_modifier(Modifier::BOLD)
            } else if pct_f >= 50.0 {
                Style::default().fg(palette.yellow)
            } else {
                muted_style()
            };
            left_spans.push(Span::styled(
                format!("{pct_str}/{} ", format_compact_tokens(window_limit)),
                pct_style,
            ));
        }
    }
    left_spans.push(Span::styled(mode_tag, mode_style));
    if app.debug_mode {
        left_spans.push(Span::styled(
            " (debug)",
            Style::default().fg(palette.magenta),
        ));
    }

    let mut right_parts = vec![app.model.clone()];
    if let Some(effort) = app.reasoning_effort {
        right_parts.push(effort.as_str().to_string());
    }
    if app.is_mlx && !app.model.to_ascii_lowercase().contains("mlx") {
        right_parts.push("mlx".to_string());
    }
    let right_full = format!("{} ", right_parts.join(" • "));

    let left_w = spans_width(&left_spans);
    let right_budget = total_w.saturating_sub(left_w + 1);
    let right_text = if right_full.chars().count() > right_budget && right_budget >= 5 {
        let head: String = right_full
            .chars()
            .take(right_budget.saturating_sub(2))
            .collect();
        format!("{head}… ")
    } else if right_budget < 5 {
        String::new()
    } else {
        right_full
    };

    let right_w = right_text.chars().count();
    let gap = total_w.saturating_sub(left_w + right_w);
    let mut line2_spans = left_spans;
    if gap > 0 && !right_text.is_empty() {
        line2_spans.push(Span::raw(" ".repeat(gap)));
    }
    if !right_text.is_empty() {
        line2_spans.push(Span::styled(right_text, muted_style()));
    }

    frame.render_widget(Paragraph::new(Line::from(line2_spans)), rows[1]);
}
