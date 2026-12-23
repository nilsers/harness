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

#[tool_router]
impl CodeServer {
    #[tool(description = "List the structural outline of a source file")]
    fn outline(&self, request: Parameters<PathRequest>) -> Result<String, String> {
        let result = self
            .workspace
            .outline(&request.0.path, request.0.limit)
            .map_err(|error| error.to_string())?;
        serde_json::to_string(&result).map_err(|error| error.to_string())
    }

    #[tool(description = "Read an exact source slice for a symbol or line")]
    fn show(&self, request: Parameters<ShowRequest>) -> Result<String, String> {
        let selector = match (request.0.line, request.0.symbol) {
            (Some(line), None) => ShowSelector::Line(line),
            (None, Some(symbol)) => ShowSelector::Symbol(symbol),
            _ => return Err("provide exactly one of line or symbol".to_string()),
        };
        let result = self
            .workspace
            .show(&request.0.path, &selector, request.0.max_lines)
            .map_err(|error| error.to_string())?;
        serde_json::to_string(&result).map_err(|error| error.to_string())
    }

    #[tool(description = "Search workspace symbols")]
    fn search(&self, request: Parameters<SearchRequest>) -> Result<String, String> {
        let result = self
            .workspace
            .search(&request.0.query, request.0.limit)
            .map_err(|error| error.to_string())?;
        serde_json::to_string(&result).map_err(|error| error.to_string())
    }

    #[tool(description = "Resolve a definition by symbol or file location")]
    fn def(&self, request: Parameters<TargetRequest>) -> Result<String, String> {
        let target = parse_target(&request.0.target)?;
        let result = self
            .workspace
            .def(&target)
            .map_err(|error| error.to_string())?;
        serde_json::to_string(&result).map_err(|error| error.to_string())
    }

    #[tool(description = "Find references to a symbol")]
    fn refs(&self, request: Parameters<TargetRequest>) -> Result<String, String> {
        let result = self
            .workspace
            .refs(&request.0.target, RefRoleFilter::Read, request.0.limit)
            .map_err(|error| error.to_string())?;
        serde_json::to_string(&result).map_err(|error| error.to_string())
    }

    #[tool(description = "Find implementations or inheritance relations")]
    fn impls(&self, request: Parameters<TargetRequest>) -> Result<String, String> {
        let result = self
            .workspace
            .impls(&request.0.target, request.0.limit)
            .map_err(|error| error.to_string())?;
        serde_json::to_string(&result).map_err(|error| error.to_string())
    }

    #[tool(description = "Check source files for syntax errors")]
    fn check(&self, request: Parameters<CheckRequest>) -> Result<String, String> {
        let result = self
            .workspace
            .check(&request.0.paths)
            .map_err(|error| error.to_string())?;
        serde_json::to_string(&result).map_err(|error| error.to_string())
    }
}

#[tool_handler]
impl ServerHandler for CodeServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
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
