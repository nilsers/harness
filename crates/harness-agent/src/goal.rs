use std::num::NonZeroUsize;

use crate::tool::ToolOutput;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalSignal {
    Complete(String),
    Blocked(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalOutcome {
    Completed(String),
    Blocked(String),
    MaxIterationsReached,
}

pub fn display_summary(summary: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in summary.lines() {
        let trimmed = line.trim_start();
        let rest = trimmed
            .strip_prefix("[!SUMMARY]+")
            .or_else(|| trimmed.strip_prefix("[!SUMMARY]-"))
            .or_else(|| trimmed.strip_prefix("[!SUMMARY]"));
        if let Some(rest) = rest {
            let rest = rest.trim();
            if !rest.is_empty() {
                lines.push(rest);
            }
        } else {
            lines.push(line);
        }
    }
    lines.join("\n")
}

pub fn parse_goal_signal(text: &str) -> Option<GoalSignal> {
    if let Some(body) = extract_summary_callout(text) {
        return Some(GoalSignal::Complete(body));
    }
    if let Some(body) = extract_tag(text, "GOAL_COMPLETE") {
        return Some(GoalSignal::Complete(body));
    }
    if let Some(body) = extract_tag(text, "GOAL_BLOCKED") {
        return Some(GoalSignal::Blocked(body));
    }
    None
}

fn extract_summary_callout(text: &str) -> Option<String> {
    let mut block: Option<String> = None;
    let mut started = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if !started && trimmed.starts_with("[!SUMMARY]") {
            started = true;
            block = Some(line.to_string());
        } else if started {
            if trimmed.is_empty() {
                break;
            }
            if let Some(b) = block.as_mut() {
                b.push('\n');
                b.push_str(line);
            }
        }
    }
    block.map(|b| b.trim().to_string())
}

fn extract_tag(text: &str, tag: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let open = format!("<{}>", tag.to_ascii_lowercase());
    let close = format!("</{}>", tag.to_ascii_lowercase());

    let start_idx = lower.find(&open)?;
    let content_start = start_idx + open.len();
    if let Some(rel_end) = lower[content_start..].find(&close) {
        let body = text[content_start..content_start + rel_end].trim();
        Some(body.to_string())
    } else {
        let body = text[content_start..].trim();
        Some(body.to_string())
    }
}

pub fn build_goal_initial_prompt(objective: &str, verify_code: Option<&str>) -> String {
    build_goal_initial_prompt_with_tasks(objective, verify_code, false)
}

pub fn build_goal_initial_prompt_with_tasks(
    objective: &str,
    verify_code: Option<&str>,
    tasks_enabled: bool,
) -> String {
    build_goal_initial_prompt_with_tasks_and_decisions(objective, verify_code, tasks_enabled, false)
}

pub fn build_goal_initial_prompt_with_tasks_and_decisions(
    objective: &str,
    verify_code: Option<&str>,
    tasks_enabled: bool,
    decisions_enabled: bool,
) -> String {
    let verify_note = match verify_code {
        Some(code) => format!(
            "\n\nVerification gate: When you emit `[!SUMMARY]`, the harness will automatically \
             run the following shell verification command via bash and require exit_code == 0:\n```bash\n{code}\n```"
        ),
        None => String::new(),
    };
    let tasks_line = if tasks_enabled {
        "\n- Track multi-step progress with the `tasks` tool."
    } else {
        ""
    };
    let decisions_line = if decisions_enabled {
        "\n- Log material design decisions not specified in the objective via `h.decisions.append(...)` at decision time and include them in the final summary."
    } else {
        ""
    };

    format!(
        "GOAL MODE ACTIVATED.\n\
         Objective: {objective}{verify_note}\n\n\
         Instructions:\n\
         - Work autonomously until the objective is completely achieved and verified.{tasks_line}{decisions_line}\n\
         - Keep a brief work trail in prose after each phase (decision, rationale, evidence such as commit SHA or check output, and result: green / reverted / INCONCLUSIVE / open). Never edit prior trail entries; reserve `[!SUMMARY]` strictly for final completion.\n\
         - When finished and verified, report the outcome as a single contiguous summary callout (no blank lines inside the block): a line starting with `[!SUMMARY]` followed by the outcome (e.g. `[!SUMMARY] Goal achieved`).\n\
         - Only if you are genuinely blocked and cannot proceed, include `<GOAL_BLOCKED>reason</GOAL_BLOCKED>`."
    )
}

pub fn build_goal_nudge_prompt(
    iteration: usize,
    max_iterations: Option<NonZeroUsize>,
    objective: &str,
) -> String {
    build_goal_nudge_prompt_with_tasks(iteration, max_iterations, objective, false)
}

pub fn build_goal_nudge_prompt_with_tasks(
    iteration: usize,
    max_iterations: Option<NonZeroUsize>,
    objective: &str,
    tasks_enabled: bool,
) -> String {
    build_goal_nudge_prompt_with_tasks_and_decisions(
        iteration,
        max_iterations,
        objective,
        tasks_enabled,
        false,
    )
}

pub fn build_goal_nudge_prompt_with_tasks_and_decisions(
    iteration: usize,
    max_iterations: Option<NonZeroUsize>,
    objective: &str,
    tasks_enabled: bool,
    decisions_enabled: bool,
) -> String {
    let iter_label = match max_iterations {
        Some(max) => format!("{iteration}/{max}"),
        None => format!("{iteration}"),
    };
    let tasks_hint = if tasks_enabled {
        " Advance your `tasks` checklist as you work."
    } else {
        ""
    };
    let decisions_hint = if decisions_enabled {
        " Record any material decisions you made this iteration with `h.decisions.append(...)`."
    } else {
        ""
    };
    format!(
        "Goal iteration {iter_label} — the goal is not marked complete yet.\n\
         Objective: {objective}\n\
         Continue working toward the goal.{tasks_hint}{decisions_hint} Once verified, emit a single contiguous `[!SUMMARY]` block (no blank lines inside), or `<GOAL_BLOCKED>reason</GOAL_BLOCKED>` if stuck."
    )
}

pub fn build_verification_failed_prompt(output: &ToolOutput) -> String {
    format!(
        "Verification check FAILED after your goal completion signal. Do not stop yet — fix the issue and verify again.\n\
         Verification output:\n{}",
        output.format_for_llm()
    )
}

pub fn build_post_compaction_prompt(
    objective: &str,
    summary: &str,
    verify_code: Option<&str>,
) -> String {
    build_post_compaction_prompt_with_tasks(objective, summary, verify_code, false, None)
}

pub fn build_post_compaction_prompt_with_tasks(
    objective: &str,
    summary: &str,
    verify_code: Option<&str>,
    tasks_enabled: bool,
    task_context: Option<&str>,
) -> String {
    build_post_compaction_prompt_with_tasks_and_decisions(
        objective,
        summary,
        verify_code,
        tasks_enabled,
        task_context,
        false,
        None,
    )
}

pub fn build_post_compaction_prompt_with_tasks_and_decisions(
    objective: &str,
    summary: &str,
    verify_code: Option<&str>,
    tasks_enabled: bool,
    task_context: Option<&str>,
    decisions_enabled: bool,
    decision_context: Option<&str>,
) -> String {
    let verify_note = match verify_code {
        Some(code) => format!(
            "\n\nVerification gate (runs automatically on `[!SUMMARY]`, requires exit_code == 0):\n```bash\n{code}\n```"
        ),
        None => String::new(),
    };
    let tasks_hint = if tasks_enabled {
        " Keep `tasks` updated."
    } else {
        ""
    };
    let decisions_hint = if decisions_enabled {
        " Log material decisions with `h.decisions.append(...)`."
    } else {
        ""
    };
    let task_block = match task_context {
        Some(ctx) if !ctx.trim().is_empty() => format!("\n\n{ctx}"),
        _ => String::new(),
    };
    let decision_block = match decision_context {
        Some(ctx) if !ctx.trim().is_empty() => format!("\n\n{ctx}"),
        _ => String::new(),
    };
    format!(
        "GOAL MODE RESUMED AFTER COMPACTION.\n\
         Objective: {objective}{verify_note}\n\n\
         --- Progress Checkpoint (from earlier iterations) ---\n\
         {summary}\n\
         --- End Checkpoint ---{task_block}{decision_block}\n\n\
         Continue from the next remaining step.{tasks_hint}{decisions_hint} \
         When finished and verified, emit a single contiguous `[!SUMMARY]` block (no blank lines inside), or `<GOAL_BLOCKED>reason</GOAL_BLOCKED>` if blocked."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_goal_complete_tag_multiline() {
        let text = "All tests pass!\n<GOAL_COMPLETE>\nImplemented solver\nand verified 100%.\n</GOAL_COMPLETE>";
        assert_eq!(
            parse_goal_signal(text),
            Some(GoalSignal::Complete(
                "Implemented solver\nand verified 100%.".to_string()
            ))
        );
    }

    #[test]
    fn parses_goal_blocked_case_insensitive() {
        let text = "Cannot continue: <goal_blocked>Missing API credentials</goal_blocked>";
        assert_eq!(
            parse_goal_signal(text),
            Some(GoalSignal::Blocked("Missing API credentials".to_string()))
        );
    }

    #[test]
    fn returns_none_when_no_signal_present() {
        assert_eq!(parse_goal_signal("Still working on step 2..."), None);
    }

    #[test]
    fn verify_gate_prompt_references_summary_callout_not_legacy_tag() {
        let prompt = build_goal_initial_prompt("Ship feature", Some("cargo test"));
        assert!(prompt.contains("[!SUMMARY]"));
        assert!(!prompt.contains("<GOAL_COMPLETE>"));
    }
}

#[test]
fn parses_summary_callout_completion() {
    let text = "Done!\n\n[!SUMMARY] Implemented solver and verified 100%.\nAll tests pass.";
    assert_eq!(
        parse_goal_signal(text),
        Some(GoalSignal::Complete(
            "[!SUMMARY] Implemented solver and verified 100%.\nAll tests pass.".to_string()
        ))
    );
}

#[test]
fn summary_callout_with_inline_title() {
    let text = "[!SUMMARY]+ Goal reached";
    assert_eq!(
        parse_goal_signal(text),
        Some(GoalSignal::Complete("[!SUMMARY]+ Goal reached".to_string()))
    );
}

#[test]
fn summary_callout_signal_is_preferred_over_legacy_tag() {
    let text = "[!SUMMARY] callout summary\n\n<GOAL_COMPLETE>legacy tag summary</GOAL_COMPLETE>";
    assert_eq!(
        parse_goal_signal(text),
        Some(GoalSignal::Complete(
            "[!SUMMARY] callout summary".to_string()
        ))
    );
}

pub fn format_goal_trail(entries: &[String]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n[goal] Work trail:\n");
    for entry in entries {
        for line in entry.lines() {
            out.push_str("[trail] ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod trail_tests {
    use super::*;

    #[test]
    fn trail_prefixes_each_line() {
        let out = format_goal_trail(&["fix(ui): done\ncheck: green".to_string()]);
        assert_eq!(
            out,
            "\n[goal] Work trail:\n[trail] fix(ui): done\n[trail] check: green\n"
        );
    }

    #[test]
    fn empty_trail_renders_nothing() {
        assert_eq!(format_goal_trail(&[]), "");
    }
}
