use std::path::Path;

use anyhow::Result;

use super::super::corpus::{classify_file, classify_path, FileTier};
use super::super::dynamic_dispatch::{scan_workspace_string_dispatch, MAX_WARNINGS};
use super::super::files::{list_workspace_files, slice_utf8_safe, MAX_WORKSPACE_FILES};
use super::super::model::*;
use tree_sitter::Tree;

use super::extract::extract_outline;
use super::lang::compiled_queries;
use super::lang::language_for_path;
use super::ops::{
    capture_text, enclosing_symbol_at_line, find_identifier_refs, identifier_at, node_line_span,
    parse_source,
};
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

/// Rank workspace files by corpus tier and cross-file reference counts so
/// central production modules rank ahead of tests and unreferenced helpers.
fn rank_repo_map_files(files: &WorkspaceFiles, allow_fixtures: bool) -> Vec<(String, usize)> {
    let mut cross_file: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut file_names: std::collections::HashMap<&str, Vec<String>> =
        std::collections::HashMap::new();
    let mut file_refs: std::collections::HashMap<&str, Vec<String>> =
        std::collections::HashMap::new();
    let mut file_tiers: std::collections::HashMap<&str, FileTier> =
        std::collections::HashMap::new();
    for (path, (lang, source, tree)) in files.paths.iter().zip(files.entries.iter()) {
        let tier = classify_file(path, Some(source));
        if !allow_fixtures && tier == FileTier::FixtureOrGenerated {
            continue;
        }
        file_tiers.insert(path.as_str(), tier);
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
    let mut ranked: Vec<(FileTier, String, usize)> = Vec::new();
    for (path, names) in &file_names {
        let tier = file_tiers.get(*path).copied().unwrap_or(FileTier::Source);
        let score: usize = names
            .iter()
            .map(|name| cross_file.get(name).copied().unwrap_or(0))
            .sum();
        ranked.push((tier, path.to_string(), score));
    }
    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.1.cmp(&b.1))
    });
    ranked
        .into_iter()
        .map(|(_, path, score)| (path, score))
        .collect()
}

/// Ranked repo map of the workspace.
pub fn map(workdir: &Path, scope: Option<&str>, limit: usize) -> Result<RepoMap> {
    let files = load_workspace_files(workdir, scope)?;
    let allow_fixtures = scope.is_some_and(|s| classify_path(s) == FileTier::FixtureOrGenerated);
    let ranked = rank_repo_map_files(&files, allow_fixtures);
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
    let mut hits: Vec<(u8, FileTier, SearchHit)> = Vec::new();
    for (path, (lang, source, tree)) in files.paths.iter().zip(files.entries.iter()) {
        let tier = classify_file(path, Some(source));
        let outline = extract_outline(*lang, source, tree);
        for item in outline {
            let rank = search_rank(&item, query);
            if let Some(rank) = rank {
                hits.push((
                    rank,
                    tier,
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
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.path.cmp(&b.2.path))
            .then_with(|| a.2.item.span.start_line.cmp(&b.2.item.span.start_line))
    });
    let total = hits.len();
    let kept = limit.max(1).min(total);
    let hits: Vec<SearchHit> = hits.into_iter().take(kept).map(|(_, _, hit)| hit).collect();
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
            let ambiguous = matches.len() > 1;
            Ok(DefResult {
                target: format!("{path}:{line}:{col}"),
                matches,
                ambiguous,
            })
        }
        DefTarget::Symbol(name) => {
            let files = load_workspace_files(workdir, None)?;
            let name = name.trim();
            let mut ranked_matches: Vec<(FileTier, DefItem)> = Vec::new();
            for (path, (lang, source, tree)) in files.paths.iter().zip(files.entries.iter()) {
                let tier = classify_file(path, Some(source));
                let outline = extract_outline(*lang, source, tree);
                for item in outline {
                    let hit = item.name == name
                        || item.qualified_name.as_deref().is_some_and(|q| {
                            q == name
                                || q.ends_with(&format!("::{name}"))
                                || q.ends_with(&format!(".{name}"))
                        });
                    if hit {
                        ranked_matches.push((
                            tier,
                            DefItem {
                                path: path.clone(),
                                item,
                                provenance: Provenance::SyntaxOnly,
                            },
                        ));
                    }
                }
            }
            ranked_matches.sort_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| a.1.path.cmp(&b.1.path))
                    .then_with(|| a.1.item.span.start_line.cmp(&b.1.item.span.start_line))
            });
            let matches: Vec<DefItem> = ranked_matches.into_iter().map(|(_, item)| item).collect();
            let ambiguous = matches.len() > 1;
            Ok(DefResult {
                target: name.to_string(),
                matches,
                ambiguous,
            })
        }
    }
}

