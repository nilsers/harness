use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use reqwest::{header, Client, Method, StatusCode, Url};
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct RawHttpRequest {
    pub method: Method,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct RawHttpResponse {
    pub status: StatusCode,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl RawHttpResponse {
    pub fn header(&self, lower_name: &str) -> Option<&str> {
        self.headers
            .get(&lower_name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

#[async_trait::async_trait]
pub trait HttpTransport: Send + Sync {
    async fn send(&self, req: RawHttpRequest) -> Result<RawHttpResponse>;

    /// Executes an MCP JSON-RPC HTTP request; for `text/event-stream` responses, stops streaming
    /// as soon as the JSON-RPC message matching `expected_id` arrives.
    async fn send_mcp(
        &self,
        req: RawHttpRequest,
        expected_id: Option<u64>,
        server_name: &str,
    ) -> Result<RawHttpResponse> {
        let resp = self.send(req).await?;
        let ct = resp
            .header("content-type")
            .unwrap_or("")
            .to_ascii_lowercase();
        if resp.status.is_success() && ct.contains("text/event-stream") {
            if let Some(id) = expected_id {
                let matched = extract_sse_jsonrpc_from_bytes(&resp.body, id, server_name)?;
                let mut json_headers = resp.headers;
                json_headers.insert("content-type".to_string(), "application/json".to_string());
                return Ok(RawHttpResponse {
                    status: resp.status,
                    headers: json_headers,
                    body: serde_json::to_vec(&matched)?,
                });
            }
        }
        Ok(resp)
    }
}

pub struct ReqwestTransport {
    client: Client,
}

impl ReqwestTransport {
    pub fn new(default_timeout: Duration) -> Self {
        let client = Client::builder()
            .timeout(default_timeout)
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { client }
    }
}

impl Default for ReqwestTransport {
    fn default() -> Self {
        Self::new(Duration::from_secs(30))
    }
}

fn collect_headers(map: &header::HeaderMap) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in map {
        if let Ok(val) = v.to_str() {
            out.insert(k.as_str().to_ascii_lowercase(), val.to_string());
        }
    }
    out
}

#[async_trait::async_trait]
impl HttpTransport for ReqwestTransport {
    async fn send(&self, req: RawHttpRequest) -> Result<RawHttpResponse> {
        let mut builder = self
            .client
            .request(req.method, req.url)
            .timeout(req.timeout);
        for (k, v) in req.headers {
            builder = builder.header(k, v);
        }
        if !req.body.is_empty() {
            builder = builder.body(req.body);
        }
        let resp = builder.send().await?;
        let status = resp.status();
        let headers = collect_headers(resp.headers());
        let body = resp.bytes().await?.to_vec();
        Ok(RawHttpResponse {
            status,
            headers,
            body,
        })
    }

    async fn send_mcp(
        &self,
        req: RawHttpRequest,
        expected_id: Option<u64>,
        server_name: &str,
    ) -> Result<RawHttpResponse> {
        let timeout = req.timeout;
        let mut builder = self.client.request(req.method, req.url).timeout(timeout);
        for (k, v) in req.headers {
            builder = builder.header(k, v);
        }
        if !req.body.is_empty() {
            builder = builder.body(req.body);
        }
        let resp = builder
            .send()
            .await
            .with_context(|| format!("HTTP request to MCP server '{server_name}' failed"))?;
        let status = resp.status();
        let mut headers = collect_headers(resp.headers());
        let ct = headers
            .get("content-type")
            .cloned()
            .unwrap_or_default()
            .to_ascii_lowercase();

        if status.is_success() && ct.contains("text/event-stream") {
            if let Some(id) = expected_id {
                let matched = read_live_sse_for_id(resp, id, timeout, server_name).await?;
                headers.insert("content-type".to_string(), "application/json".to_string());
                return Ok(RawHttpResponse {
                    status,
                    headers,
                    body: serde_json::to_vec(&matched)?,
                });
            }
        }

        let body = resp
            .bytes()
            .await
            .context("failed reading MCP HTTP response body")?
            .to_vec();
        Ok(RawHttpResponse {
            status,
            headers,
            body,
        })
    }
}

#[derive(Default)]
struct SseFrameParser {
    buf: Vec<u8>,
    event_data: Vec<String>,
}

impl SseFrameParser {
    fn push_chunk(&mut self, chunk: &[u8], expected_id: u64) -> Option<Value> {
        self.buf.extend_from_slice(chunk);
        while let Some(nl_pos) = self.buf.iter().position(|&b| b == b'\n') {
            // Only complete lines are decoded, so multibyte UTF-8 sequences
            // split across network chunks are never corrupted.
            let mut line = String::from_utf8_lossy(&self.buf[..nl_pos]).into_owned();
            self.buf.drain(..=nl_pos);
            if line.ends_with('\r') {
                line.pop();
            }
            if line.is_empty() {
                if !self.event_data.is_empty() {
                    let joined = self.event_data.join("\n");
                    self.event_data.clear();
                    if let Some(found) = match_jsonrpc_id(&joined, expected_id) {
                        return Some(found);
                    }
                }
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            if let Some(rest) = line.strip_prefix("data:") {
                self.event_data
                    .push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
            }
        }
        None
    }

    fn finish(mut self, expected_id: u64) -> Option<Value> {
        let tail = String::from_utf8_lossy(&self.buf).into_owned();
        if !tail.trim().is_empty() {
            if let Some(rest) = tail.trim().strip_prefix("data:") {
                self.event_data.push(rest.trim().to_string());
            }
        }
        if !self.event_data.is_empty() {
            let joined = self.event_data.join("\n");
            return match_jsonrpc_id(&joined, expected_id);
        }
        None
    }
}

fn match_jsonrpc_id(data: &str, expected_id: u64) -> Option<Value> {
    let val: Value = serde_json::from_str(data.trim()).ok()?;
    let is_matching_response = |item: &Value| {
        item.get("method").is_none() && item.get("id").and_then(Value::as_u64) == Some(expected_id)
    };
    match &val {
        Value::Array(items) => items
            .iter()
            .find(|item| is_matching_response(item))
            .cloned(),
        Value::Object(_) if is_matching_response(&val) => Some(val),
        _ => None,
    }
}

pub fn extract_sse_jsonrpc_from_bytes(
    bytes: &[u8],
    expected_id: u64,
    server_name: &str,
) -> Result<Value> {
    let mut parser = SseFrameParser::default();
    if let Some(found) = parser.push_chunk(bytes, expected_id) {
        return Ok(found);
    }
    if let Some(found) = parser.finish(expected_id) {
        return Ok(found);
    }
    Err(anyhow!(
        "SSE stream from MCP server '{server_name}' ended without a response for request id {expected_id}"
    ))
}

async fn read_live_sse_for_id(
    resp: reqwest::Response,
    expected_id: u64,
    timeout: Duration,
    server_name: &str,
) -> Result<Value> {
    let fut = async {
        let mut stream = resp.bytes_stream();
        let mut parser = SseFrameParser::default();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.with_context(|| {
                format!("SSE stream read error from MCP server '{server_name}'")
            })?;
            if let Some(found) = parser.push_chunk(&chunk, expected_id) {
                return Ok(found);
            }
        }
        if let Some(found) = parser.finish(expected_id) {
            return Ok(found);
        }
        Err(anyhow!(
            "SSE stream from MCP server '{server_name}' ended without a response for request id {expected_id}"
        ))
    };

    match tokio::time::timeout(timeout, fut).await {
        Ok(res) => res,
        Err(_) => Err(anyhow!(
            "MCP SSE stream from '{server_name}' timed out after {}s",
            timeout.as_secs()
        )),
    }
}
