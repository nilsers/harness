use std::path::Path;

use anyhow::{bail, Result};
use tree_sitter::Tree;

use super::super::files::{extract_numbered_lines, slice_utf8_safe};
use super::super::model::*;
use super::extract::extract_outline;
use super::{lang::language_for_path, parse::parse_file, queries, BundledLanguage};

pub(super) fn capture_text(
    captures: &[tree_sitter::QueryCapture<'_>],
    queries: &queries::LanguageQueries,
    which: queries::QueryWhich,
    name: &str,
    source: &str,
) -> String {
    let idx = match queries::capture_index(queries, which, name) {
        Some(idx) => idx,
        None => return String::new(),
    };
    for cap in captures {
        if cap.index == idx {
            return cap
                .node
                .utf8_text(source.as_bytes())
                .unwrap_or_default()
                .to_string();
        }
    }
    String::new()
}

pub(super) fn node_line_span(
    captures: &[tree_sitter::QueryCapture<'_>],
    queries: &queries::LanguageQueries,
) -> (usize, usize) {
    let idx = match queries::capture_index(queries, queries::QueryWhich::Impls, "impl.node") {
        Some(idx) => idx,
        None => return (0, 0),
    };
    for cap in captures {
        if cap.index == idx {
            return (
                cap.node.start_position().row + 1,
                cap.node.end_position().row + 1,
            );
        }
    }
    (0, 0)
}

fn offset_of_line_col(source: &str, line: usize, col: usize) -> Option<usize> {
    if line == 0 {
        return None;
    }
    let mut line_no = 1;
    for (idx, ch) in source.char_indices() {
        if line_no == line {
            let line_start = source[..idx].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let mut cursor = line_start;
            for (offset, ch) in source[line_start..].char_indices() {
                if ch == '\n' {
                    break;
                }
                if offset + ch.len_utf8() >= col {
                    cursor = line_start + offset;
                    break;
                }
                cursor = line_start + offset + ch.len_utf8();
            }
            return Some(cursor.min(source.len()));
        }
        if ch == '\n' {
            line_no += 1;
        }
    }
    if line_no == line {
        return Some(source.len());
    }
    None
}

/// Identifier at a 1-based line/column cursor location.
pub fn identifier_at(
    lang: BundledLanguage,
    source: &str,
    tree: &Tree,
    line: usize,
    col: usize,
) -> Option<String> {
    let _ = lang;
    let offset = offset_of_line_col(source, line, col)?;
    let mut node = tree
        .root_node()
        .named_descendant_for_byte_range(offset, offset)?;
    loop {
        if matches!(
            node.kind(),
            "identifier"
                | "type_identifier"
                | "field_identifier"
                | "property_identifier"
                | "constant"
                | "scoped_identifier"
                | "qualified_identifier"
                | "variable_name"
                | "command_name"
        ) {
            return node.utf8_text(source.as_bytes()).ok().map(str::to_string);
        }
        node = node.parent()?;
        if node.kind() == "source_file" {
            return None;
        }
    }
}

/// Parse a `file:line[:col]` target into its parts.
pub fn parse_location_target(target: &str) -> Option<(String, usize, usize)> {
    let (path, rest) = target.rsplit_once(':')?;
    let mut parts = rest.split(':');
    let line = parts.next()?.parse::<usize>().ok()?;
    if line == 0 || path.is_empty() {
        return None;
    }
    let col = match parts.next() {
        Some(col) => col.parse::<usize>().ok()?,
        None => 1,
    };
    Some((path.to_string(), line, col.max(1)))
}

pub fn outline(workdir: &Path, rel_path: &str, limit: usize) -> Result<FileOutline> {
    let (path, source, tree) = parse_file(workdir, rel_path)?;
    let lang =
        language_for_path(&path).ok_or_else(|| anyhow::anyhow!("{path}: no bundled grammar"))?;
    let items = extract_outline(lang, &source, &tree);
    let truncated_count = items.len().saturating_sub(limit);
    Ok(FileOutline {
        path,
        items: items.into_iter().take(limit).collect(),
        truncated_count,
        stale: false,
    })
}

/// Find the narrowest definition enclosing a 1-based line, preferring
/// callables (functions/methods/macros) over surrounding containers.
pub(crate) fn enclosing_symbol_at_line(
    outline: &[OutlineItem],
    line: usize,
) -> Option<&OutlineItem> {
    let containing: Vec<&OutlineItem> = outline
        .iter()
        .filter(|item| item.span.start_line <= line && line <= item.span.end_line)
        .collect();
    if containing.is_empty() {
        return None;
    }
    containing
        .iter()
        .copied()
        .filter(|item| item.kind.is_callable())
        .min_by_key(|item| item.span.end_line.saturating_sub(item.span.start_line))
        .or_else(|| {
            containing
                .into_iter()
                .min_by_key(|item| item.span.end_line.saturating_sub(item.span.start_line))
        })
}

/// Show a symbol or line as an exact AST slice. Oversized containers
/// (struct/class/trait/interface/impl/enum/module spanning more than `max_lines`)
/// render as a compact member outline when child definitions exist.
pub fn show(
    workdir: &Path,
    rel_path: &str,
    selector: &ShowSelector,
    max_lines: usize,
) -> Result<SymbolSlice> {
    let (path, source, tree) = parse_file(workdir, rel_path)?;
    let lang =
        language_for_path(&path).ok_or_else(|| anyhow::anyhow!("{path}: no bundled grammar"))?;
    let outline = extract_outline(lang, &source, &tree);
    if outline.is_empty() {
        bail!("{path}: no definitions found");
    }
    let chosen = match selector {
        ShowSelector::Line(line) => outline
            .iter()
            .filter(|item| item.span.start_line <= *line && *line <= item.span.end_line)
            .min_by_key(|item| item.span.end_line - item.span.start_line)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("{path}:{line}: no definition contains line {line}"))?,
        ShowSelector::Symbol(target) => {
            let normalized = target.trim();
            outline
                .iter()
                .find(|item| {
                    item.qualified_name.as_deref() == Some(normalized) || item.name == normalized
                })
                .cloned()
                .or_else(|| {
                    outline
                        .iter()
                        .rev()
                        .find(|item| {
                            item.qualified_name.as_deref().is_some_and(|q| {
                                q.ends_with(&format!("::{normalized}"))
                                    || q.ends_with(&format!(".{normalized}"))
                            })
                        })
                        .cloned()
                })
                .ok_or_else(|| anyhow::anyhow!("{path}: symbol `{target}` not found"))?
        }
    };
    let cap = max_lines.max(1);
    let span_len = chosen
        .span
        .end_line
        .saturating_sub(chosen.span.start_line)
        .saturating_add(1);
    if chosen.kind.is_container() && span_len > cap {
        let nested: Vec<&OutlineItem> = outline
            .iter()
            .filter(|item| {
                item.span.start_line >= chosen.span.start_line
                    && item.span.end_line <= chosen.span.end_line
                    && !(item.span == chosen.span && item.name == chosen.name)
            })
            .collect();
        // Keep direct members only (omit local variables nested inside method bodies).
        let children: Vec<&OutlineItem> = nested
            .iter()
            .copied()
            .filter(|item| {
                !nested.iter().any(|other| {
                    other.span != item.span
                        && other.span.start_line <= item.span.start_line
                        && item.span.end_line <= other.span.end_line
                })
            })
            .collect();
        if !children.is_empty() {
            let (text, emitted) = format_container_outline(&source, &chosen, &children, cap);
            let truncated_lines = span_len.saturating_sub(emitted).max(1);
            return Ok(SymbolSlice {
                path,
                kind: chosen.kind,
                name: chosen.name,
                qualified_name: chosen.qualified_name,
                span: chosen.span,
                text,
                truncated_lines,
                outlined: true,
            });
        }
    }
    let (text, truncated_lines) =
        extract_numbered_lines(&source, chosen.span.start_line, chosen.span.end_line, cap);
    Ok(SymbolSlice {
        path,
        kind: chosen.kind,
        name: chosen.name,
        qualified_name: chosen.qualified_name,
        span: chosen.span,
        text,
        truncated_lines,
        outlined: false,
    })
}

fn format_container_outline(
    source: &str,
    container: &OutlineItem,
    children: &[&OutlineItem],
    max_lines: usize,
) -> (String, usize) {
    let mut out = String::new();
    let mut emitted = 0usize;
    let header_line = source
        .lines()
        .nth(container.span.start_line.saturating_sub(1))
        .unwrap_or_default();
    out.push_str(&format!(
        "{:>6} │ {}\n",
        container.span.start_line,
        slice_utf8_safe(header_line, 500)
    ));
    emitted += 1;

    let member_budget = max_lines.saturating_sub(2);
    for child in children.iter().take(member_budget) {
        let label = child.qualified_name.as_deref().unwrap_or(&child.name);
        let sig = slice_utf8_safe(child.signature.trim(), 120);
        out.push_str(&format!(
            "{:>6} │   [{}..{}] {} — {}\n",
            child.span.start_line,
            child.span.start_line,
            child.span.end_line,
            slice_utf8_safe(label, 80),
            sig
        ));
        emitted += 1;
    }
    let hidden_members = children.len().saturating_sub(member_budget);
    if hidden_members > 0 {
        out.push_str(&format!(
            "       │   ... (+{hidden_members} more members; call show on a member or increase max_lines)\n"
        ));
    } else {
        out.push_str(&format!(
            "       │   // container outline ({} members across lines {}..{}); call show on a member or increase max_lines\n",
            children.len(),
            container.span.start_line,
            container.span.end_line
        ));
    }
    (out, emitted)
}

pub fn parse_source(
    workdir: &Path,
    rel_path: &str,
) -> Result<(String, String, Tree, BundledLanguage)> {
    let (path, content, tree) = parse_file(workdir, rel_path)?;
    let lang =
        language_for_path(&path).ok_or_else(|| anyhow::anyhow!("{path}: no bundled grammar"))?;
    Ok((path, content, tree, lang))
}

/// Definition names of a parsed file.
pub fn definitions_for(lang: BundledLanguage, source: &str, tree: &Tree) -> Vec<OutlineItem> {
    extract_outline(lang, source, tree)
}

/// Find identifier occurrences with a given name. Comments and string
/// literals never match because only identifier nodes are queried.
pub fn find_identifier_refs(
    lang: BundledLanguage,
    source: &str,
    tree: &Tree,
    name: &str,
) -> Vec<(usize, usize)> {
    let queries = match queries::compiled(lang) {
        Ok(queries) => queries,
        Err(_) => return Vec::new(),
    };
    let idx = match queries::capture_index(queries, queries::QueryWhich::Refs, "ref.name") {
        Some(idx) => idx,
        None => return Vec::new(),
    };
    let mut hits = Vec::new();
    for (_pattern_index, captures) in queries::run_matches(
        queries,
        queries::QueryWhich::Refs,
        tree.root_node(),
        source.as_bytes(),
    ) {
        for cap in &captures {
            if cap.index != idx {
                continue;
            }
            let matches = cap
                .node
                .utf8_text(source.as_bytes())
                .map(|t| t == name)
                .unwrap_or(false);
            if matches {
                hits.push((
                    cap.node.start_position().row + 1,
                    cap.node.start_position().column + 1,
                ));
            }
        }
    }
    hits
}
