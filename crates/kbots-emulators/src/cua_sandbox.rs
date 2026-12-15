use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use image::{ImageFormat, Rgb, RgbImage};
use kbots_core::{
    CoreError, DesktopInput, ExecOutput, FileEntry, HEADER_MCP_PROTOCOL_VERSION,
    HEADER_MCP_SESSION_ID, MCP_PROTOCOL_VERSION, PtyInput, PtyStream, Result, new_id,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;

const MAX_EMU_FILE_BYTES: usize = 10 * 1024 * 1024; // 10 MiB

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopState {
    pub width: u32,
    pub height: u32,
    pub active_window: String,
    pub current_url: String,
    pub cursor_x: i32,
    pub cursor_y: i32,
    pub typed_text: String,
    pub action_count: u64,
    pub zoom_level: f64,
    pub browser_bound: bool,
    pub browser_target_id: Option<String>,
    pub browser_tab_id: Option<String>,
    pub apps: Vec<String>,
    pub windows: Vec<String>,
    pub action_log: Vec<String>,
}

impl Default for DesktopState {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            active_window: "Desktop".to_string(),
            current_url: "about:blank".to_string(),
            cursor_x: 640,
            cursor_y: 400,
            typed_text: String::new(),
            action_count: 0,
            zoom_level: 1.0,
            browser_bound: false,
            browser_target_id: None,
            browser_tab_id: None,
            apps: vec![
                "chromium".to_string(),
                "terminal".to_string(),
                "files".to_string(),
                "editor".to_string(),
            ],
            windows: vec!["Desktop".to_string()],
            action_log: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
struct McpSessionState {
    initialized_sessions: BTreeSet<String>,
    all_sessions: BTreeSet<String>,
    /// Tracks named Cua `session` labels owned by a specific `Mcp-Session-Id`, matching
    /// real `cua-spacesd` transport-ownership semantics (`session_owned_by_other_transport`).
    named_sessions: BTreeMap<String, String>,
}

pub struct CuaSandboxInner {
    pub token: String,
    pub workspace_root: PathBuf,
    _tempdir: Option<TempDir>,
    pub desktop: Mutex<DesktopState>,
    mcp_sessions: Mutex<McpSessionState>,
}

impl CuaSandboxInner {
    pub fn new(token: String) -> Result<Self> {
        let tempdir = tempfile::tempdir()
            .map_err(|e| CoreError::Sandbox(format!("failed to create sandbox tempdir: {e}")))?;
        let workspace_root = tempdir.path().canonicalize().map_err(|e| {
            CoreError::Sandbox(format!("failed to canonicalize sandbox tempdir: {e}"))
        })?;
        Ok(Self {
            token,
            workspace_root,
            _tempdir: Some(tempdir),
            desktop: Mutex::new(DesktopState::default()),
            mcp_sessions: Mutex::new(McpSessionState::default()),
        })
    }

    pub fn with_root(token: String, root: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&root)
            .map_err(|e| CoreError::Sandbox(format!("failed to create workspace dir: {e}")))?;
        let workspace_root = root.canonicalize().map_err(|e| {
            CoreError::Sandbox(format!("failed to canonicalize workspace dir: {e}"))
        })?;
        Ok(Self {
            token,
            workspace_root,
            _tempdir: None,
            desktop: Mutex::new(DesktopState::default()),
            mcp_sessions: Mutex::new(McpSessionState::default()),
        })
    }

    /// Clears all in-memory MCP transport sessions (matching real `cua-spacesd` process restart
    /// when a sandbox container stops while preserving `/home/cua/workspace`).
    pub async fn reset_mcp_sessions(&self) {
        let mut guard = self.mcp_sessions.lock().await;
        guard.all_sessions.clear();
        guard.initialized_sessions.clear();
        guard.named_sessions.clear();
    }

    pub fn resolve_confined_path(&self, rel: &str, must_exist: bool) -> Result<PathBuf> {
        let trimmed = rel.trim();
        let stripped = trimmed
            .strip_prefix("/home/cua/workspace/")
            .or_else(|| trimmed.strip_prefix("/home/cua/workspace"))
            .unwrap_or(trimmed);

        if stripped.starts_with('/') {
            return Err(CoreError::Forbidden(format!(
                "path '{rel}' escapes /home/cua/workspace"
            )));
        }

        let mut normalized = self.workspace_root.clone();
        for comp in Path::new(stripped).components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(part) => {
                    normalized.push(part);
                }
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(CoreError::Forbidden(format!(
                        "path traversal rejected for '{rel}'"
                    )));
                }
            }
        }

        // Verify no symlink component escapes workspace_root
        let mut probe = self.workspace_root.clone();
        let rel_after_root = normalized
            .strip_prefix(&self.workspace_root)
            .map_err(|_| CoreError::Forbidden("path outside workspace".to_string()))?;
        for comp in rel_after_root.components() {
            probe.push(comp);
            if probe.exists() || probe.symlink_metadata().is_ok() {
                let meta = std::fs::symlink_metadata(&probe)
                    .map_err(|e| CoreError::Sandbox(format!("metadata failed: {e}")))?;
                if meta.file_type().is_symlink() {
                    let target = probe.canonicalize().map_err(|_| {
                        CoreError::Forbidden(format!("broken or disallowed symlink at '{rel}'"))
                    })?;
                    if !target.starts_with(&self.workspace_root) {
                        return Err(CoreError::Forbidden(format!(
                            "symlink escape rejected for '{rel}'"
                        )));
                    }
                }
            }
        }

        if must_exist {
            let canon = normalized
                .canonicalize()
                .map_err(|_| CoreError::NotFound(format!("path not found: '{rel}'")))?;
            if !canon.starts_with(&self.workspace_root) {
                return Err(CoreError::Forbidden(format!(
                    "resolved path escapes workspace: '{rel}'"
                )));
            }
            return Ok(canon);
        }

        if let Some(parent) = normalized.parent()
            && parent.exists()
        {
            let canon_parent = parent
                .canonicalize()
                .map_err(|e| CoreError::Sandbox(format!("failed to canonicalize parent: {e}")))?;
            if !canon_parent.starts_with(&self.workspace_root) {
                return Err(CoreError::Forbidden(format!(
                    "parent escapes workspace: '{rel}'"
                )));
            }
        }

        Ok(normalized)
    }

    pub fn list_files(&self, path: &str) -> Result<Vec<FileEntry>> {
        let dir = if path.trim().is_empty()
            || path == "."
            || path == "/"
            || path == "/home/cua/workspace"
        {
            self.workspace_root.clone()
        } else {
            self.resolve_confined_path(path, true)?
        };
        if !dir.is_dir() {
            return Err(CoreError::InvalidInput(format!(
                "path '{path}' is not a directory"
            )));
        }
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(&dir)
            .map_err(|e| CoreError::Sandbox(format!("read_dir failed: {e}")))?
        {
            let entry = entry.map_err(|e| CoreError::Sandbox(e.to_string()))?;
            let meta = entry
                .metadata()
                .map_err(|e| CoreError::Sandbox(e.to_string()))?;
            let rel_path = entry
                .path()
                .strip_prefix(&self.workspace_root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| entry.file_name().to_string_lossy().to_string());
            entries.push(FileEntry {
                name: entry.file_name().to_string_lossy().to_string(),
                path: rel_path,
                is_dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                modified_at: None,
            });
        }
        entries.sort_by(|a, b| a.is_dir.cmp(&b.is_dir).reverse().then(a.name.cmp(&b.name)));
        Ok(entries)
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        let full = self.resolve_confined_path(path, true)?;
        let meta = std::fs::metadata(&full)
            .map_err(|e| CoreError::Sandbox(format!("metadata failed: {e}")))?;
        if meta.len() as usize > MAX_EMU_FILE_BYTES {
            return Err(CoreError::InvalidInput(
                "file exceeds size limit".to_string(),
            ));
        }
        std::fs::read(&full).map_err(|e| CoreError::Sandbox(format!("read failed: {e}")))
    }

    pub fn write_file(&self, path: &str, data: &[u8]) -> Result<()> {
        if data.len() > MAX_EMU_FILE_BYTES {
            return Err(CoreError::InvalidInput(
                "file exceeds size limit".to_string(),
            ));
        }
        let full = self.resolve_confined_path(path, false)?;
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| CoreError::Sandbox(format!("mkdir parent failed: {e}")))?;
        }
        std::fs::write(&full, data).map_err(|e| CoreError::Sandbox(format!("write failed: {e}")))
    }

    pub fn delete_file(&self, path: &str) -> Result<()> {
        let full = self.resolve_confined_path(path, true)?;
        if full == self.workspace_root {
            return Err(CoreError::Forbidden(
                "cannot delete workspace root".to_string(),
            ));
        }
        if full.is_dir() {
            std::fs::remove_dir_all(&full)
                .map_err(|e| CoreError::Sandbox(format!("remove_dir_all failed: {e}")))
        } else {
            std::fs::remove_file(&full)
                .map_err(|e| CoreError::Sandbox(format!("remove_file failed: {e}")))
        }
    }

    /// Strictly simulated shell interpreter confined to `workspace_root`.
    /// Never spawns arbitrary host `sh -c`.
    pub fn exec_simulated_shell(&self, cmd: &str) -> ExecOutput {
        let mut stdout = String::new();
        let mut stderr = String::new();
        let mut exit_code = 0;

        for raw_stmt in split_statements(cmd) {
            let stmt = raw_stmt.trim();
            if stmt.is_empty() {
                continue;
            }
            let (code, out, err) = self.exec_single_statement(stmt);
            stdout.push_str(&out);
            stderr.push_str(&err);
            exit_code = code;
            if code != 0 {
                break;
            }
        }

        ExecOutput {
            exit_code,
            stdout,
            stderr,
        }
    }

    fn exec_single_statement(&self, stmt: &str) -> (i32, String, String) {
        // Check for simple redirection `>` or `>>`
        let (cmd_part, redirect) = parse_redirection(stmt);
        let tokens = shell_split(cmd_part);
        if tokens.is_empty() {
            return (0, String::new(), String::new());
        }
        let prog = tokens[0].as_str();
        let args = &tokens[1..];

        let (code, out, err) = match prog {
            "echo" => {
                let mut line = args.join(" ");
                line.push('\n');
                (0, line, String::new())
            }
            "pwd" => (0, "/home/cua/workspace\n".to_string(), String::new()),
            "whoami" => (0, "cua\n".to_string(), String::new()),
            "uname" => (0, "Linux kbots-cua-emulator 6.8.0 x86_64\n".to_string(), String::new()),
            "true" => (0, String::new(), String::new()),
            "false" => (1, String::new(), String::new()),
            "ls" => {
                let target = args
                    .iter()
                    .find(|a| !a.starts_with('-'))
                    .map(|s| s.as_str())
                    .unwrap_or(".");
                match self.list_files(target) {
                    Ok(entries) => {
                        let text = entries
                            .into_iter()
                            .map(|e| if e.is_dir { format!("{}/", e.name) } else { e.name })
                            .collect::<Vec<_>>()
                            .join("\n");
                        let out = if text.is_empty() {
                            String::new()
                        } else {
                            format!("{text}\n")
                        };
                        (0, out, String::new())
                    }
                    Err(e) => (1, String::new(), format!("ls: {e}\n")),
                }
            }
            "cat" => {
                if args.is_empty() {
                    return (1, String::new(), "cat: missing file operand\n".to_string());
                }
                let mut buf = String::new();
                for file in args {
                    match self.read_file(file) {
                        Ok(bytes) => buf.push_str(&String::from_utf8_lossy(&bytes)),
                        Err(e) => return (1, buf, format!("cat: {file}: {e}\n")),
                    }
                }
                (0, buf, String::new())
            }
            "mkdir" => {
                let targets: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
                if targets.is_empty() {
                    return (1, String::new(), "mkdir: missing operand\n".to_string());
                }
                for dir in targets {
                    match self.resolve_confined_path(dir, false) {
                        Ok(p) => {
                            if let Err(e) = std::fs::create_dir_all(&p) {
                                return (1, String::new(), format!("mkdir: {e}\n"));
                            }
                        }
                        Err(e) => return (1, String::new(), format!("mkdir: {e}\n")),
                    }
                }
                (0, String::new(), String::new())
            }
            "touch" => {
                if args.is_empty() {
                    return (1, String::new(), "touch: missing file operand\n".to_string());
                }
                for file in args {
                    match self.resolve_confined_path(file, false) {
                        Ok(p) => {
                            if !p.exists() {
                                if let Some(parent) = p.parent() {
                                    let _ = std::fs::create_dir_all(parent);
                                }
                                if let Err(e) = std::fs::write(&p, b"") {
                                    return (1, String::new(), format!("touch: {e}\n"));
                                }
                            }
                        }
                        Err(e) => return (1, String::new(), format!("touch: {e}\n")),
                    }
                }
                (0, String::new(), String::new())
            }
            "rm" => {
                let force = args.iter().any(|a| a.starts_with('-') && a.contains('f'));
                let targets: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
                if targets.is_empty() {
                    return (1, String::new(), "rm: missing operand\n".to_string());
                }
                for t in targets {
                    if let Err(e) = self.delete_file(t)
                        && !force
                    {
                        return (1, String::new(), format!("rm: {t}: {e}\n"));
                    }
                }
                (0, String::new(), String::new())
            }
            "wc" => {
                let targets: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
                let mut out = String::new();
                for t in targets {
                    match self.read_file(t) {
                        Ok(bytes) => {
                            let s = String::from_utf8_lossy(&bytes);
                            let lines = s.lines().count();
                            let words = s.split_whitespace().count();
                            out.push_str(&format!("{lines} {words} {} {t}\n", bytes.len()));
                        }
                        Err(e) => return (1, out, format!("wc: {t}: {e}\n")),
                    }
                }
                (0, out, String::new())
            }
            "help" => (
                0,
                "kbots simulated sandbox shell: echo, pwd, ls, cat, mkdir, touch, rm, wc, whoami, uname\n".to_string(),
                String::new(),
            ),
            other => (
                127,
                String::new(),
                format!("simulated-sh: command not supported in emulator: {other}\n"),
            ),
        };

        if code == 0
            && let Some((target_path, append)) = redirect
        {
            let write_res = if append {
                let mut existing = self.read_file(&target_path).unwrap_or_default();
                existing.extend_from_slice(out.as_bytes());
                self.write_file(&target_path, &existing)
            } else {
                self.write_file(&target_path, out.as_bytes())
            };
            return match write_res {
                Ok(()) => (0, String::new(), err),
                Err(e) => (1, String::new(), format!("redirect: {e}\n")),
            };
        }

        (code, out, err)
    }

    pub async fn screenshot_png(&self) -> Vec<u8> {
        let state = self.desktop.lock().await.clone();
        render_desktop_png(&state)
    }

    pub async fn apply_desktop_input(&self, input: DesktopInput) -> Result<()> {
        let mut st = self.desktop.lock().await;
        match input {
            DesktopInput::Click { x, y, button } => {
                st.cursor_x = x;
                st.cursor_y = y;
                st.action_count += 1;
                st.action_log.push(format!(
                    "click({}, {}, button={})",
                    x,
                    y,
                    button.unwrap_or_else(|| "left".to_string())
                ));
            }
            DesktopInput::DoubleClick { x, y } => {
                st.cursor_x = x;
                st.cursor_y = y;
                st.action_count += 1;
                st.action_log.push(format!("double_click({x}, {y})"));
            }
            DesktopInput::RightClick { x, y } => {
                st.cursor_x = x;
                st.cursor_y = y;
                st.action_count += 1;
                st.action_log.push(format!("right_click({x}, {y})"));
            }
            DesktopInput::TypeText { text } => {
                st.typed_text.push_str(&text);
                st.action_count += 1;
                st.action_log.push(format!("type_text({text})"));
            }
            DesktopInput::PressKey { key } => {
                st.action_count += 1;
                st.action_log.push(format!("press_key({key})"));
            }
        }
        Ok(())
    }

    pub fn open_simulated_pty(self: &Arc<Self>) -> PtyStream {
        let (in_tx, mut in_rx) = mpsc::channel::<PtyInput>(64);
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(64);
        let inner = self.clone();

        tokio::spawn(async move {
            let _ = out_tx
                .send(b"cua@kbots-sandbox:~/workspace$ ".to_vec())
                .await;
            let mut line_buf = String::new();
            while let Some(msg) = in_rx.recv().await {
                match msg {
                    PtyInput::Data(bytes) => {
                        let s = String::from_utf8_lossy(&bytes);
                        let mut echo_buf = String::new();
                        for ch in s.chars() {
                            if ch == '\r' || ch == '\n' {
                                if !echo_buf.is_empty() {
                                    let _ = out_tx
                                        .send(std::mem::take(&mut echo_buf).into_bytes())
                                        .await;
                                }
                                let _ = out_tx.send(b"\r\n".to_vec()).await;
                                let cmd = line_buf.trim().to_string();
                                line_buf.clear();
                                if cmd == "exit" {
                                    let _ = out_tx.send(b"logout\r\n".to_vec()).await;
                                    return;
                                }
                                if !cmd.is_empty() {
                                    let res = inner.exec_simulated_shell(&cmd);
                                    if !res.stdout.is_empty() {
                                        let formatted = res.stdout.replace('\n', "\r\n");
                                        let _ = out_tx.send(formatted.into_bytes()).await;
                                    }
                                    if !res.stderr.is_empty() {
                                        let formatted = res.stderr.replace('\n', "\r\n");
                                        let _ = out_tx.send(formatted.into_bytes()).await;
                                    }
                                }
                                let _ = out_tx
                                    .send(b"cua@kbots-sandbox:~/workspace$ ".to_vec())
                                    .await;
                            } else if ch == '\u{7f}' || ch == '\u{8}' {
                                if line_buf.pop().is_some() {
                                    echo_buf.push_str("\x08 \x08");
                                }
                            } else {
                                line_buf.push(ch);
                                echo_buf.push(ch);
                            }
                        }
                        if !echo_buf.is_empty() {
                            let _ = out_tx.send(echo_buf.into_bytes()).await;
                        }
                    }
                    PtyInput::Resize { .. } => {}
                    PtyInput::Close => break,
                }
            }
        });

        PtyStream {
            tx: in_tx,
            rx: out_rx,
        }
    }
}

