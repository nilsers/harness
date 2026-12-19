use std::path::Path;

use anyhow::Result;
use tree_sitter::Node;

use super::super::files::slice_utf8_safe;
use super::super::model::*;
use super::parse_file;

fn collect_diagnostics(
    rel_path: &str,
    source: &str,
    node: Node<'_>,
    diagnostics: &mut Vec<SyntaxDiagnostic>,
) {
    if node.is_error() || node.is_missing() {
        let kind = if node.is_error() { "ERROR" } else { "MISSING" };
        let excerpt = source
            .lines()
            .nth(node.start_position().row)
            .unwrap_or_default()
            .trim()
            .to_string();
        diagnostics.push(SyntaxDiagnostic {
            path: rel_path.to_string(),
            line: node.start_position().row + 1,
            column: node.start_position().column + 1,
            kind: kind.to_string(),
            node_kind: node.kind().to_string(),
            excerpt: slice_utf8_safe(&excerpt, 160).to_string(),
        });
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_diagnostics(rel_path, source, child, diagnostics);
    }
}

/// Syntax check files, reporting ERROR/MISSING nodes.
pub fn check(workdir: &Path, rel_paths: &[String]) -> Result<SyntaxCheckResult> {
    let mut files = Vec::new();
    let mut total_errors = 0;
    for rel_path in rel_paths {
        let (path, source, tree) = parse_file(workdir, rel_path)?;
        let mut diagnostics = Vec::new();
        collect_diagnostics(&path, &source, tree.root_node(), &mut diagnostics);
        total_errors += diagnostics.len();
        files.push(FileSyntaxCheck { path, diagnostics });
    }
    Ok(SyntaxCheckResult {
        files,
        total_errors,
    })
}
