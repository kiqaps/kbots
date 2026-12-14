use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderName, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::Stream;
use kbots_core::{LogEntry, LogQuery, LogStats, new_id};
use serde::{Deserialize, Serialize};
use tracing::Instrument;
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::auth::OwnerAuthContext;
use crate::error::ApiResult;

pub static HEADER_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// Incoming/generated request ID attached to request extensions and echoed on responses.
#[derive(Debug, Clone)]
pub struct RequestId(pub String);

fn extract_or_generate_request_id(req: &Request) -> String {
    if let Some(val) = req.headers().get(&HEADER_REQUEST_ID)
        && let Ok(s) = val.to_str()
    {
        let trimmed = s.trim();
        if !trimmed.is_empty()
            && trimmed.len() <= 128
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        {
            return trimmed.to_string();
        }
    }
    format!("req_{}", new_id())
}

fn is_quiet_http_path(path: &str) -> bool {
    path == "/api/health"
        || path == "/api/system/logs"
        || path == "/api/system/logs/stream"
        || path == "/api/system/logs/config"
        || path.starts_with("/assets/")
        || path == "/favicon.ico"
        || path == "/manifest.webmanifest"
}

/// Middleware that correlates every HTTP request with an `x-request-id`, runs the handler inside
/// an `http_request` tracing span, echoes `x-request-id` on the response, and emits structured
/// request completion telemetry (status, latency, method, path).
pub async fn request_observability_middleware(mut req: Request, next: Next) -> Response {
    let request_id = extract_or_generate_request_id(&req);
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let version = format!("{:?}", req.version());

    req.extensions_mut().insert(RequestId(request_id.clone()));

    let span = tracing::info_span!(
        target: "kbots_server::http",
        "http_request",
        request_id = %request_id,
        method = %method,
        path = %path,
    );

    let started = Instant::now();
    let mut response = next.run(req).instrument(span.clone()).await;
    let latency_ms = started.elapsed().as_millis() as u64;
    let status = response.status().as_u16();

    if let Ok(hdr_val) = HeaderValue::from_str(&request_id) {
        response
            .headers_mut()
            .insert(HEADER_REQUEST_ID.clone(), hdr_val);
    }

    let quiet = is_quiet_http_path(&path);
    let _entered = span.enter();
    if status >= 500 {
        tracing::error!(
            target: "kbots_server::http",
            status,
            latency_ms,
            http_version = %version,
            "http request failed"
        );
    } else if status >= 400 {
        tracing::warn!(
            target: "kbots_server::http",
            status,
            latency_ms,
            http_version = %version,
            "http request rejected"
        );
    } else if quiet {
        tracing::debug!(
            target: "kbots_server::http",
            status,
            latency_ms,
            http_version = %version,
            "http request completed"
        );
    } else {
        tracing::info!(
            target: "kbots_server::http",
            status,
            latency_ms,
            http_version = %version,
            "http request completed"
        );
    }

    response
}

// ---------- Observability HTTP / SSE Endpoints ----------

#[derive(Debug, Default, Deserialize, IntoParams)]
pub struct SystemLogsQueryParams {
    /// Minimum severity level (`trace`, `debug`, `info`, `warn`, `error`)
    pub level: Option<String>,
    /// Case-insensitive substring filter on tracing target (e.g. `kbots_harness`)
    pub target: Option<String>,
    /// Case-insensitive search across message, target, fields, and spans
    pub search: Option<String>,
    /// Filter entries correlated to a specific HTTP `request_id`
    pub request_id: Option<String>,
    /// Filter entries correlated to a specific `bot_id`
    pub bot_id: Option<String>,
    /// Filter entries correlated to a specific `thread_id`
    pub thread_id: Option<String>,
    /// Only return entries with monotonic ID strictly greater than `since_id`
    pub since_id: Option<u64>,
    /// Maximum number of entries to return (default 200, max 2000)
    pub limit: Option<usize>,
}

