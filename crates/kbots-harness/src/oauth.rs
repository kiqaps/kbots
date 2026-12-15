use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use bytes::Bytes;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use kbots_core::{
    CoreError, LlmProviderKind, OpenAiOAuthConfig, OpenAiOAuthSecrets, Result, SecretCipher,
};
use kbots_db::DbPool;
use kbots_db::repos;
use rig::catalog::ModelSpec;
use rig::client::chatgpt_models::account_models;
use rig::client::signed_in::{CredentialSource, SignedInModel};
use rig::error::BoxError;
use rig::http_client::{
    DynHttpClient, HttpClientExt, LazyBody, MultipartForm, Response as RigHttpResponse,
    StreamingResponse,
};
use rig::providers::auth::{AuthContext, AuthError, DeviceCodeHandler, StoreLock, TokenStore};
use rig::providers::chatgpt;
use rig::providers::chatgpt::auth::{AuthSource, Authenticator};
use rig::providers::registry::ProviderId;
use rig::rig_reqwest::ReqwestClient;
use rig::wasm_compat::WasmBoxedFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;

use crate::provider::{ProviderProbeResult, decrypt_typed_secrets, encrypt_typed_secrets};

pub const DEFAULT_OPENAI_AUTH_BASE: &str = "https://auth.openai.com";
pub const CHATGPT_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const CHATGPT_DEVICE_VERIFY_URL: &str = "https://auth.openai.com/codex/device";
pub const DEFAULT_CHATGPT_MODEL: &str = chatgpt::DEFAULT_MODEL;
const DEVICE_CODE_TTL_SECS: i64 = 15 * 60;
const DEFAULT_POLL_INTERVAL_SECS: u64 = 5;

/// Started OpenAI Device-Code authorization challenge details returned to callers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceAuthStart {
    pub device_auth_id: String,
    pub user_code: String,
    pub verification_uri: String,
    pub interval_secs: u64,
    pub expires_at: DateTime<Utc>,
}

/// Outcome of polling `deviceauth/token`.
#[derive(Debug, Clone)]
pub enum DeviceAuthPollOutcome {
    Pending,
    Authorized(OpenAiOAuthSecrets),
}

#[derive(Debug, Deserialize)]
struct RawDeviceCodeResponse {
    device_auth_id: String,
    #[serde(alias = "usercode")]
    user_code: String,
    #[serde(default)]
    interval: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct RawDeviceTokenResponse {
    authorization_code: String,
    code_verifier: String,
}

#[derive(Debug, Deserialize)]
struct RawOAuthTokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
}

/// Internal wire payload expected by Rig's `chatgpt::auth::Authenticator` inside `TokenStore`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct RigAuthRecord {
    access_token: Option<String>,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_at: Option<i64>,
    account_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct JwtProfile {
    pub expires_at: Option<i64>,
    pub account_id: Option<String>,
    pub email: Option<String>,
    pub plan_type: Option<String>,
}

/// Decodes unverified JWT payload claims (`exp`, `chatgpt_account_id`, `email`, `chatgpt_plan_type`).
pub fn extract_jwt_profile(token: Option<&str>) -> JwtProfile {
    let Some(tok) = token else {
        return JwtProfile::default();
    };
    let payload = tok.split('.').nth(1).unwrap_or_default();
    let Ok(bytes) = BASE64_URL_SAFE_NO_PAD.decode(payload.as_bytes()) else {
        return JwtProfile::default();
    };
    let Ok(claims) = serde_json::from_slice::<Value>(&bytes) else {
        return JwtProfile::default();
    };
    let expires_at = claims
        .get("exp")
        .and_then(|v| v.as_i64().or_else(|| v.as_u64().map(|u| u as i64)));
    let auth_obj = claims
        .get("https://api.openai.com/auth")
        .and_then(|v| v.as_object());
    let account_id = auth_obj
        .and_then(|m| m.get("chatgpt_account_id"))
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let plan_type = auth_obj
        .and_then(|m| m.get("chatgpt_plan_type"))
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let email = claims
        .get("email")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);

    JwtProfile {
        expires_at,
        account_id,
        email,
        plan_type,
    }
}

