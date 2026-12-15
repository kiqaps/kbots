use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use kbots_db::{SkillBotRef, SkillRow, ThreadActiveSkillRow, repos};
use kbots_memory::{
    SkillFileInput, SkillFrontmatter, SkillResourceFile, list_skill_resource_files, parse_skill_md,
    render_skill_md, validate_skill_file_content, validate_skill_frontmatter,
    validate_skill_resource_path,
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SkillSummaryResponse {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    pub file_count: usize,
    pub attached_bots: Vec<SkillBotRef>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SkillDetailResponse {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    pub body: String,
    pub raw_skill_md: String,
    pub files: Vec<SkillResourceFile>,
    pub attached_bots: Vec<SkillBotRef>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateSkillRequest {
    /// Optional full raw `SKILL.md` content (YAML frontmatter + Markdown body).
    /// When provided, frontmatter fields and body are parsed from it.
    pub raw_skill_md: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    #[serde(default)]
    pub metadata: Option<BTreeMap<String, String>>,
    pub body: Option<String>,
    #[serde(default)]
    pub files: Vec<SkillFileInput>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateSkillRequest {
    /// Optional full raw `SKILL.md` content replacing frontmatter + body.
    pub raw_skill_md: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub license: Option<Option<String>>,
    #[serde(default)]
    pub compatibility: Option<Option<String>>,
    pub metadata: Option<BTreeMap<String, String>>,
    pub body: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertSkillFileRequest {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SkillFileContentResponse {
    pub path: String,
    pub content: String,
    pub size_bytes: usize,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct SkillFilePathQuery {
    pub path: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetBotSkillsRequest {
    pub skill_ids: Vec<String>,
}

fn parse_metadata_json(raw: &str) -> BTreeMap<String, String> {
    serde_json::from_str(raw).unwrap_or_default()
}

fn normalize_opt_str(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

async fn build_skill_summary(state: &AppState, row: SkillRow) -> ApiResult<SkillSummaryResponse> {
    let attached_bots = repos::list_skill_bots(&state.db, &row.workspace_id, &row.id).await?;
    let workspaces = state.workspaces.clone();
    let ws = row.workspace_id.clone();
    let name = row.name.clone();
    let file_count = tokio::task::spawn_blocking(move || {
        workspaces
            .platform_skill_dir(&ws, &name)
            .and_then(|dir| list_skill_resource_files(&dir))
            .map(|f| f.len())
            .unwrap_or(0)
    })
    .await
    .unwrap_or(0);

    Ok(SkillSummaryResponse {
        id: row.id,
        workspace_id: row.workspace_id,
        name: row.name,
        description: row.description,
        license: row.license,
        compatibility: row.compatibility,
        metadata: parse_metadata_json(&row.metadata_json),
        file_count,
        attached_bots,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

async fn build_skill_detail(state: &AppState, row: SkillRow) -> ApiResult<SkillDetailResponse> {
    let attached_bots = repos::list_skill_bots(&state.db, &row.workspace_id, &row.id).await?;
    let workspaces = state.workspaces.clone();
    let ws = row.workspace_id.clone();
    let name = row.name.clone();
    let fallback_fm = SkillFrontmatter {
        name: row.name.clone(),
        description: row.description.clone(),
        license: row.license.clone(),
        compatibility: row.compatibility.clone(),
        metadata: parse_metadata_json(&row.metadata_json),
    };
    let stored = tokio::task::spawn_blocking(move || workspaces.read_platform_skill(&ws, &name))
        .await
        .map_err(|e| ApiError::internal(format!("skill read task failed: {e}")))?;

    let (body, raw_skill_md, files) = match stored {
        Ok(s) => (s.body, s.raw_skill_md, s.files),
        Err(_) => {
            let rendered = render_skill_md(&fallback_fm, "");
            (String::new(), rendered, Vec::new())
        }
    };

    Ok(SkillDetailResponse {
        id: row.id,
        workspace_id: row.workspace_id,
        name: row.name,
        description: row.description,
        license: row.license,
        compatibility: row.compatibility,
        metadata: parse_metadata_json(&row.metadata_json),
        body,
        raw_skill_md,
        files,
        attached_bots,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

/// Propagates an updated (and optionally renamed) platform skill to all attached bots' host
/// workspaces and mirrors to any currently running Computer sandboxes.
async fn sync_skill_to_attached_bots(
    state: &AppState,
    workspace_id: &str,
    skill_id: &str,
    old_name: Option<&str>,
    new_name: &str,
) -> ApiResult<()> {
    let bots = repos::list_skill_bots(&state.db, workspace_id, skill_id).await?;
    for bot in &bots {
        let workspaces = state.workspaces.clone();
        let ws = workspace_id.to_string();
        let bot_id = bot.id.clone();
        let old = old_name.map(String::from);
        let new_n = new_name.to_string();
        tokio::task::spawn_blocking(move || {
            if let Some(old_skill) = old
                && old_skill != new_n
            {
                let _ = workspaces.remove_skill_from_bot(&ws, &bot_id, &old_skill);
            }
            workspaces.copy_skill_to_bot(&ws, &bot_id, &new_n)
        })
        .await
        .map_err(|e| ApiError::internal(format!("skill bot sync task failed: {e}")))??;

        state
            .sandboxes
            .sync_skills_if_running(workspace_id, &bot.id)
            .await;
    }
    Ok(())
}

#[utoipa::path(
    get,
    path = "/api/skills",
    tag = "skills",
    responses((status = 200, body = [SkillSummaryResponse]))
)]
pub async fn list_skills(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<SkillSummaryResponse>>> {
    let rows = repos::list_skills(&state.db, &auth.workspace_id).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(build_skill_summary(&state, row).await?);
    }
    Ok(Json(out))
}

#[utoipa::path(
    post,
    path = "/api/skills",
    tag = "skills",
    request_body = CreateSkillRequest,
    responses((status = 201, body = SkillDetailResponse), (status = 400), (status = 409))
)]
pub async fn create_skill(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Json(req): Json<CreateSkillRequest>,
) -> ApiResult<(StatusCode, Json<SkillDetailResponse>)> {
    let (fm, body, raw_skill_md) = if let Some(raw) = req.raw_skill_md {
        validate_skill_file_content(&raw)?;
        let parsed = parse_skill_md(&raw)?;
        let mut fm = parsed.frontmatter;
        fm.name = fm.name.trim().to_string();
        fm.description = fm.description.trim().to_string();
        fm.license = normalize_opt_str(fm.license);
        fm.compatibility = normalize_opt_str(fm.compatibility);
        validate_skill_frontmatter(&fm)?;
        let rendered = render_skill_md(&fm, &parsed.body);
        (fm, parsed.body, rendered)
    } else {
        let fm = SkillFrontmatter {
            name: req.name.unwrap_or_default().trim().to_string(),
            description: req.description.unwrap_or_default().trim().to_string(),
            license: normalize_opt_str(req.license),
            compatibility: normalize_opt_str(req.compatibility),
            metadata: req.metadata.unwrap_or_default(),
        };
        validate_skill_frontmatter(&fm)?;
        let body = req.body.unwrap_or_default().trim().to_string();
        let rendered = render_skill_md(&fm, &body);
        validate_skill_file_content(&rendered)?;
        (fm, body, rendered)
    };

    // Validate extra resource files upfront before touching DB or disk
    let mut validated_files = Vec::with_capacity(req.files.len());
    for f in req.files {
        let clean_path = validate_skill_resource_path(&f.path)?;
        validate_skill_file_content(&f.content)?;
        validated_files.push(SkillFileInput {
            path: clean_path,
            content: f.content,
        });
    }

    let metadata_json = serde_json::to_string(&fm.metadata).unwrap_or_else(|_| "{}".to_string());
    let row = repos::create_skill(
        &state.db,
        repos::CreateSkillParams {
            workspace_id: &auth.workspace_id,
            name: &fm.name,
            description: &fm.description,
            license: fm.license.as_deref(),
            compatibility: fm.compatibility.as_deref(),
            metadata_json: &metadata_json,
        },
    )
    .await?;

    let workspaces = state.workspaces.clone();
    let ws = auth.workspace_id.clone();
    let skill_name = fm.name.clone();
    let raw_clone = raw_skill_md.clone();
    let write_res = tokio::task::spawn_blocking(move || {
        workspaces.write_platform_skill(&ws, &skill_name, &raw_clone, Some(&validated_files))
    })
    .await
    .map_err(|e| ApiError::internal(format!("skill write task failed: {e}")))?;

    if let Err(e) = write_res {
        let _ = repos::delete_skill(&state.db, &auth.workspace_id, &row.id).await;
        return Err(e.into());
    }

    let _ = body;
    let detail = build_skill_detail(&state, row).await?;
    Ok((StatusCode::CREATED, Json(detail)))
}

#[utoipa::path(
    get,
    path = "/api/skills/{id}",
    tag = "skills",
    params(("id" = String, Path, description = "Skill ID")),
    responses((status = 200, body = SkillDetailResponse), (status = 404))
)]
pub async fn get_skill(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<Json<SkillDetailResponse>> {
    let row = repos::get_skill(&state.db, &auth.workspace_id, &id).await?;
    Ok(Json(build_skill_detail(&state, row).await?))
}

#[utoipa::path(
    patch,
    path = "/api/skills/{id}",
    tag = "skills",
    params(("id" = String, Path, description = "Skill ID")),
    request_body = UpdateSkillRequest,
    responses((status = 200, body = SkillDetailResponse), (status = 400), (status = 404), (status = 409))
)]
pub async fn update_skill(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    Json(req): Json<UpdateSkillRequest>,
) -> ApiResult<Json<SkillDetailResponse>> {
    let existing = repos::get_skill(&state.db, &auth.workspace_id, &id).await?;
    let existing_detail = build_skill_detail(&state, existing.clone()).await?;

    let (next_fm, next_body, next_raw) = if let Some(raw) = req.raw_skill_md {
        validate_skill_file_content(&raw)?;
        let parsed = parse_skill_md(&raw)?;
        let mut fm = parsed.frontmatter;
        fm.name = fm.name.trim().to_string();
        fm.description = fm.description.trim().to_string();
        fm.license = normalize_opt_str(fm.license);
        fm.compatibility = normalize_opt_str(fm.compatibility);
        validate_skill_frontmatter(&fm)?;
        let rendered = render_skill_md(&fm, &parsed.body);
        (fm, parsed.body, rendered)
    } else {
        let mut fm = SkillFrontmatter {
            name: req
                .name
                .unwrap_or_else(|| existing.name.clone())
                .trim()
                .to_string(),
            description: req
                .description
                .unwrap_or_else(|| existing.description.clone())
                .trim()
                .to_string(),
            license: match req.license {
                Some(v) => normalize_opt_str(v),
                None => existing.license.clone(),
            },
            compatibility: match req.compatibility {
                Some(v) => normalize_opt_str(v),
                None => existing.compatibility.clone(),
            },
            metadata: req
                .metadata
                .unwrap_or_else(|| parse_metadata_json(&existing.metadata_json)),
        };
        fm.name = fm.name.trim().to_string();
        fm.description = fm.description.trim().to_string();
        validate_skill_frontmatter(&fm)?;
        let body = req.body.unwrap_or(existing_detail.body).trim().to_string();
        let rendered = render_skill_md(&fm, &body);
        validate_skill_file_content(&rendered)?;
        (fm, body, rendered)
    };

    let metadata_json =
        serde_json::to_string(&next_fm.metadata).unwrap_or_else(|_| "{}".to_string());

    // Update DB first so UNIQUE(workspace_id, name) conflict is caught before touching disk
    let updated = repos::update_skill(
        &state.db,
        &auth.workspace_id,
        &id,
        repos::UpdateSkillParams {
            name: Some(&next_fm.name),
            description: Some(&next_fm.description),
            license: Some(next_fm.license.as_deref()),
            compatibility: Some(next_fm.compatibility.as_deref()),
            metadata_json: Some(&metadata_json),
        },
    )
    .await?;

    let old_name = existing.name.clone();
    let new_name = updated.name.clone();
    let workspaces = state.workspaces.clone();
    let ws = auth.workspace_id.clone();
    let raw_clone = next_raw.clone();
    let old_for_disk = old_name.clone();
    let new_for_disk = new_name.clone();
    tokio::task::spawn_blocking(move || {
        if old_for_disk != new_for_disk {
            workspaces.rename_platform_skill(&ws, &old_for_disk, &new_for_disk)?;
        }
        workspaces.write_platform_skill(&ws, &new_for_disk, &raw_clone, None)
    })
    .await
    .map_err(|e| ApiError::internal(format!("skill update task failed: {e}")))??;

    if old_name != new_name {
        let _ = repos::rename_thread_active_skill_in_workspace(
            &state.db,
            &auth.workspace_id,
            &old_name,
            &new_name,
        )
        .await;
    }

    sync_skill_to_attached_bots(&state, &auth.workspace_id, &id, Some(&old_name), &new_name)
        .await?;

    let _ = next_body;
    Ok(Json(build_skill_detail(&state, updated).await?))
}

#[utoipa::path(
    delete,
    path = "/api/skills/{id}",
    tag = "skills",
    params(("id" = String, Path, description = "Skill ID")),
    responses((status = 204), (status = 404))
)]
pub async fn delete_skill(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let existing = repos::get_skill(&state.db, &auth.workspace_id, &id).await?;
    let attached_bots = repos::list_skill_bots(&state.db, &auth.workspace_id, &id).await?;

    repos::delete_skill(&state.db, &auth.workspace_id, &id).await?;
    let _ = repos::remove_thread_active_skill_in_workspace(
        &state.db,
        &auth.workspace_id,
        &existing.name,
    )
    .await;

    let workspaces = state.workspaces.clone();
    let ws = auth.workspace_id.clone();
    let skill_name = existing.name.clone();
    let bot_ids: Vec<String> = attached_bots.iter().map(|b| b.id.clone()).collect();
    tokio::task::spawn_blocking(move || {
        let _ = workspaces.delete_platform_skill(&ws, &skill_name);
        for bot_id in &bot_ids {
            let _ = workspaces.remove_skill_from_bot(&ws, bot_id, &skill_name);
        }
    })
    .await
    .map_err(|e| ApiError::internal(format!("skill delete task failed: {e}")))?;

    for bot in &attached_bots {
        state
            .sandboxes
            .sync_skills_if_running(&auth.workspace_id, &bot.id)
            .await;
    }

    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/api/skills/{id}/files",
    tag = "skills",
    params(
        ("id" = String, Path, description = "Skill ID"),
        SkillFilePathQuery
    ),
    responses((status = 200, body = SkillFileContentResponse), (status = 400), (status = 404))
)]
pub async fn read_skill_file(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    Query(q): Query<SkillFilePathQuery>,
) -> ApiResult<Json<SkillFileContentResponse>> {
    let row = repos::get_skill(&state.db, &auth.workspace_id, &id).await?;
    let clean_path = validate_skill_resource_path(&q.path)?;
    let workspaces = state.workspaces.clone();
    let ws = auth.workspace_id.clone();
    let skill_name = row.name.clone();
    let path_clone = clean_path.clone();
    let content = tokio::task::spawn_blocking(move || {
        workspaces.read_platform_skill_file(&ws, &skill_name, &path_clone)
    })
    .await
    .map_err(|e| ApiError::internal(format!("skill file read task failed: {e}")))??;

    let size_bytes = content.len();
    Ok(Json(SkillFileContentResponse {
        path: clean_path,
        content,
        size_bytes,
    }))
}

#[utoipa::path(
    put,
    path = "/api/skills/{id}/files",
    tag = "skills",
    params(("id" = String, Path, description = "Skill ID")),
    request_body = UpsertSkillFileRequest,
    responses((status = 200, body = SkillDetailResponse), (status = 400), (status = 404))
)]
pub async fn upsert_skill_file(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    Json(req): Json<UpsertSkillFileRequest>,
) -> ApiResult<Json<SkillDetailResponse>> {
    let row = repos::get_skill(&state.db, &auth.workspace_id, &id).await?;
    let clean_path = validate_skill_resource_path(&req.path)?;
    validate_skill_file_content(&req.content)?;

    let workspaces = state.workspaces.clone();
    let ws = auth.workspace_id.clone();
    let skill_name = row.name.clone();
    let content = req.content;
    tokio::task::spawn_blocking(move || {
        workspaces.write_platform_skill_file(&ws, &skill_name, &clean_path, &content)
    })
    .await
    .map_err(|e| ApiError::internal(format!("skill file write task failed: {e}")))??;

    repos::touch_skill_updated_at(&state.db, &auth.workspace_id, &id).await?;
    sync_skill_to_attached_bots(&state, &auth.workspace_id, &id, None, &row.name).await?;

    let refreshed = repos::get_skill(&state.db, &auth.workspace_id, &id).await?;
    Ok(Json(build_skill_detail(&state, refreshed).await?))
}

#[utoipa::path(
    delete,
    path = "/api/skills/{id}/files",
    tag = "skills",
    params(
        ("id" = String, Path, description = "Skill ID"),
        SkillFilePathQuery
    ),
    responses((status = 200, body = SkillDetailResponse), (status = 400), (status = 404))
)]
pub async fn delete_skill_file(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    Query(q): Query<SkillFilePathQuery>,
) -> ApiResult<Json<SkillDetailResponse>> {
    let row = repos::get_skill(&state.db, &auth.workspace_id, &id).await?;
    let clean_path = validate_skill_resource_path(&q.path)?;

    let workspaces = state.workspaces.clone();
    let ws = auth.workspace_id.clone();
    let skill_name = row.name.clone();
    tokio::task::spawn_blocking(move || {
        workspaces.delete_platform_skill_file(&ws, &skill_name, &clean_path)
    })
    .await
    .map_err(|e| ApiError::internal(format!("skill file delete task failed: {e}")))??;

    repos::touch_skill_updated_at(&state.db, &auth.workspace_id, &id).await?;
    sync_skill_to_attached_bots(&state, &auth.workspace_id, &id, None, &row.name).await?;

    let refreshed = repos::get_skill(&state.db, &auth.workspace_id, &id).await?;
    Ok(Json(build_skill_detail(&state, refreshed).await?))
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}/skills",
    tag = "skills",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 200, body = [SkillSummaryResponse]), (status = 404))
)]
pub async fn list_bot_skills(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
) -> ApiResult<Json<Vec<SkillSummaryResponse>>> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    let rows = repos::list_bot_skills(&state.db, &auth.workspace_id, &bot_id).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(build_skill_summary(&state, row).await?);
    }
    Ok(Json(out))
}

