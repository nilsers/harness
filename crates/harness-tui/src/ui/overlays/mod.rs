//! Overlay modals (pickers, approvals, sidebar, skills, prompt viewer, autocomplete).

mod approval;
mod decisions;
mod elicitation;
mod help;
mod mcp;
mod pickers;
mod prompt;
pub(super) mod shared;
mod sidebar;
mod skill;

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::slash_commands::SlashCommandSpec;
use crate::theme::Palette;
use crate::ui::{badge_style, muted_style};

pub(super) use approval::render_approval_modal;
pub(super) use decisions::render_decisions_modal;
pub(super) use elicitation::render_elicitation_modal;
pub(super) use help::render_help_overlay;
pub(super) use mcp::render_mcp_selection;
pub(super) use pickers::{
    render_effort_selection, render_model_selection, render_provider_selection,
    render_session_selection, render_upgrade_selection,
};
pub(super) use prompt::render_system_prompt_modal;
pub(super) use sidebar::render_session_sidebar;
pub(super) use skill::render_skill_selection;

/// Shared geometry for the input-anchored autocomplete popup above `input_area`.
/// Returns `None` when there is no room to draw one.
struct PopupLayout {
    rect: Rect,
    visible: usize,
    start: usize,
    end: usize,
}

fn autocomplete_popup(
    input_area: Rect,
    matches_len: usize,
    selected_idx: usize,
) -> Option<PopupLayout> {
    if matches_len == 0 || input_area.y < 3 || input_area.width < 20 {
        return None;
    }
    let max_visible = (input_area.y.saturating_sub(2) as usize)
        .min(7)
        .min(matches_len);
    if max_visible == 0 {
        return None;
    }
    let selected = selected_idx.min(matches_len - 1);
    let start = selected.saturating_add(1).saturating_sub(max_visible);
    let end = (start + max_visible).min(matches_len);
    let height = (max_visible as u16) + 2;
    let rect = Rect {
        x: input_area.x,
        y: input_area.y.saturating_sub(height),
        width: input_area.width.min(72),
        height,
    };
    Some(PopupLayout {
        rect,
        visible: max_visible,
        start,
        end,
    })
}

pub(super) fn render_mention_autocomplete(
    frame: &mut Frame,
    input_area: Rect,
    workdir: &std::path::Path,
    matches: &[std::path::PathBuf],
    selected_idx: usize,
    palette: &Palette,
) {
    let Some(layout) = autocomplete_popup(input_area, matches.len(), selected_idx) else {
        return;
    };

    frame.render_widget(Clear, layout.rect);

    let mut lines = Vec::with_capacity(layout.visible);
    for (offset, path) in matches[layout.start..layout.end].iter().enumerate() {
        let is_selected = layout.start + offset == selected_idx.min(matches.len() - 1);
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
    frame.render_widget(modal, layout.rect);
}

pub(super) fn render_slash_autocomplete(
    frame: &mut Frame,
    input_area: Rect,
    matches: &[&SlashCommandSpec],
    selected_idx: usize,
    palette: &Palette,
) {
    let Some(layout) = autocomplete_popup(input_area, matches.len(), selected_idx) else {
        return;
    };

    frame.render_widget(Clear, layout.rect);

    let selected = selected_idx.min(matches.len() - 1);
    let mut lines = Vec::with_capacity(layout.visible);
    for (offset, spec) in matches[layout.start..layout.end].iter().enumerate() {
        let is_selected = layout.start + offset == selected;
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
    frame.render_widget(modal, layout.rect);
}
