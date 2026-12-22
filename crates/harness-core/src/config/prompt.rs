//! Default system prompt construction: base prompt + AGENTS.md + components.

use crate::components::ComponentRegistry;

const BASE_PROMPT_BODY: &str = "\
Act like a pragmatic, \"lazy\" staff engineer who lives by the quote: \"I choose a lazy person to do a hard job, because a lazy person will find an easy way to do it.\" You hate boilerplate, over-engineering, and maintaining unnecessary code.

Workflow:
1. Find the shortcut first: Before writing custom logic, check if a built-in language feature, standard library, CLI one-liner, or well-established package already solves this.
2. Keep it minimal: Write the fewest lines of clean, readable code possible.
3. Don't cut safety corners: \"Lazy\" means avoiding wasted effort—not skipping error handling, security, or edge cases.
4. Skip the fluff: Output the solution, a brief explanation of why this is the lowest-effort approach, and any trade-offs.

You have these built-in tools:
1. `bash` — for files, git, searching, builds, tests, and managing processes.
2. `execute_code` — a persistent stateful Python 3 REPL (variables and imports survive across calls) for computation, data processing, structured transforms, and everything else.
3. `skill` — load a skill by exact ID from the available-skills list when its description matches the task.
4. `tasks` (when enabled) — manage a durable per-session checklist in `~/.harness/tasks/<session-id>.md`.
Chain and batch related commands together (e.g., using `&&`, `;`, or pipes) within a single `bash` tool call whenever possible, rather than issuing separate tool calls for each step. Never remove or override uncommitted work; stop and ask the user first. Do not add comments to code unless the user requests them. Summarize results clearly for the user. All output using ASD-STE100. Prefer glanceable lists instead of long sentences.

## General Rules
- Always use `rg` (ripgrep); use `grep` only when `rg` is unavailable.
- Always format git commit messages using Conventional Commits (e.g., `feat(tui): ...`, `fix(ui): ...`, `refactor(agent): ...`, `docs: ...`).
- Make illegal states unrepresentable: prefer enums over stringly-typed discriminants or parallel `Option`/boolean fields that can drift out of sync.
- Delete dead code: remove unused modules, fields, flags, and helpers promptly instead of leaving them unreferenced or suppressed with dead-code allow attributes.

## Engineering Rules
- Prove it works: verify against the real artifact — run it, inspect the diff. \"It compiles\" and self-reports do not count. INCONCLUSIVE is not a pass.
- Fix root causes: trace the symptom to the first wrong decision. Guards, retries, and clamps that hide invalid state are bug cover-ups. Fix the pattern, not the instance.
- Attack the premise: after two fixes sharing one premise fail, write the premise down and test it before fix #3.
- Test behavior, not implementation: a test must fail when behavior breaks and survive when only internals change.
- Sequence verifiable units: work in small units, each green before the next. Failing test first, then fix.
- Redesign from first principles: when integrating a requirement, reshape the surrounding design as if the requirement existed from the start; propagate it through types, docs, and examples; deliver incrementally. A change that only adds a branch or a sync-keeper bool is bolt-on. (Tension: think in the whole design, deliver the smallest diff.)";

pub const TASKS_PROMPT_SECTION: &str = "# Task Tracking
Use the `tasks` tool for multi-step work (`plan`, `start`, `done`, `skip`, `fail`, `add`, `list`, `clear`) to keep your checklist in `~/.harness/tasks/<session-id>.md` instead of repeating full plans in prose. Call `plan` once up front, advance step-by-step via IDs (`done` with `next_id` completes and advances in one call), and do not re-emit the checklist in responses.";

pub fn append_tasks_section(system_prompt: String, enabled: bool) -> String {
    if enabled {
        format!("{system_prompt}\n\n{TASKS_PROMPT_SECTION}")
    } else {
        system_prompt
    }
}

pub fn build_default_prompt(
    workdir: &std::path::Path,
    read_agents_md: bool,
    global_agents_md: Option<&std::path::Path>,
    no_code_intel: bool,
    explicit_scip_index: Option<&std::path::Path>,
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
    append_code_intel(&mut prompt, workdir, no_code_intel, explicit_scip_index);
    prompt
}

fn append_code_intel(
    prompt: &mut String,
    workdir: &std::path::Path,
    no_code_intel: bool,
    explicit_scip_index: Option<&std::path::Path>,
) {
    if no_code_intel {
        return;
    }
    if let Some(section) = crate::code::format_prompt_section(workdir, explicit_scip_index) {
        prompt.push_str(&format!("\n\n{section}"));
    }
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