impl From<SystemLogsQueryParams> for LogQuery {
    fn from(q: SystemLogsQueryParams) -> Self {
        Self {
            level: q.level,
            target: q.target,
            search: q.search,
            request_id: q.request_id,
            bot_id: q.bot_id,
            thread_id: q.thread_id,
            since_id: q.since_id,
            limit: q.limit,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SystemLogsResponse {
    pub entries: Vec<LogEntry>,
    pub stats: LogStats,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateLogFilterRequest {
    /// Tracing `EnvFilter` directive string (e.g. `info,kbots_harness=trace`)
    pub filter: String,
}

#[utoipa::path(
    get,
    path = "/api/system/logs",
    tag = "system",
    params(SystemLogsQueryParams),
    responses(
        (status = 200, description = "Recent structured log entries and runtime stats", body = SystemLogsResponse),
        (status = 403, description = "Owner role required")
    )
)]
pub async fn get_system_logs(
    State(state): State<Arc<AppState>>,
    _owner: OwnerAuthContext,
    Query(params): Query<SystemLogsQueryParams>,
) -> ApiResult<Json<SystemLogsResponse>> {
    let query: LogQuery = params.into();
    let entries = state.log_hub.recent(&query);
    let stats = state.log_hub.stats();
    Ok(Json(SystemLogsResponse { entries, stats }))
}

#[utoipa::path(
    get,
    path = "/api/system/logs/config",
    tag = "system",
    responses(
        (status = 200, description = "Current logging configuration and diagnostics", body = LogStats),
        (status = 403, description = "Owner role required")
    )
)]
pub async fn get_system_logs_config(
    State(state): State<Arc<AppState>>,
    _owner: OwnerAuthContext,
) -> ApiResult<Json<LogStats>> {
    Ok(Json(state.log_hub.stats()))
}

#[utoipa::path(
    put,
    path = "/api/system/logs/filter",
    tag = "system",
    request_body = UpdateLogFilterRequest,
    responses(
        (status = 200, description = "Updated live tracing EnvFilter", body = LogStats),
        (status = 400, description = "Invalid EnvFilter syntax"),
        (status = 403, description = "Owner role required")
    )
)]
pub async fn update_system_logs_filter(
    State(state): State<Arc<AppState>>,
    OwnerAuthContext(auth): OwnerAuthContext,
    Json(req): Json<UpdateLogFilterRequest>,
) -> ApiResult<Json<LogStats>> {
    let previous = state.log_hub.current_filter();
    let stats = state.log_hub.reload_filter(&req.filter)?;
    tracing::info!(
        target: "kbots_server::observability",
        workspace_id = %auth.workspace_id,
        user_id = %auth.user_id,
        previous_filter = %previous,
        new_filter = %stats.filter,
        "runtime log filter updated"
    );
    Ok(Json(stats))
}

#[utoipa::path(
    get,
    path = "/api/system/logs/stream",
    tag = "system",
    params(SystemLogsQueryParams),
    responses(
        (status = 200, description = "Real-time SSE stream of structured log entries"),
        (status = 403, description = "Owner role required")
    )
)]
pub async fn stream_system_logs(
    State(state): State<Arc<AppState>>,
    _owner: OwnerAuthContext,
    Query(params): Query<SystemLogsQueryParams>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let query: LogQuery = params.into();
    let rx = state.log_hub.subscribe();
    let replay = state.log_hub.recent(&query);
    let shutdown = state.shutdown.clone();

    let mut live_filter = query;
    live_filter.since_id = None;
    live_filter.limit = None;

    let stream = async_stream::stream! {
        let mut last_sent_id = 0u64;
        for entry in replay {
            last_sent_id = last_sent_id.max(entry.id);
            if let Ok(json_str) = serde_json::to_string(&entry) {
                yield Ok(Event::default().id(entry.id.to_string()).event("log").data(json_str));
            }
        }

        let mut rx = rx;
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => {
                    break;
                }
                recv = rx.recv() => {
                    match recv {
                        Ok(entry) => {
                            if entry.id > last_sent_id && live_filter.matches(&entry) {
                                last_sent_id = entry.id;
                                if let Ok(json_str) = serde_json::to_string(&entry) {
                                    yield Ok(Event::default().id(entry.id.to_string()).event("log").data(json_str));
                                }
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            let payload = serde_json::json!({ "skipped": skipped }).to_string();
                            yield Ok(Event::default().event("lagged").data(payload));
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    };

    Ok(Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    ))
}
