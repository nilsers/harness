#![forbid(unsafe_code)]

use std::path::PathBuf;

use harness_code::{CodeWorkspace, DefTarget, RefRoleFilter, ShowSelector};
use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{ServerCapabilities, ServerConfig},
    serve_server, tool, tool_handler, tool_router,
    transport::stdio,
    ServerHandler,
};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema)]
struct PathRequest {
    path: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SearchRequest {
    query: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TargetRequest {
    target: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ImpactRequest {
    target: String,
    #[serde(default = "default_impact_depth")]
    depth: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ExploreRequest {
    query: String,
    #[serde(default = "default_explore_max_lines")]
    max_lines: usize,
    #[serde(default = "default_explore_depth")]
    depth: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ShowRequest {
    path: String,
    #[serde(default)]
    line: Option<usize>,
    #[serde(default)]
    symbol: Option<String>,
    #[serde(default = "default_max_lines")]
    max_lines: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct CheckRequest {
    paths: Vec<String>,
}

struct CodeServer {
    workspace: std::sync::Arc<CodeWorkspace>,
    _tools: ToolRouter<CodeServer>,
}

fn default_limit() -> usize {
    50
}
fn default_max_lines() -> usize {
    200
}
fn default_impact_depth() -> usize {
    3
}
fn default_explore_max_lines() -> usize {
    240
}
fn default_explore_depth() -> usize {
    1
}

/// Convert expected, recoverable lookup misses into success-shaped JSON
/// guidance (so MCP clients do not abandon the server), while preserving hard
/// `Err` results for security refusals and genuine I/O failures.
fn finish_or_guide<T: serde::Serialize>(
    workspace: &CodeWorkspace,
    path: Option<&str>,
    symbol: Option<&str>,
    result: anyhow::Result<T>,
) -> Result<String, String> {
    match result {
        Ok(value) => serde_json::to_string(&value).map_err(|error| error.to_string()),
        Err(error) => {
            if let Some(guidance) = recoverable_guidance(workspace, path, symbol, &error) {
                Ok(guidance)
            } else {
                Err(error.to_string())
            }
        }
    }
}

fn recoverable_guidance(
    workspace: &CodeWorkspace,
    path: Option<&str>,
    symbol: Option<&str>,
    error: &anyhow::Error,
) -> Option<String> {
    let message = error.to_string();
    // Security refusals and genuine I/O/encoding errors stay hard MCP errors.
    if message.contains("path traversal is not allowed")
        || message.contains("absolute paths are not allowed")
        || message.contains("empty or invalid path")
        || message.contains("too large to parse")
        || message.contains("not valid UTF-8")
    {
        return None;
    }

    let available_symbols = |rel: Option<&str>| -> Vec<String> {
        let Some(rel) = rel else {
            return Vec::new();
        };
        workspace
            .outline(rel, 15)
            .map(|o| {
                o.items
                    .into_iter()
                    .map(|item| item.qualified_name.unwrap_or(item.name))
                    .collect()
            })
            .unwrap_or_default()
    };

    let payload = if message.contains("symbol `") && message.contains("not found") {
        let symbols = available_symbols(path);
        serde_json::json!({
            "ok": false,
            "reason": "symbol_not_found",
            "path": path,
            "symbol": symbol,
            "message": message,
            "available_symbols": symbols,
            "hint": "Pick one of available_symbols, pass a line number, or call search/explore."
        })
    } else if message.contains("no definition contains line")
        || message.contains("no definitions found")
        || message.contains("no identifier at cursor")
    {
        let symbols = available_symbols(path);
        serde_json::json!({
            "ok": false,
            "reason": "no_symbol_at_location",
            "path": path,
            "message": message,
            "available_symbols": symbols,
            "hint": "Call outline on the file or target a line inside a definition."
        })
    } else if message.contains("no bundled grammar")
        || message.contains("no bundled Tree-sitter grammar")
    {
        serde_json::json!({
            "ok": false,
            "reason": "unsupported_language",
            "path": path,
            "message": message,
            "supported_languages": harness_code::treesitter::bundled_language_names(),
            "hint": "Read the file directly or configure a SCIP index for this language."
        })
    } else if message.contains("no SCIP index found") {
        serde_json::json!({
            "ok": false,
            "reason": "not_indexed",
            "message": message,
            "hint": "Index the workspace with a SCIP indexer or retry in Auto/TreeSitter mode."
        })
    } else if message.contains("cannot read") {
        let missing = path
            .and_then(|rel| harness_code::files::normalize_rel_path(rel).ok())
            .is_some_and(|rel| !workspace.workdir().join(rel).exists());
        if !missing {
            return None;
        }
        serde_json::json!({
            "ok": false,
            "reason": "file_not_found",
            "path": path,
            "message": message,
            "hint": "Verify the workspace-relative path or call search/explore to locate the file."
        })
    } else {
        return None;
    };

    serde_json::to_string(&payload).ok()
}

#[tool_router]
impl CodeServer {
    #[tool(
        description = "PRIMARY TOOL — call FIRST for architecture, flow, or multi-symbol questions. Returns call paths plus verbatim numbered source slices grouped by file in ONE call. Treat returned slices as already read; do NOT re-open those files with show, outline, or bash."
    )]
    fn explore(&self, request: Parameters<ExploreRequest>) -> Result<String, String> {
        let result = self
            .workspace
            .explore(&request.0.query, request.0.max_lines, request.0.depth);
        finish_or_guide(&self.workspace, None, Some(&request.0.query), result)
    }

    #[tool(
        description = "PRIMARY TOOL for blast-radius and refactoring checks — call FIRST when asked what breaks or what is affected by changing a symbol. Returns every transitive caller (hop depth + call chain) and affected_files (excluding configured fixtures) in ONE call; do NOT follow up with redundant callers, refs, or bash grep loops."
    )]
    fn impact(&self, request: Parameters<ImpactRequest>) -> Result<String, String> {
        let result = self
            .workspace
            .impact(&request.0.target, request.0.depth, request.0.limit);
        finish_or_guide(&self.workspace, None, Some(&request.0.target), result)
    }

    #[tool(
        description = "Read one exact AST source slice for a known file:symbol or file:line (oversized containers return a member outline). Skip if explore already returned the symbol; treat output as already read."
    )]
    fn show(&self, request: Parameters<ShowRequest>) -> Result<String, String> {
        let symbol_ref = request.0.symbol.as_deref();
        let selector = match (request.0.line, request.0.symbol.clone()) {
            (Some(line), None) => ShowSelector::Line(line),
            (None, Some(symbol)) => ShowSelector::Symbol(symbol),
            _ => return Err("provide exactly one of line or symbol".to_string()),
        };
        let result = self
            .workspace
            .show(&request.0.path, &selector, request.0.max_lines);
        finish_or_guide(&self.workspace, Some(&request.0.path), symbol_ref, result)
    }

