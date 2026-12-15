use std::collections::BTreeMap;

use kbots_core::{
    CoreError, LlmProviderKind, OpenAiApiMode, OpenAiCompatibleConfig, OpenAiCompatibleSecrets,
    OpenAiOAuthConfig, Result, SecretCipher,
};
use kbots_db::DbPool;
use kbots_db::models::LlmProviderRow;
use kbots_db::repos;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use rig::error::ProviderError;
use rig::http_client::DynHttpClient;
use rig::providers::openai::wire::Auth;
use rig::providers::openai::{OpenAI, OpenAIConfig, Route};
use rig::rig_reqwest::ReqwestClient;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Decrypts an encrypted JSON blob into a strongly-typed secrets struct.
pub fn decrypt_typed_secrets<T: DeserializeOwned>(cipher: &SecretCipher, blob: &[u8]) -> Result<T> {
    let val = cipher.decrypt_json(blob)?;
    serde_json::from_value(val)
        .map_err(|e| CoreError::Internal(format!("failed to decode decrypted secrets: {e}")))
}

/// Serializes and encrypts a typed secrets struct using `SecretCipher`.
pub fn encrypt_typed_secrets<T: Serialize>(cipher: &SecretCipher, secrets: &T) -> Result<Vec<u8>> {
    let val = serde_json::to_value(secrets)
        .map_err(|e| CoreError::Internal(format!("failed to encode secrets: {e}")))?;
    cipher.encrypt_json(&val)
}

/// Result of probing an LLM provider for connectivity, authentication, and models.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProviderProbeResult {
    pub ok: bool,
    pub models: Vec<String>,
    pub message: String,
}

/// Fully resolved LLM provider target ready to execute a Rig turn or probe.
#[derive(Debug, Clone)]
pub enum ResolvedLlmProvider {
    OpenAiCompatible {
        provider_id: Option<String>,
        name: String,
        config: OpenAiCompatibleConfig,
        secrets: OpenAiCompatibleSecrets,
    },
    OpenAiOAuth {
        provider_id: String,
        name: String,
        workspace_id: String,
        config: OpenAiOAuthConfig,
    },
}

impl ResolvedLlmProvider {
    pub fn provider_id(&self) -> Option<&str> {
        match self {
            Self::OpenAiCompatible { provider_id, .. } => provider_id.as_deref(),
            Self::OpenAiOAuth { provider_id, .. } => Some(provider_id.as_str()),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::OpenAiCompatible { name, .. } | Self::OpenAiOAuth { name, .. } => name,
        }
    }

    pub fn kind(&self) -> LlmProviderKind {
        match self {
            Self::OpenAiCompatible { .. } => LlmProviderKind::OpenAiCompatible,
            Self::OpenAiOAuth { .. } => LlmProviderKind::OpenAiOAuth,
        }
    }

    pub fn default_model(&self) -> Option<&str> {
        match self {
            Self::OpenAiCompatible { config, .. } => config.default_model.as_deref(),
            Self::OpenAiOAuth { config, .. } => config.default_model.as_deref(),
        }
    }
}

/// Validates and normalizes an OpenAI-compatible HTTP `base_url` without a trailing slash.
pub fn normalize_base_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(CoreError::InvalidInput(
            "base_url must not be empty".to_string(),
        ));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| CoreError::InvalidInput(format!("invalid base_url '{trimmed}': {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(CoreError::InvalidInput(format!(
            "base_url must use http or https with a valid host: '{trimmed}'"
        )));
    }
    Ok(trimmed.to_string())
}

/// Returns `(scheme, host, port)` for ADR-004 URL-origin comparisons.
pub fn base_url_origin(raw: &str) -> Option<(String, String, u16)> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed.port_or_known_default()?;
    Some((parsed.scheme().to_ascii_lowercase(), host, port))
}

