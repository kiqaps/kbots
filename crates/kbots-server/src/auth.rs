use std::sync::Arc;

use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::Json;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::header::{AUTHORIZATION, COOKIE, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use chrono::{Duration, Utc};
use kbots_core::{SecretCipher, format_rfc3339, generate_random_token, sha256_hex};
use kbots_db::repos;
use kbots_db::{ApiTokenRow, PublicUser, UserRow, WorkspaceRow};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::error::{ApiError, ApiResult};

pub const SESSION_COOKIE_NAME: &str = "kbots_session";
pub const ENV_MANAGER_TOKEN_PREFIX: &str = "kbenv_";
const SESSION_TTL_DAYS: i64 = 14;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvManagerTokenClaims {
    pub workspace_id: String,
    pub bot_id: String,
    pub user_id: String,
    pub exp_unix: i64,
}

pub fn mint_env_manager_token(
    cipher: &SecretCipher,
    workspace_id: &str,
    bot_id: &str,
    user_id: &str,
    ttl: std::time::Duration,
) -> ApiResult<String> {
    let claims = EnvManagerTokenClaims {
        workspace_id: workspace_id.to_string(),
        bot_id: bot_id.to_string(),
        user_id: user_id.to_string(),
        exp_unix: Utc::now().timestamp() + (ttl.as_secs() as i64).max(1),
    };
    let val = serde_json::to_value(&claims)
        .map_err(|e| ApiError::internal(format!("failed to encode env manager claims: {e}")))?;
    let blob = cipher
        .encrypt_json(&val)
        .map_err(|e| ApiError::internal(format!("failed to encrypt env manager token: {e}")))?;
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(blob);
    Ok(format!("{ENV_MANAGER_TOKEN_PREFIX}{encoded}"))
}

pub fn verify_env_manager_token(
    cipher: &SecretCipher,
    raw_token: &str,
) -> ApiResult<EnvManagerTokenClaims> {
    let encoded = raw_token
        .strip_prefix(ENV_MANAGER_TOKEN_PREFIX)
        .ok_or_else(|| ApiError::unauthorized("invalid environment manager token prefix"))?;
    let blob = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| ApiError::unauthorized("malformed environment manager token"))?;
    let val = cipher
        .decrypt_json(&blob)
        .map_err(|_| ApiError::unauthorized("invalid or tampered environment manager token"))?;
    let claims: EnvManagerTokenClaims = serde_json::from_value(val)
        .map_err(|_| ApiError::unauthorized("invalid environment manager token claims"))?;
    if Utc::now().timestamp() > claims.exp_unix {
        return Err(ApiError::unauthorized("environment manager token expired"));
    }
    Ok(claims)
}

pub fn hash_password(password: &str) -> Result<String, ApiError> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| ApiError::internal(format!("password hashing failed: {e}")))
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

#[derive(Debug, Clone)]
pub struct AuthContext {
    pub workspace_id: String,
    pub user_id: String,
    pub role: String,
    pub user: UserRow,
}

impl AuthContext {
    pub fn is_owner(&self) -> bool {
        self.role == "owner"
    }
}

#[derive(Debug, Clone)]
pub struct OwnerAuthContext(pub AuthContext);