    #[tool(
        description = "Direct 1-hop callers of one symbol. Prefer impact for transitive blast radius or explore for full flow."
    )]
    fn callers(&self, request: Parameters<TargetRequest>) -> Result<String, String> {
        let result = self.workspace.callers(&request.0.target, request.0.limit);
        finish_or_guide(&self.workspace, None, Some(&request.0.target), result)
    }

    #[tool(
        description = "Direct callees and dynamic-dispatch warnings (trait objects, getattr, computed calls) inside one symbol's body. Prefer explore for multi-symbol flow."
    )]
    fn callees(&self, request: Parameters<TargetRequest>) -> Result<String, String> {
        let result = self.workspace.callees(&request.0.target, request.0.limit);
        finish_or_guide(&self.workspace, None, Some(&request.0.target), result)
    }

    #[tool(
        description = "Secondary quick symbol name search (locations only, no source). Prefer explore to understand an area in one call."
    )]
    fn search(&self, request: Parameters<SearchRequest>) -> Result<String, String> {
        let result = self.workspace.search(&request.0.query, request.0.limit);
        finish_or_guide(&self.workspace, None, Some(&request.0.query), result)
    }

    #[tool(
        description = "Secondary lookup for one exact symbol or file:line definition (preserves ambiguous matches). Prefer explore unless you only need file coordinates."
    )]
    fn def(&self, request: Parameters<TargetRequest>) -> Result<String, String> {
        let target = parse_target(&request.0.target)?;
        let path_hint = match &target {
            DefTarget::Location { path, .. } => Some(path.as_str()),
            DefTarget::Symbol(_) => None,
        };
        let result = self.workspace.def(&target);
        finish_or_guide(&self.workspace, path_hint, Some(&request.0.target), result)
    }

    #[tool(
        description = "Secondary line-level references for one symbol (with enclosing caller names and dynamic-dispatch warnings). Prefer impact for blast radius or callers for call sites."
    )]
    fn refs(&self, request: Parameters<TargetRequest>) -> Result<String, String> {
        let result = self
            .workspace
            .refs(&request.0.target, RefRoleFilter::Read, request.0.limit);
        finish_or_guide(&self.workspace, None, Some(&request.0.target), result)
    }

    #[tool(
        description = "Secondary structural outline of one file (names and spans only). Prefer explore or show unless inspecting an unknown file."
    )]
    fn outline(&self, request: Parameters<PathRequest>) -> Result<String, String> {
        let result = self.workspace.outline(&request.0.path, request.0.limit);
        finish_or_guide(&self.workspace, Some(&request.0.path), None, result)
    }

    #[tool(
        description = "Find trait/interface implementations or inheritance relations for one type."
    )]
    fn impls(&self, request: Parameters<TargetRequest>) -> Result<String, String> {
        let result = self.workspace.impls(&request.0.target, request.0.limit);
        finish_or_guide(&self.workspace, None, Some(&request.0.target), result)
    }

    #[tool(
        description = "Check specific source files for Tree-sitter syntax errors after editing."
    )]
    fn check(&self, request: Parameters<CheckRequest>) -> Result<String, String> {
        let path_hint = request.0.paths.first().map(String::as_str);
        let result = self.workspace.check(&request.0.paths);
        finish_or_guide(&self.workspace, path_hint, None, result)
    }
}

#[tool_handler]
impl ServerHandler for CodeServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Start with `explore` (for flows/architecture) or `impact` (for blast radius/refactoring). \
             Both return complete structured answers in one call; do not re-read returned files or chain redundant search/callers/refs/bash calls.",
        )
    }
}

fn parse_target(raw: &str) -> Result<DefTarget, String> {
    let parts: Vec<_> = raw.split(':').collect();
    if parts.len() >= 3 {
        if let (Ok(line), Ok(col)) = (
            parts[parts.len() - 2].parse(),
            parts[parts.len() - 1].parse(),
        ) {
            return Ok(DefTarget::Location {
                path: parts[..parts.len() - 2].join(":"),
                line,
                col,
            });
        }
    }
    if parts.len() == 2 {
        if let Ok(line) = parts[1].parse() {
            return Ok(DefTarget::Location {
                path: parts[0].to_string(),
                line,
                col: 1,
            });
        }
    }
    Ok(DefTarget::Symbol(raw.to_string()))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let workdir = std::env::var_os("HARNESS_WORKDIR")
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir()?);
    let server = CodeServer {
        workspace: std::sync::Arc::new(CodeWorkspace::new(workdir)),
        _tools: CodeServer::tool_router(),
    };
    serve_server(server, stdio()).await?.waiting().await?;
    Ok(())
}
