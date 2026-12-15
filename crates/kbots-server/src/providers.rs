use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Instant;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use kbots_core::{
    LlmProviderKind, OpenAiApiMode, OpenAiCompatibleConfig, OpenAiCompatibleSecrets,
    OpenAiOAuthConfig, OpenAiOAuthSecrets, SecretCipher, format_rfc3339, new_id,
};
use kbots_db::models::LlmProviderRow;
use kbots_db::repos::{self, CreateLlmProviderParams, UpdateLlmProviderParams};
use kbots_harness::{
    DEFAULT_CHATGPT_MODEL, DeviceAuthPollOutcome, ProviderProbeResult, ResolvedLlmProvider,
    base_url_origin, decrypt_typed_secrets, encrypt_typed_secrets, normalize_base_url,
    probe_openai_compatible, resolve_workspace_provider,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use utoipa::ToSchema;

use crate::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};

const MAX_PENDING_DEVICE_AUTH_SESSIONS: usize = 64;

fn require_owner(auth: &AuthContext) -> ApiResult<()> {
    if !auth.is_owner() {
        return Err(ApiError::forbidden(
            "only workspace owners may manage LLM providers",
        ));
    }
    Ok(())
}

#[derive(Debug, Serialize, Deserialize)]
struct PendingDeviceAuthSecrets {
    device_auth_id: String,
    user_code: String,
}

struct PendingDeviceAuthSession {
    workspace_id: String,
    provider_id: Option<String>,
    explicit_name: Option<String>,
    default_model: Option<String>,
    is_default: Option<bool>,
    encrypted_payload: Vec<u8>,
    interval_secs: u64,
    last_polled_at: Option<Instant>,
    expires_at: DateTime<Utc>,
}

/// Server-side encrypted store for in-flight OpenAI OAuth Device-Code authorization flows.
#[derive(Default)]
pub struct DeviceAuthSessionStore {
    sessions: Mutex<HashMap<String, PendingDeviceAuthSession>>,
}

impl DeviceAuthSessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    async fn insert(&self, session_id: String, session: PendingDeviceAuthSession) {
        let now = Utc::now();
        let mut guard = self.sessions.lock().await;
        guard.retain(|_, s| s.expires_at > now);
        while guard.len() >= MAX_PENDING_DEVICE_AUTH_SESSIONS {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, s)| s.expires_at)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            } else {
                break;
            }
        }
        guard.insert(session_id, session);
    }
}

