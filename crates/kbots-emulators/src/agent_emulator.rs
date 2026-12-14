use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use kbots_core::{
    ACP_PROTOCOL_VERSION, AgentHarness, AgentStreamEvent, AgentTurnRequest, AgentTurnResult,
    CoreError, HarnessAvailability, HarnessKind, HarnessSessionRef, McpServerConfig, Result,
    TokenUsage, new_id,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

use crate::mcp_client::StreamableHttpMcpClient;

#[derive(Debug, Clone, PartialEq)]
pub enum Directive {
    Call {
        server: String,
        tool: String,
        args: Map<String, Value>,
    },
    SimulateSlow {
        ms: u64,
    },
    SimulateError {
        msg: String,
    },
    HostToolProbe,
}

/// Parse directives like:
/// - `[call:cua.get_desktop_state]`
/// - `[call:cua.click x=100 y=200]`
/// - `[call:cua.browser_navigate url="https://example.com"]`
/// - `[call:kbots.sandbox_exec cmd="echo hello world"]`
/// - `[simulate:slow ms=2000]`
/// - `[simulate:error msg="boom"]`
/// - `[simulate:host_tool_probe]`
pub fn parse_directives(prompt: &str) -> Vec<Directive> {
    let mut directives = Vec::new();
    let bytes = prompt.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let start = i + 1;
            let mut j = start;
            let mut in_quotes = false;
            let mut escape = false;
            while j < bytes.len() {
                let c = bytes[j];
                if escape {
                    escape = false;
                } else if c == b'\\' && in_quotes {
                    escape = true;
                } else if c == b'"' {
                    in_quotes = !in_quotes;
                } else if c == b']' && !in_quotes {
                    break;
                }
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b']' {
                let inner = prompt[start..j].trim();
                if let Some(d) = parse_single_directive(inner) {
                    directives.push(d);
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    directives
}

fn parse_single_directive(inner: &str) -> Option<Directive> {
    if let Some(rest) = inner.strip_prefix("call:") {
        let mut tokens = tokenize_directive(rest);
        if tokens.is_empty() {
            return None;
        }
        let target = tokens.remove(0);
        let (server, tool) = target.split_once('.')?;
        let args = parse_kv_args(&tokens);
        return Some(Directive::Call {
            server: server.to_string(),
            tool: tool.to_string(),
            args,
        });
    }
    if let Some(rest) = inner.strip_prefix("simulate:") {
        let mut tokens = tokenize_directive(rest);
        if tokens.is_empty() {
            return None;
        }
        let kind = tokens.remove(0);
        let args = parse_kv_args(&tokens);
        return match kind.as_str() {
            "slow" => {
                let ms = args.get("ms").and_then(|v| v.as_u64()).unwrap_or(1000);
                Some(Directive::SimulateSlow { ms })
            }
            "error" => {
                let msg = args
                    .get("msg")
                    .and_then(|v| v.as_str())
                    .unwrap_or("simulated agent error")
                    .to_string();
                Some(Directive::SimulateError { msg })
            }
            "host_tool_probe" => Some(Directive::HostToolProbe),
            _ => None,
        };
    }
    None
}

fn tokenize_directive(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escape = false;
    for ch in s.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            escape = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            cur.push(ch);
            continue;
        }
        if ch.is_whitespace() && !in_quotes {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn parse_kv_args(tokens: &[String]) -> Map<String, Value> {
    let mut map = Map::new();
    for tok in tokens {
        if let Some((k, raw_v)) = tok.split_once('=') {
            let val = if raw_v.starts_with('"') && raw_v.ends_with('"') && raw_v.len() >= 2 {
                Value::String(raw_v[1..raw_v.len() - 1].to_string())
            } else if raw_v == "true" {
                Value::Bool(true)
            } else if raw_v == "false" {
                Value::Bool(false)
            } else if let Ok(n) = raw_v.parse::<i64>() {
                Value::Number(n.into())
            } else if let Ok(f) = raw_v.parse::<f64>() {
                serde_json::Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or_else(|| Value::String(raw_v.to_string()))
            } else if (raw_v.starts_with('[') && raw_v.ends_with(']'))
                || (raw_v.starts_with('{') && raw_v.ends_with('}'))
            {
                serde_json::from_str(raw_v).unwrap_or_else(|_| Value::String(raw_v.to_string()))
            } else {
                Value::String(raw_v.to_string())
            };
            map.insert(k.to_string(), val);
        }
    }
    map
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionRecord {
    pub session_id: String,
    pub cwd: String,
    pub turn_count: u64,
    pub history: Vec<String>,
    #[serde(default)]
    pub selected_model: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StateFile {
    sessions: BTreeMap<String, SessionRecord>,
}

fn load_state_file(path: &Path) -> StateFile {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state_file(path: &Path, state: &StateFile) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| CoreError::Internal(e.to_string()))?;
    }
    let tmp = path.with_extension("tmp");
    let json =
        serde_json::to_string_pretty(state).map_err(|e| CoreError::Internal(e.to_string()))?;
    std::fs::write(&tmp, json).map_err(|e| CoreError::Internal(e.to_string()))?;
    std::fs::rename(&tmp, path).map_err(|e| CoreError::Internal(e.to_string()))?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct ClientCapabilitiesState {
    pub fs_read: bool,
    pub fs_write: bool,
    pub terminal: bool,
}

impl ClientCapabilitiesState {
    pub fn host_tools_enabled(&self) -> bool {
        self.fs_read || self.fs_write || self.terminal
    }
}

fn find_mcp_server<'a>(servers: &'a [McpServerConfig], hint: &str) -> Option<&'a McpServerConfig> {
    let lower = hint.to_lowercase();
    servers
        .iter()
        .find(|s| s.name().eq_ignore_ascii_case(hint))
        .or_else(|| {
            servers
                .iter()
                .find(|s| s.name().to_lowercase().contains(&lower))
        })
}

fn preview_tool_result(val: &Value) -> String {
    if let Some(arr) = val.get("content").and_then(|v| v.as_array()) {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            } else if item.get("type").and_then(|v| v.as_str()) == Some("image") {
                let len = item
                    .get("data")
                    .and_then(|v| v.as_str())
                    .map(|s| s.len())
                    .unwrap_or(0);
                parts.push(format!("[image base64 len={len}]"));
            }
        }
        if !parts.is_empty() {
            let joined = parts.join("\n");
            return joined.chars().take(500).collect();
        }
    }
    let s = val.to_string();
    s.chars().take(500).collect()
}

fn extract_browser_ids(val: &Value) -> (Option<String>, Option<String>) {
    // Try direct JSON fields first
    let direct_target = val
        .get("target_id")
        .and_then(|v| v.as_str())
        .map(String::from);
    let direct_tab = val.get("tab_id").and_then(|v| v.as_str()).map(String::from);
    if direct_target.is_some() && direct_tab.is_some() {
        return (direct_target, direct_tab);
    }
    // Check MCP text content (which may contain JSON)
    if let Some(arr) = val.get("content").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(text) = item.get("text").and_then(|v| v.as_str())
                && let Ok(parsed) = serde_json::from_str::<Value>(text)
            {
                let t = parsed
                    .get("target_id")
                    .and_then(|v| v.as_str())
                    .or_else(|| parsed.pointer("/tabs/0/target_id").and_then(|v| v.as_str()))
                    .map(String::from);
                let tab = parsed
                    .get("tab_id")
                    .and_then(|v| v.as_str())
                    .or_else(|| parsed.pointer("/tabs/0/tab_id").and_then(|v| v.as_str()))
                    .map(String::from);
                if t.is_some() || tab.is_some() {
                    return (t, tab);
                }
            }
        }
    }
    (direct_target, direct_tab)
}

