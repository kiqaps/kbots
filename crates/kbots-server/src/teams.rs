use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use kbots_core::FileEntry;
use kbots_db::repos::{self, CreateTeamParams, UpdateTeamParams};
use kbots_db::{TeamRow, ThreadRow};
use kbots_memory::MAX_TEAM_FILE_BYTES;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::api::{BotResponse, CreateThreadRequest, to_bot_response};
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TeamResponse {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub system_prompt: String,
    pub bot_ids: Vec<String>,
    pub bots: Vec<BotResponse>,
    pub created_at: String,
    pub updated_at: String,
}

async fn to_team_response(state: &AppState, team: TeamRow) -> ApiResult<TeamResponse> {
    let raw_bots = repos::list_team_bots(&state.db, &team.workspace_id, &team.id).await?;
    let mut bots = Vec::with_capacity(raw_bots.len());
    let mut bot_ids = Vec::with_capacity(raw_bots.len());
    for b in raw_bots {
        bot_ids.push(b.id.clone());
        bots.push(to_bot_response(state, b).await);
    }
    Ok(TeamResponse {
        id: team.id,
        workspace_id: team.workspace_id,
        name: team.name,
        slug: team.slug,
        description: team.description,
        system_prompt: team.system_prompt,
        bot_ids,
        bots,
        created_at: team.created_at,
        updated_at: team.updated_at,
    })
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTeamRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub system_prompt: String,
    pub bot_ids: Vec<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateTeamRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub system_prompt: Option<String>,
    pub bot_ids: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddTeamMemberRequest {
    pub bot_id: String,
}

#[utoipa::path(
    get,
    path = "/api/teams",
    tag = "teams",
    responses((status = 200, body = [TeamResponse]))
)]
pub async fn list_teams(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<TeamResponse>>> {
    let teams = repos::list_teams(&state.db, &auth.workspace_id).await?;
    let mut out = Vec::with_capacity(teams.len());
    for t in teams {
        out.push(to_team_response(&state, t).await?);
    }
    Ok(Json(out))
}

#[utoipa::path(
    post,
    path = "/api/teams",
    tag = "teams",
    request_body = CreateTeamRequest,
    responses((status = 201, body = TeamResponse), (status = 400))
)]
pub async fn create_team(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Json(req): Json<CreateTeamRequest>,
) -> ApiResult<(StatusCode, Json<TeamResponse>)> {
    let team = repos::create_team(
        &state.db,
        CreateTeamParams {
            workspace_id: &auth.workspace_id,
            name: &req.name,
            description: &req.description,
            system_prompt: &req.system_prompt,
            bot_ids: &req.bot_ids,
        },
    )
    .await?;

    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let team_id = team.id.clone();
    tokio::task::spawn_blocking(move || workspaces.ensure_team_workspace(&ws_id, &team_id))
        .await
        .map_err(|e| ApiError::internal(format!("team workspace init task failed: {e}")))??;

    Ok((
        StatusCode::CREATED,
        Json(to_team_response(&state, team).await?),
    ))
}

#[utoipa::path(
    get,
    path = "/api/teams/{id}",
    tag = "teams",
    params(("id" = String, Path, description = "Team ID")),
    responses((status = 200, body = TeamResponse), (status = 404))
)]
pub async fn get_team(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<Json<TeamResponse>> {
    let team = repos::get_team(&state.db, &auth.workspace_id, &id).await?;
    Ok(Json(to_team_response(&state, team).await?))
}

#[utoipa::path(
    patch,
    path = "/api/teams/{id}",
    tag = "teams",
    params(("id" = String, Path, description = "Team ID")),
    request_body = UpdateTeamRequest,
    responses((status = 200, body = TeamResponse), (status = 400), (status = 404))
)]
pub async fn update_team(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    Json(req): Json<UpdateTeamRequest>,
) -> ApiResult<Json<TeamResponse>> {
    let team = repos::update_team(
        &state.db,
        &auth.workspace_id,
        &id,
        UpdateTeamParams {
            name: req.name,
            description: req.description,
            system_prompt: req.system_prompt,
            bot_ids: req.bot_ids,
        },
    )
    .await?;
    Ok(Json(to_team_response(&state, team).await?))
}

