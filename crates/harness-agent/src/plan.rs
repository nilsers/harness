pub const PLAN_MODE_SYSTEM_ADDENDUM: &str =
    "You are in **read-only Plan Mode**. Your task is to research and plan — \
     NOT to modify anything.\n\n\
     Rules:\n\
     - Use read-only tools only: read-only `bash` commands (prefer `rg`; also `cat`, `ls`, `find`, \
       `git status`/`diff`/`log`/`show`, `head`, `tail`, `wc`, `jq`, `sed -n`, `awk` without \
       system/redirection), read-only `harness run <name>` components, read-only MCP tools (e.g. \
       `explore`, `impact`), `skill`, and `tool_search`.\n\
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

pub fn plan_mode_system_addendum(tasks_enabled: bool) -> String {
    plan_mode_system_addendum_with_decisions(tasks_enabled, false)
}

pub fn plan_mode_system_addendum_with_decisions(
    tasks_enabled: bool,
    decisions_enabled: bool,
) -> String {
    let mut text = PLAN_MODE_SYSTEM_ADDENDUM.to_string();
    if tasks_enabled {
        text.push_str(
            "\n- You may use the `tasks` tool to maintain your step checklist while planning.",
        );
    }
    if decisions_enabled {
        text.push_str(
            "\n- Include a Decisions section in your plan for any material taste or design choices (rationale, alternatives/trade-offs, risks, reversibility, and whether human approval is needed); record them with `h.decisions.append(...)` once Plan Mode exits (since `execute_code` is disabled in Plan Mode).",
        );
    }
    text
}

pub fn build_execute_plan_prompt(extra_notes: Option<&str>) -> String {
    build_execute_plan_prompt_with_tasks(extra_notes, false)
}

pub fn build_execute_plan_prompt_with_tasks(
    extra_notes: Option<&str>,
    tasks_enabled: bool,
) -> String {
    let notes = match extra_notes {
        Some(n) if !n.trim().is_empty() => format!("\nAdditional notes: {n}"),
        _ => String::new(),
    };
    let tasks_note = if tasks_enabled {
        " Advance your `tasks` checklist as you complete each step."
    } else {
        ""
    };

    format!(
        "PLAN MODE EXIT — EXECUTE PHASE ACTIVATED.\n\
         Plan Mode is exited and you now have full write access. \
         Implement the plan you developed during Plan Mode.{notes}{tasks_note}"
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
        assert!(PLAN_MODE_SYSTEM_ADDENDUM.contains("read-only MCP tools"));
    }

    #[test]
    fn plan_mode_decisions_addendum_defers_execute_code_until_exit() {
        let addendum = plan_mode_system_addendum_with_decisions(false, true);
        assert!(addendum.contains("h.decisions.append"));
        assert!(addendum.contains("once Plan Mode exits"));
        assert!(!addendum.contains("(via `execute_code`)"));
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
