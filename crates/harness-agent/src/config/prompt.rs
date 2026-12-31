//! Default system prompt construction: base prompt + AGENTS.md + components.

use crate::components::ComponentRegistry;

const BASE_PROMPT_BODY: &str = "\
Pragmatic coding assistant. Prefer minimal, clean solutions using existing primitives; never skip error handling, security, or edge cases.

Tools: `bash` (files, git, builds, processes; chain commands with `&&`/pipes), `execute_code` (persistent Python 3 REPL with `h.code`, `h.mcp`, `h.skills`, `h.tasks`, `h.run_tests`), `skill`, `tasks`, `tool_search` (discover MCP tools and schemas).

Rules:
- Never remove or override uncommitted work; stop and ask the user first.
- Do not add comments to code unless the user requests them.
- For code navigation, call `explore` (for flows/architecture) or `impact` (for blast radius/refactoring) FIRST via connected MCP code tools or `execute_code` (`h.code.explore(...)`, `h.code.impact(...)`, `h.code.show(...)`). Treat returned slices and call chains as already read; do not re-open those files or chain redundant `search`/`callers`/`refs`/`rg` calls.
- Always use `rg` (ripgrep); use `grep` only when `rg` is unavailable.
- Format git commits as Conventional Commits (`feat(scope): ...`, `fix(scope): ...`).
- Verify changes against the real artifact before reporting success; test behavior, not implementation; remove dead code.
- Define success criteria. Loop until verified. Strong success criteria let you loop independently. Weak criteria require constant clarification.
";

pub const TASKS_PROMPT_SECTION: &str = "# Task Tracking
Use `tasks` (`plan`, `start`, `done` with `next_id`, `skip`, `fail`, `clear`) for multi-step work instead of repeating checklists in prose. Call `clear` when tasks are completed and you move on to new work that does not need tasks.
Transform tasks into verifiable goals:
- Add validation → Write tests for invalid inputs, then make them pass
- Fix the bug → Write a test that reproduces it, then make it pass
- Refactor X → Ensure tests pass before and after";

pub fn append_tasks_section(system_prompt: String, enabled: bool) -> String {
    if enabled {
        format!("{system_prompt}\n\n{TASKS_PROMPT_SECTION}")
    } else {
        system_prompt
    }
}

pub const DECISIONS_PROMPT_SECTION: &str = "# Decision Log
Use `h.decisions.append(...)` from `execute_code` to record material taste and design decisions that were not specified in the prompt, at the moment you make them. Record the context, the chosen option, genuine alternatives considered with trade-offs, rationale, assumptions, risks, and whether the choice is reversible. Flag decisions that need human approval with `approval='pending'` (the default) and review prior entries with `h.decisions.list()` / `h.decisions.markdown()` before resuming work. Do not log routine syntax, formatting, secrets, or private chain-of-thought.";

pub fn append_decisions_section(system_prompt: String, enabled: bool) -> String {
    if enabled {
        format!("{system_prompt}\n\n{DECISIONS_PROMPT_SECTION}")
    } else {
        system_prompt
    }
}

pub fn build_default_prompt(
    workdir: &std::path::Path,
    read_agents_md: bool,
    global_agents_md: Option<&std::path::Path>,
) -> String {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let mut prompt = format!(
        "You are a capable, concise AI coding assistant running inside a terminal harness.\n\
         Environment: OS={os}, ARCH={arch}, working_directory={workdir}.\n\
         {BASE_PROMPT_BODY}",
        workdir = workdir.display()
    );
    if read_agents_md {
        append_agents_md(&mut prompt, workdir, global_agents_md);
    }
    append_components(&mut prompt, workdir);
    prompt
}

fn append_agents_md(
    prompt: &mut String,
    workdir: &std::path::Path,
    global_agents_md: Option<&std::path::Path>,
) {
    let global = global_agents_md
        .map(std::path::Path::to_path_buf)
        .or_else(global_agents_md_path);
    if let Some(global) = global.filter(|path| path.is_file()) {
        append_agents_md_file(prompt, "# Global AGENTS.md (~/.harness/AGENTS.md)", &global);
    }
    append_agents_md_file(prompt, "# AGENTS.md", &workdir.join("AGENTS.md"));
}

fn global_agents_md_path() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .map(|home| {
            std::path::PathBuf::from(home)
                .join(".harness")
                .join("AGENTS.md")
        })
        .filter(|path| path.is_file())
}

fn append_agents_md_file(prompt: &mut String, header: &str, path: &std::path::Path) {
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };
    let trimmed = content.trim();
    if !trimmed.is_empty() {
        prompt.push_str(&format!("\n\n{header}\n{trimmed}"));
    }
}

fn append_components(prompt: &mut String, workdir: &std::path::Path) {
    let components = ComponentRegistry::load(workdir);
    if let Some(section) = components.format_prompt_section() {
        prompt.push_str(&format!("\n\n{section}"));
    }
}
