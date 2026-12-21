use std::path::Path;

use anyhow::Result;

use super::super::files::{list_workspace_files, slice_utf8_safe, MAX_WORKSPACE_FILES};
use super::super::model::*;
use tree_sitter::Tree;

use super::extract::extract_outline;
use super::lang::compiled_queries;
use super::lang::language_for_path;
use super::ops::{capture_text, find_identifier_refs, identifier_at, node_line_span, parse_source};
use super::{parse_file, queries, BundledLanguage};

/// Per-file parse cache for one workspace query.
struct WorkspaceFiles {
    paths: Vec<String>,
    entries: Vec<(BundledLanguage, String, Tree)>,
}

fn load_workspace_files(workdir: &Path, scope: Option<&str>) -> Result<WorkspaceFiles> {
    let paths = list_workspace_files(workdir, scope, MAX_WORKSPACE_FILES)?;
    let mut entries = Vec::new();
    for path in &paths {
        if let Ok((_path, source, tree)) = parse_file(workdir, path) {
            if let Some(lang) = language_for_path(path) {
                entries.push((lang, source, tree));
            }
        }
    }
    Ok(WorkspaceFiles { paths, entries })
}

/// Rank workspace files by cross-file reference counts so central modules
/// rank ahead of unreferenced helpers.
fn rank_repo_map_files(files: &WorkspaceFiles) -> Vec<(String, usize)> {
    let mut cross_file: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut file_names: std::collections::HashMap<&str, Vec<String>> =
        std::collections::HashMap::new();
    let mut file_refs: std::collections::HashMap<&str, Vec<String>> =
        std::collections::HashMap::new();
    for (path, (lang, source, tree)) in files.paths.iter().zip(files.entries.iter()) {
        let outline = extract_outline(*lang, source, tree);
        let names: Vec<String> = outline.iter().map(|item| item.name.clone()).collect();
        file_names.insert(path.as_str(), names);
        let mut refs = Vec::new();
        let Some(queries) = compiled_queries(*lang) else {
            continue;
        };
        for (_pattern_index, captures) in queries::run_matches(
            queries,
            queries::QueryWhich::Refs,
            tree.root_node(),
            source.as_bytes(),
        ) {
            for cap in captures {
                if let Ok(text) = cap.node.utf8_text(source.as_bytes()) {
                    refs.push(text.to_string());
                }
            }
        }
        file_refs.insert(path.as_str(), refs);
    }
    for (path, names) in &file_names {
        let refs = file_refs.get(*path).map(Vec::as_slice).unwrap_or(&[]);
        for name in names {
            let count = refs
                .iter()
                .filter(|other| other.as_str() == name.as_str())
                .count()
                .saturating_sub(1);
            if count > 0 {
                cross_file
                    .entry(name.clone())
                    .and_modify(|total| *total += count)
                    .or_insert(count);
            }
        }
    }
    let mut ranked: Vec<(String, usize)> = Vec::new();
    for (path, names) in &file_names {
        let score: usize = names
            .iter()
            .map(|name| cross_file.get(name).copied().unwrap_or(0))
            .sum();
        ranked.push((path.to_string(), score));
    }
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked
}

/// Ranked repo map of the workspace.
pub fn map(workdir: &Path, scope: Option<&str>, limit: usize) -> Result<RepoMap> {
    let files = load_workspace_files(workdir, scope)?;
    let ranked = rank_repo_map_files(&files);
    let mut map_files = Vec::new();
    let mut used_items = 0usize;
    for (path, _score) in &ranked {
        let index = match files.paths.iter().position(|p| p == path) {
            Some(index) => index,
            None => continue,
        };
        let (lang, source, tree) = &files.entries[index];
        let items = extract_outline(*lang, source, tree);
        if items.is_empty() {
            continue;
        }
        map_files.push(RepoMapFile {
            path: path.clone(),
            items: items.clone(),
        });
        used_items += items.len();
        if used_items >= limit.max(1) {
            break;
        }
    }
    let truncated_count = ranked.len().saturating_sub(map_files.len());
    Ok(RepoMap {
        files: map_files,
        truncated_count,
    })
}

/// Search ranked definitions by name.
pub fn search(workdir: &Path, query: &str, limit: usize) -> Result<SearchResult> {
    let files = load_workspace_files(workdir, None)?;
    let query = query.trim();
    let mut hits: Vec<(u8, SearchHit)> = Vec::new();
    for (path, (lang, source, tree)) in files.paths.iter().zip(files.entries.iter()) {
        let outline = extract_outline(*lang, source, tree);
        for item in outline {
            let rank = search_rank(&item, query);
            if let Some(rank) = rank {
                hits.push((
                    rank,
                    SearchHit {
                        path: path.clone(),
                        item,
                        provenance: Provenance::SyntaxOnly,
                    },
                ));
            }
        }
    }
    hits.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.path.cmp(&b.1.path))
            .then_with(|| a.1.item.span.start_line.cmp(&b.1.item.span.start_line))
    });
    let total = hits.len();
    let kept = limit.max(1).min(total);
    let hits: Vec<SearchHit> = hits.into_iter().take(kept).map(|(_, hit)| hit).collect();
    Ok(SearchResult {
        query: query.to_string(),
        truncated_count: total.saturating_sub(hits.len()),
        hits,
    })
}

/// Rank quality for a search hit: exact > qualified suffix > substring.
fn search_rank(item: &OutlineItem, query: &str) -> Option<u8> {
    if item.name == query {
        return Some(0);
    }
    if item.qualified_name.as_deref().is_some_and(|q| {
        q == query || q.ends_with(&format!("::{query}")) || q.ends_with(&format!(".{query}"))
    }) {
        return Some(1);
    }
    if item.name.to_lowercase().contains(&query.to_lowercase()) {
        return Some(2);
    }
    None
}