/// Find references to a symbol across the workspace, grouped by file.
pub fn refs(workdir: &Path, target: &str, limit: usize) -> Result<RefsResult> {
    let files = load_workspace_files(workdir, None)?;
    let name = target.trim();
    let short_name = name
        .rsplit("::")
        .next()
        .and_then(|s| s.rsplit('.').next())
        .unwrap_or(name);
    let mut groups: Vec<RefFileGroup> = Vec::new();
    let mut total = 0usize;
    let mut non_def_count = 0usize;
    for (path, (lang, source, tree)) in files.paths.iter().zip(files.entries.iter()) {
        let hits = find_identifier_refs(*lang, source, tree, short_name);
        if hits.is_empty() {
            continue;
        }
        let outline = extract_outline(*lang, source, tree);
        let def_lines: std::collections::HashSet<usize> = outline
            .iter()
            .filter(|item| item.name == short_name)
            .map(|item| item.span.start_line)
            .collect();
        let lines: Vec<&str> = source.lines().collect();
        let mut occurrences = Vec::new();
        for (line, col) in hits {
            let excerpt = lines.get(line - 1).copied().unwrap_or_default();
            let enclosing_symbol = enclosing_symbol_at_line(&outline, line).map(|item| {
                item.qualified_name
                    .clone()
                    .unwrap_or_else(|| item.name.clone())
            });
            if !def_lines.contains(&line) {
                non_def_count += 1;
            }
            occurrences.push(RefOccurrence {
                path: path.clone(),
                line,
                column: col,
                excerpt: slice_utf8_safe(excerpt.trim(), 200).to_string(),
                enclosing_symbol,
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
    let warnings = if non_def_count <= 1 {
        scan_workspace_string_dispatch(workdir, short_name, MAX_WARNINGS)
    } else {
        Vec::new()
    };
    Ok(RefsResult {
        target: name.to_string(),
        groups,
        truncated_count,
        provenance: Provenance::SyntaxOnly,
        matched_symbols: Vec::new(),
        warnings,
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

struct ParsedWorkspaceFile {
    path: String,
    lang: BundledLanguage,
    tier: FileTier,
    source: String,
    tree: Tree,
    outline: Vec<OutlineItem>,
}

fn load_parsed_workspace(workdir: &Path) -> Result<Vec<ParsedWorkspaceFile>> {
    let files = load_workspace_files(workdir, None)?;
    let mut out = Vec::with_capacity(files.entries.len());
    for (path, (lang, source, tree)) in files.paths.into_iter().zip(files.entries.into_iter()) {
        let tier = classify_file(&path, Some(&source));
        let outline = extract_outline(lang, &source, &tree);
        out.push(ParsedWorkspaceFile {
            path,
            lang,
            tier,
            source,
            tree,
            outline,
        });
    }
    Ok(out)
}

fn short_symbol_name(target: &str) -> &str {
    let trimmed = target.trim();
    trimmed
        .rsplit("::")
        .next()
        .and_then(|s| s.rsplit('.').next())
        .unwrap_or(trimmed)
}

fn direct_callers_in_parsed(
    files: &[ParsedWorkspaceFile],
    target: &str,
) -> Vec<(FileTier, CallEdge)> {
    let short_name = short_symbol_name(target);
    let mut edges: Vec<(FileTier, CallEdge)> = Vec::new();
    let mut seen: std::collections::HashSet<(String, String, usize)> =
        std::collections::HashSet::new();

    for file in files {
        let hits = find_identifier_refs(file.lang, &file.source, &file.tree, short_name);
        if hits.is_empty() {
            continue;
        }
        let target_def_spans: Vec<LineSpan> = file
            .outline
            .iter()
            .filter(|item| {
                item.name == short_name || item.qualified_name.as_deref() == Some(target.trim())
            })
            .map(|item| item.span)
            .collect();
        let lines: Vec<&str> = file.source.lines().collect();

        for (line, _col) in hits {
            // Skip occurrences on the target's own declaration line.
            if target_def_spans.iter().any(|span| span.start_line == line) {
                continue;
            }
            let Some(caller) = enclosing_symbol_at_line(&file.outline, line) else {
                continue;
            };
            // Skip self-reference inside the target's own definition body.
            if caller.name == short_name && target_def_spans.contains(&caller.span) {
                continue;
            }
            let caller_key = (
                file.path.clone(),
                caller
                    .qualified_name
                    .clone()
                    .unwrap_or_else(|| caller.name.clone()),
                caller.span.start_line,
            );
            if !seen.insert(caller_key) {
                continue;
            }
            let excerpt = lines
                .get(line.saturating_sub(1))
                .copied()
                .unwrap_or_default();
            edges.push((
                file.tier,
                CallEdge {
                    symbol: caller.name.clone(),
                    qualified_name: caller.qualified_name.clone(),
                    kind: caller.kind,
                    path: file.path.clone(),
                    span: caller.span,
                    call_line: line,
                    excerpt: slice_utf8_safe(excerpt.trim(), 200).to_string(),
                },
            ));
        }
    }

    edges.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.path.cmp(&b.1.path))
            .then_with(|| a.1.call_line.cmp(&b.1.call_line))
    });
    edges
}

/// Direct enclosing callers of a symbol across the workspace (Tree-sitter fallback).
pub fn callers(workdir: &Path, target: &str, limit: usize) -> Result<CallersResult> {
    let files = load_parsed_workspace(workdir)?;
    let ranked = direct_callers_in_parsed(&files, target);
    let total = ranked.len();
    let kept = limit.max(1).min(total);
    let callers: Vec<CallEdge> = ranked.into_iter().take(kept).map(|(_, e)| e).collect();
    let warnings = if total <= 1 {
        scan_workspace_string_dispatch(workdir, short_symbol_name(target), MAX_WARNINGS)
    } else {
        Vec::new()
    };
    Ok(CallersResult {
        target: target.trim().to_string(),
        callers,
        truncated_count: total.saturating_sub(kept),
        provenance: Provenance::SyntaxOnly,
        matched_symbols: Vec::new(),
        warnings,
    })
}

/// Direct workspace symbols referenced from inside `target`'s body (Tree-sitter fallback).
pub fn callees(workdir: &Path, target: &str, limit: usize) -> Result<CalleesResult> {
    let files = load_parsed_workspace(workdir)?;
    let trimmed = target.trim();
    let short_name = short_symbol_name(trimmed);

    // Build lookup of known workspace definitions by short name.
    let mut def_index: std::collections::HashMap<&str, Vec<(&ParsedWorkspaceFile, &OutlineItem)>> =
        std::collections::HashMap::new();
    for file in &files {
        for item in &file.outline {
            def_index
                .entry(item.name.as_str())
                .or_default()
                .push((file, item));
        }
    }

    let mut target_defs: Vec<(&ParsedWorkspaceFile, &OutlineItem)> = Vec::new();
    for file in &files {
        for item in &file.outline {
            let matches = item.name == trimmed
                || item.qualified_name.as_deref() == Some(trimmed)
                || item.qualified_name.as_deref().is_some_and(|q| {
                    q.ends_with(&format!("::{trimmed}")) || q.ends_with(&format!(".{trimmed}"))
                })
                || item.name == short_name;
            if matches {
                target_defs.push((file, item));
            }
        }
    }
    target_defs.sort_by(|a, b| {
        a.0.tier
            .cmp(&b.0.tier)
            .then_with(|| a.0.path.cmp(&b.0.path))
    });

    let mut ranked: Vec<(usize, FileTier, CallEdge)> = Vec::new();
    let mut seen: std::collections::HashSet<(String, String, usize)> =
        std::collections::HashSet::new();
    let mut warnings: Vec<DynamicDispatchWarning> = Vec::new();

    for (def_file, def_item) in target_defs.iter().take(4) {
        if warnings.len() < MAX_WARNINGS {
            for w in crate::dynamic_dispatch::scan_body_boundaries(
                def_file.lang,
                &def_file.path,
                &def_file.source,
                def_item.span.start_line,
                def_item.span.end_line,
            ) {
                if warnings.len() < MAX_WARNINGS {
                    warnings.push(w);
                }
            }
        }
        let Some(queries) = compiled_queries(def_file.lang) else {
            continue;
        };
        let Some(ref_idx) = queries::capture_index(queries, queries::QueryWhich::Refs, "ref.name")
        else {
            continue;
        };
        let lines: Vec<&str> = def_file.source.lines().collect();
        for (_pattern_index, captures) in queries::run_matches(
            queries,
            queries::QueryWhich::Refs,
            def_file.tree.root_node(),
            def_file.source.as_bytes(),
        ) {
            for cap in captures {
                if cap.index != ref_idx {
                    continue;
                }
                let line = cap.node.start_position().row + 1;
                if line < def_item.span.start_line || line > def_item.span.end_line {
                    continue;
                }
                let Ok(ident) = cap.node.utf8_text(def_file.source.as_bytes()) else {
                    continue;
                };
                if ident == def_item.name || ident == short_name {
                    continue;
                }
                let Some(candidates) = def_index.get(ident) else {
                    continue;
                };
                // Pick best matching workspace definition (prefer callable + Source tier).
                let best = candidates
                    .iter()
                    .filter(|(cfile, citem)| {
                        !(cfile.path == def_file.path
                            && citem.span.start_line == def_item.span.start_line)
                    })
                    .min_by_key(|(cfile, citem)| {
                        (
                            cfile.tier,
                            usize::from(!citem.kind.is_callable()),
                            cfile.path.as_str(),
                            citem.span.start_line,
                        )
                    });
                let Some((callee_file, callee_item)) = best else {
                    continue;
                };
                let key = (
                    callee_file.path.clone(),
                    callee_item
                        .qualified_name
                        .clone()
                        .unwrap_or_else(|| callee_item.name.clone()),
                    callee_item.span.start_line,
                );
                if !seen.insert(key) {
                    continue;
                }
                let excerpt = lines
                    .get(line.saturating_sub(1))
                    .copied()
                    .unwrap_or_default();
                ranked.push((
                    line,
                    callee_file.tier,
                    CallEdge {
                        symbol: callee_item.name.clone(),
                        qualified_name: callee_item.qualified_name.clone(),
                        kind: callee_item.kind,
                        path: callee_file.path.clone(),
                        span: callee_item.span,
                        call_line: line,
                        excerpt: slice_utf8_safe(excerpt.trim(), 200).to_string(),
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
    Ok(CalleesResult {
        target: trimmed.to_string(),
        callees,
        truncated_count: total.saturating_sub(kept),
        provenance: Provenance::SyntaxOnly,
        warnings,
    })
}

/// Transitive blast-radius lookup via BFS over direct callers (Tree-sitter fallback).
pub fn impact(
    workdir: &Path,
    target: &str,
    max_depth: usize,
    limit: usize,
) -> Result<ImpactResult> {
    let files = load_parsed_workspace(workdir)?;
    let depth_cap = max_depth.clamp(1, 5);
    let trimmed = target.trim();

    let mut queue: std::collections::VecDeque<(String, usize, Vec<String>)> =
        std::collections::VecDeque::new();
    let mut visited_targets: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut seen_affected: std::collections::HashSet<(String, String, usize)> =
        std::collections::HashSet::new();
    let mut ranked: Vec<(usize, FileTier, ImpactEntry)> = Vec::new();
    let mut file_set: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    let seed_name = short_symbol_name(trimmed).to_string();
    visited_targets.insert(seed_name.clone());
    queue.push_back((trimmed.to_string(), 0, vec![trimmed.to_string()]));

    while let Some((current, depth, via)) = queue.pop_front() {
        if depth >= depth_cap {
            continue;
        }
        for (tier, edge) in direct_callers_in_parsed(&files, &current) {
            let label = edge
                .qualified_name
                .clone()
                .unwrap_or_else(|| edge.symbol.clone());
            let key = (edge.path.clone(), label.clone(), edge.span.start_line);
            if !seen_affected.insert(key) {
                continue;
            }
            let mut chain = Vec::with_capacity(via.len() + 1);
            chain.push(label.clone());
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
            if depth + 1 < depth_cap && visited_targets.insert(edge.symbol.clone()) {
                queue.push_back((edge.symbol, depth + 1, chain));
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
    let warnings = if total <= 1 {
        scan_workspace_string_dispatch(workdir, short_symbol_name(trimmed), MAX_WARNINGS)
    } else {
        Vec::new()
    };

    Ok(ImpactResult {
        target: trimmed.to_string(),
        max_depth: depth_cap,
        affected,
        affected_files: file_set.into_iter().collect(),
        truncated_count: total.saturating_sub(kept),
        provenance: Provenance::SyntaxOnly,
        warnings,
    })
}