async fn execute_call_directive(
    server_hint: &str,
    tool: &str,
    mut args: Map<String, Value>,
    mcp_servers: &[McpServerConfig],
    tx: &mpsc::Sender<AgentStreamEvent>,
) -> Result<String> {
    let server = find_mcp_server(mcp_servers, server_hint).ok_or_else(|| {
        CoreError::Harness(format!(
            "no MCP server matching '{server_hint}' injected into turn"
        ))
    })?;

    let (server_name, url, headers) = match server {
        McpServerConfig::Http { name, url, headers } => {
            (name.clone(), url.clone(), headers.clone())
        }
        McpServerConfig::Stdio { name, .. } => {
            return Err(CoreError::Harness(format!(
                "emulator agent only invokes HTTP MCP servers directly (got stdio '{name}')"
            )));
        }
    };

    let mut client = StreamableHttpMcpClient::new(url, headers)?;
    client.initialize().await?;
    let _tools = client.list_tools().await?;

    // Canonical Cua multi-step browser_navigate flow
    if server_hint.eq_ignore_ascii_case("cua") && tool == "browser_navigate" {
        let prep_id = new_id();
        let _ = tx
            .send(AgentStreamEvent::ToolCallStart {
                id: prep_id.clone(),
                server_name: server_name.clone(),
                tool_name: "browser_prepare".to_string(),
                arguments_json: json!({}),
            })
            .await;
        let prep_res = client.call_tool("browser_prepare", json!({})).await;
        match prep_res {
            Ok(ref v) => {
                let _ = tx
                    .send(AgentStreamEvent::ToolCallResult {
                        id: prep_id,
                        is_error: false,
                        output_preview: preview_tool_result(v),
                    })
                    .await;
            }
            Err(e) => {
                let _ = tx
                    .send(AgentStreamEvent::ToolCallResult {
                        id: prep_id,
                        is_error: true,
                        output_preview: e.to_string(),
                    })
                    .await;
                return Err(e);
            }
        }

        let state_id = new_id();
        let _ = tx
            .send(AgentStreamEvent::ToolCallStart {
                id: state_id.clone(),
                server_name: server_name.clone(),
                tool_name: "get_browser_state".to_string(),
                arguments_json: json!({}),
            })
            .await;
        let state_val = match client.call_tool("get_browser_state", json!({})).await {
            Ok(v) => {
                let _ = tx
                    .send(AgentStreamEvent::ToolCallResult {
                        id: state_id,
                        is_error: false,
                        output_preview: preview_tool_result(&v),
                    })
                    .await;
                v
            }
            Err(e) => {
                let _ = tx
                    .send(AgentStreamEvent::ToolCallResult {
                        id: state_id,
                        is_error: true,
                        output_preview: e.to_string(),
                    })
                    .await;
                return Err(e);
            }
        };

        let (target_id, tab_id) = extract_browser_ids(&state_val);
        if let Some(tid) = target_id {
            args.entry("target_id".to_string())
                .or_insert(Value::String(tid));
        }
        if let Some(tab) = tab_id {
            args.entry("tab_id".to_string())
                .or_insert(Value::String(tab));
        }
    }

    // Canonical Cua click requires scope: "desktop"
    if server_hint.eq_ignore_ascii_case("cua") && tool == "click" {
        args.entry("scope".to_string())
            .or_insert_with(|| Value::String("desktop".to_string()));
    }

    // Canonical kbots sandbox_exec maps `cmd` -> `command`
    if server_hint.eq_ignore_ascii_case("kbots")
        && tool == "sandbox_exec"
        && let Some(cmd_val) = args.remove("cmd")
    {
        args.entry("command".to_string()).or_insert(cmd_val);
    }

    let call_id = new_id();
    let args_val = Value::Object(args);
    let _ = tx
        .send(AgentStreamEvent::ToolCallStart {
            id: call_id.clone(),
            server_name: server_name.clone(),
            tool_name: tool.to_string(),
            arguments_json: args_val.clone(),
        })
        .await;

    match client.call_tool(tool, args_val).await {
        Ok(val) => {
            let is_err = val
                .get("isError")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let preview = preview_tool_result(&val);
            let _ = tx
                .send(AgentStreamEvent::ToolCallResult {
                    id: call_id,
                    is_error: is_err,
                    output_preview: preview.clone(),
                })
                .await;
            Ok(format!("Called {server_name}.{tool}: {preview}"))
        }
        Err(e) => {
            let _ = tx
                .send(AgentStreamEvent::ToolCallResult {
                    id: call_id,
                    is_error: true,
                    output_preview: e.to_string(),
                })
                .await;
            Err(e)
        }
    }
}

