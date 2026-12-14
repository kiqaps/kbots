use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use kbots_core::{
    CoreError, InboundWebhookOutcome, InboundWebhookRequest, IntegrationKind, IntegrationProvider,
    IntegrationTestResult, MCP_PROTOCOL_VERSION, McpServerConfig, Result,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// Owner-only local stdio MCP server provider (`mcp_stdio`).
pub struct McpStdioProvider;

fn extract_stdio_parts(
    config: &Value,
    secrets: &Value,
) -> Result<(String, Vec<String>, BTreeMap<String, String>)> {
    let command = config
        .get("command")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::InvalidInput("mcp_stdio requires config.command".to_string()))?
        .to_string();
    let args: Vec<String> = config
        .get("args")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let mut env = BTreeMap::new();
    if let Some(obj) = config.get("env").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                env.insert(k.clone(), s.to_string());
            }
        }
    }
    if let Some(obj) = secrets.get("env").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                env.insert(k.clone(), s.to_string());
            }
        }
    }
    Ok((command, args, env))
}

#[async_trait]
impl IntegrationProvider for McpStdioProvider {
    fn kind(&self) -> IntegrationKind {
        IntegrationKind::McpStdio
    }

    async fn test_connection(
        &self,
        config: &Value,
        secrets: &Value,
    ) -> Result<IntegrationTestResult> {
        let (command, args, env) = extract_stdio_parts(config, secrets)?;
        let mut cmd = Command::new(&command);
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in &env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| {
            CoreError::Integration(format!("failed to spawn stdio MCP '{command}': {e}"))
        })?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| CoreError::Integration("missing stdin".to_string()))?;
        let mut stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| CoreError::Integration("missing stdout".to_string()))?,
        )
        .lines();

        let probe_res = tokio::time::timeout(Duration::from_secs(5), async {
            let init = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "kbots", "version": env!("CARGO_PKG_VERSION") }
                }
            });
            stdin
                .write_all(format!("{init}\n").as_bytes())
                .await
                .map_err(|e| CoreError::Integration(e.to_string()))?;
            stdin
                .flush()
                .await
                .map_err(|e| CoreError::Integration(e.to_string()))?;
            let _ = stdout
                .next_line()
                .await
                .map_err(|e| CoreError::Integration(e.to_string()))?
                .ok_or_else(|| {
                    CoreError::Integration("stdio MCP exited during initialize".to_string())
                })?;

            let notif = json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized",
                "params": {}
            });
            stdin
                .write_all(format!("{notif}\n").as_bytes())
                .await
                .map_err(|e| CoreError::Integration(e.to_string()))?;

            let list = json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list",
                "params": {}
            });
            stdin
                .write_all(format!("{list}\n").as_bytes())
                .await
                .map_err(|e| CoreError::Integration(e.to_string()))?;
            stdin
                .flush()
                .await
                .map_err(|e| CoreError::Integration(e.to_string()))?;
            let list_line = stdout
                .next_line()
                .await
                .map_err(|e| CoreError::Integration(e.to_string()))?
                .ok_or_else(|| {
                    CoreError::Integration("stdio MCP exited during tools/list".to_string())
                })?;
            let parsed: Value = serde_json::from_str(&list_line)
                .map_err(|e| CoreError::Integration(format!("invalid JSON from stdio MCP: {e}")))?;
            let tools = parsed
                .pointer("/result/tools")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(String::from))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Ok::<Vec<String>, CoreError>(tools)
        })
        .await;

        let _ = child.kill().await;
        let _ = child.wait().await;

        match probe_res {
            Ok(Ok(tools)) => Ok(IntegrationTestResult {
                ok: true,
                tools,
                message: Some("MCP stdio handshake succeeded".to_string()),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(CoreError::Timeout("MCP stdio probe timed out".to_string())),
        }
    }

    async fn build_mcp_config(
        &self,
        _integration_id: &str,
        name: &str,
        config: &Value,
        secrets: &Value,
    ) -> Result<Option<McpServerConfig>> {
        let (command, args, env) = extract_stdio_parts(config, secrets)?;
        Ok(Some(McpServerConfig::Stdio {
            name: name.to_string(),
            command,
            args,
            env,
        }))
    }

    async fn verify_and_parse_webhook(
        &self,
        _config: &Value,
        _secrets: &Value,
        _req: &InboundWebhookRequest,
    ) -> Result<InboundWebhookOutcome> {
        Err(CoreError::InvalidInput(
            "mcp_stdio integrations do not accept inbound webhooks".to_string(),
        ))
    }
}
