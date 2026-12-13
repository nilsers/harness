pub mod filters;
pub mod runner;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::tool::ToolOutput;

pub use filters::{apply_filter, BuiltinFilter, FilterSpec, FilteredOutput};

/// Raw capture ceiling (2 MiB) used when a command matches an output filter,
/// ensuring failures in the middle of large test output are never dropped before filtering.
pub const FILTER_RAW_CAPTURE_BYTES: usize = 2 * 1024 * 1024;

/// Declarative definition of a user- or project-defined software-building component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentSpec {
    #[serde(skip)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Shell command executed via `bash -c` (optional if `depends` is non-empty).
    #[serde(default)]
    pub command: Option<String>,
    /// Ordered list of child component names to run sequentially (stops on first failure).
    #[serde(default)]
    pub depends: Vec<String>,
    /// Command prefixes that should automatically use this component's filter when run via `bash`.
    #[serde(default)]
    pub match_prefixes: Vec<String>,
    /// Output filter applied to condense output for the LLM.
    #[serde(default)]
    pub filter: FilterSpec,
    /// Whether this component is safe to run in read-only Plan Mode.
    #[serde(default)]
    pub read_only: bool,
    /// Optional execution timeout override in seconds.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Top-level JSON schema for `.harness/components.json` and `~/.harness/components.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ComponentsFile {
    #[serde(default)]
    components: BTreeMap<String, ComponentSpec>,
}

/// Registry of software-building components and output filters for a workspace.
#[derive(Debug, Clone, Default)]
pub struct ComponentRegistry {
    components: BTreeMap<String, ComponentSpec>,
    extra_path_dirs: Vec<PathBuf>,
}

