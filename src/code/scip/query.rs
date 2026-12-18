//! Multi-index SCIP loader and query engine.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Result;

use super::config::DiscoveredScipIndex;
use super::model::{PositionEncoding, ScipIndex, ScipRange, SymbolRoles};
use crate::code::files::{read_workspace_file, slice_utf8_safe};
use crate::code::model::{
    DefItem, DefResult, FileOutline, ImplEntry, ImplsResult, LineSpan, OutlineItem, Provenance,
    RefFileGroup, RefOccurrence, RefsResult, SearchHit, SearchResult, SymbolKind,
};

/// Role filter for reference queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoleFilter {
    All,
    Definition,
    Read,
    Write,
    Import,
}

impl RoleFilter {
    fn matches(self, roles: SymbolRoles) -> bool {
        match self {
            Self::All => true,
            Self::Definition => roles.is_definition(),
            Self::Read => roles.is_read_access(),
            Self::Write => roles.is_write_access(),
            Self::Import => roles.is_import(),
        }
    }
}

/// Query result: found (possibly with zero matches) or no index for the scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScipLookup<T> {
    Found(T),
    NotIndexed,
}

/// Per-indexer summary from the source manifest.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct IndexerManifestSummary {
    pub name: String,
    pub source_count: usize,
}

/// Tool info for status output.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ScipIndexStatus {
    pub path: String,
    pub tool: String,
    pub tool_version: String,
    pub document_count: usize,
    pub symbol_count: usize,
}

/// Backend status for the SCIP tier.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ScipStatusInfo {
    pub indexes: Vec<ScipIndexStatus>,
    pub total_documents: usize,
    pub total_symbols: usize,
    /// Documents whose source mtime is newer than the owning index file.
    pub stale_documents: Vec<String>,
}

/// A symbol key scoped strictly per index/document for `"local "` symbols.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SymbolKey {
    Global(String),
    Local {
        index_id: usize,
        doc_id: usize,
        symbol: String,
    },
}

fn parse_symbol_key(symbol: &str) -> SymbolKey {
    if let Some(rest) = symbol.strip_prefix("local ") {
        let mut parts = rest.splitn(3, ' ');
        let (Some(index_id), Some(doc_id), Some(sym)) = (
            parts.next().and_then(|p| p.parse::<usize>().ok()),
            parts.next().and_then(|p| p.parse::<usize>().ok()),
            parts.next(),
        ) else {
            return SymbolKey::Global(symbol.to_string());
        };
        return SymbolKey::Local {
            index_id,
            doc_id,
            symbol: sym.to_string(),
        };
    }
    SymbolKey::Global(symbol.to_string())
}

fn symbol_short_name(symbol: &str) -> &str {
    match symbol.split_once(" ") {
        Some((_, tail)) => tail,
        None => symbol,
    }
}

/// Last identifier segment of a SCIP id, tolerating ids without a `:`
/// descriptor separator. rust-analyzer emits ids like
/// `rust-analyzer cargo harness 1.9.0 code/scip/indexer/run_indexers().`;
/// the short name is the text after the last `/`, with descriptor suffixes
/// such as `()` removed.
fn symbol_last_identifier(symbol: &str) -> &str {
    let short = symbol_short_name(symbol);
    let tail = short.rsplit('/').next().unwrap_or(short);
    match tail.split_once('(') {
        Some((head, _)) => head,
        None => tail,
    }
}

fn symbol_descriptive_name(symbol: &str) -> &str {
    match symbol.rsplit_once('/') {
        Some((_, tail)) => tail,
        None => symbol,
    }
}

/// Last path segment of a SCIP id, e.g. `Animal` for `scheme h#./a.rs:Animal`.
fn symbol_identifier_name(symbol: &str) -> &str {
    match symbol.rsplit_once(':') {
        Some((_, tail)) => tail,
        None => symbol_last_identifier(symbol),
    }
}

/// Strip trailing SCIP descriptor suffixes: `()` for functions and methods,
/// `#` for types (rust-analyzer emits `Greeter#`, `shapes/Animal#`).
fn strip_descriptor_suffix(segment: &str) -> &str {
    let trimmed = segment.split('(').next().unwrap_or(segment);
    trimmed.strip_suffix('#').unwrap_or(trimmed)
}

