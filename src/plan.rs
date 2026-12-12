/// System prompt addendum appended during Plan Mode.
pub const PLAN_MODE_SYSTEM_ADDENDUM: &str =
    "You are in **read-only Plan Mode**. Your task is to research and plan — \
     NOT to modify anything.\n\n\
     Rules:\n\
     - Use read-only `bash` commands only: `rg`, `cat`, `ls`, `find`, `git status`/`diff`/`log`/`show`, \
       `head`, `tail`, `wc`, `jq`, `sed -n`, `grep`, `awk` (without system/redirection), etc.\n\
     - **Never** attempt file edits, builds, installs, deletions, or any mutating command — \
       they will be blocked.\n\
     - Do NOT use `execute_code` (Python) — it is disabled in Plan Mode.\n\
     - Produce a clear, concrete implementation plan including:\n\
       1. Goal and scope\n\
       2. Files and symbols to inspect/modify\n\
       3. Step-by-step changes\n\
       4. Edge cases and error handling\n\
       5. Verification steps\n\
     - Ask clarifying questions when requirements are ambiguous.";

/// Builds the user prompt sent when `/execute [notes]` is triggered after exiting Plan Mode.
pub fn build_execute_plan_prompt(extra_notes: Option<&str>) -> String {
    let notes = match extra_notes {
        Some(n) if !n.trim().is_empty() => format!("\nAdditional notes: {n}"),
        _ => String::new(),
    };

    format!(
        "PLAN MODE EXIT — EXECUTE PHASE ACTIVATED.\n\
         You were previously in read-only Plan Mode where you researched the codebase and \
         produced an implementation plan. Now Plan Mode is exited and you have full write access.\n\
         Implement the plan you developed during Plan Mode.{notes}\n\
         Use `bash` for files/processes and `execute_code` (stateful Python 3) for computation. \
         Chain and batch related commands (e.g., using `&&`, `;`, pipes, or subshells) together \
         within a single `bash` call rather than issuing separate tool calls for each step."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_mode_system_addendum_exists() {
        assert!(PLAN_MODE_SYSTEM_ADDENDUM.contains("read-only Plan Mode"));
        assert!(PLAN_MODE_SYSTEM_ADDENDUM.contains("rg"));
        assert!(PLAN_MODE_SYSTEM_ADDENDUM.contains("execute_code"));
    }

    #[test]
    fn build_execute_plan_prompt_without_notes() {
        let result = build_execute_plan_prompt(None);
        assert!(result.contains("PLAN MODE EXIT"));
        assert!(result.contains("EXECUTE PHASE ACTIVATED"));
        assert!(!result.contains("Additional notes"));
    }

    #[test]
    fn build_execute_plan_prompt_with_notes() {
        let result = build_execute_plan_prompt(Some("Focus on the auth module first."));
        assert!(result.contains("Additional notes: Focus on the auth module first."));
    }

    #[test]
    fn build_execute_plan_prompt_with_empty_notes() {
        let result = build_execute_plan_prompt(Some(""));
        assert!(!result.contains("Additional notes"));
    }
}
