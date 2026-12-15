use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kbots_core::{
    CoreError, HEADER_MCP_PROTOCOL_VERSION, HEADER_MCP_SESSION_ID, MCP_PROTOCOL_VERSION,
    SandboxHandle, new_id,
};
use kbots_db::repos;
use kbots_emulators::StreamableHttpMcpClient;
use kbots_routines::verify_internal_mcp_token;
use kbots_sandbox::SandboxManager;
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast};

use crate::AppState;

struct UpstreamCuaConnection {
    external_id: String,
    mcp_url: String,
    cua_env_token: String,
    stop_rx: broadcast::Receiver<()>,
    client: StreamableHttpMcpClient,
}

impl UpstreamCuaConnection {
    fn is_valid_for(&mut self, handle: &SandboxHandle) -> bool {
        if self.external_id != handle.external_id
            || self.mcp_url != handle.mcp_url
            || self.cua_env_token != handle.cua_env_token
        {
            return false;
        }
        matches!(
            self.stop_rx.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        )
    }
}

type UpstreamSlot = Arc<Mutex<Option<UpstreamCuaConnection>>>;

/// Lazy Streamable-HTTP MCP proxy for Bot Computer (`cua`) tools.
///
/// Serves `initialize`, `notifications/initialized`, and `tools/list` without waking
/// a stopped sandbox container, and only boots the Bot Computer on demand when an agent
/// actually invokes a `tools/call`.
///
/// Maintains a persistent upstream Streamable-HTTP MCP session per running bot container
/// so stateful Cua `session` labels remain bound to the same upstream connection across
/// tool calls and turns until the container stops or restarts.
#[derive(Default)]
pub struct CuaMcpProxy {
    sessions: Mutex<BTreeSet<String>>,
    /// Cached `tools/list` schemas keyed by `(provider_type, image_key)`.
    cached_tools: Mutex<HashMap<(String, String), Vec<Value>>>,
    /// Per-bot persistent upstream MCP connection slots.
    upstreams: Mutex<HashMap<String, UpstreamSlot>>,
}

impl CuaMcpProxy {
    pub fn new() -> Self {
        Self::default()
    }

    async fn get_cached_tools(&self, key: &(String, String)) -> Option<Vec<Value>> {
        self.cached_tools.lock().await.get(key).cloned()
    }

    async fn put_cached_tools(&self, key: (String, String), tools: Vec<Value>) {
        if !tools.is_empty() {
            self.cached_tools.lock().await.insert(key, tools);
        }
    }

    async fn upstream_slot(&self, bot_id: &str) -> UpstreamSlot {
        let mut guard = self.upstreams.lock().await;
        guard
            .entry(bot_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(None)))
            .clone()
    }

    /// Evicts and terminates any cached upstream Cua MCP connection for `bot_id`.
    pub async fn evict_bot(&self, bot_id: &str) {
        let slot = self.upstreams.lock().await.remove(bot_id);
        if let Some(slot) = slot
            && let Some(mut conn) = slot.lock().await.take()
        {
            conn.client.close().await;
        }
    }
}

async fn get_or_connect_upstream<'a>(
    slot_guard: &'a mut Option<UpstreamCuaConnection>,
    sandboxes: &SandboxManager,
    bot_id: &str,
    handle: &SandboxHandle,
) -> kbots_core::Result<&'a mut UpstreamCuaConnection> {
    let needs_reconnect = match slot_guard.as_mut() {
        Some(existing) => !existing.is_valid_for(handle),
        None => true,
    };

    if needs_reconnect {
        if let Some(mut stale) = slot_guard.take() {
            stale.client.close().await;
        }
        // Subscribe BEFORE initializing so any concurrent stop/restart invalidates this connection.
        let stop_rx = sandboxes.subscribe_stop(bot_id);
        let client = connect_upstream_cua(&handle.mcp_url, &handle.cua_env_token).await?;
        *slot_guard = Some(UpstreamCuaConnection {
            external_id: handle.external_id.clone(),
            mcp_url: handle.mcp_url.clone(),
            cua_env_token: handle.cua_env_token.clone(),
            stop_rx,
            client,
        });
    }

    Ok(slot_guard
        .as_mut()
        .expect("upstream Cua connection must be initialized"))
}

