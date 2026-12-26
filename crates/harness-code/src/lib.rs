//! Unified code intelligence: Tree-sitter structural queries (always fresh)
//! with optional compiler-accurate SCIP upgrade when an index exists.

#![forbid(unsafe_code)]

pub mod browser;
pub use harness_providers::debug_log;

pub mod corpus;
pub mod crypto;
pub mod dynamic_dispatch;
pub mod explore;
pub mod process;

pub mod files;
pub mod format;
pub mod model;
pub mod scip;
pub mod targets;
pub mod treesitter;

#[cfg(test)]
pub(crate) mod tests;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::Result;

pub use model::{
    CallEdge, CalleesResult, CallersResult, CodeBackend, CodeStatus, CustomIndexerInfo, DefItem,
    DefResult, DefTarget, DetectedIndexerInfo, DynamicDispatchWarning, ExploreEdge,
    ExploreFileGroup, ExploreResult, FileOutline, ImpactEntry, ImpactResult, ImplEntry,
    ImplsResult, LineSpan, ManifestSummary, OutlineItem, Provenance, RefFileGroup, RefOccurrence,
    RefRoleFilter, RefsResult, RepoMap, RepoMapFile, SearchHit, SearchResult, ShowSelector,
    SymbolKind, SymbolSlice, SyntaxCheckResult, SyntaxDiagnostic,
};
pub use scip::{ScipLookup, ScipStatusInfo, ScipWorkspace};

type ScipFingerprint = Vec<(PathBuf, Option<String>, u64, Option<SystemTime>)>;

struct CachedScip {
    fingerprint: ScipFingerprint,
    workspace: Option<ScipWorkspace>,
}

/// Façade over the code intelligence backends for one workspace directory.
pub struct CodeWorkspace {
    workdir: PathBuf,
    backend: CodeBackend,
    explicit_scip_index: Option<PathBuf>,
    scip: Mutex<Option<CachedScip>>,
}

impl CodeWorkspace {
    pub fn new(workdir: impl Into<PathBuf>) -> Self {
        Self::with_options(workdir, CodeBackend::Auto, None)
    }

