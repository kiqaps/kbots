use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use futures::{SinkExt, StreamExt};
use kbots_core::{DesktopInput, FileEntry, PtyInput, SandboxHandle};
use kbots_db::repos;
use kbots_sandbox::SandboxStatusSummary;
use serde::Deserialize;

use crate::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};

const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024; // 10 MiB

#[utoipa::path(
    get,
    path = "/api/bots/{id}/sandbox",
    tag = "computer",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 200, body = SandboxStatusSummary), (status = 404))
)]
pub async fn get_sandbox(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
) -> ApiResult<Json<SandboxStatusSummary>> {
    let active = state.turns.is_bot_turn_active(&bot_id).await;
    let summary = state
        .sandboxes
        .get_status(&auth.workspace_id, &bot_id, active)
        .await?;
    Ok(Json(summary))
}

#[utoipa::path(
    post,
    path = "/api/bots/{id}/sandbox/start",
    tag = "computer",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 200, body = SandboxStatusSummary))
)]
pub async fn start_sandbox(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
) -> ApiResult<Json<SandboxStatusSummary>> {
    let _ = state
        .sandboxes
        .ensure_bot_sandbox_running(&auth.workspace_id, &bot_id)
        .await?;
    let active = state.turns.is_bot_turn_active(&bot_id).await;
    let summary = state
        .sandboxes
        .get_status(&auth.workspace_id, &bot_id, active)
        .await?;
    Ok(Json(summary))
}

#[utoipa::path(
    post,
    path = "/api/bots/{id}/sandbox/stop",
    tag = "computer",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 200, body = SandboxStatusSummary))
)]
pub async fn stop_sandbox(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
) -> ApiResult<Json<SandboxStatusSummary>> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    // Cancel active agent turns before stopping the container
    state.turns.cancel_bot_turns(&bot_id).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    state.cua_mcp.evict_bot(&bot_id).await;
    state
        .sandboxes
        .stop_bot_sandbox(&auth.workspace_id, &bot_id)
        .await?;
    let summary = state
        .sandboxes
        .get_status(&auth.workspace_id, &bot_id, false)
        .await?;
    Ok(Json(summary))
}

#[utoipa::path(
    post,
    path = "/api/bots/{id}/sandbox/restart",
    tag = "computer",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 200, body = SandboxStatusSummary))
)]
pub async fn restart_sandbox(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
) -> ApiResult<Json<SandboxStatusSummary>> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    // Cancel active agent turns before restarting
    state.turns.cancel_bot_turns(&bot_id).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    state.cua_mcp.evict_bot(&bot_id).await;
    let _ = state
        .sandboxes
        .restart_bot_sandbox(&auth.workspace_id, &bot_id)
        .await?;
    let active = state.turns.is_bot_turn_active(&bot_id).await;
    let summary = state
        .sandboxes
        .get_status(&auth.workspace_id, &bot_id, active)
        .await?;
    Ok(Json(summary))
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}/sandbox/screenshot",
    tag = "computer",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 200, description = "PNG desktop screenshot"))
)]
pub async fn get_screenshot(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
) -> ApiResult<Response> {
    let png = state
        .sandboxes
        .screenshot(&auth.workspace_id, &bot_id)
        .await?;
    let mut resp = Response::new(axum::body::Body::from(png));
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

#[utoipa::path(
    post,
    path = "/api/bots/{id}/sandbox/screen/input",
    tag = "computer",
    params(("id" = String, Path, description = "Bot ID")),
    request_body = DesktopInput,
    responses(
        (status = 204, description = "Input forwarded"),
        (status = 409, description = "Agent turn currently owns the Computer")
    )
)]
pub async fn send_screen_input(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Json(input): Json<DesktopInput>,
) -> ApiResult<StatusCode> {
    let _ = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    if state.turns.is_bot_turn_active(&bot_id).await {
        return Err(ApiError::conflict(
            "agent turn is actively using the bot Computer; manual input temporarily disabled",
        ));
    }
    state
        .sandboxes
        .send_input(&auth.workspace_id, &bot_id, input)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}/sandbox/screen/stream",
    tag = "computer",
    params(("id" = String, Path, description = "Bot ID")),
    responses(
        (status = 101, description = "WebSocket live PNG desktop stream"),
        (status = 409, description = "Bot Computer is not currently running")
    )
)]
pub async fn screen_stream_ws(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    let bot = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    if !state.sandboxes.is_kind_enabled(&bot.sandbox_provider) {
        return Err(ApiError::bad_request(
            "Bot Computer is disabled for this bot. Enable a Computer provider in Bot Settings first.",
        ));
    }
    let Some(handle) = state
        .sandboxes
        .running_handle(&auth.workspace_id, &bot_id)
        .await?
    else {
        return Err(ApiError::conflict(
            "Bot Computer is currently powered off. Start it manually or wait for the bot to wake it on demand.",
        ));
    };
    let ws_id = auth.workspace_id.clone();
    Ok(ws.on_upgrade(move |socket| handle_screen_stream(socket, state, ws_id, bot_id, handle)))
}

