use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use chrono::Utc;
use kbots_core::{
    CoreError, HEADER_MCP_PROTOCOL_VERSION, HEADER_MCP_SESSION_ID, MCP_PROTOCOL_VERSION, Result,
    SecretCipher, new_id,
};
use kbots_db::repos::{self, CreateRoutineParams};
use kbots_db::{DbPool, NotificationRow};
use kbots_memory::{BotWorkspaceManager, read_skill_resource_file, render_activated_skill_content};
use kbots_sandbox::SandboxManager;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::schedule::compute_initial_next_run_at;
use crate::scheduler::RoutineScheduler;

const TOKEN_PREFIX: &str = "kbmcp_";

fn default_sandbox_available() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalMcpTokenClaims {
    pub workspace_id: String,
    pub bot_id: String,
    pub thread_id: String,
    pub exp_unix: i64,
    #[serde(default = "default_sandbox_available")]
    pub sandbox_available: bool,
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub team_id: Option<String>,
}

pub fn mint_internal_mcp_token(
    cipher: &SecretCipher,
    workspace_id: &str,
    bot_id: &str,
    thread_id: &str,
    ttl: Duration,
) -> Result<String> {
    mint_internal_mcp_token_for_turn(cipher, workspace_id, bot_id, thread_id, None, ttl, true)
}

pub fn mint_internal_mcp_token_with_capabilities(
    cipher: &SecretCipher,
    workspace_id: &str,
    bot_id: &str,
    thread_id: &str,
    ttl: Duration,
    sandbox_available: bool,
) -> Result<String> {
    mint_internal_mcp_token_for_turn(
        cipher,
        workspace_id,
        bot_id,
        thread_id,
        None,
        ttl,
        sandbox_available,
    )
}

