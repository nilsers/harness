//! Compact text and JSON rendering for code intelligence results.
//! Pure string building: never prints to stdout/stderr.

use serde::Serialize;

use super::files::slice_utf8_safe;
use super::model::*;

fn line_no(width: usize, n: usize) -> String {
    format!("{n:>width$} │ ")
}

pub fn format_outline(outline: &FileOutline) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{} ({} definitions",
        outline.path,
        outline.items.len()
    ));
    if outline.truncated_count > 0 {
        out.push_str(&format!(", {} more", outline.truncated_count));
    }
    out.push_str(")\n");
    let width = outline
        .items
        .iter()
        .map(|item| item.span.end_line.to_string().len())
        .max()
        .unwrap_or(1);
    for item in &outline.items {
        let indent = match item.kind {
            SymbolKind::Module
            | SymbolKind::Struct
            | SymbolKind::Class
            | SymbolKind::Interface
            | SymbolKind::Trait
            | SymbolKind::Impl
            | SymbolKind::Enum => "",
            _ => "  ",
        };
        let name = item.qualified_name.as_deref().unwrap_or(&item.name);
        out.push_str(&format!(
            "{}{}:{}..{}{} {} [{}]\n",
            indent,
            line_no(width, item.span.start_line),
            item.span.start_line,
            item.span.end_line,
            indent,
            slice_utf8_safe(name, 120),
            kind_label(&item.kind),
        ));
    }
    out
}

pub fn format_symbol_slice(slice: &SymbolSlice) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{} — {} `{}` (lines {}..{})\n",
        slice.path,
        kind_label(&slice.kind),
        slice.qualified_name.as_deref().unwrap_or(&slice.name),
        slice.span.start_line,
        slice.span.end_line
    ));
    out.push_str(&slice.text);
    if slice.truncated_lines > 0 {
        out.push_str(&format!("... (+{} more lines)\n", slice.truncated_lines));
    }
    out
}

pub fn format_syntax_check(result: &SyntaxCheckResult) -> String {
    let mut out = String::new();
    for file in &result.files {
        if file.diagnostics.is_empty() {
            out.push_str(&format!("{}: ok\n", file.path));
        } else {
            for diag in &file.diagnostics {
                out.push_str(&format!(
                    "{}:{}:{}: {}: {} | {}\n",
                    diag.path, diag.line, diag.column, diag.kind, diag.node_kind, diag.excerpt
                ));
            }
        }
    }
    out
}

pub fn format_status(status: &CodeStatus) -> String {
    let mut out = String::new();
    out.push_str(&format!("workdir: {}\n", status.workdir));
    out.push_str(&format!(
        "tree-sitter languages: {}\n",
        status.treesitter_languages.join(", ")
    ));
    match &status.scip {
        Some(info) => {
            out.push_str(&format!(
                "scip index: present ({} indexes, {} documents, {} symbols)\n",
                info.indexes.len(),
                info.total_documents,
                info.total_symbols
            ));
            for index in &info.indexes {
                out.push_str(&format!(
                    "  {} ({} tool, {} documents, {} symbols)\n",
                    index.path,
                    if index.tool.is_empty() {
                        "unknown".to_string()
                    } else {
                        format!("{} {}", index.tool, index.tool_version)
                    },
                    index.document_count,
                    index.symbol_count
                ));
            }
        }
        None => out.push_str("scip index: none (structural [syntax-only] mode)\n"),
    }
    if !status.stale_documents.is_empty() {
        out.push_str(&format!(
            "stale documents ({}): {}\n",
            status.stale_documents.len(),
            status.stale_documents.join(", ")
        ));
    }
    if status.manifest.present {
        out.push_str("source manifest: present\n");
        for indexer in &status.manifest.indexers {
            out.push_str(&format!(
                "  {} ({} sources)\n",
                indexer.name, indexer.source_count
            ));
        }
    }
    if !status.detected_indexers.is_empty() {
        out.push_str("indexers:\n");
        for indexer in &status.detected_indexers {
            let state = if indexer.available {
                "available"
            } else {
                "missing"
            };
            out.push_str(&format!(
                "  {} (`{}`) [{state}]; install: {}\n",
                indexer.language, indexer.binary, indexer.install_hint
            ));
        }
    }
    if !status.custom_indexers.is_empty() {
        out.push_str("custom indexers:\n");
        for indexer in &status.custom_indexers {
            out.push_str(&format!("  {} (`{}`)\n", indexer.name, indexer.command));
        }
    }
    out
}

pub fn format_repo_map(map: &RepoMap) -> String {
    let mut out = String::new();
    for file in &map.files {
        out.push_str(&format!("{}\n", file.path));
        for item in &file.items {
            let indent = match item.kind {
                SymbolKind::Function
                | SymbolKind::Method
                | SymbolKind::Constant
                | SymbolKind::Variable
                | SymbolKind::Macro => "  ",
                _ => "",
            };
            let name = item.qualified_name.as_deref().unwrap_or(&item.name);
            out.push_str(&format!(
                "{}{} [{}]\n",
                indent,
                slice_utf8_safe(name, 120),
                kind_label(&item.kind),
            ));
        }
    }
    if map.truncated_count > 0 {
        out.push_str(&format!("... (+{} more files)\n", map.truncated_count));
    }
    out
}

