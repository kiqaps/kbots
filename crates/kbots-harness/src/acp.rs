use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use kbots_core::{
    ACP_PROTOCOL_VERSION, AgentHarness, AgentStreamEvent, AgentTurnRequest, AgentTurnResult,
    CoreError, HarnessAvailability, HarnessKind, HarnessSessionRef, McpServerConfig, Result,
    new_id,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::presets::{
    AcpPresetDescriptor, check_min_version, parse_semver_triple, resolve_acp_config,
};
use crate::sandbox_env::{
    default_scratch_root, find_binary_on_path, prepare_bot_scratch_dir, spawn_sandboxed_process,
    terminate_process_group,
};

#[derive(Debug, Clone)]
pub struct AcpDriverConfig {
    pub name: String,
    pub preset: Option<String>,
    pub display_name: Option<String>,
    pub docs_url: Option<String>,
    pub min_version: Option<String>,
    pub command: String,
    pub args: Vec<String>,
    pub extra_env: BTreeMap<String, String>,
    pub scratch_root: PathBuf,
}

impl AcpDriverConfig {
    pub fn new(name: impl Into<String>, command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            name: name.into(),
            preset: None,
            display_name: None,
            docs_url: None,
            min_version: None,
            command: command.into(),
            args,
            extra_env: BTreeMap::new(),
            scratch_root: default_scratch_root(),
        }
    }

    pub fn from_preset(desc: &AcpPresetDescriptor) -> Self {
        Self {
            name: desc.id.to_string(),
            preset: Some(desc.id.to_string()),
            display_name: Some(desc.display_name.to_string()),
            docs_url: Some(desc.docs_url.to_string()),
            min_version: desc.min_version.map(String::from),
            command: desc.default_command.to_string(),
            args: desc.default_args.iter().map(|s| (*s).to_string()).collect(),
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

fn find_model_config_option_id(session_res: &Value) -> Option<String> {
    let options = session_res.get("configOptions")?.as_array()?;
    for opt in options {
        let is_model_cat = opt.get("category").and_then(|v| v.as_str()) == Some("model");
        let is_model_id = opt.get("id").and_then(|v| v.as_str()) == Some("model");
        if (is_model_cat || is_model_id)
            && let Some(id) = opt.get("id").and_then(|v| v.as_str())
        {
            return Some(id.to_string());
        }
    }
    None
}

async fn probe_cli_version(
    binary: &str,
    scratch_dir: &std::path::Path,
    extra_env: &BTreeMap<String, String>,
) -> Option<String> {
    let args = vec!["--version".to_string()];
    let mut child = spawn_sandboxed_process(
        binary,
        &args,
        scratch_dir,
        extra_env,
        &kbots_core::HostSecurityPolicy::SandboxOnly,
    )
    .ok()?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();

    let output = tokio::time::timeout(Duration::from_secs(2), async {
        let mut out_buf = Vec::new();
        if let Some(ref mut s) = stdout {
            let _ = s.take(1024).read_to_end(&mut out_buf).await;
        }
        let mut err_buf = Vec::new();
        if let Some(ref mut s) = stderr {
            let _ = s.take(1024).read_to_end(&mut err_buf).await;
        }
        let _ = child.wait().await;
        (out_buf, err_buf)
    })
    .await;

    if output.is_err() {
        terminate_process_group(&mut child).await;
        return None;
    }

    let (out_buf, err_buf) = output.ok()?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out_buf),
        String::from_utf8_lossy(&err_buf)
    );
    for line in combined.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((maj, min, patch)) = parse_semver_triple(trimmed) {
            return Some(format!("{maj}.{min}.{patch}"));
        }
    }
    None
}

