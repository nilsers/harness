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

/// Parses `<GOAL_COMPLETE>...</GOAL_COMPLETE>` or `<GOAL_BLOCKED>...</GOAL_BLOCKED>`
/// from an assistant message (case-insensitive tag names, multiline body supported).
pub fn parse_goal_signal(text: &str) -> Option<GoalSignal> {
    if let Some(body) = extract_tag(text, "GOAL_COMPLETE") {
        return Some(GoalSignal::Complete(body));
    }
    if let Some(body) = extract_tag(text, "GOAL_BLOCKED") {
        return Some(GoalSignal::Blocked(body));
    }
    None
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
        // Handle unclosed tag gracefully by taking the remainder of the text.
        let body = text[content_start..].trim();
        Some(body.to_string())
    }
}

pub fn build_goal_initial_prompt(objective: &str, verify_code: Option<&str>) -> String {
    let verify_note = match verify_code {
        Some(code) => format!(
            "\n\nVerification gate: When you emit <GOAL_COMPLETE>, the harness will automatically \
             run the following Python verification code and require exit_code == 0:\n```python\n{code}\n```"
        ),
        None => String::new(),
    };

    format!(
        "GOAL MODE ACTIVATED.\n\
         Objective: {objective}{verify_note}\n\n\
         Instructions:\n\
         - Work autonomously using `bash` (files/processes) and `execute_code` (stateful Python 3) until the objective is completely achieved and verified. Chain and batch related commands (e.g., using `&&`, `;`, pipes, or subshells) together within a single `bash` call rather than issuing separate tool calls for each step.\n\
         - Test and verify your work before finishing.\n\
         - When finished and verified, include `<GOAL_COMPLETE>brief summary of what was achieved</GOAL_COMPLETE>` in your response.\n\
         - Only if you are genuinely blocked and cannot proceed, include `<GOAL_BLOCKED>reason</GOAL_BLOCKED>`."
    )
}

pub fn build_goal_nudge_prompt(iteration: usize, max_iterations: usize, objective: &str) -> String {
    format!(
        "Goal iteration {iteration}/{max_iterations} — the goal is not marked complete yet.\n\
         Objective: {objective}\n\
         Continue working toward the goal, chaining and batching related commands within single `bash` calls when possible. Verify your results using `bash` or `execute_code`, and emit \
         `<GOAL_COMPLETE>summary</GOAL_COMPLETE>` once done (or `<GOAL_BLOCKED>reason</GOAL_BLOCKED>` if stuck)."
    )
}

pub fn build_verification_failed_prompt(output: &ToolOutput) -> String {
    format!(
        "Verification check FAILED after your <GOAL_COMPLETE> signal. Do not stop yet — fix the issue and verify again.\n\
         Verification output:\n{}",
        output.format_for_llm()
    )
}

pub fn build_compaction_prompt(objective: &str) -> String {
    format!(
        "Context is getting long. Summarize your progress so far toward the goal:\n\
         Objective: {objective}\n\n\
         Provide a concise bullet list of: (1) what is already completed and verified, \
         (2) relevant files/state created, and (3) exact next steps remaining. Do NOT call any tools."
    )
}

pub fn build_post_compaction_prompt(
    objective: &str,
    summary: &str,
    verify_code: Option<&str>,
) -> String {
    let initial = build_goal_initial_prompt(objective, verify_code);
    format!(
        "{initial}\n\n\
         --- Progress Checkpoint (from earlier iterations) ---\n\
         {summary}\n\
         --- End Checkpoint ---\n\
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