/// Compare a SCIP id with a bare name: `scheme h#./a.rs:alpha().` matches
/// `alpha`, `alpha()`, and `alpha().` because descriptors are ignored.
fn symbol_name_matches(symbol: &str, name: &str) -> bool {
    let identifier = symbol_identifier_name(symbol);
    strip_descriptor_suffix(identifier) == name
}

/// A loaded document with its owning index metadata.
#[derive(Debug, Clone)]
struct LoadedDoc {
    rel_path: String,
    index_mtime: Option<SystemTime>,
    encoding: PositionEncoding,
    /// Definition occurrences (with roles) for this document.
    definitions: Vec<ScipOccurrenceEntry>,
    /// All occurrences (with roles) for this document.
    occurrences: Vec<ScipOccurrenceEntry>,
    /// Symbol info keyed by symbol string.
    symbols: HashMap<String, ScipSymbolInfoEntry>,
    /// Maps document position in `ScipWorkspace::docs` for local keys.
    symbol_index: usize,
}

#[derive(Debug, Clone)]
struct ScipOccurrenceEntry {
    range: ScipRange,
    symbol: String,
    roles: SymbolRoles,
    span: LineSpan,
}

#[derive(Debug, Clone)]
struct ScipSymbolInfoEntry {
    display_name: String,
    kind: u32,
    signature_documentation: String,
    enclosing_symbol: String,
    relationships: Vec<ScipRelEntry>,
}

#[derive(Debug, Clone)]
struct ScipRelEntry {
    symbol: String,
    is_implementation: bool,
    is_type_definition: bool,
}

/// Multi-index SCIP workspace.
#[derive(Clone)]
pub struct ScipWorkspace {
    workdir: PathBuf,
    docs: Vec<LoadedDoc>,
    /// Global symbols: symbol -> document indices.
    global_symbol_docs: HashMap<String, Vec<usize>>,
    /// Local symbols keyed strictly by (index, doc, symbol).
    local_symbol_docs: HashMap<SymbolKey, Vec<usize>>,
    /// Index path -> document indices in that index.
    index_docs: HashMap<usize, Vec<usize>>,
    index_paths: Vec<PathBuf>,
    /// (tool name, tool version) per index id.
    index_tools: HashMap<usize, (String, String)>,
}

fn normalize_rel_path(rel: &str, root_prefix: Option<&str>) -> String {
    let cleaned = rel.trim_start_matches("./");
    match root_prefix {
        Some(prefix) => {
            let prefix = prefix.trim_matches('/');
            let prefix = prefix.trim_end_matches('/');
            if prefix.is_empty() {
                return cleaned.to_string();
            }
            match cleaned.strip_prefix(prefix) {
                Some(rest) => rest.trim_start_matches('/').to_string(),
                None => cleaned.to_string(),
            }
        }
        None => cleaned.to_string(),
    }
}