pub fn mint_internal_mcp_token_for_turn(
    cipher: &SecretCipher,
    workspace_id: &str,
    bot_id: &str,
    thread_id: &str,
    turn_id: Option<&str>,
    ttl: Duration,
    sandbox_available: bool,
) -> Result<String> {
    mint_internal_mcp_token_for_team_turn(
        cipher,
        workspace_id,
        bot_id,
        thread_id,
        None,
        turn_id,
        ttl,
        sandbox_available,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn mint_internal_mcp_token_for_team_turn(
    cipher: &SecretCipher,
    workspace_id: &str,
    bot_id: &str,
    thread_id: &str,
    team_id: Option<&str>,
    turn_id: Option<&str>,
    ttl: Duration,
    sandbox_available: bool,
) -> Result<String> {
    let claims = InternalMcpTokenClaims {
        workspace_id: workspace_id.to_string(),
        bot_id: bot_id.to_string(),
        thread_id: thread_id.to_string(),
        exp_unix: Utc::now().timestamp() + (ttl.as_secs() as i64).max(1),
        sandbox_available,
        turn_id: turn_id.map(String::from),
        team_id: team_id.map(String::from),
    };
    let val = serde_json::to_value(&claims).map_err(|e| CoreError::Crypto(e.to_string()))?;
    let blob = cipher.encrypt_json(&val)?;
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(blob);
    Ok(format!("{TOKEN_PREFIX}{encoded}"))
}

pub fn verify_internal_mcp_token(
    cipher: &SecretCipher,
    raw_token: &str,
) -> Result<InternalMcpTokenClaims> {
    let encoded = raw_token
        .strip_prefix(TOKEN_PREFIX)
        .ok_or_else(|| CoreError::Unauthorized("invalid internal MCP token prefix".to_string()))?;
    let blob = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| CoreError::Unauthorized("malformed internal MCP token".to_string()))?;
    let val = cipher.decrypt_json(&blob).map_err(|_| {
        CoreError::Unauthorized("invalid or tampered internal MCP token".to_string())
    })?;
    let claims: InternalMcpTokenClaims = serde_json::from_value(val)
        .map_err(|_| CoreError::Unauthorized("invalid internal MCP token claims".to_string()))?;
    if Utc::now().timestamp() > claims.exp_unix {
        return Err(CoreError::Unauthorized(
            "internal MCP token expired".to_string(),
        ));
    }
    Ok(claims)
}

pub type NotificationBroadcaster = Arc<dyn Fn(NotificationRow) + Send + Sync>;

/// Callback invoked when an on-demand Computer wake fails during a tool call:
/// `(thread_id, message_id, reason)`.
pub type ComputerUnavailableNotifier = Arc<dyn Fn(String, String, String) + Send + Sync>;

pub struct InternalMcpState {
    pub db: DbPool,
    pub cipher: SecretCipher,
    pub sandboxes: Arc<SandboxManager>,
    pub scheduler: Arc<RoutineScheduler>,
    pub workspaces: Arc<BotWorkspaceManager>,
    pub broadcast_notification: NotificationBroadcaster,
    pub on_computer_unavailable: Option<ComputerUnavailableNotifier>,
    sessions: Mutex<BTreeSet<String>>,
}

impl InternalMcpState {
    pub fn new(
        db: DbPool,
        cipher: SecretCipher,
        sandboxes: Arc<SandboxManager>,
        scheduler: Arc<RoutineScheduler>,
        workspaces: Arc<BotWorkspaceManager>,
        broadcast_notification: NotificationBroadcaster,
    ) -> Self {
        Self {
            db,
            cipher,
            sandboxes,
            scheduler,
            workspaces,
            broadcast_notification,
            on_computer_unavailable: None,
            sessions: Mutex::new(BTreeSet::new()),
        }
    }

    pub fn with_computer_unavailable_notifier(
        mut self,
        notifier: ComputerUnavailableNotifier,
    ) -> Self {
        self.on_computer_unavailable = Some(notifier);
        self
    }
}

pub async fn handle_internal_mcp(
    State(state): State<Arc<InternalMcpState>>,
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
            tracing::warn!(
                target: "kbots_routines::internal_mcp",
                error = %e,
                "rejected internal MCP request with invalid token"
            );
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
            let sid = format!("kbmcp_sess_{}", new_id());
            state.sessions.lock().await.insert(sid.clone());
            let mut resp = Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "kbots-internal-mcp",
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
            let bot_sandbox_enabled =
                repos::get_bot(&state.db, &claims.workspace_id, &claims.bot_id)
                    .await
                    .map(|b| state.sandboxes.is_kind_enabled(&b.sandbox_provider))
                    .unwrap_or(false);
            let include_sandbox_tools = claims.sandbox_available && bot_sandbox_enabled;

            let mut tools = Vec::new();
            if include_sandbox_tools {
                tools.extend([
                    json!({
                        "name": "sandbox_exec",
                        "description": "Run a shell command inside this bot's sandbox container",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "command": { "type": "string", "description": "Shell command to run in the sandbox" },
                                "timeout_secs": { "type": "integer", "description": "Optional timeout in seconds" }
                            },
                            "required": ["command"]
                        }
                    }),
                    json!({
                        "name": "sandbox_file_list",
                        "description": "List files under /home/cua/workspace",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string", "description": "Optional relative directory path under /home/cua/workspace" }
                            }
                        }
                    }),
                    json!({
                        "name": "sandbox_file_read",
                        "description": "Read a file under /home/cua/workspace",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string", "description": "Relative file path under /home/cua/workspace" }
                            },
                            "required": ["path"]
                        }
                    }),
                    json!({
                        "name": "sandbox_file_write",
                        "description": "Write a file under /home/cua/workspace",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string", "description": "Relative file path under /home/cua/workspace" },
                                "content": { "type": "string", "description": "File content to write" }
                            },
                            "required": ["path", "content"]
                        }
                    }),
                    json!({
                        "name": "sandbox_file_delete",
                        "description": "Delete a file under /home/cua/workspace",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string", "description": "Relative file path under /home/cua/workspace" }
                            },
                            "required": ["path"]
                        }
                    }),
                    json!({
                        "name": "sandbox_stop",
                        "description": "Power off and stop this bot's Computer sandbox container (equivalent to clicking Stop in the UI). Preserves all workspace files under /home/cua/workspace; the Computer will wake again on demand if needed later.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {}
                        }
                    }),
                ]);
            }
            if claims.team_id.is_some() {
                tools.extend([
                    json!({
                        "name": "team_file_list",
                        "description": "List files and directories inside this team's shared workspace",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string", "description": "Optional relative directory path inside the team workspace (default: root)" }
                            }
                        }
                    }),
                    json!({
                        "name": "team_file_read",
                        "description": "Read a text file from this team's shared workspace",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string", "description": "Relative file path inside the team workspace" }
                            },
                            "required": ["path"]
                        }
                    }),
                    json!({
                        "name": "team_file_write",
                        "description": "Create or overwrite a text file in this team's shared workspace (parent directories are created automatically)",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string", "description": "Relative file path inside the team workspace" },
                                "content": { "type": "string", "description": "File content to write" }
                            },
                            "required": ["path", "content"]
                        }
                    }),
                    json!({
                        "name": "team_file_delete",
                        "description": "Delete a file or directory from this team's shared workspace",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string", "description": "Relative file or directory path inside the team workspace" }
                            },
                            "required": ["path"]
                        }
                    }),
                    json!({
                        "name": "team_file_move",
                        "description": "Move or rename a file or directory inside this team's shared workspace",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "from": { "type": "string", "description": "Current relative path inside the team workspace" },
                                "to": { "type": "string", "description": "New relative path inside the team workspace" }
                            },
                            "required": ["from", "to"]
                        }
                    }),
                ]);
                if include_sandbox_tools {
                    tools.extend([
                        json!({
                            "name": "team_file_push_from_sandbox",
                            "description": "Copy a file (text or binary) from this bot's Computer (/home/cua/workspace) into the team's shared workspace",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "sandbox_path": { "type": "string", "description": "Relative file path inside /home/cua/workspace" },
                                    "team_path": { "type": "string", "description": "Destination relative file path inside the team shared workspace" }
                                },
                                "required": ["sandbox_path", "team_path"]
                            }
                        }),
                        json!({
                            "name": "team_file_pull_to_sandbox",
                            "description": "Copy a file (text or binary) from the team's shared workspace into this bot's Computer (/home/cua/workspace)",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "team_path": { "type": "string", "description": "Source relative file path inside the team shared workspace" },
                                    "sandbox_path": { "type": "string", "description": "Destination relative file path inside /home/cua/workspace" }
                                },
                                "required": ["team_path", "sandbox_path"]
                            }
                        }),
                    ]);
                }
            }
            tools.extend([
                json!({
                    "name": "routines_list",
                    "description": "List routines owned by this bot",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "enabled": { "type": "boolean", "description": "Optional filter for enabled (true) or paused (false) routines" }
                        }
                    }
                }),
                json!({
                    "name": "routines_create",
                    "description": "Create a scheduled or one-shot routine for this bot",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string", "description": "Routine name" },
                            "prompt": { "type": "string", "description": "Instruction executed when the routine fires" },
                            "trigger_type": { "type": "string", "enum": ["cron", "one_shot"], "description": "Schedule trigger type (default: cron)" },
                            "cron_expr": { "type": "string", "description": "Cron expression (required when trigger_type is cron)" },
                            "timezone": { "type": "string", "description": "IANA timezone name (default: UTC)" },
                            "run_at": { "type": "string", "description": "RFC3339 timestamp for one_shot execution" },
                            "timeout_secs": { "type": "integer", "description": "Optional execution timeout in seconds" }
                        },
                        "required": ["name", "prompt"]
                    }
                }),
                json!({
                    "name": "routines_update",
                    "description": "Update or pause/resume a routine owned by this bot",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "routine_id": { "type": "string", "description": "Routine ID to update" },
                            "name": { "type": "string", "description": "Updated routine name" },
                            "prompt": { "type": "string", "description": "Updated instruction prompt" },
                            "cron_expr": { "type": "string", "description": "Updated cron expression" },
                            "timezone": { "type": "string", "description": "Updated IANA timezone" },
                            "enabled": { "type": "boolean", "description": "Enable (true) or pause (false)" }
                        },
                        "required": ["routine_id"]
                    }
                }),
                json!({
                    "name": "routines_delete",
                    "description": "Delete a routine owned by this bot",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "routine_id": { "type": "string", "description": "Routine ID to delete" }
                        },
                        "required": ["routine_id"]
                    }
                }),
                json!({
                    "name": "memory_note",
                    "description": "Append a single-line permanent memory (<= ENTRY_CHARS UTF-8 bytes) to this bot's OptMem log; returns #id plus any pending nap compression prompt",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "text": { "type": "string", "description": "Single-line UTF-8 memory text within the bot's ENTRY_CHARS byte limit" }
                        },
                        "required": ["text"]
                    }
                }),
                json!({
                    "name": "memory_nap",
                    "description": "Submit a one-line summary for the next pending aligned OptMem block '<lo>-<hi>', or call with no arguments to inspect the next pending compression prompt",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "block_id": { "type": "string", "description": "Aligned inclusive block id like '0-1' or '16-31'" },
                            "summary": { "type": "string", "description": "Single-line summary within ENTRY_CHARS UTF-8 bytes" }
                        }
                    }
                }),
                json!({
                    "name": "memory_recall",
                    "description": "Case-insensitive regex search streaming this bot's OptMem LOG.txt, returning the newest matches within PART_CHARS",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "regex": { "type": "string", "description": "Case-insensitive regular expression to search across all memories" }
                        },
                        "required": ["regex"]
                    }
                }),
                json!({
                    "name": "memory_zoom",
                    "description": "Open an aligned OptMem summary block '<lo>-<hi>' into its two halves (child summaries or raw memories)",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "block_id": { "type": "string", "description": "Aligned inclusive block id like '0-3' or '16-31'" }
                        },
                        "required": ["block_id"]
                    }
                }),
                json!({
                    "name": "memory_forget",
                    "description": "Drop a degraded OptMem summary '<lo>-<hi>' and all ancestor summaries built on top of it (raw memories are never deleted), returning the next nap prompt",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "block_id": { "type": "string", "description": "Aligned inclusive block id like '0-1' or '0-15'" }
                        },
                        "required": ["block_id"]
                    }
                }),
                json!({
                    "name": "notify_user",
                    "description": "Persist a user notification and broadcast it via SSE",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string", "description": "Notification title" },
                            "body": { "type": "string", "description": "Optional notification body" },
                            "level": { "type": "string", "enum": ["info", "warning", "error"], "description": "Severity level (default: info)" }
                        },
                        "required": ["title"]
                    }
                }),
            ]);

            // Register Agent Skills tools only when the bot has at least one valid skill installed.
            let workspaces = state.workspaces.clone();
            let ws_owned = claims.workspace_id.clone();
            let bot_owned = claims.bot_id.clone();
            let skill_names: Vec<String> = tokio::task::spawn_blocking(move || {
                workspaces
                    .discover_bot_skills(&ws_owned, &bot_owned)
                    .map(|d| d.skills.into_iter().map(|s| s.name).collect())
                    .unwrap_or_default()
            })
            .await
            .unwrap_or_default();

            if !skill_names.is_empty() {
                tools.extend([
                    json!({
                        "name": "activate_skill",
                        "description": "Load the full instructions and bundled resource listing for an available skill on this bot",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "name": {
                                    "type": "string",
                                    "enum": skill_names,
                                    "description": "Name of the skill to activate from <available_skills>"
                                }
                            },
                            "required": ["name"]
                        }
                    }),
                    json!({
                        "name": "read_skill_resource",
                        "description": "Read a supporting file (e.g. references/*, scripts/*, assets/*) from an installed skill directory on demand",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "skill_name": {
                                    "type": "string",
                                    "enum": skill_names,
                                    "description": "Name of the skill owning the resource file"
                                },
                                "path": {
                                    "type": "string",
                                    "description": "Relative file path within the skill directory (e.g. 'references/REFERENCE.md' or 'scripts/extract.py')"
                                }
                            },
                            "required": ["skill_name", "path"]
                        }
                    }),
                ]);
            }

            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": tools
                }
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

            let started = Instant::now();
            match dispatch_internal_tool(&state, &claims, tool, &args).await {
                Ok(ToolOutcome::Text(text)) => {
                    tracing::info!(
                        target: "kbots_routines::internal_mcp",
                        workspace_id = %claims.workspace_id,
                        bot_id = %claims.bot_id,
                        thread_id = %claims.thread_id,
                        tool_name = %tool,
                        duration_ms = started.elapsed().as_millis() as u64,
                        "internal MCP tool call succeeded"
                    );
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }]
                        }
                    }))
                    .into_response()
                }
                Ok(ToolOutcome::SoftError(text)) => {
                    tracing::warn!(
                        target: "kbots_routines::internal_mcp",
                        workspace_id = %claims.workspace_id,
                        bot_id = %claims.bot_id,
                        thread_id = %claims.thread_id,
                        tool_name = %tool,
                        duration_ms = started.elapsed().as_millis() as u64,
                        error = %text,
                        "internal MCP tool call returned soft error"
                    );
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": text }]
                        }
                    }))
                    .into_response()
                }
                Err(CoreError::Forbidden(msg)) => {
                    tracing::warn!(
                        target: "kbots_routines::internal_mcp",
                        workspace_id = %claims.workspace_id,
                        bot_id = %claims.bot_id,
                        thread_id = %claims.thread_id,
                        tool_name = %tool,
                        duration_ms = started.elapsed().as_millis() as u64,
                        error = %msg,
                        "internal MCP tool call forbidden"
                    );
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": msg }]
                        }
                    }))
                    .into_response()
                }
                Err(e) => {
                    tracing::warn!(
                        target: "kbots_routines::internal_mcp",
                        workspace_id = %claims.workspace_id,
                        bot_id = %claims.bot_id,
                        thread_id = %claims.thread_id,
                        tool_name = %tool,
                        duration_ms = started.elapsed().as_millis() as u64,
                        error = %e,
                        "internal MCP tool call failed"
                    );
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": e.to_string() }]
                        }
                    }))
                    .into_response()
                }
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