pub struct EmulatorCuaSandbox {
    pub inner: Arc<CuaSandboxInner>,
    pub addr: SocketAddr,
    task: JoinHandle<()>,
}

impl EmulatorCuaSandbox {
    pub async fn spawn(token: impl Into<String>) -> Result<Self> {
        Self::spawn_on("127.0.0.1:0", token).await
    }

    pub async fn spawn_on(bind: &str, token: impl Into<String>) -> Result<Self> {
        let inner = Arc::new(CuaSandboxInner::new(token.into())?);
        Self::spawn_with_inner(bind, inner).await
    }

    pub async fn spawn_with_inner(bind: &str, inner: Arc<CuaSandboxInner>) -> Result<Self> {
        let app = cua_router(inner.clone());
        let listener = tokio::net::TcpListener::bind(bind)
            .await
            .map_err(|e| CoreError::Sandbox(format!("failed to bind Cua emulator: {e}")))?;
        let addr = listener
            .local_addr()
            .map_err(|e| CoreError::Sandbox(e.to_string()))?;
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self { inner, addr, task })
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn mcp_url(&self) -> String {
        format!("http://{}/mcp", self.addr)
    }

    pub fn ui_url(&self) -> String {
        format!("http://{}/ui", self.addr)
    }

    pub fn token(&self) -> &str {
        &self.inner.token
    }

