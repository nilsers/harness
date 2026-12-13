use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::markdown::highlight_diff_line;
use crate::markdown::render_markdown;
use crate::session::format_hhmm;
use crate::theme::Palette;
use crate::tool::ToolKind;
use crate::tui::TranscriptItem;

use super::format::{format_duration_ms, suggest_error_remediation, truncate_preview};
use super::{badge_style, muted_style, shorten_home};

pub(super) const COLLAPSE_TOOL_THRESHOLD: usize = 12;

#[allow(clippy::too_many_arguments)]
pub(super) fn append_transcript_item(
    lines: &mut Vec<Line<'static>>,
    _item_idx: usize,
    item: &TranscriptItem,
    timestamp: Option<u64>,
    transcript_width: u16,
    rule_width: usize,
    expand_details: bool,
    palette: &Palette,
) {
    match item {
        TranscriptItem::User(text) => {
            let band_style = Style::default().bg(palette.user_bg);
            let width = (transcript_width as usize).max(1);
            let pad_line = Line::from(Span::styled("\u{00A0}", band_style)).style(band_style);
            let ts_label = timestamp
                .filter(|&s| s > 0)
                .map(|s| format!("[{}]", format_hhmm(s)))
                .unwrap_or_default();

            let user_lines: Vec<&str> = if text.is_empty() {
                vec![""]
            } else {
                text.lines().collect()
            };
            lines.push(pad_line.clone());
            for (idx, l) in user_lines.iter().enumerate() {
                let left = format!("  {l}");
                let left_w = Span::raw(left.as_str()).width();
                // Reserve 2 right-padding cols so `[HH:MM]` sits cleanly inside the right edge
                // without trailing spaces that could wrap onto an extra line.
                let right_margin = 2usize;
                if idx == 0
                    && !ts_label.is_empty()
                    && left_w + ts_label.len() + right_margin + 2 <= width
                {
                    let pad = width.saturating_sub(left_w + ts_label.len() + right_margin);
                    lines.push(
                        Line::from(vec![
                            Span::styled(left, band_style),
                            Span::styled(" ".repeat(pad), band_style),
                            Span::styled(ts_label.clone(), band_style.add_modifier(Modifier::DIM)),
                        ])
                        .style(band_style),
                    );
                } else {
                    lines.push(Line::from(Span::styled(left, band_style)).style(band_style));
                }
            }
            lines.push(pad_line);
            lines.push(Line::raw(""));
        }
        TranscriptItem::Assistant(text) => {
            let md_width = transcript_width.saturating_sub(1);
            for md_line in render_markdown(text, md_width, palette) {
                lines.push(md_line);
            }
            lines.push(Line::raw(""));
        }
        TranscriptItem::Reasoning { text, duration_ms } => {
            let char_count = text.chars().count();
            let est_tokens = (char_count / 4).max(1);
            let dur_suffix = duration_ms
                .map(|ms| format!(" ({})", format_duration_ms(ms)))
                .unwrap_or_default();
            if expand_details {
                lines.push(Line::from(Span::styled(
                    format!(" ▾ Thought{dur_suffix} · ~{est_tokens} tok — Ctrl+E to collapse"),
                    muted_style().add_modifier(Modifier::ITALIC),
                )));
                for l in text.lines() {
                    lines.push(Line::from(Span::styled(
                        format!(" {l}"),
                        muted_style().add_modifier(Modifier::ITALIC),
                    )));
                }
            } else {
                lines.push(Line::from(Span::styled(
                    format!(
                        " ▸ Thought{dur_suffix} · {char_count} chars (~{est_tokens} tok) — Ctrl+E to expand"
                    ),
                    muted_style().add_modifier(Modifier::ITALIC),
                )));
            }
            lines.push(Line::raw(""));
        }
        TranscriptItem::ToolResult {
            kind,
            command,
            output,
            summary,
            duration_ms,
        } => {
            let is_ok = !output.timed_out && output.exit_code == Some(0);
            let tool_bg = if is_ok {
                palette.tool_ok_bg
            } else {
                palette.tool_err_bg
            };
            let band_style = Style::default().bg(tool_bg);
            let width = (transcript_width as usize).max(1);
            let pad_line = Line::from(Span::styled("\u{00A0}", band_style)).style(band_style);
            let headline = parse_tool_headline(*kind, command);

            let (status_text, status_fg) = if output.timed_out {
                ("TIMED OUT".to_string(), palette.red)
            } else if is_ok {
                ("✓".to_string(), palette.green)
            } else {
                let code = output
                    .exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".to_string());
                (format!("✗ exit {code}"), palette.red)
            };

            let mut right_meta = status_text;
            if let Some(ms) = duration_ms {
                right_meta.push_str(&format!(" · {}", format_duration_ms(*ms)));
            }
            if let Some(secs) = timestamp.filter(|&s| s > 0) {
                right_meta.push_str(&format!(" [{}]", format_hhmm(secs)));
            }

            let verb_style = band_style.add_modifier(Modifier::BOLD);
            let target_style = if headline.is_read {
                band_style.fg(palette.magenta)
            } else {
                band_style.fg(palette.cyan)
            };
            let range_style = band_style.fg(palette.yellow);
            let meta_style = if is_ok {
                band_style.fg(status_fg).add_modifier(Modifier::DIM)
            } else {
                band_style.fg(status_fg).add_modifier(Modifier::BOLD)
            };

            let right_margin = 2usize;
            let verb_part = format!("  {}  ", headline.verb);
            let range_part = headline
                .range
                .as_ref()
                .map(|r| format!(":{r}"))
                .unwrap_or_default();
            let fixed_w = Span::raw(verb_part.as_str()).width()
                + Span::raw(range_part.as_str()).width()
                + Span::raw(right_meta.as_str()).width()
                + right_margin
                + 2;
            let target_display = if width > fixed_w + 8 {
                truncate_preview(&headline.target, width - fixed_w)
            } else {
                truncate_preview(&headline.target, width.saturating_sub(14).max(8))
            };

            let left_w = Span::raw(verb_part.as_str()).width()
                + Span::raw(target_display.as_str()).width()
                + Span::raw(range_part.as_str()).width();
            let right_w = Span::raw(right_meta.as_str()).width();

            let mut header_spans = vec![
                Span::styled(verb_part, verb_style),
                Span::styled(target_display, target_style),
            ];
            if !range_part.is_empty() {
                header_spans.push(Span::styled(range_part, range_style));
            }
            if left_w + right_w + right_margin + 2 <= width {
                let pad = width.saturating_sub(left_w + right_w + right_margin);
                header_spans.push(Span::styled(" ".repeat(pad), band_style));
                header_spans.push(Span::styled(right_meta, meta_style));
            } else {
                header_spans.push(Span::styled("  ", band_style));
                header_spans.push(Span::styled(right_meta, meta_style));
            }

            lines.push(pad_line.clone());
            lines.push(Line::from(header_spans).style(band_style));

            let mut output_rows: Vec<(bool, &str)> = Vec::new();
            for l in output.stdout.lines() {
                output_rows.push((false, l));
            }
            for l in output.stderr.lines() {
                output_rows.push((true, l));
            }

            if !expand_details {
                if headline.is_read && is_ok {
                    // Clean single-line read band (Ctrl+E expands raw contents).
                } else if let Some(summary_text) = summary.as_deref() {
                    let summary_style = if is_ok {
                        band_style.fg(palette.green)
                    } else {
                        band_style.fg(palette.red)
                    };
                    lines.push(
                        Line::from(Span::styled(format!("  {summary_text}"), summary_style))
                            .style(band_style),
                    );
                    if !output_rows.is_empty() {
                        let count = output_rows.len();
                        lines.push(
                            Line::from(Span::styled(
                                format!("  … ({count} raw lines · ↕ Ctrl+E to expand)"),
                                band_style
                                    .fg(palette.cyan)
                                    .add_modifier(Modifier::DIM | Modifier::ITALIC),
                            ))
                            .style(band_style),
                        );
                    }
                } else if output_rows.len() > COLLAPSE_TOOL_THRESHOLD {
                    let (first_is_err, first_line) = output_rows
                        .iter()
                        .copied()
                        .find(|(_, l)| !l.trim().is_empty())
                        .unwrap_or(output_rows[0]);
                    let preview_budget =
                        (transcript_width as usize).saturating_sub(10).clamp(20, 72);
                    let preview = truncate_preview(first_line, preview_budget);
                    let remaining = output_rows.len().saturating_sub(1);
                    let preview_style = if first_is_err {
                        band_style.fg(palette.red)
                    } else {
                        band_style.add_modifier(Modifier::DIM)
                    };
                    lines.push(
                        Line::from(Span::styled(format!("  {preview}"), preview_style))
                            .style(band_style),
                    );
                    lines.push(
                        Line::from(Span::styled(
                            format!("  … (+{remaining} more lines · ↕ Ctrl+E to expand)"),
                            band_style
                                .fg(palette.cyan)
                                .add_modifier(Modifier::DIM | Modifier::ITALIC),
                        ))
                        .style(band_style),
                    );
                } else if !output_rows.is_empty() && (!is_ok || output_rows.len() <= 4) {
                    for (is_err, l) in &output_rows {
                        let row_style = if *is_err {
                            band_style.fg(palette.red)
                        } else {
                            band_style.add_modifier(Modifier::DIM)
                        };
                        lines.push(
                            Line::from(Span::styled(format!("  {l}"), row_style)).style(band_style),
                        );
                    }
                }
            } else {
                // Expanded: show full command (if multi-line) and all output lines inside the band.
                if command.lines().count() > 1 {
                    for cmd_line in command.lines() {
                        lines.push(
                            Line::from(Span::styled(
                                format!("  $ {cmd_line}"),
                                band_style.fg(palette.yellow),
                            ))
                            .style(band_style),
                        );
                    }
                }
                if output_rows.is_empty() {
                    lines.push(
                        Line::from(Span::styled(
                            "  (no output)",
                            band_style.add_modifier(Modifier::DIM),
                        ))
                        .style(band_style),
                    );
                } else {
                    let looks_like_diff = command.contains("diff")
                        || output_rows
                            .iter()
                            .any(|(_, l)| l.starts_with("@@ ") || l.starts_with("diff --git "));
                    for (is_err, l) in output_rows {
                        if is_err {
                            lines.push(
                                Line::from(Span::styled(
                                    format!("  {l}"),
                                    band_style.fg(palette.red),
                                ))
                                .style(band_style),
                            );
                        } else if looks_like_diff {
                            let mut diff_span = highlight_diff_line(l, palette);
                            diff_span.style = diff_span.style.bg(tool_bg);
                            lines.push(
                                Line::from(vec![Span::styled("  ", band_style), diff_span])
                                    .style(band_style),
                            );
                        } else {
                            lines.push(
                                Line::from(Span::styled(
                                    format!("  {l}"),
                                    band_style.add_modifier(Modifier::DIM),
                                ))
                                .style(band_style),
                            );
                        }
                    }
                }
            }

            lines.push(pad_line);
            lines.push(Line::raw(""));
        }
        TranscriptItem::ToolDeclined { kind, command } => {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{} ", kind.name()),
                    Style::default()
                        .fg(palette.yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" DECLINED ", badge_style(palette.yellow)),
            ]));
            let prefix = match kind {
                ToolKind::Bash => "  $ ",
                ToolKind::ExecuteCode => "  >>> ",
            };
            lines.push(Line::from(Span::styled(
                format!("{prefix}{command}"),
                muted_style(),
            )));
            lines.push(Line::raw(""));
        }
        TranscriptItem::ToolBlocked {
            kind,
            command,
            reason,
        } => {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{} ", kind.name()),
                    Style::default()
                        .fg(palette.yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" BLOCKED (PLAN) ", badge_style(palette.blue)),
            ]));
            let prefix = match kind {
                ToolKind::Bash => "  $ ",
                ToolKind::ExecuteCode => "  >>> ",
            };
            lines.push(Line::from(Span::styled(
                format!("{prefix}{command}"),
                Style::default().fg(palette.blue),
            )));
            lines.push(Line::from(Span::styled(
                format!("    Reason: {reason}"),
                Style::default()
                    .fg(palette.blue)
                    .add_modifier(Modifier::DIM),
            )));
            lines.push(Line::raw(""));
        }
        TranscriptItem::Compacted { before, after } => {
            lines.push(Line::from(Span::styled(
                format!("── Context compacted: {before} → {after} messages ──"),
                Style::default()
                    .fg(palette.magenta)
                    .add_modifier(Modifier::DIM),
            )));
            lines.push(Line::raw(""));
        }
        TranscriptItem::System(text) => {
            for (idx, l) in text.lines().enumerate() {
                let prefix = if idx == 0 { "⚡ " } else { "   " };
                lines.push(Line::from(Span::styled(
                    format!("{prefix}{l}"),
                    muted_style(),
                )));
            }
            lines.push(Line::raw(""));
        }
        TranscriptItem::Error(text) => {
            let border_style = Style::default().fg(palette.red);
            let box_rule = "─".repeat(rule_width.saturating_sub(14).clamp(4, 48));
            lines.push(Line::from(vec![
                Span::styled("┌─ ", border_style),
                Span::styled(" ⚠ ERROR ", badge_style(palette.red)),
                Span::styled(format!(" {box_rule}"), border_style),
            ]));
            for l in text.lines() {
                lines.push(Line::from(vec![
                    Span::styled("│ ", border_style),
                    Span::styled(
                        l.to_string(),
                        Style::default()
                            .fg(palette.red)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]));
            }
            if let Some(hint) = suggest_error_remediation(text) {
                lines.push(Line::from(vec![
                    Span::styled("│ ", border_style),
                    Span::styled(
                        format!("💡 Try: {hint}"),
                        Style::default()
                            .fg(palette.cyan)
                            .add_modifier(Modifier::ITALIC),
                    ),
                ]));
            }
            lines.push(Line::from(Span::styled(
                format!("└{}", "─".repeat(rule_width.min(48))),
                border_style,
            )));
            lines.push(Line::raw(""));
        }
    }
}

