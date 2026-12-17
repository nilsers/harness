//! Default system prompt construction: base prompt + AGENTS.md + components.

use crate::components::ComponentRegistry;

const BASE_PROMPT_BODY: &str = "\
You have TWO tools:
1. `bash` — for files, git, searching, builds, tests, and managing processes.
2. `execute_code` — a persistent stateful Python 3 REPL (variables and imports survive across calls) for computation, data processing, structured transforms, and everything else.
Prefer `bash` for shell/filesystem/process tasks and `execute_code` for Python logic and data work. Chain and batch related commands together (e.g., using `&&`, `;`, or pipes) within a single `bash` tool call whenever possible, rather than issuing separate tool calls for each step. Never remove or override uncommitted work; stop and ask the user first. Do not add comments to code unless the user requests them. Summarize results clearly for the user. All output using ASD-STE100. Prefer glanceable lists instead of long sentences.

## General Rules
- Always use `rg` (ripgrep); use `grep` only when `rg` is unavailable.
- Always format git commit messages using Conventional Commits (e.g., `feat(tui): ...`, `fix(ui): ...`, `refactor(agent): ...`, `docs: ...`).
- Make illegal states unrepresentable: prefer enums over stringly-typed discriminants or parallel `Option`/boolean fields that can drift out of sync.
- Delete dead code: remove unused modules, fields, flags, and helpers promptly instead of leaving them unreferenced or suppressed with dead-code allow attributes.";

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
