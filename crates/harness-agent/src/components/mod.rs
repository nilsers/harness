pub mod filters;
pub mod runner;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::tool::ToolOutput;

pub use filters::{apply_filter, BuiltinFilter, FilterSpec, FilteredOutput};

pub const FILTER_RAW_CAPTURE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentSpec {
    #[serde(skip)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub depends: Vec<String>,
    #[serde(default)]
    pub match_prefixes: Vec<String>,
    #[serde(default)]
    pub filter: FilterSpec,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ComponentsFile {
    #[serde(default)]
    components: BTreeMap<String, ComponentSpec>,
}

#[derive(Debug, Clone, Default)]
pub struct ComponentRegistry {
    components: BTreeMap<String, ComponentSpec>,
    extra_path_dirs: Vec<PathBuf>,
}

impl ComponentRegistry {
    pub fn load(workdir: &Path) -> Self {
        let global_dir = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".harness"));
        let project_dir = workdir.join(".harness");
        Self::load_from_paths(global_dir.as_deref(), Some(&project_dir))
    }

    pub fn load_from_paths(global_dir: Option<&Path>, project_dir: Option<&Path>) -> Self {
        let mut components = BTreeMap::new();
        let mut extra_path_dirs = Vec::new();

        if let Some(dir) = global_dir {
            load_components_file(&dir.join("components.json"), &mut components);
            let bin_dir = dir.join("bin");
            if bin_dir.is_dir() {
                discover_bin_scripts(&bin_dir, &mut components);
                extra_path_dirs.push(bin_dir);
            }
        }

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

    pub fn extra_path_dirs(&self) -> &[PathBuf] {
        &self.extra_path_dirs
    }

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

    pub fn match_filter_for_command(&self, command: &str) -> Option<FilterSpec> {
        let trimmed = command.trim();
        if trimmed.is_empty() || trimmed.contains("HARNESS_RAW=1") {
            return None;
        }

        let normalized = strip_leading_env_vars(trimmed);

        if is_harness_run_command(normalized) {
            return None;
        }

        for spec in self.components.values() {
            for prefix in &spec.match_prefixes {
                if command_matches_prefix(normalized, prefix) {
                    let builtin = match &spec.filter {
                        FilterSpec::None => match_builtin_command(normalized),
                        f => return Some(f.clone()),
                    };
                    return builtin.map(|name| FilterSpec::Builtin { name });
                }
            }
        }

        match_builtin_command(normalized).map(|name| FilterSpec::Builtin { name })
    }

    pub fn has_filter_for_command(&self, command: &str) -> bool {
        self.match_filter_for_command(command).is_some()
    }

    pub fn timeout_for_command(&self, command: &str, default_timeout: u64) -> Option<u64> {
        if let Some(name) = parse_simple_harness_run_component(command) {
            return self.timeout_for_component(name, default_timeout);
        }

        let trimmed = command.trim();
        if trimmed.is_empty() {
            return None;
        }
        let normalized = strip_leading_env_vars(trimmed);
        if is_harness_run_command(normalized) {
            return None;
        }

        self.components
            .values()
            .filter(|spec| {
                spec.match_prefixes
                    .iter()
                    .any(|prefix| command_matches_prefix(normalized, prefix))
            })
            .filter_map(|spec| spec.timeout_secs)
            .max()
    }

    fn timeout_for_component(&self, name: &str, default_timeout: u64) -> Option<u64> {
        let mut visiting = HashSet::new();
        self.timeout_for_component_recursive(name, default_timeout, &mut visiting)
    }

    fn timeout_for_component_recursive<'a>(
        &'a self,
        name: &'a str,
        default_timeout: u64,
        visiting: &mut HashSet<&'a str>,
    ) -> Option<u64> {
        if !visiting.insert(name) {
            return None;
        }
        let spec = self.components.get(name)?;
        let mut total = 0u64;
        let mut has_step = false;
        for dep in &spec.depends {
            if let Some(dep_timeout) =
                self.timeout_for_component_recursive(dep, default_timeout, visiting)
            {
                total = total.saturating_add(dep_timeout);
                has_step = true;
            }
        }
        if spec.command.is_some() {
            total = total.saturating_add(spec.timeout_secs.unwrap_or(default_timeout));
            has_step = true;
        } else if !has_step {
            if let Some(explicit) = spec.timeout_secs {
                total = explicit;
                has_step = true;
            }
        }
        visiting.remove(name);
        has_step.then_some(total)
    }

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