pub async fn execute_deterministic_turn(
    prompt: &str,
    turn_count: u64,
    caps: &ClientCapabilitiesState,
    mcp_servers: &[McpServerConfig],
    tx: &mpsc::Sender<AgentStreamEvent>,
    cancel: &CancellationToken,
) -> Result<String> {
    let directives = parse_directives(prompt);
    let mut full_text = String::new();

    if directives.is_empty() {
        let _ = tx
            .send(AgentStreamEvent::ThinkingDelta {
                text: format!("Processing turn #{turn_count}..."),
            })
            .await;
        let chunks = [
            format!("Emulator response (turn #{turn_count}): "),
            format!("received `{}`.", prompt.trim()),
        ];
        for chunk in chunks {
            if cancel.is_cancelled() {
                return Err(CoreError::Cancelled("turn cancelled".to_string()));
            }
            full_text.push_str(&chunk);
            let _ = tx.send(AgentStreamEvent::TextDelta { text: chunk }).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        return Ok(full_text);
    }

    for directive in directives {
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled("turn cancelled".to_string()));
        }
        match directive {
            Directive::HostToolProbe => {
                if caps.host_tools_enabled() {
                    let msg = format!(
                        "[HOST_POLICY_VIOLATION: fs_read={} fs_write={} terminal={}]",
                        caps.fs_read, caps.fs_write, caps.terminal
                    );
                    full_text.push_str(&msg);
                    let _ = tx
                        .send(AgentStreamEvent::TextDelta { text: msg.clone() })
                        .await;
                    return Err(CoreError::Forbidden(msg));
                } else {
                    let msg = "[HOST_POLICY_OK: fs=disabled terminal=disabled]\n".to_string();
                    full_text.push_str(&msg);
                    let _ = tx.send(AgentStreamEvent::TextDelta { text: msg }).await;
                }
            }
            Directive::SimulateSlow { ms } => {
                let step = 25u64;
                let steps = (ms / step).max(1);
                for idx in 0..steps {
                    if cancel.is_cancelled() {
                        return Err(CoreError::Cancelled(
                            "turn cancelled during slow simulation".to_string(),
                        ));
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            return Err(CoreError::Cancelled("turn cancelled during slow simulation".to_string()));
                        }
                        _ = tokio::time::sleep(Duration::from_millis(step)) => {}
                    }
                    if idx % 4 == 0 {
                        let chunk = format!("tick-{} ", idx / 4);
                        full_text.push_str(&chunk);
                        let _ = tx.send(AgentStreamEvent::TextDelta { text: chunk }).await;
                    }
                }
                let done = "slow-done\n".to_string();
                full_text.push_str(&done);
                let _ = tx.send(AgentStreamEvent::TextDelta { text: done }).await;
            }
            Directive::SimulateError { msg } => {
                let _ = tx
                    .send(AgentStreamEvent::Failed {
                        message: msg.clone(),
                    })
                    .await;
                return Err(CoreError::Harness(msg));
            }
            Directive::Call { server, tool, args } => {
                let summary = execute_call_directive(&server, &tool, args, mcp_servers, tx).await?;
                let line = format!("{summary}\n");
                full_text.push_str(&line);
                let _ = tx.send(AgentStreamEvent::TextDelta { text: line }).await;
            }
        }
    }

    Ok(full_text)
}