fn extract_cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    for val in headers.get_all(COOKIE) {
        if let Ok(raw) = val.to_str() {
            for part in raw.split(';') {
                let trimmed = part.trim();
                if let Some((k, v)) = trimmed.split_once('=')
                    && k.trim() == name
                {
                    let v = v.trim();
                    if !v.is_empty() {
                        return Some(v.to_string());
                    }
                }
            }
        }
    }
    None
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub async fn resolve_auth_from_headers(
    state: &AppState,
    headers: &HeaderMap,
) -> ApiResult<Option<AuthContext>> {
    // 1. Bearer token (`Authorization: Bearer kb_...` or internal `kbenv_...`)
    if let Some(bearer) = extract_bearer_token(headers) {
        if bearer.starts_with(ENV_MANAGER_TOKEN_PREFIX) {
            let claims = verify_env_manager_token(&state.cipher, &bearer)?;
            let bot = repos::get_bot(&state.db, &claims.workspace_id, &claims.bot_id)
                .await
                .map_err(|_| ApiError::unauthorized("environment manager bot no longer exists"))?;
            if bot.manages_environment == 0 {
                tracing::warn!(
                    target: "kbots_server::auth",
                    workspace_id = %claims.workspace_id,
                    bot_id = %claims.bot_id,
                    "rejected environment manager token: bot permission revoked"
                );
                return Err(ApiError::forbidden(
                    "bot is not authorized to manage the environment",
                ));
            }
            let user =
                repos::get_user_in_workspace(&state.db, &claims.workspace_id, &claims.user_id)
                    .await
                    .map_err(|_| ApiError::unauthorized("workspace owner no longer exists"))?;
            if user.role != "owner" {
                return Err(ApiError::forbidden(
                    "environment manager requires workspace owner context",
                ));
            }
            return Ok(Some(AuthContext {
                workspace_id: user.workspace_id.clone(),
                user_id: user.id.clone(),
                role: user.role.clone(),
                user,
            }));
        }

        let hash = sha256_hex(&bearer);
        if let Some(user) = repos::resolve_api_token_user(&state.db, &hash).await? {
            return Ok(Some(AuthContext {
                workspace_id: user.workspace_id.clone(),
                user_id: user.id.clone(),
                role: user.role.clone(),
                user,
            }));
        }
        tracing::warn!(
            target: "kbots_server::auth",
            "rejected invalid or expired bearer API token"
        );
        return Err(ApiError::unauthorized("invalid or expired bearer token"));
    }

    // 2. Session cookie (`kbots_session=...`)
    if let Some(session_tok) = extract_cookie_value(headers, SESSION_COOKIE_NAME) {
        let hash = sha256_hex(&session_tok);
        if let Some(user) = repos::resolve_session_user(&state.db, &hash).await? {
            return Ok(Some(AuthContext {
                workspace_id: user.workspace_id.clone(),
                user_id: user.id.clone(),
                role: user.role.clone(),
                user,
            }));
        }
    }

    // 3. Explicit loopback-only --dev-no-auth mode
    if state.dev_no_auth {
        let default_hash = hash_password("dev-owner-password")?;
        let (_ws, user) = repos::get_or_seed_dev_owner(&state.db, &default_hash).await?;
        return Ok(Some(AuthContext {
            workspace_id: user.workspace_id.clone(),
            user_id: user.id.clone(),
            role: user.role.clone(),
            user,
        }));
    }

    Ok(None)
}

impl FromRequestParts<Arc<AppState>> for AuthContext {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        match resolve_auth_from_headers(state, &parts.headers).await? {
            Some(ctx) => Ok(ctx),
            None => Err(ApiError::unauthorized("authentication required")),
        }
    }
}

impl FromRequestParts<Arc<AppState>> for OwnerAuthContext {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let ctx = AuthContext::from_request_parts(parts, state).await?;
        if !ctx.is_owner() {
            tracing::warn!(
                target: "kbots_server::auth",
                workspace_id = %ctx.workspace_id,
                user_id = %ctx.user_id,
                role = %ctx.role,
                "denied owner-only endpoint to non-owner user"
            );
            return Err(ApiError::forbidden("owner role required"));
        }
        Ok(OwnerAuthContext(ctx))
    }
}

fn build_session_cookie(token: &str, secure: bool) -> HeaderValue {
    let max_age = SESSION_TTL_DAYS * 86400;
    let secure_attr = if secure { "; Secure" } else { "" };
    let val = format!(
        "{SESSION_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure_attr}"
    );
    HeaderValue::from_str(&val).expect("valid cookie header")
}

fn clear_session_cookie() -> HeaderValue {
    HeaderValue::from_static("kbots_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
}

fn is_https_request(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("https"))
        .unwrap_or(false)
}

// ---------- DTOs & Handlers ----------

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AuthStatusResponse {
    pub needs_setup: bool,
    pub needs_llm_setup: bool,
    pub authenticated: bool,
    pub user: Option<PublicUser>,
    pub workspace: Option<WorkspaceRow>,
    pub dev_no_auth: bool,
}

