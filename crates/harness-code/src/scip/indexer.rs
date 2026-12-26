//! Pluggable language-agnostic SCIP indexer runner.
//!
//! Detects indexer binaries for common ecosystems, runs them in a sandboxed
//! subprocess, and swaps the produced `.scip` file into the cache dir
//! atomically. Never dirties the project's git working tree.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};

use super::config::default_cache_dir;
use super::manifest::{
    build_indexer_manifest, freshness_of, load_manifest, merge_and_write_manifest, IndexerManifest,
    Manifest,
};
use super::model::decode_index;
use crate::process::MAX_TIMEOUT_SECS;

static INDEXER_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
const MAX_INDEXER_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const PIPE_DRAIN_GRACE_MS: u64 = 250;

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
    if let Some(suffix) = marker.strip_prefix('*') {
        return match std::fs::read_dir(workdir) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .any(|name| name.ends_with(suffix) && entry_is_file(workdir, &name)),
            Err(_) => false,
        };
    }
    if let Some(prefix) = marker.strip_suffix('*') {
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

/// How an incremental index run treats indexers with unchanged sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub enum Strategy {
    /// Run every resolved indexer, ignoring the manifest.
    #[default]
    FullOnly,
    /// Skip indexers whose manifest sources match the current workspace.
    ReindexOnSourceChange,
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
    /// Index execution strategy; `ReindexOnSourceChange` skips fresh indexers.
    pub strategy: Strategy,
}

/// Outcome status of one indexer invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum IndexerStatus {
    /// The indexer ran and produced a valid index.
    Indexed,
    /// The indexer was skipped because its sources are unchanged.
    SkippedFresh,
    /// The indexer failed.
    Failed,
}

/// Outcome of one indexer run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerRunOutcome {
    /// Language or custom name.
    pub name: String,
    /// Whether the run succeeded and the output decoded cleanly.
    pub success: bool,
    /// Typed status of this invocation.
    pub status: IndexerStatus,
    /// Final `.scip` path when the run succeeded.
    pub output: Option<PathBuf>,
    /// Error or diagnostic message when the run failed.
    pub message: Option<String>,
    /// File with the indexer's full stdout/stderr when the run failed.
    pub error_log: Option<PathBuf>,
}

/// Aggregate report of one `run_indexers` invocation.
#[derive(Debug, Clone, Default)]
pub struct IndexRunReport {
    /// One outcome per resolved indexer.
    pub outcomes: Vec<IndexerRunOutcome>,
    /// Whether this run refreshed the source manifest.
    pub manifest_updated: bool,
    /// Indexers whose marker matched but binary is missing.
    pub missing: Vec<DetectedIndexer>,
}

impl IndexRunReport {
    /// True when at least one indexer produced a valid index.
    pub fn any_success(&self) -> bool {
        self.outcomes.iter().any(|outcome| outcome.success)
    }
}

fn safe_output_stem(language: &str) -> String {
    let is_simple = !language.is_empty()
        && !language.contains('/')
        && !language.contains('\\')
        && !language.contains("..")
        && language
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if is_simple {
        return language.to_string();
    }
    let stem = Path::new(language)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("custom");
    let sanitized: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let prefix = if sanitized.is_empty() {
        "custom"
    } else {
        sanitized.as_str()
    };
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in language.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{prefix}-{hash:016x}")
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
            let stem = safe_output_stem(language);
            dir.join(format!("{stem}.scip"))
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
    let seq = INDEXER_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("index.scip");
    let tmp = parent.join(format!("{file_name}.tmp.{}.{}", std::process::id(), seq));
    Ok((target, tmp))
}

struct AbortTaskOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

impl<T> AbortTaskOnDrop<T> {
    fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self(Some(handle))
    }

    async fn join_with_grace(mut self, grace: Duration) -> Option<T> {
        let handle = self.0.as_mut()?;
        match tokio::time::timeout(grace, handle).await {
            Ok(Ok(val)) => {
                self.0 = None;
                Some(val)
            }
            Ok(Err(_)) => {
                self.0 = None;
                None
            }
            Err(_) => {
                if let Some(h) = self.0.take() {
                    h.abort();
                }
                None
            }
        }
    }
}

impl<T> Drop for AbortTaskOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