impl ComponentRegistry {
    /// Loads components from `~/.harness/` (global) and `<workdir>/.harness/` (project).
    /// Project definitions override global definitions with the same name.
    pub fn load(workdir: &Path) -> Self {
        let global_dir = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".harness"));
        let project_dir = workdir.join(".harness");
        Self::load_from_paths(global_dir.as_deref(), Some(&project_dir))
    }

    /// Loads components from explicit global and project `.harness` directories (testable).
    pub fn load_from_paths(global_dir: Option<&Path>, project_dir: Option<&Path>) -> Self {
        let mut components = BTreeMap::new();
        let mut extra_path_dirs = Vec::new();

        // 1. Global config + bin scripts
        if let Some(dir) = global_dir {
            load_components_file(&dir.join("components.json"), &mut components);
            let bin_dir = dir.join("bin");
            if bin_dir.is_dir() {
                discover_bin_scripts(&bin_dir, &mut components);
                extra_path_dirs.push(bin_dir);
            }
        }

        // 2. Project config + bin scripts (override global; project bin comes first in PATH)
        if let Some(dir) = project_dir {
            load_components_file(&dir.join("components.json"), &mut components);
            let bin_dir = dir.join("bin");
            if bin_dir.is_dir() {
                discover_bin_scripts(&bin_dir, &mut components);
                extra_path_dirs.insert(0, bin_dir);
            }
        }

        Self {
            components,
            extra_path_dirs,
        }
    }

    pub fn get(&self, name: &str) -> Option<&ComponentSpec> {
        self.components.get(name)
    }

    pub fn list(&self) -> Vec<&ComponentSpec> {
        self.components.values().collect()
    }

    /// Directories (project `.harness/bin`, global `~/.harness/bin`) to prepend to `PATH`.
    pub fn extra_path_dirs(&self) -> &[PathBuf] {
        &self.extra_path_dirs
    }

    /// Returns `true` if `name` is a registered component marked `read_only = true`
    /// (and for composite components, all `depends` are also read-only with no cycles).
    pub fn is_read_only_component(&self, name: &str) -> bool {
        let mut visiting = HashSet::new();
        self.is_read_only_recursive(name, &mut visiting)
    }

    fn is_read_only_recursive<'a>(
        &'a self,
        name: &'a str,
        visiting: &mut HashSet<&'a str>,
    ) -> bool {
        if !visiting.insert(name) {
            return false; // cycle
        }
        let Some(spec) = self.components.get(name) else {
            return false;
        };
        if !spec.read_only {
            return false;
        }
        for dep in &spec.depends {
            if !self.is_read_only_recursive(dep, visiting) {
                return false;
            }
        }
        visiting.remove(name);
        true
    }

    /// Finds the `FilterSpec` that should be applied to a raw `bash` command, if any.
    /// Returns `None` if the command opts out (`HARNESS_RAW=1`), invokes `harness run`
    /// (which already filters its own output), or has no matching filter.
    pub fn match_filter_for_command(&self, command: &str) -> Option<FilterSpec> {
        let trimmed = command.trim();
        if trimmed.is_empty() || trimmed.contains("HARNESS_RAW=1") {
            return None;
        }

        let normalized = strip_leading_env_vars(trimmed);

        // `harness run` already handles its own output filtering.
        if is_harness_run_command(normalized) {
            return None;
        }

        // 1. User/project component explicit `match_prefixes` (highest priority).
        for spec in self.components.values() {
            for prefix in &spec.match_prefixes {
                if command_matches_prefix(normalized, prefix) {
                    return match spec.filter {
                        FilterSpec::None => None,
                        ref f => Some(f.clone()),
                    };
                }
            }
        }

        // 2. Built-in default filters for common test/lint commands.
        match_builtin_command(normalized).map(|name| FilterSpec::Builtin { name })
    }

    pub fn has_filter_for_command(&self, command: &str) -> bool {
        self.match_filter_for_command(command).is_some()
    }

    /// Filters `raw` output for `command` if a filter matches, otherwise returns raw truncated output.
    pub async fn filter_command_output(
        &self,
        command: &str,
        raw: &ToolOutput,
        max_output_bytes: usize,
        workdir: &Path,
    ) -> FilteredOutput {
        let spec = self
            .match_filter_for_command(command)
            .unwrap_or(FilterSpec::None);
        apply_filter(&spec, command, raw, max_output_bytes, workdir).await
    }

    /// Formats a concise system-prompt section listing available project/global components.
    /// Returns `None` if no components are registered.
    pub fn format_prompt_section(&self) -> Option<String> {
        if self.components.is_empty() {
            return None;
        }
        let mut out = String::from(
            "# Project Components\n\
             Prefer running these via `bash` using `harness run <name>` (output is automatically filtered to concise pass counts or full failure errors):\n",
        );
        for spec in self.components.values() {
            let desc = if spec.description.is_empty() {
                spec.command
                    .as_deref()
                    .unwrap_or("composite component")
                    .to_string()
            } else {
                spec.description.clone()
            };
            let ro = if self.is_read_only_component(&spec.name) {
                " [read-only]"
            } else {
                ""
            };
            out.push_str(&format!("- `{}`{ro}: {desc}\n", spec.name));
        }
        Some(out.trim_end().to_string())
    }
}

/// Parses a single `harness run <component>` command (with no shell chaining or redirection)
/// and returns `<component>` if it is a simple invocation suitable for Plan Mode checking.
pub fn parse_simple_harness_run_component(command: &str) -> Option<&str> {
    let trimmed = command.trim();
    // Reject any shell metacharacters or chaining so Plan Mode cannot be bypassed.
    if trimmed.contains([';', '|', '&', '>', '<', '`', '\n']) || trimmed.contains("$(") {
        return None;
    }
    let normalized = strip_leading_env_vars(trimmed);
    let mut parts = normalized.split_whitespace();
    let bin = parts.next()?;
    if bin != "harness" && !bin.ends_with("/harness") {
        return None;
    }
    if parts.next()? != "run" {
        return None;
    }
    // Skip optional flags before component name (e.g. `--raw`)
    for token in parts {
        if token == "--raw" {
            continue;
        }
        if token.starts_with('-') {
            return None;
        }
        return Some(token);
    }
    None
}

fn is_harness_run_command(normalized: &str) -> bool {
    let mut parts = normalized.split_whitespace();
    let Some(bin) = parts.next() else {
        return false;
    };
    let is_harness = bin == "harness" || bin.ends_with("/harness");
    is_harness && parts.next() == Some("run")
}

