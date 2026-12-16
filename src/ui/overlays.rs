//! Overlay modals (pickers, approvals, sidebar, skills, prompt viewer, autocomplete).

mod approval;
mod pickers;
mod prompt;
mod shared;
mod sidebar;
mod skill;

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::theme::Palette;
use crate::tui::SlashCommandSpec;
use crate::ui::{badge_style, muted_style};

pub(super) use approval::render_approval_modal;
pub(super) use pickers::{
    render_effort_selection, render_model_selection, render_session_selection,
    render_upgrade_selection,
};
pub(super) use prompt::render_system_prompt_modal;
pub(super) use sidebar::render_session_sidebar;
pub(super) use skill::render_skill_selection;

pub(super) fn render_mention_autocomplete(
    frame: &mut Frame,
    input_area: Rect,
    workdir: &std::path::Path,
    matches: &[std::path::PathBuf],
    selected_idx: usize,
    palette: &Palette,
) {
    if matches.is_empty() || input_area.y < 3 || input_area.width < 20 {
        return;
    }
    let max_visible = (input_area.y.saturating_sub(2) as usize)
        .min(7)
        .min(matches.len());
    if max_visible == 0 {
        return;
    }
    let selected = selected_idx.min(matches.len() - 1);
    let start = if selected >= max_visible {
        selected + 1 - max_visible
    } else {
        0
    };
    let end = (start + max_visible).min(matches.len());

    let height = (max_visible as u16) + 2;
    let width = input_area.width.min(72);
    let popup = Rect {
        x: input_area.x,
        y: input_area.y.saturating_sub(height),
        width,
        height,
    };

    frame.render_widget(Clear, popup);

    let mut lines = Vec::with_capacity(max_visible);
    for (offset, path) in matches[start..end].iter().enumerate() {
        let is_selected = start + offset == selected;
        let rel = path.strip_prefix(workdir).unwrap_or(path);
        let label = rel.to_string_lossy().replace('\\', "/");
        if is_selected {
            lines.push(Line::from(Span::styled(
                format!(" > {label}"),
                badge_style(palette.cyan),
            )));
        } else {
            lines.push(Line::from(Span::styled(
                format!("   {label}"),
                Style::default().fg(palette.cyan),
            )));
        }
    }

    let modal = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(palette.cyan))
            .title(" Files (Tab to complete) "),
    );
    frame.render_widget(modal, popup);
}

pub(super) fn render_slash_autocomplete(
    frame: &mut Frame,
    input_area: Rect,
    matches: &[&SlashCommandSpec],
    selected_idx: usize,
    palette: &Palette,
) {
    if matches.is_empty() || input_area.y < 3 || input_area.width < 20 {
        return;
    }
    let max_visible = (input_area.y.saturating_sub(2) as usize)
        .min(7)
        .min(matches.len());
    if max_visible == 0 {
        return;
    }
    let selected = selected_idx.min(matches.len() - 1);
    let start = if selected >= max_visible {
        selected + 1 - max_visible
    } else {
        0
    };
    let end = (start + max_visible).min(matches.len());

    let height = (max_visible as u16) + 2;
    let width = input_area.width.min(72);
    let popup = Rect {
        x: input_area.x,
        y: input_area.y.saturating_sub(height),
        width,
        height,
    };

    frame.render_widget(Clear, popup);

    let mut lines = Vec::with_capacity(max_visible);
    for (offset, spec) in matches[start..end].iter().enumerate() {
        let is_selected = start + offset == selected;
        let cmd_col = if spec.args.is_empty() {
            spec.name.to_string()
        } else {
            format!("{} {}", spec.name, spec.args)
        };
        if is_selected {
            lines.push(Line::from(Span::styled(
                format!(" > {:<22} {}", cmd_col, spec.description),
                badge_style(palette.cyan),
            )));
        } else {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("   {:<22} ", cmd_col),
                    Style::default()
                        .fg(palette.cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(spec.description, muted_style()),
            ]));
        }
    }

    let modal = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(palette.cyan))
            .title(" Commands (Tab to complete) "),
    );
    frame.render_widget(modal, popup);
}
