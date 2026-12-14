use std::time::Duration;

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use kbots_core::{
    CoreError, InboundWebhookOutcome, InboundWebhookRequest, IntegrationKind, IntegrationProvider,
    IntegrationTestResult, McpServerConfig, Result, WebhookMatchedEvent,
};
use serde_json::{Value, json};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

pub const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";

/// GitHub reference connector behind `IntegrationProvider`.
pub struct GitHubProvider;

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .user_agent("kbots-v1")
        .build()
        .map_err(|e| CoreError::Integration(format!("failed to build GitHub HTTP client: {e}")))
}

pub fn github_api_base(config: &Value) -> String {
    config
        .get("api_base_url")
        .or_else(|| config.get("url"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GITHUB_API_BASE.to_string())
}

pub fn github_token(secrets: &Value) -> Result<String> {
    secrets
        .get("token")
        .or_else(|| secrets.get("access_token"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Integration("GitHub integration missing token secret".to_string())
        })
}

pub fn github_webhook_secret(secrets: &Value) -> Result<String> {
    secrets
        .get("webhook_secret")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Unauthorized("GitHub integration missing webhook_secret".to_string())
        })
}

pub fn github_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "github_list_issues",
            "description": "List issues in a GitHub repository",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "owner": { "type": "string", "description": "Repository owner (optional if integration default_repo is configured)" },
                    "repo": { "type": "string", "description": "Repository name or owner/repo (optional if integration default_repo is configured)" }
                }
            }
        }),
        json!({
            "name": "github_list_pulls",
            "description": "List pull requests in a GitHub repository",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "owner": { "type": "string", "description": "Repository owner (optional if integration default_repo is configured)" },
                    "repo": { "type": "string", "description": "Repository name or owner/repo (optional if integration default_repo is configured)" }
                }
            }
        }),
        json!({
            "name": "github_comment_issue",
            "description": "Post a comment on a GitHub issue or PR",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "owner": { "type": "string", "description": "Repository owner (optional if integration default_repo is configured)" },
                    "repo": { "type": "string", "description": "Repository name or owner/repo (optional if integration default_repo is configured)" },
                    "issue_number": { "type": "integer", "description": "Issue or pull request number" },
                    "body": { "type": "string", "description": "Comment markdown body" }
                },
                "required": ["issue_number", "body"]
            }
        }),
        json!({
            "name": "github_create_issue",
            "description": "Create a new GitHub issue",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "owner": { "type": "string", "description": "Repository owner (optional if integration default_repo is configured)" },
                    "repo": { "type": "string", "description": "Repository name or owner/repo (optional if integration default_repo is configured)" },
                    "title": { "type": "string", "description": "Issue title" },
                    "body": { "type": "string", "description": "Optional issue body" }
                },
                "required": ["title"]
            }
        }),
    ]
}

fn resolve_owner_repo(config: &Value, args: &Value) -> Result<(String, String)> {
    if let (Some(o), Some(r)) = (
        args.get("owner").and_then(|v| v.as_str()),
        args.get("repo").and_then(|v| v.as_str()),
    ) && !r.contains('/')
    {
        return Ok((o.to_string(), r.to_string()));
    }
    let combined = args
        .get("repo")
        .and_then(|v| v.as_str())
        .or_else(|| config.get("default_repo").and_then(|v| v.as_str()))
        .ok_or_else(|| {
            CoreError::InvalidInput(
                "GitHub tool requires 'owner'/'repo' or 'repo=\"owner/name\"'".to_string(),
            )
        })?;
    let (o, r) = combined.split_once('/').ok_or_else(|| {
        CoreError::InvalidInput(format!(
            "invalid repo format '{combined}', expected owner/name"
        ))
    })?;
    Ok((o.to_string(), r.to_string()))
}