#[utoipa::path(
    put,
    path = "/api/bots/{id}/skills",
    tag = "skills",
    params(("id" = String, Path, description = "Bot ID")),
    request_body = SetBotSkillsRequest,
    responses((status = 200, body = [SkillSummaryResponse]), (status = 404))
)]
pub async fn set_bot_skills(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Json(req): Json<SetBotSkillsRequest>,
) -> ApiResult<Json<Vec<SkillSummaryResponse>>> {
    let previous = repos::list_bot_skills(&state.db, &auth.workspace_id, &bot_id).await?;
    let rows =
        repos::set_bot_skills(&state.db, &auth.workspace_id, &bot_id, &req.skill_ids).await?;

    let next_names: Vec<String> = rows.iter().map(|r| r.name.clone()).collect();
    let next_set: BTreeSet<&str> = next_names.iter().map(String::as_str).collect();
    for prev in &previous {
        if !next_set.contains(prev.name.as_str()) {
            let _ = repos::remove_thread_active_skill_for_bot(
                &state.db,
                &auth.workspace_id,
                &bot_id,
                &prev.name,
            )
            .await;
        }
    }

    let workspaces = state.workspaces.clone();
    let ws = auth.workspace_id.clone();
    let bot_owned = bot_id.clone();
    let names_for_sync = next_names;
    tokio::task::spawn_blocking(move || {
        workspaces.sync_bot_skills(&ws, &bot_owned, &names_for_sync)
    })
    .await
    .map_err(|e| ApiError::internal(format!("bot skill sync task failed: {e}")))??;

    state
        .sandboxes
        .sync_skills_if_running(&auth.workspace_id, &bot_id)
        .await;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(build_skill_summary(&state, row).await?);
    }
    Ok(Json(out))
}

