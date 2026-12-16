use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use chrono::Utc;
use kbots_core::generate_random_token;
use kbots_db::repos::CreateRoutineParams;
use kbots_db::{DbPool, RoutineRow, RoutineRunRow, repos};
use kbots_routines::{
    RoutineExecutionOutcome, RoutineExecutor, compute_initial_next_run_at,
    sanitize_webhook_headers, verify_hmac_sha256_header,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::auth::AuthContext;
use crate::chat::TurnCoordinator;
use crate::error::{ApiError, ApiResult};

/// Connects `RoutineScheduler` to `TurnCoordinator` so routine runs execute in the bot's
/// target thread (or a newly created `origin = 'routine'` thread), acquiring the per-bot
/// Computer queue, waking the sandbox, and enforcing `routine.timeout_secs`.
pub struct ServerRoutineExecutor {
    pub db: DbPool,
    pub turns: Arc<TurnCoordinator>,
}

#[async_trait]
impl RoutineExecutor for ServerRoutineExecutor {
    async fn execute_routine_run(
        &self,
        routine: &RoutineRow,
        run: &RoutineRunRow,
    ) -> RoutineExecutionOutcome {
        let started = Instant::now();
        tracing::info!(
            target: "kbots_server::routines",
            workspace_id = %routine.workspace_id,
            routine_id = %routine.id,
            run_id = %run.id,
            bot_id = %routine.bot_id,
            routine_name = %routine.name,
            trigger_type = %routine.trigger_type,
            timeout_secs = routine.timeout_secs,
            "starting routine execution"
        );
        let bot = match repos::get_bot(&self.db, &routine.workspace_id, &routine.bot_id).await {
            Ok(b) => b,
            Err(e) => {
                return RoutineExecutionOutcome {
                    status: "failed".to_string(),
                    thread_id: run.thread_id.clone(),
                    summary: None,
                    error_message: Some(format!("bot lookup failed: {e}")),
                };
            }
        };

        let thread = if let Some(tid) = run
            .thread_id
            .as_deref()
            .or(routine.target_thread_id.as_deref())
        {
            match repos::get_thread(&self.db, &routine.workspace_id, tid).await {
                Ok(t) => t,
                Err(_) => {
                    match repos::create_thread(
                        &self.db,
                        &routine.workspace_id,
                        &routine.bot_id,
                        &format!("Routine: {}", routine.name),
                        "routine",
                        None,
                    )
                    .await
                    {
                        Ok(t) => t,
                        Err(e) => {
                            return RoutineExecutionOutcome {
                                status: "failed".to_string(),
                                thread_id: None,
                                summary: None,
                                error_message: Some(format!("create thread failed: {e}")),
                            };
                        }
                    }
                }
            }
        } else {
            let origin = if run.webhook_event_id.is_some()
                || routine.trigger_type == "webhook"
                || routine.trigger_type == "event"
            {
                "webhook"
            } else {
                "routine"
            };
            match repos::create_thread(
                &self.db,
                &routine.workspace_id,
                &routine.bot_id,
                &format!("Routine: {}", routine.name),
                origin,
                None,
            )
            .await
            {
                Ok(t) => t,
                Err(e) => {
                    return RoutineExecutionOutcome {
                        status: "failed".to_string(),
                        thread_id: None,
                        summary: None,
                        error_message: Some(format!("create thread failed: {e}")),
                    };
                }
            }
        };

        let effective_prompt = match &run.trigger_payload_json {
            Some(payload) if !payload.trim().is_empty() && payload != "{}" => {
                format!("{}\n\n[Trigger Payload]\n{}", routine.prompt, payload)
            }
            _ => routine.prompt.clone(),
        };

        let timeout = Duration::from_secs(routine.timeout_secs.max(1) as u64);
        let outcome = match self
            .turns
            .start_chat_turn(
                &routine.workspace_id,
                &thread,
                &bot,
                None,
                &effective_prompt,
                timeout,
            )
            .await
        {
            Ok((_u, _a, join)) => match join.await {
                Ok(Ok(msg)) => match msg.status.as_str() {
                    "completed" => RoutineExecutionOutcome {
                        status: "succeeded".to_string(),
                        thread_id: Some(thread.id),
                        summary: Some(msg.content.chars().take(500).collect()),
                        error_message: None,
                    },
                    _ => {
                        let is_timeout = msg
                            .error_message
                            .as_deref()
                            .map(|s| s.contains("timed out"))
                            .unwrap_or(false);
                        RoutineExecutionOutcome {
                            status: if is_timeout {
                                "timed_out".to_string()
                            } else {
                                "failed".to_string()
                            },
                            thread_id: Some(thread.id),
                            summary: None,
                            error_message: msg.error_message,
                        }
                    }
                },
                Ok(Err(e)) => RoutineExecutionOutcome {
                    status: "failed".to_string(),
                    thread_id: Some(thread.id),
                    summary: None,
                    error_message: Some(e.to_string()),
                },
                Err(e) => RoutineExecutionOutcome {
                    status: "failed".to_string(),
                    thread_id: Some(thread.id),
                    summary: None,
                    error_message: Some(format!("join error: {e}")),
                },
            },
            Err(e) => RoutineExecutionOutcome {
                status: "failed".to_string(),
                thread_id: Some(thread.id),
                summary: None,
                error_message: Some(e.to_string()),
            },
        };

        let duration_ms = started.elapsed().as_millis() as u64;
        if outcome.status == "succeeded" {
            tracing::info!(
                target: "kbots_server::routines",
                workspace_id = %routine.workspace_id,
                routine_id = %routine.id,
                run_id = %run.id,
                bot_id = %routine.bot_id,
                thread_id = ?outcome.thread_id,
                status = %outcome.status,
                duration_ms,
                "routine execution completed"
            );
        } else {
            tracing::warn!(
                target: "kbots_server::routines",
                workspace_id = %routine.workspace_id,
                routine_id = %routine.id,
                run_id = %run.id,
                bot_id = %routine.bot_id,
                thread_id = ?outcome.thread_id,
                status = %outcome.status,
                duration_ms,
                error = ?outcome.error_message,
                "routine execution did not succeed"
            );
        }

        outcome
    }
}

// ---------- DTOs & REST Handlers ----------

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RoutineResponse {
    pub id: String,
    pub workspace_id: String,
    pub bot_id: String,
    pub name: String,
    pub prompt: String,
    pub trigger_type: String,
    pub cron_expr: Option<String>,
    pub timezone: String,
    pub run_at: Option<String>,
    pub has_webhook_secret: bool,
    pub target_thread_id: Option<String>,
    pub enabled: bool,
    pub timeout_secs: i64,
    pub next_run_at: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

impl From<RoutineRow> for RoutineResponse {
    fn from(r: RoutineRow) -> Self {
        Self {
            id: r.id,
            workspace_id: r.workspace_id,
            bot_id: r.bot_id,
            name: r.name,
            prompt: r.prompt,
            trigger_type: r.trigger_type,
            cron_expr: r.cron_expr,
            timezone: r.timezone,
            run_at: r.run_at,
            has_webhook_secret: r.encrypted_webhook_secret_blob.is_some(),
            target_thread_id: r.target_thread_id,
            enabled: r.enabled != 0,
            timeout_secs: r.timeout_secs,
            next_run_at: r.next_run_at,
            created_by: r.created_by,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateRoutineRequest {
    pub name: String,
    pub prompt: String,
    pub trigger_type: String, // cron | once | webhook | event
    pub cron_expr: Option<String>,
    pub timezone: Option<String>,
    pub run_at: Option<String>,
    pub target_thread_id: Option<String>,
    pub enabled: Option<bool>,
    pub timeout_secs: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CreateRoutineResponse {
    pub routine: RoutineResponse,
    /// Displayed once when creating a `webhook` routine.
    pub webhook_secret: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateRoutineRequest {
    pub name: Option<String>,
    pub prompt: Option<String>,
    pub cron_expr: Option<Option<String>>,
    pub timezone: Option<String>,
    pub run_at: Option<Option<String>>,
    pub target_thread_id: Option<Option<String>>,
    pub enabled: Option<bool>,
    pub timeout_secs: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RotateSecretResponse {
    pub webhook_secret: String,
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}/routines",
    tag = "routines",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 200, body = [RoutineResponse]))
)]
pub async fn list_bot_routines(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
) -> ApiResult<Json<Vec<RoutineResponse>>> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    let rows = repos::list_bot_routines(&state.db, &auth.workspace_id, &bot_id).await?;
    Ok(Json(rows.into_iter().map(RoutineResponse::from).collect()))
}

async fn require_owner_if_env_manager_bot(
    state: &AppState,
    auth: &AuthContext,
    bot_id: &str,
) -> ApiResult<()> {
    let bot = repos::get_bot(&state.db, &auth.workspace_id, bot_id).await?;
    if bot.manages_environment != 0 && !auth.is_owner() {
        return Err(ApiError::forbidden(
            "only workspace owners can manage routines on environment-managing bots",
        ));
    }
    Ok(())
}

#[utoipa::path(
    post,
    path = "/api/bots/{id}/routines",
    tag = "routines",
    params(("id" = String, Path, description = "Bot ID")),
    request_body = CreateRoutineRequest,
    responses((status = 201, body = CreateRoutineResponse))
)]
pub async fn create_bot_routine(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Json(req): Json<CreateRoutineRequest>,
) -> ApiResult<(StatusCode, Json<CreateRoutineResponse>)> {
    require_owner_if_env_manager_bot(&state, &auth, &bot_id).await?;
    if req.name.trim().is_empty() || req.prompt.trim().is_empty() {
        return Err(ApiError::bad_request("name and prompt are required"));
    }
    let tz = req.timezone.as_deref().unwrap_or("UTC");
    let enabled = req.enabled.unwrap_or(true);
    let next_run_at = compute_initial_next_run_at(
        &req.trigger_type,
        req.cron_expr.as_deref(),
        tz,
        req.run_at.as_deref(),
        enabled,
        Utc::now(),
    )?;

    let (plaintext_secret, encrypted_blob) = if req.trigger_type == "webhook" {
        let sec = generate_random_token("whsec_", 24);
        let blob = state.cipher.encrypt_str(&sec)?;
        (Some(sec), Some(blob))
    } else {
        (None, None)
    };

    let row = repos::create_routine(
        &state.db,
        CreateRoutineParams {
            workspace_id: &auth.workspace_id,
            bot_id: &bot_id,
            name: req.name.trim(),
            prompt: &req.prompt,
            trigger_type: &req.trigger_type,
            cron_expr: req.cron_expr.as_deref(),
            timezone: tz,
            run_at: req.run_at.as_deref(),
            encrypted_webhook_secret_blob: encrypted_blob.as_deref(),
            target_thread_id: req.target_thread_id.as_deref(),
            enabled,
            timeout_secs: req.timeout_secs.unwrap_or(300).clamp(5, 3600),
            next_run_at: next_run_at.as_deref(),
            created_by: "user",
        },
    )
    .await?;

    state.scheduler.notify_change();

    Ok((
        StatusCode::CREATED,
        Json(CreateRoutineResponse {
            routine: RoutineResponse::from(row),
            webhook_secret: plaintext_secret,
        }),
    ))
}

#[utoipa::path(
    get,
    path = "/api/routines/{id}",
    tag = "routines",
    params(("id" = String, Path, description = "Routine ID")),
    responses((status = 200, body = RoutineResponse), (status = 404))
)]
pub async fn get_routine(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<Json<RoutineResponse>> {
    let row = repos::get_routine(&state.db, &auth.workspace_id, &id).await?;
    Ok(Json(RoutineResponse::from(row)))
}

#[utoipa::path(
    patch,
    path = "/api/routines/{id}",
    tag = "routines",
    params(("id" = String, Path, description = "Routine ID")),
    request_body = UpdateRoutineRequest,
    responses((status = 200, body = RoutineResponse), (status = 404))
)]
pub async fn update_routine(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    Json(req): Json<UpdateRoutineRequest>,
) -> ApiResult<Json<RoutineResponse>> {
    let existing = repos::get_routine(&state.db, &auth.workspace_id, &id).await?;
    require_owner_if_env_manager_bot(&state, &auth, &existing.bot_id).await?;
    let eff_cron = req
        .cron_expr
        .as_ref()
        .map(|o| o.as_deref())
        .unwrap_or(existing.cron_expr.as_deref());
    let eff_tz = req.timezone.as_deref().unwrap_or(&existing.timezone);
    let eff_run_at = req
        .run_at
        .as_ref()
        .map(|o| o.as_deref())
        .unwrap_or(existing.run_at.as_deref());
    let eff_enabled = req.enabled.unwrap_or(existing.enabled != 0);

    let next_run_at = compute_initial_next_run_at(
        &existing.trigger_type,
        eff_cron,
        eff_tz,
        eff_run_at,
        eff_enabled,
        Utc::now(),
    )?;

    let cron_opt = req.cron_expr.as_ref().map(|o| o.as_deref());
    let run_at_opt = req.run_at.as_ref().map(|o| o.as_deref());
    let target_thread_opt = req.target_thread_id.as_ref().map(|o| o.as_deref());

    let row = repos::update_routine(
        &state.db,
        &auth.workspace_id,
        &id,
        req.name.as_deref(),
        req.prompt.as_deref(),
        cron_opt,
        req.timezone.as_deref(),
        run_at_opt,
        target_thread_opt,
        req.enabled,
        req.timeout_secs.map(|t| t.clamp(5, 3600)),
        Some(next_run_at.as_deref()),
    )
    .await?;

    state.scheduler.notify_change();
    Ok(Json(RoutineResponse::from(row)))
}