/// Strictly redacted workspace LLM provider representation exposed over REST & OpenAPI.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LlmProviderResponse {
    pub id: String,
    pub workspace_id: String,
    pub kind: LlmProviderKind,
    pub name: String,
    pub is_default: bool,
    pub enabled: bool,
    pub base_url: Option<String>,
    pub api_mode: Option<OpenAiApiMode>,
    pub default_model: Option<String>,
    pub has_api_key: bool,
    pub has_custom_headers: bool,
    pub custom_header_keys: Vec<String>,
    pub oauth_connected: bool,
    pub oauth_account_id: Option<String>,
    pub oauth_email: Option<String>,
    pub oauth_plan_type: Option<String>,
    pub oauth_expires_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl LlmProviderResponse {
    pub fn from_row(row: &LlmProviderRow, cipher: &SecretCipher) -> Self {
        let kind = LlmProviderKind::parse(&row.kind).unwrap_or(LlmProviderKind::OpenAiCompatible);
        match kind {
            LlmProviderKind::OpenAiCompatible => {
                let cfg: Option<OpenAiCompatibleConfig> =
                    serde_json::from_str(&row.config_json).ok();
                let secrets: Option<OpenAiCompatibleSecrets> = row
                    .encrypted_secrets_blob
                    .as_deref()
                    .and_then(|b| decrypt_typed_secrets(cipher, b).ok());
                let has_api_key = secrets
                    .as_ref()
                    .and_then(|s| s.api_key.as_deref())
                    .is_some_and(|s| !s.trim().is_empty());
                let custom_header_keys: Vec<String> = secrets
                    .as_ref()
                    .map(|s| s.custom_headers.keys().cloned().collect())
                    .unwrap_or_default();
                let has_custom_headers = !custom_header_keys.is_empty();

                Self {
                    id: row.id.clone(),
                    workspace_id: row.workspace_id.clone(),
                    kind,
                    name: row.name.clone(),
                    is_default: row.is_default != 0,
                    enabled: row.enabled != 0,
                    base_url: cfg.as_ref().map(|c| c.base_url.clone()),
                    api_mode: cfg.as_ref().map(|c| c.api_mode),
                    default_model: cfg.and_then(|c| c.default_model),
                    has_api_key,
                    has_custom_headers,
                    custom_header_keys,
                    oauth_connected: false,
                    oauth_account_id: None,
                    oauth_email: None,
                    oauth_plan_type: None,
                    oauth_expires_at: None,
                    created_at: row.created_at.clone(),
                    updated_at: row.updated_at.clone(),
                }
            }
            LlmProviderKind::OpenAiOAuth => {
                let cfg: OpenAiOAuthConfig =
                    serde_json::from_str(&row.config_json).unwrap_or_default();
                let secrets: Option<OpenAiOAuthSecrets> = row
                    .encrypted_secrets_blob
                    .as_deref()
                    .and_then(|b| decrypt_typed_secrets(cipher, b).ok());
                let oauth_connected = secrets
                    .as_ref()
                    .is_some_and(|s| !s.access_token.trim().is_empty());
                let oauth_expires_at = secrets
                    .as_ref()
                    .and_then(|s| s.expires_at)
                    .and_then(|ts| DateTime::from_timestamp(ts, 0).map(format_rfc3339));

                Self {
                    id: row.id.clone(),
                    workspace_id: row.workspace_id.clone(),
                    kind,
                    name: row.name.clone(),
                    is_default: row.is_default != 0,
                    enabled: row.enabled != 0,
                    base_url: None,
                    api_mode: None,
                    default_model: cfg.default_model,
                    has_api_key: false,
                    has_custom_headers: false,
                    custom_header_keys: Vec::new(),
                    oauth_connected,
                    oauth_account_id: secrets
                        .as_ref()
                        .and_then(|s| s.account_id.clone())
                        .or(cfg.account_id),
                    oauth_email: secrets.as_ref().and_then(|s| s.email.clone()).or(cfg.email),
                    oauth_plan_type: secrets
                        .as_ref()
                        .and_then(|s| s.plan_type.clone())
                        .or(cfg.plan_type),
                    oauth_expires_at,
                    created_at: row.created_at.clone(),
                    updated_at: row.updated_at.clone(),
                }
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateLlmProviderRequest {
    pub kind: LlmProviderKind,
    pub name: String,
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_mode: OpenAiApiMode,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub custom_headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateLlmProviderRequest {
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub api_mode: Option<OpenAiApiMode>,
    pub default_model: Option<String>,
    pub api_key: Option<String>,
    pub custom_headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub clear_api_key: bool,
    #[serde(default)]
    pub clear_custom_headers: bool,
    pub is_default: Option<bool>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct DiscoverModelsRequest {
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub use_default: bool,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_mode: Option<OpenAiApiMode>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub custom_headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub clear_api_key: bool,
    #[serde(default)]
    pub clear_custom_headers: bool,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct StartDeviceAuthRequest {
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub is_default: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StartDeviceAuthResponse {
    pub session_id: String,
    pub verification_uri: String,
    pub user_code: String,
    pub interval_secs: u64,
    pub expires_at: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct PollDeviceAuthRequest {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PollDeviceAuthResponse {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<LlmProviderResponse>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DisconnectProviderResponse {
    pub provider: LlmProviderResponse,
    pub warnings: Vec<String>,
}

fn clean_opt(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn clean_headers(raw: BTreeMap<String, String>) -> ApiResult<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for (k, v) in raw {
        let name = k.trim();
        if name.is_empty() {
            continue;
        }
        axum::http::HeaderName::from_bytes(name.as_bytes()).map_err(|e| {
            ApiError::bad_request(format!("invalid custom header name '{name}': {e}"))
        })?;
        axum::http::HeaderValue::from_str(&v).map_err(|e| {
            ApiError::bad_request(format!("invalid value for custom header '{name}': {e}"))
        })?;
        out.insert(name.to_string(), v);
    }
    Ok(out)
}

#[utoipa::path(
    get,
    path = "/api/providers",
    tag = "providers",
    responses((status = 200, body = [LlmProviderResponse]))
)]
pub async fn list_providers(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<LlmProviderResponse>>> {
    let rows = repos::list_llm_providers(&state.db, &auth.workspace_id).await?;
    Ok(Json(
        rows.iter()
            .map(|r| LlmProviderResponse::from_row(r, &state.cipher))
            .collect(),
    ))
}

#[utoipa::path(
    post,
    path = "/api/providers",
    tag = "providers",
    request_body = CreateLlmProviderRequest,
    responses((status = 201, body = LlmProviderResponse), (status = 400), (status = 403))
)]
pub async fn create_provider(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Json(req): Json<CreateLlmProviderRequest>,
) -> ApiResult<(StatusCode, Json<LlmProviderResponse>)> {
    require_owner(&auth)?;

    if req.kind == LlmProviderKind::OpenAiOAuth {
        return Err(ApiError::bad_request(
            "openai_oauth providers must be created using the Device Code sign-in flow (/api/providers/openai-oauth/device/start)",
        ));
    }

    let name = req.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("provider name is required"));
    }

    let raw_url = req
        .base_url
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("base_url is required for openai_compatible"))?;
    let base_url = normalize_base_url(raw_url)?;

    let cfg = OpenAiCompatibleConfig {
        base_url,
        api_mode: req.api_mode,
        default_model: clean_opt(req.default_model),
    };
    let cfg_json = serde_json::to_string(&cfg).map_err(|e| ApiError::internal(e.to_string()))?;

    let secrets = OpenAiCompatibleSecrets {
        api_key: clean_opt(req.api_key),
        custom_headers: clean_headers(req.custom_headers.unwrap_or_default())?,
    };
    let encrypted_blob = if secrets.api_key.is_some() || !secrets.custom_headers.is_empty() {
        Some(encrypt_typed_secrets(&state.cipher, &secrets)?)
    } else {
        None
    };

    let row = repos::create_llm_provider(
        &state.db,
        CreateLlmProviderParams {
            workspace_id: &auth.workspace_id,
            kind: req.kind.as_str(),
            name,
            config_json: &cfg_json,
            encrypted_secrets_blob: encrypted_blob.as_deref(),
            is_default: req.is_default,
            enabled: req.enabled,
        },
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(LlmProviderResponse::from_row(&row, &state.cipher)),
    ))
}

#[utoipa::path(
    put,
    path = "/api/providers/{id}",
    tag = "providers",
    params(("id" = String, Path, description = "Provider ID")),
    request_body = UpdateLlmProviderRequest,
    responses((status = 200, body = LlmProviderResponse), (status = 400), (status = 403), (status = 404))
)]
pub async fn update_provider(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
    Json(req): Json<UpdateLlmProviderRequest>,
) -> ApiResult<Json<LlmProviderResponse>> {
    require_owner(&auth)?;

    let existing = repos::get_llm_provider(&state.db, &auth.workspace_id, &id).await?;
    let kind = LlmProviderKind::parse(&existing.kind)
        .ok_or_else(|| ApiError::internal("corrupt provider kind"))?;

    let name_trimmed = req.name.as_deref().map(str::trim).map(ToOwned::to_owned);
    if let Some(ref n) = name_trimmed
        && n.is_empty()
    {
        return Err(ApiError::bad_request("provider name cannot be empty"));
    }

    match kind {
        LlmProviderKind::OpenAiCompatible => {
            let old_cfg: OpenAiCompatibleConfig = serde_json::from_str(&existing.config_json)
                .map_err(|e| ApiError::internal(e.to_string()))?;
            let new_base_url = match req.base_url.as_deref() {
                Some(u) => normalize_base_url(u)?,
                None => old_cfg.base_url.clone(),
            };
            let new_cfg = OpenAiCompatibleConfig {
                base_url: new_base_url.clone(),
                api_mode: req.api_mode.unwrap_or(old_cfg.api_mode),
                default_model: match req.default_model {
                    Some(m) => clean_opt(Some(m)),
                    None => old_cfg.default_model,
                },
            };
            let cfg_json =
                serde_json::to_string(&new_cfg).map_err(|e| ApiError::internal(e.to_string()))?;

            // ADR-004 guardrail: changing base_url origin clears stored secrets unless
            // new secrets are explicitly supplied in the same update request.
            let origin_changed =
                base_url_origin(&old_cfg.base_url) != base_url_origin(&new_base_url);
            let new_api_key_given = clean_opt(req.api_key);
            let new_headers_given = req.custom_headers.map(clean_headers).transpose()?;

            let new_secrets = if origin_changed {
                OpenAiCompatibleSecrets {
                    api_key: if req.clear_api_key {
                        None
                    } else {
                        new_api_key_given
                    },
                    custom_headers: if req.clear_custom_headers {
                        BTreeMap::new()
                    } else {
                        new_headers_given.unwrap_or_default()
                    },
                }
            } else {
                let mut existing_secrets: OpenAiCompatibleSecrets = existing
                    .encrypted_secrets_blob
                    .as_deref()
                    .and_then(|b| decrypt_typed_secrets(&state.cipher, b).ok())
                    .unwrap_or_default();

                if req.clear_api_key {
                    existing_secrets.api_key = None;
                } else if let Some(k) = new_api_key_given {
                    existing_secrets.api_key = Some(k);
                }

                if req.clear_custom_headers {
                    existing_secrets.custom_headers.clear();
                } else if let Some(h) = new_headers_given {
                    existing_secrets.custom_headers = h;
                }
                existing_secrets
            };

            let encrypted_blob =
                if new_secrets.api_key.is_some() || !new_secrets.custom_headers.is_empty() {
                    Some(encrypt_typed_secrets(&state.cipher, &new_secrets)?)
                } else {
                    None
                };

            let updated = repos::update_llm_provider(
                &state.db,
                &auth.workspace_id,
                &id,
                UpdateLlmProviderParams {
                    name: name_trimmed.as_deref(),
                    config_json: Some(&cfg_json),
                    encrypted_secrets_blob: Some(encrypted_blob.as_deref()),
                    is_default: req.is_default,
                    enabled: req.enabled,
                },
            )
            .await?;

            Ok(Json(LlmProviderResponse::from_row(&updated, &state.cipher)))
        }
        LlmProviderKind::OpenAiOAuth => {
            let mut cfg: OpenAiOAuthConfig =
                serde_json::from_str(&existing.config_json).unwrap_or_default();
            if let Some(m) = req.default_model {
                cfg.default_model = clean_opt(Some(m));
            }
            let cfg_json =
                serde_json::to_string(&cfg).map_err(|e| ApiError::internal(e.to_string()))?;
            let updated = repos::update_llm_provider(
                &state.db,
                &auth.workspace_id,
                &id,
                UpdateLlmProviderParams {
                    name: name_trimmed.as_deref(),
                    config_json: Some(&cfg_json),
                    encrypted_secrets_blob: None,
                    is_default: req.is_default,
                    enabled: req.enabled,
                },
            )
            .await?;
            Ok(Json(LlmProviderResponse::from_row(&updated, &state.cipher)))
        }
    }
}

#[utoipa::path(
    delete,
    path = "/api/providers/{id}",
    tag = "providers",
    params(("id" = String, Path, description = "Provider ID")),
    responses((status = 204), (status = 403), (status = 404))
)]
pub async fn delete_provider(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    require_owner(&auth)?;
    state.oauth.forget_provider(&auth.workspace_id, &id);
    repos::delete_llm_provider(&state.db, &auth.workspace_id, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/providers/{id}/probe",
    tag = "providers",
    params(("id" = String, Path, description = "Provider ID")),
    responses((status = 200, body = ProviderProbeResult), (status = 403), (status = 404))
)]
pub async fn probe_provider(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<Json<ProviderProbeResult>> {
    require_owner(&auth)?;
    let row = repos::get_llm_provider(&state.db, &auth.workspace_id, &id).await?;
    let kind = LlmProviderKind::parse(&row.kind)
        .ok_or_else(|| ApiError::internal("corrupt provider kind"))?;

    let result = match kind {
        LlmProviderKind::OpenAiCompatible => {
            let cfg: OpenAiCompatibleConfig = serde_json::from_str(&row.config_json)
                .map_err(|e| ApiError::internal(e.to_string()))?;
            let secrets: OpenAiCompatibleSecrets = row
                .encrypted_secrets_blob
                .as_deref()
                .and_then(|b| decrypt_typed_secrets(&state.cipher, b).ok())
                .unwrap_or_default();
            probe_openai_compatible(&cfg, &secrets, None).await?
        }
        LlmProviderKind::OpenAiOAuth => {
            let cipher = Arc::new(state.cipher.clone());
            state
                .oauth
                .probe_oauth_provider(&state.db, &cipher, &auth.workspace_id, &row.id)
                .await?
        }
    };
    Ok(Json(result))
}

#[utoipa::path(
    post,
    path = "/api/providers/discover-models",
    tag = "providers",
    request_body = DiscoverModelsRequest,
    responses(
        (status = 200, body = ProviderProbeResult),
        (status = 400),
        (status = 403),
        (status = 404)
    )
)]
pub async fn discover_provider_models(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Json(req): Json<DiscoverModelsRequest>,
) -> ApiResult<Json<ProviderProbeResult>> {
    let has_override_fields = clean_opt(req.base_url.clone()).is_some()
        || req.api_mode.is_some()
        || clean_opt(req.api_key.clone()).is_some()
        || req.custom_headers.is_some()
        || req.clear_api_key
        || req.clear_custom_headers;

    if has_override_fields {
        require_owner(&auth)?;
    }

    if let Some(pid) = clean_opt(req.provider_id) {
        let row = repos::get_llm_provider(&state.db, &auth.workspace_id, &pid).await?;
        if !auth.is_owner() && row.enabled == 0 {
            return Err(ApiError::bad_request(format!(
                "LLM provider '{}' is disabled",
                row.name
            )));
        }
        let kind = LlmProviderKind::parse(&row.kind)
            .ok_or_else(|| ApiError::internal("corrupt provider kind"))?;

        let result = match kind {
            LlmProviderKind::OpenAiOAuth => {
                let cipher = Arc::new(state.cipher.clone());
                state
                    .oauth
                    .probe_oauth_provider(&state.db, &cipher, &auth.workspace_id, &row.id)
                    .await?
            }
            LlmProviderKind::OpenAiCompatible => {
                let old_cfg: OpenAiCompatibleConfig = serde_json::from_str(&row.config_json)
                    .map_err(|e| ApiError::internal(e.to_string()))?;
                let base_url = match clean_opt(req.base_url) {
                    Some(u) => normalize_base_url(&u)?,
                    None => old_cfg.base_url.clone(),
                };
                let cfg = OpenAiCompatibleConfig {
                    base_url: base_url.clone(),
                    api_mode: req.api_mode.unwrap_or(old_cfg.api_mode),
                    default_model: old_cfg.default_model,
                };

                // ADR-004 guardrail: changing base_url origin never reuses stored secrets
                // from the original endpoint.
                let origin_changed =
                    base_url_origin(&old_cfg.base_url) != base_url_origin(&base_url);
                let new_api_key_given = clean_opt(req.api_key);
                let new_headers_given = req.custom_headers.map(clean_headers).transpose()?;

                let secrets = if origin_changed {
                    OpenAiCompatibleSecrets {
                        api_key: if req.clear_api_key {
                            None
                        } else {
                            new_api_key_given
                        },
                        custom_headers: if req.clear_custom_headers {
                            BTreeMap::new()
                        } else {
                            new_headers_given.unwrap_or_default()
                        },
                    }
                } else {
                    let mut existing_secrets: OpenAiCompatibleSecrets = row
                        .encrypted_secrets_blob
                        .as_deref()
                        .and_then(|b| decrypt_typed_secrets(&state.cipher, b).ok())
                        .unwrap_or_default();

                    if req.clear_api_key {
                        existing_secrets.api_key = None;
                    } else if let Some(k) = new_api_key_given {
                        existing_secrets.api_key = Some(k);
                    }

                    if req.clear_custom_headers {
                        existing_secrets.custom_headers.clear();
                    } else if let Some(h) = new_headers_given {
                        existing_secrets.custom_headers = h;
                    }
                    existing_secrets
                };

                probe_openai_compatible(&cfg, &secrets, None).await?
            }
        };
        return Ok(Json(result));
    }

    if req.use_default && !has_override_fields {
        let resolved =
            match resolve_workspace_provider(&state.db, &state.cipher, &auth.workspace_id, None)
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    return Ok(Json(ProviderProbeResult {
                        ok: false,
                        models: Vec::new(),
                        message: e.to_string(),
                    }));
                }
            };

        let result = match resolved {
            ResolvedLlmProvider::OpenAiCompatible {
                config, secrets, ..
            } => probe_openai_compatible(&config, &secrets, None).await?,
            ResolvedLlmProvider::OpenAiOAuth {
                provider_id,
                workspace_id,
                ..
            } => {
                let cipher = Arc::new(state.cipher.clone());
                state
                    .oauth
                    .probe_oauth_provider(&state.db, &cipher, &workspace_id, &provider_id)
                    .await?
            }
        };
        return Ok(Json(result));
    }

    require_owner(&auth)?;

    let raw_url = clean_opt(req.base_url).ok_or_else(|| {
        ApiError::bad_request("base_url is required when provider_id is not provided")
    })?;
    let base_url = normalize_base_url(&raw_url)?;
    let cfg = OpenAiCompatibleConfig {
        base_url,
        api_mode: req.api_mode.unwrap_or_default(),
        default_model: None,
    };
    let secrets = OpenAiCompatibleSecrets {
        api_key: clean_opt(req.api_key),
        custom_headers: clean_headers(req.custom_headers.unwrap_or_default())?,
    };
    let result = probe_openai_compatible(&cfg, &secrets, None).await?;
    Ok(Json(result))
}

