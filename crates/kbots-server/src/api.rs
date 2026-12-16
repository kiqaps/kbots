use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, HeaderName, HeaderValue};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::stream::Stream;
use kbots_core::{HarnessAvailability, ProbeHarnessRequest, SandboxKind, SandboxState};
use kbots_db::repos::{CreateBotParams, UpdateBotParams};
use kbots_db::{BotRow, MessageRow, NotificationRow, ThreadRow, repos};
use kbots_memory::{
    ForgetResult, NoteResult, OptMemConfig, OptMemConfigUpdate, RecallResult, WakeView, ZoomResult,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};

// ---------- Bots ----------

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BotResponse {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub system_prompt: String,
    pub harness_type: String,
    pub harness_model: Option<String>,
    pub harness_config: serde_json::Value,
    pub sandbox_provider: String,
    pub sandbox_config: serde_json::Value,
    pub manages_environment: bool,
    pub status: String,
    pub sandbox_state: String,
    pub created_at: String,
    pub updated_at: String,
}

pub(crate) async fn to_bot_response(state: &AppState, bot: BotRow) -> BotResponse {
    let sb_state = if !state.sandboxes.is_kind_enabled(&bot.sandbox_provider) {
        SandboxState::Disabled.as_str().to_string()
    } else {
        repos::get_sandbox_by_bot(&state.db, &bot.workspace_id, &bot.id)
            .await
            .ok()
            .flatten()
            .filter(|s| s.provider_type == bot.sandbox_provider)
            .map(|s| s.state)
            .unwrap_or_else(|| SandboxState::Stopped.as_str().to_string())
    };
    BotResponse {
        id: bot.id,
        workspace_id: bot.workspace_id,
        name: bot.name,
        slug: bot.slug,
        description: bot.description,
        system_prompt: bot.system_prompt,
        harness_type: bot.harness_type,
        harness_model: bot.harness_model,
        harness_config: serde_json::from_str(&bot.harness_config_json)
            .unwrap_or_else(|_| serde_json::json!({})),
        sandbox_provider: bot.sandbox_provider,
        sandbox_config: serde_json::from_str(&bot.sandbox_config_json)
            .unwrap_or_else(|_| serde_json::json!({})),
        manages_environment: bot.manages_environment != 0,
        status: bot.status,
        sandbox_state: sb_state,
        created_at: bot.created_at,
        updated_at: bot.updated_at,
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateBotRequest {
    pub name: String,
    pub slug: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub system_prompt: String,
    pub harness_type: Option<String>,
    pub harness_model: Option<String>,
    pub harness_config: Option<serde_json::Value>,
    pub sandbox_provider: Option<String>,
    pub sandbox_config: Option<serde_json::Value>,
    #[serde(default)]
    pub manages_environment: bool,
}

fn deserialize_nullable_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateBotRequest {
    pub name: Option<String>,
    pub slug: Option<String>,
    pub description: Option<String>,
    pub system_prompt: Option<String>,
    pub harness_type: Option<String>,
    #[serde(default, deserialize_with = "deserialize_nullable_option")]
    pub harness_model: Option<Option<String>>,
    pub harness_config: Option<serde_json::Value>,
    pub sandbox_provider: Option<String>,
    pub sandbox_config: Option<serde_json::Value>,
    pub manages_environment: Option<bool>,
    pub status: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/bots",
    tag = "bots",
    responses((status = 200, body = [BotResponse]))
)]
pub async fn list_bots(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<BotResponse>>> {
    let bots = repos::list_bots(&state.db, &auth.workspace_id).await?;
    let mut out = Vec::with_capacity(bots.len());
    for b in bots {
        out.push(to_bot_response(&state, b).await);
    }
    Ok(Json(out))
}

fn validate_sandbox_config(cfg: &serde_json::Value) -> ApiResult<()> {
    let Some(obj) = cfg.as_object() else {
        return Err(ApiError::bad_request(
            "sandbox_config must be a JSON object",
        ));
    };
    if let Some(idle_val) = obj.get("idle_timeout_secs")
        && !idle_val.is_null()
        && idle_val.as_u64().is_none()
    {
        return Err(ApiError::bad_request(
            "sandbox_config.idle_timeout_secs must be a non-negative integer (seconds, or 0 to disable auto-shutdown)",
        ));
    }
    Ok(())
}

#[utoipa::path(
    post,
    path = "/api/bots",
    tag = "bots",
    request_body = CreateBotRequest,
    responses((status = 201, body = BotResponse))
)]
pub async fn create_bot(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Json(req): Json<CreateBotRequest>,
) -> ApiResult<(StatusCode, Json<BotResponse>)> {
    if req.name.trim().is_empty() {
        return Err(ApiError::bad_request("bot name is required"));
    }
    if req.manages_environment && !auth.is_owner() {
        return Err(ApiError::forbidden(
            "only workspace owners can create environment-managing bots",
        ));
    }
    let default_harness = if state.emulator_mode {
        "emulator"
    } else {
        "rig"
    };
    if let Some(ref ht) = req.harness_type
        && !matches!(ht.as_str(), "rig" | "emulator")
    {
        return Err(ApiError::bad_request(
            "invalid harness_type: expected 'rig' or 'emulator'",
        ));
    }
    let effective_harness = req.harness_type.as_deref().unwrap_or(default_harness);
    let harness_model = req
        .harness_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if effective_harness != "emulator" && harness_model.is_none() {
        return Err(ApiError::bad_request("harness_model is required"));
    }
    let default_sandbox = if state.emulator_mode {
        "emulator_cua"
    } else {
        "none"
    };
    if let Some(ref sp) = req.sandbox_provider
        && SandboxKind::parse(sp).is_none()
    {
        return Err(ApiError::bad_request(
            "invalid sandbox_provider: expected 'none', 'docker_cua', or 'emulator_cua'",
        ));
    }
    if let Some(ref sc) = req.sandbox_config {
        validate_sandbox_config(sc)?;
    }
    if let Some(ref hc) = req.harness_config
        && !hc.is_object()
    {
        return Err(ApiError::bad_request(
            "harness_config must be a JSON object",
        ));
    }
    let harness_cfg_str =
        serde_json::to_string(&req.harness_config.unwrap_or_else(|| serde_json::json!({})))
            .unwrap_or_else(|_| "{}".to_string());
    let sandbox_cfg_str =
        serde_json::to_string(&req.sandbox_config.unwrap_or_else(|| serde_json::json!({})))
            .unwrap_or_else(|_| "{}".to_string());

    let bot = repos::create_bot_with_slug(
        &state.db,
        CreateBotParams {
            workspace_id: &auth.workspace_id,
            name: req.name.trim(),
            description: &req.description,
            system_prompt: &req.system_prompt,
            harness_type: effective_harness,
            harness_model,
            harness_config_json: &harness_cfg_str,
            sandbox_provider: req.sandbox_provider.as_deref().unwrap_or(default_sandbox),
            sandbox_config_json: &sandbox_cfg_str,
            manages_environment: req.manages_environment,
        },
        req.slug.as_deref(),
    )
    .await?;

    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let bot_id = bot.id.clone();
    tokio::task::spawn_blocking(move || workspaces.ensure_bot_workspace(&ws_id, &bot_id))
        .await
        .map_err(|e| ApiError::internal(format!("workspace init task failed: {e}")))??;

    Ok((
        StatusCode::CREATED,
        Json(to_bot_response(&state, bot).await),
    ))
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}",
    tag = "bots",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 200, body = BotResponse), (status = 404))
)]
pub async fn get_bot(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<Json<BotResponse>> {
    let bot = repos::get_bot(&state.db, &auth.workspace_id, &id).await?;
    Ok(Json(to_bot_response(&state, bot).await))
}

#[utoipa::path(
    patch,
    path = "/api/bots/{id}",
    tag = "bots",
    params(("id" = String, Path, description = "Bot ID")),
    request_body = UpdateBotRequest,
    responses((status = 200, body = BotResponse), (status = 404))
)]
pub async fn update_bot(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    Json(req): Json<UpdateBotRequest>,
) -> ApiResult<Json<BotResponse>> {
    let existing = repos::get_bot(&state.db, &auth.workspace_id, &id).await?;
    if (existing.manages_environment != 0 || req.manages_environment.is_some()) && !auth.is_owner()
    {
        return Err(ApiError::forbidden(
            "only workspace owners can modify environment-managing bots or change environment management permissions",
        ));
    }
    if let Some(ref hc) = req.harness_config
        && !hc.is_object()
    {
        return Err(ApiError::bad_request(
            "harness_config must be a JSON object",
        ));
    }
    if let Some(ref sc) = req.sandbox_config {
        validate_sandbox_config(sc)?;
    }
    if let Some(ref ht) = req.harness_type
        && !matches!(ht.as_str(), "rig" | "emulator")
    {
        return Err(ApiError::bad_request(
            "invalid harness_type: expected 'rig' or 'emulator'",
        ));
    }
    if let Some(ref sp) = req.sandbox_provider
        && SandboxKind::parse(sp).is_none()
    {
        return Err(ApiError::bad_request(
            "invalid sandbox_provider: expected 'none', 'docker_cua', or 'emulator_cua'",
        ));
    }
    let cleaned_harness_model = req
        .harness_model
        .map(|opt| opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
    if cleaned_harness_model.is_some() || req.harness_type.is_some() {
        let effective_harness = req
            .harness_type
            .as_deref()
            .unwrap_or(&existing.harness_type);
        let effective_model = match &cleaned_harness_model {
            Some(opt) => opt.as_deref(),
            None => existing
                .harness_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        };
        if effective_harness != "emulator" && effective_model.is_none() {
            return Err(ApiError::bad_request("harness_model is required"));
        }
    }
    let disabling_sandbox = req.sandbox_provider.as_deref() == Some(SandboxKind::None.as_str());
    let bot = repos::update_bot(
        &state.db,
        &auth.workspace_id,
        &id,
        UpdateBotParams {
            name: req.name,
            slug: req.slug,
            description: req.description,
            system_prompt: req.system_prompt,
            harness_type: req.harness_type,
            harness_model: cleaned_harness_model,
            harness_config_json: req
                .harness_config
                .map(|v| serde_json::to_string(&v).unwrap_or_else(|_| "{}".to_string())),
            sandbox_provider: req.sandbox_provider,
            sandbox_config_json: req
                .sandbox_config
                .map(|v| serde_json::to_string(&v).unwrap_or_else(|_| "{}".to_string())),
            manages_environment: req.manages_environment,
            status: req.status,
        },
    )
    .await?;
    if disabling_sandbox {
        let _ = state
            .sandboxes
            .stop_bot_sandbox(&auth.workspace_id, &id)
            .await;
    }
    Ok(Json(to_bot_response(&state, bot).await))
}

#[utoipa::path(
    delete,
    path = "/api/bots/{id}",
    tag = "bots",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 204), (status = 404))
)]
pub async fn delete_bot(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let existing = repos::get_bot(&state.db, &auth.workspace_id, &id).await?;
    if existing.manages_environment != 0 && !auth.is_owner() {
        return Err(ApiError::forbidden(
            "only workspace owners can delete environment-managing bots",
        ));
    }
    let thread_ids = repos::list_bot_thread_ids(&state.db, &auth.workspace_id, &id).await?;
    state.turns.cancel_bot_turns(&id).await;
    state.cua_mcp.evict_bot(&id).await;
    let _ = state
        .sandboxes
        .destroy_bot_sandbox(&auth.workspace_id, &id)
        .await;
    repos::delete_bot(&state.db, &auth.workspace_id, &id).await?;
    state.turns.remove_bot_state(&id, &thread_ids).await;
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let bot_id = id.clone();
    let cleanup =
        tokio::task::spawn_blocking(move || workspaces.delete_bot_workspace(&ws_id, &bot_id))
            .await
            .map_err(|e| kbots_core::CoreError::Internal(e.to_string()))
            .and_then(|r| r);
    if let Err(e) = cleanup {
        tracing::warn!(
            workspace_id = %auth.workspace_id,
            bot_id = %id,
            error = %e,
            "failed to delete host bot workspace directory"
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------- Threads & Messages + SSE Chat ----------

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateThreadRequest {
    pub title: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateThreadRequest {
    pub title: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SendMessageRequest {
    pub content: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SendMessageResponse {
    pub user_message: MessageRow,
    pub assistant_message: Option<MessageRow>,
    #[serde(default)]
    pub assistant_messages: Vec<MessageRow>,
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}/threads",
    tag = "threads",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 200, body = [ThreadRow]))
)]
pub async fn list_bot_threads(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
) -> ApiResult<Json<Vec<ThreadRow>>> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    let threads = repos::list_bot_threads(&state.db, &auth.workspace_id, &bot_id).await?;
    Ok(Json(threads))
}

#[utoipa::path(
    post,
    path = "/api/bots/{id}/threads",
    tag = "threads",
    params(("id" = String, Path, description = "Bot ID")),
    request_body = CreateThreadRequest,
    responses((status = 201, body = ThreadRow))
)]
pub async fn create_bot_thread(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Json(req): Json<CreateThreadRequest>,
) -> ApiResult<(StatusCode, Json<ThreadRow>)> {
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("New Thread");
    let thread = repos::create_thread(
        &state.db,
        &auth.workspace_id,
        &bot_id,
        title,
        "chat",
        Some(&auth.user_id),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(thread)))
}

