#![forbid(unsafe_code)]

use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{ServerCapabilities, ServerConfig},
    serve_server, tool, tool_handler, tool_router,
    transport::stdio,
    ServerHandler,
};
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct EchoRequest {
    text: String,
}

#[derive(Clone)]
struct EchoServer {
    _tool_router: ToolRouter<EchoServer>,
}

#[tool_router]
impl EchoServer {
    #[tool(description = "Echo text")]
    fn echo(&self, Parameters(request): Parameters<EchoRequest>) -> String {
        request.text
    }
}

#[tool_handler]
impl ServerHandler for EchoServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = EchoServer {
        _tool_router: EchoServer::tool_router(),
    };
    serve_server(server, stdio()).await?.waiting().await?;
    Ok(())
}
