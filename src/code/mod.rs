//! Unified code intelligence: Tree-sitter structural queries (always fresh)
//! with optional compiler-accurate SCIP upgrade when an index exists.

pub mod files;
pub mod format;
pub mod model;
pub mod scip;
pub mod treesitter;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use anyhow::Result;

pub use model::{
    CodeStatus, DefItem, DefResult, DefTarget, FileOutline, ImplEntry, ImplsResult, LineSpan,
    OutlineItem, Provenance, RefFileGroup, RefOccurrence, RefsResult, RepoMap, RepoMapFile,
    SearchHit, SearchResult, ShowSelector, SymbolKind, SymbolSlice, SyntaxCheckResult,
    SyntaxDiagnostic,
};
pub use scip::{ScipLookup, ScipStatusInfo, ScipWorkspace};

/// Façade over the code intelligence backends for one workspace directory.
pub struct CodeWorkspace {
    workdir: PathBuf,
}

impl CodeWorkspace {
    pub fn new(workdir: impl Into<PathBuf>) -> Self {
        Self {
            workdir: workdir.into(),
        }
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }
}

impl CodeWorkspace {
    /// Outline of one file (1-based line spans).
    pub fn outline(&self, rel_path: &str, limit: usize) -> Result<FileOutline> {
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
        treesitter::search(&self.workdir, query, limit)
    }

    /// Definition lookup for a `file:line[:col]` cursor or symbol name.
    pub fn def(&self, target: &DefTarget) -> Result<DefResult> {
        treesitter::def(&self.workdir, target)
    }

    /// Cross-file reference lookup for a symbol.
    pub fn refs(&self, target: &str, limit: usize) -> Result<RefsResult> {
        treesitter::refs(&self.workdir, target, limit)
    }

    /// Bidirectional structural impl/inheritance lookup.
    pub fn impls(&self, target: &str, limit: usize) -> Result<ImplsResult> {
        treesitter::impls(&self.workdir, target, limit)
    }

    /// Backend availability status.
    pub fn status(&self) -> CodeStatus {
        CodeStatus {
            workdir: self.workdir.display().to_string(),
            treesitter_languages: treesitter::bundled_language_names()
                .iter()
                .map(|name| name.to_string())
                .collect(),
            scip_indexed: self.scip_workspace().ok().flatten().is_some(),
        }
    }

    /// Loaded SCIP workspace, or `None` when no index exists for the scope.
    pub fn scip_workspace(&self) -> Result<Option<ScipWorkspace>> {
        scip::load_workspace(&self.workdir, None)
    }
}
