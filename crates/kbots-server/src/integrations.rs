use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kbots_core::{
    HEADER_MCP_PROTOCOL_VERSION, HEADER_MCP_SESSION_ID, InboundWebhookOutcome,
    InboundWebhookRequest, IntegrationKind, IntegrationTestResult, MCP_PROTOCOL_VERSION, new_id,
};
use kbots_db::{IntegrationRow, RoutineEventSubscriptionRow, repos};
use kbots_integrations::{
    config_url_changed, execute_github_tool, execute_slack_tool, github_tool_definitions,
    slack_tool_definitions, subscription_matches_event,
};
use kbots_routines::{sanitize_webhook_headers, verify_internal_mcp_token};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;

use crate::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct IntegrationResponse {
    pub id: String,
    pub workspace_id: String,
    pub kind: String,
    pub name: String,
    pub config: serde_json::Value,
    pub has_secrets: bool,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl From<IntegrationRow> for IntegrationResponse {
    fn from(r: IntegrationRow) -> Self {
        Self {
            id: r.id,
            workspace_id: r.workspace_id,
            kind: r.kind,
            name: r.name,
            config: serde_json::from_str(&r.config_json).unwrap_or_else(|_| json!({})),
            has_secrets: r.encrypted_secrets_blob.is_some(),
            enabled: r.enabled != 0,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateIntegrationRequest {
    pub kind: String, // mcp_http | mcp_stdio | slack | github
    pub name: String,
    #[serde(default)]
    pub config: serde_json::Value,
    pub secrets: Option<serde_json::Value>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateIntegrationRequest {
    pub name: Option<String>,
    pub config: Option<serde_json::Value>,
    pub secrets: Option<serde_json::Value>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetBotIntegrationsRequest {
    pub integration_ids: Vec<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateSubscriptionRequest {
    pub routine_id: String,
    pub event_type: String,
    #[serde(default)]
    pub filter: serde_json::Value,
    pub enabled: Option<bool>,
}

fn require_owner_for_stdio(auth: &AuthContext, kind: &str) -> ApiResult<()> {
    if kind == IntegrationKind::McpStdio.as_str() && !auth.is_owner() {
        return Err(ApiError::forbidden(
            "only workspace owners may create, edit, delete, or test mcp_stdio integrations",
        ));
    }
    Ok(())
}

fn decrypt_secrets_or_empty(state: &AppState, row: &IntegrationRow) -> ApiResult<Value> {
    match &row.encrypted_secrets_blob {
        Some(blob) => Ok(state.cipher.decrypt_json(blob)?),
        None => Ok(json!({})),
    }
}

#[utoipa::path(
    get,
    path = "/api/integrations",
    tag = "integrations",
    responses((status = 200, body = [IntegrationResponse]))
)]
pub async fn list_integrations(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<IntegrationResponse>>> {
    let rows = repos::list_integrations(&state.db, &auth.workspace_id).await?;
    Ok(Json(
        rows.into_iter().map(IntegrationResponse::from).collect(),
    ))
}

#[utoipa::path(
    post,
    path = "/api/integrations",
    tag = "integrations",
    request_body = CreateIntegrationRequest,
    responses((status = 201, body = IntegrationResponse), (status = 403))
)]
pub async fn create_integration(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Json(req): Json<CreateIntegrationRequest>,
) -> ApiResult<(StatusCode, Json<IntegrationResponse>)> {
    if req.name.trim().is_empty() {
        return Err(ApiError::bad_request("integration name is required"));
    }
    if IntegrationKind::parse(&req.kind).is_none() {
        return Err(ApiError::bad_request(format!(
            "unsupported integration kind '{}'",
            req.kind
        )));
    }
    require_owner_for_stdio(&auth, &req.kind)?;

    let cfg_json = serde_json::to_string(&req.config).unwrap_or_else(|_| "{}".to_string());
    let enc_blob = match &req.secrets {
        Some(v) if !v.is_null() && v != &json!({}) => Some(state.cipher.encrypt_json(v)?),
        _ => None,
    };

    let row = repos::create_integration(
        &state.db,
        &auth.workspace_id,
        &req.kind,
        req.name.trim(),
        &cfg_json,
        enc_blob.as_deref(),
        req.enabled.unwrap_or(true),
    )
    .await?;

    Ok((StatusCode::CREATED, Json(IntegrationResponse::from(row))))
}

#[utoipa::path(
    patch,
    path = "/api/integrations/{id}",
    tag = "integrations",
    params(("id" = String, Path, description = "Integration ID")),
    request_body = UpdateIntegrationRequest,
    responses((status = 200, body = IntegrationResponse), (status = 403), (status = 404))
)]
pub async fn update_integration(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    Json(req): Json<UpdateIntegrationRequest>,
) -> ApiResult<Json<IntegrationResponse>> {
    let existing = repos::get_integration(&state.db, &auth.workspace_id, &id).await?;
    require_owner_for_stdio(&auth, &existing.kind)?;

    let old_cfg: Value = serde_json::from_str(&existing.config_json).unwrap_or_else(|_| json!({}));
    let url_changed = req
        .config
        .as_ref()
        .map(|new_cfg| config_url_changed(&old_cfg, new_cfg))
        .unwrap_or(false);

    let cfg_str = req
        .config
        .as_ref()
        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string()));

    // ADR-004 security guardrail: changing an integration's URL/origin clears previously saved
    // secrets unless new secrets are explicitly supplied in the same request.
    let encrypted_update: Option<Option<Vec<u8>>> = if let Some(new_sec) = &req.secrets {
        if new_sec.is_null() || new_sec == &json!({}) {
            Some(None)
        } else {
            Some(Some(state.cipher.encrypt_json(new_sec)?))
        }
    } else if url_changed {
        Some(None)
    } else {
        None
    };

    let blob_ref: Option<Option<&[u8]>> = encrypted_update.as_ref().map(|o| o.as_deref());

    let updated = repos::update_integration(
        &state.db,
        &auth.workspace_id,
        &id,
        req.name.as_deref(),
        cfg_str.as_deref(),
        blob_ref,
        req.enabled,
    )
    .await?;

    Ok(Json(IntegrationResponse::from(updated)))
}

