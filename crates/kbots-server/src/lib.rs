pub mod auth;
pub mod error;

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use kbots_core::{ACP_PROTOCOL_VERSION, MCP_PROTOCOL_VERSION, SecretCipher};
use kbots_db::DbPool;
use serde::{Deserialize, Serialize};
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;
use utoipa::{OpenApi, ToSchema};

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub db_path: PathBuf,
    pub dev_no_auth: bool,
    pub emulator_mode: bool,
    pub web_dir: Option<PathBuf>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 3000,
            db_path: PathBuf::from(".kbots/kbots.db"),
            dev_no_auth: false,
            emulator_mode: false,
            web_dir: Some(PathBuf::from("web/dist")),
        }
    }
}

impl ServerConfig {
    pub fn validate(&self) -> anyhow::Result<SocketAddr> {
        let ip: IpAddr = if self.host == "localhost" {
            "127.0.0.1".parse()?
        } else {
            self.host
                .parse()
                .map_err(|e| anyhow::anyhow!("invalid bind host '{}': {e}", self.host))?
        };
        if self.dev_no_auth && !ip.is_loopback() {
            anyhow::bail!(
                "--dev-no-auth strictly requires a loopback bind address (127.0.0.1 or ::1); got {}",
                self.host
            );
        }
        Ok(SocketAddr::new(ip, self.port))
    }

    pub fn data_dir(&self) -> PathBuf {
        self.db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(".kbots"))
    }
}

#[derive(Clone)]
pub struct AppState {
    pub db: DbPool,
    pub cipher: SecretCipher,
    pub dev_no_auth: bool,
    pub emulator_mode: bool,
    pub web_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub emulator_mode: bool,
    pub dev_no_auth: bool,
    pub acp_protocol_version: u32,
    pub mcp_protocol_version: String,
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "kbots API",
        version = "0.1.0",
        description = "Self-hosted multi-bot AI workspace API"
    ),
    paths(
        health,
        auth::auth_status,
        auth::auth_setup,
        auth::auth_login,
        auth::auth_logout,
        auth::auth_change_password,
        auth::list_api_tokens,
        auth::create_api_token,
        auth::delete_api_token,
        auth::list_workspace_users,
        auth::create_workspace_user,
    ),
    components(schemas(
        HealthResponse,
        error::ErrorBody,
        auth::AuthStatusResponse,
        auth::SetupRequest,
        auth::AuthSessionResponse,
        auth::LoginRequest,
        auth::ChangePasswordRequest,
        auth::CreateApiTokenRequest,
        auth::CreateApiTokenResponse,
        auth::CreateWorkspaceUserRequest,
        auth::CreateWorkspaceUserResponse,
        kbots_db::WorkspaceRow,
        kbots_db::PublicUser,
        kbots_db::ApiTokenRow,
        kbots_core::HarnessKind,
        kbots_core::HarnessAvailability,
        kbots_core::SandboxKind,
        kbots_core::SandboxState,
        kbots_core::SandboxHealth,
        kbots_core::IntegrationKind,
    ))
)]
pub struct ApiDoc;

pub fn openapi_json() -> String {
    serde_json::to_string_pretty(&ApiDoc::openapi()).expect("OpenAPI serialization must succeed")
}

#[utoipa::path(
    get,
    path = "/api/health",
    tag = "system",
    responses(
        (status = 200, description = "Service is healthy", body = HealthResponse)
    )
)]
pub async fn health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        emulator_mode: state.emulator_mode,
        dev_no_auth: state.dev_no_auth,
        acp_protocol_version: ACP_PROTOCOL_VERSION,
        mcp_protocol_version: MCP_PROTOCOL_VERSION.to_string(),
    })
}

async fn serve_openapi() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], openapi_json())
}

async fn spa_fallback(State(state): State<Arc<AppState>>, uri: Uri) -> Response {
    let path = uri.path();
    if path.starts_with("/api/") || path == "/api" || path.starts_with("/mcp/") {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }

    if let Some(web_dir) = &state.web_dir {
        let rel = path.trim_start_matches('/');
        if !rel.is_empty() && !rel.contains("..") {
            let candidate = web_dir.join(rel);
            if candidate.is_file()
                && let Ok(bytes) = tokio::fs::read(&candidate).await
            {
                let mime = mime_guess::from_path(&candidate).first_or_octet_stream();
                let mut resp = Response::new(axum::body::Body::from(bytes));
                if let Ok(val) = HeaderValue::from_str(mime.as_ref()) {
                    resp.headers_mut().insert(header::CONTENT_TYPE, val);
                }
                return resp;
            }
        }

        let index = web_dir.join("index.html");
        if index.is_file()
            && let Ok(bytes) = tokio::fs::read(&index).await
        {
            let mut resp = Response::new(axum::body::Body::from(bytes));
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            return resp;
        }
    }

    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        "<!doctype html><html><head><title>kbots</title></head><body><h1>kbots server</h1><p>Build web/dist to serve the UI.</p></body></html>",
    )
        .into_response()
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    Router::new()
        .route("/api/health", get(health))
        .route("/api/openapi.json", get(serve_openapi))
        // Auth & Workspace Users
        .route("/api/auth/status", get(auth::auth_status))
        .route("/api/auth/setup", post(auth::auth_setup))
        .route("/api/auth/login", post(auth::auth_login))
        .route("/api/auth/logout", post(auth::auth_logout))
        .route(
            "/api/auth/change-password",
            post(auth::auth_change_password),
        )
        .route(
            "/api/auth/tokens",
            get(auth::list_api_tokens).post(auth::create_api_token),
        )
        .route("/api/auth/tokens/{id}", delete(auth::delete_api_token))
        .route(
            "/api/workspace/users",
            get(auth::list_workspace_users).post(auth::create_workspace_user),
        )
        .fallback(spa_fallback)
        .with_state(state)
        .layer(TraceLayer::new_for_http())
        .layer(cors)
}

pub async fn serve(cfg: ServerConfig) -> anyhow::Result<()> {
    let addr = cfg.validate()?;
    let cipher = SecretCipher::load_or_create(&cfg.data_dir())
        .map_err(|e| anyhow::anyhow!("master key initialization failed: {e}"))?;
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(&cfg.db_path)).await?;

    let state = Arc::new(AppState {
        db,
        cipher,
        dev_no_auth: cfg.dev_no_auth,
        emulator_mode: cfg.emulator_mode,
        web_dir: cfg.web_dir,
    });

    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(
        %addr,
        dev_no_auth = cfg.dev_no_auth,
        emulator_mode = cfg.emulator_mode,
        "kbots server listening"
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("shutdown signal received");
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http::Request;
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_and_openapi_endpoints_work() {
        let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::in_memory())
            .await
            .unwrap();
        let state = Arc::new(AppState {
            db,
            cipher: SecretCipher::generate(),
            dev_no_auth: true,
            emulator_mode: true,
            web_dir: None,
        });
        let app = build_router(state);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let health: HealthResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(health.status, "ok");

        let openapi_resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/openapi.json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(openapi_resp.status(), StatusCode::OK);
        let doc_bytes = axum::body::to_bytes(openapi_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&doc_bytes).unwrap();
        assert!(doc["paths"]["/api/health"].is_object());
        assert!(doc["paths"]["/api/auth/setup"].is_object());
    }

    #[test]
    fn dev_no_auth_rejects_non_loopback() {
        let cfg = ServerConfig {
            host: "0.0.0.0".to_string(),
            dev_no_auth: true,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());

        let ok_cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            dev_no_auth: true,
            ..Default::default()
        };
        assert!(ok_cfg.validate().is_ok());
    }
}
