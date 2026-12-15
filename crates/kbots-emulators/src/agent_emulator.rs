use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use kbots_core::{
    AgentHarness, AgentStreamEvent, AgentTurnRequest, AgentTurnResult, CoreError,
    HarnessAvailability, HarnessKind, HarnessSessionRef, McpServerConfig, Result, TokenUsage,
    new_id,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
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
    SimulateReply {
        text: String,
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
            "reply" => {
                let text = args
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let rendered = match args.get("mention").and_then(|v| v.as_str()) {
                    Some(handle) if !handle.trim().is_empty() => {
                        let clean = handle.trim().trim_start_matches('@');
                        if text.is_empty() {
                            format!("@{clean}")
                        } else {
                            format!("@{clean} {text}")
                        }
                    }
                    _ => text,
                };
                Some(Directive::SimulateReply { text: rendered })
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
            Directive::SimulateReply { text } => {
                let line = format!("{text}\n");
                full_text.push_str(&line);
                let _ = tx.send(AgentStreamEvent::TextDelta { text: line }).await;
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
            name: "emulator".to_string(),
            display_name: Some("Deterministic Emulator".to_string()),
            available: true,
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            provider_count: None,
            configured_providers: Vec::new(),
            message: Some("In-process deterministic test harness".to_string()),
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
            thinking_content: None,
            usage: Some(usage),
        })
    }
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
