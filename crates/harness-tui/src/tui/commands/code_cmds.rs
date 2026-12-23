//! `/code` slash command: code navigation actions and auto-indexing.

use tokio::sync::mpsc;

use harness_agent::agent::AgentEvent;
use harness_agent::session::TranscriptItem;

use crate::state::{ToastLevel, UiState};

/// Parse `/code` arguments into an action and operands.
pub(crate) fn parse_code_args(rest: &str) -> CodeAction {
    let mut parts = rest.split_whitespace();
    match parts.next() {
        None => CodeAction::Status,
        Some("status") => CodeAction::Status,
        Some("map") => CodeAction::Map(parts.next().map(str::to_string)),
        Some("outline") => CodeAction::Outline(parts.next().unwrap_or("").to_string()),
        Some("show") => CodeAction::Show(parts.next().unwrap_or("").to_string()),
        Some("search") => CodeAction::Search(parts.next().unwrap_or("").to_string()),
        Some("def") => CodeAction::Def(parts.next().unwrap_or("").to_string()),
        Some("refs") => CodeAction::Refs(parts.next().unwrap_or("").to_string()),
        Some("impls") => CodeAction::Impls(parts.next().unwrap_or("").to_string()),
        Some("check") => CodeAction::Check(parts.map(str::to_string).collect()),
        Some("index") => CodeAction::Index(incremental_flag(&mut parts)),
        Some("auto") => match parts.next() {
            Some("on") | Some("true") | Some("1") => CodeAction::Auto(true),
            Some("off") | Some("false") | Some("0") => CodeAction::Auto(false),
            Some(other) => CodeAction::Unknown(format!("auto {other}")),
            None => CodeAction::Unknown("auto".to_string()),
        },
        Some(other) => CodeAction::Unknown(other.to_string()),
    }
}

/// Action selected by `/code <action> [args...]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CodeAction {
    Status,
    Map(Option<String>),
    Outline(String),
    Show(String),
    Search(String),
    Def(String),
    Refs(String),
    Impls(String),
    Check(Vec<String>),
    Index(bool),
    Auto(bool),
    Unknown(String),
}

/// Consume any `--incremental` tokens from the remaining args.
fn incremental_flag(parts: &mut std::str::SplitWhitespace<'_>) -> bool {
    parts.any(|arg| arg == "--incremental")
}

fn code_usage() -> String {
    "Usage: /code status | map [path] | outline <file> | show <file:symbol|file:line> | \
search <query> | def <target> | refs <symbol> | impls <target> | check [files] | \
index | auto [on|off]"
        .to_string()
}

/// Build the `file:selector` target for `/code show`.
fn show_selector(
    target: &str,
) -> Result<(String, harness_agent::code::model::ShowSelector), String> {
    match harness_agent::code::targets::parse_show_target(target) {
        Some((path, harness_agent::code::targets::CodeShowTarget::Line(line))) => {
            Ok((path, harness_agent::code::model::ShowSelector::Line(line)))
        }
        Some((path, harness_agent::code::targets::CodeShowTarget::Symbol(symbol))) => Ok((
            path,
            harness_agent::code::model::ShowSelector::Symbol(symbol),
        )),
        None => Err(format!(
            "invalid show target '{target}': expected file:symbol or file:line"
        )),
    }
}

/// Build the `def` target for `/code def`.
fn def_target(target: &str) -> harness_agent::code::model::DefTarget {
    match harness_agent::code::targets::parse_locate_target(target) {
        Some(harness_agent::code::targets::CodeLocateTarget::Location { path, line, col }) => {
            harness_agent::code::model::DefTarget::Location { path, line, col }
        }
        _ => harness_agent::code::model::DefTarget::Symbol(target.to_string()),
    }
}