/// In-process deterministic `AgentHarness` implementation for tests and `--emulator-mode`.
pub struct EmulatorAgentHarness {
    sessions: Arc<Mutex<BTreeMap<String, SessionRecord>>>,
    state_path: Option<PathBuf>,
}

impl Default for EmulatorAgentHarness {
    fn default() -> Self {
        Self::new()
    }
}

impl EmulatorAgentHarness {
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(BTreeMap::new())),
            state_path: None,
        }
    }

    pub fn with_state_path(path: PathBuf) -> Self {
        let loaded = load_state_file(&path);
        Self {
            sessions: Arc::new(Mutex::new(loaded.sessions)),
            state_path: Some(path),
        }
    }
}

#[async_trait]
impl AgentHarness for EmulatorAgentHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Emulator
    }

    async fn probe(&self) -> Result<HarnessAvailability> {
        Ok(HarnessAvailability {
            kind: HarnessKind::Emulator,
            name: "kbots-emu-acp".to_string(),
            preset: None,
            display_name: Some("Emulator ACP".to_string()),
            default_command: None,
            default_args: None,
            docs_url: None,
            min_version: None,
            version_warning: None,
            available: true,
            binary_path: std::env::current_exe()
                .ok()
                .map(|p| p.display().to_string()),
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            protocol_version: Some(ACP_PROTOCOL_VERSION),
            agent_name: Some("kbots-emu-acp".to_string()),
            message: Some("Deterministic local ACP v1 emulator".to_string()),
        })
    }

    async fn run_turn(
        &self,
        req: AgentTurnRequest,
        tx: mpsc::Sender<AgentStreamEvent>,
        cancel: CancellationToken,
    ) -> Result<AgentTurnResult> {
        let (session_id, turn_count) = {
            let mut guard = self.sessions.lock().await;
            let sid = match &req.existing_session {
                Some(s) if s.driver == req.driver_key && guard.contains_key(&s.session_id) => {
                    s.session_id.clone()
                }
                _ => {
                    let id = format!("emu_sess_{}", new_id());
                    guard.insert(
                        id.clone(),
                        SessionRecord {
                            session_id: id.clone(),
                            cwd: format!("/tmp/kbots-emu-{}", req.bot_id),
                            turn_count: 0,
                            history: Vec::new(),
                            selected_model: req.model.clone(),
                        },
                    );
                    id
                }
            };
            let rec = guard.get_mut(&sid).unwrap();
            rec.turn_count += 1;
            rec.history.push(req.user_message.clone());
            let tc = rec.turn_count;
            if let Some(p) = &self.state_path {
                let sf = StateFile {
                    sessions: guard.clone(),
                };
                save_state_file(p, &sf)?;
            }
            (sid, tc)
        };

        let _ = tx
            .send(AgentStreamEvent::SessionEstablished {
                driver: req.driver_key.clone(),
                harness_session_id: session_id.clone(),
            })
            .await;

        let caps = ClientCapabilitiesState {
            fs_read: false,
            fs_write: false,
            terminal: false,
        };

        let full_text = execute_deterministic_turn(
            &req.user_message,
            turn_count,
            &caps,
            &req.mcp_servers,
            &tx,
            &cancel,
        )
        .await?;

        let usage = TokenUsage {
            input_tokens: Some(req.user_message.len() as u64),
            output_tokens: Some(full_text.len() as u64),
        };
        let _ = tx
            .send(AgentStreamEvent::Completed {
                usage: Some(usage.clone()),
            })
            .await;

        Ok(AgentTurnResult {
            session: Some(HarnessSessionRef {
                driver: req.driver_key,
                session_id,
            }),
            full_text,
            usage: Some(usage),
        })
    }
}

