use std::path::Path;

use anyhow::Result;
use tree_sitter::{Parser, Tree};

use super::super::files::{read_workspace_file, MAX_PARSE_FILE_BYTES};
use super::lang::language_for_path;
use super::queries;

pub(crate) fn parse_file(workdir: &Path, rel_path: &str) -> Result<(String, String, Tree)> {
    let content = read_workspace_file(workdir, rel_path, MAX_PARSE_FILE_BYTES)?;
    let lang = language_for_path(rel_path).ok_or_else(|| {
        anyhow::anyhow!(
            "{rel_path}: no bundled Tree-sitter grammar (use `rg` or a SCIP index for this language)"
        )
    })?;
    let mut parser = Parser::new();
    parser
        .set_language(&queries::language(lang))
        .map_err(|e| anyhow::anyhow!("failed to set {} parser: {e}", lang.name()))?;
    let tree = parser
        .parse(&content, None)
        .ok_or_else(|| anyhow::anyhow!("failed to parse {rel_path}"))?;
    Ok((rel_path.to_string(), content, tree))
}