/// Run one code intelligence action synchronously against `workdir`.
pub(crate) fn run_code_action(
    workdir: &std::path::Path,
    action: CodeAction,
) -> Result<String, String> {
    use harness_agent::code::format as code_format;
    use harness_agent::code::CodeWorkspace;

    let ws = CodeWorkspace::new(workdir.to_path_buf());
    match action {
        CodeAction::Status => Ok(code_format::format_status(&ws.status())),
        CodeAction::Map(scope) => Ok(code_format::format_repo_map(
            &ws.map(scope.as_deref(), 80)
                .map_err(|err| format!("{err:#}"))?,
        )),
        CodeAction::Outline(file) => {
            if file.is_empty() {
                return Err(code_usage());
            }
            Ok(code_format::format_outline(
                &ws.outline(&file, 200).map_err(|err| format!("{err:#}"))?,
            ))
        }
        CodeAction::Show(target) => {
            if target.is_empty() {
                return Err(code_usage());
            }
            let (path, selector) = show_selector(&target)?;
            Ok(code_format::format_symbol_slice(
                &ws.show(&path, &selector, 120)
                    .map_err(|err| format!("{err:#}"))?,
            ))
        }
        CodeAction::Search(query) => {
            if query.is_empty() {
                return Err(code_usage());
            }
            Ok(code_format::format_search(
                &ws.search(&query, 30).map_err(|err| format!("{err:#}"))?,
            ))
        }
        CodeAction::Def(target) => {
            if target.is_empty() {
                return Err(code_usage());
            }
            let parsed = def_target(&target);
            Ok(code_format::format_def(
                &ws.def(&parsed).map_err(|err| format!("{err:#}"))?,
            ))
        }
        CodeAction::Refs(target) => {
            if target.is_empty() {
                return Err(code_usage());
            }
            Ok(code_format::format_refs(
                &ws.refs(&target, harness_agent::code::model::RefRoleFilter::Read, 50)
                    .map_err(|err| format!("{err:#}"))?,
            ))
        }
        CodeAction::Impls(target) => {
            if target.is_empty() {
                return Err(code_usage());
            }
            Ok(code_format::format_impls(
                &ws.impls(&target, 50).map_err(|err| format!("{err:#}"))?,
            ))
        }
        CodeAction::Check(files) => Ok(code_format::format_syntax_check(
            &ws.check(&files).map_err(|err| format!("{err:#}"))?,
        )),
        CodeAction::Index(_) => Err(
            "`/code index` runs asynchronously; the result arrives when indexing finishes."
                .to_string(),
        ),
        CodeAction::Auto(_) => {
            Err("`/code auto on|off` is handled by the TUI; pass on or off.".to_string())
        }
        CodeAction::Unknown(other) => {
            Err(format!("Unknown /code action '{other}'. {}", code_usage()))
        }
    }
}

/// Spawn a non-blocking background SCIP index run guarded by `app.code_indexing`.
pub(crate) fn spawn_auto_index(app: &mut UiState, event_tx: &mpsc::UnboundedSender<AgentEvent>) {
    if app.code_indexing {
        return;
    }
    let workdir = app.workdir.clone();
    app.code_indexing = true;
    app.push_transcript(TranscriptItem::System(
        "Background SCIP auto-index: indexing workspace…".to_string(),
    ));
    app.scroll_to_bottom();
    let tx = event_tx.clone();
    tokio::spawn(async move {
        let result = run_indexers_summary(
            workdir,
            harness_agent::code::scip::indexer::Strategy::ReindexOnSourceChange,
        )
        .await;
        let _ = tx.send(AgentEvent::CodeIndexFinished { result });
    });
}

/// Policy deciding when background auto-index should run: at startup when
/// opted in and the cache needs rebuilding, and periodically (when
/// `interval_secs > 0`) when sources changed since the last manifest write.
pub(crate) struct AutoIndexPolicy {
    enabled: bool,
    interval: std::time::Duration,
    last_checked: Option<std::time::Instant>,
    fingerprint: Option<String>,
}

impl AutoIndexPolicy {
    /// Build a policy from the flag, prefs, and workspace config.
    pub(crate) fn new(
        flag: bool,
        interval_secs: u64,
        prefs_store: &Option<harness_agent::prefs::PrefsStore>,
        workdir: &std::path::Path,
    ) -> Self {
        let enabled = flag || Self::stored_auto_index(prefs_store, workdir) == Some(true);
        Self {
            enabled,
            interval: std::time::Duration::from_secs(interval_secs),
            last_checked: None,
            fingerprint: None,
        }
    }

    /// Whether a background index run should start now.
    pub(crate) fn needs_run(&mut self, app: &UiState) -> bool {
        if !self.enabled {
            return false;
        }
        if app.code_indexing {
            return false;
        }
        if harness_agent::code::scip::indexer::cache_needs_rebuild(&app.workdir) {
            return true;
        }
        let fingerprint = match manifest_fingerprint(&app.workdir) {
            Some(fingerprint) => fingerprint,
            None => return false,
        };
        let changed = self.fingerprint.as_ref() != Some(&fingerprint);
        self.fingerprint = Some(fingerprint);
        changed
    }

    /// Whether the periodic interval elapsed since the last check.
    pub(crate) fn due(&mut self) -> bool {
        if self.interval.is_zero() {
            return false;
        }
        match self.last_checked {
            Some(at) if at.elapsed() < self.interval => false,
            _ => {
                self.last_checked = Some(std::time::Instant::now());
                true
            }
        }
    }

    fn stored_auto_index(
        prefs_store: &Option<harness_agent::prefs::PrefsStore>,
        workdir: &std::path::Path,
    ) -> Option<bool> {
        let from_prefs = prefs_store
            .as_ref()
            .and_then(|store| store.load().ok())
            .and_then(|prefs| prefs.scip_auto_index);
        match from_prefs {
            Some(value) => Some(value),
            None => harness_agent::code::scip::config::ScipConfig::load(workdir)
                .ok()
                .map(|config| config.auto_index),
        }
    }
}

