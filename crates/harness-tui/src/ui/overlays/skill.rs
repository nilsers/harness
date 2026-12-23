//! Skill browser modal: list and markdown detail views.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::state::{SkillModalView, SkillSelection};
use crate::theme::Palette;

use super::shared::{centered_rect, nav_footer, render_vertical_scrollbar};
use crate::ui::{badge_style, muted_style};

pub(in crate::ui) fn render_skill_selection(
    frame: &mut Frame,
    area: Rect,
    sel: &mut SkillSelection,
    palette: &Palette,
    icon_mode: crate::markdown::IconMode,
) {
    let popup = centered_rect(80, 64, area);
    frame.render_widget(Clear, popup);

    sel.clamp_selection();
    let skill_info: Vec<harness_agent::skills::SkillSpec> =
        sel.filtered_skills().into_iter().cloned().collect();

    match sel.view {
        SkillModalView::List => render_skill_list(frame, area, sel, &skill_info, palette),
        SkillModalView::Detail { scroll } => {
            let detail_skill = skill_info.get(sel.selected_index);
            render_skill_detail(frame, area, sel, scroll, detail_skill, palette, icon_mode);
        }
    }
}

fn render_skill_list(
    frame: &mut Frame,
    area: Rect,
    sel: &mut SkillSelection,
    skills: &[harness_agent::skills::SkillSpec],
    palette: &Palette,
) {
    let popup = centered_rect(80, 64, area);
    frame.render_widget(Clear, popup);

    let total = sel.skills.len();
    let filtered_count = skills.len();
    let title = if sel.filter.text.is_empty() {
        format!(" Skills ({total}) ")
    } else {
        format!(" Skills ({filtered_count}/{total}) ")
    };

    let border_style = if !skills.is_empty() {
        Style::default()
            .fg(palette.cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        muted_style()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(title);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let show_filter = sel.filter.is_shown();
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(u16::from(show_filter)),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    if show_filter {
        let cursor = if sel.filter.active { "▌" } else { "" };
        let filter_line = Line::from(vec![
            Span::styled(" FILTER ", badge_style(palette.cyan)),
            Span::raw(format!(" {}{cursor}", sel.filter.text)),
        ]);
        frame.render_widget(Paragraph::new(filter_line), sections[0]);
    }

    let visible_rows = sections[1].height.max(1) as usize;
    if sel.selected_index < sel.scroll_offset {
        sel.scroll_offset = sel.selected_index;
    } else if sel.selected_index >= sel.scroll_offset + visible_rows {
        sel.scroll_offset = sel.selected_index + 1 - visible_rows;
    }

    let mut lines = Vec::new();
    if skills.is_empty() {
        let msg = if sel.filter.text.is_empty() {
            "  (no skills found)"
        } else {
            "  (no skills match filter)"
        };
        lines.push(Line::from(Span::styled(msg, muted_style())));
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "  Create skills at:",
            muted_style(),
        )));
        lines.push(Line::from(Span::styled(
            "    ~/.harness/skills/<name>/SKILL.md",
            muted_style(),
        )));
        lines.push(Line::from(Span::styled(
            "    ~/.agents/skills/<name>/SKILL.md",
            muted_style(),
        )));
        lines.push(Line::from(Span::styled(
            "    .harness/skills/<name>/SKILL.md",
            muted_style(),
        )));
        lines.push(Line::from(Span::styled(
            "    .agents/skills/<name>/SKILL.md",
            muted_style(),
        )));
    } else {
        for (idx, info) in skills
            .iter()
            .enumerate()
            .skip(sel.scroll_offset)
            .take(visible_rows)
        {
            let marker = if idx == sel.selected_index {
                "▸"
            } else {
                " "
            };
            let scope_label = match info.scope {
                harness_agent::skills::SkillScope::Project => "[project]",
                harness_agent::skills::SkillScope::User => "[user]",
            };
            let scope_style = match info.scope {
                harness_agent::skills::SkillScope::Project => Style::default().fg(palette.green),
                harness_agent::skills::SkillScope::User => Style::default().fg(palette.blue),
            };
            let name_style = if idx == sel.selected_index {
                badge_style(palette.cyan)
            } else {
                Style::default()
            };

            let desc = if sections[1].width >= 40 {
                let prefix_w = Span::raw(marker).width()
                    + 1
                    + Span::raw(info.name.as_str()).width()
                    + 1
                    + Span::raw(scope_label).width()
                    + 2;
                let max_desc = (sections[1].width as usize).saturating_sub(prefix_w);
                if max_desc == 0 {
                    String::new()
                } else {
                    let truncated: String = info.description.chars().take(max_desc).collect();
                    if info.description.chars().count() > max_desc {
                        format!("{truncated}…")
                    } else {
                        truncated
                    }
                }
            } else {
                String::new()
            };

            let line = if idx == sel.selected_index {
                Line::from(Span::styled(
                    format!("{marker} {} {} {}", info.name, scope_label, desc),
                    name_style,
                ))
            } else {
                Line::from(vec![
                    Span::styled(format!("{marker} {} ", info.name), name_style),
                    Span::styled(scope_label, scope_style),
                    Span::raw(" "),
                    Span::styled(desc, muted_style()),
                ])
            };
            lines.push(line);
        }
    }

    frame.render_widget(Paragraph::new(lines), sections[1]);

    if skills.len() > visible_rows {
        let max_s = skills.len().saturating_sub(visible_rows);
        render_vertical_scrollbar(frame, sections[1], max_s, sel.scroll_offset.min(max_s));
    }

    frame.render_widget(
        Paragraph::new(nav_footer(&[
            (" j/k ", "Nav"),
            (" Enter ", "Use"),
            (" v/Space ", "Details"),
            (" / ", "Filter"),
            (" r ", "Reload"),
            (" Esc ", "Close"),
        ])),
        sections[2],
    );
}