#[utoipa::path(
    get,
    path = "/api/threads/{id}",
    tag = "threads",
    params(("id" = String, Path, description = "Thread ID")),
    responses((status = 200, body = ThreadRow), (status = 404))
)]
pub async fn get_thread(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<Json<ThreadRow>> {
    let thread = repos::get_thread(&state.db, &auth.workspace_id, &id).await?;
    Ok(Json(thread))
}

#[utoipa::path(
    patch,
    path = "/api/threads/{id}",
    tag = "threads",
    params(("id" = String, Path, description = "Thread ID")),
    request_body = UpdateThreadRequest,
    responses((status = 200, body = ThreadRow), (status = 404))
)]
pub async fn update_thread(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    Json(req): Json<UpdateThreadRequest>,
) -> ApiResult<Json<ThreadRow>> {
    let thread =
        repos::update_thread_title(&state.db, &auth.workspace_id, &id, req.title.trim()).await?;
    Ok(Json(thread))
}

#[utoipa::path(
    delete,
    path = "/api/threads/{id}",
    tag = "threads",
    params(("id" = String, Path, description = "Thread ID")),
    responses((status = 204), (status = 404))
)]
pub async fn delete_thread(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let _ = repos::get_thread(&state.db, &auth.workspace_id, &id).await?;
    state.turns.cancel_thread_turn(&id).await;
    repos::delete_thread(&state.db, &auth.workspace_id, &id).await?;
    state.turns.remove_thread_stream(&id).await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/api/threads/{id}/messages",
    tag = "threads",
    params(("id" = String, Path, description = "Thread ID")),
    responses((status = 200, body = [MessageRow]))
)]
pub async fn list_thread_messages(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<MessageRow>>> {
    let _ = repos::get_thread(&state.db, &auth.workspace_id, &id).await?;
    let msgs = repos::list_thread_messages(&state.db, &auth.workspace_id, &id).await?;
    Ok(Json(msgs))
}

fn is_placeholder_thread_title(title: &str) -> bool {
    let trimmed = title.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("new chat")
        || trimmed.eq_ignore_ascii_case("new thread")
        || trimmed.eq_ignore_ascii_case("untitled thread")
}

fn spawn_thread_title_generation(
    state: Arc<AppState>,
    workspace_id: String,
    thread_id: String,
    trigger_message_id: String,
    user_content: String,
) {
    tokio::spawn(async move {
        let ws = match repos::get_workspace(&state.db, &workspace_id).await {
            Ok(w) => w,
            Err(err) => {
                tracing::warn!(
                    target: "kbots_server::chat",
                    workspace_id = %workspace_id,
                    thread_id = %thread_id,
                    error = %err,
                    "skipping thread title generation: failed to load workspace"
                );
                return;
            }
        };

        let (Some(provider_id), Some(model_name)) = (
            ws.thread_title_provider_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            ws.thread_title_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) else {
            return;
        };

        let cipher = Arc::new(state.cipher.clone());
        let generated = match kbots_harness::generate_thread_title(
            &state.db,
            &cipher,
            &state.oauth,
            &workspace_id,
            provider_id,
            model_name,
            &user_content,
            Duration::from_secs(20),
        )
        .await
        {
            Ok(title) => title,
            Err(err) => {
                tracing::warn!(
                    target: "kbots_server::chat",
                    workspace_id = %workspace_id,
                    thread_id = %thread_id,
                    provider_id = %provider_id,
                    model = %model_name,
                    error = %err,
                    "automatic thread title generation failed"
                );
                return;
            }
        };

        // Re-check thread before updating so manual renames or deletions are respected.
        let current = match repos::get_thread(&state.db, &workspace_id, &thread_id).await {
            Ok(t) => t,
            Err(_) => return,
        };
        if !is_placeholder_thread_title(&current.title) {
            return;
        }

        match repos::update_thread_title(&state.db, &workspace_id, &thread_id, &generated).await {
            Ok(_) => {
                let hub = state.turns.get_or_create_stream(&thread_id).await;
                hub.publish(
                    "thread_title_updated",
                    &thread_id,
                    &trigger_message_id,
                    serde_json::json!({ "title": generated }),
                )
                .await;
                tracing::info!(
                    target: "kbots_server::chat",
                    workspace_id = %workspace_id,
                    thread_id = %thread_id,
                    title = %generated,
                    "generated thread title automatically"
                );
            }
            Err(err) => {
                tracing::warn!(
                    target: "kbots_server::chat",
                    workspace_id = %workspace_id,
                    thread_id = %thread_id,
                    error = %err,
                    "failed to persist generated thread title"
                );
            }
        }
    });
}

#[utoipa::path(
    post,
    path = "/api/threads/{id}/messages",
    tag = "threads",
    params(("id" = String, Path, description = "Thread ID")),
    request_body = SendMessageRequest,
    responses(
        (status = 201, body = SendMessageResponse),
        (status = 409, description = "Active turn already in progress for thread")
    )
)]
pub async fn send_thread_message(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    Json(req): Json<SendMessageRequest>,
) -> ApiResult<(StatusCode, Json<SendMessageResponse>)> {
    if req.content.trim().is_empty() {
        return Err(ApiError::bad_request("message content is required"));
    }
    let thread = repos::get_thread(&state.db, &auth.workspace_id, &id).await?;

    let should_generate_title = thread.origin == "chat"
        && is_placeholder_thread_title(&thread.title)
        && repos::count_thread_user_messages(&state.db, &auth.workspace_id, &id).await? == 0;

    let (user_message, assistant_messages) = if let Some(ref team_id) = thread.team_id {
        if !auth.is_owner() {
            let team_bots = repos::list_team_bots(&state.db, &auth.workspace_id, team_id).await?;
            let ws_users = repos::list_workspace_users(&state.db, &auth.workspace_id).await?;
            let resolved = crate::mentions::resolve_team_mentions(
                &req.content,
                &team_bots,
                &ws_users,
                None,
                Some(&auth.user_id),
            );
            if resolved.bots.iter().any(|b| b.manages_environment != 0) {
                return Err(ApiError::forbidden(
                    "only workspace owners can invoke environment-managing bots",
                ));
            }
        }
        state
            .turns
            .start_team_message(
                &auth.workspace_id,
                &thread,
                team_id,
                Some(&auth.user_id),
                &req.content,
                Duration::from_secs(300),
            )
            .await?
    } else {
        let bot_id = thread
            .bot_id
            .as_deref()
            .ok_or_else(|| ApiError::internal("thread has neither bot_id nor team_id"))?;
        let bot = repos::get_bot(&state.db, &auth.workspace_id, bot_id).await?;
        if bot.manages_environment != 0 && !auth.is_owner() {
            return Err(ApiError::forbidden(
                "only workspace owners can interact with environment-managing bots",
            ));
        }
        let (user_msg, assistant_msg, _join) = state
            .turns
            .start_chat_turn(
                &auth.workspace_id,
                &thread,
                &bot,
                Some(&auth.user_id),
                &req.content,
                Duration::from_secs(300),
            )
            .await?;
        (user_msg, vec![assistant_msg])
    };

    if should_generate_title {
        spawn_thread_title_generation(
            state.clone(),
            auth.workspace_id.clone(),
            thread.id.clone(),
            user_message.id.clone(),
            req.content.clone(),
        );
    }

    let assistant_message = assistant_messages.first().cloned();
    Ok((
        StatusCode::CREATED,
        Json(SendMessageResponse {
            user_message,
            assistant_message,
            assistant_messages,
        }),
    ))
}