fn strip_leading_env_vars(cmd: &str) -> &str {
    let mut remaining = cmd.trim_start();
    while let Some(first) = remaining.split_whitespace().next() {
        if let Some((var, _)) = first.split_once('=') {
            if !var.is_empty()
                && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && (var.as_bytes()[0].is_ascii_alphabetic() || var.as_bytes()[0] == b'_')
            {
                remaining = remaining[first.len()..].trim_start();
                continue;
            }
        }
        break;
    }
    remaining
}

fn command_matches_prefix(normalized: &str, prefix: &str) -> bool {
    let p = prefix.trim();
    if p.is_empty() {
        return false;
    }
    // Check single command or last command in a `&&` chain (e.g. `cd foo && cargo test`).
    let candidate = normalized
        .rsplit("&&")
        .next()
        .map(strip_leading_env_vars)
        .unwrap_or(normalized);
    matches_word_prefix(normalized, p) || matches_word_prefix(candidate, p)
}

fn matches_word_prefix(cmd: &str, prefix: &str) -> bool {
    if !cmd.starts_with(prefix) {
        return false;
    }
    match cmd.as_bytes().get(prefix.len()) {
        None => true,
        Some(b) => b.is_ascii_whitespace(),
    }
}

fn match_builtin_command(normalized: &str) -> Option<BuiltinFilter> {
    // Only auto-filter simple commands or `&&` chains (not arbitrary piped commands where
    // the user/agent explicitly piped into `rg`, `head`, `tail`, etc.).
    if normalized.contains('|') {
        return None;
    }
    let last_cmd = normalized
        .rsplit("&&")
        .next()
        .map(strip_leading_env_vars)
        .unwrap_or(normalized);

    if matches_word_prefix(last_cmd, "cargo test") {
        Some(BuiltinFilter::CargoTest)
    } else if matches_word_prefix(last_cmd, "cargo clippy")
        || matches_word_prefix(last_cmd, "cargo check")
    {
        Some(BuiltinFilter::RustcDiagnostics)
    } else if matches_word_prefix(last_cmd, "pytest")
        || matches_word_prefix(last_cmd, "python -m pytest")
        || matches_word_prefix(last_cmd, "python3 -m pytest")
    {
        Some(BuiltinFilter::Pytest)
    } else if matches_word_prefix(last_cmd, "go test") {
        Some(BuiltinFilter::GoTest)
    } else {
        None
    }
}

fn load_components_file(path: &Path, target: &mut BTreeMap<String, ComponentSpec>) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(parsed) = serde_json::from_str::<ComponentsFile>(&raw) else {
        return;
    };
    for (name, mut spec) in parsed.components {
        spec.name = name.clone();
        target.insert(name, spec);
    }
}

fn discover_bin_scripts(bin_dir: &Path, target: &mut BTreeMap<String, ComponentSpec>) {
    let Ok(entries) = std::fs::read_dir(bin_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if !is_executable(&path) {
            continue;
        }
        // Do not overwrite an explicit entry from components.json.
        if target.contains_key(name) {
            continue;
        }
        let description = read_script_description(&path)
            .unwrap_or_else(|| format!("Run script {}", path.display()));
        target.insert(
            name.to_string(),
            ComponentSpec {
                name: name.to_string(),
                description,
                command: Some(shell_quote(&path.display().to_string())),
                depends: Vec::new(),
                match_prefixes: Vec::new(),
                filter: FilterSpec::None,
                read_only: false,
                timeout_secs: None,
            },
        );
    }
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn read_script_description(path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(path).ok()?;
    for line in content.lines().take(10) {
        let trimmed = line.trim();
        let rest = trimmed
            .strip_prefix("# description:")
            .or_else(|| trimmed.strip_prefix("# Description:"))
            .or_else(|| trimmed.strip_prefix("// description:"))
            .or_else(|| trimmed.strip_prefix("// Description:"));
        if let Some(desc) = rest {
            let clean = desc.trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

pub(crate) fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_' | b':'))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}