pub fn merge_jwt_claims_into_secrets(secrets: &mut OpenAiOAuthSecrets) {
    let id_prof = extract_jwt_profile(secrets.id_token.as_deref());
    let access_prof = extract_jwt_profile(Some(&secrets.access_token));
    if secrets.expires_at.is_none() {
        secrets.expires_at = access_prof.expires_at.or(id_prof.expires_at);
    }
    if secrets.account_id.is_none() {
        secrets.account_id = id_prof.account_id.or(access_prof.account_id);
    }
    if secrets.email.is_none() {
        secrets.email = id_prof.email.or(access_prof.email);
    }
    if secrets.plan_type.is_none() {
        secrets.plan_type = id_prof.plan_type.or(access_prof.plan_type);
    }
}

/// Rig [`TokenStore`] implementation backed by `kbots-db`'s `llm_providers` table
/// and `SecretCipher` AEAD encryption.
#[derive(Clone)]
pub struct SqliteEncryptedTokenStore {
    db: DbPool,
    cipher: Arc<SecretCipher>,
    workspace_id: String,
    provider_id: String,
    lock_mutex: Arc<AsyncMutex<()>>,
}

impl SqliteEncryptedTokenStore {
    pub fn new(
        db: DbPool,
        cipher: Arc<SecretCipher>,
        workspace_id: impl Into<String>,
        provider_id: impl Into<String>,
        lock_mutex: Arc<AsyncMutex<()>>,
    ) -> Self {
        Self {
            db,
            cipher,
            workspace_id: workspace_id.into(),
            provider_id: provider_id.into(),
            lock_mutex,
        }
    }
}

impl TokenStore for SqliteEncryptedTokenStore {
    fn load<'a>(
        &'a self,
        _key: &'a str,
    ) -> WasmBoxedFuture<'a, std::result::Result<Option<String>, BoxError>> {
        Box::pin(async move {
            let row = repos::get_llm_provider(&self.db, &self.workspace_id, &self.provider_id)
                .await
                .map_err(|e| Box::new(e) as BoxError)?;
            let Some(blob) = &row.encrypted_secrets_blob else {
                return Ok(None);
            };
            let secrets: OpenAiOAuthSecrets =
                decrypt_typed_secrets(&self.cipher, blob).map_err(|e| Box::new(e) as BoxError)?;
            let record = RigAuthRecord {
                access_token: Some(secrets.access_token),
                refresh_token: secrets.refresh_token,
                id_token: secrets.id_token,
                expires_at: secrets.expires_at,
                account_id: secrets.account_id,
            };
            let json = serde_json::to_string(&record).map_err(|e| Box::new(e) as BoxError)?;
            Ok(Some(json))
        })
    }

    fn save<'a>(
        &'a self,
        _key: &'a str,
        record: &'a str,
    ) -> WasmBoxedFuture<'a, std::result::Result<(), BoxError>> {
        Box::pin(async move {
            let parsed: RigAuthRecord =
                serde_json::from_str(record).map_err(|e| Box::new(e) as BoxError)?;
            let row = repos::get_llm_provider(&self.db, &self.workspace_id, &self.provider_id)
                .await
                .map_err(|e| Box::new(e) as BoxError)?;
            let existing_secrets: Option<OpenAiOAuthSecrets> = row
                .encrypted_secrets_blob
                .as_deref()
                .and_then(|b| decrypt_typed_secrets(&self.cipher, b).ok());

            let access_token = parsed.access_token.unwrap_or_default();
            let mut secrets = OpenAiOAuthSecrets {
                access_token,
                refresh_token: parsed.refresh_token.or_else(|| {
                    existing_secrets
                        .as_ref()
                        .and_then(|s| s.refresh_token.clone())
                }),
                id_token: parsed
                    .id_token
                    .or_else(|| existing_secrets.as_ref().and_then(|s| s.id_token.clone())),
                expires_at: parsed.expires_at,
                account_id: parsed
                    .account_id
                    .or_else(|| existing_secrets.as_ref().and_then(|s| s.account_id.clone())),
                email: existing_secrets.as_ref().and_then(|s| s.email.clone()),
                plan_type: existing_secrets.as_ref().and_then(|s| s.plan_type.clone()),
            };
            merge_jwt_claims_into_secrets(&mut secrets);

            let blob = encrypt_typed_secrets(&self.cipher, &secrets)
                .map_err(|e| Box::new(e) as BoxError)?;

            let mut cfg: OpenAiOAuthConfig =
                serde_json::from_str(&row.config_json).unwrap_or_default();
            cfg.account_id = secrets.account_id.clone();
            cfg.email = secrets.email.clone();
            cfg.plan_type = secrets.plan_type.clone();
            let cfg_json = serde_json::to_string(&cfg).map_err(|e| Box::new(e) as BoxError)?;

            repos::update_llm_provider_secrets(
                &self.db,
                &self.workspace_id,
                &self.provider_id,
                Some(&cfg_json),
                Some(&blob),
            )
            .await
            .map_err(|e| Box::new(e) as BoxError)?;
            Ok(())
        })
    }

    fn delete<'a>(
        &'a self,
        _key: &'a str,
    ) -> WasmBoxedFuture<'a, std::result::Result<(), BoxError>> {
        Box::pin(async move {
            repos::update_llm_provider_secrets(
                &self.db,
                &self.workspace_id,
                &self.provider_id,
                None,
                None,
            )
            .await
            .map_err(|e| Box::new(e) as BoxError)?;
            Ok(())
        })
    }

    fn lock<'a>(
        &'a self,
        _key: &'a str,
    ) -> WasmBoxedFuture<'a, std::result::Result<StoreLock, BoxError>> {
        Box::pin(async move {
            let guard = Arc::clone(&self.lock_mutex).lock_owned().await;
            Ok(StoreLock::new(guard))
        })
    }
}