#[utoipa::path(
    delete,
    path = "/api/teams/{id}",
    tag = "teams",
    params(("id" = String, Path, description = "Team ID")),
    responses((status = 204), (status = 404))
)]
pub async fn delete_team(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let _ = repos::get_team(&state.db, &auth.workspace_id, &id).await?;
    let thread_ids = repos::list_team_thread_ids(&state.db, &auth.workspace_id, &id).await?;
    state.turns.remove_team_state(&thread_ids).await;
    repos::delete_team(&state.db, &auth.workspace_id, &id).await?;

    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let team_id = id.clone();
    let _ = tokio::task::spawn_blocking(move || workspaces.delete_team_workspace(&ws_id, &team_id))
        .await;

    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/teams/{id}/members",
    tag = "teams",
    params(("id" = String, Path, description = "Team ID")),
    request_body = AddTeamMemberRequest,
    responses((status = 200, body = TeamResponse), (status = 404))
)]
pub async fn add_team_member(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(team_id): Path<String>,
    Json(req): Json<AddTeamMemberRequest>,
) -> ApiResult<Json<TeamResponse>> {
    repos::add_bot_to_team(&state.db, &auth.workspace_id, &team_id, &req.bot_id).await?;
    let team = repos::get_team(&state.db, &auth.workspace_id, &team_id).await?;
    Ok(Json(to_team_response(&state, team).await?))
}

#[utoipa::path(
    delete,
    path = "/api/teams/{id}/members/{bot_id}",
    tag = "teams",
    params(
        ("id" = String, Path, description = "Team ID"),
        ("bot_id" = String, Path, description = "Bot ID")
    ),
    responses((status = 200, body = TeamResponse), (status = 404))
)]
pub async fn remove_team_member(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path((team_id, bot_id)): Path<(String, String)>,
) -> ApiResult<Json<TeamResponse>> {
    repos::remove_bot_from_team(&state.db, &auth.workspace_id, &team_id, &bot_id).await?;
    let team = repos::get_team(&state.db, &auth.workspace_id, &team_id).await?;
    Ok(Json(to_team_response(&state, team).await?))
}

// ---------- Team Threads ----------

#[utoipa::path(
    get,
    path = "/api/teams/{id}/threads",
    tag = "teams",
    params(("id" = String, Path, description = "Team ID")),
    responses((status = 200, body = [ThreadRow]), (status = 404))
)]
pub async fn list_team_threads(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(team_id): Path<String>,
) -> ApiResult<Json<Vec<ThreadRow>>> {
    let _ = repos::get_team(&state.db, &auth.workspace_id, &team_id).await?;
    let threads = repos::list_team_threads(&state.db, &auth.workspace_id, &team_id).await?;
    Ok(Json(threads))
}

#[utoipa::path(
    post,
    path = "/api/teams/{id}/threads",
    tag = "teams",
    params(("id" = String, Path, description = "Team ID")),
    request_body = CreateThreadRequest,
    responses((status = 201, body = ThreadRow), (status = 404))
)]
pub async fn create_team_thread(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(team_id): Path<String>,
    Json(req): Json<CreateThreadRequest>,
) -> ApiResult<(StatusCode, Json<ThreadRow>)> {
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("New Chat");
    let thread = repos::create_team_thread(
        &state.db,
        &auth.workspace_id,
        &team_id,
        title,
        "chat",
        Some(&auth.user_id),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(thread)))
}

// ---------- Team Shared Files Workspace ----------

#[derive(Debug, Deserialize)]
pub struct TeamFilePathQuery {
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TeamMkdirRequest {
    pub path: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TeamMoveFileRequest {
    pub from: String,
    pub to: String,
}

#[utoipa::path(
    get,
    path = "/api/teams/{id}/files",
    tag = "teams",
    params(
        ("id" = String, Path, description = "Team ID"),
        ("path" = Option<String>, Query, description = "Relative path inside the team workspace")
    ),
    responses((status = 200, body = [FileEntry]), (status = 404))
)]
pub async fn list_team_files(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(team_id): Path<String>,
    Query(q): Query<TeamFilePathQuery>,
) -> ApiResult<Json<Vec<FileEntry>>> {
    let _ = repos::get_team(&state.db, &auth.workspace_id, &team_id).await?;
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let rel = q.path;
    let entries = tokio::task::spawn_blocking(move || {
        let tws = workspaces.ensure_team_workspace(&ws_id, &team_id)?;
        tws.list_files(&rel)
    })
    .await
    .map_err(|e| ApiError::internal(format!("list_team_files task failed: {e}")))??;
    Ok(Json(entries))
}