fn is_stale_mcp_session_error(err: &CoreError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    (lower.contains("http 404") || lower.contains("http 400") || lower.contains("mcp error"))
        && (lower.contains("session") || lower.contains("not initialized"))
}

fn is_transport_failure(err: &CoreError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("mcp request to ") || lower.contains("mcp read body failed")
}

fn sandbox_image_cache_key(sandbox_config_json: &str) -> String {
    serde_json::from_str::<Value>(sandbox_config_json)
        .ok()
        .and_then(|v| {
            v.get("image")
                .and_then(|i| i.as_str())
                .map(str::trim)
                .map(String::from)
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_string())
}

/// Canonical Cua desktop & browser tool catalog returned by `/mcp/cua` `tools/list`
/// when a Bot Computer is sleeping and no live container schema has been cached yet.
pub fn canonical_cua_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "get_desktop_state",
            "description": "Capture desktop PNG screenshot and current window/cursor state (wakes Bot Computer on demand)",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "list_apps",
            "description": "List installed desktop applications inside the Bot Computer",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "list_windows",
            "description": "List open desktop windows inside the Bot Computer",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "launch_app",
            "description": "Launch a desktop application inside the Bot Computer",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string", "description": "Application name to launch" }
                },
                "required": ["app"]
            }
        }),
        json!({
            "name": "zoom",
            "description": "Zoom the desktop view inside the Bot Computer",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "level": { "type": "number", "description": "Zoom factor" }
                }
            }
        }),
        json!({
            "name": "click",
            "description": "Click at desktop coordinates (requires scope: \"desktop\")",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer", "description": "Horizontal pixel coordinate" },
                    "y": { "type": "integer", "description": "Vertical pixel coordinate" },
                    "scope": { "type": "string", "enum": ["desktop"], "default": "desktop" },
                    "button": { "type": "string", "description": "Optional mouse button" }
                },
                "required": ["x", "y", "scope"]
            }
        }),
        json!({
            "name": "double_click",
            "description": "Double-click at desktop coordinates",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer", "description": "Horizontal pixel coordinate" },
                    "y": { "type": "integer", "description": "Vertical pixel coordinate" },
                    "scope": { "type": "string", "enum": ["desktop"], "default": "desktop" }
                },
                "required": ["x", "y"]
            }
        }),
        json!({
            "name": "right_click",
            "description": "Right-click at desktop coordinates",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer", "description": "Horizontal pixel coordinate" },
                    "y": { "type": "integer", "description": "Vertical pixel coordinate" },
                    "scope": { "type": "string", "enum": ["desktop"], "default": "desktop" }
                },
                "required": ["x", "y"]
            }
        }),
        json!({
            "name": "type_text",
            "description": "Type text into the active desktop window",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Text to type" }
                },
                "required": ["text"]
            }
        }),
        json!({
            "name": "press_key",
            "description": "Press a keyboard key or shortcut inside the Bot Computer",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": "Key name (e.g. Enter, Escape, Tab)" }
                },
                "required": ["key"]
            }
        }),
        json!({
            "name": "browser_prepare",
            "description": "Prepare and bind a Chromium browser session inside the Bot Computer",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "get_browser_state",
            "description": "Get the bound Chromium browser target_id, tab_id, and current URL",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "browser_navigate",
            "description": "Navigate a bound Chromium browser tab to a URL (call browser_prepare and get_browser_state first)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Target URL to navigate to" },
                    "target_id": { "type": "string", "description": "Browser target ID from get_browser_state" },
                    "tab_id": { "type": "string", "description": "Browser tab ID from get_browser_state" }
                },
                "required": ["url", "target_id", "tab_id"]
            }
        }),
    ]
}

async fn connect_upstream_cua(
    mcp_url: &str,
    cua_env_token: &str,
) -> kbots_core::Result<StreamableHttpMcpClient> {
    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        format!("Bearer {cua_env_token}"),
    );
    let mut client = StreamableHttpMcpClient::new(mcp_url.to_string(), headers)?;
    client.initialize().await?;
    Ok(client)
}