enum ToolOutcome {
    Text(String),
    SoftError(String),
}

async fn dispatch_internal_tool(
    state: &InternalMcpState,
    claims: &InternalMcpTokenClaims,
    tool: &str,
    args: &Value,
) -> Result<ToolOutcome> {
    let ws = &claims.workspace_id;
    let bot = &claims.bot_id;

    let is_sandbox_tool = matches!(
        tool,
        "sandbox_exec"
            | "sandbox_file_list"
            | "sandbox_file_read"
            | "sandbox_file_write"
            | "sandbox_file_delete"
            | "team_file_push_from_sandbox"
            | "team_file_pull_to_sandbox"
    );
    if is_sandbox_tool {
        if !claims.sandbox_available {
            return Err(CoreError::Sandbox(
                "Bot Computer is not available for this turn (disabled or sandbox backend unavailable)."
                    .to_string(),
            ));
        }
        // Lazily wake the Computer and attach a turn-scoped lease if running inside a turn.
        if let Some(ref turn_id) = claims.turn_id
            && let Err(e) = state.sandboxes.acquire_turn_lease(ws, bot, turn_id).await
        {
            let reason = e.to_string();
            tracing::warn!(
                workspace_id = %ws,
                bot_id = %bot,
                thread_id = %claims.thread_id,
                tool = %tool,
                error = %reason,
                "bot computer unavailable during internal MCP tool call"
            );
            if let Some(ref notifier) = state.on_computer_unavailable {
                notifier(claims.thread_id.clone(), turn_id.clone(), reason.clone());
            }
            return Ok(ToolOutcome::SoftError(format!(
                "Bot Computer is currently unavailable ({reason}). Chat, memory, routines, and integrations remain available."
            )));
        }
    }

    let text = match tool {
        // ---------- Sandbox Tools ----------
        "sandbox_exec" => {
            let cmd = args
                .get("command")
                .or_else(|| args.get("cmd"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("sandbox_exec requires 'command'".to_string())
                })?;
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .unwrap_or(60)
                .clamp(1, 300);
            let out = state
                .sandboxes
                .exec_command(ws, bot, cmd, Duration::from_secs(timeout_secs))
                .await?;
            Ok(json!({
                "exit_code": out.exit_code,
                "stdout": out.stdout,
                "stderr": out.stderr
            })
            .to_string())
        }
        "sandbox_file_list" => {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let entries = state.sandboxes.list_files(ws, bot, path).await?;
            Ok(serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string()))
        }
        "sandbox_file_read" => {
            let path = args.get("path").and_then(|v| v.as_str()).ok_or_else(|| {
                CoreError::InvalidInput("sandbox_file_read requires 'path'".to_string())
            })?;
            let bytes = state.sandboxes.read_file(ws, bot, path).await?;
            Ok(String::from_utf8_lossy(&bytes).to_string())
        }
        "sandbox_file_write" => {
            let path = args.get("path").and_then(|v| v.as_str()).ok_or_else(|| {
                CoreError::InvalidInput("sandbox_file_write requires 'path'".to_string())
            })?;
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("sandbox_file_write requires 'content'".to_string())
                })?;
            state
                .sandboxes
                .write_file(ws, bot, path, content.as_bytes())
                .await?;
            Ok(format!("wrote {} bytes to {path}", content.len()))
        }
        "sandbox_file_delete" => {
            let path = args.get("path").and_then(|v| v.as_str()).ok_or_else(|| {
                CoreError::InvalidInput("sandbox_file_delete requires 'path'".to_string())
            })?;
            state.sandboxes.delete_file(ws, bot, path).await?;
            Ok(format!("deleted {path}"))
        }
        "sandbox_stop" => {
            if !claims.sandbox_available {
                return Err(CoreError::Sandbox(
                    "Bot Computer is not available for this turn (disabled or sandbox backend unavailable)."
                        .to_string(),
                ));
            }
            let bot_row = repos::get_bot(&state.db, ws, bot).await?;
            if !state.sandboxes.is_kind_enabled(&bot_row.sandbox_provider) {
                return Err(CoreError::Sandbox(
                    "Bot Computer is disabled for this bot.".to_string(),
                ));
            }
            if let Some(ref turn_id) = claims.turn_id {
                state.sandboxes.release_turn_lease_for_bot(turn_id, bot);
            }
            let before = state.sandboxes.get_status(ws, bot, false).await?;
            if matches!(
                before.state,
                kbots_core::SandboxState::Stopped | kbots_core::SandboxState::Destroyed
            ) {
                Ok(json!({
                    "status": "stopped",
                    "already_stopped": true,
                    "message": "Bot Computer is already powered off."
                })
                .to_string())
            } else {
                state.sandboxes.stop_bot_sandbox(ws, bot).await?;
                Ok(json!({
                    "status": "stopped",
                    "already_stopped": false,
                    "message": "Bot Computer has been powered off. Workspace files under /home/cua/workspace are preserved."
                })
                .to_string())
            }
        }

        // ---------- Routines Tools ----------
        "routines_list" => {
            let enabled_filter = args.get("enabled").and_then(|v| v.as_bool());
            let mut rows = repos::list_bot_routines(&state.db, ws, bot).await?;
            if let Some(en) = enabled_filter {
                rows.retain(|r| (r.enabled != 0) == en);
            }
            let summary: Vec<Value> = rows
                .into_iter()
                .map(|r| {
                    json!({
                        "id": r.id,
                        "name": r.name,
                        "prompt": r.prompt,
                        "trigger_type": r.trigger_type,
                        "cron_expr": r.cron_expr,
                        "timezone": r.timezone,
                        "enabled": r.enabled != 0,
                        "next_run_at": r.next_run_at,
                        "created_by": r.created_by
                    })
                })
                .collect();
            Ok(serde_json::to_string(&summary).unwrap_or_else(|_| "[]".to_string()))
        }
        "routines_create" => {
            let name = args.get("name").and_then(|v| v.as_str()).ok_or_else(|| {
                CoreError::InvalidInput("routines_create requires 'name'".to_string())
            })?;
            let prompt = args.get("prompt").and_then(|v| v.as_str()).ok_or_else(|| {
                CoreError::InvalidInput("routines_create requires 'prompt'".to_string())
            })?;
            let trigger_type = args
                .get("trigger_type")
                .and_then(|v| v.as_str())
                .unwrap_or("cron");
            let cron_expr = args.get("cron_expr").and_then(|v| v.as_str());
            let timezone = args
                .get("timezone")
                .and_then(|v| v.as_str())
                .unwrap_or("UTC");
            let run_at = args.get("run_at").and_then(|v| v.as_str());
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(|v| v.as_i64())
                .unwrap_or(300)
                .clamp(5, 3600);

            let next_run_at = compute_initial_next_run_at(
                trigger_type,
                cron_expr,
                timezone,
                run_at,
                true,
                Utc::now(),
            )?;

            let row = repos::create_routine(
                &state.db,
                CreateRoutineParams {
                    workspace_id: ws,
                    bot_id: bot,
                    name,
                    prompt,
                    trigger_type,
                    cron_expr,
                    timezone,
                    run_at,
                    encrypted_webhook_secret_blob: None,
                    target_thread_id: None,
                    enabled: true,
                    timeout_secs,
                    next_run_at: next_run_at.as_deref(),
                    created_by: "bot",
                },
            )
            .await?;

            state.scheduler.notify_change();
            Ok(json!({
                "id": row.id,
                "name": row.name,
                "trigger_type": row.trigger_type,
                "next_run_at": row.next_run_at,
                "created_by": row.created_by
            })
            .to_string())
        }
        "routines_update" => {
            let routine_id = args
                .get("routine_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("routines_update requires 'routine_id'".to_string())
                })?;
            let existing = repos::get_routine(&state.db, ws, routine_id).await?;
            if existing.bot_id != *bot {
                return Err(CoreError::Forbidden(
                    "routine belongs to a different bot".to_string(),
                ));
            }
            let name = args.get("name").and_then(|v| v.as_str());
            let prompt = args.get("prompt").and_then(|v| v.as_str());
            let cron_expr = args.get("cron_expr").and_then(|v| v.as_str());
            let timezone = args.get("timezone").and_then(|v| v.as_str());
            let enabled = args.get("enabled").and_then(|v| v.as_bool());

            let eff_cron = cron_expr.or(existing.cron_expr.as_deref());
            let eff_tz = timezone.unwrap_or(&existing.timezone);
            let eff_enabled = enabled.unwrap_or(existing.enabled != 0);
            let next_run_at = compute_initial_next_run_at(
                &existing.trigger_type,
                eff_cron,
                eff_tz,
                existing.run_at.as_deref(),
                eff_enabled,
                Utc::now(),
            )?;

            let updated = repos::update_routine(
                &state.db,
                ws,
                routine_id,
                name,
                prompt,
                cron_expr.map(Some),
                timezone,
                None,
                None,
                enabled,
                None,
                Some(next_run_at.as_deref()),
            )
            .await?;
            state.scheduler.notify_change();
            Ok(json!({
                "id": updated.id,
                "name": updated.name,
                "enabled": updated.enabled != 0,
                "next_run_at": updated.next_run_at
            })
            .to_string())
        }
        "routines_delete" => {
            let routine_id = args
                .get("routine_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("routines_delete requires 'routine_id'".to_string())
                })?;
            let existing = repos::get_routine(&state.db, ws, routine_id).await?;
            if existing.bot_id != *bot {
                return Err(CoreError::Forbidden(
                    "routine belongs to a different bot".to_string(),
                ));
            }
            repos::delete_routine(&state.db, ws, routine_id).await?;
            state.scheduler.notify_change();
            Ok(format!("deleted routine {routine_id}"))
        }

        // ---------- OptMem Memory Tools ----------
        "memory_note" => {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| CoreError::InvalidInput("memory_note requires 'text'".to_string()))?
                .to_string();
            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            let bot_owned = bot.to_string();
            let res = tokio::task::spawn_blocking(move || {
                let store = workspaces.open_memory(&ws_owned, &bot_owned)?;
                store.note(&text)
            })
            .await
            .map_err(|e| CoreError::Internal(format!("memory_note task failed: {e}")))??;
            Ok(res.format_mcp_output())
        }
        "memory_nap" => {
            let block_id = args
                .get("block_id")
                .and_then(|v| v.as_str())
                .map(String::from);
            let summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .map(String::from);
            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            let bot_owned = bot.to_string();
            let res = tokio::task::spawn_blocking(move || {
                let store = workspaces.open_memory(&ws_owned, &bot_owned)?;
                store.nap(block_id.as_deref(), summary.as_deref())
            })
            .await
            .map_err(|e| CoreError::Internal(format!("memory_nap task failed: {e}")))??;
            Ok(res.format_mcp_output())
        }
        "memory_recall" => {
            let regex = args
                .get("regex")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("memory_recall requires 'regex'".to_string())
                })?
                .to_string();
            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            let bot_owned = bot.to_string();
            let res = tokio::task::spawn_blocking(move || {
                let store = workspaces.open_memory(&ws_owned, &bot_owned)?;
                store.recall(&regex)
            })
            .await
            .map_err(|e| CoreError::Internal(format!("memory_recall task failed: {e}")))??;
            Ok(res.format_mcp_output())
        }
        "memory_zoom" => {
            let block_id = args
                .get("block_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("memory_zoom requires 'block_id'".to_string())
                })?
                .to_string();
            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            let bot_owned = bot.to_string();
            let res = tokio::task::spawn_blocking(move || {
                let store = workspaces.open_memory(&ws_owned, &bot_owned)?;
                store.zoom(&block_id)
            })
            .await
            .map_err(|e| CoreError::Internal(format!("memory_zoom task failed: {e}")))??;
            Ok(res.format_mcp_output())
        }
        "memory_forget" => {
            let block_id = args
                .get("block_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("memory_forget requires 'block_id'".to_string())
                })?
                .to_string();
            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            let bot_owned = bot.to_string();
            let res = tokio::task::spawn_blocking(move || {
                let store = workspaces.open_memory(&ws_owned, &bot_owned)?;
                store.forget(&block_id)
            })
            .await
            .map_err(|e| CoreError::Internal(format!("memory_forget task failed: {e}")))??;
            Ok(res.format_mcp_output())
        }

        // ---------- Team Shared Workspace Tools ----------
        "team_file_list" => {
            let team_id = claims.team_id.clone().ok_or_else(|| {
                CoreError::InvalidInput(
                    "team_file_list is only available inside a team thread".to_string(),
                )
            })?;
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            let entries = tokio::task::spawn_blocking(move || {
                let tws = workspaces.ensure_team_workspace(&ws_owned, &team_id)?;
                tws.list_files(&path)
            })
            .await
            .map_err(|e| CoreError::Internal(format!("team_file_list task failed: {e}")))??;
            Ok(serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string()))
        }
        "team_file_read" => {
            let team_id = claims.team_id.clone().ok_or_else(|| {
                CoreError::InvalidInput(
                    "team_file_read is only available inside a team thread".to_string(),
                )
            })?;
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("team_file_read requires 'path'".to_string())
                })?
                .to_string();
            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            let bytes = tokio::task::spawn_blocking(move || {
                let tws = workspaces.ensure_team_workspace(&ws_owned, &team_id)?;
                tws.read_file(&path)
            })
            .await
            .map_err(|e| CoreError::Internal(format!("team_file_read task failed: {e}")))??;
            Ok(String::from_utf8_lossy(&bytes).to_string())
        }
        "team_file_write" => {
            let team_id = claims.team_id.clone().ok_or_else(|| {
                CoreError::InvalidInput(
                    "team_file_write is only available inside a team thread".to_string(),
                )
            })?;
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("team_file_write requires 'path'".to_string())
                })?
                .to_string();
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("team_file_write requires 'content'".to_string())
                })?
                .to_string();
            let len = content.len();
            let path_msg = path.clone();
            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            tokio::task::spawn_blocking(move || {
                let tws = workspaces.ensure_team_workspace(&ws_owned, &team_id)?;
                tws.write_file(&path, content.as_bytes())
            })
            .await
            .map_err(|e| CoreError::Internal(format!("team_file_write task failed: {e}")))??;
            Ok(format!(
                "wrote {len} bytes to team workspace path {path_msg}"
            ))
        }
        "team_file_delete" => {
            let team_id = claims.team_id.clone().ok_or_else(|| {
                CoreError::InvalidInput(
                    "team_file_delete is only available inside a team thread".to_string(),
                )
            })?;
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("team_file_delete requires 'path'".to_string())
                })?
                .to_string();
            let path_msg = path.clone();
            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            tokio::task::spawn_blocking(move || {
                let tws = workspaces.ensure_team_workspace(&ws_owned, &team_id)?;
                tws.delete_path(&path)
            })
            .await
            .map_err(|e| CoreError::Internal(format!("team_file_delete task failed: {e}")))??;
            Ok(format!("deleted team workspace path {path_msg}"))
        }
        "team_file_move" => {
            let team_id = claims.team_id.clone().ok_or_else(|| {
                CoreError::InvalidInput(
                    "team_file_move is only available inside a team thread".to_string(),
                )
            })?;
            let from = args
                .get("from")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput("team_file_move requires 'from'".to_string())
                })?
                .to_string();
            let to = args
                .get("to")
                .and_then(|v| v.as_str())
                .ok_or_else(|| CoreError::InvalidInput("team_file_move requires 'to'".to_string()))?
                .to_string();
            let msg = format!("moved {from} to {to}");
            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            tokio::task::spawn_blocking(move || {
                let tws = workspaces.ensure_team_workspace(&ws_owned, &team_id)?;
                tws.move_path(&from, &to)
            })
            .await
            .map_err(|e| CoreError::Internal(format!("team_file_move task failed: {e}")))??;
            Ok(msg)
        }
        "team_file_push_from_sandbox" => {
            let team_id = claims.team_id.clone().ok_or_else(|| {
                CoreError::InvalidInput(
                    "team_file_push_from_sandbox is only available inside a team thread"
                        .to_string(),
                )
            })?;
            let sandbox_path = args
                .get("sandbox_path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput(
                        "team_file_push_from_sandbox requires 'sandbox_path'".to_string(),
                    )
                })?;
            let team_path = args
                .get("team_path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput(
                        "team_file_push_from_sandbox requires 'team_path'".to_string(),
                    )
                })?
                .to_string();
            let bytes = state.sandboxes.read_file(ws, bot, sandbox_path).await?;
            let len = bytes.len();
            let team_path_msg = team_path.clone();
            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            tokio::task::spawn_blocking(move || {
                let tws = workspaces.ensure_team_workspace(&ws_owned, &team_id)?;
                tws.write_file(&team_path, &bytes)
            })
            .await
            .map_err(|e| {
                CoreError::Internal(format!("team_file_push_from_sandbox task failed: {e}"))
            })??;
            Ok(format!(
                "copied {len} bytes from sandbox '{sandbox_path}' to team workspace '{team_path_msg}'"
            ))
        }
        "team_file_pull_to_sandbox" => {
            let team_id = claims.team_id.clone().ok_or_else(|| {
                CoreError::InvalidInput(
                    "team_file_pull_to_sandbox is only available inside a team thread".to_string(),
                )
            })?;
            let team_path = args
                .get("team_path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput(
                        "team_file_pull_to_sandbox requires 'team_path'".to_string(),
                    )
                })?
                .to_string();
            let sandbox_path = args
                .get("sandbox_path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    CoreError::InvalidInput(
                        "team_file_pull_to_sandbox requires 'sandbox_path'".to_string(),
                    )
                })?;
            let team_path_msg = team_path.clone();
            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            let bytes = tokio::task::spawn_blocking(move || {
                let tws = workspaces.ensure_team_workspace(&ws_owned, &team_id)?;
                tws.read_file(&team_path)
            })
            .await
            .map_err(|e| {
                CoreError::Internal(format!("team_file_pull_to_sandbox task failed: {e}"))
            })??;
            let len = bytes.len();
            state
                .sandboxes
                .write_file(ws, bot, sandbox_path, &bytes)
                .await?;
            Ok(format!(
                "copied {len} bytes from team workspace '{team_path_msg}' to sandbox '{sandbox_path}'"
            ))
        }

        // ---------- Agent Skills ----------
        "activate_skill" => {
            let skill_name = args
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::InvalidInput("activate_skill requires 'name'".to_string())
                })?
                .to_string();

            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            let bot_owned = bot.to_string();
            let name_lookup = skill_name.clone();
            let skill = tokio::task::spawn_blocking(move || {
                let disc = workspaces.discover_bot_skills(&ws_owned, &bot_owned)?;
                disc.skills
                    .into_iter()
                    .find(|s| s.name == name_lookup)
                    .ok_or_else(|| {
                        CoreError::NotFound(format!(
                            "skill '{name_lookup}' is not available on this bot"
                        ))
                    })
            })
            .await
            .map_err(|e| CoreError::Internal(format!("activate_skill task failed: {e}")))??;

            let newly_activated =
                repos::add_thread_active_skill(&state.db, &claims.thread_id, &skill.name).await?;
            if !newly_activated {
                Ok(format!(
                    "Skill '{}' is already active in this conversation. Follow the <skill_content name=\"{}\"> instructions already loaded in context (and use read_skill_resource for supporting files).",
                    skill.name, skill.name
                ))
            } else {
                let bot_sandbox_enabled = repos::get_bot(&state.db, ws, bot)
                    .await
                    .map(|b| state.sandboxes.is_kind_enabled(&b.sandbox_provider))
                    .unwrap_or(false);
                let sandbox_enabled = claims.sandbox_available && bot_sandbox_enabled;
                tokio::task::spawn_blocking(move || {
                    render_activated_skill_content(&skill, sandbox_enabled)
                })
                .await
                .map_err(|e| {
                    CoreError::Internal(format!("activate_skill render task failed: {e}"))
                })?
            }
        }
        "read_skill_resource" => {
            let skill_name = args
                .get("skill_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::InvalidInput("read_skill_resource requires 'skill_name'".to_string())
                })?
                .to_string();
            let rel_path = args
                .get("path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::InvalidInput("read_skill_resource requires 'path'".to_string())
                })?
                .to_string();

            let workspaces = state.workspaces.clone();
            let ws_owned = ws.to_string();
            let bot_owned = bot.to_string();
            tokio::task::spawn_blocking(move || {
                let disc = workspaces.discover_bot_skills(&ws_owned, &bot_owned)?;
                let skill = disc
                    .skills
                    .into_iter()
                    .find(|s| s.name == skill_name)
                    .ok_or_else(|| {
                        CoreError::NotFound(format!(
                            "skill '{skill_name}' is not available on this bot"
                        ))
                    })?;
                read_skill_resource_file(&skill, &rel_path)
            })
            .await
            .map_err(|e| CoreError::Internal(format!("read_skill_resource task failed: {e}")))?
        }

        // ---------- Notifications ----------
        "notify_user" => {
            let title = args.get("title").and_then(|v| v.as_str()).ok_or_else(|| {
                CoreError::InvalidInput("notify_user requires 'title'".to_string())
            })?;
            let body = args.get("body").and_then(|v| v.as_str()).unwrap_or("");
            let level = args.get("level").and_then(|v| v.as_str()).unwrap_or("info");
            if !matches!(level, "info" | "warning" | "error") {
                return Err(CoreError::InvalidInput(
                    "level must be 'info', 'warning', or 'error'".to_string(),
                ));
            }
            let notif = repos::create_targeted_notification(
                &state.db,
                ws,
                None,
                Some(bot),
                claims.team_id.as_deref(),
                Some(&claims.thread_id),
                title,
                body,
                level,
            )
            .await?;
            (state.broadcast_notification)(notif.clone());
            Ok(serde_json::to_string(&notif).unwrap_or_else(|_| "{}".to_string()))
        }

        other => Err(CoreError::NotFound(format!(
            "unknown internal kbots MCP tool '{other}'"
        ))),
    }?;
    Ok(ToolOutcome::Text(text))
}