async fn drain_async_pipe_bounded<R>(mut pipe: R, max_bytes: usize) -> String
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match tokio::io::AsyncReadExt::read(&mut pipe, &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let keep = n.min(max_bytes - out.len());
                    out.extend_from_slice(&buf[..keep]);
                }
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Run the sandboxed indexer command; returns exit code and any output text.
///
/// Drains stdout and stderr concurrently so chatty indexers never block on
/// full OS pipe buffers, and tears down the entire process group if the
/// command times out or the future is cancelled.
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
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::process::configure_sandboxed_command(&mut cmd);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn indexer `{command}`"))?;
    let mut pg_guard = crate::process::ProcessGroupKillGuard::new(child.id());

    let stdout_task = child.stdout.take().map(|stdout| {
        AbortTaskOnDrop::new(tokio::spawn(drain_async_pipe_bounded(
            stdout,
            MAX_INDEXER_OUTPUT_BYTES,
        )))
    });
    let stderr_task = child.stderr.take().map(|stderr| {
        AbortTaskOnDrop::new(tokio::spawn(drain_async_pipe_bounded(
            stderr,
            MAX_INDEXER_OUTPUT_BYTES,
        )))
    });

    let wait = tokio::time::timeout(Duration::from_secs(clamped), child.wait()).await;
    let status = match wait {
        Ok(Ok(status)) => {
            pg_guard.disarm();
            status
        }
        Ok(Err(err)) => {
            crate::process::kill_process_group(&mut child).await;
            pg_guard.disarm();
            return Err(err).context("indexer failed to start or produce output");
        }
        Err(_) => {
            crate::process::kill_process_group(&mut child).await;
            pg_guard.disarm();
            anyhow::bail!(
                "indexer `{command}` timed out after {clamped}s and its process group was killed"
            );
        }
    };
    let grace = Duration::from_millis(PIPE_DRAIN_GRACE_MS);
    let mut text = String::new();
    if let Some(task) = stdout_task {
        if let Some(out) = task.join_with_grace(grace).await {
            text.push_str(&out);
        }
    }
    if let Some(task) = stderr_task {
        if let Some(err_text) = task.join_with_grace(grace).await {
            text.push_str(&err_text);
        }
    }
    Ok((status.code(), text))
}

/// Snapshot the workspace source manifest for one indexer BEFORE it runs.
/// Only cache-dir outputs update the manifest; explicit `--out` runs leave
/// the previous state untouched so freshness is not falsely claimed.
fn snapshot_pre_run_manifest(
    workdir: &Path,
    target: &Path,
    cache_dir: Option<&Path>,
    previous: Option<&IndexerManifest>,
) -> Option<IndexerManifest> {
    let cache_dir = cache_dir?;
    let index_rel = rel_to_cache_dir(target, cache_dir)?;
    let extra_skips = match super::config::ScipConfig::load(workdir) {
        Ok(config) => config.skip_dirs,
        Err(_) => Vec::new(),
    };
    Some(build_indexer_manifest(
        workdir,
        Some(&index_rel),
        &extra_skips,
        previous,
    ))
}

/// Cache-dir-relative path of `target`, when it lives inside `cache_dir`.
fn rel_to_cache_dir(target: &Path, cache_dir: &Path) -> Option<String> {
    let rel = target.strip_prefix(cache_dir).ok()?;
    let text = rel.to_string_lossy().replace('\\', "/");
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Write the indexer's full combined output next to `target` as `<target>.error.log`.
/// Diagnostics must never mask the indexer error, so failures are ignored.
fn save_error_log(target: &Path, text: &str) -> Option<PathBuf> {
    let path = target.with_extension(format!(
        "{}.error.log",
        target
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("scip")
    ));
    std::fs::write(&path, text).ok()?;
    Some(path)
}

/// One indexer invocation and the manifest bookkeeping it requires.
struct RunContext<'a> {
    workdir: &'a Path,
    opts: &'a IndexRunOptions,
    cache_dir: Option<&'a Path>,
    manifest: &'a mut Manifest,
    updated_indexers: &'a mut Vec<(String, IndexerManifest)>,
}

