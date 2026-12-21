//! Backend-agnostic code intelligence DTOs shared by Tree-sitter and SCIP.

use serde::Serialize;

use super::scip::{IndexerManifestSummary, ScipStatusInfo};

/// Where a result came from. Tree-sitter results are syntactic approximations;
/// SCIP results are compiler-accurate and may be stale when sources changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Provenance {
    /// Structural syntax-level match from Tree-sitter (not compiler-verified).
    SyntaxOnly,
    /// Compiler-accurate match from a SCIP index.
    Scip,
    /// Compiler-accurate but source files changed since the index was built.
    ScipStale,
}

impl Provenance {
    pub fn label(self) -> &'static str {
        match self {
            Self::SyntaxOnly => "syntax-only",
            Self::Scip => "scip",
            Self::ScipStale => "scip, stale",
        }
    }
}

/// Selected code intelligence backend.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Deserialize, serde::Serialize,
)]
#[serde(rename_all = "lowercase")]
pub enum CodeBackend {
    /// SCIP when indexed, Tree-sitter otherwise.
    #[default]
    Auto,
    /// Require SCIP; fail with an actionable error when unindexed.
    Scip,
    /// Tree-sitter only; never consult a SCIP index.
    TreeSitter,
}

/// Role filter for reference queries.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Deserialize, serde::Serialize,
)]
#[serde(rename_all = "lowercase")]
pub enum RefRoleFilter {
    /// Definitions only.
    Def,
    /// All occurrences (default).
    #[default]
    Read,
    /// Write accesses only.
    Write,
    /// Import occurrences only.
    Import,
}

impl RefRoleFilter {
    /// Map to the SCIP role filter used by the query engine.
    pub fn to_role_filter(self) -> crate::code::scip::RoleFilter {
        match self {
            Self::Def => crate::code::scip::RoleFilter::Definition,
            Self::Read => crate::code::scip::RoleFilter::All,
            Self::Write => crate::code::scip::RoleFilter::Write,
            Self::Import => crate::code::scip::RoleFilter::Import,
        }
    }
}

/// Kind of a structural symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SymbolKind {
    Function,
    Method,
    Struct,
    Class,
    Enum,
    Interface,
    Trait,
    Impl,
    Module,
    Constant,
    Variable,
    Macro,
    Other,
}

/// 1-based inclusive line span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LineSpan {
    pub start_line: usize,
    pub end_line: usize,
}

/// A definition extracted from a source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlineItem {
    pub kind: SymbolKind,
    pub name: String,
    /// Qualified display name when known (e.g. `Foo::bar`).
    pub qualified_name: Option<String>,
    pub span: LineSpan,
    /// Source line of the definition signature (truncated for display).
    pub signature: String,
}

/// Outline of one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileOutline {
    pub path: String,
    pub items: Vec<OutlineItem>,
    /// Number of definitions beyond the returned limit.
    pub truncated_count: usize,
    /// Source changed since the SCIP index was built.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

/// How a `show` target selects a symbol or line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShowSelector {
    Line(usize),
    Symbol(String),
}

/// Exact AST body slice for a symbol or line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SymbolSlice {
    pub path: String,
    pub kind: SymbolKind,
    pub name: String,
    pub qualified_name: Option<String>,
    pub span: LineSpan,
    /// Numbered source lines of the slice.
    pub text: String,
    /// Lines omitted after `max_lines` truncation.
    pub truncated_lines: usize,
}

/// A syntax diagnostic from Tree-sitter parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyntaxDiagnostic {
    pub path: String,
    pub line: usize,
    pub column: usize,
    /// `ERROR` or `MISSING`.
    pub kind: String,
    /// Node kind that failed to parse.
    pub node_kind: String,
    /// Source excerpt of the offending line.
    pub excerpt: String,
}

/// Syntax check result for one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileSyntaxCheck {
    pub path: String,
    pub diagnostics: Vec<SyntaxDiagnostic>,
}

/// Syntax check result across files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyntaxCheckResult {
    pub files: Vec<FileSyntaxCheck>,
    pub total_errors: usize,
}

/// Snapshot of available backends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodeStatus {
    pub workdir: String,
    pub treesitter_languages: Vec<String>,
    /// Index summary, or `None` when no SCIP index exists.
    pub scip: Option<ScipStatusInfo>,
    /// Documents whose source changed since their index was built.
    pub stale_documents: Vec<String>,
    /// Built-in indexers whose marker files match this workspace.
    pub detected_indexers: Vec<DetectedIndexerInfo>,
    /// Custom indexers from `.harness/scip.json`.
    pub custom_indexers: Vec<CustomIndexerInfo>,
    /// Source manifest state for incremental index runs.
    pub manifest: ManifestSummary,
}

/// Source manifest state for one workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManifestSummary {
    /// True when a manifest file exists in the cache dir.
    pub present: bool,
    /// Per-indexer source tracking summaries.
    pub indexers: Vec<IndexerManifestSummary>,
}

/// Summary of one detected built-in indexer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DetectedIndexerInfo {
    pub language: String,
    pub binary: String,
    pub available: bool,
    pub install_hint: String,
}

/// Summary of one custom `.harness/scip.json` indexer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CustomIndexerInfo {
    pub name: String,
    pub command: String,
}

/// One file entry in a repo map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoMapFile {
    pub path: String,
    pub items: Vec<OutlineItem>,
}

/// Compact ranked repo map of the workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoMap {
    pub files: Vec<RepoMapFile>,
    pub truncated_count: usize,
}

/// A definition search hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    pub path: String,
    pub item: OutlineItem,
    pub provenance: Provenance,
}

/// Ranked definition search result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchResult {
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub truncated_count: usize,
}

/// What a `def`/`refs`/`impls` target resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefTarget {
    Location {
        path: String,
        line: usize,
        col: usize,
    },
    Symbol(String),
}

/// A syntax-level definition match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DefItem {
    pub path: String,
    pub item: OutlineItem,
    pub provenance: Provenance,
}

/// Definition lookup result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DefResult {
    pub target: String,
    pub matches: Vec<DefItem>,
}

/// One reference occurrence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefOccurrence {
    pub path: String,
    pub line: usize,
    pub column: usize,
    /// Source excerpt of the line (UTF-8 boundary safe).
    pub excerpt: String,
}

/// References grouped by file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefFileGroup {
    pub path: String,
    pub occurrences: Vec<RefOccurrence>,
}

/// Reference lookup result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefsResult {
    pub target: String,
    pub groups: Vec<RefFileGroup>,
    pub truncated_count: usize,
    pub provenance: Provenance,
}

/// One structural implementation/inheritance entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImplEntry {
    pub path: String,
    /// Subject name (implementor or type).
    pub subject: String,
    /// Target name (trait/interface/superclass).
    pub target: String,
    pub span: LineSpan,
    pub signature: String,
}

/// Implementation lookup result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImplsResult {
    pub target: String,
    pub entries: Vec<ImplEntry>,
    pub truncated_count: usize,
    pub provenance: Provenance,
}