#[async_trait]
impl AgentHarness for AcpHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Acp
    }

    async fn probe(&self) -> Result<HarnessAvailability> {
        let display_label = self
            .cfg
            .display_name
            .as_deref()
            .unwrap_or(&self.cfg.name)
            .to_string();
        let default_command = Some(self.cfg.command.clone());
        let default_args = Some(self.cfg.args.clone());

        let found = find_binary_on_path(&self.cfg.command);
        let Some(path) = found else {
            let install_hint = self
                .cfg
                .docs_url
                .as_deref()
                .map(|url| format!(" — install from {url}"))
                .unwrap_or_default();
            return Ok(HarnessAvailability {
                kind: HarnessKind::Acp,
                name: self.cfg.name.clone(),
                preset: self.cfg.preset.clone(),
                display_name: self.cfg.display_name.clone(),
                default_command,
                default_args,
                docs_url: self.cfg.docs_url.clone(),
                min_version: self.cfg.min_version.clone(),
                version_warning: None,
                available: false,
                binary_path: None,
                version: None,
                protocol_version: None,
                agent_name: None,
                message: Some(format!(
                    "binary '{}' not found on PATH{install_hint}",
                    self.cfg.command
                )),
            });
        };

        let scratch_dir = prepare_bot_scratch_dir(&self.cfg.scratch_root, "_probe")?;
        let mut child = match spawn_sandboxed_process(
            &path.to_string_lossy(),
            &self.cfg.args,
            &scratch_dir,
            &self.cfg.extra_env,
            &kbots_core::HostSecurityPolicy::SandboxOnly,
        ) {
            Ok(c) => c,
            Err(e) => {
                return Ok(HarnessAvailability {
                    kind: HarnessKind::Acp,
                    name: self.cfg.name.clone(),
                    preset: self.cfg.preset.clone(),
                    display_name: self.cfg.display_name.clone(),
                    default_command,
                    default_args,
                    docs_url: self.cfg.docs_url.clone(),
                    min_version: self.cfg.min_version.clone(),
                    version_warning: None,
                    available: false,
                    binary_path: Some(path.display().to_string()),
                    version: None,
                    protocol_version: None,
                    agent_name: None,
                    message: Some(e.to_string()),
                });
            }
        };
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CoreError::Harness("missing stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CoreError::Harness("missing stdout".to_string()))?;
        let stderr = child.stderr.take();
        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(s) = stderr {
                let _ = s.take(1024).read_to_end(&mut buf).await;
            }
            String::from_utf8_lossy(&buf).trim().to_string()
        });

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
        let stderr_snippet = tokio::time::timeout(Duration::from_millis(200), stderr_task)
            .await
            .ok()
            .and_then(|r| r.ok())
            .filter(|s| !s.is_empty());

        match probe_res {
            Ok(Ok(result)) => {
                let agent_name = result
                    .pointer("/agentInfo/name")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let mut version = result
                    .pointer("/agentInfo/version")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(String::from);
                if version.is_none() && self.cfg.min_version.is_some() {
                    version = probe_cli_version(
                        &path.to_string_lossy(),
                        &scratch_dir,
                        &self.cfg.extra_env,
                    )
                    .await;
                }
                let protocol_version = result
                    .get("protocolVersion")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32);
                let version_warning = check_min_version(
                    version.as_deref(),
                    self.cfg.min_version.as_deref(),
                    &display_label,
                    self.cfg.docs_url.as_deref(),
                );
                let available = version_warning.is_none();
                let message = if let Some(ref warn) = version_warning {
                    Some(warn.clone())
                } else {
                    Some("ACP v1 handshake succeeded".to_string())
                };
                Ok(HarnessAvailability {
                    kind: HarnessKind::Acp,
                    name: self.cfg.name.clone(),
                    preset: self.cfg.preset.clone(),
                    display_name: self.cfg.display_name.clone(),
                    default_command,
                    default_args,
                    docs_url: self.cfg.docs_url.clone(),
                    min_version: self.cfg.min_version.clone(),
                    version_warning,
                    available,
                    binary_path: Some(path.display().to_string()),
                    version,
                    protocol_version,
                    agent_name,
                    message,
                })
            }
            Ok(Err(e)) => {
                let cli_version = if self.cfg.min_version.is_some() {
                    probe_cli_version(&path.to_string_lossy(), &scratch_dir, &self.cfg.extra_env)
                        .await
                } else {
                    None
                };
                let version_warning = check_min_version(
                    cli_version.as_deref(),
                    self.cfg.min_version.as_deref(),
                    &display_label,
                    self.cfg.docs_url.as_deref(),
                );
                let mut detail = format!("ACP handshake failed: {e}");
                if let Some(ref err_out) = stderr_snippet {
                    let first_line = err_out.lines().next().unwrap_or(err_out);
                    detail.push_str(&format!(" ({first_line})"));
                }
                let message = match &version_warning {
                    Some(warn) => Some(format!("{warn} ({detail})")),
                    None => Some(detail),
                };
                Ok(HarnessAvailability {
                    kind: HarnessKind::Acp,
                    name: self.cfg.name.clone(),
                    preset: self.cfg.preset.clone(),
                    display_name: self.cfg.display_name.clone(),
                    default_command,
                    default_args,
                    docs_url: self.cfg.docs_url.clone(),
                    min_version: self.cfg.min_version.clone(),
                    version_warning,
                    available: false,
                    binary_path: Some(path.display().to_string()),
                    version: cli_version,
                    protocol_version: None,
                    agent_name: None,
                    message,
                })
            }
            Err(_) => {
                let cli_version = if self.cfg.min_version.is_some() {
                    probe_cli_version(&path.to_string_lossy(), &scratch_dir, &self.cfg.extra_env)
                        .await
                } else {
                    None
                };
                let version_warning = check_min_version(
                    cli_version.as_deref(),
                    self.cfg.min_version.as_deref(),
                    &display_label,
                    self.cfg.docs_url.as_deref(),
                );
                let message = match &version_warning {
                    Some(warn) => Some(format!("{warn} (ACP initialize handshake timed out)")),
                    None => Some("ACP initialize handshake timed out".to_string()),
                };
                Ok(HarnessAvailability {
                    kind: HarnessKind::Acp,
                    name: self.cfg.name.clone(),
                    preset: self.cfg.preset.clone(),
                    display_name: self.cfg.display_name.clone(),
                    default_command,
                    default_args,
                    docs_url: self.cfg.docs_url.clone(),
                    min_version: self.cfg.min_version.clone(),
                    version_warning,
                    available: false,
                    binary_path: Some(path.display().to_string()),
                    version: cli_version,
                    protocol_version: None,
                    agent_name: None,
                    message,
                })
            }
        }
    }

    async fn run_turn(
        &self,
        req: AgentTurnRequest,
        tx: mpsc::Sender<AgentStreamEvent>,
        cancel: CancellationToken,
    ) -> Result<AgentTurnResult> {
        // Resolve effective command/args/env (supporting presets and per-bot overrides)
        let started = Instant::now();
        let resolved = resolve_acp_config(&self.cfg, &req.harness_config);

        let scratch_dir = prepare_bot_scratch_dir(&self.cfg.scratch_root, &req.bot_id)?;
        let mut child = spawn_sandboxed_process(
            &resolved.command,
            &resolved.args,
            &scratch_dir,
            &resolved.extra_env,
            &req.security_policy,
        )?;
        let child_pid = child.id();

        tracing::info!(
            target: "kbots_harness::acp",
            driver_key = %req.driver_key,
            bot_id = %req.bot_id,
            thread_id = %req.thread_id,
            command = %resolved.command,
            args = ?resolved.args,
            pid = ?child_pid,
            scratch_dir = %scratch_dir.display(),
            "spawned ACP agent subprocess"
        );

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CoreError::Harness("missing child stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CoreError::Harness("missing child stdout".to_string()))?;
        if let Some(stderr) = child.stderr.take() {
            let stderr_span = tracing::Span::current();
            let cmd_name = resolved.command.clone();
            tokio::spawn(
                async move {
                    let mut err_lines = BufReader::new(stderr).lines();
                    while let Ok(Some(line)) = err_lines.next_line().await {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            tracing::debug!(
                                target: "kbots_harness::acp::stderr",
                                command = %cmd_name,
                                pid = ?child_pid,
                                line = %trimmed,
                                "ACP subprocess stderr"
                            );
                        }
                    }
                }
                .instrument(stderr_span),
            );
        }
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
                tracing::error!(
                    target: "kbots_harness::acp",
                    command = %resolved.command,
                    pid = ?child_pid,
                    error = %e,
                    "ACP initialize handshake failed"
                );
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
        let agent_name = init_result
            .pointer("/agentInfo/name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");

        tracing::debug!(
            target: "kbots_harness::acp",
            agent_name,
            pid = ?child_pid,
            supports_load,
            supports_http_mcp,
            init_ms = started.elapsed().as_millis() as u64,
            "ACP initialize handshake succeeded"
        );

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
        let mut session_response = Value::Null;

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
                && let Ok(load_res) =
                    read_rpc_response(&mut lines, 2, None, &mut accumulated_text).await
            {
                session_id = Some(existing.session_id.clone());
                session_response = load_res;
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
                session_response = new_res.clone();
                new_res
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .ok_or_else(|| {
                        CoreError::Harness("session/new missing sessionId".to_string())
                    })?
            }
        };

        // Forward optional model selection when the ACP agent advertises session model config/models
        if let Some(model) = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(config_id) = find_model_config_option_id(&session_response) {
                let set_cfg_req = json!({
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "session/set_config_option",
                    "params": {
                        "sessionId": session_id,
                        "configId": config_id,
                        "value": model
                    }
                });
                if let Err(e) = async {
                    write_rpc(&mut writer, &set_cfg_req).await?;
                    read_rpc_response(&mut lines, 4, None, &mut accumulated_text).await
                }
                .await
                {
                    tracing::warn!(
                        model = %model,
                        config_id = %config_id,
                        error = %e,
                        "ACP session/set_config_option failed; continuing with CLI default model"
                    );
                }
            } else if session_response.get("models").is_some() {
                let set_model_req = json!({
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "session/set_model",
                    "params": {
                        "sessionId": session_id,
                        "modelId": model
                    }
                });
                if let Err(e) = async {
                    write_rpc(&mut writer, &set_model_req).await?;
                    read_rpc_response(&mut lines, 4, None, &mut accumulated_text).await
                }
                .await
                {
                    tracing::warn!(
                        model = %model,
                        error = %e,
                        "ACP session/set_model failed; continuing with CLI default model"
                    );
                }
            } else {
                tracing::debug!(
                    model = %model,
                    "ACP agent does not advertise session model selection; model is managed by CLI config"
                );
            }
        }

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
            "id": 5,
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
                    read_rpc_response(&mut lines, 5, Some(&tx), &mut accumulated_text),
                )
                .await;
                terminate_process_group(&mut child).await;
                return Err(CoreError::Cancelled("ACP turn cancelled".to_string()));
            }
            res = read_rpc_response(&mut lines, 5, Some(&tx), &mut accumulated_text) => res,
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