/// Resolve a `def` target to syntax-level definitions.
pub fn def(workdir: &Path, target: &DefTarget) -> Result<DefResult> {
    match target {
        DefTarget::Location { path, line, col } => {
            let (path, source, tree, lang) = parse_source(workdir, path)?;
            let identifier = identifier_at(lang, &source, &tree, *line, *col)
                .ok_or_else(|| anyhow::anyhow!("{path}:{line}:{col}: no identifier at cursor"))?;
            let outline = extract_outline(lang, &source, &tree);
            let matches: Vec<DefItem> = outline
                .into_iter()
                .filter(|item| item.name == identifier)
                .map(|item| DefItem {
                    path: path.clone(),
                    item,
                    provenance: Provenance::SyntaxOnly,
                })
                .collect();
            Ok(DefResult {
                target: format!("{path}:{line}:{col}"),
                matches,
            })
        }
        DefTarget::Symbol(name) => {
            let files = load_workspace_files(workdir, None)?;
            let name = name.trim();
            let mut matches = Vec::new();
            for (path, (lang, source, tree)) in files.paths.iter().zip(files.entries.iter()) {
                let outline = extract_outline(*lang, source, tree);
                for item in outline {
                    let hit = item.name == name
                        || item.qualified_name.as_deref().is_some_and(|q| {
                            q == name
                                || q.ends_with(&format!("::{name}"))
                                || q.ends_with(&format!(".{name}"))
                        });
                    if hit {
                        matches.push(DefItem {
                            path: path.clone(),
                            item,
                            provenance: Provenance::SyntaxOnly,
                        });
                    }
                }
            }
            matches.sort_by(|a, b| {
                a.path
                    .cmp(&b.path)
                    .then_with(|| a.item.span.start_line.cmp(&b.item.span.start_line))
            });
            Ok(DefResult {
                target: name.to_string(),
                matches,
            })
        }
    }
}

/// Find references to a symbol across the workspace, grouped by file.
pub fn refs(workdir: &Path, target: &str, limit: usize) -> Result<RefsResult> {
    let files = load_workspace_files(workdir, None)?;
    let name = target.trim();
    let mut groups: Vec<RefFileGroup> = Vec::new();
    let mut total = 0usize;
    for (path, (lang, source, tree)) in files.paths.iter().zip(files.entries.iter()) {
        let hits = find_identifier_refs(*lang, source, tree, name);
        if hits.is_empty() {
            continue;
        }
        let lines: Vec<&str> = source.lines().collect();
        let mut occurrences = Vec::new();
        for (line, col) in hits {
            let excerpt = lines.get(line - 1).copied().unwrap_or_default();
            occurrences.push(RefOccurrence {
                path: path.clone(),
                line,
                column: col,
                excerpt: slice_utf8_safe(excerpt.trim(), 200).to_string(),
            });
        }
        total += occurrences.len();
        groups.push(RefFileGroup {
            path: path.clone(),
            occurrences,
        });
    }
    groups.sort_by(|a, b| a.path.cmp(&b.path));
    let mut truncated_count = 0usize;
    if total > limit.max(1) {
        let mut remaining = limit.max(1);
        for group in &mut groups {
            if group.occurrences.len() > remaining {
                truncated_count += group.occurrences.len() - remaining;
                group.occurrences.truncate(remaining);
                remaining = 0;
            } else {
                remaining -= group.occurrences.len();
            }
        }
        groups.retain(|group| !group.occurrences.is_empty());
    }
    Ok(RefsResult {
        target: name.to_string(),
        groups,
        truncated_count,
        provenance: Provenance::SyntaxOnly,
    })
}

/// Bidirectional structural impl/inheritance lookup.
pub fn impls(workdir: &Path, target: &str, limit: usize) -> Result<ImplsResult> {
    let files = load_workspace_files(workdir, None)?;
    let name = target.trim();
    let mut entries: Vec<ImplEntry> = Vec::new();
    for (path, (lang, source, tree)) in files.paths.iter().zip(files.entries.iter()) {
        let Some(queries) = queries::compiled(*lang).ok() else {
            continue;
        };
        for (_pattern_index, captures) in queries::run_matches(
            queries,
            queries::QueryWhich::Impls,
            tree.root_node(),
            source.as_bytes(),
        ) {
            let subject = capture_text(
                &captures,
                queries,
                queries::QueryWhich::Impls,
                "impl.subject",
                source,
            );
            let target_name = capture_text(
                &captures,
                queries,
                queries::QueryWhich::Impls,
                "impl.target",
                source,
            );
            let item = capture_text(
                &captures,
                queries,
                queries::QueryWhich::Impls,
                "impl.node",
                source,
            );
            if subject.is_empty() || target_name.is_empty() {
                continue;
            }
            let relevant = subject == name || target_name == name;
            if !relevant {
                continue;
            }
            let (start_line, end_line) = node_line_span(&captures, queries);
            entries.push(ImplEntry {
                path: path.clone(),
                subject,
                target: target_name,
                span: LineSpan {
                    start_line,
                    end_line,
                },
                signature: slice_utf8_safe(item.trim(), 200).to_string(),
            });
        }
    }
    entries.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.span.start_line.cmp(&b.span.start_line))
    });
    let total = entries.len();
    let kept = limit.max(1).min(total);
    let entries: Vec<ImplEntry> = entries.into_iter().take(kept).collect();
    Ok(ImplsResult {
        target: name.to_string(),
        truncated_count: total.saturating_sub(entries.len()),
        entries,
        provenance: Provenance::SyntaxOnly,
    })
}
