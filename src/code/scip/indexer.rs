//! Pluggable language-agnostic SCIP indexer runner.
//!
//! Detects indexer binaries for common ecosystems, runs them in a sandboxed
//! subprocess, and swaps the produced `.scip` file into the cache dir
//! atomically. Never dirties the project's git working tree.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};

use super::config::default_cache_dir;
use super::model::decode_index;
use crate::tool::MAX_TIMEOUT_SECS;

/// Default indexer timeout in seconds.
pub const DEFAULT_INDEX_TIMEOUT_SECS: u64 = 120;

/// One detected indexer for a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedIndexer {
    /// Language key, e.g. `rust` or `typescript`.
    pub language: &'static str,
    /// Binary name looked up on `PATH`.
    pub binary: &'static str,
    /// Marker file(s) that identify the language.
    pub markers: &'static [&'static str],
    /// Argument template; `{out}` expands to the temporary output path.
    pub args: &'static [&'static str],
    /// Whether the binary is present on `PATH`.
    pub available: bool,
    /// Install hint shown when the binary is missing.
    pub install_hint: &'static str,
}

/// One configured custom indexer from `.harness/scip.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomIndexer {
    /// Display name for reporting and `--indexer` filtering.
    pub name: String,
    /// Command name or absolute path.
    pub command: String,
    /// Argument template; `{out}` and `{workdir}` expand.
    pub args: Vec<String>,
    /// Optional working directory relative to the workspace root.
    pub cwd: Option<String>,
}

/// Built-in detection table.
fn builtin_indexers() -> Vec<DetectedIndexer> {
    vec![
        DetectedIndexer {
            language: "rust",
            binary: "rust-analyzer",
            markers: &["Cargo.toml"],
            args: &["scip", ".", "--output", "{out}"],
            available: false,
            install_hint: "rustup component add rust-analyzer-preview",
        },
        DetectedIndexer {
            language: "typescript",
            binary: "scip-typescript",
            markers: &["tsconfig.json", "package.json"],
            args: &["index", "--output", "{out}"],
            available: false,
            install_hint: "npm install -g scip-typescript",
        },
        DetectedIndexer {
            language: "python",
            binary: "scip-python",
            markers: &["pyproject.toml", "setup.py"],
            args: &["index", ".", "--output-file", "{out}"],
            available: false,
            install_hint: "pip install scip-python",
        },
        DetectedIndexer {
            language: "go",
            binary: "scip-go",
            markers: &["go.mod"],
            args: &["--output", "{out}"],
            available: false,
            install_hint: "go install github.com/sourcegraph/scip-go/cmd/scip-go@latest",
        },
        DetectedIndexer {
            language: "java",
            binary: "scip-java",
            markers: &["pom.xml", "build.gradle", "build.gradle.kts", "build.sbt"],
            args: &["index", "--output", "{out}"],
            available: false,
            install_hint: "see https://sourcegraph.com/github.com/sourcegraph/scip-java",
        },
        DetectedIndexer {
            language: "clang",
            binary: "scip-clang",
            markers: &["compile_commands.json"],
            args: &[
                "--compdb-path=compile_commands.json",
                "--index-output-path={out}",
            ],
            available: false,
            install_hint: "see https://sourcegraph.com/github.com/sourcegraph/scip-clang",
        },
        DetectedIndexer {
            language: "dotnet",
            binary: "scip-dotnet",
            markers: &["*.sln", "*.csproj"],
            args: &["index", "--output", "{out}"],
            available: false,
            install_hint: "dotnet tool install --global scip-dotnet",
        },
    ]
}

fn marker_exists(workdir: &Path, marker: &str) -> bool {
    if marker.ends_with('*') {
        let prefix = marker.trim_end_matches('*');
        return match std::fs::read_dir(workdir) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .any(|name| name.starts_with(prefix) && entry_is_file(workdir, &name)),
            Err(_) => false,
        };
    }
    workdir.join(marker).is_file()
}

fn entry_is_file(workdir: &Path, name: &str) -> bool {
    matches!(std::fs::metadata(workdir.join(name)), Ok(metadata) if metadata.is_file())
}

fn is_executable(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(metadata) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                metadata.is_file()
            }
        }
        Err(_) => false,
    }
}

fn binary_on_path(binary: &str) -> bool {
    match std::env::var_os("PATH") {
        Some(path) => std::env::split_paths(&path).any(|dir| is_executable(&dir.join(binary))),
        None => false,
    }
}

