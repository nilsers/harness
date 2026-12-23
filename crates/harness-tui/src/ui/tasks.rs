use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::theme::Palette;
use harness_agent::tasks::{TaskList, TaskStatus};

use super::format::truncate_preview;
use super::{badge_style, muted_style, SPINNER_FRAMES};

pub(super) struct TasksBarProps<'a> {
    pub tasks: &'a TaskList,
    pub is_busy: bool,
    pub spinner_tick: usize,
    pub drawer_open: bool,
    pub palette: &'a Palette,
}

pub(super) fn tasks_bar_height(enabled: bool, tasks: &TaskList) -> u16 {
    u16::from(enabled && !tasks.is_empty())
}

pub(super) fn tasks_drawer_height(
    enabled: bool,
    tasks: &TaskList,
    show_drawer: bool,
    available_for_drawer: u16,
) -> u16 {
    if !enabled || !show_drawer || tasks.is_empty() || available_for_drawer < 3 {
        return 0;
    }
    (tasks.total() as u16 + 3).min(12).min(available_for_drawer)
}

pub(super) fn render_tasks_bar(frame: &mut Frame, area: Rect, props: TasksBarProps<'_>) {
    if area.width == 0 || area.height == 0 || props.tasks.is_empty() {
        return;
    }
    let done = props.tasks.done_count();
    let total = props.tasks.total();
    let remaining = props.tasks.remaining_count();
    let badge_color = if remaining == 0 {
        props.palette.green
    } else if props.tasks.in_progress_count() > 0 {
        props.palette.cyan
    } else {
        props.palette.yellow
    };
    let badge_text = format!(" TASKS {done}/{total} ");
    let right_text = if props.drawer_open {
        format!(" {remaining} left · Ctrl+T hide")
    } else {
        format!(" {remaining} left · Ctrl+T")
    };

    let middle_raw = if remaining == 0 {
        "✓ All done".to_string()
    } else if let Some(item) = props.tasks.current_item() {
        let prefix = if item.status == TaskStatus::InProgress {
            if props.is_busy {
                let spinner = SPINNER_FRAMES[props.spinner_tick % SPINNER_FRAMES.len()];
                format!("{spinner} ▶ #{} ", item.id)
            } else {
                format!("▶ #{} ", item.id)
            }
        } else {
            format!("○ #{} ", item.id)
        };
        format!("{prefix}{}", item.title)
    } else {
        format!("{remaining} remaining")
    };

    let badge_w = Span::raw(&badge_text).width();
    let right_w = Span::raw(&right_text).width();
    let avail = area.width as usize;

    let mut spans = vec![Span::styled(badge_text, badge_style(badge_color))];
    let used_sides = badge_w + right_w + 1;
    if avail > badge_w + 2 {
        let mid_budget = avail.saturating_sub(used_sides).max(1);
        let mid = truncate_preview(&middle_raw, mid_budget);
        let mid_w = Span::raw(&mid).width();
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            mid,
            Style::default()
                .fg(props.palette.cyan)
                .add_modifier(Modifier::BOLD),
        ));
        if avail >= badge_w + 1 + mid_w + right_w {
            let pad = avail.saturating_sub(badge_w + 1 + mid_w + right_w);
            if pad > 0 {
                spans.push(Span::raw(" ".repeat(pad)));
            }
            spans.push(Span::styled(right_text, muted_style()));
        }
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

pub(super) fn render_tasks_drawer(
    frame: &mut Frame,
    area: Rect,
    tasks: &TaskList,
    palette: &Palette,
) {
    if area.width < 4 || area.height < 3 || tasks.is_empty() {
        return;
    }
    let done = tasks.done_count();
    let total = tasks.total();
    let remaining = tasks.remaining_count();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.cyan))
        .title(format!(" Tasks ({done}/{total} done · {remaining} left) "));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut summary_parts = vec![
        format!("Done: {done}"),
        format!("Active: {}", tasks.in_progress_count()),
        format!("To do: {}", tasks.pending_count()),
    ];
    let skipped = tasks.skipped_count();
    if skipped > 0 {
        summary_parts.push(format!("Skipped: {skipped}"));
    }
    let failed = tasks.failed_count();
    if failed > 0 {
        summary_parts.push(format!("Failed: {failed}"));
    }

    let mut lines = vec![Line::from(Span::styled(
        truncate_preview(&summary_parts.join(" · "), inner.width as usize),
        muted_style(),
    ))];

    let max_rows = inner.height.saturating_sub(1) as usize;
    if max_rows > 0 {
        let focus = tasks
            .items
            .iter()
            .position(|i| i.status == TaskStatus::InProgress)
            .or_else(|| {
                tasks
                    .items
                    .iter()
                    .position(|i| i.status == TaskStatus::Pending)
            })
            .unwrap_or(0);
        let start = if tasks.items.len() <= max_rows {
            0
        } else {
            let half = max_rows / 2;
            focus
                .saturating_sub(half)
                .min(tasks.items.len().saturating_sub(max_rows))
        };
        let end = (start + max_rows).min(tasks.items.len());
        for item in &tasks.items[start..end] {
            let (icon, style) = match item.status {
                TaskStatus::Done => ("✓", Style::default().fg(palette.green)),
                TaskStatus::InProgress => (
                    "▶",
                    Style::default()
                        .fg(palette.cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                TaskStatus::Pending => ("○", Style::default()),
                TaskStatus::Skipped => ("⊘", muted_style()),
                TaskStatus::Failed => ("✗", Style::default().fg(palette.red)),
            };
            let note_suffix = match &item.note {
                Some(note) if !note.is_empty() => format!(" ({note})"),
                _ => String::new(),
            };
            let text = format!("{icon} #{} {}{}", item.id, item.title, note_suffix);
            let truncated = truncate_preview(&text, inner.width as usize);
            lines.push(Line::from(Span::styled(truncated, style)));
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}