pub async fn execute_github_tool(
    config: &Value,
    secrets: &Value,
    tool: &str,
    args: &Value,
) -> Result<String> {
    let base = github_api_base(config);
    let token = github_token(secrets)?;
    let client = http_client()?;
    let (owner, repo) = resolve_owner_repo(config, args)?;

    match tool {
        "github_list_issues" => {
            let resp = client
                .get(format!("{base}/repos/{owner}/{repo}/issues"))
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| CoreError::Integration(format!("GitHub request failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(CoreError::Integration(format!(
                    "GitHub list_issues returned HTTP {}",
                    resp.status()
                )));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| CoreError::Integration(e.to_string()))?;
            Ok(val.to_string())
        }
        "github_list_pulls" => {
            let resp = client
                .get(format!("{base}/repos/{owner}/{repo}/pulls"))
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| CoreError::Integration(format!("GitHub request failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(CoreError::Integration(format!(
                    "GitHub list_pulls returned HTTP {}",
                    resp.status()
                )));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| CoreError::Integration(e.to_string()))?;
            Ok(val.to_string())
        }
        "github_comment_issue" => {
            let number = args
                .get("issue_number")
                .or_else(|| args.get("number"))
                .or_else(|| args.get("issue"))
                .and_then(|v| v.as_u64())
                .ok_or_else(|| {
                    CoreError::InvalidInput(
                        "github_comment_issue requires 'issue_number' or 'number'".to_string(),
                    )
                })?;
            let body = args.get("body").and_then(|v| v.as_str()).ok_or_else(|| {
                CoreError::InvalidInput("github_comment_issue requires 'body'".to_string())
            })?;
            let resp = client
                .post(format!(
                    "{base}/repos/{owner}/{repo}/issues/{number}/comments"
                ))
                .bearer_auth(&token)
                .json(&json!({ "body": body }))
                .send()
                .await
                .map_err(|e| CoreError::Integration(format!("GitHub request failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(CoreError::Integration(format!(
                    "GitHub comment_issue returned HTTP {}",
                    resp.status()
                )));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| CoreError::Integration(e.to_string()))?;
            Ok(val.to_string())
        }
        "github_create_issue" => {
            let title = args.get("title").and_then(|v| v.as_str()).ok_or_else(|| {
                CoreError::InvalidInput("github_create_issue requires 'title'".to_string())
            })?;
            let body = args.get("body").and_then(|v| v.as_str()).unwrap_or("");
            let resp = client
                .post(format!("{base}/repos/{owner}/{repo}/issues"))
                .bearer_auth(&token)
                .json(&json!({ "title": title, "body": body }))
                .send()
                .await
                .map_err(|e| CoreError::Integration(format!("GitHub request failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(CoreError::Integration(format!(
                    "GitHub create_issue returned HTTP {}",
                    resp.status()
                )));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| CoreError::Integration(e.to_string()))?;
            Ok(val.to_string())
        }
        other => Err(CoreError::NotFound(format!(
            "unknown GitHub tool '{other}'"
        ))),
    }
}

fn verify_github_signature(secret: &str, body: &[u8], provided_sig: &str) -> bool {
    let Some(hex_part) = provided_sig.trim().strip_prefix("sha256=") else {
        return false;
    };
    let Ok(sig_bytes) = hex::decode(hex_part) else {
        return false;
    };
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
    mac.update(body);
    mac.verify_slice(&sig_bytes).is_ok()
}

#[async_trait]
impl IntegrationProvider for GitHubProvider {
    fn kind(&self) -> IntegrationKind {
        IntegrationKind::Github
    }

    async fn test_connection(
        &self,
        config: &Value,
        secrets: &Value,
    ) -> Result<IntegrationTestResult> {
        let base = github_api_base(config);
        let token = github_token(secrets)?;
        let client = http_client()?;
        let resp = client
            .get(format!("{base}/user"))
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| CoreError::Integration(format!("GitHub /user failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(CoreError::Integration(format!(
                "GitHub auth failed with HTTP {}",
                resp.status()
            )));
        }
        let val: Value = resp
            .json()
            .await
            .map_err(|e| CoreError::Integration(e.to_string()))?;
        Ok(IntegrationTestResult {
            ok: true,
            tools: vec![
                "github_list_issues".to_string(),
                "github_list_pulls".to_string(),
                "github_comment_issue".to_string(),
                "github_create_issue".to_string(),
            ],
            message: Some(format!(
                "Connected to GitHub as '{}'",
                val.get("login")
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
        let secret = github_webhook_secret(secrets)?;
        let sig = req
            .headers
            .get("x-hub-signature-256")
            .ok_or_else(|| CoreError::Unauthorized("missing X-Hub-Signature-256".to_string()))?;
        if !verify_github_signature(&secret, &req.body, sig) {
            return Err(CoreError::Unauthorized(
                "invalid GitHub signature".to_string(),
            ));
        }

        let payload: Value = serde_json::from_slice(&req.body)
            .map_err(|e| CoreError::InvalidInput(format!("invalid GitHub JSON payload: {e}")))?;
        let base_event = req
            .headers
            .get("x-github-event")
            .cloned()
            .unwrap_or_else(|| "unknown".to_string());
        let action = payload.get("action").and_then(|v| v.as_str());
        let event_type = match action {
            Some(act) if !act.is_empty() => format!("{base_event}.{act}"),
            _ => base_event,
        };
        let delivery_id = req.headers.get("x-github-delivery").cloned();
        let repo = payload
            .pointer("/repository/full_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        Ok(InboundWebhookOutcome::Event(WebhookMatchedEvent {
            event_type,
            external_delivery_id: delivery_id,
            payload,
            filter_context: json!({ "repo": repo }),
        }))
    }
}
