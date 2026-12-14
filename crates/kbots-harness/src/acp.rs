use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use kbots_core::{
    ACP_PROTOCOL_VERSION, AgentHarness, AgentStreamEvent, AgentTurnRequest, AgentTurnResult,
    CoreError, HarnessAvailability, HarnessKind, HarnessSessionRef, McpServerConfig, Result,
    new_id,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::sandbox_env::{
    default_scratch_root, find_binary_on_path, prepare_bot_scratch_dir, spawn_sandboxed_process,
    terminate_process_group,
};

#[derive(Debug, Clone)]
pub struct AcpDriverConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub extra_env: BTreeMap<String, String>,
    pub scratch_root: PathBuf,
}

impl AcpDriverConfig {
    pub fn new(name: impl Into<String>, command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            args,
            extra_env: BTreeMap::new(),
            scratch_root: default_scratch_root(),
        }
    }
}

/// Native ACP v1 JSON-RPC 2.0 over stdio driver implementing `AgentHarness`.
pub struct AcpHarness {
    cfg: AcpDriverConfig,
}

impl AcpHarness {
    pub fn new(cfg: AcpDriverConfig) -> Self {
        Self { cfg }
    }

    pub fn config(&self) -> &AcpDriverConfig {
        &self.cfg
    }
}

fn format_acp_mcp_servers(servers: &[McpServerConfig]) -> Vec<Value> {
    servers
        .iter()
        .map(|s| match s {
            McpServerConfig::Http { name, url, headers } => {
                let h_arr: Vec<Value> = headers
                    .iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                json!({
                    "type": "http",
                    "name": name,
                    "url": url,
                    "headers": h_arr
                })
            }
            McpServerConfig::Stdio {
                name,
                command,
                args,
                env,
            } => {
                let e_arr: Vec<Value> = env
                    .iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                json!({
                    "type": "stdio",
                    "name": name,
                    "command": command,
                    "args": args,
                    "env": e_arr
                })
            }
        })
        .collect()
}

fn build_prompt_text(req: &AgentTurnRequest, resumed: bool) -> String {
    let mut sections = Vec::new();
    if !resumed && !req.system_prompt.trim().is_empty() {
        sections.push(format!(
            "[System Instructions]\n{}",
            req.system_prompt.trim()
        ));
    }
    if !resumed && !req.recent_history.is_empty() {
        let mut hist = String::from("[Previous Thread Context]\n");
        for item in &req.recent_history {
            let trimmed: String = item.content.chars().take(400).collect();
            hist.push_str(&format!("{}: {}\n", item.role, trimmed));
        }
        sections.push(hist);
    }
    sections.push(req.user_message.clone());
    sections.join("\n\n")
}

async fn write_rpc(
    writer: &mut BufWriter<tokio::process::ChildStdin>,
    payload: &Value,
) -> Result<()> {
    let mut line = serde_json::to_string(payload)
        .map_err(|e| CoreError::Harness(format!("serialize ACP RPC failed: {e}")))?;
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|e| CoreError::Harness(format!("write ACP stdin failed: {e}")))?;
    writer
        .flush()
        .await
        .map_err(|e| CoreError::Harness(format!("flush ACP stdin failed: {e}")))?;
    Ok(())
}

async fn read_rpc_response(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    expected_id: u64,
    tx: Option<&mpsc::Sender<AgentStreamEvent>>,
    accumulated_text: &mut String,
) -> Result<Value> {
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| CoreError::Harness(format!("read ACP stdout failed: {e}")))?
    {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => continue,
        };

        if val.get("method").and_then(|v| v.as_str()) == Some("session/update") {
            if let Some(tx) = tx {
                forward_session_update(&val, tx, accumulated_text).await;
            }
            continue;
        }

        if val.get("id").and_then(|v| v.as_u64()) == Some(expected_id) {
            if let Some(err) = val.get("error") {
                let code = err.get("code").and_then(|v| v.as_i64()).unwrap_or(-32000);
                let msg = err
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown ACP error");
                return Err(CoreError::Harness(format!("ACP error {code}: {msg}")));
            }
            return Ok(val.get("result").cloned().unwrap_or(Value::Null));
        }
    }
    Err(CoreError::Harness(
        "ACP agent process exited before responding".to_string(),
    ))
}