    pub fn shutdown(self) {
        self.task.abort();
    }
}

pub fn cua_router(state: Arc<CuaSandboxInner>) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/mcp", post(mcp_handler).delete(mcp_delete_handler))
        .route("/ui", get(ui_handler))
        .route("/ui/screen.png", get(ui_screen_handler))
        .with_state(state)
}

async fn mcp_delete_handler(
    State(state): State<Arc<CuaSandboxInner>>,
    headers: HeaderMap,
) -> StatusCode {
    if let Some(sid) = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) {
        let mut guard = state.mcp_sessions.lock().await;
        guard.all_sessions.remove(sid);
        guard.initialized_sessions.remove(sid);
        guard.named_sessions.retain(|_, owner| owner != sid);
    }
    StatusCode::NO_CONTENT
}

async fn health_handler() -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn ui_screen_handler(State(state): State<Arc<CuaSandboxInner>>) -> Response {
    let png = state.screenshot_png().await;
    let mut resp = Response::new(axum::body::Body::from(png));
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    resp
}

async fn ui_handler(State(state): State<Arc<CuaSandboxInner>>) -> Html<String> {
    let desktop = state.desktop.lock().await.clone();
    let files = state.list_files(".").unwrap_or_default();
    let files_html = if files.is_empty() {
        "<li><em>Empty workspace</em></li>".to_string()
    } else {
        files
            .into_iter()
            .map(|f| format!("<li>{} ({} bytes)</li>", html_escape(&f.path), f.size))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let actions_html = if desktop.action_log.is_empty() {
        "<li><em>No actions yet</em></li>".to_string()
    } else {
        desktop
            .action_log
            .iter()
            .map(|a| format!("<li><code>{}</code></li>", html_escape(a)))
            .collect::<Vec<_>>()
            .join("\n")
    };

    Html(format!(
        r#"<!doctype html>
<html>
<head><meta charset="utf-8"><title>kbots Cua Sandbox Emulator</title>
<style>body{{font-family:system-ui,sans-serif;max-width:960px;margin:24px auto;padding:0 16px;background:#0f172a;color:#e2e8f0;}} img{{max-width:100%;border:1px solid #334155;border-radius:8px;}} code{{background:#1e293b;padding:2px 6px;border-radius:4px;}}</style>
</head>
<body>
<h1>Cua Sandbox Emulator (cua-spacesd)</h1>
<p>Window: <strong>{}</strong> | URL: <code>{}</code> | Cursor: ({}, {}) | Actions: {}</p>
<img src="/ui/screen.png" alt="Synthetic Desktop Screenshot" />
<h2>Workspace Files (/home/cua/workspace)</h2>
<ul>{}</ul>
<h2>Action History</h2>
<ol>{}</ol>
</body>
</html>"#,
        html_escape(&desktop.active_window),
        html_escape(&desktop.current_url),
        desktop.cursor_x,
        desktop.cursor_y,
        desktop.action_count,
        files_html,
        actions_html
    ))
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

async fn mcp_handler(
    State(state): State<Arc<CuaSandboxInner>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    // Enforce Authorization: Bearer <CUA_ENV_TOKEN>
    let expected_auth = format!("Bearer {}", state.token);
    let actual_auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if actual_auth != Some(expected_auth.as_str()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "jsonrpc": "2.0",
                "id": body.get("id").cloned().unwrap_or(Value::Null),
                "error": { "code": -32001, "message": "unauthorized: invalid CUA_ENV_TOKEN" }
            })),
        )
            .into_response();
    }

    let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let id = body.get("id").cloned().unwrap_or(Value::Null);

    if method == "initialize" {
        let session_id = format!("cua_sess_{}", new_id());
        state
            .mcp_sessions
            .lock()
            .await
            .all_sessions
            .insert(session_id.clone());

        let mut resp = Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "cua-spacesd-emulator",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        }))
        .into_response();
        resp.headers_mut().insert(
            HEADER_MCP_SESSION_ID
                .to_lowercase()
                .parse::<axum::http::HeaderName>()
                .unwrap(),
            HeaderValue::from_str(&session_id).unwrap(),
        );
        resp.headers_mut().insert(
            HEADER_MCP_PROTOCOL_VERSION
                .to_lowercase()
                .parse::<axum::http::HeaderName>()
                .unwrap(),
            HeaderValue::from_static(MCP_PROTOCOL_VERSION),
        );
        return resp;
    }

    // All post-initialize calls require Mcp-Session-Id & MCP-Protocol-Version
    let session_id = match headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) {
        Some(sid) if !sid.is_empty() => sid.to_string(),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32600, "message": "missing Mcp-Session-Id header" }
                })),
            )
                .into_response();
        }
    };

    if headers
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok())
        != Some(MCP_PROTOCOL_VERSION)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32600, "message": format!("MCP-Protocol-Version must be {MCP_PROTOCOL_VERSION}") }
            })),
        )
            .into_response();
    }

    if method == "notifications/initialized" {
        let mut guard = state.mcp_sessions.lock().await;
        if !guard.all_sessions.contains(&session_id) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32600, "message": "unknown Mcp-Session-Id" }
                })),
            )
                .into_response();
        }
        guard.initialized_sessions.insert(session_id);
        return StatusCode::ACCEPTED.into_response();
    }

    {
        let guard = state.mcp_sessions.lock().await;
        if !guard.initialized_sessions.contains(&session_id) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32600, "message": "MCP session not initialized: send notifications/initialized first" }
                })),
            )
                .into_response();
        }
    }

    match method {
        "tools/list" => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": [
                    {
                        "name": "get_desktop_state",
                        "description": "Capture desktop PNG screenshot and current window/cursor state",
                        "inputSchema": {
                            "type": "object",
                            "properties": {}
                        }
                    },
                    {
                        "name": "list_apps",
                        "description": "List installed desktop applications",
                        "inputSchema": {
                            "type": "object",
                            "properties": {}
                        }
                    },
                    {
                        "name": "list_windows",
                        "description": "List open desktop windows",
                        "inputSchema": {
                            "type": "object",
                            "properties": {}
                        }
                    },
                    {
                        "name": "launch_app",
                        "description": "Launch a desktop application",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "app": { "type": "string", "description": "Application name to launch" }
                            },
                            "required": ["app"]
                        }
                    },
                    {
                        "name": "zoom",
                        "description": "Zoom the desktop view",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "level": { "type": "number", "description": "Zoom factor" }
                            }
                        }
                    },
                    {
                        "name": "click",
                        "description": "Click at desktop coordinates (requires scope: \"desktop\")",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "x": { "type": "integer", "description": "Horizontal pixel coordinate" },
                                "y": { "type": "integer", "description": "Vertical pixel coordinate" },
                                "scope": { "type": "string", "enum": ["desktop"], "default": "desktop" }
                            },
                            "required": ["x", "y", "scope"]
                        }
                    },
                    {
                        "name": "double_click",
                        "description": "Double-click at desktop coordinates",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "x": { "type": "integer", "description": "Horizontal pixel coordinate" },
                                "y": { "type": "integer", "description": "Vertical pixel coordinate" },
                                "scope": { "type": "string", "enum": ["desktop"], "default": "desktop" }
                            },
                            "required": ["x", "y"]
                        }
                    },
                    {
                        "name": "right_click",
                        "description": "Right-click at desktop coordinates",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "x": { "type": "integer", "description": "Horizontal pixel coordinate" },
                                "y": { "type": "integer", "description": "Vertical pixel coordinate" },
                                "scope": { "type": "string", "enum": ["desktop"], "default": "desktop" }
                            },
                            "required": ["x", "y"]
                        }
                    },
                    {
                        "name": "type_text",
                        "description": "Type text into the active desktop window",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "text": { "type": "string", "description": "Text to type" }
                            },
                            "required": ["text"]
                        }
                    },
                    {
                        "name": "press_key",
                        "description": "Press a keyboard key or shortcut",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "key": { "type": "string", "description": "Key name (e.g. Enter, Escape, Tab)" }
                            },
                            "required": ["key"]
                        }
                    },
                    {
                        "name": "browser_prepare",
                        "description": "Prepare and bind a Chromium browser session",
                        "inputSchema": {
                            "type": "object",
                            "properties": {}
                        }
                    },
                    {
                        "name": "get_browser_state",
                        "description": "Get the bound Chromium browser target_id, tab_id, and current URL",
                        "inputSchema": {
                            "type": "object",
                            "properties": {}
                        }
                    },
                    {
                        "name": "browser_navigate",
                        "description": "Navigate a bound Chromium browser tab (requires target_id and tab_id)",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "url": { "type": "string", "description": "Target URL to navigate to" },
                                "target_id": { "type": "string", "description": "Browser target ID from get_browser_state" },
                                "tab_id": { "type": "string", "description": "Browser tab ID from get_browser_state" }
                            },
                            "required": ["url", "target_id", "tab_id"]
                        }
                    }
                ]
            }
        }))
        .into_response(),
        "tools/call" => {
            let tool = body
                .pointer("/params/name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let args = body
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            if let Some(label) = args
                .get("session")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let mut guard = state.mcp_sessions.lock().await;
                if let Some(owner) = guard.named_sessions.get(label)
                    && owner != &session_id
                    && guard.all_sessions.contains(owner)
                {
                    let refusal = json!({
                        "status": "refused",
                        "refusal": {
                            "code": "session_owned_by_other_transport",
                            "message": format!(
                                "session '{label}' is live on another connection (mcp_stdio); make this call from that connection, or use a new session label here"
                            ),
                            "owner_transport": "mcp_stdio"
                        }
                    });
                    return Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": refusal.to_string() }]
                        }
                    }))
                    .into_response();
                }
                guard
                    .named_sessions
                    .insert(label.to_string(), session_id.clone());
            }

            match handle_cua_tool(&state, tool, &args).await {
                Ok(result) => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": result
                }))
                .into_response(),
                Err((code, msg)) => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": code, "message": msg }
                }))
                .into_response(),
            }
        }
        _ => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method '{method}' not found") }
        }))
        .into_response(),
    }
}

