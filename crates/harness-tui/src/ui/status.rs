use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::collections::VecDeque;
use std::time::Instant;

use crate::state::AgentStatus;
use crate::theme::Palette;

use super::format::{format_duration_ms, truncate_preview};
use super::{muted_style, SPINNER_FRAMES};

pub(super) fn format_command_preview(cmd: &str, max_chars: usize) -> String {
    let mut lines = cmd.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or("");
    let has_more_lines = lines.next().is_some();
    let char_count = first.chars().count();
    if char_count > max_chars {
        let truncated: String = first.chars().take(max_chars).collect();
        format!("{truncated}\u{2026}")
    } else if has_more_lines {
        format!("{first}\u{2026}")
    } else {
        first.to_string()
    }
}

/// Everything the status line needs from the app for one render pass.
pub(super) struct StatusContext<'a> {
    pub status: &'a AgentStatus,
    pub started_at: Option<Instant>,
    pub spinner_tick: usize,
    pub live_tool_output: &'a VecDeque<String>,
    pub live_tool_partial: &'a str,
    pub palette: &'a Palette,
    pub tokens_per_sec: Option<f64>,
}

pub(super) fn append_status_lines(lines: &mut Vec<Line<'static>>, ctx: StatusContext<'_>) {
    let StatusContext {
        status,
        started_at,
        spinner_tick,
        live_tool_output,
        live_tool_partial,
        palette,
        tokens_per_sec,
    } = ctx;
    let spinner = SPINNER_FRAMES[spinner_tick % SPINNER_FRAMES.len()];
    let elapsed_suffix = started_at
        .map(|t| t.elapsed().as_millis() as u64)
        .filter(|&ms| ms >= 1_000)
        .map(|ms| format!(" ({})", format_duration_ms(ms)))
        .unwrap_or_default();
    let status_line = match status {
        AgentStatus::Idle => return,
        AgentStatus::Thinking => Line::from(Span::styled(
            format!("{spinner} Thinking...{elapsed_suffix}"),
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )),
        AgentStatus::Streaming => {
            let rate_suffix = tokens_per_sec
                .map(|rate| format!(" · {rate:.0} tok/s"))
                .unwrap_or_default();
            Line::from(Span::styled(
                format!("{spinner} Streaming...{elapsed_suffix}{rate_suffix}"),
                Style::default()
                    .fg(palette.green)
                    .add_modifier(Modifier::BOLD),
            ))
        }
        AgentStatus::AwaitingApproval => Line::from(Span::styled(
            "? Awaiting Approval",
            Style::default()
                .fg(palette.yellow)
                .add_modifier(Modifier::BOLD),
        )),
        AgentStatus::Executing(kind, cmd) => {
            let preview = format_command_preview(cmd, 80);
            Line::from(vec![
                Span::styled(
                    format!("{spinner} {}{elapsed_suffix}: ", kind.display_name()),
                    Style::default()
                        .fg(palette.magenta)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(preview, Style::default().fg(palette.yellow)),
            ])
        }
    };
    lines.push(status_line);

    if matches!(status, AgentStatus::Executing(_, _)) {
        for out_line in live_tool_output {
            lines.push(Line::from(Span::styled(
                format!("  │ {}", truncate_preview(out_line, 100)),
                muted_style(),
            )));
        }
        let partial_trimmed = live_tool_partial.trim_end_matches('\r');
        if !partial_trimmed.trim().is_empty() {
            lines.push(Line::from(Span::styled(
                format!("  │ {}", truncate_preview(partial_trimmed, 100)),
                muted_style(),
            )));
        }
    }
}