/// Detect indexers for a workspace: built-ins with matching markers plus
/// custom `.harness/scip.json` indexers.
pub fn detect_indexers(workdir: &Path) -> Vec<DetectedIndexer> {
    let mut detected: Vec<DetectedIndexer> = Vec::new();
    for mut indexer in builtin_indexers() {
        if indexer
            .markers
            .iter()
            .any(|marker| marker_exists(workdir, marker))
        {
            indexer.available = binary_on_path(indexer.binary);
            detected.push(indexer);
        }
    }
    detected
}

/// Load custom indexers from `.harness/scip.json`.
pub fn custom_indexers(workdir: &Path) -> Vec<CustomIndexer> {
    let config = match super::config::ScipConfig::load(workdir) {
        Ok(config) => config,
        Err(_) => return Vec::new(),
    };
    config
        .indexers
        .iter()
        .map(|spec| CustomIndexer {
            name: spec.command.clone(),
            command: spec.command.clone(),
            args: spec.args.clone(),
            cwd: spec.cwd.clone(),
        })
        .collect()
}

/// Options for one indexer run.
#[derive(Debug, Clone, Default)]
pub struct IndexRunOptions {
    /// Only run indexers whose language or name matches.
    pub indexer: Option<String>,
    /// Per-indexer timeout in seconds.
    pub timeout_secs: u64,
    /// Explicit output file; defaults to the cache dir.
    pub out: Option<PathBuf>,
}

/// Outcome of one indexer run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerRunOutcome {
    /// Language or custom name.
    pub name: String,
    /// Whether the run succeeded and the output decoded cleanly.
    pub success: bool,
    /// Final `.scip` path when the run succeeded.
    pub output: Option<PathBuf>,
    /// Error or diagnostic message when the run failed.
    pub message: Option<String>,
}

/// Aggregate report of one `run_indexers` invocation.
#[derive(Debug, Clone, Default)]
pub struct IndexRunReport {
    /// One outcome per resolved indexer.
    pub outcomes: Vec<IndexerRunOutcome>,
    /// Indexers whose marker matched but binary is missing.
    pub missing: Vec<DetectedIndexer>,
}

impl IndexRunReport {
    /// True when at least one indexer produced a valid index.
    pub fn any_success(&self) -> bool {
        self.outcomes.iter().any(|outcome| outcome.success)
    }
}

/// Resolve the output path for one indexer run.
fn resolve_output(
    workdir: &Path,
    out: Option<&Path>,
    language: &str,
) -> Result<(PathBuf, PathBuf)> {
    let target = match out {
        Some(path) => path.to_path_buf(),
        None => {
            let dir = default_cache_dir(workdir)?;
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("failed to create cache dir {}", dir.display()))?;
            dir.join(format!("{language}.scip"))
        }
    };
    let parent = match target.parent() {
        Some(parent) => parent.to_path_buf(),
        None => PathBuf::from("."),
    };
    if !parent.as_os_str().is_empty() && !parent.is_dir() {
        std::fs::create_dir_all(&parent)
            .with_context(|| format!("failed to create output dir {}", parent.display()))?;
    }
    let tmp = target.with_extension(format!("tmp.{}.scip", std::process::id()));
    Ok((target, tmp))
}

/// Run the sandboxed indexer command; returns exit code and any output text.
async fn run_indexer_command(
    command: &str,
    args: &[String],
    cwd: &Path,
    timeout_secs: u64,
) -> Result<(Option<i32>, String)> {
    let clamped = timeout_secs.clamp(1, MAX_TIMEOUT_SECS);
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::tool::subprocess::configure_sandboxed_command(&mut cmd);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn indexer `{command}`"))?;
    let wait = tokio::time::timeout(Duration::from_secs(clamped), child.wait()).await;
    let status = match wait {
        Ok(Ok(status)) => status,
        Ok(Err(err)) => {
            crate::tool::subprocess::kill_process_group(&mut child).await;
            return Err(err).context("indexer failed to start or produce output");
        }
        Err(_) => {
            crate::tool::subprocess::kill_process_group(&mut child).await;
            anyhow::bail!(
                "indexer `{command}` timed out after {clamped}s and its process group was killed"
            );
        }
    };
    let mut text = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = tokio::io::AsyncReadExt::read_to_string(&mut stdout, &mut text).await;
    }
    if let Some(mut stderr) = child.stderr.take() {
        let mut err_text = String::new();
        let _ = tokio::io::AsyncReadExt::read_to_string(&mut stderr, &mut err_text).await;
        text.push_str(&err_text);
    }
    Ok((status.code(), text))
}

