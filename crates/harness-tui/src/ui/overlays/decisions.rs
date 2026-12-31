//! Read-only engineering decision log viewer modal (Ctrl+L / `/decisions`).

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::state::UiState;
use crate::theme::Palette;
use harness_agent::decisions::{DecisionEntry, Outcome};

use super::shared::{centered_rect, render_vertical_scrollbar};
use crate::ui::{badge_style, muted_style};

pub(in crate::ui) fn render_decisions_modal(
    frame: &mut Frame,
    area: Rect,
    app: &UiState,
    palette: &Palette,
) {
    let popup = centered_rect(82, 80, area);
    frame.render_widget(Clear, popup);

    let entries = app.decisions.entries();
    let pending = app.decisions.pending_approvals().len();
    let rejected = entries
        .iter()
        .filter(|e| matches!(e.outcome, Some(Outcome::Rejected)))
        .count();

    let border_color = if pending > 0 {
        palette.yellow
    } else {
        palette.cyan
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(border_color)
                .add_modifier(Modifier::BOLD),
        )
        .title(" Decision Log (Ctrl+L) ");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height < 4 {
        return;
    }

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .split(inner);

    let summary_line = if !app.decisions_enabled {
        Line::from(Span::styled(
            "  Decision logging is disabled (/decisions on to enable).",
            Style::default().fg(palette.yellow),
        ))
    } else {
        let mut spans = vec![
            Span::raw(format!(
                "  {} entr{}  ·  ",
                entries.len(),
                if entries.len() == 1 { "y" } else { "ies" }
            )),
            Span::styled(
                format!("{pending} pending HITL"),
                if pending > 0 {
                    Style::default()
                        .fg(palette.yellow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    muted_style()
                },
            ),
            Span::raw("  ·  "),
            Span::styled(
                format!("{rejected} rejected"),
                if rejected > 0 {
                    Style::default()
                        .fg(palette.red)
                        .add_modifier(Modifier::BOLD)
                } else {
                    muted_style()
                },
            ),
        ];
        if pending > 0 {
            spans.push(Span::styled("   (review flagged choices)", muted_style()));
        }
        Line::from(spans)
    };
    let header_lines = vec![
        summary_line,
        Line::from(Span::styled(
            "─".repeat(inner.width as usize),
            muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(header_lines), sections[0]);

    let body_lines = build_decision_lines(entries, app.decisions_enabled, palette);
    let body = Paragraph::new(body_lines).wrap(Wrap { trim: false });
    let total_rows = body.line_count(sections[1].width.max(1));
    let max_scroll = total_rows.saturating_sub(sections[1].height as usize);
    let clamped_scroll = (app.decisions_scroll as usize).min(max_scroll) as u16;
    frame.render_widget(body.scroll((clamped_scroll, 0)), sections[1]);

    if max_scroll > 0 {
        render_vertical_scrollbar(frame, sections[1], max_scroll, clamped_scroll as usize);
    }

    let scroll_hint = if max_scroll > 0 {
        format!(
            "  [j/k PgUp/Dn] Scroll ({}/{})  ",
            clamped_scroll, max_scroll
        )
    } else {
        "  ".to_string()
    };
    let footer = vec![
        Line::from(Span::styled(
            "─".repeat(inner.width as usize),
            muted_style(),
        )),
        Line::from(vec![
            Span::styled(scroll_hint, muted_style()),
            Span::styled("[Esc/q/Ctrl+L] Close", muted_style()),
            Span::styled("  [/decisions print] Copy to transcript", muted_style()),
        ]),
    ];
    frame.render_widget(Paragraph::new(footer), sections[2]);
}

fn build_decision_lines(
    entries: &[DecisionEntry],
    enabled: bool,
    palette: &Palette,
) -> Vec<Line<'static>> {
    if entries.is_empty() {
        let mut lines = vec![
            Line::raw(""),
            Line::from(Span::styled(
                "  No decisions recorded this session.",
                muted_style(),
            )),
        ];
        if !enabled {
            lines.push(Line::from(Span::styled(
                "  Run /decisions on to enable recording.",
                muted_style(),
            )));
        }
        return lines;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        if idx > 0 {
            lines.push(Line::raw(""));
        }
        let mut header = vec![
            Span::raw("  "),
            Span::styled(
                entry.id.clone(),
                Style::default()
                    .fg(palette.cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
        ];
        if entry.needs_human_approval() {
            header.push(Span::styled(" HITL ", badge_style(palette.yellow)));
        } else {
            header.push(Span::styled(
                "[approved]",
                Style::default().fg(palette.green),
            ));
        }
        if let Some(outcome) = entry.outcome {
            header.push(Span::raw(" "));
            match outcome {
                Outcome::Accepted => {
                    header.push(Span::styled(
                        "[accepted]",
                        Style::default().fg(palette.green),
                    ));
                }
                Outcome::Rejected => {
                    header.push(Span::styled(" REJECTED ", badge_style(palette.red)));
                }
            }
        }
        if entry.reversible == Some(false) {
            header.push(Span::raw(" "));
            header.push(Span::styled(
                "[irreversible]",
                Style::default()
                    .fg(palette.red)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        if let Some(ref ts) = entry.recorded_at {
            if !ts.is_empty() {
                header.push(Span::styled(format!("  @{ts}"), muted_style()));
            }
        }
        lines.push(Line::from(header));

        if let Some(ref decision) = entry.decision {
            push_labeled_field(
                &mut lines,
                "Decision",
                decision,
                Style::default().add_modifier(Modifier::BOLD),
                Style::default().add_modifier(Modifier::BOLD),
            );
        }
        if let Some(ref context) = entry.context {
            push_labeled_field(
                &mut lines,
                "Context",
                context,
                muted_style(),
                Style::default(),
            );
        }
        if let Some(ref rationale) = entry.rationale {
            push_labeled_field(
                &mut lines,
                "Rationale",
                rationale,
                muted_style(),
                Style::default(),
            );
        }
        if !entry.alternatives.is_empty() {
            lines.push(Line::from(Span::styled("    Alternatives:", muted_style())));
            for alt in &entry.alternatives {
                let mut spans = vec![
                    Span::raw("      • "),
                    Span::styled(alt.name.clone(), Style::default().fg(palette.cyan)),
                ];
                if !alt.tradeoffs.trim().is_empty() {
                    spans.push(Span::raw(format!(": {}", alt.tradeoffs.trim())));
                }
                lines.push(Line::from(spans));
            }
        }
        if let Some(ref assumptions) = entry.assumptions {
            push_labeled_field(
                &mut lines,
                "Assumptions",
                assumptions,
                muted_style(),
                Style::default(),
            );
        }
        if let Some(ref risks) = entry.risks {
            push_labeled_field(
                &mut lines,
                "Risks",
                risks,
                Style::default().fg(palette.yellow),
                Style::default(),
            );
        }
        if let Some(reversible) = entry.reversible {
            push_labeled_field(
                &mut lines,
                "Reversible",
                if reversible { "yes" } else { "no" },
                muted_style(),
                if reversible {
                    Style::default().fg(palette.green)
                } else {
                    Style::default().fg(palette.red)
                },
            );
        }
        if let Some(ref supersedes) = entry.supersedes {
            push_labeled_field(
                &mut lines,
                "Supersedes",
                supersedes,
                muted_style(),
                Style::default(),
            );
        }
        if !entry.related.is_empty() {
            push_labeled_field(
                &mut lines,
                "Related",
                &entry.related.join(", "),
                muted_style(),
                Style::default(),
            );
        }
    }
    lines
}

fn push_labeled_field(
    lines: &mut Vec<Line<'static>>,
    label: &str,
    value: &str,
    label_style: Style,
    value_style: Style,
) {
    let mut iter = value.lines();
    if let Some(first) = iter.next() {
        lines.push(Line::from(vec![
            Span::styled(format!("    {label}: "), label_style),
            Span::styled(first.to_string(), value_style),
        ]));
        for cont in iter {
            lines.push(Line::from(Span::styled(
                format!("      {cont}"),
                value_style,
            )));
        }
    }
}