#[utoipa::path(
    delete,
    path = "/api/integrations/{id}",
    tag = "integrations",
    params(("id" = String, Path, description = "Integration ID")),
    responses((status = 204), (status = 403), (status = 404))
)]
pub async fn delete_integration(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let existing = repos::get_integration(&state.db, &auth.workspace_id, &id).await?;
    require_owner_for_stdio(&auth, &existing.kind)?;
    repos::delete_integration(&state.db, &auth.workspace_id, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/integrations/{id}/test",
    tag = "integrations",
    params(("id" = String, Path, description = "Integration ID")),
    responses((status = 200, body = IntegrationTestResult), (status = 403))
)]
pub async fn test_integration(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<Json<IntegrationTestResult>> {
    let row = repos::get_integration(&state.db, &auth.workspace_id, &id).await?;
    require_owner_for_stdio(&auth, &row.kind)?;

    let cfg: Value = serde_json::from_str(&row.config_json).unwrap_or_else(|_| json!({}));
    let secrets = decrypt_secrets_or_empty(&state, &row)?;
    let provider = state.integrations.provider_for(&row.kind)?;
    let result = provider.test_connection(&cfg, &secrets).await?;
    Ok(Json(result))
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}/integrations",
    tag = "integrations",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 200, body = [IntegrationResponse]))
)]
pub async fn list_bot_integrations(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
) -> ApiResult<Json<Vec<IntegrationResponse>>> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    let rows = repos::list_bot_integrations(&state.db, &auth.workspace_id, &bot_id).await?;
    Ok(Json(
        rows.into_iter().map(IntegrationResponse::from).collect(),
    ))
}

#[utoipa::path(
    put,
    path = "/api/bots/{id}/integrations",
    tag = "integrations",
    params(("id" = String, Path, description = "Bot ID")),
    request_body = SetBotIntegrationsRequest,
    responses((status = 200, body = [IntegrationResponse]))
)]
pub async fn set_bot_integrations(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Json(req): Json<SetBotIntegrationsRequest>,
) -> ApiResult<Json<Vec<IntegrationResponse>>> {
    let rows =
        repos::set_bot_integrations(&state.db, &auth.workspace_id, &bot_id, &req.integration_ids)
            .await?;
    Ok(Json(
        rows.into_iter().map(IntegrationResponse::from).collect(),
    ))
}

// ---------- Event Subscriptions ----------

#[utoipa::path(
    get,
    path = "/api/integrations/{id}/subscriptions",
    tag = "integrations",
    params(("id" = String, Path, description = "Integration ID")),
    responses((status = 200, body = [RoutineEventSubscriptionRow]))
)]
pub async fn list_integration_subscriptions(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(integration_id): Path<String>,
) -> ApiResult<Json<Vec<RoutineEventSubscriptionRow>>> {
    let _ = repos::get_integration(&state.db, &auth.workspace_id, &integration_id).await?;
    let subs =
        repos::list_integration_subscriptions(&state.db, &auth.workspace_id, &integration_id)
            .await?;
    Ok(Json(subs))
}