#[utoipa::path(
    delete,
    path = "/api/routines/{id}",
    tag = "routines",
    params(("id" = String, Path, description = "Routine ID")),
    responses((status = 204), (status = 404))
)]
pub async fn delete_routine(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let existing = repos::get_routine(&state.db, &auth.workspace_id, &id).await?;
    require_owner_if_env_manager_bot(&state, &auth, &existing.bot_id).await?;
    repos::delete_routine(&state.db, &auth.workspace_id, &id).await?;
    state.scheduler.notify_change();
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/routines/{id}/run",
    tag = "routines",
    params(("id" = String, Path, description = "Routine ID")),
    responses((status = 202, body = RoutineRunRow))
)]
pub async fn trigger_routine_now(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<RoutineRunRow>)> {
    let routine = repos::get_routine(&state.db, &auth.workspace_id, &id).await?;
    require_owner_if_env_manager_bot(&state, &auth, &routine.bot_id).await?;
    let run = repos::insert_queued_routine_run(
        &state.db,
        &auth.workspace_id,
        &routine.id,
        &routine.bot_id,
        routine.target_thread_id.as_deref(),
        None,
    )
    .await?;
    let _ = state.scheduler.dispatch_queued_runs().await;
    Ok((StatusCode::ACCEPTED, Json(run)))
}

