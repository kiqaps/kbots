use std::collections::BTreeMap;

use async_trait::async_trait;
use kbots_core::{
    CoreError, InboundWebhookOutcome, InboundWebhookRequest, IntegrationKind, IntegrationProvider,
    IntegrationTestResult, McpServerConfig, Result,
};
use kbots_emulators::StreamableHttpMcpClient;
use serde_json::Value;

/// Generic remote Streamable-HTTP MCP server provider (`mcp_http`).
pub struct McpHttpProvider;

pub fn build_http_headers(config: &Value, secrets: &Value) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    if let Some(obj) = config.get("headers").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                headers.insert(k.clone(), s.to_string());
            }
        }
    }
    if let Some(obj) = secrets.get("headers").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                headers.insert(k.clone(), s.to_string());
            }
        }
    }
    if let Some(tok) = secrets
        .get("bearer_token")
        .or_else(|| secrets.get("token"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        headers.insert(
            "Authorization".to_string(),
            format!("Bearer {}", tok.trim()),
        );
    }
    headers
}

pub fn extract_target_url(config: &Value) -> Option<String> {
    config
        .get("url")
        .or_else(|| config.get("api_base_url"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[async_trait]
impl IntegrationProvider for McpHttpProvider {
    fn kind(&self) -> IntegrationKind {
        IntegrationKind::McpHttp
    }

    async fn test_connection(
        &self,
        config: &Value,
        secrets: &Value,
    ) -> Result<IntegrationTestResult> {
        let url = extract_target_url(config)
            .ok_or_else(|| CoreError::InvalidInput("mcp_http requires config.url".to_string()))?;
        let headers = build_http_headers(config, secrets);
        let mut client = StreamableHttpMcpClient::new(url, headers)?;
        client.initialize().await?;
        let tools_json = client.list_tools().await?;
        let tools: Vec<String> = tools_json
            .into_iter()
            .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(String::from))
            .collect();
        Ok(IntegrationTestResult {
            ok: true,
            tools,
            message: Some("MCP HTTP handshake and tools/list succeeded".to_string()),
        })
    }

    async fn build_mcp_config(
        &self,
        _integration_id: &str,
        name: &str,
        config: &Value,
        secrets: &Value,
    ) -> Result<Option<McpServerConfig>> {
        let url = extract_target_url(config)
            .ok_or_else(|| CoreError::InvalidInput("mcp_http requires config.url".to_string()))?;
        let headers = build_http_headers(config, secrets);
        Ok(Some(McpServerConfig::Http {
            name: name.to_string(),
            url,
            headers,
        }))
    }

    async fn verify_and_parse_webhook(
        &self,
        _config: &Value,
        _secrets: &Value,
        _req: &InboundWebhookRequest,
    ) -> Result<InboundWebhookOutcome> {
        Err(CoreError::InvalidInput(
            "mcp_http integrations do not accept inbound webhooks".to_string(),
        ))
    }
}