#[utoipa::path(
    post,
    path = "/api/providers/openai-oauth/device/start",
    tag = "providers",
    request_body = StartDeviceAuthRequest,
    responses((status = 200, body = StartDeviceAuthResponse), (status = 400), (status = 403), (status = 404))
)]
pub async fn start_openai_oauth_device(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Json(req): Json<StartDeviceAuthRequest>,
) -> ApiResult<Json<StartDeviceAuthResponse>> {
    require_owner(&auth)?;

    if let Some(ref pid) = req.provider_id {
        let existing = repos::get_llm_provider(&state.db, &auth.workspace_id, pid).await?;
        if LlmProviderKind::parse(&existing.kind) != Some(LlmProviderKind::OpenAiOAuth) {
            return Err(ApiError::bad_request(
                "provider_id does not reference an openai_oauth provider",
            ));
        }
    }

    let started = state.oauth.start_device_auth().await?;
    let payload = PendingDeviceAuthSecrets {
        device_auth_id: started.device_auth_id,
        user_code: started.user_code.clone(),
    };
    let encrypted_payload = encrypt_typed_secrets(&state.cipher, &payload)?;
    let session_id = format!("oauthdev_{}", new_id());

    state
        .device_auth_sessions
        .insert(
            session_id.clone(),
            PendingDeviceAuthSession {
                workspace_id: auth.workspace_id,
                provider_id: clean_opt(req.provider_id),
                explicit_name: clean_opt(req.name),
                default_model: clean_opt(req.default_model),
                is_default: req.is_default,
                encrypted_payload,
                interval_secs: started.interval_secs,
                last_polled_at: None,
                expires_at: started.expires_at,
            },
        )
        .await;

    Ok(Json(StartDeviceAuthResponse {
        session_id,
        verification_uri: started.verification_uri,
        user_code: started.user_code,
        interval_secs: started.interval_secs,
        expires_at: format_rfc3339(started.expires_at),
    }))
}

