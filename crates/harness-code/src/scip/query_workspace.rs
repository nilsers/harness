//! `ScipWorkspace`: multi-index SCIP document cache and query engine.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;

use super::config::DiscoveredScipIndex;
use super::model::{ScipRange, SymbolRoles};
use super::query_helpers::{
    doc_is_stale, encoding_from_index, line_excerpt, mtime_of, normalize_rel_path,
    parse_symbol_key, range_to_span, scip_kind_to_symbol_kind, strip_descriptor_suffix,
    symbol_descriptive_name, symbol_identifier_name, symbol_name_matches, symbol_short_name,
    LoadedDoc, ScipOccurrenceEntry, ScipRelEntry, ScipSymbolInfoEntry, SymbolKey,
};
use crate::corpus::{classify_workspace_file, is_excluded, workspace_excludes, FileTier};
use crate::dynamic_dispatch::{scan_workspace_string_dispatch, MAX_WARNINGS};
use crate::model::{
    CallEdge, CalleesResult, CallersResult, DefItem, DefResult, DynamicDispatchWarning,
    FileOutline, ImpactEntry, ImpactResult, ImplEntry, ImplsResult, LineSpan, OutlineItem,
    Provenance, RefFileGroup, RefOccurrence, RefsResult, SearchHit, SearchResult, SymbolKind,
};
use crate::treesitter::{definitions_for, enclosing_symbol_at_line, parse_source};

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
                    enclosing_range: occ.enclosing_range,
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

    /// Resolve a target string to ALL matching SCIP symbol IDs, preserving
    /// ambiguity instead of silently discarding alternate definitions/overloads.
    fn resolve_target_symbols(&self, target: &str) -> Vec<String> {
        // Bare SCIP ids and symbol names with scheme separators.
        if target.contains('/') || target.contains(' ') || target.contains(':') {
            return vec![target.to_string()];
        }
        if self.global_symbol_docs.contains_key(target) {
            return vec![target.to_string()];
        }
        let mut candidates: Vec<String> = self
            .global_symbol_docs
            .keys()
            .filter(|symbol| symbol_name_matches(symbol, target))
            .cloned()
            .collect();
        if candidates.is_empty() {
            candidates = self
                .global_symbol_docs
                .keys()
                .filter(|symbol| {
                    strip_descriptor_suffix(symbol_short_name(symbol)) == target
                        || strip_descriptor_suffix(symbol_descriptive_name(symbol)) == target
                        || strip_descriptor_suffix(symbol_identifier_name(symbol)) == target
                })
                .cloned()
                .collect();
        }
        candidates.sort();
        candidates.dedup();
        candidates
    }

    /// Resolve the enclosing callable/symbol name at a 1-based line in `doc`.
    /// Prefers live Tree-sitter AST span containment when a bundled grammar is
    /// available, falling back to SCIP `enclosing_range` / `enclosing_symbol`.
    fn enclosing_item_in_doc(
        &self,
        doc: &LoadedDoc,
        line: usize,
        outline_cache: &mut HashMap<String, Option<Vec<OutlineItem>>>,
    ) -> Option<OutlineItem> {
        let cached = outline_cache
            .entry(doc.rel_path.clone())
            .or_insert_with(|| {
                parse_source(&self.workdir, &doc.rel_path)
                    .ok()
                    .map(|(_, source, tree, lang)| definitions_for(lang, &source, &tree))
            });
        if let Some(items) = cached {
            if let Some(item) = enclosing_symbol_at_line(items, line) {
                return Some(item.clone());
            }
        }
        // Fallback: SCIP definition whose enclosing_range contains `line`.
        let best = doc
            .definitions
            .iter()
            .filter_map(|def| {
                let enc = def.enclosing_range?;
                let span = range_to_span(&enc);
                if span.start_line <= line && line <= span.end_line {
                    Some((span.end_line.saturating_sub(span.start_line), def, span))
                } else {
                    None
                }
            })
            .min_by_key(|(len, _, _)| *len);
        let (_, def, span) = best?;
        let info = doc.symbols.get(&def.symbol);
        let name = info
            .map(|i| {
                if i.display_name.is_empty() {
                    strip_descriptor_suffix(symbol_identifier_name(&def.symbol)).to_string()
                } else {
                    i.display_name.clone()
                }
            })
            .unwrap_or_else(|| {
                strip_descriptor_suffix(symbol_identifier_name(&def.symbol)).to_string()
            });
        let kind = info
            .map(|i| scip_kind_to_symbol_kind(i.kind))
            .unwrap_or(SymbolKind::Other);
        Some(OutlineItem {
            kind,
            name: name.clone(),
            qualified_name: Some(name),
            span,
            signature: info
                .map(|i| i.signature_documentation.clone())
                .unwrap_or_default(),
        })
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
        let excludes = workspace_excludes(&self.workdir);
        let mut hits: Vec<(i32, FileTier, String, OutlineItem)> = Vec::new();

        for doc in self.docs.iter() {
            if is_excluded(&doc.rel_path, &excludes) {
                continue;
            }
            let tier = classify_workspace_file(&self.workdir, &doc.rel_path);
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
                    tier,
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

        hits.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.3.span.start_line.cmp(&b.3.span.start_line))
        });
        let truncated_count = hits.len().saturating_sub(limit);
        SearchResult {
            query: query.to_string(),
            hits: hits
                .into_iter()
                .take(limit)
                .map(|(_, _, path, item)| SearchHit {
                    path,
                    item,
                    provenance: Provenance::Scip,
                })
                .collect(),
            truncated_count,
        }
    }

    /// Definition lookup for a `file:line[:col]` cursor or a symbol target.
    /// Preserves all matching definitions when an unqualified name is ambiguous.
    pub fn definition(&self, target: &str) -> ScipLookup<DefResult> {
        let (target_symbols, doc_hint) = match parse_location_target(target) {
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
                            ambiguous: false,
                        });
                    }
                };
                (vec![occ.symbol.clone()], doc_id)
            }
            None => {
                let symbols = self.resolve_target_symbols(target);
                if symbols.is_empty() {
                    return ScipLookup::Found(DefResult {
                        target: target.to_string(),
                        matches: Vec::new(),
                        ambiguous: false,
                    });
                }
                (symbols, None)
            }
        };

        let excludes = workspace_excludes(&self.workdir);
        let mut seen: HashSet<(String, usize, String)> = HashSet::new();
        let mut ranked_matches: Vec<(FileTier, DefItem)> = Vec::new();

        for target_symbol in &target_symbols {
            let doc_ids = self.docs_for_symbol(target_symbol, doc_hint);
            for doc_id in &doc_ids {
                let Some(doc) = self.docs.get(*doc_id) else {
                    continue;
                };
                if is_excluded(&doc.rel_path, &excludes) {
                    continue;
                }
                let Some(occ) = doc
                    .definitions
                    .iter()
                    .find(|occ| occ.symbol == *target_symbol)
                else {
                    continue;
                };
                let info = doc.symbols.get(target_symbol);
                let display = info
                    .map(|info| {
                        if info.display_name.is_empty() {
                            symbol_short_name(target_symbol).to_string()
                        } else {
                            info.display_name.clone()
                        }
                    })
                    .unwrap_or_else(|| symbol_short_name(target_symbol).to_string());
                let span = range_to_span(&occ.range);
                if !seen.insert((doc.rel_path.clone(), span.start_line, display.clone())) {
                    continue;
                }
                let kind = info
                    .map(|info| scip_kind_to_symbol_kind(info.kind))
                    .unwrap_or(SymbolKind::Other);
                let provenance = if doc_is_stale(doc, &self.workdir) {
                    Provenance::ScipStale
                } else {
                    Provenance::Scip
                };
                let tier = classify_workspace_file(&self.workdir, &doc.rel_path);
                ranked_matches.push((
                    tier,
                    DefItem {
                        path: doc.rel_path.clone(),
                        item: OutlineItem {
                            kind,
                            name: display,
                            qualified_name: info
                                .map(|i| i.enclosing_symbol.clone())
                                .filter(|s| !s.is_empty()),
                            span,
                            signature: info
                                .map(|i| {
                                    if i.signature_documentation.is_empty() {
                                        symbol_descriptive_name(target_symbol).to_string()
                                    } else {
                                        i.signature_documentation.clone()
                                    }
                                })
                                .unwrap_or_else(|| {
                                    symbol_descriptive_name(target_symbol).to_string()
                                }),
                        },
                        provenance,
                    },
                ));
            }
        }

        ranked_matches.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.path.cmp(&b.1.path))
                .then_with(|| a.1.item.span.start_line.cmp(&b.1.item.span.start_line))
        });
        let matches: Vec<DefItem> = ranked_matches.into_iter().map(|(_, item)| item).collect();
        let ambiguous = matches.len() > 1;

        ScipLookup::Found(DefResult {
            target: target.to_string(),
            matches,
            ambiguous,
        })
    }

    /// Reference lookup for a symbol with an optional role filter.
    pub fn references(
        &self,
        target: &str,
        role_filter: RoleFilter,
        limit: usize,
    ) -> ScipLookup<RefsResult> {
        let (target_symbols, doc_hint) = match parse_location_target(target) {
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
                            matched_symbols: Vec::new(),
                            warnings: Vec::new(),
                        });
                    }
                };
                (vec![occ.symbol.clone()], doc_id)
            }
            None => {
                let symbols = self.resolve_target_symbols(target);
                if symbols.is_empty() {
                    return ScipLookup::Found(RefsResult {
                        target: target.to_string(),
                        groups: Vec::new(),
                        truncated_count: 0,
                        provenance: Provenance::Scip,
                        matched_symbols: Vec::new(),
                        warnings: Vec::new(),
                    });
                }
                (symbols, None)
            }
        };

        let excludes = workspace_excludes(&self.workdir);
        let mut groups: HashMap<String, Vec<RefOccurrence>> = HashMap::new();
        let mut seen_occ: HashSet<(String, usize, usize)> = HashSet::new();
        let mut outline_cache: HashMap<String, Option<Vec<OutlineItem>>> = HashMap::new();
        let mut touched_docs: HashSet<usize> = HashSet::new();
        let mut total = 0usize;
        let mut non_def_total = 0usize;

        for target_symbol in &target_symbols {
            let doc_ids = self.docs_for_symbol(target_symbol, doc_hint);
            for doc_id in &doc_ids {
                let Some(doc) = self.docs.get(*doc_id) else {
                    continue;
                };
                if is_excluded(&doc.rel_path, &excludes) {
                    continue;
                }
                touched_docs.insert(*doc_id);
                for occ in &doc.occurrences {
                    if occ.symbol != *target_symbol || !role_filter.matches(occ.roles) {
                        continue;
                    }
                    let line = occ.span.start_line;
                    let col = occ.range.start_col as usize + 1;
                    if !seen_occ.insert((doc.rel_path.clone(), line, col)) {
                        continue;
                    }
                    total += 1;
                    if !occ.roles.is_definition() {
                        non_def_total += 1;
                    }
                    let excerpt = line_excerpt(&self.workdir, doc, &occ.range);
                    let enclosing_symbol = self
                        .enclosing_item_in_doc(doc, line, &mut outline_cache)
                        .map(|item| item.qualified_name.unwrap_or(item.name));
                    groups
                        .entry(doc.rel_path.clone())
                        .or_default()
                        .push(RefOccurrence {
                            path: doc.rel_path.clone(),
                            line,
                            column: col,
                            excerpt,
                            enclosing_symbol,
                        });
                }
            }
        }

        let any_stale = touched_docs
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

        let mut truncated_count = 0usize;
        if total > limit.max(1) {
            let mut remaining = limit.max(1);
            for group in &mut group_list {
                if group.occurrences.len() > remaining {
                    truncated_count += group.occurrences.len() - remaining;
                    group.occurrences.truncate(remaining);
                    remaining = 0;
                } else {
                    remaining -= group.occurrences.len();
                }
            }
            group_list.retain(|group| !group.occurrences.is_empty());
        }

        let matched_symbols = if target_symbols.len() > 1 {
            target_symbols.clone()
        } else {
            Vec::new()
        };
        let warnings = if non_def_total <= 1 {
            let short = target_symbols
                .first()
                .map(|s| strip_descriptor_suffix(symbol_identifier_name(s)))
                .unwrap_or(target);
            scan_workspace_string_dispatch(&self.workdir, short, MAX_WARNINGS)
        } else {
            Vec::new()
        };

        ScipLookup::Found(RefsResult {
            target: target.to_string(),
            groups: group_list,
            truncated_count,
            provenance,
            matched_symbols,
            warnings,
        })
    }

    /// Bidirectional implementation/type-definition lookup.
    pub fn implementations(&self, target: &str, limit: usize) -> ScipLookup<ImplsResult> {
        let target_symbols = match parse_location_target(target) {
            Some(_) => {
                // Location targets are not supported for impls traversal yet.
                return ScipLookup::NotIndexed;
            }
            None => {
                let symbols = self.resolve_target_symbols(target);
                if symbols.is_empty() {
                    return ScipLookup::Found(ImplsResult {
                        target: target.to_string(),
                        entries: Vec::new(),
                        truncated_count: 0,
                        provenance: Provenance::Scip,
                    });
                }
                symbols
            }
        };

        let excludes = workspace_excludes(&self.workdir);
        let mut entries: Vec<ImplEntry> = Vec::new();
        let mut touched_docs: HashSet<usize> = HashSet::new();

        for target_symbol in &target_symbols {
            let doc_ids = self.docs_for_symbol(target_symbol, None);
            for doc_id in &doc_ids {
                let Some(doc) = self.docs.get(*doc_id) else {
                    continue;
                };
                if is_excluded(&doc.rel_path, &excludes) {
                    continue;
                }
                touched_docs.insert(*doc_id);
                // Direction 1: symbols related to the target (target is the type).
                for (sym, info) in &doc.symbols {
                    for rel in &info.relationships {
                        if rel.symbol == *target_symbol
                            && (rel.is_implementation || rel.is_type_definition)
                        {
                            entries.push(self.impl_entry(
                                doc,
                                sym,
                                Some(info),
                                rel.is_implementation,
                            ));
                        }
                    }
                }
                // Direction 2: symbols that the target relates to.
                if let Some(info) = doc.symbols.get(target_symbol) {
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
        }

        let any_stale = touched_docs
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

        let truncated_count = entries.len().saturating_sub(limit);
        ScipLookup::Found(ImplsResult {
            target: target.to_string(),
            entries: entries.into_iter().take(limit).collect(),
            truncated_count,
            provenance,
        })
    }

    /// Direct enclosing callers for a target symbol (compiler-accurate via SCIP).
    pub fn callers(&self, target: &str, limit: usize) -> ScipLookup<CallersResult> {
        let (target_symbols, doc_hint) = match self.resolve_symbols_or_location(target) {
            Some(resolved) => resolved,
            None => return ScipLookup::NotIndexed,
        };
        if target_symbols.is_empty() {
            return ScipLookup::Found(CallersResult {
                target: target.to_string(),
                callers: Vec::new(),
                truncated_count: 0,
                provenance: Provenance::Scip,
                matched_symbols: Vec::new(),
                warnings: Vec::new(),
            });
        }

        let excludes = workspace_excludes(&self.workdir);
        let mut outline_cache: HashMap<String, Option<Vec<OutlineItem>>> = HashMap::new();
        let mut touched_docs: HashSet<usize> = HashSet::new();
        let (ranked, _) = self.direct_callers_for_symbols(
            &target_symbols,
            doc_hint,
            &excludes,
            &mut outline_cache,
            &mut touched_docs,
        );

        let total = ranked.len();
        let kept = limit.max(1).min(total);
        let callers: Vec<CallEdge> = ranked
            .into_iter()
            .take(kept)
            .map(|(_, edge, _)| edge)
            .collect();
        let provenance = self.provenance_for_docs(&touched_docs);
        let matched_symbols = if target_symbols.len() > 1 {
            target_symbols.clone()
        } else {
            Vec::new()
        };
        let warnings = if total <= 1 {
            let short = target_symbols
                .first()
                .map(|s| strip_descriptor_suffix(symbol_identifier_name(s)))
                .unwrap_or(target);
            scan_workspace_string_dispatch(&self.workdir, short, MAX_WARNINGS)
        } else {
            Vec::new()
        };

        ScipLookup::Found(CallersResult {
            target: target.to_string(),
            callers,
            truncated_count: total.saturating_sub(kept),
            provenance,
            matched_symbols,
            warnings,
        })
    }

    /// Direct workspace callees referenced inside a target symbol's definition body.
    pub fn callees(&self, target: &str, limit: usize) -> ScipLookup<CalleesResult> {
        let (target_symbols, doc_hint) = match self.resolve_symbols_or_location(target) {
            Some(resolved) => resolved,
            None => return ScipLookup::NotIndexed,
        };
        if target_symbols.is_empty() {
            return ScipLookup::Found(CalleesResult {
                target: target.to_string(),
                callees: Vec::new(),
                truncated_count: 0,
                provenance: Provenance::Scip,
                warnings: Vec::new(),
            });
        }

        let excludes = workspace_excludes(&self.workdir);
        let target_set: HashSet<&str> = target_symbols.iter().map(String::as_str).collect();
        let mut outline_cache: HashMap<String, Option<Vec<OutlineItem>>> = HashMap::new();
        let mut touched_docs: HashSet<usize> = HashSet::new();
        let mut ranked: Vec<(usize, FileTier, CallEdge)> = Vec::new();
        let mut seen: HashSet<(String, String, usize)> = HashSet::new();
        let mut warnings: Vec<DynamicDispatchWarning> = Vec::new();

        for target_symbol in &target_symbols {
            let doc_ids = self.docs_for_symbol(target_symbol, doc_hint);
            for doc_id in doc_ids {
                let Some(doc) = self.docs.get(doc_id) else {
                    continue;
                };
                if is_excluded(&doc.rel_path, &excludes) {
                    continue;
                }
                let Some(def_occ) = doc
                    .definitions
                    .iter()
                    .find(|occ| occ.symbol == *target_symbol)
                else {
                    continue;
                };
                touched_docs.insert(doc_id);
                let body_span = self
                    .enclosing_item_in_doc(doc, def_occ.span.start_line, &mut outline_cache)
                    .map(|item| item.span)
                    .or_else(|| def_occ.enclosing_range.map(|r| range_to_span(&r)))
                    .unwrap_or(def_occ.span);

                if warnings.len() < MAX_WARNINGS {
                    if let Some(lang) = crate::treesitter::language_for_path(&doc.rel_path) {
                        if let Ok(source) = crate::files::read_workspace_file(
                            &self.workdir,
                            &doc.rel_path,
                            crate::files::MAX_PARSE_FILE_BYTES,
                        ) {
                            for w in crate::dynamic_dispatch::scan_body_boundaries(
                                lang,
                                &doc.rel_path,
                                &source,
                                body_span.start_line,
                                body_span.end_line,
                            ) {
                                if warnings.len() < MAX_WARNINGS {
                                    warnings.push(w);
                                }
                            }
                        }
                    }
                }

                for occ in &doc.occurrences {
                    if occ.roles.is_definition()
                        || target_set.contains(occ.symbol.as_str())
                        || occ.symbol.starts_with("local ")
                    {
                        continue;
                    }
                    let line = occ.span.start_line;
                    if line < body_span.start_line || line > body_span.end_line {
                        continue;
                    }
                    let Some((callee_doc, callee_def)) = self.find_definition_doc(&occ.symbol)
                    else {
                        continue;
                    };
                    if is_excluded(&callee_doc.rel_path, &excludes) {
                        continue;
                    }
                    let info = callee_doc.symbols.get(&occ.symbol);
                    let display = info
                        .map(|i| {
                            if i.display_name.is_empty() {
                                strip_descriptor_suffix(symbol_identifier_name(&occ.symbol))
                                    .to_string()
                            } else {
                                i.display_name.clone()
                            }
                        })
                        .unwrap_or_else(|| {
                            strip_descriptor_suffix(symbol_identifier_name(&occ.symbol)).to_string()
                        });
                    let kind = info
                        .map(|i| scip_kind_to_symbol_kind(i.kind))
                        .unwrap_or(SymbolKind::Other);
                    let callee_span = self
                        .enclosing_item_in_doc(
                            callee_doc,
                            callee_def.span.start_line,
                            &mut outline_cache,
                        )
                        .map(|i| i.span)
                        .unwrap_or(callee_def.span);
                    let key = (
                        callee_doc.rel_path.clone(),
                        display.clone(),
                        callee_span.start_line,
                    );
                    if !seen.insert(key) {
                        continue;
                    }
                    let tier = classify_workspace_file(&self.workdir, &callee_doc.rel_path);
                    let excerpt = line_excerpt(&self.workdir, doc, &occ.range);
                    ranked.push((
                        line,
                        tier,
                        CallEdge {
                            symbol: display,
                            qualified_name: info
                                .map(|i| i.enclosing_symbol.clone())
                                .filter(|s| !s.is_empty()),
                            kind,
                            path: callee_doc.rel_path.clone(),
                            span: callee_span,
                            call_line: line,
                            excerpt,
                        },
                    ));
                }
            }
        }

        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.path.cmp(&b.2.path))
        });
        let total = ranked.len();
        let kept = limit.max(1).min(total);
        let callees: Vec<CallEdge> = ranked.into_iter().take(kept).map(|(_, _, e)| e).collect();
        let provenance = self.provenance_for_docs(&touched_docs);

        ScipLookup::Found(CalleesResult {
            target: target.to_string(),
            callees,
            truncated_count: total.saturating_sub(kept),
            provenance,
            warnings,
        })
    }

    /// Transitive blast-radius lookup via BFS over SCIP callers.
    pub fn impact(&self, target: &str, max_depth: usize, limit: usize) -> ScipLookup<ImpactResult> {
        let depth_cap = max_depth.clamp(1, 5);
        let (target_symbols, doc_hint) = match self.resolve_symbols_or_location(target) {
            Some(resolved) => resolved,
            None => return ScipLookup::NotIndexed,
        };
        if target_symbols.is_empty() {
            return ScipLookup::Found(ImpactResult {
                target: target.to_string(),
                max_depth: depth_cap,
                affected: Vec::new(),
                affected_files: Vec::new(),
                truncated_count: 0,
                provenance: Provenance::Scip,
                warnings: Vec::new(),
            });
        }

        let excludes = workspace_excludes(&self.workdir);
        let mut outline_cache: HashMap<String, Option<Vec<OutlineItem>>> = HashMap::new();
        let mut touched_docs: HashSet<usize> = HashSet::new();
        struct ImpactQueueItem {
            symbols: Vec<String>,
            doc_hint: Option<usize>,
            depth: usize,
            via: Vec<String>,
        }
        let mut queue: std::collections::VecDeque<ImpactQueueItem> =
            std::collections::VecDeque::new();
        let mut visited_syms: HashSet<String> = target_symbols.iter().cloned().collect();
        let mut seen_affected: HashSet<(String, String, usize)> = HashSet::new();
        let mut ranked: Vec<(usize, FileTier, ImpactEntry)> = Vec::new();
        let mut file_set: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

        queue.push_back(ImpactQueueItem {
            symbols: target_symbols.clone(),
            doc_hint,
            depth: 0,
            via: vec![target.to_string()],
        });

        while let Some(ImpactQueueItem {
            symbols: syms,
            doc_hint: hint,
            depth,
            via,
        }) = queue.pop_front()
        {
            if depth >= depth_cap {
                continue;
            }
            let (callers, _) = self.direct_callers_for_symbols(
                &syms,
                hint,
                &excludes,
                &mut outline_cache,
                &mut touched_docs,
            );
            for (tier, edge, caller_scip_sym) in callers {
                let label = edge
                    .qualified_name
                    .clone()
                    .unwrap_or_else(|| edge.symbol.clone());
                let key = (edge.path.clone(), label.clone(), edge.span.start_line);
                if !seen_affected.insert(key) {
                    continue;
                }
                let mut chain = Vec::with_capacity(via.len() + 1);
                chain.push(label);
                chain.extend(via.iter().cloned());
                file_set.insert(edge.path.clone());
                ranked.push((
                    depth + 1,
                    tier,
                    ImpactEntry {
                        symbol: edge.symbol.clone(),
                        qualified_name: edge.qualified_name.clone(),
                        kind: edge.kind,
                        path: edge.path.clone(),
                        span: edge.span,
                        depth: depth + 1,
                        via: chain.clone(),
                    },
                ));
                if depth + 1 < depth_cap {
                    if let Some(next_sym) = caller_scip_sym {
                        if visited_syms.insert(next_sym.clone()) {
                            queue.push_back(ImpactQueueItem {
                                symbols: vec![next_sym],
                                doc_hint: None,
                                depth: depth + 1,
                                via: chain,
                            });
                        }
                    }
                }
            }
        }

        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.path.cmp(&b.2.path))
                .then_with(|| a.2.span.start_line.cmp(&b.2.span.start_line))
        });
        let total = ranked.len();
        let kept = limit.max(1).min(total);
        let affected: Vec<ImpactEntry> = ranked.into_iter().take(kept).map(|(_, _, e)| e).collect();
        let provenance = self.provenance_for_docs(&touched_docs);
        let warnings = if total <= 1 {
            let short = target_symbols
                .first()
                .map(|s| strip_descriptor_suffix(symbol_identifier_name(s)))
                .unwrap_or(target);
            scan_workspace_string_dispatch(&self.workdir, short, MAX_WARNINGS)
        } else {
            Vec::new()
        };

        ScipLookup::Found(ImpactResult {
            target: target.to_string(),
            max_depth: depth_cap,
            affected,
            affected_files: file_set.into_iter().collect(),
            truncated_count: total.saturating_sub(kept),
            provenance,
            warnings,
        })
    }

    fn resolve_symbols_or_location(&self, target: &str) -> Option<(Vec<String>, Option<usize>)> {
        match parse_location_target(target) {
            Some((path, line, col)) => {
                let doc = self.find_doc(&path)?;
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
                match best {
                    Some((_, occ)) => Some((vec![occ.symbol.clone()], doc_id)),
                    None => Some((Vec::new(), doc_id)),
                }
            }
            None => Some((self.resolve_target_symbols(target), None)),
        }
    }

    fn find_definition_doc(&self, symbol: &str) -> Option<(&LoadedDoc, &ScipOccurrenceEntry)> {
        let doc_ids = self.docs_for_symbol(symbol, None);
        for doc_id in doc_ids {
            let Some(doc) = self.docs.get(doc_id) else {
                continue;
            };
            if let Some(def) = doc.definitions.iter().find(|occ| occ.symbol == symbol) {
                return Some((doc, def));
            }
        }
        None
    }

    fn provenance_for_docs(&self, touched_docs: &HashSet<usize>) -> Provenance {
        let any_stale = touched_docs
            .iter()
            .filter_map(|doc_id| self.docs.get(*doc_id))
            .any(|doc| doc_is_stale(doc, &self.workdir));
        if any_stale {
            Provenance::ScipStale
        } else {
            Provenance::Scip
        }
    }

    fn direct_callers_for_symbols(
        &self,
        target_symbols: &[String],
        doc_hint: Option<usize>,
        excludes: &[String],
        outline_cache: &mut HashMap<String, Option<Vec<OutlineItem>>>,
        touched_docs: &mut HashSet<usize>,
    ) -> (Vec<(FileTier, CallEdge, Option<String>)>, usize) {
        let target_set: HashSet<&str> = target_symbols.iter().map(String::as_str).collect();
        let mut ranked: Vec<(FileTier, CallEdge, Option<String>)> = Vec::new();
        let mut seen: HashSet<(String, String, usize)> = HashSet::new();

        for target_symbol in target_symbols {
            let doc_ids = self.docs_for_symbol(target_symbol, doc_hint);
            for doc_id in doc_ids {
                let Some(doc) = self.docs.get(doc_id) else {
                    continue;
                };
                if is_excluded(&doc.rel_path, excludes) {
                    continue;
                }
                touched_docs.insert(doc_id);
                let target_def_lines: HashSet<usize> = doc
                    .definitions
                    .iter()
                    .filter(|d| target_set.contains(d.symbol.as_str()))
                    .map(|d| d.span.start_line)
                    .collect();

                for occ in &doc.occurrences {
                    if occ.symbol != *target_symbol || occ.roles.is_definition() {
                        continue;
                    }
                    let line = occ.span.start_line;
                    if target_def_lines.contains(&line) {
                        continue;
                    }
                    let Some(caller) = self.enclosing_item_in_doc(doc, line, outline_cache) else {
                        continue;
                    };
                    if target_def_lines.contains(&caller.span.start_line) {
                        continue;
                    }
                    let caller_key = (
                        doc.rel_path.clone(),
                        caller
                            .qualified_name
                            .clone()
                            .unwrap_or_else(|| caller.name.clone()),
                        caller.span.start_line,
                    );
                    if !seen.insert(caller_key) {
                        continue;
                    }
                    let caller_scip_sym = doc
                        .definitions
                        .iter()
                        .find(|d| d.span.start_line == caller.span.start_line)
                        .map(|d| d.symbol.clone());
                    let tier = classify_workspace_file(&self.workdir, &doc.rel_path);
                    let excerpt = line_excerpt(&self.workdir, doc, &occ.range);
                    ranked.push((
                        tier,
                        CallEdge {
                            symbol: caller.name,
                            qualified_name: caller.qualified_name,
                            kind: caller.kind,
                            path: doc.rel_path.clone(),
                            span: caller.span,
                            call_line: line,
                            excerpt,
                        },
                        caller_scip_sym,
                    ));
                }
            }
        }

        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.path.cmp(&b.1.path))
                .then_with(|| a.1.call_line.cmp(&b.1.call_line))
        });
        let total = ranked.len();
        (ranked, total)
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