fn mtime_of(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn doc_is_stale(doc: &LoadedDoc, workdir: &Path) -> bool {
    let doc_mtime = match mtime_of(&workdir.join(&doc.rel_path)) {
        Some(mtime) => mtime,
        None => return true,
    };
    match doc.index_mtime {
        Some(index_mtime) => doc_mtime > index_mtime,
        None => true,
    }
}

fn encoding_from_index(index: &ScipIndex, doc: &super::model::ScipDocument) -> PositionEncoding {
    match doc.position_encoding {
        PositionEncoding::Unspecified => index.metadata.text_document_encoding,
        other => other,
    }
}

fn scip_kind_to_symbol_kind(kind: u32) -> SymbolKind {
    match kind {
        0 => SymbolKind::Other,
        2 => SymbolKind::Other,        // Object
        4 => SymbolKind::Variable,     // Property
        6..=7 => SymbolKind::Function, // Method / Function
        8..=9 => SymbolKind::Variable, // Constructor / Field -> Variable-ish
        10 => SymbolKind::Class,
        11..=13 => SymbolKind::Trait, // Interface / MethodInterface / VirtualInterface
        14 => SymbolKind::Other,      // TypeAlias
        15 => SymbolKind::Enum,
        16 => SymbolKind::Constant, // EnumMember
        17 => SymbolKind::Constant,
        18 => SymbolKind::Struct,
        19 => SymbolKind::Other,    // Event
        20 => SymbolKind::Other,    // Union
        21 => SymbolKind::Other,    // TypeParameter
        22 => SymbolKind::Variable, // Parameter
        _ => SymbolKind::Other,
    }
}

fn range_to_span(range: &ScipRange) -> LineSpan {
    LineSpan {
        start_line: range.start_line as usize + 1,
        end_line: range.end_line.max(range.start_line) as usize + 1,
    }
}

fn user_col_to_bytes(line: &str, col: usize, encoding: PositionEncoding) -> usize {
    let max = line.len();
    match encoding {
        PositionEncoding::Utf16 => {
            let mut utf16_units = 0usize;
            for (byte_idx, ch) in line.char_indices() {
                if utf16_units >= col {
                    return byte_idx;
                }
                utf16_units += ch.len_utf16();
            }
            max
        }
        PositionEncoding::Utf32 | PositionEncoding::Unspecified | PositionEncoding::Utf8 => {
            col.min(max)
        }
    }
}

fn line_excerpt(workdir: &Path, doc: &LoadedDoc, range: &ScipRange) -> String {
    let source = match read_workspace_file(workdir, &doc.rel_path, 1 << 20) {
        Ok(source) => source,
        Err(_) => return String::new(),
    };
    let line = match source.lines().nth(range.start_line as usize) {
        Some(line) => line,
        None => return String::new(),
    };
    let byte_col = user_col_to_bytes(line, range.start_col as usize, doc.encoding);
    let rest = &line[byte_col.min(line.len())..];
    slice_utf8_safe(rest.trim_start(), 160).to_string()
}

impl ScipWorkspace {
    /// Build a workspace from discovered index files. Merges all indexes.
    pub fn load(workdir: &Path, discovered: &[DiscoveredScipIndex]) -> Result<Option<Self>> {
        let mut ws = Self {
            workdir: workdir.to_path_buf(),
            docs: Vec::new(),
            global_symbol_docs: HashMap::new(),
            local_symbol_docs: HashMap::new(),
            index_docs: HashMap::new(),
            index_paths: Vec::new(),
            index_tools: HashMap::new(),
        };

        for (index_id, item) in discovered.iter().enumerate() {
            let index = match super::cache::load_index_with_cache(&item.path) {
                Some(index) => index,
                None => continue,
            };
            let index_mtime = mtime_of(&item.path);
            ws.index_tools.insert(
                index_id,
                (
                    index
                        .metadata
                        .tool
                        .as_ref()
                        .map(|t| t.name.clone())
                        .unwrap_or_default(),
                    index
                        .metadata
                        .tool
                        .as_ref()
                        .map(|t| t.version.clone())
                        .unwrap_or_default(),
                ),
            );
            ws.index_paths.push(item.path.clone());
            let mut doc_ids = Vec::new();

            for doc in index.documents.iter() {
                if doc.relative_path.is_empty() {
                    continue;
                }
                let rel_path = normalize_rel_path(&doc.relative_path, item.root_prefix.as_deref());
                let encoding = encoding_from_index(&index, doc);

                let to_entry = |occ: &super::model::ScipOccurrence| ScipOccurrenceEntry {
                    range: occ.range,
                    symbol: occ.symbol.clone(),
                    roles: occ.roles,
                    span: range_to_span(&occ.range),
                };
                let definitions = doc
                    .occurrences
                    .iter()
                    .filter(|occ| occ.roles.is_definition())
                    .map(to_entry)
                    .collect();
                let occurrences = doc.occurrences.iter().map(to_entry).collect();
                let symbols: HashMap<String, ScipSymbolInfoEntry> = doc
                    .symbols
                    .iter()
                    .map(|info| {
                        (
                            info.symbol.clone(),
                            ScipSymbolInfoEntry {
                                display_name: info.display_name.clone(),
                                kind: kind_to_u32(info.kind),
                                signature_documentation: info.signature_documentation.text.clone(),
                                enclosing_symbol: info.enclosing_symbol.clone(),
                                relationships: info
                                    .relationships
                                    .iter()
                                    .map(|rel| ScipRelEntry {
                                        symbol: rel.symbol.clone(),
                                        is_implementation: rel.is_implementation,
                                        is_type_definition: rel.is_type_definition,
                                    })
                                    .collect(),
                            },
                        )
                    })
                    .collect();

                let doc_index = ws.docs.len();
                let loaded = LoadedDoc {
                    rel_path,
                    index_mtime,
                    encoding,
                    definitions,
                    occurrences,
                    symbols,
                    symbol_index: doc_index,
                };
                ws.docs.push(loaded);
                doc_ids.push(doc_index);
            }

            ws.index_docs.insert(index_id, doc_ids);
        }

        // Build symbol lookup indices over all loaded documents.
        for (doc_id, doc) in ws.docs.iter().enumerate() {
            for occ in &doc.occurrences {
                match parse_symbol_key(&occ.symbol) {
                    SymbolKey::Global(symbol) => {
                        ws.global_symbol_docs
                            .entry(symbol)
                            .or_default()
                            .push(doc_id);
                    }
                    local => {
                        ws.local_symbol_docs.entry(local).or_default().push(doc_id);
                    }
                }
            }
        }

        if ws.docs.is_empty() {
            return Ok(None);
        }
        Ok(Some(ws))
    }

    /// Backend status: index paths, tool info, counts, stale documents.
    pub fn status(&self) -> ScipStatusInfo {
        let mut per_index: HashMap<usize, (String, String, String, usize, usize)> = HashMap::new();
        for (index_id, doc_ids) in &self.index_docs {
            let (tool, tool_version) = self.index_tools.get(index_id).cloned().unwrap_or_default();
            let entry = per_index.entry(*index_id).or_insert_with(|| {
                let path = self
                    .index_paths
                    .get(*index_id)
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                (path, tool, tool_version, 0, 0)
            });
            entry.3 += doc_ids.len();
            for doc_id in doc_ids {
                entry.4 += self.docs[*doc_id].symbols.len();
            }
        }

        let mut stale = Vec::new();
        for doc in &self.docs {
            if doc_is_stale(doc, &self.workdir) {
                stale.push(doc.rel_path.clone());
            }
        }
        stale.sort();

        ScipStatusInfo {
            indexes: per_index
                .into_iter()
                .map(
                    |(_id, (path, tool, tool_version, documents, symbols))| ScipIndexStatus {
                        path,
                        tool,
                        tool_version,
                        document_count: documents,
                        symbol_count: symbols,
                    },
                )
                .collect(),
            total_documents: self.docs.len(),
            total_symbols: self.docs.iter().map(|d| d.symbols.len()).sum(),
            stale_documents: stale,
        }
    }

    /// Resolve occurrences for a symbol within candidate docs.
    fn docs_for_symbol(&self, symbol: &str, doc_id_hint: Option<usize>) -> Vec<usize> {
        match parse_symbol_key(symbol) {
            SymbolKey::Global(sym) => self
                .global_symbol_docs
                .get(&sym)
                .cloned()
                .unwrap_or_default(),
            SymbolKey::Local {
                index_id,
                doc_id,
                ref symbol,
            } => {
                let key_docs = self
                    .local_symbol_docs
                    .get(&SymbolKey::Local {
                        index_id,
                        doc_id,
                        symbol: symbol.clone(),
                    })
                    .cloned()
                    .unwrap_or_default();
                match doc_id_hint {
                    Some(hint) => key_docs.into_iter().filter(|d| *d == hint).collect(),
                    None => key_docs,
                }
            }
        }
    }

    fn resolve_target_symbol(&self, target: &str) -> Option<(String, Option<usize>)> {
        // Location targets (`file:line[:col]`) resolve during query; this
        // handles bare symbol or SCIP-id targets.
        if target.contains('/') || target.contains(' ') || target.contains(':') {
            // Bare SCIP ids and symbol names with scheme separators.
            return Some((target.to_string(), None));
        }
        // Try exact match, then name match with descriptor-insensitive
        // comparison, then suffix match (unqualified name).
        if self.global_symbol_docs.contains_key(target) {
            return Some((target.to_string(), None));
        }
        let mut candidates: Vec<&String> = Vec::new();
        for symbol in self.global_symbol_docs.keys() {
            if symbol_name_matches(symbol, target) {
                candidates.push(symbol);
            }
        }
        if candidates.is_empty() {
            for symbol in self.global_symbol_docs.keys() {
                if strip_descriptor_suffix(symbol_short_name(symbol)) == target
                    || strip_descriptor_suffix(symbol_descriptive_name(symbol)) == target
                    || strip_descriptor_suffix(symbol_identifier_name(symbol)) == target
                {
                    candidates.push(symbol);
                }
            }
        }
        candidates.sort();
        candidates.first().map(|s| (s.to_string(), None))
    }

    /// Outline of one indexed file.
    pub fn outline(&self, rel_path: &str, limit: usize) -> ScipLookup<FileOutline> {
        let doc = match self.find_doc(rel_path) {
            Some(doc) => doc,
            None => return ScipLookup::NotIndexed,
        };
        let mut items: Vec<(ScipRange, &ScipOccurrenceEntry)> =
            doc.definitions.iter().map(|occ| (occ.range, occ)).collect();
        items.sort_by_key(|(range, _)| (range.start_line, range.start_col));

        let truncated_count = items.len().saturating_sub(limit);
        let outline_items = items
            .into_iter()
            .take(limit)
            .map(|(range, occ)| {
                let symbol = doc.symbols.get(&occ.symbol);
                let display = symbol
                    .map(|info| {
                        if info.display_name.is_empty() {
                            symbol_short_name(&occ.symbol).to_string()
                        } else {
                            info.display_name.clone()
                        }
                    })
                    .unwrap_or_else(|| symbol_short_name(&occ.symbol).to_string());
                let kind = symbol
                    .map(|info| scip_kind_to_symbol_kind(info.kind))
                    .unwrap_or(SymbolKind::Other);
                OutlineItem {
                    kind,
                    name: display.clone(),
                    qualified_name: Some(display),
                    span: range_to_span(&range),
                    signature: format!(
                        "{} {}",
                        kind_label(kind),
                        symbol_descriptive_name(&occ.symbol)
                    ),
                }
            })
            .collect();

        let stale = doc_is_stale(doc, &self.workdir);
        ScipLookup::Found(FileOutline {
            path: doc.rel_path.clone(),
            items: outline_items,
            truncated_count,
            stale,
        })
    }

    fn find_doc(&self, rel_path: &str) -> Option<&LoadedDoc> {
        let normalized = normalize_rel_path(rel_path, None);
        self.docs.iter().find(|doc| doc.rel_path == normalized)
    }

    /// Ranked definition search across the index.
    pub fn search(&self, query: &str, limit: usize) -> SearchResult {
        let query_lower = query.to_ascii_lowercase();
        let mut hits: Vec<(i32, String, OutlineItem)> = Vec::new();

        for doc in self.docs.iter() {
            for occ in &doc.definitions {
                let short = symbol_short_name(&occ.symbol);
                let short_lower = short.to_ascii_lowercase();
                let rank = if short_lower == query_lower {
                    0
                } else if short_lower.ends_with(&query_lower) {
                    1
                } else if short_lower.contains(&query_lower) {
                    2
                } else {
                    continue;
                };
                let info = doc.symbols.get(&occ.symbol);
                let display = info
                    .map(|info| {
                        if info.display_name.is_empty() {
                            short.to_string()
                        } else {
                            info.display_name.clone()
                        }
                    })
                    .unwrap_or_else(|| short.to_string());
                let kind = info
                    .map(|info| scip_kind_to_symbol_kind(info.kind))
                    .unwrap_or(SymbolKind::Other);
                hits.push((
                    rank,
                    doc.rel_path.clone(),
                    OutlineItem {
                        kind,
                        name: display.clone(),
                        qualified_name: Some(display),
                        span: range_to_span(&occ.range),
                        signature: format!(
                            "{} {}",
                            kind_label(kind),
                            symbol_descriptive_name(&occ.symbol)
                        ),
                    },
                ));
            }
        }

        hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let truncated_count = hits.len().saturating_sub(limit);
        SearchResult {
            query: query.to_string(),
            hits: hits
                .into_iter()
                .take(limit)
                .map(|(_, path, item)| SearchHit {
                    path,
                    item,
                    provenance: Provenance::Scip,
                })
                .collect(),
            truncated_count,
        }
    }

    /// Definition lookup for a `file:line[:col]` cursor or a symbol target.
    pub fn definition(&self, target: &str) -> ScipLookup<DefResult> {
        let (target_symbol, doc_hint) = match parse_location_target(target) {
            Some((path, line, col)) => {
                let doc = match self.find_doc(&path) {
                    Some(doc) => doc,
                    None => return ScipLookup::NotIndexed,
                };
                let doc_id = Some(doc.symbol_index);
                let mut best: Option<(usize, &ScipOccurrenceEntry)> = None;
                for occ in &doc.occurrences {
                    let start = occ.range.start_line as usize;
                    let end = occ.range.end_line as usize;
                    if start + 1 == line && line <= end + 1 {
                        let score = if occ.range.start_col as usize + 1 == col {
                            0
                        } else {
                            1
                        };
                        if best.is_none_or(|(best_score, _)| score < best_score) {
                            best = Some((score, occ));
                        }
                    }
                }
                let occ = match best {
                    Some((_, occ)) => occ,
                    None => {
                        return ScipLookup::Found(DefResult {
                            target: target.to_string(),
                            matches: Vec::new(),
                        });
                    }
                };
                (occ.symbol.clone(), doc_id)
            }
            None => match self.resolve_target_symbol(target) {
                Some((symbol, hint)) => (symbol, hint),
                None => {
                    return ScipLookup::Found(DefResult {
                        target: target.to_string(),
                        matches: Vec::new(),
                    });
                }
            },
        };

        let doc_ids = self.docs_for_symbol(&target_symbol, doc_hint);
        let matches = doc_ids
            .iter()
            .filter_map(|doc_id| {
                let doc = self.docs.get(*doc_id)?;
                let occ = doc
                    .definitions
                    .iter()
                    .find(|occ| occ.symbol == target_symbol)?;
                let info = doc.symbols.get(&target_symbol);
                let display = info
                    .map(|info| {
                        if info.display_name.is_empty() {
                            symbol_short_name(&target_symbol).to_string()
                        } else {
                            info.display_name.clone()
                        }
                    })
                    .unwrap_or_else(|| symbol_short_name(&target_symbol).to_string());
                let kind = info
                    .map(|info| scip_kind_to_symbol_kind(info.kind))
                    .unwrap_or(SymbolKind::Other);
                let provenance = if doc_is_stale(doc, &self.workdir) {
                    Provenance::ScipStale
                } else {
                    Provenance::Scip
                };
                Some(DefItem {
                    path: doc.rel_path.clone(),
                    item: OutlineItem {
                        kind,
                        name: display,
                        qualified_name: info
                            .map(|i| i.enclosing_symbol.clone())
                            .filter(|s| !s.is_empty()),
                        span: range_to_span(&occ.range),
                        signature: info
                            .map(|i| {
                                if i.signature_documentation.is_empty() {
                                    symbol_descriptive_name(&target_symbol).to_string()
                                } else {
                                    i.signature_documentation.clone()
                                }
                            })
                            .unwrap_or_else(|| symbol_descriptive_name(&target_symbol).to_string()),
                    },
                    provenance,
                })
            })
            .collect();

        ScipLookup::Found(DefResult {
            target: target.to_string(),
            matches,
        })
    }

    /// Reference lookup for a symbol with an optional role filter.
    pub fn references(
        &self,
        target: &str,
        role_filter: RoleFilter,
        limit: usize,
    ) -> ScipLookup<RefsResult> {
        let (target_symbol, doc_hint) = match parse_location_target(target) {
            Some((path, line, col)) => {
                let doc = match self.find_doc(&path) {
                    Some(doc) => doc,
                    None => return ScipLookup::NotIndexed,
                };
                let doc_id = Some(doc.symbol_index);
                let occ = doc.occurrences.iter().find(|occ| {
                    occ.range.start_line as usize + 1 == line
                        && occ.range.start_col as usize + 1 == col
                });
                let occ = match occ {
                    Some(occ) => occ,
                    None => {
                        return ScipLookup::Found(RefsResult {
                            target: target.to_string(),
                            groups: Vec::new(),
                            truncated_count: 0,
                            provenance: Provenance::Scip,
                        });
                    }
                };
                (occ.symbol.clone(), doc_id)
            }
            None => match self.resolve_target_symbol(target) {
                Some((symbol, hint)) => (symbol, hint),
                None => {
                    return ScipLookup::Found(RefsResult {
                        target: target.to_string(),
                        groups: Vec::new(),
                        truncated_count: 0,
                        provenance: Provenance::Scip,
                    });
                }
            },
        };

        let doc_ids = self.docs_for_symbol(&target_symbol, doc_hint);
        let mut groups: HashMap<String, Vec<RefOccurrence>> = HashMap::new();
        let mut total = 0usize;

        for doc_id in &doc_ids {
            let doc = match self.docs.get(*doc_id) {
                Some(doc) => doc,
                None => continue,
            };
            for occ in &doc.occurrences {
                if occ.symbol != target_symbol || !role_filter.matches(occ.roles) {
                    continue;
                }
                total += 1;
                let excerpt = line_excerpt(&self.workdir, doc, &occ.range);
                groups
                    .entry(doc.rel_path.clone())
                    .or_default()
                    .push(RefOccurrence {
                        path: doc.rel_path.clone(),
                        line: occ.span.start_line,
                        column: occ.range.start_col as usize + 1,
                        excerpt,
                    });
            }
        }

        let truncated_count = total.saturating_sub(limit);
        let any_stale = doc_ids
            .iter()
            .filter_map(|doc_id| self.docs.get(*doc_id))
            .any(|doc| doc_is_stale(doc, &self.workdir));
        let provenance = if any_stale {
            Provenance::ScipStale
        } else {
            Provenance::Scip
        };

        let mut group_list: Vec<RefFileGroup> = groups
            .into_iter()
            .map(|(path, mut occurrences)| {
                occurrences.sort_by_key(|occ| (occ.line, occ.column));
                RefFileGroup { path, occurrences }
            })
            .collect();
        group_list.sort_by(|a, b| a.path.cmp(&b.path));

        ScipLookup::Found(RefsResult {
            target: target.to_string(),
            groups: group_list,
            truncated_count,
            provenance,
        })
    }

    /// Bidirectional implementation/type-definition lookup.
    pub fn implementations(&self, target: &str, limit: usize) -> ScipLookup<ImplsResult> {
        let target_symbol = match parse_location_target(target) {
            Some(_) => {
                // Location targets are not supported for impls traversal yet.
                return ScipLookup::NotIndexed;
            }
            None => match self.resolve_target_symbol(target) {
                Some((symbol, _)) => symbol,
                None => {
                    return ScipLookup::Found(ImplsResult {
                        target: target.to_string(),
                        entries: Vec::new(),
                        truncated_count: 0,
                        provenance: Provenance::Scip,
                    });
                }
            },
        };

        let mut entries: Vec<ImplEntry> = Vec::new();

        // Direction 1: symbols related to the target (target is the type).
        let doc_ids = self.docs_for_symbol(&target_symbol, None);
        for doc_id in &doc_ids {
            let doc = match self.docs.get(*doc_id) {
                Some(doc) => doc,
                None => continue,
            };
            for (sym, info) in &doc.symbols {
                for rel in &info.relationships {
                    if rel.symbol == target_symbol
                        && (rel.is_implementation || rel.is_type_definition)
                    {
                        entries.push(self.impl_entry(doc, sym, Some(info), rel.is_implementation));
                    }
                }
            }
        }

        // Direction 2: symbols that the target relates to.
        for doc_id in &doc_ids {
            let doc = match self.docs.get(*doc_id) {
                Some(doc) => doc,
                None => continue,
            };
            if let Some(info) = doc.symbols.get(&target_symbol) {
                for rel in &info.relationships {
                    if rel.is_implementation || rel.is_type_definition {
                        let related = doc.symbols.get(&rel.symbol);
                        entries.push(self.impl_entry(
                            doc,
                            &rel.symbol,
                            related,
                            rel.is_implementation,
                        ));
                    }
                }
            }
        }

        let truncated_count = entries.len().saturating_sub(limit);
        let any_stale = doc_ids
            .iter()
            .filter_map(|doc_id| self.docs.get(*doc_id))
            .any(|doc| doc_is_stale(doc, &self.workdir));
        let provenance = if any_stale {
            Provenance::ScipStale
        } else {
            Provenance::Scip
        };

        entries.sort_by(|a, b| a.path.cmp(&b.path).then(a.subject.cmp(&b.subject)));
        entries.dedup_by(|a, b| a.path == b.path && a.subject == b.subject && a.target == b.target);

        ScipLookup::Found(ImplsResult {
            target: target.to_string(),
            entries: entries.into_iter().take(limit).collect(),
            truncated_count,
            provenance,
        })
    }

    fn impl_entry(
        &self,
        doc: &LoadedDoc,
        subject_symbol: &str,
        info: Option<&ScipSymbolInfoEntry>,
        is_implementation: bool,
    ) -> ImplEntry {
        let subject = match info {
            Some(info) if !info.display_name.is_empty() => info.display_name.clone(),
            _ => symbol_short_name(subject_symbol).to_string(),
        };
        ImplEntry {
            path: doc.rel_path.clone(),
            subject: subject.clone(),
            target: symbol_short_name(subject_symbol).to_string(),
            span: LineSpan {
                start_line: 1,
                end_line: 1,
            },
            signature: format!(
                "{subject} ({})",
                if is_implementation { "impl" } else { "type" }
            ),
        }
    }
}

fn kind_to_u32(kind: super::model::ScipSymbolKind) -> u32 {
    match kind {
        super::model::ScipSymbolKind::Unspecified => 0,
        super::model::ScipSymbolKind::Other(n) => n,
        super::model::ScipSymbolKind::Array => 1,
        super::model::ScipSymbolKind::Singleton => 2,
        super::model::ScipSymbolKind::Object => 3,
        super::model::ScipSymbolKind::Property => 4,
        super::model::ScipSymbolKind::Method => 5,
        super::model::ScipSymbolKind::Function => 6,
        super::model::ScipSymbolKind::Constructor => 7,
        super::model::ScipSymbolKind::Field => 8,
        super::model::ScipSymbolKind::Variable => 9,
        super::model::ScipSymbolKind::Class => 10,
        super::model::ScipSymbolKind::Interface => 11,
        super::model::ScipSymbolKind::MethodInterface => 12,
        super::model::ScipSymbolKind::VirtualInterface => 13,
        super::model::ScipSymbolKind::TypeAlias => 14,
        super::model::ScipSymbolKind::Enum => 15,
        super::model::ScipSymbolKind::EnumMember => 16,
        super::model::ScipSymbolKind::Constant => 17,
        super::model::ScipSymbolKind::Struct => 18,
        super::model::ScipSymbolKind::Event => 19,
        super::model::ScipSymbolKind::Union => 20,
        super::model::ScipSymbolKind::TypeParameter => 21,
        super::model::ScipSymbolKind::Parameter => 22,
    }
}

fn kind_label(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::Function => "fn",
        SymbolKind::Method => "method",
        SymbolKind::Struct => "struct",
        SymbolKind::Class => "class",
        SymbolKind::Enum => "enum",
        SymbolKind::Interface => "interface",
        SymbolKind::Trait => "trait",
        SymbolKind::Impl => "impl",
        SymbolKind::Module => "module",
        SymbolKind::Constant => "const",
        SymbolKind::Variable => "var",
        SymbolKind::Macro => "macro",
        SymbolKind::Other => "sym",
    }
}

fn parse_location_target(target: &str) -> Option<(String, usize, usize)> {
    let mut parts = target.split(':');
    let path = parts.next()?;
    if path.is_empty() {
        return None;
    }
    let line = parts.next()?.parse::<usize>().ok()?;
    if line == 0 {
        return None;
    }
    let col = match parts.next() {
        Some(col) => col.parse::<usize>().ok()?,
        None => 1,
    };
    Some((path.to_string(), line, col.max(1)))
}
