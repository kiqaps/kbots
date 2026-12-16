use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kbots_core::{
    CoreError, HEADER_MCP_PROTOCOL_VERSION, HEADER_MCP_SESSION_ID, MCP_PROTOCOL_VERSION, Result,
    new_id,
};
use kbots_db::repos;
use kbots_routines::{InternalMcpTokenClaims, verify_internal_mcp_token};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;
use tower::ServiceExt;
use utoipa::OpenApi;

use crate::{ApiDoc, AppState, auth, build_router};

const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const DEFAULT_API_REQUEST_TIMEOUT_SECS: u64 = 60;
const MAX_REF_RESOLVE_DEPTH: usize = 8;

static CACHED_OPENAPI: OnceLock<Value> = OnceLock::new();

fn openapi_spec() -> &'static Value {
    CACHED_OPENAPI.get_or_init(|| {
        serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI spec serialization must succeed")
    })
}

#[derive(Default)]
pub struct EnvMcpState {
    sessions: Mutex<BTreeSet<String>>,
}

impl EnvMcpState {
    pub fn new() -> Self {
        Self::default()
    }
}

enum ToolOutcome {
    Text(String),
    SoftError(String),
}

fn jsonrpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into()
        }
    })
}

pub async fn handle_env_mcp_delete() -> StatusCode {
    StatusCode::NO_CONTENT
}