#[derive(Debug, Deserialize)]
pub struct StreamQuery {
    pub last_event_id: Option<u64>,
}

#[utoipa::path(
    get,
    path = "/api/threads/{id}/stream",
    tag = "threads",
    params(("id" = String, Path, description = "Thread ID")),
    responses((status = 200, description = "Sequence-numbered SSE stream"))
)]
pub async fn stream_thread(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<StreamQuery>,
) -> ApiResult<Response> {
    let _ = repos::get_thread(&state.db, &auth.workspace_id, &id).await?;

    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .or(q.last_event_id);

    let hub = state.turns.get_or_create_stream(&id).await;
    let sub = hub.subscribe_with_reset_check(last_event_id).await;
    let mut rx = sub.rx;
    let replay = sub.replay;
    let mut last_sent = sub.effective_last_sent;
    let sequence_reset = sub.sequence_reset;
    let hub_closed = hub.closed_token();
    let shutdown = state.shutdown.clone();

    let stream = async_stream::stream! {
        // Flush response headers/body immediately through proxies and EventSource clients.
        yield Ok::<Event, Infallible>(Event::default().comment("connected"));

        if sequence_reset {
            yield Ok(
                Event::default()
                    .event("stream_reset")
                    .data(r#"{"reason":"sequence_reset"}"#),
            );
        }

        for ev in replay {
            if shutdown.is_cancelled() || hub_closed.is_cancelled() {
                return;
            }
            if ev.seq > last_sent {
                last_sent = ev.seq;
                let payload = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
                yield Ok(Event::default().id(ev.seq.to_string()).event(ev.event).data(payload));
            }
        }
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                _ = hub_closed.cancelled() => break,
                res = rx.recv() => {
                    match res {
                        Ok(ev) => {
                            if ev.seq > last_sent {
                                last_sent = ev.seq;
                                let payload = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
                                yield Ok(Event::default().id(ev.seq.to_string()).event(ev.event).data(payload));
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            let missed = hub.replay_since(last_sent).await;
                            for ev in missed {
                                if shutdown.is_cancelled() || hub_closed.is_cancelled() {
                                    return;
                                }
                                if ev.seq > last_sent {
                                    last_sent = ev.seq;
                                    let payload = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
                                    yield Ok(Event::default().id(ev.seq.to_string()).event(ev.event).data(payload));
                                }
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    };

    let mut resp = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    resp.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    Ok(resp)
}

#[derive(Debug, Deserialize)]
pub struct CancelThreadQuery {
    pub message_id: Option<String>,
}

#[utoipa::path(
    post,
    path = "/api/threads/{id}/cancel",
    tag = "threads",
    params(
        ("id" = String, Path, description = "Thread ID"),
        ("message_id" = Option<String>, Query, description = "Optional specific assistant message ID to cancel")
    ),
    responses((status = 200, description = "Cancellation requested"))
)]
pub async fn cancel_thread_turn(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    Query(q): Query<CancelThreadQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let _ = repos::get_thread(&state.db, &auth.workspace_id, &id).await?;
    let cancelled = match q
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(msg_id) => state.turns.cancel_thread_message_turn(&id, msg_id).await,
        None => state.turns.cancel_thread_turn(&id).await,
    };
    Ok(Json(serde_json::json!({ "cancelled": cancelled })))
}

// ---------- Bot OptMem Memory ----------

#[derive(Debug, Deserialize)]
pub struct MemoryRecallQuery {
    pub q: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateMemoryNoteRequest {
    pub text: String,
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}/memory",
    tag = "memory",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 200, body = WakeView), (status = 404))
)]
pub async fn get_bot_memory(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
) -> ApiResult<Json<WakeView>> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let view = tokio::task::spawn_blocking(move || {
        let store = workspaces.open_memory(&ws_id, &bot_id)?;
        store.wake()
    })
    .await
    .map_err(|e| ApiError::internal(format!("memory wake task failed: {e}")))??;
    Ok(Json(view))
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}/memory/recall",
    tag = "memory",
    params(
        ("id" = String, Path, description = "Bot ID"),
        ("q" = String, Query, description = "Case-insensitive regex query")
    ),
    responses((status = 200, body = RecallResult), (status = 400), (status = 404))
)]
pub async fn recall_bot_memory(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Query(query): Query<MemoryRecallQuery>,
) -> ApiResult<Json<RecallResult>> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    let pattern = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("query parameter 'q' is required"))?
        .to_string();
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let res = tokio::task::spawn_blocking(move || {
        let store = workspaces.open_memory(&ws_id, &bot_id)?;
        store.recall(&pattern)
    })
    .await
    .map_err(|e| ApiError::internal(format!("memory recall task failed: {e}")))??;
    Ok(Json(res))
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}/memory/zoom/{block_id}",
    tag = "memory",
    params(
        ("id" = String, Path, description = "Bot ID"),
        ("block_id" = String, Path, description = "Aligned inclusive block ID (e.g. '0-1' or '16-31')")
    ),
    responses((status = 200, body = ZoomResult), (status = 400), (status = 404))
)]
pub async fn zoom_bot_memory(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path((bot_id, block_id)): Path<(String, String)>,
) -> ApiResult<Json<ZoomResult>> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let res = tokio::task::spawn_blocking(move || {
        let store = workspaces.open_memory(&ws_id, &bot_id)?;
        store.zoom(&block_id)
    })
    .await
    .map_err(|e| ApiError::internal(format!("memory zoom task failed: {e}")))??;
    Ok(Json(res))
}