async fn run_one(
    name: &str,
    command: &str,
    args_template: &[String],
    cwd: Option<&str>,
    ctx: &mut RunContext<'_>,
) -> IndexerRunOutcome {
    let language = name;
    let (target, tmp) = match resolve_output(ctx.workdir, ctx.opts.out.as_deref(), language) {
        Ok(pair) => pair,
        Err(err) => {
            return IndexerRunOutcome {
                name: name.to_string(),
                success: false,
                status: IndexerStatus::Failed,
                output: None,
                message: Some(format!("{err:#}")),
                error_log: None,
            };
        }
    };
    let pre_run_manifest = snapshot_pre_run_manifest(
        ctx.workdir,
        &target,
        ctx.cache_dir,
        ctx.manifest.indexers.get(name),
    );
    let args: Vec<String> = args_template
        .iter()
        .map(|arg| {
            arg.replace("{out}", &tmp.to_string_lossy())
                .replace("{workdir}", &ctx.workdir.to_string_lossy())
        })
        .collect();
    let run_cwd = match cwd {
        Some(rel) if !rel.is_empty() => ctx.workdir.join(rel),
        _ => ctx.workdir.to_path_buf(),
    };
    let result = run_indexer_command(command, &args, &run_cwd, ctx.opts.timeout_secs).await;
    let (exit_code, text) = match result {
        Ok(pair) => pair,
        Err(err) => {
            let error_log = save_error_log(&target, &format!("{err:#}"));
            let _ = std::fs::remove_file(&tmp);
            return IndexerRunOutcome {
                name: name.to_string(),
                success: false,
                status: IndexerStatus::Failed,
                output: None,
                message: Some(format!("{err:#}")),
                error_log,
            };
        }
    };
    if exit_code != Some(0) {
        let error_log = save_error_log(&target, &text);
        let _ = std::fs::remove_file(&tmp);
        return IndexerRunOutcome {
            name: name.to_string(),
            success: false,
            status: IndexerStatus::Failed,
            output: None,
            message: Some(match exit_code {
                Some(code) => format!("indexer `{command}` exited with status {code}"),
                None => format!("indexer `{command}` was terminated by a signal"),
            }),
            error_log,
        };
    }
    let bytes = match std::fs::read(&tmp) {
        Ok(bytes) => bytes,
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            return IndexerRunOutcome {
                name: name.to_string(),
                success: false,
                status: IndexerStatus::Failed,
                output: None,
                message: Some(format!(
                    "indexer produced no readable output at {}: {err}",
                    tmp.display()
                )),
                error_log: None,
            };
        }
    };
    if let Err(err) = decode_index(&bytes) {
        let _ = std::fs::remove_file(&tmp);
        return IndexerRunOutcome {
            name: name.to_string(),
            success: false,
            status: IndexerStatus::Failed,
            output: None,
            message: Some(format!("indexer output is not a valid SCIP index: {err}")),
            error_log: None,
        };
    }
    if let Err(err) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return IndexerRunOutcome {
            name: name.to_string(),
            success: false,
            status: IndexerStatus::Failed,
            output: None,
            message: Some(format!("failed to move index into place: {err}")),
            error_log: None,
        };
    }
    let _ = std::fs::remove_file(target.with_extension(format!(
        "{}.error.log",
        target.extension().and_then(|ext| ext.to_str()).unwrap_or("scip")
    )));
    if let Some(entry) = pre_run_manifest {
        ctx.manifest
            .indexers
            .insert(name.to_string(), entry.clone());
        ctx.updated_indexers.push((name.to_string(), entry));
    }
    IndexerRunOutcome {
        name: name.to_string(),
        success: true,
        status: IndexerStatus::Indexed,
        output: Some(target),
        message: None,
        error_log: None,
    }
}

/// Whether an incremental run may skip this indexer because its sources
/// are unchanged: a recorded manifest entry exists, its guarded index file
/// exists, and a fresh workspace walk reports no changes.
fn may_skip(ctx: &RunContext<'_>, name: &str) -> bool {
    if ctx.opts.strategy != Strategy::ReindexOnSourceChange {
        return false;
    }
    let manifest = match ctx.manifest.indexers.get(name) {
        Some(entry) => entry,
        None => return false,
    };
    let index_rel = match manifest.index.as_deref() {
        Some(rel) => rel,
        None => return false,
    };
    let Some(cache_dir) = ctx.cache_dir else {
        return false;
    };
    if !cache_dir.join(index_rel).is_file() {
        return false;
    }
    let extra_skips = match super::config::ScipConfig::load(ctx.workdir) {
        Ok(config) => config.skip_dirs,
        Err(_) => Vec::new(),
    };
    let current =
        build_indexer_manifest(ctx.workdir, Some(index_rel), &extra_skips, Some(manifest));
    freshness_of(manifest, &current).is_fresh()
}

fn skipped_fresh(name: &str) -> IndexerRunOutcome {
    IndexerRunOutcome {
        name: name.to_string(),
        success: false,
        status: IndexerStatus::SkippedFresh,
        output: None,
        message: None,
        error_log: None,
    }
}

