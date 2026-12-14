use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Html;
use axum::routing::{get, post};
use axum::{Json, Router};
use hmac::{Hmac, Mac};
use kbots_core::{CoreError, Result, new_id, now_rfc3339};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GhComment {
    pub id: u64,
    pub body: String,
    pub user: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GhIssue {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub state: String,
    pub comments: Vec<GhComment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GhPull {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub head_ref: String,
    pub base_ref: String,
}

#[derive(Debug, Clone, Default)]
pub struct GhRepoData {
    pub issues: BTreeMap<u64, GhIssue>,
    pub pulls: BTreeMap<u64, GhPull>,
    pub next_issue_num: u64,
    pub next_comment_id: u64,
}

#[derive(Debug, Clone)]
pub struct GitHubState {
    pub token: String,
    pub webhook_secret: String,
    pub repos: BTreeMap<String, GhRepoData>,
}

impl GitHubState {
    pub fn seeded(token: String, webhook_secret: String) -> Self {
        let mut repos = BTreeMap::new();
        let mut demo = GhRepoData {
            issues: BTreeMap::new(),
            pulls: BTreeMap::new(),
            next_issue_num: 2,
            next_comment_id: 1,
        };
        demo.issues.insert(
            1,
            GhIssue {
                number: 1,
                title: "Initial emulator issue".to_string(),
                body: "Seeded issue for kbots local verification".to_string(),
                state: "open".to_string(),
                comments: Vec::new(),
            },
        );
        demo.pulls.insert(
            10,
            GhPull {
                number: 10,
                title: "Seeded demo PR".to_string(),
                state: "open".to_string(),
                head_ref: "feat/demo".to_string(),
                base_ref: "main".to_string(),
            },
        );
        repos.insert("acme/kbots-demo".to_string(), demo);
        Self {
            token,
            webhook_secret,
            repos,
        }
    }
}

pub struct EmulatorGitHub {
    pub state: Arc<Mutex<GitHubState>>,
    pub addr: SocketAddr,
    task: JoinHandle<()>,
}

impl EmulatorGitHub {
    pub async fn spawn(
        token: impl Into<String>,
        webhook_secret: impl Into<String>,
    ) -> Result<Self> {
        Self::spawn_on("127.0.0.1:0", token, webhook_secret).await
    }

    pub async fn spawn_on(
        bind: &str,
        token: impl Into<String>,
        webhook_secret: impl Into<String>,
    ) -> Result<Self> {
        let state = Arc::new(Mutex::new(GitHubState::seeded(
            token.into(),
            webhook_secret.into(),
        )));
        let app = github_router(state.clone());
        let listener = tokio::net::TcpListener::bind(bind)
            .await
            .map_err(|e| CoreError::Integration(format!("failed to bind GitHub emulator: {e}")))?;
        let addr = listener
            .local_addr()
            .map_err(|e| CoreError::Integration(e.to_string()))?;
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self { state, addr, task })
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn ui_url(&self) -> String {
        format!("http://{}/ui", self.addr)
    }

    pub fn shutdown(self) {
        self.task.abort();
    }
}

pub fn github_router(state: Arc<Mutex<GitHubState>>) -> Router {
    Router::new()
        .route("/user", get(get_user))
        .route(
            "/repos/{owner}/{repo}/issues",
            get(list_issues).post(create_issue),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}/comments",
            get(list_comments).post(create_comment),
        )
        .route("/repos/{owner}/{repo}/pulls", get(list_pulls))
        .route("/_admin/emit_webhook", post(emit_webhook))
        .route("/_admin/reset", post(reset_state))
        .route("/ui", get(ui_handler))
        .with_state(state)
}

async fn check_token(state: &Mutex<GitHubState>, headers: &HeaderMap) -> bool {
    let expected = state.lock().await.token.clone();
    if expected.is_empty() {
        return true;
    }
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("token "))
        })
        .map(|tok| tok == expected)
        .unwrap_or(false)
}

async fn get_user(
    State(state): State<Arc<Mutex<GitHubState>>>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    if !check_token(&state, &headers).await {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        );
    }
    (
        StatusCode::OK,
        Json(json!({ "login": "kbots-emu", "id": 1 })),
    )
}

async fn list_issues(
    State(state): State<Arc<Mutex<GitHubState>>>,
    headers: HeaderMap,
    Path((owner, repo)): Path<(String, String)>,
) -> (StatusCode, Json<Value>) {
    if !check_token(&state, &headers).await {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        );
    }
    let key = format!("{owner}/{repo}");
    let st = state.lock().await;
    let issues: Vec<&GhIssue> = st
        .repos
        .get(&key)
        .map(|r| r.issues.values().collect())
        .unwrap_or_default();
    (StatusCode::OK, Json(json!(issues)))
}

#[derive(Debug, Deserialize)]
struct CreateIssueReq {
    title: String,
    #[serde(default)]
    body: String,
}

async fn create_issue(
    State(state): State<Arc<Mutex<GitHubState>>>,
    headers: HeaderMap,
    Path((owner, repo)): Path<(String, String)>,
    Json(req): Json<CreateIssueReq>,
) -> (StatusCode, Json<Value>) {
    if !check_token(&state, &headers).await {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        );
    }
    let key = format!("{owner}/{repo}");
    let mut st = state.lock().await;
    let r = st.repos.entry(key).or_insert_with(|| GhRepoData {
        next_issue_num: 1,
        next_comment_id: 1,
        ..Default::default()
    });
    let num = r.next_issue_num.max(1);
    r.next_issue_num = num + 1;
    let issue = GhIssue {
        number: num,
        title: req.title,
        body: req.body,
        state: "open".to_string(),
        comments: Vec::new(),
    };
    r.issues.insert(num, issue.clone());
    (StatusCode::CREATED, Json(json!(issue)))
}

