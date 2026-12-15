use std::collections::BTreeMap;
use std::time::Duration;

use kbots_core::{
    CoreError, HEADER_MCP_PROTOCOL_VERSION, HEADER_MCP_SESSION_ID, MCP_PROTOCOL_VERSION, Result,
};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};

/// Minimal, spec-compliant Streamable-HTTP MCP (2025-06-18) client.
/// Follows the full lifecycle: initialize -> notifications/initialized -> tools/list -> tools/call.
/// Disables automatic redirects to avoid leaking Authorization headers across origins.
pub struct StreamableHttpMcpClient {
    http: reqwest::Client,
    url: String,
    extra_headers: BTreeMap<String, String>,
    session_id: Option<String>,
    next_id: u64,
}

impl StreamableHttpMcpClient {
    pub fn new(url: String, extra_headers: BTreeMap<String, String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| CoreError::Integration(format!("failed to build MCP HTTP client: {e}")))?;
        Ok(Self {
            http,
            url,
            extra_headers,
            session_id: None,
            next_id: 1,
        })
    }

    fn build_headers(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        headers.insert(
            HeaderName::from_static("mcp-protocol-version"),
            HeaderValue::from_static(MCP_PROTOCOL_VERSION),
        );
        if let Some(sid) = &self.session_id {
            let name = HeaderName::from_bytes(HEADER_MCP_SESSION_ID.to_lowercase().as_bytes())
                .map_err(|e| CoreError::Integration(e.to_string()))?;
            let val = HeaderValue::from_str(sid)
                .map_err(|e| CoreError::Integration(format!("invalid session header: {e}")))?;
            headers.insert(name, val);
        }
        for (k, v) in &self.extra_headers {
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| CoreError::Integration(format!("invalid header name '{k}': {e}")))?;
            let val = HeaderValue::from_str(v)
                .map_err(|e| CoreError::Integration(format!("invalid header value '{k}': {e}")))?;
            headers.insert(name, val);
        }
        Ok(headers)
    }

    async fn post_rpc(&mut self, payload: Value) -> Result<Option<Value>> {
        let headers = self.build_headers()?;
        let resp = self
            .http
            .post(&self.url)
            .headers(headers)
            .json(&payload)
            .send()
            .await
            .map_err(|e| {
                CoreError::Integration(format!("MCP request to {} failed: {e}", self.url))
            })?;

        let status = resp.status();
        if let Some(sid) = resp
            .headers()
            .get(HEADER_MCP_SESSION_ID)
            .or_else(|| resp.headers().get("mcp-session-id"))
            && let Ok(sid_str) = sid.to_str()
            && !sid_str.is_empty()
        {
            self.session_id = Some(sid_str.to_string());
        }

        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let text = resp
            .text()
            .await
            .map_err(|e| CoreError::Integration(format!("MCP read body failed: {e}")))?;

        if !status.is_success() {
            return Err(CoreError::Integration(format!(
                "MCP server {} returned HTTP {}: {}",
                self.url, status, text
            )));
        }

        if status.as_u16() == 202 || text.trim().is_empty() {
            return Ok(None);
        }

        let json_val = if content_type.contains("text/event-stream")
            || text.starts_with("event:")
            || text.starts_with("data:")
        {
            parse_sse_json_rpc(&text)?
        } else {
            serde_json::from_str::<Value>(&text).map_err(|e| {
                CoreError::Integration(format!(
                    "invalid MCP JSON response from {}: {e}: {text}",
                    self.url
                ))
            })?
        };

        if let Some(err) = json_val.get("error") {
            let code = err.get("code").and_then(|v| v.as_i64()).unwrap_or(-32000);
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown MCP error");
            return Err(CoreError::Integration(format!("MCP error {code}: {msg}")));
        }

        Ok(Some(json_val))
    }

    pub async fn initialize(&mut self) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let resp = self
            .post_rpc(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "initialize",
                "params": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "kbots-mcp-client",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }))
            .await?
            .ok_or_else(|| CoreError::Integration("empty MCP initialize response".to_string()))?;

        // Send notifications/initialized per MCP 2025-06-18 lifecycle
        let _ = self
            .post_rpc(json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized",
                "params": {}
            }))
            .await?;

        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn list_tools(&mut self) -> Result<Vec<Value>> {
        let id = self.next_id;
        self.next_id += 1;
        let resp = self
            .post_rpc(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/list",
                "params": {}
            }))
            .await?
            .ok_or_else(|| CoreError::Integration("empty MCP tools/list response".to_string()))?;
        let tools = resp
            .pointer("/result/tools")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(tools)
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let resp = self
            .post_rpc(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {
                    "name": name,
                    "arguments": arguments
                }
            }))
            .await?
            .ok_or_else(|| CoreError::Integration("empty MCP tools/call response".to_string()))?;
        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Best-effort MCP Streamable-HTTP session termination (`DELETE` with `Mcp-Session-Id`).
    pub async fn close(&mut self) {
        if self.session_id.is_none() {
            return;
        }
        if let Ok(headers) = self.build_headers() {
            let _ = self
                .http
                .delete(&self.url)
                .headers(headers)
                .timeout(Duration::from_secs(2))
                .send()
                .await;
        }
        self.session_id = None;
    }
}

fn parse_sse_json_rpc(body: &str) -> Result<Value> {
    let mut last_json = None;
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(data) = trimmed.strip_prefix("data:") {
            let payload = data.trim();
            if payload.is_empty() || payload == "[DONE]" {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(payload) {
                last_json = Some(val);
            }
        }
    }
    last_json.ok_or_else(|| {
        CoreError::Integration(format!(
            "no JSON-RPC payload found in MCP SSE body (protocol {}): {}",
            HEADER_MCP_PROTOCOL_VERSION,
            &body[..body.len().min(200)]
        ))
    })
}