pub(crate) fn is_usable_llm_provider(row: &kbots_db::models::LlmProviderRow) -> bool {
    if row.enabled == 0 {
        return false;
    }
    match kbots_core::LlmProviderKind::parse(&row.kind) {
        Some(kbots_core::LlmProviderKind::OpenAiOAuth) => row.encrypted_secrets_blob.is_some(),
        Some(kbots_core::LlmProviderKind::OpenAiCompatible) => true,
        None => false,
    }
}

async fn workspace_has_complete_llm_onboarding(
    state: &AppState,
    workspace: &WorkspaceRow,
) -> ApiResult<bool> {
    let Some(title_provider_id) = workspace
        .thread_title_provider_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(false);
    };
    let Some(_title_model) = workspace
        .thread_title_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(false);
    };

    let providers = repos::list_llm_providers(&state.db, &workspace.id).await?;
    Ok(providers
        .iter()
        .any(|row| row.id == title_provider_id && is_usable_llm_provider(row)))
}

#[utoipa::path(
    get,
    path = "/api/auth/status",
    tag = "auth",
    responses((status = 200, body = AuthStatusResponse))
)]
pub async fn auth_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<AuthStatusResponse>> {
    let user_count = repos::count_users(&state.db).await?;
    let needs_setup = user_count == 0 && !state.dev_no_auth;

    let ctx = resolve_auth_from_headers(&state, &headers)
        .await
        .unwrap_or_default();

    if let Some(ctx) = ctx {
        let ws = repos::get_workspace(&state.db, &ctx.workspace_id).await?;
        let needs_llm_setup = if state.dev_no_auth || !ctx.is_owner() {
            false
        } else {
            !workspace_has_complete_llm_onboarding(&state, &ws).await?
        };
        return Ok(Json(AuthStatusResponse {
            needs_setup: false,
            needs_llm_setup,
            authenticated: true,
            user: Some(PublicUser::from(ctx.user)),
            workspace: Some(ws),
            dev_no_auth: state.dev_no_auth,
        }));
    }

    Ok(Json(AuthStatusResponse {
        needs_setup,
        needs_llm_setup: needs_setup,
        authenticated: false,
        user: None,
        workspace: None,
        dev_no_auth: state.dev_no_auth,
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetupRequest {
    pub workspace_name: String,
    pub email: String,
    pub display_name: String,
    pub password: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AuthSessionResponse {
    pub user: PublicUser,
    pub workspace: WorkspaceRow,
}

#[utoipa::path(
    post,
    path = "/api/auth/setup",
    tag = "auth",
    request_body = SetupRequest,
    responses(
        (status = 201, body = AuthSessionResponse),
        (status = 409, description = "Workspace already initialized")
    )
)]
pub async fn auth_setup(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SetupRequest>,
) -> ApiResult<Response> {
    if req.workspace_name.trim().is_empty() || req.email.trim().is_empty() || req.password.len() < 8
    {
        return Err(ApiError::bad_request(
            "workspace_name, email, and password (min 8 chars) are required",
        ));
    }

    let pw_hash = hash_password(&req.password)?;
    let (ws, user) = repos::setup_initial_owner(
        &state.db,
        req.workspace_name.trim(),
        req.email.trim(),
        req.display_name.trim(),
        &pw_hash,
    )
    .await?;

    let raw_session = generate_random_token("kbs_", 32);
    let expires_at = format_rfc3339(Utc::now() + Duration::days(SESSION_TTL_DAYS));
    repos::create_session(&state.db, &user.id, &sha256_hex(&raw_session), &expires_at).await?;

    tracing::info!(
        target: "kbots_server::auth",
        workspace_id = %ws.id,
        user_id = %user.id,
        email = %user.email,
        "workspace setup completed and initial owner signed in"
    );

    let mut resp = (
        StatusCode::CREATED,
        Json(AuthSessionResponse {
            user: PublicUser::from(user),
            workspace: ws,
        }),
    )
        .into_response();
    resp.headers_mut().insert(
        SET_COOKIE,
        build_session_cookie(&raw_session, is_https_request(&headers)),
    );
    Ok(resp)
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[utoipa::path(
    post,
    path = "/api/auth/login",
    tag = "auth",
    request_body = LoginRequest,
    responses(
        (status = 200, body = AuthSessionResponse),
        (status = 401, description = "Invalid credentials")
    )
)]
pub async fn auth_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> ApiResult<Response> {
    let Some(user) = repos::find_user_by_email(&state.db, &req.email).await? else {
        tracing::warn!(
            target: "kbots_server::auth",
            email = %req.email,
            "failed login attempt: unknown email"
        );
        return Err(ApiError::unauthorized("invalid email or password"));
    };
    if !verify_password(&req.password, &user.password_hash) {
        tracing::warn!(
            target: "kbots_server::auth",
            workspace_id = %user.workspace_id,
            user_id = %user.id,
            email = %user.email,
            "failed login attempt: invalid password"
        );
        return Err(ApiError::unauthorized("invalid email or password"));
    }

    let ws = repos::get_workspace(&state.db, &user.workspace_id).await?;
    let raw_session = generate_random_token("kbs_", 32);
    let expires_at = format_rfc3339(Utc::now() + Duration::days(SESSION_TTL_DAYS));
    repos::create_session(&state.db, &user.id, &sha256_hex(&raw_session), &expires_at).await?;

    tracing::info!(
        target: "kbots_server::auth",
        workspace_id = %user.workspace_id,
        user_id = %user.id,
        email = %user.email,
        "user signed in"
    );

    let mut resp = (
        StatusCode::OK,
        Json(AuthSessionResponse {
            user: PublicUser::from(user),
            workspace: ws,
        }),
    )
        .into_response();
    resp.headers_mut().insert(
        SET_COOKIE,
        build_session_cookie(&raw_session, is_https_request(&headers)),
    );
    Ok(resp)
}

#[utoipa::path(
    post,
    path = "/api/auth/logout",
    tag = "auth",
    responses((status = 204))
)]
pub async fn auth_logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    if let Some(session_tok) = extract_cookie_value(&headers, SESSION_COOKIE_NAME) {
        let _ = repos::delete_session_by_hash(&state.db, &sha256_hex(&session_tok)).await;
        tracing::info!(target: "kbots_server::auth", "user session signed out");
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut()
        .insert(SET_COOKIE, clear_session_cookie());
    Ok(resp)
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

#[utoipa::path(
    post,
    path = "/api/auth/change-password",
    tag = "auth",
    request_body = ChangePasswordRequest,
    responses((status = 204), (status = 401))
)]
pub async fn auth_change_password(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Json(req): Json<ChangePasswordRequest>,
) -> ApiResult<StatusCode> {
    if req.new_password.len() < 8 {
        return Err(ApiError::bad_request(
            "new_password must be at least 8 characters",
        ));
    }
    if !verify_password(&req.current_password, &auth.user.password_hash) {
        return Err(ApiError::unauthorized("current password is incorrect"));
    }
    let new_hash = hash_password(&req.new_password)?;
    repos::update_user_password(&state.db, &auth.workspace_id, &auth.user_id, &new_hash).await?;
    tracing::info!(
        target: "kbots_server::auth",
        workspace_id = %auth.workspace_id,
        user_id = %auth.user_id,
        "user password updated"
    );
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateApiTokenRequest {
    pub name: String,
    pub expires_in_days: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CreateApiTokenResponse {
    pub token: ApiTokenRow,
    pub plaintext_token: String,
}

#[utoipa::path(
    get,
    path = "/api/auth/tokens",
    tag = "auth",
    responses((status = 200, body = [ApiTokenRow]))
)]
pub async fn list_api_tokens(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<ApiTokenRow>>> {
    let tokens = repos::list_api_tokens(&state.db, &auth.workspace_id, &auth.user_id).await?;
    Ok(Json(tokens))
}

#[utoipa::path(
    post,
    path = "/api/auth/tokens",
    tag = "auth",
    request_body = CreateApiTokenRequest,
    responses((status = 201, body = CreateApiTokenResponse))
)]
pub async fn create_api_token(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Json(req): Json<CreateApiTokenRequest>,
) -> ApiResult<(StatusCode, Json<CreateApiTokenResponse>)> {
    if req.name.trim().is_empty() {
        return Err(ApiError::bad_request("token name is required"));
    }
    let plaintext = generate_random_token("kb_", 24);
    let hash = sha256_hex(&plaintext);
    let expires_at = req
        .expires_in_days
        .map(|d| format_rfc3339(Utc::now() + Duration::days(d.max(1))));
    let token = repos::create_api_token(
        &state.db,
        &auth.workspace_id,
        &auth.user_id,
        req.name.trim(),
        &hash,
        expires_at.as_deref(),
    )
    .await?;
    tracing::info!(
        target: "kbots_server::auth",
        workspace_id = %auth.workspace_id,
        user_id = %auth.user_id,
        token_id = %token.id,
        token_name = %token.name,
        "API token created"
    );
    Ok((
        StatusCode::CREATED,
        Json(CreateApiTokenResponse {
            token,
            plaintext_token: plaintext,
        }),
    ))
}