/// Decodes a workspace `llm_providers` DB row and decrypts any stored secrets.
pub fn decode_provider_row(
    cipher: &SecretCipher,
    row: &LlmProviderRow,
) -> Result<ResolvedLlmProvider> {
    let kind = LlmProviderKind::parse(&row.kind).ok_or_else(|| {
        CoreError::Internal(format!("unsupported llm_provider kind '{}'", row.kind))
    })?;
    match kind {
        LlmProviderKind::OpenAiCompatible => {
            let mut config: OpenAiCompatibleConfig = serde_json::from_str(&row.config_json)
                .map_err(|e| {
                    CoreError::Internal(format!("invalid openai_compatible config_json: {e}"))
                })?;
            config.base_url = normalize_base_url(&config.base_url)?;
            let secrets: OpenAiCompatibleSecrets = match &row.encrypted_secrets_blob {
                Some(blob) => decrypt_typed_secrets(cipher, blob)?,
                None => OpenAiCompatibleSecrets::default(),
            };
            Ok(ResolvedLlmProvider::OpenAiCompatible {
                provider_id: Some(row.id.clone()),
                name: row.name.clone(),
                config,
                secrets,
            })
        }
        LlmProviderKind::OpenAiOAuth => {
            let config: OpenAiOAuthConfig =
                serde_json::from_str(&row.config_json).unwrap_or_default();
            Ok(ResolvedLlmProvider::OpenAiOAuth {
                provider_id: row.id.clone(),
                name: row.name.clone(),
                workspace_id: row.workspace_id.clone(),
                config,
            })
        }
    }
}

/// Resolves an LLM provider for a workspace turn using the canonical 4-step priority order:
/// 1. Explicit `requested_provider_id` from bot config (must belong to `workspace_id` and be enabled);
/// 2. Enabled workspace default provider (`is_default = 1`, or earliest enabled provider);
/// 3. Server environment fallback (`KBOTS_LLM_BASE_URL`, `KBOTS_LLM_API_KEY`/`OPENAI_API_KEY`, `KBOTS_LLM_API_MODE`, `KBOTS_LLM_MODEL`);
/// 4. Actionable configuration error directing operators to System Settings -> LLM Providers.
pub async fn resolve_workspace_provider(
    db: &DbPool,
    cipher: &SecretCipher,
    workspace_id: &str,
    requested_provider_id: Option<&str>,
) -> Result<ResolvedLlmProvider> {
    if let Some(pid) = requested_provider_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let row = repos::get_llm_provider(db, workspace_id, pid)
            .await
            .map_err(|e| match e {
                CoreError::NotFound(_) => CoreError::InvalidInput(format!(
                    "Configured LLM provider '{pid}' was not found in this workspace. Select another provider in Bot Settings or configure one in System Settings -> LLM Providers."
                )),
                other => other,
            })?;
        if row.enabled == 0 {
            return Err(CoreError::InvalidInput(format!(
                "LLM provider '{}' is disabled. Enable it in System Settings -> LLM Providers.",
                row.name
            )));
        }
        return decode_provider_row(cipher, &row);
    }

    if let Some(row) = repos::get_default_llm_provider(db, workspace_id).await? {
        return decode_provider_row(cipher, &row);
    }

    if let Some(env_provider) = env_fallback_provider()? {
        return Ok(env_provider);
    }

    Err(CoreError::InvalidInput(
        "No LLM provider configured for this workspace. Configure an OpenAI-compatible or OpenAI OAuth provider in System Settings -> LLM Providers."
            .to_string(),
    ))
}

fn env_fallback_provider() -> Result<Option<ResolvedLlmProvider>> {
    let base_url_env = std::env::var("KBOTS_LLM_BASE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let api_key_env = std::env::var("KBOTS_LLM_API_KEY")
        .or_else(|_| std::env::var("OPENAI_API_KEY"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if base_url_env.is_none() && api_key_env.is_none() {
        return Ok(None);
    }

    let base_url = normalize_base_url(
        base_url_env
            .as_deref()
            .unwrap_or("https://api.openai.com/v1"),
    )?;
    let api_mode = match std::env::var("KBOTS_LLM_API_MODE")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("responses") => OpenAiApiMode::Responses,
        Some("chat") | None | Some("") => OpenAiApiMode::Chat,
        Some(other) => {
            tracing::warn!(
                target: "kbots_harness::provider",
                api_mode = other,
                "unrecognized KBOTS_LLM_API_MODE value; defaulting to chat"
            );
            OpenAiApiMode::Chat
        }
    };
    let default_model = std::env::var("KBOTS_LLM_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    Ok(Some(ResolvedLlmProvider::OpenAiCompatible {
        provider_id: None,
        name: "Environment (KBOTS_LLM)".to_string(),
        config: OpenAiCompatibleConfig {
            base_url,
            api_mode,
            default_model,
        },
        secrets: OpenAiCompatibleSecrets {
            api_key: api_key_env,
            custom_headers: BTreeMap::new(),
        },
    }))
}