#[utoipa::path(
    get,
    path = "/api/routines/{id}/runs",
    tag = "routines",
    params(("id" = String, Path, description = "Routine ID")),
    responses((status = 200, body = [RoutineRunRow]))
)]
pub async fn list_routine_runs(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<RoutineRunRow>>> {
    let _ = repos::get_routine(&state.db, &auth.workspace_id, &id).await?;
    let runs = repos::list_routine_runs(&state.db, &auth.workspace_id, &id).await?;
    Ok(Json(runs))
}

#[utoipa::path(
    post,
    path = "/api/routines/{id}/rotate-secret",
    tag = "routines",
    params(("id" = String, Path, description = "Routine ID")),
    responses((status = 200, body = RotateSecretResponse))
)]
pub async fn rotate_routine_secret(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<Json<RotateSecretResponse>> {
    let _ = repos::get_routine(&state.db, &auth.workspace_id, &id).await?;
    let secret = generate_random_token("whsec_", 24);
    let blob = state.cipher.encrypt_str(&secret)?;
    repos::update_routine_webhook_secret(&state.db, &auth.workspace_id, &id, &blob).await?;
    Ok(Json(RotateSecretResponse {
        webhook_secret: secret,
    }))
}

#[utoipa::path(
    post,
    path = "/api/webhooks/routines/{id}",
    tag = "webhooks",
    params(("id" = String, Path, description = "Routine ID")),
    request_body(content = String, content_type = "application/json"),
    responses((status = 200, body = RoutineRunRow), (status = 401))
)]
pub async fn inbound_routine_webhook(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<RoutineRunRow>> {
    let routine = repos::get_routine_by_id_unchecked(&state.db, &id)
        .await
        .map_err(|_| ApiError::not_found("routine not found"))?;

    let Some(blob) = &routine.encrypted_webhook_secret_blob else {
        return Err(ApiError::unauthorized(
            "routine has no webhook secret configured",
        ));
    };
    let secret = state.cipher.decrypt_str(blob)?;

    let sig = headers
        .get("x-kbots-signature-256")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::unauthorized("missing X-Kbots-Signature-256 header"))?;

    if !verify_hmac_sha256_header(&secret, &body, sig) {
        tracing::warn!(
            target: "kbots_server::webhooks",
            workspace_id = %routine.workspace_id,
            routine_id = %routine.id,
            "rejected routine webhook with invalid HMAC-SHA256 signature"
        );
        return Err(ApiError::unauthorized("invalid webhook HMAC signature"));
    }

    let mut hdr_map = BTreeMap::new();
    for (k, v) in &headers {
        if let Ok(vs) = v.to_str() {
            hdr_map.insert(k.as_str().to_string(), vs.to_string());
        }
    }
    let sanitized = sanitize_webhook_headers(&hdr_map);
    let sanitized_json = serde_json::to_string(&sanitized).unwrap_or_else(|_| "{}".to_string());
    let payload_str = String::from_utf8_lossy(&body).to_string();

    let _ = repos::record_webhook_event(
        &state.db,
        &routine.workspace_id,
        None,
        "routine",
        &routine.id,
        None,
        &sanitized_json,
        &payload_str,
        "queued",
    )
    .await?;

    let run = repos::insert_queued_routine_run(
        &state.db,
        &routine.workspace_id,
        &routine.id,
        &routine.bot_id,
        routine.target_thread_id.as_deref(),
        Some(&payload_str),
    )
    .await?;

    let _ = state.scheduler.dispatch_queued_runs().await;
    tracing::info!(
        target: "kbots_server::webhooks",
        workspace_id = %routine.workspace_id,
        routine_id = %routine.id,
        bot_id = %routine.bot_id,
        run_id = %run.id,
        payload_bytes = body.len(),
        "inbound routine webhook accepted and queued"
    );
    Ok(Json(run))
}