pub fn parse_simple_harness_run_component(command: &str) -> Option<&str> {
    let trimmed = command.trim();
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
    if normalized.contains('|') || normalized.contains(';') || normalized.contains('\n') {
        return None;
    }

    let last_cmd = if normalized.contains("&&") {
        let mut parts = normalized.split("&&").map(str::trim).peekable();
        let mut last = "";
        while let Some(part) = parts.next() {
            if parts.peek().is_some() {
                let cleaned = strip_leading_env_vars(part);
                if !matches_word_prefix(cleaned, "cd") {
                    return None;
                }
            } else {
                last = strip_leading_env_vars(part);
            }
        }
        last
    } else {
        normalized
    };

    if matches_word_prefix(last_cmd, "cargo test") {
        if has_any_token(last_cmd, &["--nocapture", "--show-output"]) {
            return None;
        }
        Some(BuiltinFilter::CargoTest)
    } else if matches_word_prefix(last_cmd, "cargo clippy")
        || matches_word_prefix(last_cmd, "cargo check")
    {
        Some(BuiltinFilter::RustcDiagnostics)
    } else if matches_word_prefix(last_cmd, "pytest")
        || matches_word_prefix(last_cmd, "python -m pytest")
        || matches_word_prefix(last_cmd, "python3 -m pytest")
    {
        if has_pytest_nocapture_flag(last_cmd) {
            return None;
        }
        Some(BuiltinFilter::Pytest)
    } else if matches_word_prefix(last_cmd, "go test") {
        if has_any_token(last_cmd, &["-v"]) {
            return None;
        }
        Some(BuiltinFilter::GoTest)
    } else if is_summary_only_runner(last_cmd) {
        Some(BuiltinFilter::SummaryOnly)
    } else {
        None
    }
}

fn is_summary_only_runner(last_cmd: &str) -> bool {
    const BARE_RUNNERS: &[&str] = &[
        "cargo nextest run",
        "npm test",
        "npm run test",
        "yarn test",
        "pnpm test",
        "bun test",
        "vitest",
        "jest",
        "mvn test",
        "gradle test",
        "rspec",
    ];
    if BARE_RUNNERS
        .iter()
        .any(|p| matches_word_prefix(last_cmd, p))
    {
        return true;
    }
    const NPX_RUNNERS: &[&str] = &["vitest", "jest", "rspec"];
    if let Some(rest) = last_cmd.strip_prefix("npx ") {
        let rest = strip_leading_env_vars(rest.trim_start());
        return NPX_RUNNERS.iter().any(|p| matches_word_prefix(rest, p));
    }
    false
}

fn has_any_token(cmd: &str, targets: &[&str]) -> bool {
    cmd.split_whitespace().any(|tok| targets.contains(&tok))
}

fn has_pytest_nocapture_flag(cmd: &str) -> bool {
    cmd.split_whitespace().any(|tok| {
        tok == "-s"
            || tok == "--capture=no"
            || tok == "--capture=tee-sys"
            || (tok.starts_with('-')
                && !tok.starts_with("--")
                && !tok.contains('=')
                && tok[1..].chars().all(|c| c.is_ascii_alphabetic())
                && tok[1..].contains('s'))
    })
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
    use std::io::{BufRead, BufReader};
    let file = std::fs::File::open(path).ok()?;
    let reader = BufReader::new(file);
    for line in reader.lines().take(10) {
        let Ok(line) = line else {
            break;
        };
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
