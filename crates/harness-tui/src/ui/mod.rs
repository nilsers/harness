mod cache;
mod format;
mod input;
pub(crate) mod overlays;
mod search;
mod status;
mod streaming;
mod tasks;
#[cfg(test)]
mod tests;
pub mod transcript;
mod transcript_item;
mod welcome;

use ratatui::backend::Backend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::{Frame, Terminal};

use crate::slash_commands::matching_slash_commands;
use crate::state::{AgentStatus, ToastLevel, UiState};
use crate::theme::Palette;
use harness_agent::agent::ExecutionMode;

pub use cache::TranscriptRow;
pub use format::suggest_error_remediation;
pub(crate) use input::compute_visual_input_lines;
use input::{input_prefix, render_input, InputView};
use overlays::{
    render_approval_modal, render_decisions_modal, render_effort_selection,
    render_elicitation_modal, render_help_overlay, render_mcp_selection,
    render_mention_autocomplete, render_model_selection, render_provider_selection,
    render_session_selection, render_session_sidebar, render_skill_selection,
    render_slash_autocomplete, render_system_prompt_modal, render_upgrade_selection,
};
use tasks::{
    render_tasks_bar, render_tasks_drawer, tasks_bar_height, tasks_drawer_height, TasksBarProps,
};
use transcript::{apply_transcript_render, render_transcript};
pub use transcript_item::{is_read_tool_command, parse_tool_path, ToolPath};

pub const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

const MAX_INPUT_VISIBLE_LINES: usize = 6;

#[derive(Clone)]
pub struct RenderOutput {
    pub layout: RenderLayout,
    pub transcript: transcript::TranscriptRender,
}

impl RenderLayout {
    fn empty() -> Self {
        Self {
            transcript_width: 0,
            transcript: None,
            tasks_bar_area: None,
            sidebar_area: None,
            sidebar_item_rects: Vec::new(),
            last_input_width: 1,
        }
    }
}

impl Default for RenderOutput {
    fn default() -> Self {
        Self {
            layout: RenderLayout::empty(),
            transcript: transcript::TranscriptRender::default(),
        }
    }
}

#[derive(Clone)]
pub struct RenderLayout {
    pub transcript_width: u16,
    pub transcript: Option<transcript::TranscriptRender>,

    pub tasks_bar_area: Option<Rect>,
    pub sidebar_area: Option<Rect>,
    pub sidebar_item_rects: Vec<(Rect, usize)>,
    pub last_input_width: usize,
}

pub fn prepare_render_layout(app: &UiState, area: Rect) -> RenderLayout {
    let prefix = input_prefix(&InputView::from_state(app));
    let inner_input_width = area.width.saturating_sub(prefix.len() as u16).max(1) as usize;
    let visual_input_lines = compute_visual_input_lines(&app.input, inner_input_width);
    let input_height = (visual_input_lines.len().clamp(1, MAX_INPUT_VISIBLE_LINES) as u16) + 2;
    let queue_height = if app.queued_messages.is_empty() { 0 } else { 1 };
    let attachment_height = if app.pending_images.is_empty() { 0 } else { 1 };
    let search_height = if app.search.active { 1 } else { 0 };
    let topbar_height = topbar_visible(app) as u16;
    let footer_height = status_footer_height(app) as u16;
    let bar_height = tasks_bar_height(app.tasks_enabled, &app.tasks);
    let available_for_drawer = area.height.saturating_sub(
        topbar_height
            + bar_height
            + search_height
            + queue_height
            + attachment_height
            + input_height
            + footer_height
            + 5,
    );
    let drawer_height = tasks_drawer_height(
        app.tasks_enabled,
        &app.tasks,
        app.show_tasks_drawer,
        available_for_drawer,
    );
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(topbar_height),
            Constraint::Min(5),
            Constraint::Length(drawer_height),
            Constraint::Length(bar_height),
            Constraint::Length(search_height),
            Constraint::Length(queue_height),
            Constraint::Length(attachment_height),
            Constraint::Length(input_height),
            Constraint::Length(footer_height),
        ])
        .split(area);
    let transcript_width = if app.session_sidebar.is_some() && chunks[1].width >= 60 {
        let sidebar_width = if area.width < 110 { 28 } else { 36 };
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(30), Constraint::Length(sidebar_width)])
            .split(chunks[1])[0]
            .width
    } else {
        chunks[1].width
    };
    RenderLayout {
        transcript_width,
        transcript: None,
        tasks_bar_area: None,
        sidebar_area: None,
        sidebar_item_rects: Vec::new(),
        last_input_width: area.width.saturating_sub(prefix.len() as u16).max(1) as usize,
    }
}