async fn handle_screen_stream(
    socket: WebSocket,
    state: Arc<AppState>,
    workspace_id: String,
    bot_id: String,
    handle: SandboxHandle,
) {
    let started = Instant::now();
    let shutdown = state.shutdown.clone();
    if shutdown.is_cancelled() {
        return;
    }
    let Ok(provider) = state.sandboxes.provider_for(&handle.provider) else {
        return;
    };
    let mut stop_rx = state.sandboxes.subscribe_stop(&bot_id);

    tracing::info!(
        target: "kbots_server::computer",
        workspace_id = %workspace_id,
        bot_id = %bot_id,
        provider = %handle.provider.as_str(),
        "desktop screen WebSocket stream connected"
    );

    let (mut sender, mut receiver) = socket.split();
    let mut last_frame: Vec<u8> = Vec::new();
    let mut frames_sent: u64 = 0;
    let mut tick = tokio::time::interval(Duration::from_millis(350));

    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {
                let _ = sender.send(Message::Close(None)).await;
                break;
            }
            _ = stop_rx.recv() => {
                let _ = sender.send(Message::Close(None)).await;
                break;
            }
            _ = tick.tick() => {
                if let Ok(png) = provider.screenshot(&handle).await
                    && png != last_frame
                {
                    last_frame = png.clone();
                    if sender.send(Message::Binary(png.into())).await.is_err() {
                        break;
                    }
                    frames_sent += 1;
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Text(_))) => {
                        // Client requested immediate refresh frame
                        if let Ok(png) = provider.screenshot(&handle).await {
                            last_frame = png.clone();
                            if sender.send(Message::Binary(png.into())).await.is_err() {
                                break;
                            }
                            frames_sent += 1;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }

    tracing::info!(
        target: "kbots_server::computer",
        workspace_id = %workspace_id,
        bot_id = %bot_id,
        frames_sent,
        duration_ms = started.elapsed().as_millis() as u64,
        "desktop screen WebSocket stream closed"
    );
}

#[derive(Debug, Deserialize)]
pub struct TerminalQuery {
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}/sandbox/terminal",
    tag = "computer",
    params(("id" = String, Path, description = "Bot ID")),
    responses((status = 101, description = "WebSocket interactive PTY terminal"))
)]
pub async fn terminal_ws(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Query(q): Query<TerminalQuery>,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    let bot = repos::get_bot(&state.db, &auth.workspace_id, &bot_id).await?;
    if !state.sandboxes.is_kind_enabled(&bot.sandbox_provider) {
        return Err(ApiError::bad_request(
            "Bot Computer is disabled for this bot. Enable a Computer provider in Bot Settings first.",
        ));
    }
    let ws_id = auth.workspace_id.clone();
    let cols = q.cols.unwrap_or(100);
    let rows = q.rows.unwrap_or(30);
    Ok(ws.on_upgrade(move |socket| handle_terminal_ws(socket, state, ws_id, bot_id, cols, rows)))
}

#[derive(Debug, Deserialize)]
struct TerminalControlMsg {
    #[serde(rename = "type")]
    kind: String,
    cols: Option<u16>,
    rows: Option<u16>,
    data: Option<String>,
}