/// Runs the ACP v1 JSON-RPC 2.0 stdio server (`kbots-emu-acp`).
pub async fn run_acp_stdio_server() -> anyhow::Result<()> {
    let state_path = std::env::var("KBOTS_EMU_ACP_STATE_PATH")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let sessions: Arc<Mutex<BTreeMap<String, SessionRecord>>> = Arc::new(Mutex::new(
        state_path
            .as_deref()
            .map(load_state_file)
            .map(|sf| sf.sessions)
            .unwrap_or_default(),
    ));
    let session_mcps: Arc<Mutex<BTreeMap<String, Vec<McpServerConfig>>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    let active_cancels: Arc<Mutex<BTreeMap<String, CancellationToken>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    let caps_state: Arc<Mutex<ClientCapabilitiesState>> =
        Arc::new(Mutex::new(ClientCapabilitiesState::default()));

    let stdout = Arc::new(Mutex::new(tokio::io::stdout()));
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();

    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                send_json(
                    &stdout,
                    json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": format!("parse error: {e}") }
                    }),
                )
                .await?;
                continue;
            }
        };

        let id = msg.get("id").cloned();
        let method = msg
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        match method.as_str() {
            "initialize" => match parse_acp_client_capabilities(&params) {
                Ok(parsed_caps) => {
                    *caps_state.lock().await = parsed_caps;
                    if let Some(req_id) = id {
                        send_json(
                            &stdout,
                            json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": {
                                    "protocolVersion": ACP_PROTOCOL_VERSION,
                                    "agentCapabilities": {
                                        "loadSession": true,
                                        "mcpCapabilities": {
                                            "http": true,
                                            "sse": false
                                        }
                                    },
                                    "agentInfo": {
                                        "name": "kbots-emu-acp",
                                        "version": env!("CARGO_PKG_VERSION")
                                    }
                                }
                            }),
                        )
                        .await?;
                    }
                }
                Err(err_msg) => {
                    if let Some(req_id) = id {
                        send_json(
                            &stdout,
                            json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "error": { "code": -32602, "message": err_msg }
                            }),
                        )
                        .await?;
                    }
                }
            },
            "session/new" => {
                let cwd = params
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .unwrap_or(".")
                    .to_string();
                let mcps = parse_acp_mcp_servers(&params);
                let sid = format!("acp_emu_{}", new_id());
                {
                    let mut guard = sessions.lock().await;
                    guard.insert(
                        sid.clone(),
                        SessionRecord {
                            session_id: sid.clone(),
                            cwd,
                            turn_count: 0,
                            history: Vec::new(),
                            selected_model: None,
                        },
                    );
                    if let Some(p) = &state_path {
                        let _ = save_state_file(
                            p,
                            &StateFile {
                                sessions: guard.clone(),
                            },
                        );
                    }
                }
                session_mcps.lock().await.insert(sid.clone(), mcps);
                if let Some(req_id) = id {
                    send_json(
                        &stdout,
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "sessionId": sid,
                                "models": {
                                    "currentModelId": "default",
                                    "availableModels": []
                                }
                            }
                        }),
                    )
                    .await?;
                }
            }
            "session/load" => {
                let sid = params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let mcps = parse_acp_mcp_servers(&params);
                let exists = sessions.lock().await.contains_key(&sid);
                if !exists {
                    if let Some(req_id) = id {
                        send_json(
                            &stdout,
                            json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "error": { "code": -32001, "message": format!("session '{sid}' not found") }
                            }),
                        )
                        .await?;
                    }
                } else {
                    session_mcps.lock().await.insert(sid.clone(), mcps);
                    let cur_model = sessions
                        .lock()
                        .await
                        .get(&sid)
                        .and_then(|r| r.selected_model.clone())
                        .unwrap_or_else(|| "default".to_string());
                    if let Some(req_id) = id {
                        send_json(
                            &stdout,
                            json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": {
                                    "sessionId": sid,
                                    "models": {
                                        "currentModelId": cur_model,
                                        "availableModels": []
                                    }
                                }
                            }),
                        )
                        .await?;
                    }
                }
            }
            "session/set_model" | "session/set_config_option" => {
                let sid = params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let model_val = params
                    .get("modelId")
                    .or_else(|| params.get("value"))
                    .and_then(|v| v.as_str())
                    .map(String::from);
                {
                    let mut guard = sessions.lock().await;
                    if let Some(rec) = guard.get_mut(&sid) {
                        rec.selected_model = model_val.clone();
                        if let Some(p) = &state_path {
                            let _ = save_state_file(
                                p,
                                &StateFile {
                                    sessions: guard.clone(),
                                },
                            );
                        }
                    }
                }
                if let Some(req_id) = id {
                    send_json(
                        &stdout,
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": { "modelId": model_val }
                        }),
                    )
                    .await?;
                }
            }
            "session/cancel" => {
                if let Some(sid) = params.get("sessionId").and_then(|v| v.as_str())
                    && let Some(tok) = active_cancels.lock().await.get(sid)
                {
                    tok.cancel();
                }
            }
            "session/prompt" => {
                let sid = params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let prompt_text = extract_acp_prompt_text(&params);
                let req_id = id.unwrap_or(Value::Null);

                let turn_count = {
                    let mut guard = sessions.lock().await;
                    if let Some(rec) = guard.get_mut(&sid) {
                        rec.turn_count += 1;
                        rec.history.push(prompt_text.clone());
                        let tc = rec.turn_count;
                        if let Some(p) = &state_path {
                            let _ = save_state_file(
                                p,
                                &StateFile {
                                    sessions: guard.clone(),
                                },
                            );
                        }
                        Some(tc)
                    } else {
                        None
                    }
                };

                let Some(turn_count) = turn_count else {
                    send_json(
                        &stdout,
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32001, "message": format!("unknown session '{sid}'") }
                        }),
                    )
                    .await?;
                    continue;
                };

                let mcps = session_mcps
                    .lock()
                    .await
                    .get(&sid)
                    .cloned()
                    .unwrap_or_default();
                let caps = caps_state.lock().await.clone();
                let cancel = CancellationToken::new();
                active_cancels
                    .lock()
                    .await
                    .insert(sid.clone(), cancel.clone());

                let stdout_clone = stdout.clone();
                let active_cancels_clone = active_cancels.clone();
                let sid_clone = sid.clone();

                // Spawn prompt execution so session/cancel notifications can be processed concurrently!
                tokio::spawn(async move {
                    let (tx, mut rx) = mpsc::channel::<AgentStreamEvent>(64);
                    let out_writer = stdout_clone.clone();
                    let sid_stream = sid_clone.clone();
                    let forwarder = tokio::spawn(async move {
                        while let Some(ev) = rx.recv().await {
                            let update = match ev {
                                AgentStreamEvent::TextDelta { text } => Some(json!({
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": text }
                                })),
                                AgentStreamEvent::ThinkingDelta { text } => Some(json!({
                                    "sessionUpdate": "agent_thought_chunk",
                                    "content": { "type": "text", "text": text }
                                })),
                                AgentStreamEvent::ToolCallStart {
                                    id,
                                    server_name,
                                    tool_name,
                                    arguments_json,
                                } => Some(json!({
                                    "sessionUpdate": "tool_call",
                                    "toolCallId": id,
                                    "title": format!("{server_name}.{tool_name}"),
                                    "kind": "other",
                                    "status": "in_progress",
                                    "rawInput": arguments_json,
                                    "_meta": {
                                        "serverName": server_name,
                                        "toolName": tool_name
                                    }
                                })),
                                AgentStreamEvent::ToolCallResult {
                                    id,
                                    is_error,
                                    output_preview,
                                } => Some(json!({
                                    "sessionUpdate": "tool_call_update",
                                    "toolCallId": id,
                                    "status": if is_error { "failed" } else { "completed" },
                                    "rawOutput": output_preview,
                                    "content": [{
                                        "type": "content",
                                        "content": { "type": "text", "text": output_preview }
                                    }]
                                })),
                                _ => None,
                            };
                            if let Some(u) = update {
                                let _ = send_json(
                                    &out_writer,
                                    json!({
                                        "jsonrpc": "2.0",
                                        "method": "session/update",
                                        "params": {
                                            "sessionId": sid_stream,
                                            "update": u
                                        }
                                    }),
                                )
                                .await;
                            }
                        }
                    });

                    let res = execute_deterministic_turn(
                        &prompt_text,
                        turn_count,
                        &caps,
                        &mcps,
                        &tx,
                        &cancel,
                    )
                    .await;
                    drop(tx);
                    let _ = forwarder.await;
                    active_cancels_clone.lock().await.remove(&sid_clone);

                    match res {
                        Ok(_) => {
                            let _ = send_json(
                                &stdout_clone,
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "result": { "stopReason": "end_turn" }
                                }),
                            )
                            .await;
                        }
                        Err(CoreError::Cancelled(_)) => {
                            let _ = send_json(
                                &stdout_clone,
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "result": { "stopReason": "cancelled" }
                                }),
                            )
                            .await;
                        }
                        Err(e) => {
                            let _ = send_json(
                                &stdout_clone,
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "error": { "code": -32000, "message": e.to_string() }
                                }),
                            )
                            .await;
                        }
                    }
                });
            }
            _ => {
                if let Some(req_id) = id {
                    send_json(
                        &stdout,
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32601, "message": format!("method '{method}' not found") }
                        }),
                    )
                    .await?;
                }
            }
        }
    }

    Ok(())
}