async fn handle_cua_tool(
    state: &CuaSandboxInner,
    tool: &str,
    args: &Value,
) -> std::result::Result<Value, (i64, String)> {
    match tool {
        "get_desktop_state" => {
            let st = state.desktop.lock().await.clone();
            let png = render_desktop_png(&st);
            let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
            let summary = json!({
                "width": st.width,
                "height": st.height,
                "active_window": st.active_window,
                "current_url": st.current_url,
                "cursor": { "x": st.cursor_x, "y": st.cursor_y },
                "typed_text": st.typed_text,
                "action_count": st.action_count
            });
            Ok(json!({
                "content": [
                    { "type": "image", "mimeType": "image/png", "data": b64 },
                    { "type": "text", "text": summary.to_string() }
                ]
            }))
        }
        "list_apps" => {
            let st = state.desktop.lock().await;
            Ok(json!({
                "content": [{ "type": "text", "text": json!({ "apps": st.apps }).to_string() }]
            }))
        }
        "list_windows" => {
            let st = state.desktop.lock().await;
            Ok(json!({
                "content": [{ "type": "text", "text": json!({ "windows": st.windows, "active": st.active_window }).to_string() }]
            }))
        }
        "launch_app" => {
            let app = args
                .get("app")
                .or_else(|| args.get("name"))
                .and_then(|v| v.as_str())
                .ok_or((-32602, "launch_app requires 'app' parameter".to_string()))?;
            let mut st = state.desktop.lock().await;
            let win = app.to_string();
            st.active_window = win.clone();
            if !st.windows.contains(&win) {
                st.windows.push(win);
            }
            st.action_count += 1;
            st.action_log.push(format!("launch_app({app})"));
            Ok(json!({
                "content": [{ "type": "text", "text": format!("launched {app}") }]
            }))
        }
        "zoom" => {
            let level = args.get("level").and_then(|v| v.as_f64()).unwrap_or(1.0);
            let mut st = state.desktop.lock().await;
            st.zoom_level = level;
            st.action_count += 1;
            st.action_log.push(format!("zoom({level})"));
            Ok(json!({
                "content": [{ "type": "text", "text": format!("zoom set to {level}") }]
            }))
        }
        "click" => {
            // Contract-faithful: reject clicks missing scope: "desktop" identically to real cua-driver!
            let scope = args.get("scope").and_then(|v| v.as_str());
            if scope != Some("desktop") {
                return Err((
                    -32602,
                    "desktop_coordinate_scope_required: click requires scope=\"desktop\""
                        .to_string(),
                ));
            }
            let x = args
                .get("x")
                .and_then(|v| v.as_i64())
                .ok_or((-32602, "click requires integer x".to_string()))?
                as i32;
            let y = args
                .get("y")
                .and_then(|v| v.as_i64())
                .ok_or((-32602, "click requires integer y".to_string()))?
                as i32;
            let mut st = state.desktop.lock().await;
            st.cursor_x = x;
            st.cursor_y = y;
            st.action_count += 1;
            st.action_log
                .push(format!("click({x}, {y}, scope=desktop)"));
            Ok(json!({
                "content": [{ "type": "text", "text": format!("clicked ({x}, {y})") }]
            }))
        }
        "double_click" => {
            let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let mut st = state.desktop.lock().await;
            st.cursor_x = x;
            st.cursor_y = y;
            st.action_count += 1;
            st.action_log.push(format!("double_click({x}, {y})"));
            Ok(json!({
                "content": [{ "type": "text", "text": format!("double_clicked ({x}, {y})") }]
            }))
        }
        "right_click" => {
            let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let mut st = state.desktop.lock().await;
            st.cursor_x = x;
            st.cursor_y = y;
            st.action_count += 1;
            st.action_log.push(format!("right_click({x}, {y})"));
            Ok(json!({
                "content": [{ "type": "text", "text": format!("right_clicked ({x}, {y})") }]
            }))
        }
        "type_text" => {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "type_text requires 'text'".to_string()))?;
            let mut st = state.desktop.lock().await;
            st.typed_text.push_str(text);
            st.action_count += 1;
            st.action_log.push(format!("type_text({text})"));
            Ok(json!({
                "content": [{ "type": "text", "text": format!("typed {} chars", text.len()) }]
            }))
        }
        "press_key" => {
            let key = args
                .get("key")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "press_key requires 'key'".to_string()))?;
            let mut st = state.desktop.lock().await;
            st.action_count += 1;
            st.action_log.push(format!("press_key({key})"));
            Ok(json!({
                "content": [{ "type": "text", "text": format!("pressed {key}") }]
            }))
        }
        "browser_prepare" => {
            let mut st = state.desktop.lock().await;
            st.browser_bound = true;
            let target_id = st
                .browser_target_id
                .get_or_insert_with(|| "target_chromium_1".to_string())
                .clone();
            let tab_id = st
                .browser_tab_id
                .get_or_insert_with(|| "tab_1".to_string())
                .clone();
            let win = "Chromium".to_string();
            st.active_window = win.clone();
            if !st.windows.contains(&win) {
                st.windows.push(win);
            }
            st.action_count += 1;
            st.action_log.push("browser_prepare()".to_string());
            let payload = json!({
                "bound": true,
                "target_id": target_id,
                "tab_id": tab_id,
                "url": st.current_url
            });
            Ok(json!({
                "content": [{ "type": "text", "text": payload.to_string() }]
            }))
        }
        "get_browser_state" => {
            let st = state.desktop.lock().await;
            let payload = json!({
                "bound": st.browser_bound,
                "target_id": st.browser_target_id,
                "tab_id": st.browser_tab_id,
                "url": st.current_url,
                "tabs": if st.browser_bound {
                    json!([{
                        "target_id": st.browser_target_id,
                        "tab_id": st.browser_tab_id,
                        "url": st.current_url
                    }])
                } else {
                    json!([])
                }
            });
            Ok(json!({
                "content": [{ "type": "text", "text": payload.to_string() }]
            }))
        }
        "browser_navigate" => {
            let url = args
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "browser_navigate requires 'url'".to_string()))?;
            let target_id = args.get("target_id").and_then(|v| v.as_str());
            let tab_id = args.get("tab_id").and_then(|v| v.as_str());

            let mut st = state.desktop.lock().await;
            if !st.browser_bound {
                return Err((
                    -32602,
                    "browser_not_prepared: call browser_prepare and get_browser_state first"
                        .to_string(),
                ));
            }
            if target_id.is_none() || tab_id.is_none() {
                return Err((
                    -32602,
                    "browser_target_and_tab_required: browser_navigate requires target_id and tab_id"
                        .to_string(),
                ));
            }
            if target_id != st.browser_target_id.as_deref()
                || tab_id != st.browser_tab_id.as_deref()
            {
                return Err((
                    -32602,
                    "invalid target_id or tab_id for bound browser session".to_string(),
                ));
            }
            st.current_url = url.to_string();
            st.active_window = "Chromium".to_string();
            st.action_count += 1;
            st.action_log.push(format!("browser_navigate({url})"));
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": json!({
                        "status": "navigated",
                        "url": st.current_url,
                        "target_id": st.browser_target_id,
                        "tab_id": st.browser_tab_id
                    }).to_string()
                }]
            }))
        }
        other => Err((-32601, format!("unknown Cua MCP tool: {other}"))),
    }
}