#[utoipa::path(
    post,
    path = "/api/integrations/{id}/subscriptions",
    tag = "integrations",
    params(("id" = String, Path, description = "Integration ID")),
    request_body = CreateSubscriptionRequest,
    responses((status = 201, body = RoutineEventSubscriptionRow))
)]
pub async fn create_integration_subscription(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(integration_id): Path<String>,
    Json(req): Json<CreateSubscriptionRequest>,
) -> ApiResult<(StatusCode, Json<RoutineEventSubscriptionRow>)> {
    if req.event_type.trim().is_empty() {
        return Err(ApiError::bad_request("event_type is required"));
    }
    let filter_str = serde_json::to_string(&req.filter).unwrap_or_else(|_| "{}".to_string());
    let sub = repos::create_event_subscription(
        &state.db,
        &auth.workspace_id,
        &integration_id,
        &req.routine_id,
        req.event_type.trim(),
        &filter_str,
        req.enabled.unwrap_or(true),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(sub)))
}

#[utoipa::path(
    delete,
    path = "/api/integrations/{id}/subscriptions/{sub_id}",
    tag = "integrations",
    params(
        ("id" = String, Path, description = "Integration ID"),
        ("sub_id" = String, Path, description = "Subscription ID")
    ),
    responses((status = 204), (status = 404))
)]
pub async fn delete_integration_subscription(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path((integration_id, sub_id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let _ = repos::get_integration(&state.db, &auth.workspace_id, &integration_id).await?;
    repos::delete_event_subscription(&state.db, &auth.workspace_id, &sub_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- Built-in Connector Streamable-HTTP MCP Endpoint (/mcp/integrations/{id}) ----------

pub async fn handle_integration_mcp(
    State(state): State<Arc<AppState>>,
    Path(integration_id): Path<String>,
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

    // Verify the integration is attached to this bot in this workspace
    let attached = repos::list_bot_integrations(&state.db, &claims.workspace_id, &claims.bot_id)
        .await
        .unwrap_or_default();
    let Some(integration) = attached.into_iter().find(|i| i.id == integration_id) else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32003, "message": "integration not attached to this bot" }
            })),
        )
            .into_response();
    };

    let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("");

    match method {
        "initialize" => {
            let sid = format!("kbint_sess_{}", new_id());
            let mut resp = Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": format!("kbots-{}-mcp", integration.kind),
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
            let tools = match integration.kind.as_str() {
                "slack" => slack_tool_definitions(),
                "github" => github_tool_definitions(),
                _ => vec![],
            };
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
            let cfg: Value =
                serde_json::from_str(&integration.config_json).unwrap_or_else(|_| json!({}));
            let secrets = match decrypt_secrets_or_empty(&state, &integration) {
                Ok(s) => s,
                Err(e) => {
                    return Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": e.message }]
                        }
                    }))
                    .into_response();
                }
            };
            let started = Instant::now();
            let res = match integration.kind.as_str() {
                "slack" => execute_slack_tool(&cfg, &secrets, tool, &args).await,
                "github" => execute_github_tool(&cfg, &secrets, tool, &args).await,
                other => Err(kbots_core::CoreError::InvalidInput(format!(
                    "integration kind '{other}' does not expose built-in connector tools"
                ))),
            };
            let duration_ms = started.elapsed().as_millis() as u64;
            match res {
                Ok(text) => {
                    tracing::info!(
                        target: "kbots_server::integrations",
                        workspace_id = %integration.workspace_id,
                        integration_id = %integration.id,
                        kind = %integration.kind,
                        tool_name = %tool,
                        duration_ms,
                        "integration MCP tool call succeeded"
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
                Err(e) => {
                    tracing::warn!(
                        target: "kbots_server::integrations",
                        workspace_id = %integration.workspace_id,
                        integration_id = %integration.id,
                        kind = %integration.kind,
                        tool_name = %tool,
                        duration_ms,
                        error = %e,
                        "integration MCP tool call failed"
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

// ---------- Inbound Integration Webhooks (Slack & GitHub) ----------

pub async fn inbound_slack_webhook(
    State(state): State<Arc<AppState>>,
    Path(integration_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    handle_inbound_integration_webhook(state, "slack", integration_id, headers, body).await
}

pub async fn inbound_github_webhook(
    State(state): State<Arc<AppState>>,
    Path(integration_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    handle_inbound_integration_webhook(state, "github", integration_id, headers, body).await
}

async fn handle_inbound_integration_webhook(
    state: Arc<AppState>,
    expected_kind: &str,
    integration_id: String,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    let integration = repos::get_integration_by_id_unchecked(&state.db, &integration_id)
        .await
        .map_err(|_| ApiError::not_found("integration not found"))?;
    if integration.kind != expected_kind {
        return Err(ApiError::bad_request(format!(
            "integration '{integration_id}' is '{}', expected '{expected_kind}'",
            integration.kind
        )));
    }
    if integration.enabled == 0 {
        return Ok((
            StatusCode::OK,
            Json(json!({ "ok": true, "ignored": "disabled" })),
        )
            .into_response());
    }

    let cfg: Value = serde_json::from_str(&integration.config_json).unwrap_or_else(|_| json!({}));
    let secrets = decrypt_secrets_or_empty(&state, &integration)?;
    let provider = state.integrations.provider_for(&integration.kind)?;

    let mut hdr_map = BTreeMap::new();
    for (k, v) in &headers {
        if let Ok(vs) = v.to_str() {
            hdr_map.insert(k.as_str().to_ascii_lowercase(), vs.to_string());
        }
    }

    let outcome = provider
        .verify_and_parse_webhook(
            &cfg,
            &secrets,
            &InboundWebhookRequest {
                integration_id: integration.id.clone(),
                headers: hdr_map.clone(),
                body: body.to_vec(),
            },
        )
        .await?;

    match outcome {
        InboundWebhookOutcome::ChallengeResponse(val) => {
            Ok((StatusCode::OK, Json(val)).into_response())
        }
        InboundWebhookOutcome::Ignored { reason } => Ok((
            StatusCode::OK,
            Json(json!({ "ok": true, "ignored": reason })),
        )
            .into_response()),
        InboundWebhookOutcome::Event(ev) => {
            let subs = repos::list_integration_subscriptions(
                &state.db,
                &integration.workspace_id,
                &integration.id,
            )
            .await?;

            let mut matched = Vec::new();
            for sub in subs {
                if sub.enabled == 0 {
                    continue;
                }
                if subscription_matches_event(
                    &sub.event_type,
                    &sub.filter_json,
                    &ev.event_type,
                    &ev.filter_context,
                ) && let Ok(routine) =
                    repos::get_routine(&state.db, &integration.workspace_id, &sub.routine_id).await
                    && routine.enabled != 0
                {
                    matched.push((sub.id, routine.id, routine.bot_id, routine.target_thread_id));
                }
            }

            let sanitized_hdrs = serde_json::to_string(&sanitize_webhook_headers(&hdr_map))
                .unwrap_or_else(|_| "{}".into());
            let payload_str = serde_json::to_string(&ev.payload).unwrap_or_else(|_| "{}".into());

            // Single SQLite transaction records deduped webhook_event + queued routine_runs BEFORE returning 200 OK
            let (event_id, queued_runs) = repos::record_and_fanout_integration_webhook(
                &state.db,
                &integration.workspace_id,
                &integration.id,
                expected_kind,
                ev.external_delivery_id.as_deref(),
                &sanitized_hdrs,
                &payload_str,
                &matched,
            )
            .await?;

            let queued_count = queued_runs.len();
            if queued_count > 0 && state.auto_dispatch_webhooks {
                let _ = state.scheduler.dispatch_queued_runs().await;
            }

            tracing::info!(
                target: "kbots_server::webhooks",
                workspace_id = %integration.workspace_id,
                integration_id = %integration.id,
                kind = expected_kind,
                event_type = %ev.event_type,
                webhook_event_id = %event_id,
                matched_subscriptions = matched.len(),
                queued_runs = queued_count,
                "inbound integration webhook processed"
            );

            Ok((
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "webhook_event_id": event_id,
                    "queued_runs": queued_count
                })),
            )
                .into_response())
        }
    }
}

// ---------- Local Emulator Info Helper (for M5.4 UI quick-fill in --emulator-mode) ----------

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EmulatorEndpointsResponse {
    pub enabled: bool,
    pub slack_api_url: Option<String>,
    pub slack_ui_url: Option<String>,
    pub slack_token: Option<String>,
    pub slack_signing_secret: Option<String>,
    pub github_api_url: Option<String>,
    pub github_ui_url: Option<String>,
    pub github_token: Option<String>,
    pub github_webhook_secret: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/system/emulators",
    tag = "system",
    responses((status = 200, body = EmulatorEndpointsResponse))
)]
pub async fn system_emulators(
    State(state): State<Arc<AppState>>,
    _auth: AuthContext,
) -> ApiResult<Json<EmulatorEndpointsResponse>> {
    if let Some(info) = state.emulator_cluster_info.read().await.clone() {
        return Ok(Json(EmulatorEndpointsResponse {
            enabled: true,
            slack_api_url: Some(info.slack_api_url),
            slack_ui_url: Some(info.slack_ui_url),
            slack_token: Some(info.slack_token),
            slack_signing_secret: Some(info.slack_signing_secret),
            github_api_url: Some(info.github_api_url),
            github_ui_url: Some(info.github_ui_url),
            github_token: Some(info.github_token),
            github_webhook_secret: Some(info.github_webhook_secret),
        }));
    }
    Ok(Json(EmulatorEndpointsResponse {
        enabled: state.emulator_mode,
        slack_api_url: None,
        slack_ui_url: None,
        slack_token: None,
        slack_signing_secret: None,
        github_api_url: None,
        github_ui_url: None,
        github_token: None,
        github_webhook_secret: None,
    }))
}