pub async fn handle_cua_mcp(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);

    let Some(raw_token) = bearer else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32001, "message": "missing Authorization Bearer token" }
            })),
        )
            .into_response();
    };

    let claims = match verify_internal_mcp_token(&state.cipher, raw_token) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32001, "message": e.to_string() }
                })),
            )
                .into_response();
        }
    };

    let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("");

    match method {
        "initialize" => {
            let sid = format!("kbcua_sess_{}", new_id());
            state.cua_mcp.sessions.lock().await.insert(sid.clone());
            let mut resp = Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "kbots-cua-proxy",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }))
            .into_response();
            resp.headers_mut().insert(
                HeaderName::from_bytes(HEADER_MCP_SESSION_ID.to_lowercase().as_bytes()).unwrap(),
                HeaderValue::from_str(&sid).unwrap(),
            );
            resp.headers_mut().insert(
                HeaderName::from_bytes(HEADER_MCP_PROTOCOL_VERSION.to_lowercase().as_bytes())
                    .unwrap(),
                HeaderValue::from_static(MCP_PROTOCOL_VERSION),
            );
            resp
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            let bot = match repos::get_bot(&state.db, &claims.workspace_id, &claims.bot_id).await {
                Ok(b) => b,
                Err(_) => {
                    return Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "tools": [] }
                    }))
                    .into_response();
                }
            };

            if !claims.sandbox_available || !state.sandboxes.is_kind_enabled(&bot.sandbox_provider)
            {
                return Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "tools": [] }
                }))
                .into_response();
            }

            let cache_key = (
                bot.sandbox_provider.clone(),
                sandbox_image_cache_key(&bot.sandbox_config_json),
            );

            // Only query the container directly if it is ALREADY running; never wake a
            // stopped Computer just to list tools, and never reset idle activity here.
            if let Ok(Some(handle)) = state
                .sandboxes
                .running_handle(&claims.workspace_id, &claims.bot_id)
                .await
            {
                let slot = state.cua_mcp.upstream_slot(&claims.bot_id).await;
                let mut slot_guard = slot.lock().await;
                if let Ok(conn) = get_or_connect_upstream(
                    &mut slot_guard,
                    &state.sandboxes,
                    &claims.bot_id,
                    &handle,
                )
                .await
                {
                    let live_tools_res = match conn.client.list_tools().await {
                        Ok(tools) => Ok(tools),
                        Err(err) if is_stale_mcp_session_error(&err) => {
                            *slot_guard = None;
                            match get_or_connect_upstream(
                                &mut slot_guard,
                                &state.sandboxes,
                                &claims.bot_id,
                                &handle,
                            )
                            .await
                            {
                                Ok(fresh) => fresh.client.list_tools().await,
                                Err(e) => Err(e),
                            }
                        }
                        Err(err) => {
                            if is_transport_failure(&err) {
                                *slot_guard = None;
                            }
                            Err(err)
                        }
                    };
                    if let Ok(live_tools) = live_tools_res {
                        state
                            .cua_mcp
                            .put_cached_tools(cache_key, live_tools.clone())
                            .await;
                        return Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "tools": live_tools }
                        }))
                        .into_response();
                    }
                }
            }

            let tools = state
                .cua_mcp
                .get_cached_tools(&cache_key)
                .await
                .unwrap_or_else(canonical_cua_tools);

            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tools }
            }))
            .into_response()
        }
        "tools/call" => {
            let tool = body
                .pointer("/params/name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let args = body
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            let bot = match repos::get_bot(&state.db, &claims.workspace_id, &claims.bot_id).await {
                Ok(b) => b,
                Err(e) => {
                    return Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": e.to_string() }]
                        }
                    }))
                    .into_response();
                }
            };

            if !claims.sandbox_available || !state.sandboxes.is_kind_enabled(&bot.sandbox_provider)
            {
                return Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": true,
                        "content": [{
                            "type": "text",
                            "text": "Bot Computer is disabled for this bot."
                        }]
                    }
                }))
                .into_response();
            }

            // Wake the Bot Computer on demand and hold either a turn-scoped lease (released
            // when the turn ends) or a call-scoped lease (for standalone MCP calls).
            let mut _call_lease = None;
            let handle = match &claims.turn_id {
                Some(turn_id) => {
                    match state
                        .sandboxes
                        .acquire_turn_lease(&claims.workspace_id, &claims.bot_id, turn_id)
                        .await
                    {
                        Ok(h) => h,
                        Err(e) => {
                            let reason = e.to_string();
                            tracing::warn!(
                                workspace_id = %claims.workspace_id,
                                bot_id = %claims.bot_id,
                                thread_id = %claims.thread_id,
                                tool = %tool,
                                error = %reason,
                                "bot computer unavailable during Cua MCP tool call"
                            );
                            state
                                .turns
                                .publish_computer_unavailable(&claims.thread_id, turn_id, &reason)
                                .await;
                            return Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "isError": true,
                                    "content": [{
                                        "type": "text",
                                        "text": format!("Bot Computer is currently unavailable ({reason}). Chat, memory, routines, and integrations remain available.")
                                    }]
                                }
                            }))
                            .into_response();
                        }
                    }
                }
                None => {
                    match state
                        .sandboxes
                        .acquire_lease(&claims.workspace_id, &claims.bot_id)
                        .await
                    {
                        Ok((h, lease)) => {
                            _call_lease = Some(lease);
                            h
                        }
                        Err(e) => {
                            let reason = e.to_string();
                            return Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "isError": true,
                                    "content": [{
                                        "type": "text",
                                        "text": format!("Bot Computer is currently unavailable ({reason}). Chat, memory, routines, and integrations remain available.")
                                    }]
                                }
                            }))
                            .into_response();
                        }
                    }
                }
            };

            let slot = state.cua_mcp.upstream_slot(&claims.bot_id).await;
            let mut slot_guard = slot.lock().await;
            let conn = match get_or_connect_upstream(
                &mut slot_guard,
                &state.sandboxes,
                &claims.bot_id,
                &handle,
            )
            .await
            {
                Ok(c) => c,
                Err(e) => {
                    let reason = format!("failed to connect to Bot Computer MCP: {e}");
                    if let Some(ref turn_id) = claims.turn_id {
                        state
                            .turns
                            .publish_computer_unavailable(&claims.thread_id, turn_id, &reason)
                            .await;
                    }
                    return Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": reason }]
                        }
                    }))
                    .into_response();
                }
            };

            let cache_key = (
                bot.sandbox_provider.clone(),
                sandbox_image_cache_key(&bot.sandbox_config_json),
            );
            if state.cua_mcp.get_cached_tools(&cache_key).await.is_none()
                && let Ok(live_tools) = conn.client.list_tools().await
            {
                state.cua_mcp.put_cached_tools(cache_key, live_tools).await;
            }

            let call_res = match conn.client.call_tool(tool, args.clone()).await {
                Ok(result) => Ok(result),
                Err(err) if is_stale_mcp_session_error(&err) => {
                    tracing::warn!(
                        workspace_id = %claims.workspace_id,
                        bot_id = %claims.bot_id,
                        tool = %tool,
                        error = %err,
                        "upstream Cua MCP session became stale; reconnecting once"
                    );
                    *slot_guard = None;
                    match get_or_connect_upstream(
                        &mut slot_guard,
                        &state.sandboxes,
                        &claims.bot_id,
                        &handle,
                    )
                    .await
                    {
                        Ok(fresh) => fresh.client.call_tool(tool, args).await,
                        Err(conn_err) => Err(conn_err),
                    }
                }
                Err(err) => {
                    if is_transport_failure(&err) {
                        *slot_guard = None;
                    }
                    Err(err)
                }
            };
            drop(slot_guard);
            state
                .sandboxes
                .touch_activity(&claims.workspace_id, &claims.bot_id)
                .await;

            match call_res {
                Ok(result) => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": result
                }))
                .into_response(),
                Err(e) => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": e.to_string() }]
                    }
                }))
                .into_response(),
            }
        }
        _ => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("unknown method '{method}'") }
        }))
        .into_response(),
    }
}

/// Handles MCP Streamable-HTTP `DELETE /mcp/cua` session cleanup without closing the bot's
/// persistent upstream Cua container session (so stateful Cua sessions survive across turns).
pub async fn handle_cua_mcp_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Some(sid) = headers
        .get(HEADER_MCP_SESSION_ID)
        .or_else(|| headers.get("mcp-session-id"))
        .and_then(|v| v.to_str().ok())
    {
        state.cua_mcp.sessions.lock().await.remove(sid);
    }
    StatusCode::NO_CONTENT.into_response()
}