pub(super) struct ToolHeadline {
    pub verb: &'static str,
    pub target: String,
    pub range: Option<String>,
    pub is_read: bool,
}

/// Returns `true` when `command` is a simple file-read command (`sed -n`, `head`, `cat`, `nl`).
pub fn is_read_tool_command(kind: ToolKind, command: &str) -> bool {
    parse_tool_headline(kind, command).is_read
}

/// Parses a tool invocation into a compact `(verb, target, optional_range)` headline
/// suitable for single-line shaded tool bands (e.g. `read  ~/repo/src/main.rs:1-60`).
pub(super) fn parse_tool_headline(kind: ToolKind, command: &str) -> ToolHeadline {
    let trimmed = command.trim();
    if kind == ToolKind::ExecuteCode {
        let first = trimmed
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim();
        return ToolHeadline {
            verb: "execute_code",
            target: first.to_string(),
            range: None,
            is_read: false,
        };
    }

    // Strip a redundant leading `cd <dir> && ` prefix (common when LLMs anchor commands).
    let effective = strip_leading_cd(trimmed);

    // Single-line, non-piped, non-chained commands can be parsed cleanly into semantic verbs.
    let is_simple = !effective.contains('\n')
        && !effective.contains('|')
        && !effective.contains("&&")
        && !effective.contains("||")
        && !effective.contains(';');

    if is_simple {
        let tokens: Vec<&str> = effective.split_whitespace().collect();
        if let Some(&first) = tokens.first() {
            // `sed -n '1,60p' <file>` -> `read  <file>:1-60`
            if first == "sed" && tokens.len() == 4 && tokens[1] == "-n" {
                let expr = tokens[2].trim_matches(['\'', '"']);
                if let Some(range_raw) = expr.strip_suffix('p') {
                    let range = range_raw.replace(',', "-");
                    if !range.is_empty()
                        && range
                            .chars()
                            .all(|c| c.is_ascii_digit() || c == '-' || c == '$')
                    {
                        return ToolHeadline {
                            verb: "read",
                            target: shorten_home(tokens[3].trim_matches(['\'', '"'])),
                            range: Some(range),
                            is_read: true,
                        };
                    }
                }
            }
            // `head -n <N> <file>` -> `read  <file>:1-<N>`
            if first == "head" && tokens.len() == 4 && tokens[1] == "-n" {
                if let Ok(n) = tokens[2].parse::<u64>() {
                    return ToolHeadline {
                        verb: "read",
                        target: shorten_home(tokens[3].trim_matches(['\'', '"'])),
                        range: Some(format!("1-{n}")),
                        is_read: true,
                    };
                }
            }
            // `cat <file>` or `nl -ba <file>` -> `read  <file>`
            if first == "cat" && tokens.len() == 2 && !tokens[1].starts_with('-') {
                return ToolHeadline {
                    verb: "read",
                    target: shorten_home(tokens[1].trim_matches(['\'', '"'])),
                    range: None,
                    is_read: true,
                };
            }
            if first == "nl" && tokens.len() == 3 && tokens[1].starts_with('-') {
                return ToolHeadline {
                    verb: "read",
                    target: shorten_home(tokens[2].trim_matches(['\'', '"'])),
                    range: None,
                    is_read: true,
                };
            }
            // `rg ...` / `grep ...` -> `search  ...`
            if matches!(first, "rg" | "grep" | "egrep" | "fgrep") && tokens.len() >= 2 {
                return ToolHeadline {
                    verb: "search",
                    target: tokens[1..].join(" "),
                    range: None,
                    is_read: false,
                };
            }
            // `ls ...` / `fd ...` / `tree ...` -> `list  ...`
            if matches!(first, "ls" | "fd" | "tree") {
                return ToolHeadline {
                    verb: "list",
                    target: if tokens.len() > 1 {
                        shorten_home(&tokens[1..].join(" "))
                    } else {
                        ".".to_string()
                    },
                    range: None,
                    is_read: false,
                };
            }
            // `harness run <comp> ...` -> `run  <comp> ...`
            if (first == "harness" || first.ends_with("/harness"))
                && tokens.get(1) == Some(&"run")
                && tokens.len() >= 3
            {
                return ToolHeadline {
                    verb: "run",
                    target: tokens[2..].join(" "),
                    range: None,
                    is_read: false,
                };
            }
            // `git ...` / `cargo ...`
            if first == "git" && tokens.len() >= 2 {
                return ToolHeadline {
                    verb: "git",
                    target: tokens[1..].join(" "),
                    range: None,
                    is_read: false,
                };
            }
            if first == "cargo" && tokens.len() >= 2 {
                return ToolHeadline {
                    verb: "cargo",
                    target: tokens[1..].join(" "),
                    range: None,
                    is_read: false,
                };
            }
        }
    }

    let first_line = effective.lines().next().unwrap_or("").trim();
    ToolHeadline {
        verb: "bash",
        target: first_line.to_string(),
        range: None,
        is_read: false,
    }
}

fn strip_leading_cd(cmd: &str) -> &str {
    if let Some((head, tail)) = cmd.split_once("&&") {
        let head_trimmed = head.trim();
        if head_trimmed.starts_with("cd ") && !head_trimmed.contains([';', '|', '\n']) {
            let rest = tail.trim();
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    cmd
}
