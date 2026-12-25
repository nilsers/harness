//! One-shot bundled context exploration (`explore`): extracts symbol terms from
//! a query, resolves top definitions, expands 1–2 hops of callers/callees, and
//! returns call paths plus budget-capped source slices grouped by file.

use std::collections::{HashMap, HashSet};

use anyhow::Result;

use crate::corpus::{classify_workspace_file, FileTier};
use crate::dynamic_dispatch::{scan_body_boundaries, MAX_WARNINGS};
use crate::files::{read_workspace_file, MAX_PARSE_FILE_BYTES};
use crate::model::{
    DynamicDispatchWarning, ExploreEdge, ExploreFileGroup, ExploreResult, Provenance, ShowSelector,
    SymbolSlice,
};
use crate::treesitter::language_for_path;
use crate::CodeWorkspace;

const DEFAULT_MAX_LINES: usize = 240;
const MIN_MAX_LINES: usize = 20;
const MAX_MAX_LINES: usize = 1000;
const MAX_SEEDS: usize = 6;
const MAX_EXPAND_SEEDS: usize = 3;
const MAX_EDGES: usize = 30;

const STOPWORDS: &[&str] = &[
    "a",
    "about",
    "after",
    "all",
    "an",
    "and",
    "any",
    "are",
    "as",
    "at",
    "be",
    "because",
    "been",
    "before",
    "between",
    "break",
    "breaks",
    "but",
    "by",
    "call",
    "called",
    "caller",
    "callers",
    "calling",
    "calls",
    "can",
    "change",
    "changed",
    "changes",
    "changing",
    "class",
    "code",
    "could",
    "do",
    "does",
    "doing",
    "done",
    "each",
    "file",
    "files",
    "find",
    "flow",
    "for",
    "from",
    "func",
    "function",
    "functions",
    "get",
    "happen",
    "happens",
    "has",
    "have",
    "here",
    "how",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "like",
    "list",
    "method",
    "methods",
    "module",
    "more",
    "not",
    "of",
    "on",
    "one",
    "only",
    "or",
    "our",
    "out",
    "path",
    "reach",
    "reaches",
    "read",
    "related",
    "run",
    "runs",
    "see",
    "set",
    "should",
    "show",
    "some",
    "struct",
    "symbol",
    "symbols",
    "that",
    "the",
    "their",
    "them",
    "then",
    "there",
    "these",
    "this",
    "those",
    "through",
    "to",
    "trait",
    "type",
    "up",
    "use",
    "used",
    "uses",
    "using",
    "what",
    "when",
    "where",
    "which",
    "who",
    "why",
    "will",
    "with",
    "work",
    "works",
    "would",
];

fn push_term(raw: &str, seen: &mut HashSet<String>, terms: &mut Vec<String>) {
    if terms.len() >= 10 {
        return;
    }
    let trimmed = raw.trim_matches(|c: char| {
        !c.is_alphanumeric() && c != '_' && c != ':' && c != '.' && c != '/'
    });
    if trimmed.len() < 2 {
        return;
    }
    let lower = trimmed.to_ascii_lowercase();
    if STOPWORDS.contains(&lower.as_str()) {
        return;
    }
    if seen.insert(lower) {
        terms.push(trimmed.to_string());
    }
}

/// Extract candidate symbol search terms from a natural-language question or
/// space/comma-separated list of symbol names.
pub fn extract_query_terms(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for token in query.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | ';' | '?' | '!' | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '`'
            )
    }) {
        let cleaned =
            token.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != ':' && c != '.');
        if cleaned.len() < 2 {
            continue;
        }
        // Preserve qualified forms (`Foo::bar`, `foo.bar`) AND emit their parts.
        if cleaned.contains("::") {
            push_term(cleaned, &mut seen, &mut terms);
            for part in cleaned.split("::") {
                push_term(part, &mut seen, &mut terms);
            }
        } else if cleaned.contains('.') {
            push_term(cleaned, &mut seen, &mut terms);
            for part in cleaned.split('.') {
                push_term(part, &mut seen, &mut terms);
            }
        } else {
            push_term(cleaned, &mut seen, &mut terms);
        }
        if terms.len() >= 10 {
            break;
        }
    }

    terms.truncate(10);
    terms
}

