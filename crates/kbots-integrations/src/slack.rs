use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use hmac::{Hmac, Mac};
use kbots_core::{
    CoreError, InboundWebhookOutcome, InboundWebhookRequest, IntegrationKind, IntegrationProvider,
    IntegrationTestResult, McpServerConfig, Result, WebhookMatchedEvent,
};
use serde_json::{Value, json};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

pub const DEFAULT_SLACK_API_BASE: &str = "https://slack.com/api";

/// Slack reference connector behind `IntegrationProvider`.
pub struct SlackProvider;

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| CoreError::Integration(format!("failed to build Slack HTTP client: {e}")))
}

pub fn slack_api_base(config: &Value) -> String {
    config
        .get("api_base_url")
        .or_else(|| config.get("url"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_SLACK_API_BASE.to_string())
}

pub fn slack_bot_token(secrets: &Value) -> Result<String> {
    secrets
        .get("bot_token")
        .or_else(|| secrets.get("token"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Integration("Slack integration missing bot_token secret".to_string())
        })
}

pub fn slack_signing_secret(secrets: &Value) -> Result<String> {
    secrets
        .get("signing_secret")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Unauthorized("Slack integration missing signing_secret".to_string())
        })
}

pub fn slack_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "slack_list_channels",
            "description": "List Slack channels",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "slack_read_history",
            "description": "Read recent messages from a Slack channel",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "channel": { "type": "string", "description": "Slack channel ID" },
                    "limit": { "type": "integer", "description": "Maximum number of messages to retrieve (default 20)" }
                }
            }
        }),
        json!({
            "name": "slack_post_message",
            "description": "Post a message to a Slack channel",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "channel": { "type": "string", "description": "Target Slack channel ID" },
                    "text": { "type": "string", "description": "Message text to post" }
                },
                "required": ["channel", "text"]
            }
        }),
    ]
}

pub async fn execute_slack_tool(
    config: &Value,
    secrets: &Value,
    tool: &str,
    args: &Value,
) -> Result<String> {
    let base = slack_api_base(config);
    let token = slack_bot_token(secrets)?;
    let client = http_client()?;

    match tool {
        "slack_list_channels" => {
            let resp: Value = client
                .get(format!("{base}/conversations.list"))
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| CoreError::Integration(format!("Slack request failed: {e}")))?
                .json()
                .await
                .map_err(|e| CoreError::Integration(format!("Slack JSON failed: {e}")))?;
            Ok(resp.to_string())
        }
        "slack_read_history" => {
            let channel = args
                .get("channel")
                .and_then(|v| v.as_str())
                .unwrap_or("C001");
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20);
            let resp: Value = client
                .get(format!("{base}/conversations.history"))
                .query(&[("channel", channel), ("limit", &limit.to_string())])
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| CoreError::Integration(format!("Slack request failed: {e}")))?
                .json()
                .await
                .map_err(|e| CoreError::Integration(format!("Slack JSON failed: {e}")))?;
            Ok(resp.to_string())
        }
        "slack_post_message" => {
            let channel = args
                .get("channel")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("slack_post_message requires 'channel'".to_string())
                })?;
            let text = args.get("text").and_then(|v| v.as_str()).ok_or_else(|| {
                CoreError::InvalidInput("slack_post_message requires 'text'".to_string())
            })?;
            let resp: Value = client
                .post(format!("{base}/chat.postMessage"))
                .bearer_auth(&token)
                .json(&json!({ "channel": channel, "text": text }))
                .send()
                .await
                .map_err(|e| CoreError::Integration(format!("Slack request failed: {e}")))?
                .json()
                .await
                .map_err(|e| CoreError::Integration(format!("Slack JSON failed: {e}")))?;
            if resp.get("ok") != Some(&Value::Bool(true)) {
                return Err(CoreError::Integration(format!("Slack API error: {resp}")));
            }
            Ok(resp.to_string())
        }
        other => Err(CoreError::NotFound(format!("unknown Slack tool '{other}'"))),
    }
}

