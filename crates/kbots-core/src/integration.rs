use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::error::Result;
use crate::harness::McpServerConfig;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationKind {
    McpHttp,
    McpStdio,
    Slack,
    Github,
}

impl IntegrationKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::McpHttp => "mcp_http",
            Self::McpStdio => "mcp_stdio",
            Self::Slack => "slack",
            Self::Github => "github",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "mcp_http" => Some(Self::McpHttp),
            "mcp_stdio" => Some(Self::McpStdio),
            "slack" => Some(Self::Slack),
            "github" => Some(Self::Github),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct IntegrationTestResult {
    pub ok: bool,
    pub tools: Vec<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundWebhookRequest {
    pub integration_id: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookMatchedEvent {
    pub event_type: String,
    pub external_delivery_id: Option<String>,
    pub payload: serde_json::Value,
    pub filter_context: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum InboundWebhookOutcome {
    ChallengeResponse(serde_json::Value),
    Ignored { reason: String },
    Event(WebhookMatchedEvent),
}

#[async_trait]
pub trait IntegrationProvider: Send + Sync {
    fn kind(&self) -> IntegrationKind;

    async fn test_connection(
        &self,
        config: &serde_json::Value,
        secrets: &serde_json::Value,
    ) -> Result<IntegrationTestResult>;

    async fn build_mcp_config(
        &self,
        integration_id: &str,
        name: &str,
        config: &serde_json::Value,
        secrets: &serde_json::Value,
    ) -> Result<Option<McpServerConfig>>;

    async fn verify_and_parse_webhook(
        &self,
        config: &serde_json::Value,
        secrets: &serde_json::Value,
        req: &InboundWebhookRequest,
    ) -> Result<InboundWebhookOutcome>;
}