pub fn format_search(result: &SearchResult) -> String {
    let mut out = String::new();
    for hit in &result.hits {
        out.push_str(&format!(
            "{}:{}..{} {} `{}` [{}]\n",
            hit.path,
            hit.item.span.start_line,
            hit.item.span.end_line,
            kind_label(&hit.item.kind),
            hit.item.qualified_name.as_deref().unwrap_or(&hit.item.name),
            hit.provenance.label(),
        ));
    }
    if result.truncated_count > 0 {
        out.push_str(&format!("... (+{} more matches)\n", result.truncated_count));
    }
    if out.is_empty() {
        out = "no matches\n".to_string();
    }
    out
}

pub fn format_def(result: &DefResult) -> String {
    let mut out = String::new();
    let provenance = result
        .matches
        .iter()
        .map(|item| item.provenance)
        .max_by_key(|provenance| match provenance {
            Provenance::Scip => 2,
            Provenance::ScipStale => 1,
            Provenance::SyntaxOnly => 0,
        });
    if let Some(provenance) = provenance {
        out.push_str(&format!("[{}]\n", provenance.label()));
    }
    for item in &result.matches {
        out.push_str(&format!(
            "{}:{}..{} {} `{}` [{}]\n",
            item.path,
            item.item.span.start_line,
            item.item.span.end_line,
            kind_label(&item.item.kind),
            item.item
                .qualified_name
                .as_deref()
                .unwrap_or(&item.item.name),
            item.provenance.label(),
        ));
    }
    if out.is_empty() {
        out = "no definition found\n".to_string();
    }
    out
}

pub fn format_refs(result: &RefsResult) -> String {
    let mut out = String::new();
    out.push_str(&format!("[{}]\n", result.provenance.label()));
    let width = 6;
    for group in &result.groups {
        out.push_str(&format!("{}\n", group.path));
        for occ in &group.occurrences {
            out.push_str(&format!(
                "{}{}:{}\n",
                line_no(width, occ.line),
                occ.line,
                occ.column,
            ));
            out.push_str(&format!("       {}\n", occ.excerpt));
        }
    }
    if result.truncated_count > 0 {
        out.push_str(&format!(
            "... (+{} more references)\n",
            result.truncated_count
        ));
    }
    if out.is_empty() {
        out = "no references found\n".to_string();
    }
    out
}

pub fn format_impls(result: &ImplsResult) -> String {
    let mut out = String::new();
    for entry in &result.entries {
        out.push_str(&format!(
            "{}:{}..{} {} implements {} [{}]\n",
            entry.path,
            entry.span.start_line,
            entry.span.end_line,
            entry.subject,
            entry.target,
            result.provenance.label(),
        ));
    }
    if result.truncated_count > 0 {
        out.push_str(&format!("... (+{} more)\n", result.truncated_count));
    }
    if out.is_empty() {
        out = "no implementations found\n".to_string();
    }
    out
}

pub fn format_indexer_list(
    detected: &[super::scip::indexer::DetectedIndexer],
    custom: &[super::scip::indexer::CustomIndexer],
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if detected.is_empty() && custom.is_empty() {
        out.push_str("no indexers available for this workspace\n");
        return out;
    }
    if !detected.is_empty() {
        out.push_str("built-in indexers:\n");
        for indexer in detected {
            let status = if indexer.available {
                "available"
            } else {
                "missing"
            };
            let _ = writeln!(
                out,
                "  {} ({}) [{}] {}",
                indexer.language, indexer.binary, status, indexer.install_hint
            );
        }
    }
    if !custom.is_empty() {
        out.push_str("custom indexers (.harness/scip.json):\n");
        for indexer in custom {
            let cwd = match &indexer.cwd {
                Some(dir) => format!(" (cwd {dir})"),
                None => String::new(),
            };
            let _ = writeln!(
                out,
                "  {} → {} {}{cwd}",
                indexer.name,
                indexer.command,
                indexer.args.join(" ")
            );
        }
    }
    out.push_str(
        "Run `harness code index` to index the workspace (add `--indexer <language>` to pick one).\n",
    );
    out
}

pub fn format_index_run_report(report: &super::scip::indexer::IndexRunReport) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for indexer in &report.missing {
        let _ = writeln!(
            out,
            "skipped {} (`{}` not found on PATH; install with `{}`)\n",
            indexer.language, indexer.binary, indexer.install_hint
        );
    }
    for outcome in &report.outcomes {
        match outcome.status {
            super::scip::indexer::IndexerStatus::Indexed => {
                let _ = writeln!(
                    out,
                    "{} indexed → {}\n",
                    outcome.name,
                    outcome
                        .output
                        .as_deref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                );
            }
            super::scip::indexer::IndexerStatus::SkippedFresh => {
                let _ = writeln!(out, "{} skipped (sources unchanged)\n", outcome.name);
            }
            super::scip::indexer::IndexerStatus::Failed => {
                let message = outcome
                    .message
                    .as_deref()
                    .unwrap_or("indexer failed without a message");
                let _ = writeln!(out, "{} failed: {}\n", outcome.name, message);
                if let Some(log) = &outcome.error_log {
                    let _ = writeln!(
                        out,
                        "{}: full output saved to {}\n",
                        outcome.name,
                        log.display()
                    );
                }
            }
        }
    }
    if report.missing.is_empty() && report.outcomes.is_empty() {
        out.push_str("no indexers matched\n");
    }
    if !report.any_success() {
        out.push_str("no SCIP index was produced\n");
    }
    out
}

pub fn to_json_pretty<T: Serialize>(value: &T) -> String {
    match serde_json::to_string_pretty(value) {
        Ok(json) => json,
        Err(_) => "{}".to_string(),
    }
}

fn kind_label(kind: &SymbolKind) -> &'static str {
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
        SymbolKind::Other => "other",
    }
}
