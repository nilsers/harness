#![forbid(unsafe_code)]

#[cfg(test)]
mod spike_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use axum::Router;
    use rmcp::{
        handler::server::{router::tool::ToolRouter, wrapper::Parameters},
        model::{ServerCapabilities, ServerConfig},
        schemars, tool, tool_handler, tool_router,
        transport::{
            streamable_http_server::{
                session::local::LocalSessionManager, tower::StreamableHttpService,
            },
            StreamableHttpClientTransport, StreamableHttpServerConfig, TokioChildProcess,
        },
        ServerHandler, ServiceExt,
    };
    use serde::Deserialize;
    use std::sync::Arc;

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

    fn server() -> EchoServer {
        EchoServer {
            _tool_router: EchoServer::tool_router(),
        }
    }

    async fn assert_tool_round_trip(client: rmcp::service::RunningService<rmcp::RoleClient, ()>) {
        let tools = client
            .peer()
            .list_tools(None)
            .await
            .expect("list tools")
            .tools;
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo");
        let arguments = serde_json::from_value(serde_json::json!({"text": "spike ok"}))
            .expect("tool arguments");
        let result = client
            .peer()
            .call_tool(rmcp::model::CallToolRequestParams::new("echo").with_arguments(arguments))
            .await
            .expect("call tool");
        assert!(!result.is_error.unwrap_or(false));
        client.cancel().await.expect("cancel client");
    }

    #[tokio::test]
    async fn stdio_lists_and_calls_a_tool() {
        let executable = std::env::current_exe()
            .expect("test executable")
            .parent()
            .and_then(std::path::Path::parent)
            .expect("target debug directory")
            .join("rmcp-spike-server");
        assert!(
            executable.is_file(),
            "missing helper: {}",
            executable.display()
        );
        let (transport, mut stderr) =
            TokioChildProcess::builder(tokio::process::Command::new(executable))
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("stdio transport");
        let stderr_task = tokio::spawn(async move {
            let mut buffer = String::new();
            use tokio::io::AsyncReadExt;
            stderr
                .as_mut()
                .expect("piped stderr")
                .read_to_string(&mut buffer)
                .await
                .expect("read helper stderr");
            buffer
        });
        let client = match ().serve(transport).await {
            Ok(client) => client,
            Err(error) => panic!(
                "connect stdio: {error}; helper: {}",
                stderr_task.await.expect("stderr task")
            ),
        };
        assert_tool_round_trip(client).await;
    }

    #[tokio::test]
    async fn oauth_discovers_metadata_and_exchanges_pkce_code() {
        use oauth2::TokenResponse;
        use rmcp::transport::auth::{AuthorizationManager, OAuthClientConfig};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind OAuth server");
        let address = listener.local_addr().expect("OAuth address");
        let issuer = format!("http://{address}");
        let metadata_issuer = issuer.clone();
        let token_requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = Arc::clone(&token_requests);
        tokio::spawn(async move {
            loop {
                let (stream, _) = match listener.accept().await {
                    Ok(value) => value,
                    Err(_) => return,
                };
                let issuer = metadata_issuer.clone();
                let captured = Arc::clone(&captured);
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut stream = stream;
                    let mut buffer = vec![0_u8; 16_384];
                    let count = stream.read(&mut buffer).await.expect("read request");
                    let request = String::from_utf8_lossy(&buffer[..count]);
                    let path = request.split_whitespace().nth(1).unwrap_or("");
                    let (status, body) = match path {
                        "/.well-known/oauth-authorization-server" => (
                            "200 OK",
                            serde_json::json!({
                                "issuer": issuer,
                                "authorization_endpoint": format!("{issuer}/authorize"),
                                "token_endpoint": format!("{issuer}/token"),
                                "code_challenge_methods_supported": ["S256"]
                            })
                            .to_string(),
                        ),
                        "/token" => {
                            captured
                                .lock()
                                .expect("request log")
                                .push(request.into_owned());
                            (
                                "200 OK",
                                serde_json::json!({
                                    "access_token": "spike-token",
                                    "token_type": "Bearer"
                                })
                                .to_string(),
                            )
                        }
                        _ => ("404 Not Found", "{}".to_string()),
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream
                        .write_all(response.as_bytes())
                        .await
                        .expect("write response");
                });
            }
        });

        let manager = AuthorizationManager::new_allowing_private_addresses(format!("{issuer}/mcp"))
            .await
            .expect("create manager");
        let resolution = manager
            .resolve_metadata()
            .await
            .expect("discover OAuth metadata");
        let mut configured = manager;
        configured.set_metadata(resolution.metadata);
        configured
            .configure_client(OAuthClientConfig::new(
                "spike-client",
                "http://127.0.0.1:9/callback",
            ))
            .expect("configure client");
        let authorization_url = configured
            .get_authorization_url(&["read"])
            .await
            .expect("create authorization URL");
        let url = url::Url::parse(&authorization_url).expect("authorization URL");
        let parameters: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(
            parameters.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert!(parameters.contains_key("code_challenge"));
        assert!(parameters.contains_key("state"));
        let token = configured
            .exchange_code_for_token("spike-code", &parameters["state"])
            .await
            .expect("exchange code");
        assert_eq!(token.access_token().secret(), "spike-token");
        let requests = token_requests.lock().expect("request log");
        assert_eq!(requests.len(), 1);
        assert!(requests[0].contains("code_verifier="));
        assert!(!requests[0].contains("code_challenge="));
    }

    #[tokio::test]
    async fn streamable_http_lists_and_calls_a_tool() {
        let manager = Arc::new(LocalSessionManager::default());
        let service = StreamableHttpService::new(
            || Ok(server()),
            manager,
            StreamableHttpServerConfig::default().with_sse_keep_alive(None),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind HTTP server");
        let address = listener.local_addr().expect("server address");
        tokio::spawn(async move {
            let router = Router::new().route_service("/mcp", service);
            axum::serve(listener, router).await.expect("serve HTTP");
        });
        let transport = StreamableHttpClientTransport::from_uri(format!("http://{address}/mcp"));
        let client = ().serve(transport).await.expect("connect HTTP");
        assert_tool_round_trip(client).await;
    }
}