fn render_skill_detail(
    frame: &mut Frame,
    area: Rect,
    _sel: &mut SkillSelection,
    scroll: u16,
    skill: Option<&harness_agent::skills::SkillSpec>,
    palette: &Palette,
    icon_mode: crate::markdown::IconMode,
) {
    let popup = centered_rect(82, 74, area);
    frame.render_widget(Clear, popup);

    let title = match skill {
        Some(s) => format!(" Skill: {} [{}] ", s.name, s.scope.as_str()),
        None => " Skill Details ".to_string(),
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(palette.cyan)
                .add_modifier(Modifier::BOLD),
        )
        .title(title);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    if let Some(s) = skill {
        let scope_label = match s.scope {
            harness_agent::skills::SkillScope::Project => "project",
            harness_agent::skills::SkillScope::User => "user",
        };
        let origin_label = s.origin.dir_label();
        let path_display = crate::ui::shorten_home(&s.skill_md_path.display().to_string());
        let resources = if s.resource_dirs.is_empty() {
            String::from("—")
        } else {
            s.resource_dirs.join(", ")
        };

        let meta_lines = vec![
            Line::from(vec![
                Span::styled(" Scope: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(scope_label, muted_style()),
                Span::raw("  "),
                Span::styled(" Origin: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(origin_label, muted_style()),
            ]),
            Line::from(vec![
                Span::styled(" Path: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(path_display, muted_style()),
            ]),
            Line::from(vec![
                Span::styled(
                    " Resources: ",
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(resources, muted_style()),
            ]),
        ];
        frame.render_widget(Paragraph::new(meta_lines), sections[0]);
    } else {
        frame.render_widget(
            Paragraph::new(vec![Line::from(Span::styled(
                "  (no skill selected)",
                muted_style(),
            ))]),
            sections[0],
        );
    }

    let md_width = sections[1].width.saturating_sub(1).max(1);
    let body_lines: Vec<Line<'static>> = skill
        .map(|s| crate::markdown::render_markdown(&s.body, md_width, palette, icon_mode))
        .unwrap_or_default();

    let body = Paragraph::new(body_lines).wrap(Wrap { trim: false });
    let total_rows = body.line_count(sections[1].width.max(1));
    let max_scroll = total_rows.saturating_sub(sections[1].height as usize);
    let clamped_scroll = (scroll as usize).min(max_scroll) as u16;
    frame.render_widget(body.scroll((clamped_scroll, 0)), sections[1]);
    crate::ui::extend_band_backgrounds(frame.buffer_mut(), sections[1], palette);

    if max_scroll > 0 {
        render_vertical_scrollbar(frame, sections[1], max_scroll, clamped_scroll as usize);
    }

    frame.render_widget(
        Paragraph::new(nav_footer(&[
            ("Enter", "Use Skill"),
            ("j/k PgUp/Dn", "Scroll"),
            ("Esc", "Back"),
        ])),
        sections[2],
    );
}