/// Deterministically renders a 1280x800 PNG depicting current virtual desktop state.
/// Contains NO wall-clock timestamp so identical state always yields byte-identical PNG bytes.
pub fn render_desktop_png(state: &DesktopState) -> Vec<u8> {
    let w = state.width;
    let h = state.height;
    let mut img = RgbImage::from_pixel(w, h, Rgb([15, 23, 42])); // slate-900

    // Top taskbar
    fill_rect(&mut img, 0, 0, w, 40, Rgb([30, 41, 59]));
    draw_text(
        &mut img,
        16,
        12,
        &format!("KBOTS CUA DESKTOP  |  WINDOW: {}", state.active_window),
        Rgb([226, 232, 240]),
        2,
    );
    draw_text(
        &mut img,
        w - 220,
        12,
        &format!("ACTIONS: {}", state.action_count),
        Rgb([56, 189, 248]),
        2,
    );

    // Main application window card
    fill_rect(&mut img, 64, 72, w - 128, h - 136, Rgb([24, 34, 52]));
    draw_rect_border(&mut img, 64, 72, w - 128, h - 136, Rgb([71, 85, 105]));

    // Window title / URL bar
    let url_tint = url_accent_color(&state.current_url);
    fill_rect(&mut img, 64, 72, w - 128, 48, Rgb([30, 41, 59]));
    fill_rect(&mut img, 84, 84, 14, 14, url_tint);
    draw_text(
        &mut img,
        112,
        84,
        &format!("URL: {}", truncate_ascii(&state.current_url, 68)),
        Rgb([248, 250, 252]),
        2,
    );

    // Content area reflecting active window, URL, and typed text
    draw_text(
        &mut img,
        96,
        156,
        &format!("ACTIVE: {}", truncate_ascii(&state.active_window, 50)),
        Rgb([148, 163, 184]),
        2,
    );
    draw_text(
        &mut img,
        96,
        204,
        &format!("CURSOR: ({}, {})", state.cursor_x, state.cursor_y),
        Rgb([148, 163, 184]),
        2,
    );
    draw_text(
        &mut img,
        96,
        252,
        &format!(
            "TYPED: {}",
            truncate_ascii(
                if state.typed_text.is_empty() {
                    "(none)"
                } else {
                    &state.typed_text
                },
                58
            )
        ),
        Rgb([167, 243, 208]),
        2,
    );

    // Visual deterministic color swatch derived from URL + action count
    fill_rect(&mut img, 96, 310, w - 192, 16, url_tint);

    // Recent actions log
    for (idx, act) in state.action_log.iter().rev().take(6).enumerate() {
        draw_text(
            &mut img,
            96,
            356 + (idx as u32) * 32,
            &format!("> {}", truncate_ascii(act, 64)),
            Rgb([203, 213, 225]),
            2,
        );
    }

    // Cursor crosshair at (cursor_x, cursor_y)
    let cx = state.cursor_x.clamp(10, (w as i32) - 11) as u32;
    let cy = state.cursor_y.clamp(10, (h as i32) - 11) as u32;
    fill_rect(
        &mut img,
        cx.saturating_sub(10),
        cy.saturating_sub(1),
        21,
        3,
        Rgb([244, 63, 94]),
    );
    fill_rect(
        &mut img,
        cx.saturating_sub(1),
        cy.saturating_sub(10),
        3,
        21,
        Rgb([244, 63, 94]),
    );

    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .expect("PNG encoding must succeed");
    out.into_inner()
}