#[utoipa::path(
    put,
    path = "/api/bots/{id}/skills/{skill_id}",
    tag = "skills",
    params(
        ("id" = String, Path, description = "Bot ID"),
        ("skill_id" = String, Path, description = "Skill ID")
    ),
    responses((status = 200, body = SkillSummaryResponse), (status = 404))
)]
pub async fn attach_bot_skill(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path((bot_id, skill_id)): Path<(String, String)>,
) -> ApiResult<Json<SkillSummaryResponse>> {
    let skill = repos::attach_bot_skill(&state.db, &auth.workspace_id, &bot_id, &skill_id).await?;

    let workspaces = state.workspaces.clone();
    let ws = auth.workspace_id.clone();
    let bot_owned = bot_id.clone();
    let skill_name = skill.name.clone();
    tokio::task::spawn_blocking(move || workspaces.copy_skill_to_bot(&ws, &bot_owned, &skill_name))
        .await
        .map_err(|e| ApiError::internal(format!("attach bot skill task failed: {e}")))??;

    state
        .sandboxes
        .sync_skills_if_running(&auth.workspace_id, &bot_id)
        .await;

    Ok(Json(build_skill_summary(&state, skill).await?))
}

#[utoipa::path(
    delete,
    path = "/api/bots/{id}/skills/{skill_id}",
    tag = "skills",
    params(
        ("id" = String, Path, description = "Bot ID"),
        ("skill_id" = String, Path, description = "Skill ID")
    ),
    responses((status = 204), (status = 404))
)]
pub async fn detach_bot_skill(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path((bot_id, skill_id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let skill = repos::get_skill(&state.db, &auth.workspace_id, &skill_id).await?;
    repos::detach_bot_skill(&state.db, &auth.workspace_id, &bot_id, &skill_id).await?;
    let _ = repos::remove_thread_active_skill_for_bot(
        &state.db,
        &auth.workspace_id,
        &bot_id,
        &skill.name,
    )
    .await;

    let workspaces = state.workspaces.clone();
    let ws = auth.workspace_id.clone();
    let bot_owned = bot_id.clone();
    let skill_name = skill.name.clone();
    tokio::task::spawn_blocking(move || {
        workspaces.remove_skill_from_bot(&ws, &bot_owned, &skill_name)
    })
    .await
    .map_err(|e| ApiError::internal(format!("detach bot skill task failed: {e}")))??;

    state
        .sandboxes
        .sync_skills_if_running(&auth.workspace_id, &bot_id)
        .await;

    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/api/threads/{id}/skills",
    tag = "skills",
    params(("id" = String, Path, description = "Thread ID")),
    responses((status = 200, body = [ThreadActiveSkillRow]), (status = 404))
)]
pub async fn list_thread_active_skills(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(thread_id): Path<String>,
) -> ApiResult<Json<Vec<ThreadActiveSkillRow>>> {
    let _ = repos::get_thread(&state.db, &auth.workspace_id, &thread_id).await?;
    let rows = repos::list_thread_active_skills(&state.db, &thread_id).await?;
    Ok(Json(rows))
}