pub fn draw<B: Backend>(
    terminal: &mut Terminal<B>,
    app: &mut UiState,
    palette: &Palette,
) -> std::io::Result<()> {
    let size = terminal.size()?;
    let area = Rect::new(0, 0, size.width, size.height);
    let layout = prepare_render(app, area, palette);
    let mut output = RenderOutput::default();
    terminal.draw(|frame| {
        output = render(frame, app, palette, &layout);
    })?;
    apply_render(app, output);
    Ok(())
}

pub fn apply_render(app: &mut UiState, output: RenderOutput) {
    apply_transcript_render(app, output.transcript);
    let layout = output.layout;
    app.tasks_bar_area = layout.tasks_bar_area;
    app.sidebar_area = layout.sidebar_area;
    app.sidebar_item_rects = layout.sidebar_item_rects;
    app.last_input_width = layout.last_input_width;
}

pub fn prepare_render(app: &mut UiState, area: Rect, palette: &Palette) -> RenderLayout {
    let layout = prepare_render_layout(app, area);
    transcript::prepare_transcript_cache(app, layout.transcript_width, palette);
    layout
}

pub fn render(
    frame: &mut Frame,
    app: &UiState,
    palette: &Palette,
    layout: &RenderLayout,
) -> RenderOutput {
    let area = frame.area();
    let mut layout = layout.clone();
    let inner_input_width = layout.last_input_width;
    let visual_input_lines = compute_visual_input_lines(&app.input, inner_input_width);
    let input_height = (visual_input_lines.len().clamp(1, MAX_INPUT_VISIBLE_LINES) as u16) + 2;
    let queue_height = if app.queued_messages.is_empty() { 0 } else { 1 };
    let attachment_height = if app.pending_images.is_empty() { 0 } else { 1 };
    let search_height = if app.search.active { 1 } else { 0 };

    let topbar_height = topbar_visible(app) as u16;
    let footer_height = status_footer_height(app) as u16;
    let bar_height = tasks_bar_height(app.tasks_enabled, &app.tasks);
    let available_for_drawer = area.height.saturating_sub(
        topbar_height
            + bar_height
            + search_height
            + queue_height
            + attachment_height
            + input_height
            + footer_height
            + 5,
    );
    let drawer_height = tasks_drawer_height(
        app.tasks_enabled,
        &app.tasks,
        app.show_tasks_drawer,
        available_for_drawer,
    );
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(topbar_height),
            Constraint::Min(5),
            Constraint::Length(drawer_height),
            Constraint::Length(bar_height),
            Constraint::Length(search_height),
            Constraint::Length(queue_height),
            Constraint::Length(attachment_height),
            Constraint::Length(input_height),
            Constraint::Length(footer_height),
        ])
        .split(area);
    layout.tasks_bar_area = (bar_height > 0).then_some(chunks[3]);

    layout.sidebar_area = None;
    layout.sidebar_item_rects.clear();
    let sidebar_as_modal = app.session_sidebar.is_some() && chunks[1].width < 60;
    let transcript_rect = if app.session_sidebar.is_some() && !sidebar_as_modal {
        let sidebar_width = if area.width < 110 { 28 } else { 36 };
        let split = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(30), Constraint::Length(sidebar_width)])
            .split(chunks[1]);
        let rendered = render_transcript(frame, split[0], app, palette);
        layout.transcript = Some(rendered);
        layout.sidebar_area = Some(split[1]);
        if let Some(ref sidebar) = app.session_sidebar {
            let rects = render_session_sidebar(frame, split[1], sidebar, palette);
            layout.sidebar_item_rects = rects;
        }
        split[0]
    } else {
        let rendered = render_transcript(frame, chunks[1], app, palette);
        layout.transcript = Some(rendered);
        chunks[1]
    };

    if drawer_height > 0 {
        render_tasks_drawer(frame, chunks[2], &app.tasks, palette);
    }
    if bar_height > 0 {
        layout.tasks_bar_area = Some(chunks[3]);
        let is_busy = !matches!(app.status, AgentStatus::Idle);
        render_tasks_bar(
            frame,
            chunks[3],
            TasksBarProps {
                tasks: &app.tasks,
                is_busy,
                spinner_tick: app.spinner_tick,
                drawer_open: app.show_tasks_drawer,
                palette,
            },
        );
    }
    if search_height > 0 {
        render_search_bar(frame, chunks[4], app, palette);
    }
    if queue_height > 0 {
        render_queue_banner(frame, chunks[5], app, palette);
    }
    if attachment_height > 0 {
        render_attachment_bar(frame, chunks[6], &app.pending_images, palette);
    }
    render_input(
        frame,
        chunks[7],
        &InputView::from_state(app),
        &visual_input_lines,
        palette,
    );
    render_status_footer(frame, chunks[8], app, palette);
    render_topbar(frame, chunks[0], app, palette);

    if !app.has_blocking_modal() && !app.search.active && app.rename_mode.is_none() {
        let matches = matching_slash_commands(&app.input);
        if !matches.is_empty() {
            let anchor = if queue_height > 0 {
                chunks[5]
            } else if attachment_height > 0 {
                chunks[6]
            } else {
                chunks[7]
            };
            render_slash_autocomplete(frame, anchor, &matches, app.slash_selected, palette);
        } else if !app.mention_dismissed {
            if let Some((_, candidates)) = &app.mention_cache {
                let mention = crate::mention::find_mention(&app.input, app.cursor);
                if mention.is_some() && !candidates.is_empty() {
                    let anchor = if queue_height > 0 {
                        chunks[5]
                    } else if attachment_height > 0 {
                        chunks[6]
                    } else {
                        chunks[7]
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

    // Render overlays in exact ascending key-dispatch priority order (lowest
    // first, highest last) so the visually topmost modal always receives keys:
    // mcp < skill < sidebar < session < model < effort < upgrade < system_prompt < help < elicitation < approval.
    if let Some(ref sel) = app.mcp_selection {
        render_mcp_selection(frame, area, sel, palette);
    }
    if let Some(ref sel) = app.skill_selection {
        render_skill_selection(frame, area, sel, palette, app.icon_mode);
    }
    if sidebar_as_modal && app.session_selection.is_none() {
        if let Some(ref sel) = app.session_sidebar {
            render_session_selection(frame, area, sel, palette);
        }
    }
    if let Some(ref sel) = app.session_selection {
        render_session_selection(frame, area, sel, palette);
    }
    if let Some(ref sel) = app.provider_selection {
        render_provider_selection(frame, area, sel, palette);
    }
    if let Some(ref sel) = app.model_selection {
        render_model_selection(frame, area, sel, palette);
    }
    if let Some(ref sel) = app.effort_selection {
        render_effort_selection(frame, area, sel, palette);
    }
    if let Some(ref sel) = app.upgrade_selection {
        render_upgrade_selection(frame, area, sel, palette);
    }
    if app.show_system_prompt_modal {
        render_system_prompt_modal(frame, area, app, palette);
    }
    if app.show_decisions_modal {
        render_decisions_modal(frame, area, app, palette);
    }
    if app.show_help_modal {
        render_help_overlay(frame, area, app, palette);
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
    let transcript = layout.transcript.take();
    RenderOutput {
        layout,
        transcript: transcript.unwrap_or_default(),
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

fn render_search_bar(frame: &mut Frame, area: Rect, app: &UiState, palette: &Palette) {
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

fn render_toast_stack(frame: &mut Frame, transcript_area: Rect, app: &UiState, palette: &Palette) {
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

fn render_attachment_bar(
    frame: &mut Frame,
    area: Rect,
    images: &[harness_agent::image::ImageAttachment],
    palette: &Palette,
) {
    let mut spans: Vec<Span<'static>> = vec![
        Span::styled(" IMAGES ", badge_style(palette.cyan)),
        Span::raw(" "),
    ];
    let max_w = area.width as usize;
    let mut used = spans_width(&spans);
    for (idx, img) in images.iter().enumerate() {
        let chip = format!("[{}] {}  ", idx + 1, img.format_badge());
        let chip_w = chip.chars().count();
        if used + chip_w > max_w.saturating_sub(2) && idx > 0 {
            spans.push(Span::styled(
                format!("+{} more", images.len() - idx),
                muted_style(),
            ));
            break;
        }
        spans.push(Span::styled(
            format!("[{}] ", idx + 1),
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!("{}  ", img.format_badge()),
            Style::default(),
        ));
        used += chip_w;
    }
    if used + 20 <= max_w {
        spans.push(Span::styled("(Backspace removes)", muted_style()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_queue_banner(frame: &mut Frame, area: Rect, app: &UiState, palette: &Palette) {
    let count = app.queued_messages.len();
    let (first, img_count) = app
        .queued_messages
        .front()
        .map(|q| (q.text.lines().next().unwrap_or("").trim(), q.images.len()))
        .unwrap_or(("", 0));
    let label = if first.is_empty() && img_count > 0 {
        format!("[{img_count} image(s)]")
    } else if img_count > 0 {
        format!("{first} [+{img_count} img]")
    } else {
        first.to_string()
    };
    let preview: String = label.chars().take(48).collect();
    let ellipsis = if label.chars().count() > 48 {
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

fn topbar_visible(app: &UiState) -> bool {
    app.vim_mode.is_some() || custom_session_title(app).is_some()
}

fn custom_session_title(app: &UiState) -> Option<&str> {
    let title = app.session.title.trim();
    (title != harness_agent::session::Session::DEFAULT_TITLE && !title.is_empty()).then_some(title)
}

fn render_topbar(frame: &mut Frame, area: Rect, app: &UiState, palette: &Palette) {
    let mut spans = Vec::new();
    if let Some(mode) = app.vim_mode {
        let (label, color) = match mode {
            crate::state::VimMode::Normal => ("NORMAL", palette.yellow),
            crate::state::VimMode::Insert => ("INSERT", palette.green),
        };
        spans.push(Span::styled(format!(" {label} "), badge_style(color)));
    }
    if let Some(title) = custom_session_title(app) {
        let used_w = spans_width(&spans);
        let avail = (area.width as usize).saturating_sub(used_w + 3);
        if avail >= 8 {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                format::truncate_preview(title, avail),
                muted_style(),
            ));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Footer is always two lines: the summary line, plus an optional modal/approval
/// shortcut row. Pickers and the session sidebar draw their own key hints, so
/// they do not need the shortcut row here.
fn status_footer_height(_app: &UiState) -> usize {
    2
}

fn render_status_footer(frame: &mut Frame, area: Rect, app: &UiState, palette: &Palette) {
    if area.height == 0 {
        return;
    }
    let total_w = area.width as usize;
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(vec![Constraint::Length(1); area.height.max(1) as usize])
        .split(area);

    let mut left_spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    if app.active_jobs > 0 {
        left_spans.push(Span::raw(" "));
        left_spans.push(Span::styled(
            format!(
                " {} job{} ",
                app.active_jobs,
                if app.active_jobs == 1 { "" } else { "s" }
            ),
            badge_style(palette.green),
        ));
    }
    if app.decisions_enabled && !app.decisions.entries().is_empty() {
        let total = app.decisions.entries().len();
        let pending = app.decisions.pending_approvals().len();
        let (label, color) = if pending > 0 {
            (
                format!(" DECISIONS {total} ({pending} HITL) "),
                palette.yellow,
            )
        } else {
            (format!(" DECISIONS {total} "), palette.green)
        };
        left_spans.push(Span::raw(" "));
        left_spans.push(Span::styled(label, badge_style(color)));
    }
    if let Some(goal) = app.active_goal.as_ref() {
        let preview_cap = if total_w >= 90 { 28 } else { 14 };
        let preview: String = goal.objective.chars().take(preview_cap).collect();
        left_spans.push(Span::raw(" "));
        left_spans.push(Span::styled(
            format!(
                " GOAL {}{}: {} ",
                goal.iteration,
                goal.max_iterations
                    .map(|m| format!("/{m}"))
                    .unwrap_or_default(),
                preview
            ),
            badge_style(palette.yellow),
        ));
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
    left_spans.push(Span::styled(mode_tag, mode_style));

    let used_context = app.active_context_tokens();
    let window_limit = if app.context_window > 0 {
        app.context_window
    } else {
        app.compact_tokens
    };
    if (used_context > 0 || app.total_tokens > 0) && window_limit > 0 {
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
            format!(" {pct_str}/{} ", format_compact_tokens(window_limit)),
            pct_style,
        ));
    }

    let mut right_parts = vec![app.model.clone()];
    if let Some(effort) = app.reasoning_effort {
        right_parts.push(effort.as_str().to_string());
    }
    let right_text = format!("{} ", right_parts.join(" • "));
    let left_w = spans_width(&left_spans);
    let right_budget = total_w.saturating_sub(left_w + 1);
    let right_w = if right_budget >= 5 {
        right_text.chars().count().min(right_budget)
    } else {
        0
    };
    if right_w > 0 {
        let gap = total_w - left_w - right_w;
        left_spans.push(Span::raw(" ".repeat(gap)));
        left_spans.push(Span::styled(right_text, muted_style()));
    }

    frame.render_widget(Paragraph::new(Line::from(left_spans)), rows[0]);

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
    } else if app.provider_selection.is_some() {
        push_shortcut(&mut modal_spans, " j/k ", "Navigate", Some(palette.cyan));
        push_shortcut(
            &mut modal_spans,
            " Enter ",
            "List Models",
            Some(palette.green),
        );
        push_shortcut(&mut modal_spans, " / ", "Filter", None);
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
    } else if app.show_decisions_modal {
        push_shortcut(&mut modal_spans, " j/k ", "Scroll", Some(palette.cyan));
        push_shortcut(&mut modal_spans, " PgUp/Dn ", "Page", None);
        push_shortcut(&mut modal_spans, " Esc/Ctrl+L ", "Close", None);
    } else if app.search.active {
        push_shortcut(&mut modal_spans, " Enter/↓ ", "Next", Some(palette.cyan));
        push_shortcut(&mut modal_spans, " Shift+Enter/↑ ", "Prev", None);
        push_shortcut(&mut modal_spans, " Esc ", "Close Search", None);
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

    if !modal_spans.is_empty() && rows.len() > 1 {
        modal_spans.insert(0, Span::raw(" "));
        frame.render_widget(Paragraph::new(Line::from(modal_spans)), rows[1]);
    }
}