#[utoipa::path(
    delete,
    path = "/api/auth/tokens/{id}",
    tag = "auth",
    params(("id" = String, Path, description = "API Token ID")),
    responses((status = 204), (status = 404))
)]
pub async fn delete_api_token(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    repos::delete_api_token(&state.db, &auth.workspace_id, &auth.user_id, &id).await?;
    tracing::info!(
        target: "kbots_server::auth",
        workspace_id = %auth.workspace_id,
        user_id = %auth.user_id,
        token_id = %id,
        "API token revoked"
    );
    Ok(StatusCode::NO_CONTENT)
}

// ---------- Owner-only Workspace Users ----------

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateWorkspaceUserRequest {
    pub email: String,
    pub display_name: String,
    pub handle: Option<String>,
    pub role: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateMyProfileRequest {
    pub display_name: Option<String>,
    pub handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceMemberSummary {
    pub id: String,
    pub display_name: String,
    pub handle: String,
    pub role: String,
}

#[utoipa::path(
    patch,
    path = "/api/auth/me",
    tag = "auth",
    request_body = UpdateMyProfileRequest,
    responses((status = 200, body = PublicUser), (status = 400), (status = 409))
)]
pub async fn update_my_profile(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Json(req): Json<UpdateMyProfileRequest>,
) -> ApiResult<Json<PublicUser>> {
    let updated = repos::update_user_profile(
        &state.db,
        &auth.workspace_id,
        &auth.user_id,
        req.display_name.as_deref(),
        req.handle.as_deref(),
    )
    .await?;
    Ok(Json(PublicUser::from(updated)))
}