fn parse_acp_client_capabilities(
    params: &Value,
) -> std::result::Result<ClientCapabilitiesState, String> {
    let mut state = ClientCapabilitiesState::default();
    let Some(caps) = params.get("clientCapabilities") else {
        return Ok(state);
    };
    if caps.is_null() {
        return Ok(state);
    }
    let Some(caps_obj) = caps.as_object() else {
        return Err("clientCapabilities must be an object".to_string());
    };
    if let Some(fs) = caps_obj.get("fs")
        && !fs.is_null()
    {
        let Some(fs_obj) = fs.as_object() else {
            return Err(
                "clientCapabilities.fs must be an object { readTextFile, writeTextFile }"
                    .to_string(),
            );
        };
        if let Some(r) = fs_obj.get("readTextFile") {
            state.fs_read = r.as_bool().ok_or_else(|| {
                "clientCapabilities.fs.readTextFile must be a boolean".to_string()
            })?;
        }
        if let Some(w) = fs_obj.get("writeTextFile") {
            state.fs_write = w.as_bool().ok_or_else(|| {
                "clientCapabilities.fs.writeTextFile must be a boolean".to_string()
            })?;
        }
    }
    if let Some(term) = caps_obj.get("terminal")
        && !term.is_null()
    {
        state.terminal = term
            .as_bool()
            .ok_or_else(|| "clientCapabilities.terminal must be a boolean".to_string())?;
    }
    Ok(state)
}