async fn handle_terminal_ws(
    socket: WebSocket,
    state: Arc<AppState>,
    workspace_id: String,
    bot_id: String,
    cols: u16,
    rows: u16,
) {
    let started = Instant::now();
    let shutdown = state.shutdown.clone();
    if shutdown.is_cancelled() {
        return;
    }
    let mut pty = match state
        .sandboxes
        .open_pty(&workspace_id, &bot_id, cols, rows)
        .await
    {
        Ok(res) => res,
        Err(e) => {
            tracing::warn!(
                target: "kbots_server::computer",
                workspace_id = %workspace_id,
                bot_id = %bot_id,
                cols,
                rows,
                error = %e,
                "failed to open PTY terminal session"
            );
            return;
        }
    };
    let mut stop_rx_in = state.sandboxes.subscribe_stop(&bot_id);
    let mut stop_rx_out = state.sandboxes.subscribe_stop(&bot_id);

    tracing::info!(
        target: "kbots_server::computer",
        workspace_id = %workspace_id,
        bot_id = %bot_id,
        cols,
        rows,
        "interactive PTY terminal WebSocket connected"
    );

    let (mut ws_tx, mut ws_rx) = socket.split();

    let shutdown_out = shutdown.clone();
    let state_out = state.clone();
    let ws_out = workspace_id.clone();
    let bot_out = bot_id.clone();
    let mut out_task = tokio::spawn(async move {
        let mut last_db_touch = Instant::now();
        loop {
            tokio::select! {
                biased;
                _ = shutdown_out.cancelled() => {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    break;
                }
                _ = stop_rx_out.recv() => {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    break;
                }
                chunk = pty.rx.recv() => match chunk {
                    Some(chunk) => {
                        state_out.sandboxes.record_activity_in_memory(&bot_out);
                        if last_db_touch.elapsed() >= Duration::from_secs(15) {
                            last_db_touch = Instant::now();
                            state_out.sandboxes.touch_activity(&ws_out, &bot_out).await;
                        }
                        if ws_tx.send(Message::Binary(chunk.into())).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
        }
    });

    let mut last_db_touch_in = Instant::now();
    loop {
        let msg = tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            _ = stop_rx_in.recv() => break,
            incoming = ws_rx.next() => match incoming {
                Some(Ok(msg)) => msg,
                _ => break,
            }
        };
        match msg {
            Message::Text(text) => {
                state.sandboxes.record_activity_in_memory(&bot_id);
                if last_db_touch_in.elapsed() >= Duration::from_secs(15) {
                    last_db_touch_in = Instant::now();
                    state.sandboxes.touch_activity(&workspace_id, &bot_id).await;
                }
                if let Ok(ctrl) = serde_json::from_str::<TerminalControlMsg>(&text) {
                    if ctrl.kind == "resize"
                        && let (Some(c), Some(r)) = (ctrl.cols, ctrl.rows)
                    {
                        let _ = pty.tx.send(PtyInput::Resize { cols: c, rows: r }).await;
                        continue;
                    }
                    if ctrl.kind == "input"
                        && let Some(data) = ctrl.data
                    {
                        let _ = pty.tx.send(PtyInput::Data(data.into_bytes())).await;
                        continue;
                    }
                }
                let _ = pty.tx.send(PtyInput::Data(text.as_bytes().to_vec())).await;
            }
            Message::Binary(bin) => {
                state.sandboxes.record_activity_in_memory(&bot_id);
                if last_db_touch_in.elapsed() >= Duration::from_secs(15) {
                    last_db_touch_in = Instant::now();
                    state.sandboxes.touch_activity(&workspace_id, &bot_id).await;
                }
                let _ = pty.tx.send(PtyInput::Data(bin.to_vec())).await;
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    let _ = pty.tx.send(PtyInput::Close).await;
    if tokio::time::timeout(Duration::from_millis(200), &mut out_task)
        .await
        .is_err()
    {
        out_task.abort();
    }
    tracing::info!(
        target: "kbots_server::computer",
        workspace_id = %workspace_id,
        bot_id = %bot_id,
        duration_ms = started.elapsed().as_millis() as u64,
        "interactive PTY terminal WebSocket closed"
    );
}

// ---------- File Explorer ----------

#[derive(Debug, Deserialize)]
pub struct FilePathQuery {
    #[serde(default)]
    pub path: String,
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}/sandbox/files",
    tag = "computer",
    params(
        ("id" = String, Path, description = "Bot ID"),
        ("path" = Option<String>, Query, description = "Relative workspace path")
    ),
    responses((status = 200, body = [FileEntry]))
)]
pub async fn list_sandbox_files(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Query(q): Query<FilePathQuery>,
) -> ApiResult<Json<Vec<FileEntry>>> {
    let entries = state
        .sandboxes
        .list_files(&auth.workspace_id, &bot_id, &q.path)
        .await?;
    Ok(Json(entries))
}

#[utoipa::path(
    get,
    path = "/api/bots/{id}/sandbox/files/content",
    tag = "computer",
    params(
        ("id" = String, Path, description = "Bot ID"),
        ("path" = String, Query, description = "Relative file path")
    ),
    responses((status = 200, description = "File contents"))
)]
pub async fn read_sandbox_file(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Query(q): Query<FilePathQuery>,
) -> ApiResult<Response> {
    let bytes = state
        .sandboxes
        .read_file(&auth.workspace_id, &bot_id, &q.path)
        .await?;
    let mime = mime_guess::from_path(&q.path).first_or_octet_stream();
    let mut resp = Response::new(axum::body::Body::from(bytes));
    if let Ok(v) = HeaderValue::from_str(mime.as_ref()) {
        resp.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    Ok(resp)
}

#[utoipa::path(
    put,
    path = "/api/bots/{id}/sandbox/files/content",
    tag = "computer",
    params(
        ("id" = String, Path, description = "Bot ID"),
        ("path" = String, Query, description = "Relative file path")
    ),
    request_body(content = String, content_type = "application/octet-stream"),
    responses((status = 204, description = "File written"))
)]
pub async fn write_sandbox_file(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Query(q): Query<FilePathQuery>,
    body: Bytes,
) -> ApiResult<StatusCode> {
    if body.len() > MAX_UPLOAD_BYTES {
        return Err(ApiError::bad_request("file exceeds 10 MiB limit"));
    }
    state
        .sandboxes
        .write_file(&auth.workspace_id, &bot_id, &q.path, &body)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    delete,
    path = "/api/bots/{id}/sandbox/files",
    tag = "computer",
    params(
        ("id" = String, Path, description = "Bot ID"),
        ("path" = String, Query, description = "Relative file or directory path")
    ),
    responses((status = 204, description = "Deleted"))
)]
pub async fn delete_sandbox_file(
    State(state): State<Arc<AppState>>,
    auth: AuthContext,
    Path(bot_id): Path<String>,
    Query(q): Query<FilePathQuery>,
) -> ApiResult<StatusCode> {
    state
        .sandboxes
        .delete_file(&auth.workspace_id, &bot_id, &q.path)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