#[utoipa::path(
    get,
    path = "/api/workspace/members",
    tag = "workspace",
    responses((status = 200, body = [WorkspaceMemberSummary]))
)]
pub async fn list_workspace_members(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<WorkspaceMemberSummary>>> {
    let users = repos::list_workspace_users(&state.db, &auth.workspace_id).await?;
    Ok(Json(
        users
            .into_iter()
            .map(|u| WorkspaceMemberSummary {
                id: u.id,
                display_name: u.display_name,
                handle: u.handle,
                role: u.role,
            })
            .collect(),
    ))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CreateWorkspaceUserResponse {
    pub user: PublicUser,
    pub initial_password: String,
}

#[utoipa::path(
    get,
    path = "/api/workspace/users",
    tag = "workspace",
    responses((status = 200, body = [PublicUser]), (status = 403))
)]
pub async fn list_workspace_users(
    State(state): State<Arc<AppState>>,
    OwnerAuthContext(auth): OwnerAuthContext,
) -> ApiResult<Json<Vec<PublicUser>>> {
    let users = repos::list_workspace_users(&state.db, &auth.workspace_id).await?;
    Ok(Json(users.into_iter().map(PublicUser::from).collect()))
}

#[utoipa::path(
    post,
    path = "/api/workspace/users",
    tag = "workspace",
    request_body = CreateWorkspaceUserRequest,
    responses((status = 201, body = CreateWorkspaceUserResponse), (status = 403))
)]
pub async fn create_workspace_user(
    State(state): State<Arc<AppState>>,
    OwnerAuthContext(auth): OwnerAuthContext,
    Json(req): Json<CreateWorkspaceUserRequest>,
) -> ApiResult<(StatusCode, Json<CreateWorkspaceUserResponse>)> {
    if req.email.trim().is_empty() || req.display_name.trim().is_empty() {
        return Err(ApiError::bad_request("email and display_name are required"));
    }
    let role = req.role.as_deref().unwrap_or("member");
    if role != "member" && role != "owner" {
        return Err(ApiError::bad_request("role must be 'owner' or 'member'"));
    }
    let initial_password = generate_random_token("kbp_", 12);
    let pw_hash = hash_password(&initial_password)?;
    let user = repos::create_user_with_handle(
        &state.db,
        &auth.workspace_id,
        req.email.trim(),
        req.display_name.trim(),
        req.handle.as_deref(),
        &pw_hash,
        role,
    )
    .await?;
    tracing::info!(
        target: "kbots_server::auth",
        workspace_id = %auth.workspace_id,
        actor_user_id = %auth.user_id,
        new_user_id = %user.id,
        email = %user.email,
        role = %user.role,
        "workspace user created"
    );
    Ok((
        StatusCode::CREATED,
        Json(CreateWorkspaceUserResponse {
            user: PublicUser::from(user),
            initial_password,
        }),
    ))
}