async fn forward_session_update(
    msg: &Value,
    tx: &mpsc::Sender<AgentStreamEvent>,
    accumulated_text: &mut String,
) {
    let Some(update) = msg.pointer("/params/update") else {
        return;
    };
    match update.get("sessionUpdate").and_then(|v| v.as_str()) {
        Some("agent_message_chunk") => {
            if let Some(text) = update.pointer("/content/text").and_then(|v| v.as_str()) {
                accumulated_text.push_str(text);
                let _ = tx
                    .send(AgentStreamEvent::TextDelta {
                        text: text.to_string(),
                    })
                    .await;
            }
        }
        Some("agent_thought_chunk") => {
            if let Some(text) = update.pointer("/content/text").and_then(|v| v.as_str()) {
                let _ = tx
                    .send(AgentStreamEvent::ThinkingDelta {
                        text: text.to_string(),
                    })
                    .await;
            }
        }
        Some("tool_call") => {
            let id = update
                .get("toolCallId")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(new_id);
            let title = update
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("tool");
            let server_name = update
                .pointer("/_meta/serverName")
                .and_then(|v| v.as_str())
                .map(String::from)
                .or_else(|| title.split_once('.').map(|(s, _)| s.to_string()))
                .unwrap_or_else(|| "mcp".to_string());
            let tool_name = update
                .pointer("/_meta/toolName")
                .and_then(|v| v.as_str())
                .map(String::from)
                .or_else(|| title.split_once('.').map(|(_, t)| t.to_string()))
                .unwrap_or_else(|| title.to_string());
            let arguments_json = update.get("rawInput").cloned().unwrap_or_else(|| json!({}));
            let _ = tx
                .send(AgentStreamEvent::ToolCallStart {
                    id,
                    server_name,
                    tool_name,
                    arguments_json,
                })
                .await;
        }
        Some("tool_call_update") => {
            let status = update
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("completed");
            if status == "completed" || status == "failed" {
                let id = update
                    .get("toolCallId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let preview = update
                    .get("rawOutput")
                    .and_then(|v| v.as_str().map(String::from).or_else(|| Some(v.to_string())))
                    .or_else(|| {
                        update
                            .pointer("/content/0/content/text")
                            .and_then(|v| v.as_str())
                            .map(String::from)
                    })
                    .unwrap_or_default();
                let _ = tx
                    .send(AgentStreamEvent::ToolCallResult {
                        id,
                        is_error: status == "failed",
                        output_preview: preview,
                    })
                    .await;
            }
        }
        _ => {}
    }
}

#[async_trait]
impl AgentHarness for AcpHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Acp
    }

    async fn probe(&self) -> Result<HarnessAvailability> {
        let found = find_binary_on_path(&self.cfg.command);
        let Some(path) = found else {
            return Ok(HarnessAvailability {
                kind: HarnessKind::Acp,
                name: self.cfg.name.clone(),
                available: false,
                binary_path: None,
                version: None,
                protocol_version: None,
                message: Some(format!("binary '{}' not found on PATH", self.cfg.command)),
            });
        };

        let scratch_dir = prepare_bot_scratch_dir(&self.cfg.scratch_root, "_probe")?;
        let mut child = spawn_sandboxed_process(
            &path.to_string_lossy(),
            &self.cfg.args,
            &scratch_dir,
            &self.cfg.extra_env,
            &kbots_core::HostSecurityPolicy::SandboxOnly,
        )?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CoreError::Harness("missing stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CoreError::Harness("missing stdout".to_string()))?;
        let mut writer = BufWriter::new(stdin);
        let mut lines = BufReader::new(stdout).lines();

        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": ACP_PROTOCOL_VERSION,
                "clientCapabilities": {
                    "fs": { "readTextFile": false, "writeTextFile": false },
                    "terminal": false
                },
                "clientInfo": { "name": "kbots", "version": env!("CARGO_PKG_VERSION") }
            }
        });

        let mut sink = String::new();
        let probe_res = tokio::time::timeout(Duration::from_secs(5), async {
            write_rpc(&mut writer, &init_req).await?;
            read_rpc_response(&mut lines, 1, None, &mut sink).await
        })
        .await;

        terminate_process_group(&mut child).await;

        match probe_res {
            Ok(Ok(result)) => Ok(HarnessAvailability {
                kind: HarnessKind::Acp,
                name: self.cfg.name.clone(),
                available: true,
                binary_path: Some(path.display().to_string()),
                version: result
                    .pointer("/agentInfo/version")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                protocol_version: result
                    .get("protocolVersion")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32),
                message: Some("ACP v1 handshake succeeded".to_string()),
            }),
            Ok(Err(e)) => Ok(HarnessAvailability {
                kind: HarnessKind::Acp,
                name: self.cfg.name.clone(),
                available: false,
                binary_path: Some(path.display().to_string()),
                version: None,
                protocol_version: None,
                message: Some(format!("ACP handshake failed: {e}")),
            }),
            Err(_) => Ok(HarnessAvailability {
                kind: HarnessKind::Acp,
                name: self.cfg.name.clone(),
                available: false,
                binary_path: Some(path.display().to_string()),
                version: None,
                protocol_version: None,
                message: Some("ACP initialize handshake timed out".to_string()),
            }),
        }
    }

    async fn run_turn(
        &self,
        req: AgentTurnRequest,
        tx: mpsc::Sender<AgentStreamEvent>,
        cancel: CancellationToken,
    ) -> Result<AgentTurnResult> {
        // Resolve effective command/args/env (bot harness_config may override command/args/extra_env)
        let cmd_str = req
            .harness_config
            .get("command")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.cfg.command)
            .to_string();
        let args: Vec<String> = req
            .harness_config
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_else(|| self.cfg.args.clone());
        let mut extra_env = self.cfg.extra_env.clone();
        if let Some(env_obj) = req.harness_config.get("env").and_then(|v| v.as_object()) {
            for (k, v) in env_obj {
                if let Some(vs) = v.as_str() {
                    extra_env.insert(k.clone(), vs.to_string());
                }
            }
        }

        let scratch_dir = prepare_bot_scratch_dir(&self.cfg.scratch_root, &req.bot_id)?;
        let mut child = spawn_sandboxed_process(
            &cmd_str,
            &args,
            &scratch_dir,
            &extra_env,
            &req.security_policy,
        )?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CoreError::Harness("missing child stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CoreError::Harness("missing child stdout".to_string()))?;
        let mut writer = BufWriter::new(stdin);
        let mut lines = BufReader::new(stdout).lines();

        let mut accumulated_text = String::new();

        // 1. ACP v1 initialize with strict SandboxOnly clientCapabilities
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": ACP_PROTOCOL_VERSION,
                "clientCapabilities": {
                    "fs": {
                        "readTextFile": false,
                        "writeTextFile": false
                    },
                    "terminal": false
                },
                "clientInfo": {
                    "name": "kbots",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        });
        let init_result = match async {
            write_rpc(&mut writer, &init_req).await?;
            read_rpc_response(&mut lines, 1, None, &mut accumulated_text).await
        }
        .await
        {
            Ok(v) => v,
            Err(e) => {
                terminate_process_group(&mut child).await;
                return Err(e);
            }
        };

        let supports_load = init_result
            .pointer("/agentCapabilities/loadSession")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let supports_http_mcp = init_result
            .pointer("/agentCapabilities/mcpCapabilities/http")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let has_http_mcp = req
            .mcp_servers
            .iter()
            .any(|s| matches!(s, McpServerConfig::Http { .. }));
        if has_http_mcp && !supports_http_mcp {
            terminate_process_group(&mut child).await;
            return Err(CoreError::Harness(
                "ACP agent does not advertise HTTP MCP capability (mcpCapabilities.http=false)"
                    .to_string(),
            ));
        }

        let acp_mcps = format_acp_mcp_servers(&req.mcp_servers);
        let cwd_str = scratch_dir.to_string_lossy().to_string();

        // 2. Driver-scoped session/load OR fallback to session/new
        let mut resumed = false;
        let mut session_id: Option<String> = None;

        if supports_load
            && let Some(existing) = &req.existing_session
            && existing.driver == req.driver_key
        {
            let load_req = json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/load",
                "params": {
                    "sessionId": existing.session_id,
                    "cwd": cwd_str,
                    "mcpServers": acp_mcps
                }
            });
            if write_rpc(&mut writer, &load_req).await.is_ok()
                && read_rpc_response(&mut lines, 2, None, &mut accumulated_text)
                    .await
                    .is_ok()
            {
                session_id = Some(existing.session_id.clone());
                resumed = true;
            }
        }

        let session_id = match session_id {
            Some(sid) => sid,
            None => {
                let new_req = json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "session/new",
                    "params": {
                        "cwd": cwd_str,
                        "mcpServers": acp_mcps
                    }
                });
                let new_res = match async {
                    write_rpc(&mut writer, &new_req).await?;
                    read_rpc_response(&mut lines, 3, None, &mut accumulated_text).await
                }
                .await
                {
                    Ok(v) => v,
                    Err(e) => {
                        terminate_process_group(&mut child).await;
                        return Err(e);
                    }
                };
                new_res
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .ok_or_else(|| {
                        CoreError::Harness("session/new missing sessionId".to_string())
                    })?
            }
        };

        let _ = tx
            .send(AgentStreamEvent::SessionEstablished {
                driver: req.driver_key.clone(),
                harness_session_id: session_id.clone(),
            })
            .await;

        // 3. Execute session/prompt with concurrent CancellationToken monitoring
        let prompt_text = build_prompt_text(&req, resumed);
        let prompt_req = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{ "type": "text", "text": prompt_text }]
            }
        });
        if let Err(e) = write_rpc(&mut writer, &prompt_req).await {
            terminate_process_group(&mut child).await;
            return Err(e);
        }

        let prompt_outcome = tokio::select! {
            _ = cancel.cancelled() => {
                let cancel_notif = json!({
                    "jsonrpc": "2.0",
                    "method": "session/cancel",
                    "params": { "sessionId": session_id }
                });
                let _ = write_rpc(&mut writer, &cancel_notif).await;
                let _ = tokio::time::timeout(
                    Duration::from_millis(200),
                    read_rpc_response(&mut lines, 4, Some(&tx), &mut accumulated_text),
                )
                .await;
                terminate_process_group(&mut child).await;
                return Err(CoreError::Cancelled("ACP turn cancelled".to_string()));
            }
            res = read_rpc_response(&mut lines, 4, Some(&tx), &mut accumulated_text) => res,
        };

        terminate_process_group(&mut child).await;

        let result_val = prompt_outcome?;
        if result_val.get("stopReason").and_then(|v| v.as_str()) == Some("cancelled") {
            return Err(CoreError::Cancelled(
                "ACP agent returned cancelled".to_string(),
            ));
        }

        let _ = tx.send(AgentStreamEvent::Completed { usage: None }).await;

        Ok(AgentTurnResult {
            session: Some(HarnessSessionRef {
                driver: req.driver_key,
                session_id,
            }),
            full_text: accumulated_text,
            usage: None,
        })
    }
}