fn parse_acp_mcp_servers(params: &Value) -> Vec<McpServerConfig> {
    let mut out = Vec::new();
    let Some(arr) = params.get("mcpServers").and_then(|v| v.as_array()) else {
        return out;
    };
    for item in arr {
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("mcp")
            .to_string();
        let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("http");
        if kind == "http" || kind == "sse" {
            if let Some(url) = item.get("url").and_then(|v| v.as_str()) {
                let mut headers = BTreeMap::new();
                if let Some(h_arr) = item.get("headers").and_then(|v| v.as_array()) {
                    for h in h_arr {
                        if let (Some(k), Some(v)) = (
                            h.get("name").and_then(|x| x.as_str()),
                            h.get("value").and_then(|x| x.as_str()),
                        ) {
                            headers.insert(k.to_string(), v.to_string());
                        }
                    }
                } else if let Some(h_obj) = item.get("headers").and_then(|v| v.as_object()) {
                    for (k, v) in h_obj {
                        if let Some(vs) = v.as_str() {
                            headers.insert(k.clone(), vs.to_string());
                        }
                    }
                }
                out.push(McpServerConfig::Http {
                    name,
                    url: url.to_string(),
                    headers,
                });
            }
        } else if let Some(command) = item.get("command").and_then(|v| v.as_str()) {
            let args = item
                .get("args")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let mut env = BTreeMap::new();
            if let Some(e_arr) = item.get("env").and_then(|v| v.as_array()) {
                for e in e_arr {
                    if let (Some(k), Some(v)) = (
                        e.get("name").and_then(|x| x.as_str()),
                        e.get("value").and_then(|x| x.as_str()),
                    ) {
                        env.insert(k.to_string(), v.to_string());
                    }
                }
            }
            out.push(McpServerConfig::Stdio {
                name,
                command: command.to_string(),
                args,
                env,
            });
        }
    }
    out
}