pub async fn handle_env_mcp(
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
            Json(jsonrpc_error(
                id,
                -32001,
                "missing Authorization Bearer token",
            )),
        )
            .into_response();
    };

    let claims = match verify_internal_mcp_token(&state.cipher, raw_token) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(
                target: "kbots_server::env_mcp",
                error = %e,
                "rejected environment MCP request with invalid token"
            );
            return (
                StatusCode::UNAUTHORIZED,
                Json(jsonrpc_error(id, -32001, e.to_string())),
            )
                .into_response();
        }
    };

    // Re-verify live in SQLite that this bot still exists and has environment management enabled.
    let bot = match repos::get_bot(&state.db, &claims.workspace_id, &claims.bot_id).await {
        Ok(b) => b,
        Err(_) => {
            return (
                StatusCode::FORBIDDEN,
                Json(jsonrpc_error(
                    id,
                    -32003,
                    "calling bot no longer exists in this workspace",
                )),
            )
                .into_response();
        }
    };
    if bot.manages_environment == 0 {
        tracing::warn!(
            target: "kbots_server::env_mcp",
            workspace_id = %claims.workspace_id,
            bot_id = %claims.bot_id,
            "rejected environment MCP request for bot without manages_environment permission"
        );
        return (
            StatusCode::FORBIDDEN,
            Json(jsonrpc_error(
                id,
                -32003,
                "this bot does not have permission to manage the kbots environment",
            )),
        )
            .into_response();
    }

    let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("");
    match method {
        "initialize" => {
            let sid = format!("kbenv_sess_{}", new_id());
            state.env_mcp.sessions.lock().await.insert(sid.clone());
            let mut resp = Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "kbots-environment-mcp",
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
            let tools = env_mcp_tool_definitions();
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

            let started = Instant::now();
            match dispatch_env_tool(&state, &claims, tool, &args).await {
                Ok(ToolOutcome::Text(text)) => {
                    tracing::info!(
                        target: "kbots_server::env_mcp",
                        workspace_id = %claims.workspace_id,
                        bot_id = %claims.bot_id,
                        thread_id = %claims.thread_id,
                        tool_name = %tool,
                        duration_ms = started.elapsed().as_millis() as u64,
                        "environment MCP tool call succeeded"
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
                        target: "kbots_server::env_mcp",
                        workspace_id = %claims.workspace_id,
                        bot_id = %claims.bot_id,
                        thread_id = %claims.thread_id,
                        tool_name = %tool,
                        duration_ms = started.elapsed().as_millis() as u64,
                        "environment MCP tool call returned error response"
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
                Err(e) => {
                    tracing::warn!(
                        target: "kbots_server::env_mcp",
                        workspace_id = %claims.workspace_id,
                        bot_id = %claims.bot_id,
                        thread_id = %claims.thread_id,
                        tool_name = %tool,
                        duration_ms = started.elapsed().as_millis() as u64,
                        error = %e,
                        "environment MCP tool call failed"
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
        _ => Json(jsonrpc_error(
            id,
            -32601,
            format!("unknown method '{method}'"),
        ))
        .into_response(),
    }
}

fn env_mcp_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "api_list",
            "description": "Discover all available kbots REST API endpoints directly from the live OpenAPI specification (covers bots, teams, threads, providers, integrations, skills, routines, sandboxes, memory, workspace settings, users, notifications, logs, and any future APIs). Optionally filter by tag or keyword.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tag": {
                        "type": "string",
                        "description": "Optional OpenAPI tag to filter by (e.g. bots, teams, threads, providers, integrations, skills, routines, sandboxes, memory, workspace, notifications, system, auth)"
                    },
                    "query": {
                        "type": "string",
                        "description": "Optional case-insensitive keyword filter matched against path, HTTP method, operation_id, tag, summary, and description"
                    }
                }
            }
        }),
        json!({
            "name": "api_describe",
            "description": "Inspect the full OpenAPI schema (path/query parameters, request body fields, enums, required fields, and response schemas with $refs resolved) for a specific kbots API endpoint before calling api_request.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "method": {
                        "type": "string",
                        "description": "HTTP method (GET, POST, PUT, PATCH, DELETE) when looking up by path"
                    },
                    "path": {
                        "type": "string",
                        "description": "OpenAPI path template from api_list (e.g. '/api/bots', '/api/providers/{id}', '/api/workspace/settings')"
                    },
                    "operation_id": {
                        "type": "string",
                        "description": "Alternative lookup by operation_id from api_list (e.g. 'create_bot', 'create_team')"
                    }
                }
            }
        }),
        json!({
            "name": "api_request",
            "description": "Execute any kbots REST API request (/api/...) with full workspace owner privileges. Use api_list and api_describe first to confirm endpoint paths and schemas.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "method": {
                        "type": "string",
                        "enum": ["GET", "POST", "PUT", "PATCH", "DELETE"],
                        "description": "HTTP method"
                    },
                    "path": {
                        "type": "string",
                        "description": "API path starting with '/api/' (e.g. '/api/bots', '/api/teams', '/api/providers', '/api/skills', '/api/workspace/settings')"
                    },
                    "query": {
                        "type": "object",
                        "description": "Optional query parameters as key-value pairs"
                    },
                    "body": {
                        "description": "Optional JSON request body for POST, PUT, PATCH, or DELETE requests"
                    }
                },
                "required": ["method", "path"]
            }
        }),
        json!({
            "name": "chat_with_bot",
            "description": "Send a message to another bot or a team thread in this workspace and optionally wait for the reply(s). Creates a new thread automatically unless thread_id is provided.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "bot_id": {
                        "type": "string",
                        "description": "Target bot ID (for a solo bot conversation)"
                    },
                    "bot_handle": {
                        "type": "string",
                        "description": "Target bot @handle / slug (alternative to bot_id)"
                    },
                    "team_id": {
                        "type": "string",
                        "description": "Target team ID (remember to @mention one or more team bots or @all in message so they reply)"
                    },
                    "thread_id": {
                        "type": "string",
                        "description": "Optional existing bot or team thread ID to continue chatting in"
                    },
                    "thread_title": {
                        "type": "string",
                        "description": "Optional title when creating a new thread"
                    },
                    "message": {
                        "type": "string",
                        "description": "Message content to send"
                    },
                    "wait_for_reply": {
                        "type": "boolean",
                        "description": "Whether to wait for the target bot(s) to finish replying before returning (default: true)"
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "description": "Maximum seconds to wait for reply when wait_for_reply is true (default: 120, range: 1..=240)"
                    }
                },
                "required": ["message"]
            }
        }),
    ]
}

async fn dispatch_env_tool(
    state: &Arc<AppState>,
    claims: &InternalMcpTokenClaims,
    tool: &str,
    args: &Value,
) -> Result<ToolOutcome> {
    match tool {
        "api_list" => handle_api_list(args),
        "api_describe" => handle_api_describe(args),
        "api_request" => handle_api_request(state, claims, args).await,
        "chat_with_bot" => handle_chat_with_bot(state, claims, args).await,
        _ => Err(CoreError::InvalidInput(format!(
            "unknown environment management tool '{tool}'"
        ))),
    }
}