/// Rig [`CredentialSource`] adapting `chatgpt::auth::Authenticator` with an optional
/// Codex API base URL override for local test mocks.
#[derive(Clone)]
pub struct KbotsChatGptCredentials {
    authenticator: Authenticator,
    codex_api_base_override: Option<String>,
}

impl CredentialSource for KbotsChatGptCredentials {
    fn auth_context(
        &self,
        http: &DynHttpClient,
    ) -> impl Future<Output = std::result::Result<AuthContext, AuthError>> + Send {
        let auth = self.authenticator.clone();
        let api_base = self.codex_api_base_override.clone();
        async move {
            let mut ctx = auth.auth_context(http).await?;
            if let Some(base) = api_base {
                ctx.api_base = Some(base);
            }
            Ok(ctx)
        }
    }
}

/// HTTP transport wrapper that rewrites OpenAI Auth / ChatGPT Codex base URLs
/// to local mock servers during automated testing without modifying Rig internals.
#[derive(Clone)]
pub struct UrlRewriteHttpClient {
    inner: ReqwestClient,
    rewrites: Vec<(String, String)>,
}

impl UrlRewriteHttpClient {
    pub fn new(rewrites: Vec<(String, String)>) -> Self {
        Self {
            inner: ReqwestClient::default(),
            rewrites,
        }
    }

    fn rewrite_req<B>(&self, req: http::Request<B>) -> http::Request<B> {
        let (mut parts, body) = req.into_parts();
        let original = parts.uri.to_string();
        for (from, to) in &self.rewrites {
            if let Some(rest) = original.strip_prefix(from.as_str()) {
                let target = format!("{}{rest}", to.trim_end_matches('/'));
                if let Ok(parsed) = target.parse::<http::Uri>() {
                    parts.uri = parsed;
                }
                break;
            }
        }
        http::Request::from_parts(parts, body)
    }
}

impl HttpClientExt for UrlRewriteHttpClient {
    fn send(
        &self,
        req: http::Request<Bytes>,
    ) -> impl Future<Output = rig::http_client::Result<RigHttpResponse<LazyBody>>> + Send + 'static
    {
        self.inner.send(self.rewrite_req(req))
    }

    fn send_multipart(
        &self,
        req: http::Request<MultipartForm>,
    ) -> impl Future<Output = rig::http_client::Result<RigHttpResponse<LazyBody>>> + Send + 'static
    {
        self.inner.send_multipart(self.rewrite_req(req))
    }

    fn send_streaming(
        &self,
        req: http::Request<Bytes>,
    ) -> impl Future<Output = rig::http_client::Result<StreamingResponse>> + Send {
        self.inner.send_streaming(self.rewrite_req(req))
    }
}

/// Manages single-flight OpenAI OAuth authenticators and Device-Code authorization flows.
///
/// Strictly implements **only** OAuth 2.0 Device Code flow (no localhost loopback listeners,
/// no browser redirect callbacks).
pub struct OAuthManager {
    http: DynHttpClient,
    reqwest_client: reqwest::Client,
    auth_base_url: String,
    codex_api_base_override: Option<String>,
    cache: StdMutex<HashMap<(String, String), Authenticator>>,
}

