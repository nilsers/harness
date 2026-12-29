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
            "\n\nVerification gate: When you emit <GOAL_COMPLETE>, the harness will automatically \
             run the following shell verification command via bash and require exit_code == 0:\n```bash\n{code}\n```"
        ),
        None => String::new(),
    };
    let tasks_line = if tasks_enabled {
        "\n- Track multi-step progress in the `tasks` tool (`plan` once, then `start` / `done` with `next_id`) rather than rewriting full checklists in prose."
    } else {
        ""
    };
    let decisions_line = if decisions_enabled {
        "\n- Record material taste and design decisions not specified in the objective in the decision log (`h.decisions.append(...)` via `execute_code`) at decision time, with context, chosen option, alternatives and trade-offs, rationale, assumptions, risks, and reversibility; flag approval-required decisions and include the log in the final summary."
    } else {
        ""
    };

    format!(
        "GOAL MODE ACTIVATED.\n\
         Objective: {objective}{verify_note}\n\n\
         Instructions:\n\
         - Work autonomously using `bash` (files/processes) and `execute_code` (stateful Python 3) until the objective is completely achieved and verified. Chain and batch related commands (e.g., using `&&`, `;`, pipes, or subshells) together within a single `bash` call rather than issuing separate tool calls for each step.{tasks_line}{decisions_line}\n\
         - Test and verify your work before finishing.\n\
         - Keep a work trail: after each phase, note the decision, why you chose it, the evidence (commit SHA or check output), and the result (green / reverted / INCONCLUSIVE / open). When wrong, add a new trail entry; never edit history.\n\
         - When finished and verified, report the outcome as a summary callout: a line starting with `[!SUMMARY]` followed by a brief summary of what was achieved (the title after `[!SUMMARY]` becomes the callout heading, e.g. `[!SUMMARY] Goal achieved`).\n\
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
         Continue working toward the goal, chaining and batching related commands within single `bash` calls when possible.{tasks_hint}{decisions_hint} Verify your results using `bash` or `execute_code`, and once done report a summary callout: a line starting with `[!SUMMARY]` followed by a brief summary of what was achieved (or `<GOAL_BLOCKED>reason</GOAL_BLOCKED>` if stuck)."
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
    let initial = build_goal_initial_prompt_with_tasks_and_decisions(
        objective,
        verify_code,
        tasks_enabled,
        decisions_enabled,
    );
    let task_block = match task_context {
        Some(ctx) if !ctx.trim().is_empty() => format!("\n\n{ctx}"),
        _ => String::new(),
    };
    let decision_block = match decision_context {
        Some(ctx) if !ctx.trim().is_empty() => format!("\n\n{ctx}"),
        _ => String::new(),
    };
    format!(
        "{initial}\n\n\
         --- Progress Checkpoint (from earlier iterations) ---\n\
         {summary}\n\
         --- End Checkpoint ---{task_block}{decision_block}\n\
         Continue from the next remaining step."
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