#[utoipa::path(
    get,
    path = "/api/teams/{id}/files/content",
    tag = "teams",
    params(
        ("id" = String, Path, description = "Team ID"),
        ("path" = String, Query, description = "Relative file path")
    ),
    responses((status = 200, description = "File contents"), (status = 404))
)]
pub async fn read_team_file(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(team_id): Path<String>,
    Query(q): Query<TeamFilePathQuery>,
) -> ApiResult<Response> {
    let _ = repos::get_team(&state.db, &auth.workspace_id, &team_id).await?;
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let rel = q.path.clone();
    let bytes = tokio::task::spawn_blocking(move || {
        let tws = workspaces.ensure_team_workspace(&ws_id, &team_id)?;
        tws.read_file(&rel)
    })
    .await
    .map_err(|e| ApiError::internal(format!("read_team_file task failed: {e}")))??;
    let mime = mime_guess::from_path(&q.path).first_or_octet_stream();
    let mut resp = Response::new(axum::body::Body::from(bytes));
    if let Ok(v) = HeaderValue::from_str(mime.as_ref()) {
        resp.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

#[utoipa::path(
    put,
    path = "/api/teams/{id}/files/content",
    tag = "teams",
    params(
        ("id" = String, Path, description = "Team ID"),
        ("path" = String, Query, description = "Relative file path")
    ),
    request_body(content = String, content_type = "application/octet-stream"),
    responses((status = 204, description = "File written"), (status = 400), (status = 404))
)]
pub async fn write_team_file(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(team_id): Path<String>,
    Query(q): Query<TeamFilePathQuery>,
    body: Bytes,
) -> ApiResult<StatusCode> {
    let _ = repos::get_team(&state.db, &auth.workspace_id, &team_id).await?;
    if body.len() > MAX_TEAM_FILE_BYTES {
        return Err(ApiError::bad_request("file exceeds 10 MiB limit"));
    }
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let rel = q.path;
    let bytes = body.to_vec();
    tokio::task::spawn_blocking(move || {
        let tws = workspaces.ensure_team_workspace(&ws_id, &team_id)?;
        tws.write_file(&rel, &bytes)
    })
    .await
    .map_err(|e| ApiError::internal(format!("write_team_file task failed: {e}")))??;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/teams/{id}/files/mkdir",
    tag = "teams",
    params(("id" = String, Path, description = "Team ID")),
    request_body = TeamMkdirRequest,
    responses((status = 204, description = "Directory created"), (status = 400), (status = 404))
)]
pub async fn mkdir_team_files(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(team_id): Path<String>,
    Json(req): Json<TeamMkdirRequest>,
) -> ApiResult<StatusCode> {
    let _ = repos::get_team(&state.db, &auth.workspace_id, &team_id).await?;
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let rel = req.path;
    tokio::task::spawn_blocking(move || {
        let tws = workspaces.ensure_team_workspace(&ws_id, &team_id)?;
        tws.mkdir(&rel)
    })
    .await
    .map_err(|e| ApiError::internal(format!("mkdir_team_files task failed: {e}")))??;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/teams/{id}/files/move",
    tag = "teams",
    params(("id" = String, Path, description = "Team ID")),
    request_body = TeamMoveFileRequest,
    responses((status = 204, description = "Moved"), (status = 400), (status = 404))
)]
pub async fn move_team_file(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(team_id): Path<String>,
    Json(req): Json<TeamMoveFileRequest>,
) -> ApiResult<StatusCode> {
    let _ = repos::get_team(&state.db, &auth.workspace_id, &team_id).await?;
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let from = req.from;
    let to = req.to;
    tokio::task::spawn_blocking(move || {
        let tws = workspaces.ensure_team_workspace(&ws_id, &team_id)?;
        tws.move_path(&from, &to)
    })
    .await
    .map_err(|e| ApiError::internal(format!("move_team_file task failed: {e}")))??;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    delete,
    path = "/api/teams/{id}/files",
    tag = "teams",
    params(
        ("id" = String, Path, description = "Team ID"),
        ("path" = String, Query, description = "Relative file or directory path")
    ),
    responses((status = 204, description = "Deleted"), (status = 400), (status = 404))
)]
pub async fn delete_team_file(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(team_id): Path<String>,
    Query(q): Query<TeamFilePathQuery>,
) -> ApiResult<StatusCode> {
    let _ = repos::get_team(&state.db, &auth.workspace_id, &team_id).await?;
    let workspaces = state.workspaces.clone();
    let ws_id = auth.workspace_id.clone();
    let rel = q.path;
    tokio::task::spawn_blocking(move || {
        let tws = workspaces.ensure_team_workspace(&ws_id, &team_id)?;
        tws.delete_path(&rel)
    })
    .await
    .map_err(|e| ApiError::internal(format!("delete_team_file task failed: {e}")))??;
    Ok(StatusCode::NO_CONTENT)
}