fn extract_acp_prompt_text(params: &Value) -> String {
    if let Some(arr) = params.get("prompt").and_then(|v| v.as_array()) {
        let mut parts = Vec::new();
        for block in arr {
            if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                parts.push(t);
            }
        }
        return parts.join("\n");
    }
    params
        .get("prompt")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

async fn send_json(stdout: &Arc<Mutex<tokio::io::Stdout>>, val: Value) -> anyhow::Result<()> {
    let mut line = serde_json::to_string(&val)?;
    line.push('\n');
    let mut guard = stdout.lock().await;
    guard.write_all(line.as_bytes()).await?;
    guard.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directive_parser_handles_calls_and_simulations() {
        let prompt = r#"Please run [call:cua.click x=100 y=200] and [call:cua.browser_navigate url="https://kbots.dev"] and [simulate:slow ms=250]"#;
        let parsed = parse_directives(prompt);
        assert_eq!(parsed.len(), 3);
        match &parsed[0] {
            Directive::Call { server, tool, args } => {
                assert_eq!(server, "cua");
                assert_eq!(tool, "click");
                assert_eq!(args.get("x"), Some(&json!(100)));
                assert_eq!(args.get("y"), Some(&json!(200)));
            }
            _ => panic!("expected call"),
        }
        match &parsed[1] {
            Directive::Call { server, tool, args } => {
                assert_eq!(server, "cua");
                assert_eq!(tool, "browser_navigate");
                assert_eq!(args.get("url"), Some(&json!("https://kbots.dev")));
            }
            _ => panic!("expected call"),
        }
        assert_eq!(parsed[2], Directive::SimulateSlow { ms: 250 });
    }
}