fn is_streaming_or_ws_path(path: &str) -> Option<&'static str> {
    let clean = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    if clean == "/api/events" {
        return Some(
            "GET /api/events is an infinite SSE stream; use GET /api/notifications instead",
        );
    }
    if clean == "/api/system/logs/stream" {
        return Some(
            "GET /api/system/logs/stream is an infinite SSE stream; use GET /api/system/logs instead",
        );
    }
    if clean.starts_with("/api/threads/") && clean.ends_with("/stream") {
        return Some(
            "GET /api/threads/{id}/stream is an infinite SSE stream; use GET /api/threads/{id}/messages or chat_with_bot instead",
        );
    }
    if clean.starts_with("/api/bots/") && clean.ends_with("/sandbox/screen/stream") {
        return Some(
            "GET /api/bots/{id}/sandbox/screen/stream is a WebSocket stream; use GET /api/bots/{id}/sandbox/screenshot instead",
        );
    }
    if clean.starts_with("/api/bots/") && clean.ends_with("/sandbox/terminal") {
        return Some(
            "GET /api/bots/{id}/sandbox/terminal is a WebSocket PTY stream and cannot be invoked via HTTP api_request",
        );
    }
    None
}

fn handle_api_list(args: &Value) -> Result<ToolOutcome> {
    let spec = openapi_spec();
    let tag_filter = args
        .get("tag")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let query_filter = args
        .get("query")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let mut tag_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut endpoints: Vec<Value> = Vec::new();
    let mut total = 0usize;

    if let Some(paths) = spec.get("paths").and_then(|v| v.as_object()) {
        for (path, path_item) in paths {
            let Some(methods) = path_item.as_object() else {
                continue;
            };
            for (method, op) in methods {
                let method_upper = method.to_ascii_uppercase();
                if !matches!(
                    method_upper.as_str(),
                    "GET" | "POST" | "PUT" | "PATCH" | "DELETE"
                ) {
                    continue;
                }
                total += 1;
                let tags: Vec<String> = op
                    .get("tags")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|t| t.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                for t in &tags {
                    *tag_counts.entry(t.clone()).or_insert(0) += 1;
                }

                let operation_id = op
                    .get("operationId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let summary = op
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .or_else(|| op.get("description").and_then(|v| v.as_str()))
                    .unwrap_or("")
                    .trim()
                    .to_string();

                if let Some(ref tf) = tag_filter
                    && !tags.iter().any(|t| t.to_ascii_lowercase() == *tf)
                {
                    continue;
                }

                if let Some(ref qf) = query_filter {
                    let haystack = format!(
                        "{} {} {} {} {}",
                        method_upper,
                        path,
                        operation_id,
                        tags.join(" "),
                        summary
                    )
                    .to_ascii_lowercase();
                    if !haystack.contains(qf) {
                        continue;
                    }
                }

                let mut entry = Map::new();
                entry.insert("method".to_string(), Value::String(method_upper));
                entry.insert("path".to_string(), Value::String(path.clone()));
                if !tags.is_empty() {
                    entry.insert("tags".to_string(), json!(tags));
                }
                if !operation_id.is_empty() {
                    entry.insert("operation_id".to_string(), Value::String(operation_id));
                }
                if !summary.is_empty() {
                    entry.insert("summary".to_string(), Value::String(summary));
                }
                if let Some(note) = is_streaming_or_ws_path(path) {
                    entry.insert("streaming".to_string(), Value::Bool(true));
                    entry.insert("note".to_string(), Value::String(note.to_string()));
                }
                endpoints.push(Value::Object(entry));
            }
        }
    }

    let version = spec
        .pointer("/info/version")
        .and_then(|v| v.as_str())
        .unwrap_or(env!("CARGO_PKG_VERSION"));

    Ok(ToolOutcome::Text(
        json!({
            "version": version,
            "tags": tag_counts,
            "total": total,
            "matched": endpoints.len(),
            "endpoints": endpoints,
        })
        .to_string(),
    ))
}

fn resolve_openapi_refs(
    value: &Value,
    spec: &Value,
    visiting: &mut HashSet<String>,
    depth: usize,
) -> Value {
    if depth >= MAX_REF_RESOLVE_DEPTH {
        return value.clone();
    }
    match value {
        Value::Object(map) => {
            if let Some(ref_str) = map.get("$ref").and_then(|v| v.as_str())
                && let Some(schema_name) = ref_str.strip_prefix("#/components/schemas/")
            {
                if visiting.contains(schema_name) {
                    return json!({ "$recursive_ref": schema_name });
                }
                if let Some(target) = spec
                    .pointer(&format!("/components/schemas/{schema_name}"))
                    .cloned()
                {
                    visiting.insert(schema_name.to_string());
                    let mut resolved = resolve_openapi_refs(&target, spec, visiting, depth + 1);
                    visiting.remove(schema_name);
                    // Preserve any sibling annotations (e.g. description) alongside resolved schema
                    if let Value::Object(ref mut target_map) = resolved {
                        for (k, v) in map {
                            if k != "$ref" && !target_map.contains_key(k) {
                                target_map.insert(
                                    k.clone(),
                                    resolve_openapi_refs(v, spec, visiting, depth + 1),
                                );
                            }
                        }
                    }
                    return resolved;
                }
            }
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(
                    k.clone(),
                    resolve_openapi_refs(v, spec, visiting, depth + 1),
                );
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| resolve_openapi_refs(item, spec, visiting, depth + 1))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn handle_api_describe(args: &Value) -> Result<ToolOutcome> {
    let spec = openapi_spec();
    let op_id_query = args
        .get("operation_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let path_query = args
        .get("path")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty());
    let method_query = args
        .get("method")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let Some(paths) = spec.get("paths").and_then(|v| v.as_object()) else {
        return Err(CoreError::Internal(
            "OpenAPI spec has no paths table".to_string(),
        ));
    };

    let mut matched: Option<(String, String, &Value)> = None;

    if let Some(target_op_id) = op_id_query {
        'outer: for (path, item) in paths {
            if let Some(methods) = item.as_object() {
                for (method, op) in methods {
                    if op
                        .get("operationId")
                        .and_then(|v| v.as_str())
                        .is_some_and(|oid| oid.eq_ignore_ascii_case(target_op_id))
                    {
                        matched = Some((method.to_ascii_uppercase(), path.clone(), op));
                        break 'outer;
                    }
                }
            }
        }
    } else if let Some(target_path) = path_query {
        let Some(path_item) = paths
            .iter()
            .find(|(p, _)| p.trim_end_matches('/') == target_path)
            .map(|(_, v)| v)
        else {
            return Err(CoreError::NotFound(format!(
                "endpoint path '{target_path}' not found in OpenAPI spec; call api_list to see available paths"
            )));
        };
        let Some(methods) = path_item.as_object() else {
            return Err(CoreError::NotFound(format!(
                "no HTTP methods found for '{target_path}'"
            )));
        };
        if let Some(ref m) = method_query {
            if let Some(op) = methods.get(m) {
                matched = Some((m.to_ascii_uppercase(), target_path.to_string(), op));
            } else {
                let avail: Vec<String> = methods.keys().map(|k| k.to_ascii_uppercase()).collect();
                return Err(CoreError::NotFound(format!(
                    "method '{}' not supported on '{}'; available methods: {}",
                    m.to_ascii_uppercase(),
                    target_path,
                    avail.join(", ")
                )));
            }
        } else if methods.len() == 1 {
            let (m, op) = methods.iter().next().unwrap();
            matched = Some((m.to_ascii_uppercase(), target_path.to_string(), op));
        } else {
            let avail: Vec<String> = methods.keys().map(|k| k.to_ascii_uppercase()).collect();
            return Err(CoreError::InvalidInput(format!(
                "'{}' supports multiple methods ({}); specify 'method' as well",
                target_path,
                avail.join(", ")
            )));
        }
    } else {
        return Err(CoreError::InvalidInput(
            "api_describe requires either 'operation_id' or 'path' (and 'method')".to_string(),
        ));
    }

    let Some((method_upper, path, op)) = matched else {
        return Err(CoreError::NotFound(
            "matching endpoint was not found in OpenAPI spec; call api_list to discover endpoints"
                .to_string(),
        ));
    };

    let mut visiting = HashSet::new();
    let resolved_params = op
        .get("parameters")
        .map(|p| resolve_openapi_refs(p, spec, &mut visiting, 0))
        .unwrap_or_else(|| json!([]));
    let resolved_body = op
        .get("requestBody")
        .and_then(|rb| rb.get("content"))
        .and_then(|c| c.as_object())
        .and_then(|content_map| {
            content_map
                .get("application/json")
                .or_else(|| content_map.values().next())
        })
        .and_then(|media| media.get("schema"))
        .map(|s| resolve_openapi_refs(s, spec, &mut visiting, 0));
    let body_required = op
        .get("requestBody")
        .and_then(|rb| rb.get("required"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let resolved_responses = op
        .get("responses")
        .map(|r| resolve_openapi_refs(r, spec, &mut visiting, 0))
        .unwrap_or_else(|| json!({}));

    let mut out = Map::new();
    out.insert("method".to_string(), Value::String(method_upper));
    out.insert("path".to_string(), Value::String(path.clone()));
    if let Some(oid) = op.get("operationId").and_then(|v| v.as_str()) {
        out.insert("operation_id".to_string(), Value::String(oid.to_string()));
    }
    if let Some(tags) = op.get("tags") {
        out.insert("tags".to_string(), tags.clone());
    }
    if let Some(summary) = op.get("summary").and_then(|v| v.as_str())
        && !summary.is_empty()
    {
        out.insert("summary".to_string(), Value::String(summary.to_string()));
    }
    if let Some(desc) = op.get("description").and_then(|v| v.as_str())
        && !desc.is_empty()
    {
        out.insert("description".to_string(), Value::String(desc.to_string()));
    }
    out.insert("parameters".to_string(), resolved_params);
    if let Some(schema) = resolved_body {
        out.insert(
            "request_body".to_string(),
            json!({
                "required": body_required,
                "content_type": "application/json",
                "schema": schema
            }),
        );
    }
    out.insert("responses".to_string(), resolved_responses);
    if let Some(note) = is_streaming_or_ws_path(&path) {
        out.insert("streaming".to_string(), Value::Bool(true));
        out.insert("note".to_string(), Value::String(note.to_string()));
    }

    Ok(ToolOutcome::Text(Value::Object(out).to_string()))
}

async fn resolve_owner_for_workspace(
    state: &AppState,
    workspace_id: &str,
) -> Result<kbots_db::UserRow> {
    if let Some(owner) = repos::get_workspace_owner(&state.db, workspace_id).await? {
        return Ok(owner);
    }
    Err(CoreError::Unauthorized(
        "workspace has no owner user configured for environment management".to_string(),
    ))
}

fn parse_maybe_json_string(val: Value) -> Value {
    if let Value::String(ref s) = val {
        let trimmed = s.trim();
        if ((trimmed.starts_with('{') && trimmed.ends_with('}'))
            || (trimmed.starts_with('[') && trimmed.ends_with(']')))
            && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
        {
            return parsed;
        }
    }
    val
}

fn build_validated_api_uri(raw_path: &str, query_arg: Option<&Value>) -> Result<String> {
    let trimmed = raw_path.trim();
    if !trimmed.starts_with("/api/") {
        return Err(CoreError::InvalidInput(
            "api_request 'path' must start with '/api/'".to_string(),
        ));
    }
    if trimmed.starts_with("//")
        || trimmed.contains("..")
        || trimmed.contains('\r')
        || trimmed.contains('\n')
        || trimmed.contains('\\')
    {
        return Err(CoreError::InvalidInput(
            "api_request 'path' contains invalid characters or traversal segments".to_string(),
        ));
    }
    if let Some(note) = is_streaming_or_ws_path(trimmed) {
        return Err(CoreError::InvalidInput(note.to_string()));
    }

    let (base_path, existing_qs) = match trimmed.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (trimmed, None),
    };

    let mut pairs: Vec<(String, String)> = Vec::new();
    if let Some(qs) = existing_qs {
        for (k, v) in url::form_urlencoded::parse(qs.as_bytes()) {
            pairs.push((k.into_owned(), v.into_owned()));
        }
    }

    if let Some(qval) = query_arg.filter(|v| !v.is_null()) {
        let parsed = parse_maybe_json_string(qval.clone());
        let Some(obj) = parsed.as_object() else {
            return Err(CoreError::InvalidInput(
                "api_request 'query' must be a JSON object".to_string(),
            ));
        };
        for (k, v) in obj {
            match v {
                Value::Null => {}
                Value::String(s) => pairs.push((k.clone(), s.clone())),
                Value::Bool(b) => pairs.push((k.clone(), b.to_string())),
                Value::Number(n) => pairs.push((k.clone(), n.to_string())),
                Value::Array(arr) => {
                    for item in arr {
                        match item {
                            Value::Null => {}
                            Value::String(s) => pairs.push((k.clone(), s.clone())),
                            Value::Bool(b) => pairs.push((k.clone(), b.to_string())),
                            Value::Number(n) => pairs.push((k.clone(), n.to_string())),
                            other => pairs.push((k.clone(), other.to_string())),
                        }
                    }
                }
                other => pairs.push((k.clone(), other.to_string())),
            }
        }
    }

    if pairs.is_empty() {
        Ok(base_path.to_string())
    } else {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in &pairs {
            ser.append_pair(k, v);
        }
        Ok(format!("{base_path}?{}", ser.finish()))
    }
}

async fn handle_api_request(
    state: &Arc<AppState>,
    claims: &InternalMcpTokenClaims,
    args: &Value,
) -> Result<ToolOutcome> {
    let raw_method = args
        .get("method")
        .and_then(|v| v.as_str())
        .ok_or_else(|| CoreError::InvalidInput("api_request requires 'method'".to_string()))?;
    let method = match raw_method.trim().to_ascii_uppercase().as_str() {
        "GET" => Method::GET,
        "POST" => Method::POST,
        "PUT" => Method::PUT,
        "PATCH" => Method::PATCH,
        "DELETE" => Method::DELETE,
        other => {
            return Err(CoreError::InvalidInput(format!(
                "unsupported HTTP method '{other}'; expected GET, POST, PUT, PATCH, or DELETE"
            )));
        }
    };

    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| CoreError::InvalidInput("api_request requires 'path'".to_string()))?;
    let uri = build_validated_api_uri(raw_path, args.get("query"))?;

    let owner = resolve_owner_for_workspace(state, &claims.workspace_id).await?;
    let env_token = auth::mint_env_manager_token(
        &state.cipher,
        &claims.workspace_id,
        &claims.bot_id,
        &owner.id,
        Duration::from_secs(60),
    )
    .map_err(|e| CoreError::Internal(format!("failed to mint env manager token: {e:?}")))?;

    let mut req_builder = Request::builder()
        .method(method.clone())
        .uri(&uri)
        .header(header::AUTHORIZATION, format!("Bearer {env_token}"))
        .header(header::ACCEPT, "application/json");

    let req_body = if let Some(body_val) = args.get("body").filter(|v| !v.is_null()) {
        let normalized = parse_maybe_json_string(body_val.clone());
        let bytes = serde_json::to_vec(&normalized)
            .map_err(|e| CoreError::InvalidInput(format!("failed to serialize body: {e}")))?;
        req_builder = req_builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(bytes)
    } else {
        Body::empty()
    };

    let request = req_builder
        .body(req_body)
        .map_err(|e| CoreError::InvalidInput(format!("invalid API request: {e}")))?;

    tracing::info!(
        target: "kbots_server::env_mcp",
        workspace_id = %claims.workspace_id,
        bot_id = %claims.bot_id,
        method = %method,
        uri = %uri,
        "dispatching environment manager API request"
    );

    let router = build_router(state.clone());
    let resp = tokio::time::timeout(
        Duration::from_secs(DEFAULT_API_REQUEST_TIMEOUT_SECS),
        router.oneshot(request),
    )
    .await
    .map_err(|_| {
        CoreError::Internal(format!(
            "API request {method} {uri} timed out after {DEFAULT_API_REQUEST_TIMEOUT_SECS}s"
        ))
    })?
    .map_err(|e| CoreError::Internal(format!("router dispatch error: {e}")))?;

    let status = resp.status();
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    if content_type
        .to_ascii_lowercase()
        .contains("text/event-stream")
    {
        return Ok(ToolOutcome::SoftError(
            json!({
                "status": status.as_u16(),
                "ok": false,
                "error": "endpoint returned an SSE stream (text/event-stream), which cannot be collected by api_request; use a non-streaming REST endpoint instead"
            })
            .to_string(),
        ));
    }

    let bytes = tokio::time::timeout(
        Duration::from_secs(DEFAULT_API_REQUEST_TIMEOUT_SECS),
        axum::body::to_bytes(resp.into_body(), MAX_RESPONSE_BYTES),
    )
    .await
    .map_err(|_| CoreError::Internal("reading API response body timed out".to_string()))?
    .map_err(|e| {
        CoreError::Internal(format!(
            "API response exceeded {MAX_RESPONSE_BYTES} bytes or failed to read: {e}"
        ))
    })?;

    let parsed_body: Value = if bytes.is_empty() {
        Value::Null
    } else if content_type.to_ascii_lowercase().contains("json") {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    } else if content_type.is_empty()
        || content_type.starts_with("text/")
        || content_type.contains("xml")
    {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    } else {
        json!({
            "binary": true,
            "content_type": content_type,
            "size_bytes": bytes.len()
        })
    };

    let payload = json!({
        "status": status.as_u16(),
        "ok": status.is_success(),
        "body": parsed_body
    })
    .to_string();

    if status.is_success() {
        Ok(ToolOutcome::Text(payload))
    } else {
        Ok(ToolOutcome::SoftError(payload))
    }
}

async fn handle_chat_with_bot(
    state: &Arc<AppState>,
    claims: &InternalMcpTokenClaims,
    args: &Value,
) -> Result<ToolOutcome> {
    let message = args
        .get("message")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::InvalidInput("chat_with_bot requires 'message'".to_string()))?;

    let wait_for_reply = args
        .get("wait_for_reply")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let timeout_secs = args
        .get("timeout_secs")
        .and_then(|v| v.as_u64())
        .unwrap_or(120)
        .clamp(1, 240);

    let thread_id_arg = args
        .get("thread_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let team_id_arg = args
        .get("team_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let bot_id_arg = args
        .get("bot_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let bot_handle_arg = args
        .get("bot_handle")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let thread_title = args
        .get("thread_title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Environment Manager Chat");

    let ws = &claims.workspace_id;
    let owner_id = repos::get_workspace_owner(&state.db, ws)
        .await?
        .map(|u| u.id);

    // Resolve or create target thread
    let thread = if let Some(tid) = thread_id_arg {
        repos::get_thread(&state.db, ws, tid).await?
    } else if let Some(team_id) = team_id_arg {
        let _ = repos::get_team(&state.db, ws, team_id).await?;
        repos::create_team_thread(
            &state.db,
            ws,
            team_id,
            thread_title,
            "chat",
            owner_id.as_deref(),
        )
        .await?
    } else if let Some(bid) = bot_id_arg {
        let target_bot = repos::get_bot(&state.db, ws, bid).await?;
        repos::create_thread(
            &state.db,
            ws,
            &target_bot.id,
            thread_title,
            "chat",
            owner_id.as_deref(),
        )
        .await?
    } else if let Some(handle) = bot_handle_arg {
        let target_bot = repos::find_bot_by_slug(&state.db, ws, handle)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("bot handle '@{handle}' not found")))?;
        repos::create_thread(
            &state.db,
            ws,
            &target_bot.id,
            thread_title,
            "chat",
            owner_id.as_deref(),
        )
        .await?
    } else {
        return Err(CoreError::InvalidInput(
            "chat_with_bot requires one of 'bot_id', 'bot_handle', 'team_id', or 'thread_id'"
                .to_string(),
        ));
    };

    if thread.id == claims.thread_id {
        return Err(CoreError::Conflict(
            "cannot send a chat_with_bot message to the currently active thread".to_string(),
        ));
    }

    if let Some(ref team_id) = thread.team_id {
        let (user_msg, spawned_msgs) = state
            .turns
            .start_team_message(
                ws,
                &thread,
                team_id,
                owner_id.as_deref(),
                message,
                Duration::from_secs(timeout_secs.max(30)),
            )
            .await?;

        let team_bots = repos::list_team_bots(&state.db, ws, team_id)
            .await
            .unwrap_or_default();
        let mut timed_out = false;
        let mut skipped_self_wait = false;

        if wait_for_reply && !spawned_msgs.is_empty() {
            let wait_ids: Vec<String> = spawned_msgs
                .iter()
                .filter(|m| {
                    if m.bot_id.as_deref() == Some(claims.bot_id.as_str()) {
                        skipped_self_wait = true;
                        false
                    } else {
                        true
                    }
                })
                .map(|m| m.id.clone())
                .collect();

            if !wait_ids.is_empty() {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
                loop {
                    let mut all_done = true;
                    for mid in &wait_ids {
                        if let Ok(m) = repos::get_message(&state.db, ws, mid).await
                            && m.status == "streaming"
                        {
                            all_done = false;
                            break;
                        }
                    }
                    if all_done {
                        break;
                    }
                    if tokio::time::Instant::now() >= deadline {
                        timed_out = true;
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }

        let mut replies = Vec::with_capacity(spawned_msgs.len());
        for orig in spawned_msgs {
            let latest = repos::get_message(&state.db, ws, &orig.id)
                .await
                .unwrap_or(orig);
            let bot_meta = latest
                .bot_id
                .as_deref()
                .and_then(|bid| team_bots.iter().find(|b| b.id == bid));
            replies.push(json!({
                "message_id": latest.id,
                "bot_id": latest.bot_id,
                "bot_name": bot_meta.map(|b| b.name.as_str()),
                "bot_handle": bot_meta.map(|b| b.slug.as_str()),
                "status": latest.status,
                "content": latest.content,
                "error_message": latest.error_message,
            }));
        }

        return Ok(ToolOutcome::Text(
            json!({
                "thread_id": thread.id,
                "team_id": team_id,
                "user_message_id": user_msg.id,
                "replies": replies,
                "timed_out": timed_out,
                "skipped_self_wait": skipped_self_wait,
            })
            .to_string(),
        ));
    }

    // Solo bot thread
    let target_bot_id = thread
        .bot_id
        .as_deref()
        .ok_or_else(|| CoreError::Internal("thread has neither bot_id nor team_id".to_string()))?;
    if target_bot_id == claims.bot_id && wait_for_reply {
        return Err(CoreError::InvalidInput(
            "cannot synchronously wait for a reply from yourself (would deadlock on this bot's turn queue); target another bot or set wait_for_reply=false"
                .to_string(),
        ));
    }

    let target_bot = repos::get_bot(&state.db, ws, target_bot_id).await?;
    let (user_msg, assistant_msg, join) = state
        .turns
        .start_chat_turn(
            ws,
            &thread,
            &target_bot,
            owner_id.as_deref(),
            message,
            Duration::from_secs(timeout_secs.max(30)),
        )
        .await?;

    let mut timed_out = false;
    let final_msg = if wait_for_reply {
        match tokio::time::timeout(Duration::from_secs(timeout_secs), join).await {
            Ok(Ok(Ok(done_msg))) => done_msg,
            Ok(Ok(Err(_))) | Ok(Err(_)) => repos::get_message(&state.db, ws, &assistant_msg.id)
                .await
                .unwrap_or(assistant_msg),
            Err(_) => {
                timed_out = true;
                repos::get_message(&state.db, ws, &assistant_msg.id)
                    .await
                    .unwrap_or(assistant_msg)
            }
        }
    } else {
        assistant_msg
    };

    Ok(ToolOutcome::Text(
        json!({
            "thread_id": thread.id,
            "user_message_id": user_msg.id,
            "replies": [{
                "message_id": final_msg.id,
                "bot_id": target_bot.id,
                "bot_name": target_bot.name,
                "bot_handle": target_bot.slug,
                "status": final_msg.status,
                "content": final_msg.content,
                "error_message": final_msg.error_message,
            }],
            "timed_out": timed_out,
        })
        .to_string(),
    ))
}