/// Run one indexer invocation and atomically swap its output into place.
async fn run_one(
    workdir: &Path,
    name: &str,
    command: &str,
    args_template: &[String],
    cwd: Option<&str>,
    opts: &IndexRunOptions,
) -> IndexerRunOutcome {
    let language = name;
    let (target, tmp) = match resolve_output(workdir, opts.out.as_deref(), language) {
        Ok(pair) => pair,
        Err(err) => {
            return IndexerRunOutcome {
                name: name.to_string(),
                success: false,
                output: None,
                message: Some(format!("{err:#}")),
            };
        }
    };
    let args: Vec<String> = args_template
        .iter()
        .map(|arg| {
            arg.replace("{out}", &tmp.to_string_lossy())
                .replace("{workdir}", &workdir.to_string_lossy())
        })
        .collect();
    let run_cwd = match cwd {
        Some(rel) if !rel.is_empty() => workdir.join(rel),
        _ => workdir.to_path_buf(),
    };
    let result = run_indexer_command(command, &args, &run_cwd, opts.timeout_secs).await;
    let (exit_code, _text) = match result {
        Ok(pair) => pair,
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            return IndexerRunOutcome {
                name: name.to_string(),
                success: false,
                output: None,
                message: Some(format!("{err:#}")),
            };
        }
    };
    if exit_code != Some(0) {
        let _ = std::fs::remove_file(&tmp);
        return IndexerRunOutcome {
            name: name.to_string(),
            success: false,
            output: None,
            message: Some(match exit_code {
                Some(code) => format!("indexer `{command}` exited with status {code}"),
                None => format!("indexer `{command}` was terminated by a signal"),
            }),
        };
    }
    let bytes = match std::fs::read(&tmp) {
        Ok(bytes) => bytes,
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            return IndexerRunOutcome {
                name: name.to_string(),
                success: false,
                output: None,
                message: Some(format!("indexer produced no readable output: {err}")),
            };
        }
    };
    if let Err(err) = decode_index(&bytes) {
        let _ = std::fs::remove_file(&tmp);
        return IndexerRunOutcome {
            name: name.to_string(),
            success: false,
            output: None,
            message: Some(format!("indexer output is not a valid SCIP index: {err}")),
        };
    }
    if let Err(err) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return IndexerRunOutcome {
            name: name.to_string(),
            success: false,
            output: None,
            message: Some(format!("failed to move index into place: {err}")),
        };
    }
    IndexerRunOutcome {
        name: name.to_string(),
        success: true,
        output: Some(target),
        message: None,
    }
}

/// Run detected and custom indexers, writing valid SCIP indexes atomically.
pub async fn run_indexers(workdir: &Path, opts: IndexRunOptions) -> Result<IndexRunReport> {
    let detected = detect_indexers(workdir);
    let custom = custom_indexers(workdir);
    let mut report = IndexRunReport::default();

    let filter = opts.indexer.as_deref();
    for indexer in &detected {
        let matches = match filter {
            Some(filter) => filter == indexer.language || filter == indexer.binary,
            None => true,
        };
        if !matches {
            continue;
        }
        if !indexer.available {
            report.missing.push(indexer.clone());
            continue;
        }
        let args: Vec<String> = indexer.args.iter().map(|arg| (*arg).to_string()).collect();
        let outcome = run_one(
            workdir,
            indexer.language,
            indexer.binary,
            &args,
            None,
            &opts,
        )
        .await;
        report.outcomes.push(outcome);
    }

    for custom in &custom {
        let matches = match filter {
            Some(filter) => filter == custom.name,
            None => true,
        };
        if !matches {
            continue;
        }
        let mut args = custom.args.clone();
        if !args.iter().any(|arg| arg.contains("{out}")) {
            args.push("{out}".to_string());
        }
        let outcome = run_one(
            workdir,
            &custom.name,
            &custom.command,
            &args,
            custom.cwd.as_deref(),
            &opts,
        )
        .await;
        report.outcomes.push(outcome);
    }

    Ok(report)
}