fn verify_slack_signature(
    secret: &str,
    timestamp_str: &str,
    body: &[u8],
    provided_sig: &str,
) -> bool {
    let Ok(ts) = timestamp_str.trim().parse::<i64>() else {
        return false;
    };
    let now = Utc::now().timestamp();
    if (now - ts).abs() > 300 {
        return false;
    }
    let Some(hex_part) = provided_sig.trim().strip_prefix("v0=") else {
        return false;
    };
    let Ok(sig_bytes) = hex::decode(hex_part) else {
        return false;
    };
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
    mac.update(format!("v0:{ts}:").as_bytes());
    mac.update(body);
    mac.verify_slice(&sig_bytes).is_ok()
}

#[async_trait]
impl IntegrationProvider for SlackProvider {
    fn kind(&self) -> IntegrationKind {
        IntegrationKind::Slack
    }

    async fn test_connection(
        &self,
        config: &Value,
        secrets: &Value,
    ) -> Result<IntegrationTestResult> {
        let base = slack_api_base(config);
        let token = slack_bot_token(secrets)?;
        let client = http_client()?;
        let resp: Value = client
            .post(format!("{base}/auth.test"))
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| CoreError::Integration(format!("Slack auth.test failed: {e}")))?
            .json()
            .await
            .map_err(|e| CoreError::Integration(format!("Slack auth.test JSON failed: {e}")))?;

        if resp.get("ok") != Some(&Value::Bool(true)) {
            return Err(CoreError::Integration(format!(
                "Slack auth.test rejected: {resp}"
            )));
        }
        Ok(IntegrationTestResult {
            ok: true,
            tools: vec![
                "slack_list_channels".to_string(),
                "slack_read_history".to_string(),
                "slack_post_message".to_string(),
            ],
            message: Some(format!(
                "Connected to Slack team '{}'",
                resp.get("team")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
            )),
        })
    }

    async fn build_mcp_config(
        &self,
        _integration_id: &str,
        _name: &str,
        _config: &Value,
        _secrets: &Value,
    ) -> Result<Option<McpServerConfig>> {
        // Mounted dynamically inside kbots-server at /mcp/integrations/{id}
        Ok(None)
    }

    async fn verify_and_parse_webhook(
        &self,
        _config: &Value,
        secrets: &Value,
        req: &InboundWebhookRequest,
    ) -> Result<InboundWebhookOutcome> {
        let secret = slack_signing_secret(secrets)?;
        let ts = req
            .headers
            .get("x-slack-request-timestamp")
            .ok_or_else(|| {
                CoreError::Unauthorized("missing X-Slack-Request-Timestamp".to_string())
            })?;
        let sig = req
            .headers
            .get("x-slack-signature")
            .ok_or_else(|| CoreError::Unauthorized("missing X-Slack-Signature".to_string()))?;

        if !verify_slack_signature(&secret, ts, &req.body, sig) {
            return Err(CoreError::Unauthorized(
                "invalid Slack signature".to_string(),
            ));
        }

        let payload: Value = serde_json::from_slice(&req.body)
            .map_err(|e| CoreError::InvalidInput(format!("invalid Slack JSON payload: {e}")))?;

        if payload.get("type").and_then(|v| v.as_str()) == Some("url_verification") {
            let challenge = payload
                .get("challenge")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            return Ok(InboundWebhookOutcome::ChallengeResponse(json!({
                "challenge": challenge
            })));
        }

        // Bot-authored event loop prevention
        let event_obj = payload.get("event").cloned().unwrap_or_else(|| json!({}));
        if event_obj.get("bot_id").is_some()
            || event_obj.get("subtype").and_then(|v| v.as_str()) == Some("bot_message")
        {
            return Ok(InboundWebhookOutcome::Ignored {
                reason: "bot-authored Slack event ignored to prevent loops".to_string(),
            });
        }

        let event_type = event_obj
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("message")
            .to_string();
        let delivery_id = payload
            .get("event_id")
            .and_then(|v| v.as_str())
            .map(String::from);
        let channel = event_obj
            .get("channel")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        Ok(InboundWebhookOutcome::Event(WebhookMatchedEvent {
            event_type,
            external_delivery_id: delivery_id,
            payload,
            filter_context: json!({ "channel": channel }),
        }))
    }
}