fn url_accent_color(url: &str) -> Rgb<u8> {
    let mut hash: u32 = 2166136261;
    for b in url.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    Rgb([
        80 + ((hash & 0x7f) as u8),
        100 + (((hash >> 8) & 0x7f) as u8),
        120 + (((hash >> 16) & 0x7f) as u8),
    ])
}

fn truncate_ascii(s: &str, max: usize) -> String {
    s.chars()
        .take(max)
        .map(|c| if c.is_ascii() { c } else { '?' })
        .collect()
}

fn fill_rect(img: &mut RgbImage, x: u32, y: u32, w: u32, h: u32, color: Rgb<u8>) {
    let max_x = (x + w).min(img.width());
    let max_y = (y + h).min(img.height());
    for py in y..max_y {
        for px in x..max_x {
            img.put_pixel(px, py, color);
        }
    }
}

fn draw_rect_border(img: &mut RgbImage, x: u32, y: u32, w: u32, h: u32, color: Rgb<u8>) {
    fill_rect(img, x, y, w, 2, color);
    fill_rect(img, x, y + h.saturating_sub(2), w, 2, color);
    fill_rect(img, x, y, 2, h, color);
    fill_rect(img, x + w.saturating_sub(2), y, 2, h, color);
}

/// Minimal deterministic 5x7 uppercase bitmap font for readable synthetic screenshots.
fn draw_text(img: &mut RgbImage, x: u32, y: u32, text: &str, color: Rgb<u8>, scale: u32) {
    let mut cursor_x = x;
    for ch in text.chars() {
        let glyph = glyph_5x7(ch.to_ascii_uppercase());
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5u32 {
                if (bits >> (4 - col)) & 1 == 1 {
                    fill_rect(
                        img,
                        cursor_x + col * scale,
                        y + (row as u32) * scale,
                        scale,
                        scale,
                        color,
                    );
                }
            }
        }
        cursor_x += 6 * scale;
        if cursor_x + 6 * scale >= img.width() {
            break;
        }
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100,
        ],
        'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        '0' => [
            0b01110, 0b10011, 0b10101, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110,
        ],
        ':' => [
            0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000,
        ],
        '.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100,
        ],
        '/' => [
            0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        '_' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111,
        ],
        '(' => [
            0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010,
        ],
        ')' => [
            0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000,
        ],
        ',' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100, 0b01000,
        ],
        '>' => [
            0b10000, 0b01000, 0b00100, 0b00010, 0b00100, 0b01000, 0b10000,
        ],
        '|' => [
            0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        '=' => [
            0b00000, 0b00000, 0b11111, 0b00000, 0b11111, 0b00000, 0b00000,
        ],
        _ => [0b00000; 7],
    }
}