// ---------- Workspace Settings (Thread Title Model) ----------

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceSettingsResponse {
    pub thread_title_provider_id: Option<String>,
    pub thread_title_model: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateWorkspaceSettingsRequest {
    pub thread_title_provider_id: String,
    pub thread_title_model: String,
}

#[utoipa::path(
    get,
    path = "/api/workspace/settings",
    tag = "workspace",
    responses((status = 200, body = WorkspaceSettingsResponse))
)]
pub async fn get_workspace_settings(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
) -> ApiResult<Json<WorkspaceSettingsResponse>> {
    let ws = repos::get_workspace(&state.db, &auth.workspace_id).await?;
    Ok(Json(WorkspaceSettingsResponse {
        thread_title_provider_id: ws.thread_title_provider_id,
        thread_title_model: ws.thread_title_model,
    }))
}

#[utoipa::path(
    put,
    path = "/api/workspace/settings",
    tag = "workspace",
    request_body = UpdateWorkspaceSettingsRequest,
    responses(
        (status = 200, body = WorkspaceSettingsResponse),
        (status = 400),
        (status = 403)
    )
)]
pub async fn update_workspace_settings(
    State(state): State<Arc<AppState>>,
    OwnerAuthContext(auth): OwnerAuthContext,
    Json(req): Json<UpdateWorkspaceSettingsRequest>,
) -> ApiResult<Json<WorkspaceSettingsResponse>> {
    let provider_id = req.thread_title_provider_id.trim();
    if provider_id.is_empty() {
        return Err(ApiError::bad_request(
            "thread_title_provider_id is required",
        ));
    }
    let model = req.thread_title_model.trim();
    if model.is_empty() {
        return Err(ApiError::bad_request("thread_title_model is required"));
    }

    let provider = match repos::get_llm_provider(&state.db, &auth.workspace_id, provider_id).await {
        Ok(p) => p,
        Err(kbots_core::CoreError::NotFound(_)) => {
            return Err(ApiError::bad_request(
                "selected thread title provider was not found in this workspace",
            ));
        }
        Err(e) => return Err(e.into()),
    };
    if !is_usable_llm_provider(&provider) {
        return Err(ApiError::bad_request(
            "selected thread title provider must be enabled and connected",
        ));
    }

    let ws = repos::update_workspace_thread_title_model(
        &state.db,
        &auth.workspace_id,
        Some(provider_id),
        Some(model),
    )
    .await?;

    tracing::info!(
        target: "kbots_server::auth",
        workspace_id = %auth.workspace_id,
        actor_user_id = %auth.user_id,
        thread_title_provider_id = %provider_id,
        thread_title_model = %model,
        "workspace thread title generation model updated"
    );

    Ok(Json(WorkspaceSettingsResponse {
        thread_title_provider_id: ws.thread_title_provider_id,
        thread_title_model: ws.thread_title_model,
    }))
}