/// Validates and builds a `DynHttpClient` carrying any encrypted custom HTTP headers.
pub fn build_http_client_with_headers(
    custom_headers: &BTreeMap<String, String>,
) -> Result<DynHttpClient> {
    if custom_headers.is_empty() {
        return Ok(rig::rig_reqwest::shared());
    }
    let mut header_map = HeaderMap::new();
    for (raw_name, raw_value) in custom_headers {
        let name_trimmed = raw_name.trim();
        if name_trimmed.is_empty() {
            continue;
        }
        let name = HeaderName::from_bytes(name_trimmed.as_bytes()).map_err(|e| {
            CoreError::InvalidInput(format!("invalid custom header name '{name_trimmed}': {e}"))
        })?;
        let value = HeaderValue::from_str(raw_value).map_err(|e| {
            CoreError::InvalidInput(format!(
                "invalid value for custom header '{name_trimmed}': {e}"
            ))
        })?;
        header_map.insert(name, value);
    }
    let client = reqwest::Client::builder()
        .default_headers(header_map)
        .build()
        .map_err(|e| CoreError::Harness(format!("failed to build HTTP client: {e}")))?;
    Ok(DynHttpClient::new(ReqwestClient::from(client)))
}

/// Constructs an `OpenAI` client configured for any OpenAI-compatible HTTP endpoint
/// supporting Chat Completions (`Route::Chat`) or Responses (`Route::Responses`),
/// optional Bearer credentials (`Auth::OptionalBearer`), and custom headers.
pub fn build_openai_compatible_client(
    config: &OpenAiCompatibleConfig,
    secrets: &OpenAiCompatibleSecrets,
    api_mode_override: Option<OpenAiApiMode>,
    http_override: Option<DynHttpClient>,
) -> Result<OpenAI> {
    let base_url = normalize_base_url(&config.base_url)?;
    let http = match http_override {
        Some(h) => h,
        None => build_http_client_with_headers(&secrets.custom_headers)?,
    };
    let key = secrets
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();
    let effective_mode = api_mode_override.unwrap_or(config.api_mode);
    let route = match effective_mode {
        OpenAiApiMode::Chat => Route::Chat,
        OpenAiApiMode::Responses => Route::Responses,
    };
    Ok(OpenAIConfig::new(key)
        .with_base_url(base_url)
        .with_auth(Auth::OptionalBearer)
        .with_route(route)
        .connect(http))
}

fn is_auth_failure(err: &ProviderError) -> bool {
    match err {
        ProviderError::InvalidAuthentication(_) => true,
        ProviderError::ProviderResponse(resp) => {
            matches!(resp.status.map(|s| s.as_u16()), Some(401 | 403))
        }
        _ => false,
    }
}

fn is_unsupported_listing(err: &ProviderError) -> bool {
    match err {
        ProviderError::ProviderResponse(resp) => {
            matches!(resp.status.map(|s| s.as_u16()), Some(404 | 405 | 501))
        }
        _ => false,
    }
}

/// Probes an `openai_compatible` provider via `/models` (with fallback to `verify()`).
pub async fn probe_openai_compatible(
    config: &OpenAiCompatibleConfig,
    secrets: &OpenAiCompatibleSecrets,
    http_override: Option<DynHttpClient>,
) -> Result<ProviderProbeResult> {
    let client = build_openai_compatible_client(config, secrets, None, http_override)?;
    match client.list_models().await {
        Ok(list) => {
            let mut models: Vec<String> = list
                .data
                .into_iter()
                .map(|m| m.id.trim().to_string())
                .filter(|id| !id.is_empty())
                .collect();
            models.sort();
            models.dedup();
            let count = models.len();
            Ok(ProviderProbeResult {
                ok: true,
                models,
                message: format!(
                    "Connected to {} ({count} models available)",
                    config.base_url
                ),
            })
        }
        Err(err) if is_auth_failure(&err) => Ok(ProviderProbeResult {
            ok: false,
            models: Vec::new(),
            message: format!("Authentication rejected by {}: {err}", config.base_url),
        }),
        Err(err) if is_unsupported_listing(&err) => match client.verify().await {
            Ok(()) => {
                let models = config.default_model.iter().cloned().collect();
                Ok(ProviderProbeResult {
                    ok: true,
                    models,
                    message: format!(
                        "Connected to {} (model listing endpoint not exposed, credentials verified)",
                        config.base_url
                    ),
                })
            }
            Err(verify_err) => Ok(ProviderProbeResult {
                ok: false,
                models: Vec::new(),
                message: format!("Failed to verify {}: {verify_err}", config.base_url),
            }),
        },
        Err(err) => Ok(ProviderProbeResult {
            ok: false,
            models: Vec::new(),
            message: format!("Failed to reach {}: {err}", config.base_url),
        }),
    }
}