#[utoipa::path(
    post,
    path = "/api/bots/{id}/memory/notes",
    tag = "memory",
    params(("id" = String, Path, description = "Bot ID")),
    request_body = CreateMemoryNoteRequest,
    responses((status = 201, body = NoteResult), (status = 400), (status = 404))
)]
pub async fn create_bot_memory_note(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Json(req): Json<CreateMemoryNoteRequest>,
) -> ApiResult<(StatusCode, Json<NoteResult>)> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let text = req.text;
    let res = tokio::task::spawn_blocking(move || {
        let store = workspaces.open_memory(&ws_id, &bot_id)?;
        store.note(&text)
    })
    .await
    .map_err(|e| ApiError::internal(format!("memory note task failed: {e}")))??;
    Ok((StatusCode::CREATED, Json(res)))
}

#[utoipa::path(
    delete,
    path = "/api/bots/{id}/memory/summaries/{block_id}",
    tag = "memory",
    params(
        ("id" = String, Path, description = "Bot ID"),
        ("block_id" = String, Path, description = "Aligned inclusive block ID (e.g. '0-1' or '0-15')")
    ),
    responses((status = 200, body = ForgetResult), (status = 400), (status = 404))
)]
pub async fn forget_bot_memory_summary(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path((bot_id, block_id)): Path<(String, String)>,
) -> ApiResult<Json<ForgetResult>> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let res = tokio::task::spawn_blocking(move || {
        let store = workspaces.open_memory(&ws_id, &bot_id)?;
        store.forget(&block_id)
    })
    .await
    .map_err(|e| ApiError::internal(format!("memory forget task failed: {e}")))??;
    Ok(Json(res))
}