#[utoipa::path(
    post,
    path = "/api/providers/openai-oauth/device/poll",
    tag = "providers",
    request_body = PollDeviceAuthRequest,
    responses((status = 200, body = PollDeviceAuthResponse), (status = 403), (status = 404))
)]
pub async fn poll_openai_oauth_device(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Json(req): Json<PollDeviceAuthRequest>,
) -> ApiResult<Json<PollDeviceAuthResponse>> {
    require_owner(&auth)?;

    let (provider_id, explicit_name, default_model, is_default, encrypted_payload) = {
        let mut guard = state.device_auth_sessions.sessions.lock().await;
        let Some(entry) = guard.get_mut(&req.session_id) else {
            return Ok(Json(PollDeviceAuthResponse {
                status: "expired".to_string(),
                retry_after_secs: None,
                provider: None,
            }));
        };
        if entry.workspace_id != auth.workspace_id {
            return Err(ApiError::not_found(
                "device authorization session not found",
            ));
        }
        if Utc::now() >= entry.expires_at {
            guard.remove(&req.session_id);
            return Ok(Json(PollDeviceAuthResponse {
                status: "expired".to_string(),
                retry_after_secs: None,
                provider: None,
            }));
        }
        if let Some(last) = entry.last_polled_at {
            let elapsed = last.elapsed().as_secs();
            if elapsed < entry.interval_secs {
                return Ok(Json(PollDeviceAuthResponse {
                    status: "pending".to_string(),
                    retry_after_secs: Some(entry.interval_secs - elapsed),
                    provider: None,
                }));
            }
        }
        entry.last_polled_at = Some(Instant::now());
        (
            entry.provider_id.clone(),
            entry.explicit_name.clone(),
            entry.default_model.clone(),
            entry.is_default,
            entry.encrypted_payload.clone(),
        )
    };

    let secrets_pair: PendingDeviceAuthSecrets =
        decrypt_typed_secrets(&state.cipher, &encrypted_payload)?;
    let outcome = state
        .oauth
        .poll_device_auth(&secrets_pair.device_auth_id, &secrets_pair.user_code)
        .await?;

    match outcome {
        DeviceAuthPollOutcome::Pending => Ok(Json(PollDeviceAuthResponse {
            status: "pending".to_string(),
            retry_after_secs: None,
            provider: None,
        })),
        DeviceAuthPollOutcome::Authorized(oauth_secrets) => {
            state
                .device_auth_sessions
                .sessions
                .lock()
                .await
                .remove(&req.session_id);

            let blob = encrypt_typed_secrets(&state.cipher, &oauth_secrets)?;
            let row = if let Some(pid) = provider_id {
                let existing = repos::get_llm_provider(&state.db, &auth.workspace_id, &pid).await?;
                let existing_cfg: OpenAiOAuthConfig =
                    serde_json::from_str(&existing.config_json).unwrap_or_default();
                let new_cfg = OpenAiOAuthConfig {
                    default_model: default_model.or(existing_cfg.default_model),
                    account_id: oauth_secrets.account_id.clone(),
                    email: oauth_secrets.email.clone(),
                    plan_type: oauth_secrets.plan_type.clone(),
                };
                let cfg_json = serde_json::to_string(&new_cfg)
                    .map_err(|e| ApiError::internal(e.to_string()))?;
                let updated = repos::update_llm_provider(
                    &state.db,
                    &auth.workspace_id,
                    &pid,
                    UpdateLlmProviderParams {
                        name: explicit_name.as_deref(),
                        config_json: Some(&cfg_json),
                        encrypted_secrets_blob: Some(Some(&blob)),
                        is_default,
                        enabled: Some(true),
                    },
                )
                .await?;
                state.oauth.forget_provider(&auth.workspace_id, &pid);
                updated
            } else {
                let existing_providers =
                    repos::list_llm_providers(&state.db, &auth.workspace_id).await?;
                let name = match explicit_name {
                    Some(n) => n,
                    None => pick_unique_oauth_name(&existing_providers),
                };
                let new_cfg = OpenAiOAuthConfig {
                    default_model: default_model
                        .or_else(|| Some(DEFAULT_CHATGPT_MODEL.to_string())),
                    account_id: oauth_secrets.account_id.clone(),
                    email: oauth_secrets.email.clone(),
                    plan_type: oauth_secrets.plan_type.clone(),
                };
                let cfg_json = serde_json::to_string(&new_cfg)
                    .map_err(|e| ApiError::internal(e.to_string()))?;
                repos::create_llm_provider(
                    &state.db,
                    CreateLlmProviderParams {
                        workspace_id: &auth.workspace_id,
                        kind: LlmProviderKind::OpenAiOAuth.as_str(),
                        name: &name,
                        config_json: &cfg_json,
                        encrypted_secrets_blob: Some(&blob),
                        is_default: is_default.unwrap_or(existing_providers.is_empty()),
                        enabled: true,
                    },
                )
                .await?
            };

            Ok(Json(PollDeviceAuthResponse {
                status: "connected".to_string(),
                retry_after_secs: None,
                provider: Some(LlmProviderResponse::from_row(&row, &state.cipher)),
            }))
        }
    }
}

fn pick_unique_oauth_name(existing: &[LlmProviderRow]) -> String {
    let base = "OpenAI ChatGPT".to_string();
    if !existing.iter().any(|p| p.name == base) {
        return base;
    }
    for idx in 2usize.. {
        let candidate = format!("{base} ({idx})");
        if !existing.iter().any(|p| p.name == candidate) {
            return candidate;
        }
    }
    unreachable!()
}

#[utoipa::path(
    post,
    path = "/api/providers/{id}/disconnect",
    tag = "providers",
    params(("id" = String, Path, description = "Provider ID")),
    responses((status = 200, body = DisconnectProviderResponse), (status = 400), (status = 403), (status = 404))
)]
pub async fn disconnect_provider(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> ApiResult<Json<DisconnectProviderResponse>> {
    require_owner(&auth)?;
    let cipher = Arc::new(state.cipher.clone());
    let warnings = state
        .oauth
        .revoke_and_disconnect(&state.db, &cipher, &auth.workspace_id, &id)
        .await?;
    let row = repos::get_llm_provider(&state.db, &auth.workspace_id, &id).await?;
    Ok(Json(DisconnectProviderResponse {
        provider: LlmProviderResponse::from_row(&row, &state.cipher),
        warnings,
    }))
}