#[derive(Debug, Clone)]
struct CandidateSymbol {
    path: String,
    name: String,
    qualified_name: Option<String>,
    start_line: usize,
    end_line: usize,
    score: i32,
    tier: FileTier,
}

/// Run a bundled one-shot exploration for `query`: resolve seed definitions,
/// expand callers/callees up to `depth` hops, and return call edges plus
/// budget-capped source slices grouped by file.
pub fn explore(
    workspace: &CodeWorkspace,
    query: &str,
    max_lines: usize,
    depth: usize,
) -> Result<ExploreResult> {
    let trimmed = query.trim();
    let budget = if max_lines == 0 {
        DEFAULT_MAX_LINES
    } else {
        max_lines.clamp(MIN_MAX_LINES, MAX_MAX_LINES)
    };
    let expand_depth = depth.min(2);
    let extracted_terms = extract_query_terms(trimmed);

    if extracted_terms.is_empty() {
        return Ok(ExploreResult {
            query: trimmed.to_string(),
            extracted_terms,
            call_edges: Vec::new(),
            files: Vec::new(),
            omitted_symbols: 0,
            provenance: Provenance::SyntaxOnly,
            warnings: Vec::new(),
        });
    }

    let mut provenance = Provenance::SyntaxOnly;
    let mut seed_map: HashMap<(String, usize), CandidateSymbol> = HashMap::new();

    for term in &extracted_terms {
        let search_res = workspace.search(term, 15)?;
        let term_lower = term.to_ascii_lowercase();
        for hit in search_res.hits {
            provenance = merge_provenance(provenance, hit.provenance);
            let tier = classify_workspace_file(workspace.workdir(), &hit.path);
            let match_score = if hit.item.name.eq_ignore_ascii_case(term) {
                30
            } else if hit
                .item
                .qualified_name
                .as_deref()
                .is_some_and(|q| q.eq_ignore_ascii_case(term))
            {
                28
            } else if hit.item.name.to_ascii_lowercase().ends_with(&term_lower) {
                18
            } else {
                10
            };
            let tier_penalty = match tier {
                FileTier::Source => 0,
                FileTier::Test => -8,
                FileTier::FixtureOrGenerated => -20,
            };
            let key = (hit.path.clone(), hit.item.span.start_line);
            seed_map
                .entry(key)
                .and_modify(|existing| {
                    existing.score += match_score;
                })
                .or_insert(CandidateSymbol {
                    path: hit.path,
                    name: hit.item.name,
                    qualified_name: hit.item.qualified_name,
                    start_line: hit.item.span.start_line,
                    end_line: hit.item.span.end_line,
                    score: match_score + tier_penalty,
                    tier,
                });
        }
    }

    let mut seeds: Vec<CandidateSymbol> = seed_map.into_values().collect();
    seeds.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.tier.cmp(&b.tier))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.start_line.cmp(&b.start_line))
    });
    seeds.truncate(MAX_SEEDS);

    let mut call_edges: Vec<ExploreEdge> = Vec::new();
    let mut seen_edges: HashSet<(String, String, String, usize)> = HashSet::new();
    let mut neighbors: Vec<CandidateSymbol> = Vec::new();
    let mut seen_candidates: HashSet<(String, usize)> = seeds
        .iter()
        .map(|s| (s.path.clone(), s.start_line))
        .collect();
    let mut warnings: Vec<DynamicDispatchWarning> = Vec::new();
    let mut seen_warnings: HashSet<(String, usize, String)> = HashSet::new();

    if expand_depth >= 1 {
        let mut hop_targets: Vec<(String, String)> = Vec::new();
        for seed in seeds.iter().take(MAX_EXPAND_SEEDS) {
            let label = seed
                .qualified_name
                .clone()
                .unwrap_or_else(|| seed.name.clone());
            let mut connected = 0usize;

            if let Ok(caller_res) = workspace.callers(&seed.name, 6) {
                provenance = merge_provenance(provenance, caller_res.provenance);
                for w in caller_res.warnings {
                    if warnings.len() < MAX_WARNINGS
                        && seen_warnings.insert((w.path.clone(), w.line, w.form.clone()))
                    {
                        warnings.push(w);
                    }
                }
                for edge in caller_res.callers {
                    connected += 1;
                    let from = edge
                        .qualified_name
                        .clone()
                        .unwrap_or_else(|| edge.symbol.clone());
                    if call_edges.len() < MAX_EDGES
                        && seen_edges.insert((
                            from.clone(),
                            label.clone(),
                            edge.path.clone(),
                            edge.call_line,
                        ))
                    {
                        call_edges.push(ExploreEdge {
                            from: from.clone(),
                            to: label.clone(),
                            path: edge.path.clone(),
                            line: edge.call_line,
                        });
                    }
                    if seen_candidates.insert((edge.path.clone(), edge.span.start_line)) {
                        let tier = classify_workspace_file(workspace.workdir(), &edge.path);
                        neighbors.push(CandidateSymbol {
                            path: edge.path,
                            name: edge.symbol.clone(),
                            qualified_name: edge.qualified_name,
                            start_line: edge.span.start_line,
                            end_line: edge.span.end_line,
                            score: 12,
                            tier,
                        });
                    }
                    if expand_depth >= 2 && hop_targets.len() < 4 {
                        hop_targets.push((edge.symbol, from));
                    }
                }
            }

            if let Ok(callee_res) = workspace.callees(&seed.name, 6) {
                provenance = merge_provenance(provenance, callee_res.provenance);
                for w in callee_res.warnings {
                    if warnings.len() < MAX_WARNINGS
                        && seen_warnings.insert((w.path.clone(), w.line, w.form.clone()))
                    {
                        warnings.push(w);
                    }
                }
                for edge in callee_res.callees {
                    connected += 1;
                    let to = edge
                        .qualified_name
                        .clone()
                        .unwrap_or_else(|| edge.symbol.clone());
                    if call_edges.len() < MAX_EDGES
                        && seen_edges.insert((
                            label.clone(),
                            to.clone(),
                            seed.path.clone(),
                            edge.call_line,
                        ))
                    {
                        call_edges.push(ExploreEdge {
                            from: label.clone(),
                            to: to.clone(),
                            path: seed.path.clone(),
                            line: edge.call_line,
                        });
                    }
                    if seen_candidates.insert((edge.path.clone(), edge.span.start_line)) {
                        let tier = classify_workspace_file(workspace.workdir(), &edge.path);
                        neighbors.push(CandidateSymbol {
                            path: edge.path,
                            name: edge.symbol.clone(),
                            qualified_name: edge.qualified_name,
                            start_line: edge.span.start_line,
                            end_line: edge.span.end_line,
                            score: 10,
                            tier,
                        });
                    }
                    if expand_depth >= 2 && hop_targets.len() < 4 {
                        hop_targets.push((edge.symbol, to));
                    }
                }
            }

            // When a seed has no static connections, check its body for dynamic dispatch.
            if connected == 0 && warnings.len() < MAX_WARNINGS {
                if let Some(lang) = language_for_path(&seed.path) {
                    if let Ok(source) =
                        read_workspace_file(workspace.workdir(), &seed.path, MAX_PARSE_FILE_BYTES)
                    {
                        for w in scan_body_boundaries(
                            lang,
                            &seed.path,
                            &source,
                            seed.start_line,
                            seed.end_line,
                        ) {
                            if warnings.len() < MAX_WARNINGS
                                && seen_warnings.insert((w.path.clone(), w.line, w.form.clone()))
                            {
                                warnings.push(w);
                            }
                        }
                    }
                }
            }
        }

        // Optional second hop of call-edge discovery.
        if expand_depth >= 2 {
            for (sym, sym_label) in hop_targets {
                if call_edges.len() >= MAX_EDGES {
                    break;
                }
                if let Ok(caller_res) = workspace.callers(&sym, 4) {
                    for edge in caller_res.callers {
                        let from = edge
                            .qualified_name
                            .clone()
                            .unwrap_or_else(|| edge.symbol.clone());
                        if call_edges.len() < MAX_EDGES
                            && seen_edges.insert((
                                from.clone(),
                                sym_label.clone(),
                                edge.path.clone(),
                                edge.call_line,
                            ))
                        {
                            call_edges.push(ExploreEdge {
                                from,
                                to: sym_label.clone(),
                                path: edge.path,
                                line: edge.call_line,
                            });
                        }
                    }
                }
            }
        }
    }

    neighbors.sort_by(|a, b| {
        a.tier
            .cmp(&b.tier)
            .then_with(|| b.score.cmp(&a.score))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.start_line.cmp(&b.start_line))
    });

    let mut ordered_candidates = seeds;
    ordered_candidates.extend(neighbors);

    // Slice symbols under the global line budget, grouping slices by file.
    let per_symbol_cap = (budget / 3).clamp(20, 80);
    let mut remaining = budget;
    let mut omitted_symbols = 0usize;
    let mut file_order: Vec<String> = Vec::new();
    let mut by_file: HashMap<String, Vec<SymbolSlice>> = HashMap::new();
    let mut sliced_keys: HashSet<(String, usize, usize)> = HashSet::new();

    for cand in ordered_candidates {
        if remaining < 4 {
            omitted_symbols += 1;
            continue;
        }
        let cap = per_symbol_cap.min(remaining);
        let slice = match workspace.show(&cand.path, &ShowSelector::Line(cand.start_line), cap) {
            Ok(slice) => slice,
            Err(_) => continue,
        };
        if !sliced_keys.insert((
            slice.path.clone(),
            slice.span.start_line,
            slice.span.end_line,
        )) {
            continue;
        }
        let used = slice.text.lines().count().max(1);
        remaining = remaining.saturating_sub(used);
        if !by_file.contains_key(&slice.path) {
            file_order.push(slice.path.clone());
        }
        by_file.entry(slice.path.clone()).or_default().push(slice);
    }

    let files: Vec<ExploreFileGroup> = file_order
        .into_iter()
        .filter_map(|path| {
            let mut slices = by_file.remove(&path)?;
            slices.sort_by_key(|s| s.span.start_line);
            Some(ExploreFileGroup { path, slices })
        })
        .collect();

    // Put production call edges ahead of test/fixture call edges.
    call_edges.sort_by(|a, b| {
        classify_workspace_file(workspace.workdir(), &a.path)
            .cmp(&classify_workspace_file(workspace.workdir(), &b.path))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
    });

    // Surface dynamic-dispatch boundaries present in any returned production slice.
    if warnings.len() < MAX_WARNINGS {
        for group in &files {
            if warnings.len() >= MAX_WARNINGS {
                break;
            }
            if classify_workspace_file(workspace.workdir(), &group.path) != FileTier::Source {
                continue;
            }
            let Some(lang) = language_for_path(&group.path) else {
                continue;
            };
            let Ok(source) =
                read_workspace_file(workspace.workdir(), &group.path, MAX_PARSE_FILE_BYTES)
            else {
                continue;
            };
            for slice in &group.slices {
                if warnings.len() >= MAX_WARNINGS {
                    break;
                }
                for w in scan_body_boundaries(
                    lang,
                    &group.path,
                    &source,
                    slice.span.start_line,
                    slice.span.end_line,
                ) {
                    if warnings.len() < MAX_WARNINGS
                        && seen_warnings.insert((w.path.clone(), w.line, w.form.clone()))
                    {
                        warnings.push(w);
                    }
                }
            }
        }
    }

    Ok(ExploreResult {
        query: trimmed.to_string(),
        extracted_terms,
        call_edges,
        files,
        omitted_symbols,
        provenance,
        warnings,
    })
}

fn merge_provenance(current: Provenance, next: Provenance) -> Provenance {
    let rank = |p: Provenance| match p {
        Provenance::SyntaxOnly => 0,
        Provenance::Scip => 1,
        Provenance::ScipStale => 2,
    };
    if rank(next) > rank(current) {
        next
    } else {
        current
    }
}