impl Default for OAuthManager {
    fn default() -> Self {
        Self::new()
    }
}

impl OAuthManager {
    pub fn new() -> Self {
        Self {
            http: rig::rig_reqwest::shared(),
            reqwest_client: reqwest::Client::new(),
            auth_base_url: DEFAULT_OPENAI_AUTH_BASE.to_string(),
            codex_api_base_override: None,
            cache: StdMutex::new(HashMap::new()),
        }
    }

    /// Creates an `OAuthManager` pointing OpenAI auth & Codex endpoints at local mock servers
    /// for integration tests.
    pub fn with_test_endpoints(
        auth_base_url: impl Into<String>,
        codex_api_base_url: Option<String>,
    ) -> Self {
        let auth_base = auth_base_url.into().trim_end_matches('/').to_string();
        let mut rewrites = vec![(DEFAULT_OPENAI_AUTH_BASE.to_string(), auth_base.clone())];
        if let Some(ref codex) = codex_api_base_url {
            rewrites.push((
                "https://chatgpt.com/backend-api/codex".to_string(),
                codex.trim_end_matches('/').to_string(),
            ));
        }
        Self {
            http: DynHttpClient::new(UrlRewriteHttpClient::new(rewrites)),
            reqwest_client: reqwest::Client::new(),
            auth_base_url: auth_base,
            codex_api_base_override: codex_api_base_url,
            cache: StdMutex::new(HashMap::new()),
        }
    }

    fn verify_url(&self) -> String {
        if self.auth_base_url == DEFAULT_OPENAI_AUTH_BASE {
            CHATGPT_DEVICE_VERIFY_URL.to_string()
        } else {
            format!("{}/codex/device", self.auth_base_url)
        }
    }

    fn redirect_uri(&self) -> String {
        format!("{}/deviceauth/callback", self.auth_base_url)
    }

    /// Returns a cached single-flight [`Authenticator`] scoped to `(workspace_id, provider_id)`.
    pub fn authenticator_for(
        &self,
        db: &DbPool,
        cipher: &Arc<SecretCipher>,
        workspace_id: &str,
        provider_id: &str,
    ) -> Authenticator {
        let key = (workspace_id.to_string(), provider_id.to_string());
        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(auth) = guard.get(&key) {
            return auth.clone();
        }
        let lock_mutex = Arc::new(AsyncMutex::new(()));
        let store = SqliteEncryptedTokenStore::new(
            db.clone(),
            Arc::clone(cipher),
            workspace_id,
            provider_id,
            lock_mutex,
        );
        let authenticator = Authenticator::new(
            AuthSource::OAuth,
            store,
            DeviceCodeHandler::default(),
            false,
        );
        guard.insert(key, authenticator.clone());
        authenticator
    }

    /// Drops any in-memory remembered tokens for `(workspace_id, provider_id)` so subsequent turns
    /// read fresh credentials from SQLite.
    pub fn forget_provider(&self, workspace_id: &str, provider_id: &str) {
        let key = (workspace_id.to_string(), provider_id.to_string());
        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(auth) = guard.remove(&key) {
            auth.forget();
        }
    }

    /// Initiates an OAuth 2.0 Device Code session at `{auth_base}/api/accounts/deviceauth/usercode`.
    pub async fn start_device_auth(&self) -> Result<DeviceAuthStart> {
        let url = format!("{}/api/accounts/deviceauth/usercode", self.auth_base_url);
        let resp = self
            .reqwest_client
            .post(&url)
            .json(&serde_json::json!({ "client_id": CHATGPT_OAUTH_CLIENT_ID }))
            .send()
            .await
            .map_err(|e| CoreError::Harness(format!("failed to start OpenAI device auth: {e}")))?;

        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(CoreError::Harness(format!(
                "OpenAI device auth initiation failed ({status}): {body}"
            )));
        }