/// Hash of manifest mtimes and per-indexer source counts; `None` without a manifest.
fn manifest_fingerprint(workdir: &std::path::Path) -> Option<String> {
    let cache_dir = harness_agent::code::scip::config::default_cache_dir(workdir).ok()?;
    let path = harness_agent::code::scip::manifest::manifest_path(&cache_dir);
    let meta = std::fs::metadata(&path).ok()?;
    let mtime = meta.modified().ok()?;
    let manifest = harness_agent::code::scip::manifest::load_manifest(&cache_dir);
    let mut parts = vec![format!(
        "{}",
        mtime
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )];
    let mut names: Vec<&String> = manifest.indexers.keys().collect();
    names.sort();
    for name in names {
        let entry = &manifest.indexers[name];
        parts.push(format!("{}:{}", name, entry.sources.len()));
    }
    Some(parts.join("|"))
}

/// Persist the auto-index preference and confirm via toast.
pub(crate) fn set_auto_index(app: &mut UiState, enabled: bool) {
    if let Some(store) = app.prefs_store.as_ref() {
        let mut prefs = match store.load() {
            Ok(prefs) => prefs,
            Err(err) => {
                app.push_transcript(TranscriptItem::Error(format!(
                    "Failed to read preferences: {err:#}"
                )));
                app.scroll_to_bottom();
                return;
            }
        };
        prefs.scip_auto_index = Some(enabled);
        if let Err(err) = store.save(&prefs) {
            app.push_transcript(TranscriptItem::Error(format!(
                "Failed to save preference: {err:#}"
            )));
            app.scroll_to_bottom();
            return;
        }
    }
    let msg = if enabled {
        "Background auto-index enabled: the TUI indexes the workspace in the background when the cache is missing or stale."
            .to_string()
    } else {
        "Background auto-index disabled.".to_string()
    };
    app.push_transcript(TranscriptItem::System(msg.clone()));
    app.scroll_to_bottom();
    app.show_toast(msg, ToastLevel::Info);
}

/// Run detected and custom indexers, returning a human summary of the report.
async fn run_indexers_summary(
    workdir: std::path::PathBuf,
    strategy: harness_agent::code::scip::indexer::Strategy,
) -> Result<String, String> {
    use harness_agent::code::scip::indexer::{self, IndexRunOptions, DEFAULT_INDEX_TIMEOUT_SECS};
    let report = indexer::run_indexers(
        &workdir,
        IndexRunOptions {
            indexer: None,
            timeout_secs: DEFAULT_INDEX_TIMEOUT_SECS,
            out: None,
            strategy,
        },
    )
    .await
    .map_err(|err| format!("{err:#}"))?;
    let summary = harness_agent::code::format::format_index_run_report(&report);
    if report
        .outcomes
        .iter()
        .all(|o| o.status == indexer::IndexerStatus::SkippedFresh)
    {
        return Ok("SCIP index is fresh; no indexer needed a rerun.".to_string());
    }
    Ok(if report.any_success() {
        format!("SCIP index updated.\n{}", summary.trim_end())
    } else {
        format!("No SCIP index produced.\n{}", summary.trim_end())
    })
}

/// Spawn a background indexer run guarded by `app.code_indexing`.
pub(super) fn spawn_code_index(
    app: &mut UiState,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    strategy: harness_agent::code::scip::indexer::Strategy,
) {
    if app.code_indexing {
        app.push_transcript(TranscriptItem::System(
            "SCIP index already running; wait for it to finish.".to_string(),
        ));
        app.scroll_to_bottom();
        return;
    }
    app.code_indexing = true;
    app.push_transcript(TranscriptItem::System(
        "Indexing workspace in the background…".to_string(),
    ));
    app.scroll_to_bottom();
    let workdir = app.workdir.clone();
    let tx = event_tx.clone();
    tokio::spawn(async move {
        let result = run_indexers_summary(workdir, strategy).await;
        let _ = tx.send(AgentEvent::CodeIndexFinished { result });
    });
}

/// `/code` — run a `harness code` intelligence action against the workspace.
pub(super) async fn code_cmd(
    app: &mut UiState,
    rest: &str,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
) {
    let action = parse_code_args(rest);
    let action = match action {
        CodeAction::Index(incremental) => {
            let strategy = if incremental {
                harness_agent::code::scip::indexer::Strategy::ReindexOnSourceChange
            } else {
                harness_agent::code::scip::indexer::Strategy::FullOnly
            };
            spawn_code_index(app, event_tx, strategy);
            return;
        }
        CodeAction::Auto(enabled) => {
            set_auto_index(app, enabled);
            return;
        }
        other => other,
    };
    let workdir = app.workdir.clone();
    let result = tokio::task::spawn_blocking(move || run_code_action(&workdir, action))
        .await
        .unwrap_or_else(|err| Err(format!("code task failed: {err}")));
    app.push_transcript(match result {
        Ok(text) => TranscriptItem::System(text),
        Err(err) => TranscriptItem::Error(format!("code error: {err}")),
    });
    app.scroll_to_bottom();
}