    pub fn with_options(
        workdir: impl Into<PathBuf>,
        backend: CodeBackend,
        explicit_scip_index: Option<PathBuf>,
    ) -> Self {
        Self {
            workdir: workdir.into(),
            backend,
            explicit_scip_index,
            scip: Mutex::new(None),
        }
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    /// Lazily loaded SCIP workspace, or `None` when no index exists.
    pub fn scip_workspace(&self) -> Result<Option<ScipWorkspace>> {
        self.load_scip()
    }

    fn load_scip(&self) -> Result<Option<ScipWorkspace>> {
        let discovered =
            match scip::discover_index_files(&self.workdir, self.explicit_scip_index.as_deref()) {
                Ok(files) => files,
                Err(_) => return Ok(None),
            };
        let fingerprint: ScipFingerprint = discovered
            .iter()
            .map(|entry| {
                let meta = std::fs::metadata(&entry.path).ok();
                let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                let mtime = meta.and_then(|m| m.modified().ok());
                (entry.path.clone(), entry.root_prefix.clone(), len, mtime)
            })
            .collect();

        {
            let cache = self.scip.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = cache.as_ref() {
                if cached.fingerprint == fingerprint {
                    return Ok(cached.workspace.clone());
                }
            }
        }

        let loaded = if discovered.is_empty() {
            None
        } else {
            ScipWorkspace::load(&self.workdir, &discovered)
                .ok()
                .flatten()
        };

        let mut cache = self.scip.lock().unwrap_or_else(|e| e.into_inner());
        *cache = Some(CachedScip {
            fingerprint,
            workspace: loaded.clone(),
        });
        Ok(loaded)
    }

    /// Resolve the SCIP workspace per backend policy, with actionable errors.
    fn scip_for_query(&self) -> Result<Option<ScipWorkspace>> {
        match self.backend {
            CodeBackend::TreeSitter => Ok(None),
            CodeBackend::Auto => self.load_scip(),
            CodeBackend::Scip => match self.load_scip()? {
                Some(ws) => Ok(Some(ws)),
                None => anyhow::bail!(
                    "no SCIP index found for this workspace; run an indexer (for example \
                     `ts SCIP index`) or drop `--backend scip` to use Tree-sitter syntax queries"
                ),
            },
        }
    }

    /// Outline of one file (1-based line spans). Bundled grammars always use
    /// fresh Tree-sitter output; SCIP covers languages without a grammar.
    pub fn outline(&self, rel_path: &str, limit: usize) -> Result<FileOutline> {
        if treesitter::language_for_path(rel_path).is_some() {
            return treesitter::outline(&self.workdir, rel_path, limit);
        }
        if let Some(scip) = self.scip_for_query()? {
            if let ScipLookup::Found(outline) = scip.outline(rel_path, limit) {
                return Ok(outline);
            }
        }
        treesitter::outline(&self.workdir, rel_path, limit)
    }

    /// Exact AST body slice for a symbol or line.
    pub fn show(
        &self,
        rel_path: &str,
        selector: &ShowSelector,
        max_lines: usize,
    ) -> Result<SymbolSlice> {
        treesitter::show(&self.workdir, rel_path, selector, max_lines)
    }

    /// Syntax check files via Tree-sitter parsing.
    pub fn check(&self, rel_paths: &[String]) -> Result<SyntaxCheckResult> {
        treesitter::check(&self.workdir, rel_paths)
    }

    /// Ranked repo map of the workspace.
    pub fn map(&self, scope: Option<&str>, limit: usize) -> Result<RepoMap> {
        treesitter::map(&self.workdir, scope, limit)
    }

    /// Ranked definition search across the workspace.
    pub fn search(&self, query: &str, limit: usize) -> Result<SearchResult> {
        if let Some(scip) = self.scip_for_query()? {
            let result = scip.search(query, limit);
            if !result.hits.is_empty() {
                return Ok(result);
            }
        }
        treesitter::search(&self.workdir, query, limit)
    }

    /// Definition lookup for a `file:line[:col]` cursor or symbol name.
    pub fn def(&self, target: &DefTarget) -> Result<DefResult> {
        let raw = match target {
            DefTarget::Location { path, line, col } => format!("{path}:{line}:{col}"),
            DefTarget::Symbol(name) => name.clone(),
        };
        if let Some(scip) = self.scip_for_query()? {
            if let ScipLookup::Found(result) = scip.definition(&raw) {
                if !result.matches.is_empty() {
                    return Ok(result);
                }
            }
        }
        treesitter::def(&self.workdir, target)
    }

    /// Cross-file reference lookup for a symbol with a role filter.
    pub fn refs(&self, target: &str, role: RefRoleFilter, limit: usize) -> Result<RefsResult> {
        if let Some(scip) = self.scip_for_query()? {
            if let ScipLookup::Found(result) = scip.references(target, role.to_role_filter(), limit)
            {
                if !result.groups.is_empty() {
                    return Ok(result);
                }
            }
        }
        treesitter::refs(&self.workdir, target, limit)
    }

    /// Bidirectional structural impl/inheritance lookup.
    pub fn impls(&self, target: &str, limit: usize) -> Result<ImplsResult> {
        if let Some(scip) = self.scip_for_query()? {
            if let ScipLookup::Found(result) = scip.implementations(target, limit) {
                if !result.entries.is_empty() {
                    return Ok(result);
                }
            }
        }
        treesitter::impls(&self.workdir, target, limit)
    }

    /// Direct enclosing callers of a symbol across the workspace.
    pub fn callers(&self, target: &str, limit: usize) -> Result<CallersResult> {
        if let Some(scip) = self.scip_for_query()? {
            if let ScipLookup::Found(result) = scip.callers(target, limit) {
                if !result.callers.is_empty() || !result.warnings.is_empty() {
                    return Ok(result);
                }
            }
        }
        treesitter::callers(&self.workdir, target, limit)
    }

    /// Direct workspace symbols called/referenced from inside a target symbol's body.
    pub fn callees(&self, target: &str, limit: usize) -> Result<CalleesResult> {
        if let Some(scip) = self.scip_for_query()? {
            if let ScipLookup::Found(result) = scip.callees(target, limit) {
                if !result.callees.is_empty() || !result.warnings.is_empty() {
                    return Ok(result);
                }
            }
        }
        treesitter::callees(&self.workdir, target, limit)
    }

    /// Transitive blast-radius lookup for a symbol up to `max_depth` caller hops.
    pub fn impact(&self, target: &str, max_depth: usize, limit: usize) -> Result<ImpactResult> {
        if let Some(scip) = self.scip_for_query()? {
            if let ScipLookup::Found(result) = scip.impact(target, max_depth, limit) {
                if !result.affected.is_empty() || !result.warnings.is_empty() {
                    return Ok(result);
                }
            }
        }
        treesitter::impact(&self.workdir, target, max_depth, limit)
    }

    /// One-shot bundled context exploration: call paths plus budget-capped source slices.
    pub fn explore(&self, query: &str, max_lines: usize, depth: usize) -> Result<ExploreResult> {
        explore::explore(self, query, max_lines, depth)
    }

    /// Fast stat-only prompt guidance section, or `None` when no index scope.
    pub fn format_prompt_section(&self) -> Option<String> {
        format_prompt_section(&self.workdir, self.explicit_scip_index.as_deref())
    }

    /// Backend availability status.
    pub fn status(&self) -> CodeStatus {
        let scip = self.load_scip().ok().flatten();
        let (scip_summary, stale_documents) = match &scip {
            Some(ws) => {
                let info = ws.status();
                (Some(info.clone()), info.stale_documents.clone())
            }
            None => (None, Vec::new()),
        };
        let detected_indexers = scip::indexer::detect_indexers(&self.workdir)
            .into_iter()
            .map(|indexer| DetectedIndexerInfo {
                language: indexer.language.to_string(),
                binary: indexer.binary.to_string(),
                available: indexer.available,
                install_hint: indexer.install_hint.to_string(),
            })
            .collect();
        let custom_indexers = scip::indexer::custom_indexers(&self.workdir)
            .into_iter()
            .map(|indexer| CustomIndexerInfo {
                name: indexer.name,
                command: indexer.command,
            })
            .collect();
        let manifest = self.manifest_summary();
        CodeStatus {
            workdir: self.workdir.display().to_string(),
            treesitter_languages: treesitter::bundled_language_names()
                .iter()
                .map(|name| name.to_string())
                .collect(),
            scip: scip_summary,
            stale_documents,
            detected_indexers,
            custom_indexers,
            manifest,
        }
    }

    /// Load the source manifest for the workspace cache dir, if readable.
    fn manifest_summary(&self) -> ManifestSummary {
        let cache_dir = match scip::config::default_cache_dir(&self.workdir) {
            Ok(dir) => dir,
            Err(_) => {
                return ManifestSummary {
                    present: false,
                    indexers: Vec::new(),
                }
            }
        };
        if !scip::manifest::manifest_path(&cache_dir).is_file() {
            return ManifestSummary {
                present: false,
                indexers: Vec::new(),
            };
        }
        let manifest = scip::manifest::load_manifest(&cache_dir);
        ManifestSummary {
            present: true,
            indexers: manifest
                .indexers
                .into_iter()
                .map(|(name, entry)| scip::IndexerManifestSummary {
                    source_count: entry.sources.len(),
                    name,
                })
                .collect(),
        }
    }
}

/// Build the `# Code Navigation` prompt section from fast stat checks only.
/// Never decodes `.scip` payloads or walks repo source files. Returns `None`
/// only when the workspace cannot be inspected at all.
pub fn format_prompt_section(workdir: &Path, explicit_scip: Option<&Path>) -> Option<String> {
    let has_scip = match scip::config::discover_index_files(workdir, explicit_scip) {
        Ok(discovered) => !discovered.is_empty(),
        Err(_) => false,
    };
    let mode_line = if has_scip {
        "Mode: `[scip]` compiler-accurate when indexed; `[syntax-only]` Tree-sitter fallback."
    } else {
        "Mode: `[syntax-only]` Tree-sitter structural queries (no SCIP index)."
    };
    let mut out = format!(
        "# Code Navigation\n\
Use `h.code` in `execute_code` (or `harness code <map|outline|show|search|def|refs|impls|check>`) instead of reading whole files; run `refs` before editing touched symbols.\n\
{mode_line}"
    );
    if !has_scip
        && scip::indexer::detect_indexers(workdir)
            .iter()
            .any(|indexer| indexer.available)
    {
        out.push_str(
            " Run `h.code.index()` or `harness code index` (with `background: true` for large repos) to build `[scip]`.",
        );
    }
    Some(out)
}