        let parsed: RawDeviceCodeResponse = serde_json::from_str(&body).map_err(|e| {
            CoreError::Harness(format!("invalid OpenAI deviceauth usercode payload: {e}"))
        })?;
        let interval_secs = parsed
            .interval
            .as_ref()
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            })
            .unwrap_or(DEFAULT_POLL_INTERVAL_SECS)
            .max(1);

        Ok(DeviceAuthStart {
            device_auth_id: parsed.device_auth_id,
            user_code: parsed.user_code,
            verification_uri: self.verify_url(),
            interval_secs,
            expires_at: Utc::now() + ChronoDuration::seconds(DEVICE_CODE_TTL_SECS),
        })
    }

    /// Polls `{auth_base}/api/accounts/deviceauth/token` once and exchanges authorized codes at `/oauth/token`.
    pub async fn poll_device_auth(
        &self,
        device_auth_id: &str,
        user_code: &str,
    ) -> Result<DeviceAuthPollOutcome> {
        let poll_url = format!("{}/api/accounts/deviceauth/token", self.auth_base_url);
        let resp = self
            .reqwest_client
            .post(&poll_url)
            .json(&serde_json::json!({
                "device_auth_id": device_auth_id,
                "user_code": user_code,
            }))
            .send()
            .await
            .map_err(|e| CoreError::Harness(format!("failed polling OpenAI device auth: {e}")))?;

        let status = resp.status();
        if matches!(status.as_u16(), 403 | 404) {
            return Ok(DeviceAuthPollOutcome::Pending);
        }
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(CoreError::Harness(format!(
                "OpenAI device authorization poll failed ({status}): {body}"
            )));
        }

        let device_token: RawDeviceTokenResponse = serde_json::from_str(&body)
            .map_err(|e| CoreError::Harness(format!("invalid OpenAI device token payload: {e}")))?;

        let exchange_url = format!("{}/oauth/token", self.auth_base_url);
        let redirect_uri = self.redirect_uri();
        let token_resp = self
            .reqwest_client
            .post(&exchange_url)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", device_token.authorization_code.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("client_id", CHATGPT_OAUTH_CLIENT_ID),
                ("code_verifier", device_token.code_verifier.as_str()),
            ])
            .send()
            .await
            .map_err(|e| CoreError::Harness(format!("OpenAI OAuth token exchange failed: {e}")))?;

        let token_status = token_resp.status();
        let token_body = token_resp.text().await.unwrap_or_default();
        if !token_status.is_success() {
            return Err(CoreError::Harness(format!(
                "OpenAI OAuth token exchange failed ({token_status}): {token_body}"
            )));
        }

        let tokens: RawOAuthTokenResponse = serde_json::from_str(&token_body)
            .map_err(|e| CoreError::Harness(format!("invalid OpenAI OAuth token response: {e}")))?;

        let mut secrets = OpenAiOAuthSecrets {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            id_token: tokens.id_token,
            expires_at: None,
            account_id: None,
            email: None,
            plan_type: None,
        };
        merge_jwt_claims_into_secrets(&mut secrets);
        Ok(DeviceAuthPollOutcome::Authorized(secrets))
    }

    /// Best-effort RFC 7009 token revocation followed by clearing stored encrypted OAuth credentials.
    pub async fn revoke_and_disconnect(
        &self,
        db: &DbPool,
        cipher: &Arc<SecretCipher>,
        workspace_id: &str,
        provider_id: &str,
    ) -> Result<Vec<String>> {
        let row = repos::get_llm_provider(db, workspace_id, provider_id).await?;
        if LlmProviderKind::parse(&row.kind) != Some(LlmProviderKind::OpenAiOAuth) {
            return Err(CoreError::InvalidInput(
                "disconnect is only supported for openai_oauth providers".to_string(),
            ));
        }

        let mut warnings = Vec::new();
        if let Some(blob) = &row.encrypted_secrets_blob
            && let Ok(secrets) = decrypt_typed_secrets::<OpenAiOAuthSecrets>(cipher, blob)
        {
            let revoke_url = format!("{}/api/accounts/oauth/revoke", self.auth_base_url);
            let pairs = [
                (secrets.refresh_token.as_deref(), "refresh_token"),
                (Some(secrets.access_token.as_str()), "access_token"),
            ];
            for (tok_opt, hint) in pairs {
                let Some(tok) = tok_opt.filter(|s| !s.is_empty()) else {
                    continue;
                };
                match self
                    .reqwest_client
                    .post(&revoke_url)
                    .form(&[
                        ("token", tok),
                        ("token_type_hint", hint),
                        ("client_id", CHATGPT_OAUTH_CLIENT_ID),
                    ])
                    .send()
                    .await
                {
                    Ok(resp) if !resp.status().is_success() => {
                        warnings.push(format!("revoking {hint} returned HTTP {}", resp.status()));
                    }
                    Err(e) => warnings.push(format!("revoking {hint} failed: {e}")),
                    Ok(_) => {}
                }
            }
        }

        let mut cfg: OpenAiOAuthConfig = serde_json::from_str(&row.config_json).unwrap_or_default();
        cfg.account_id = None;
        cfg.email = None;
        cfg.plan_type = None;
        let cfg_json =
            serde_json::to_string(&cfg).map_err(|e| CoreError::Internal(e.to_string()))?;

        repos::update_llm_provider_secrets(db, workspace_id, provider_id, Some(&cfg_json), None)
            .await?;
        self.forget_provider(workspace_id, provider_id);
        Ok(warnings)
    }

    /// Builds a Rig [`SignedInModel`] backed by `rig::providers::chatgpt` and single-flight
    /// `SqliteEncryptedTokenStore` refresh.
    pub fn signed_in_model(
        &self,
        db: &DbPool,
        cipher: &Arc<SecretCipher>,
        workspace_id: &str,
        provider_id: &str,
        model_id: &str,
    ) -> Result<SignedInModel<KbotsChatGptCredentials>> {
        let provider_ref = ProviderId::catalog(chatgpt::PROVIDER_NAME).ok_or_else(|| {
            CoreError::Internal("Rig built-in 'chatgpt' provider missing from registry".to_string())
        })?;
        let spec = ModelSpec::new(provider_ref, model_id).with_tools(true);
        let authenticator = self.authenticator_for(db, cipher, workspace_id, provider_id);
        let creds = KbotsChatGptCredentials {
            authenticator,
            codex_api_base_override: self.codex_api_base_override.clone(),
        };
        SignedInModel::new(spec, creds, self.http.clone())
            .map_err(|e| CoreError::Harness(format!("failed to connect ChatGPT OAuth model: {e}")))
    }

    /// Verifies OAuth credentials (triggering single-flight refresh if needed) and lists account models.
    pub async fn probe_oauth_provider(
        &self,
        db: &DbPool,
        cipher: &Arc<SecretCipher>,
        workspace_id: &str,
        provider_id: &str,
    ) -> Result<ProviderProbeResult> {
        let row = repos::get_llm_provider(db, workspace_id, provider_id).await?;
        if row.encrypted_secrets_blob.is_none() {
            return Ok(ProviderProbeResult {
                ok: false,
                models: Vec::new(),
                message: "OpenAI OAuth account is disconnected. Sign in with Device Code in System Settings -> LLM Providers.".to_string(),
            });
        }

        let auth = self.authenticator_for(db, cipher, workspace_id, provider_id);
        let mut ctx = match auth.auth_context(&self.http).await {
            Ok(c) => c,
            Err(err) => {
                return Ok(ProviderProbeResult {
                    ok: false,
                    models: Vec::new(),
                    message: format_oauth_error(&err.to_string()),
                });
            }
        };
        if let Some(base) = &self.codex_api_base_override {
            ctx.api_base = Some(base.clone());
        }

        match account_models(&ctx, &self.http).await {
            Ok(raw_models) => {
                let mut seen = std::collections::HashSet::new();
                let models: Vec<String> = raw_models
                    .into_iter()
                    .map(|m| m.trim().to_string())
                    .filter(|id| !id.is_empty() && seen.insert(id.clone()))
                    .collect();
                let count = models.len();
                Ok(ProviderProbeResult {
                    ok: true,
                    models,
                    message: format!(
                        "Connected to OpenAI ChatGPT subscription ({count} models available)"
                    ),
                })
            }
            Err(err) => {
                let default_models: Vec<String> =
                    serde_json::from_str::<OpenAiOAuthConfig>(&row.config_json)
                        .ok()
                        .and_then(|c| c.default_model)
                        .into_iter()
                        .collect();
                Ok(ProviderProbeResult {
                    ok: true,
                    models: default_models,
                    message: format!(
                        "Authenticated with OpenAI ChatGPT (model list unavailable: {err})"
                    ),
                })
            }
        }
    }
}

/// Normalizes OAuth refresh/auth failures into actionable re-authentication guidance.
pub fn format_oauth_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("invalid_grant") || lower.contains("sign-in required") {
        format!(
            "OpenAI OAuth session expired or was revoked ({raw}). Reconnect with Device Code in System Settings -> LLM Providers."
        )
    } else {
        raw.to_string()
    }
}