async fn list_comments(
    State(state): State<Arc<Mutex<GitHubState>>>,
    headers: HeaderMap,
    Path((owner, repo, number)): Path<(String, String, u64)>,
) -> (StatusCode, Json<Value>) {
    if !check_token(&state, &headers).await {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        );
    }
    let key = format!("{owner}/{repo}");
    let st = state.lock().await;
    let comments = st
        .repos
        .get(&key)
        .and_then(|r| r.issues.get(&number))
        .map(|i| i.comments.clone())
        .unwrap_or_default();
    (StatusCode::OK, Json(json!(comments)))
}

#[derive(Debug, Deserialize)]
struct CreateCommentReq {
    body: String,
}

async fn create_comment(
    State(state): State<Arc<Mutex<GitHubState>>>,
    headers: HeaderMap,
    Path((owner, repo, number)): Path<(String, String, u64)>,
    Json(req): Json<CreateCommentReq>,
) -> (StatusCode, Json<Value>) {
    if !check_token(&state, &headers).await {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        );
    }
    let key = format!("{owner}/{repo}");
    let mut st = state.lock().await;
    let r = st.repos.entry(key).or_insert_with(|| GhRepoData {
        next_issue_num: number + 1,
        next_comment_id: 1,
        ..Default::default()
    });
    let comment_id = r.next_comment_id.max(1);
    r.next_comment_id = comment_id + 1;
    let issue = r.issues.entry(number).or_insert_with(|| GhIssue {
        number,
        title: format!("Issue #{number}"),
        body: String::new(),
        state: "open".to_string(),
        comments: Vec::new(),
    });
    let comment = GhComment {
        id: comment_id,
        body: req.body,
        user: "kbots-emu".to_string(),
        created_at: now_rfc3339(),
    };
    issue.comments.push(comment.clone());
    (StatusCode::CREATED, Json(json!(comment)))
}

async fn list_pulls(
    State(state): State<Arc<Mutex<GitHubState>>>,
    headers: HeaderMap,
    Path((owner, repo)): Path<(String, String)>,
) -> (StatusCode, Json<Value>) {
    if !check_token(&state, &headers).await {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        );
    }
    let key = format!("{owner}/{repo}");
    let st = state.lock().await;
    let pulls: Vec<&GhPull> = st
        .repos
        .get(&key)
        .map(|r| r.pulls.values().collect())
        .unwrap_or_default();
    (StatusCode::OK, Json(json!(pulls)))
}

#[derive(Debug, Deserialize)]
pub struct EmitGitHubWebhookReq {
    pub target_url: String,
    pub webhook_secret: Option<String>,
    pub event: String,
    pub delivery_id: Option<String>,
    pub payload: Value,
}

pub fn sign_github_payload(secret: &str, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

async fn emit_webhook(
    State(state): State<Arc<Mutex<GitHubState>>>,
    Json(req): Json<EmitGitHubWebhookReq>,
) -> (StatusCode, Json<Value>) {
    let default_secret = state.lock().await.webhook_secret.clone();
    let secret = req.webhook_secret.unwrap_or(default_secret);
    let delivery_id = req.delivery_id.unwrap_or_else(new_id);
    let body_bytes = serde_json::to_vec(&req.payload).unwrap();
    let sig = sign_github_payload(&secret, &body_bytes);

    let client = reqwest::Client::new();
    match client
        .post(&req.target_url)
        .header("Content-Type", "application/json")
        .header("X-GitHub-Event", &req.event)
        .header("X-GitHub-Delivery", &delivery_id)
        .header("X-Hub-Signature-256", &sig)
        .body(body_bytes)
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "delivery_id": delivery_id,
                    "status": status,
                    "body": text
                })),
            )
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn reset_state(State(state): State<Arc<Mutex<GitHubState>>>) -> StatusCode {
    let mut st = state.lock().await;
    *st = GitHubState::seeded(st.token.clone(), st.webhook_secret.clone());
    StatusCode::NO_CONTENT
}

async fn ui_handler(State(state): State<Arc<Mutex<GitHubState>>>) -> Html<String> {
    let st = state.lock().await;
    let mut html = String::new();
    for (repo, data) in &st.repos {
        html.push_str(&format!("<h2>{}</h2><ul>", html_escape(repo)));
        for issue in data.issues.values() {
            let comments = issue
                .comments
                .iter()
                .map(|c| {
                    format!(
                        "<li><em>{}</em>: {}</li>",
                        html_escape(&c.user),
                        html_escape(&c.body)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            html.push_str(&format!(
                "<li><strong>#{} {}</strong> [{}]<ul>{}</ul></li>",
                issue.number,
                html_escape(&issue.title),
                html_escape(&issue.state),
                comments
            ));
        }
        html.push_str("</ul>");
    }
    Html(format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>kbots GitHub Emulator</title></head><body><h1>GitHub Emulator</h1>{}</body></html>"#,
        html
    ))
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