/// Run detected and custom indexers, writing valid SCIP indexes atomically.
pub async fn run_indexers(workdir: &Path, opts: IndexRunOptions) -> Result<IndexRunReport> {
    let detected = detect_indexers(workdir);
    let custom = custom_indexers(workdir);
    let mut report = IndexRunReport::default();

    let cache_dir = default_cache_dir(workdir).ok();
    let mut manifest = match &cache_dir {
        Some(dir) => load_manifest(dir),
        None => Manifest::new(),
    };
    let mut updated_indexers: Vec<(String, IndexerManifest)> = Vec::new();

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
        let mut ctx = RunContext {
            workdir,
            opts: &opts,
            cache_dir: cache_dir.as_deref(),
            manifest: &mut manifest,
            updated_indexers: &mut updated_indexers,
        };
        if may_skip(&ctx, indexer.language) {
            report.outcomes.push(skipped_fresh(indexer.language));
            continue;
        }
        let args: Vec<String> = indexer.args.iter().map(|arg| (*arg).to_string()).collect();
        let outcome = run_one(indexer.language, indexer.binary, &args, None, &mut ctx).await;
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
        let mut ctx = RunContext {
            workdir,
            opts: &opts,
            cache_dir: cache_dir.as_deref(),
            manifest: &mut manifest,
            updated_indexers: &mut updated_indexers,
        };
        if may_skip(&ctx, &custom.name) {
            report.outcomes.push(skipped_fresh(&custom.name));
            continue;
        }
        let mut args = custom.args.clone();
        if !args.iter().any(|arg| arg.contains("{out}")) {
            args.push("{out}".to_string());
        }
        let outcome = run_one(
            &custom.name,
            &custom.command,
            &args,
            custom.cwd.as_deref(),
            &mut ctx,
        )
        .await;
        report.outcomes.push(outcome);
    }

    if !updated_indexers.is_empty() {
        if let Some(dir) = cache_dir {
            report.manifest_updated = tokio::task::spawn_blocking(move || {
                merge_and_write_manifest(&dir, &updated_indexers)
            })
            .await
            .unwrap_or(false);
        }
    }

    Ok(report)
}

/// One loaded cache index: language, file path, and last-write time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheIndexInfo {
    /// Language key or custom indexer name.
    pub language: String,
    /// Path of the `.scip` cache file.
    pub path: std::path::PathBuf,
    /// Last-write time of the cache file.
    pub mtime: std::time::SystemTime,
}

/// List cached SCIP indexes for a workspace, newest last-write first.
pub fn list_cache_indexes(workdir: &Path) -> Vec<CacheIndexInfo> {
    let mut infos = Vec::new();
    let dir = match default_cache_dir(workdir) {
        Ok(dir) => dir,
        Err(_) => return infos,
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return infos,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "scip") {
            continue;
        }
        let mtime = match entry.metadata().and_then(|m| m.modified()) {
            Ok(mtime) => mtime,
            Err(_) => continue,
        };
        let language = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_else(|| "unknown".to_string());
        infos.push(CacheIndexInfo {
            language,
            path,
            mtime,
        });
    }
    infos.sort_by_key(|a| std::cmp::Reverse(a.mtime));
    infos
}

/// Whether the cache needs a background rebuild: missing, stale vs the
/// workspace sources, or older than the git `HEAD` commit time.
pub fn cache_needs_rebuild(workdir: &Path) -> bool {
    let indexes = list_cache_indexes(workdir);
    if indexes.is_empty() {
        return true;
    }
    let newest = indexes[0].mtime;
    if sources_newer_than(workdir) {
        return true;
    }
    match head_commit_time(workdir) {
        Some(head) => head > newest,
        None => false,
    }
}

/// Whether any indexed document's source file is newer than its index file.
fn sources_newer_than(workdir: &Path) -> bool {
    let ws = crate::CodeWorkspace::new(workdir.to_path_buf());
    match ws.scip_workspace() {
        Ok(Some(ws)) => !ws.status().stale_documents.is_empty(),
        _ => false,
    }
}

/// Commit time of the current `HEAD`, parsed from loose git objects.
fn head_commit_time(workdir: &Path) -> Option<std::time::SystemTime> {
    let head = std::fs::read_to_string(workdir.join(".git/HEAD")).ok()?;
    let head = head.trim();
    let sha = match head.strip_prefix("ref: ") {
        Some(reference) => std::fs::read_to_string(workdir.join(".git").join(reference.trim()))
            .ok()?
            .trim()
            .to_string(),
        None => head.to_string(),
    };
    if sha.len() < 8 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let commit_path = workdir.join(".git/objects").join(&sha[..2]).join(&sha[2..]);
    let raw = match std::fs::read(&commit_path) {
        Ok(raw) => raw,
        Err(_) => return None,
    };
    let separator = raw.windows(2).position(|w| w == [0x20, 0x00])?;
    let body = &raw[separator + 2..];
    let mut lines = body.split(|byte| *byte == b'\n');
    let header = lines.next()?;
    let mut timestamp = None;
    for line in header.split(|byte| *byte == b' ') {
        let field = match std::str::from_utf8(line) {
            Ok(field) => field,
            Err(_) => continue,
        };
        if let Some(unix) = field.strip_prefix("committer ") {
            let seconds: String = unix.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(seconds) = seconds.parse::<i64>() {
                timestamp = Some(seconds);
            }
        }
    }
    let timestamp = timestamp?;
    let secs = match u64::try_from(timestamp) {
        Ok(secs) => secs,
        Err(_) => return None,
    };
    std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(secs))
}