#[utoipa::path(
    put,
    path = "/api/bots/{id}/memory/config",
    tag = "memory",
    params(("id" = String, Path, description = "Bot ID")),
    request_body = OptMemConfigUpdate,
    responses((status = 200, body = OptMemConfig), (status = 400), (status = 404))
)]
pub async fn update_bot_memory_config(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Json(req): Json<OptMemConfigUpdate>,
) -> ApiResult<Json<OptMemConfig>> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let cfg = tokio::task::spawn_blocking(move || {
        let store = workspaces.open_memory(&ws_id, &bot_id)?;
        store.update_config(&req)
    })
    .await
    .map_err(|e| ApiError::internal(format!("memory config task failed: {e}")))??;
    Ok(Json(cfg))
}

// ---------- Notifications & Workspace SSE ----------

#[utoipa::path(
    get,
    path = "/api/notifications",
    tag = "notifications",
    responses((status = 200, body = [NotificationRow]))
)]
pub async fn list_notifications(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<NotificationRow>>> {
    let rows = repos::list_notifications_for_user(&state.db, &auth.workspace_id, &auth.user_id, 50)
        .await?;
    Ok(Json(rows))
}

#[utoipa::path(
    post,
    path = "/api/notifications/{id}/read",
    tag = "notifications",
    params(("id" = String, Path, description = "Notification ID")),
    responses((status = 200, body = NotificationRow), (status = 404))
)]
pub async fn mark_notification_read(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<Json<NotificationRow>> {
    let row =
        repos::mark_notification_read_for_user(&state.db, &auth.workspace_id, &auth.user_id, &id)
            .await?;
    Ok(Json(row))
}

#[utoipa::path(
    get,
    path = "/api/events",
    tag = "notifications",
    responses((status = 200, description = "Workspace notifications SSE stream"))
)]
pub async fn workspace_events(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut rx = state.turns.subscribe_notifications();
    let shutdown = state.shutdown.clone();
    let ws_id = auth.workspace_id;
    let user_id = auth.user_id;
    let stream = async_stream::stream! {
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                res = rx.recv() => {
                    match res {
                        Ok(notif) => {
                            let visible = notif.workspace_id == ws_id
                                && (notif.user_id.is_none()
                                    || notif.user_id.as_deref() == Some(user_id.as_str()));
                            if visible {
                                let payload = serde_json::to_string(&notif).unwrap_or_else(|_| "{}".to_string());
                                yield Ok(Event::default().id(notif.id).event("notification").data(payload));
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    };
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

// ---------- System Harnesses & Sandboxes Probes ----------

#[utoipa::path(
    get,
    path = "/api/system/harnesses",
    tag = "system",
    responses((status = 200, body = [HarnessAvailability]))
)]
pub async fn system_harnesses(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<HarnessAvailability>>> {
    Ok(Json(state.turns.probe_harnesses(&auth.workspace_id).await))
}

#[utoipa::path(
    post,
    path = "/api/system/harnesses/probe",
    tag = "system",
    request_body = ProbeHarnessRequest,
    responses((status = 200, body = HarnessAvailability), (status = 400))
)]
pub async fn probe_system_harness(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Json(req): Json<ProbeHarnessRequest>,
) -> ApiResult<Json<HarnessAvailability>> {
    let avail = state
        .turns
        .probe_rig_harness(&auth.workspace_id, &req)
        .await?;
    Ok(Json(avail))
}

#[utoipa::path(
    get,
    path = "/api/system/sandboxes",
    tag = "system",
    responses((status = 200, body = kbots_sandbox::SandboxSystemProbe))
)]
pub async fn system_sandboxes(
    State(state): State<Arc<AppState>>,
    _auth: AuthContext,
) -> ApiResult<Json<kbots_sandbox::SandboxSystemProbe>> {
    let mut probe = kbots_sandbox::DockerCuaProvider::probe_system().await;
    probe.emulator_available = state.emulator_mode;
    probe.default_idle_timeout_secs = state.sandboxes.default_idle_timeout_secs();
    Ok(Json(probe))
}

#[utoipa::path(
    post,
    path = "/api/system/sandboxes/pull",
    tag = "system",
    responses((status = 200, body = kbots_sandbox::SandboxSystemProbe), (status = 502))
)]
pub async fn pull_system_sandbox_image(
    State(state): State<Arc<AppState>>,
    _auth: AuthContext,
) -> ApiResult<Json<kbots_sandbox::SandboxSystemProbe>> {
    let mut probe = kbots_sandbox::DockerCuaProvider::trigger_default_image_pull().await?;
    probe.emulator_available = state.emulator_mode;
    probe.default_idle_timeout_secs = state.sandboxes.default_idle_timeout_secs();
    Ok(Json(probe))
}