fn split_statements(cmd: &str) -> Vec<String> {
    let mut stmts = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' && !in_double {
            in_single = !in_single;
            cur.push(c);
        } else if c == '"' && !in_single {
            in_double = !in_double;
            cur.push(c);
        } else if !in_single && !in_double && c == ';' {
            stmts.push(std::mem::take(&mut cur));
        } else if !in_single && !in_double && c == '&' && chars.get(i + 1) == Some(&'&') {
            stmts.push(std::mem::take(&mut cur));
            i += 1;
        } else {
            cur.push(c);
        }
        i += 1;
    }
    if !cur.trim().is_empty() {
        stmts.push(cur);
    }
    stmts
}

fn parse_redirection(stmt: &str) -> (&str, Option<(String, bool)>) {
    let bytes = stmt.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if !in_single && !in_double && b == b'>' {
            let append = bytes.get(i + 1) == Some(&b'>');
            let target_start = if append { i + 2 } else { i + 1 };
            let target = stmt[target_start..]
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            return (&stmt[..i], Some((target.to_string(), append)));
        }
        i += 1;
    }
    (stmt, None)
}

fn shell_split(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    for ch in s.chars() {
        if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch.is_whitespace() && !in_single && !in_double {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Manages multiple per-bot `EmulatorCuaSandbox` instances for `SandboxProvider`.
#[derive(Default)]
pub struct EmulatorCuaRegistry {
    instances: Mutex<BTreeMap<String, Arc<EmulatorCuaSandbox>>>,
}

impl EmulatorCuaRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn get_or_spawn(
        &self,
        external_id: &str,
        token: &str,
    ) -> Result<Arc<EmulatorCuaSandbox>> {
        let mut guard = self.instances.lock().await;
        if let Some(existing) = guard.get(external_id) {
            return Ok(existing.clone());
        }
        let sandbox = Arc::new(EmulatorCuaSandbox::spawn(token).await?);
        guard.insert(external_id.to_string(), sandbox.clone());
        Ok(sandbox)
    }

    pub async fn get(&self, external_id: &str) -> Option<Arc<EmulatorCuaSandbox>> {
        self.instances.lock().await.get(external_id).cloned()
    }

    pub async fn remove(&self, external_id: &str) {
        if let Some(sb) = self.instances.lock().await.remove(external_id) {
            sb.task.abort();
        }
    }

    pub async fn exec_with_timeout(
        &self,
        external_id: &str,
        cmd: &str,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        let sb = self
            .get(external_id)
            .await
            .ok_or_else(|| CoreError::NotFound(format!("emulator sandbox {external_id}")))?;
        let cmd_owned = cmd.to_string();
        let inner = sb.inner.clone();
        tokio::time::timeout(
            timeout,
            tokio::task::spawn_blocking(move || inner.exec_simulated_shell(&cmd_owned)),
        )
        .await
        .map_err(|_| CoreError::Timeout("simulated shell command timed out".to_string()))?
        .map_err(|e| CoreError::Sandbox(format!("join error: {e}")))
    }
}
