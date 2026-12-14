use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Html;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use hmac::{Hmac, Mac};
use kbots_core::{CoreError, Result, new_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackChannel {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackMessage {
    pub ts: String,
    pub channel: String,
    pub user: Option<String>,
    pub bot_id: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct SlackState {
    pub bot_token: String,
    pub signing_secret: String,
    pub bot_id: String,
    pub bot_user_id: String,
    pub channels: BTreeMap<String, SlackChannel>,
    pub messages: BTreeMap<String, Vec<SlackMessage>>,
    pub seq: u64,
}

impl SlackState {
    pub fn seeded(bot_token: String, signing_secret: String) -> Self {
        let mut channels = BTreeMap::new();
        channels.insert(
            "C001".to_string(),
            SlackChannel {
                id: "C001".to_string(),
                name: "general".to_string(),
            },
        );
        channels.insert(
            "C002".to_string(),
            SlackChannel {
                id: "C002".to_string(),
                name: "alerts".to_string(),
            },
        );
        let mut messages = BTreeMap::new();
        messages.insert("C001".to_string(), Vec::new());
        messages.insert("C002".to_string(), Vec::new());
        Self {
            bot_token,
            signing_secret,
            bot_id: "B_KBOTS_EMU".to_string(),
            bot_user_id: "U_KBOTS_EMU".to_string(),
            channels,
            messages,
            seq: 1,
        }
    }

    pub fn resolve_channel_id(&mut self, channel: &str) -> String {
        if self.channels.contains_key(channel) {
            return channel.to_string();
        }
        let clean = channel.trim_start_matches('#');
        if let Some((id, _)) = self.channels.iter().find(|(_, c)| c.name == clean) {
            return id.clone();
        }
        let new_cid = format!("C{:03}", self.channels.len() + 1);
        self.channels.insert(
            new_cid.clone(),
            SlackChannel {
                id: new_cid.clone(),
                name: clean.to_string(),
            },
        );
        self.messages.entry(new_cid.clone()).or_default();
        new_cid
    }
}

pub struct EmulatorSlack {
    pub state: Arc<Mutex<SlackState>>,
    pub addr: SocketAddr,
    task: JoinHandle<()>,
}

impl EmulatorSlack {
    pub async fn spawn(
        bot_token: impl Into<String>,
        signing_secret: impl Into<String>,
    ) -> Result<Self> {
        Self::spawn_on("127.0.0.1:0", bot_token, signing_secret).await
    }

    pub async fn spawn_on(
        bind: &str,
        bot_token: impl Into<String>,
        signing_secret: impl Into<String>,
    ) -> Result<Self> {
        let state = Arc::new(Mutex::new(SlackState::seeded(
            bot_token.into(),
            signing_secret.into(),
        )));
        let app = slack_router(state.clone());
        let listener = tokio::net::TcpListener::bind(bind)
            .await
            .map_err(|e| CoreError::Integration(format!("failed to bind Slack emulator: {e}")))?;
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

    pub fn api_url(&self) -> String {
        format!("http://{}/api", self.addr)
    }

    pub fn ui_url(&self) -> String {
        format!("http://{}/ui", self.addr)
    }

    pub fn shutdown(self) {
        self.task.abort();
    }
}

pub fn slack_router(state: Arc<Mutex<SlackState>>) -> Router {
    Router::new()
        .route("/api/auth.test", post(auth_test).get(auth_test))
        .route(
            "/api/conversations.list",
            get(conversations_list).post(conversations_list),
        )
        .route(
            "/api/conversations.history",
            get(conversations_history).post(conversations_history),
        )
        .route("/api/chat.postMessage", post(post_message))
        .route("/_admin/emit_webhook", post(emit_webhook))
        .route("/_admin/reset", post(reset_state))
        .route("/ui", get(ui_handler))
        .with_state(state)
}

async fn check_token(state: &Mutex<SlackState>, headers: &HeaderMap) -> bool {
    let expected = state.lock().await.bot_token.clone();
    if expected.is_empty() {
        return true;
    }
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|tok| tok == expected)
        .unwrap_or(false)
}

async fn auth_test(
    State(state): State<Arc<Mutex<SlackState>>>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    if !check_token(&state, &headers).await {
        return (
            StatusCode::OK,
            Json(json!({ "ok": false, "error": "invalid_auth" })),
        );
    }
    let st = state.lock().await;
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "team": "kbots-emu",
            "user": "kbots",
            "user_id": st.bot_user_id,
            "bot_id": st.bot_id
        })),
    )
}

async fn conversations_list(
    State(state): State<Arc<Mutex<SlackState>>>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    if !check_token(&state, &headers).await {
        return (
            StatusCode::OK,
            Json(json!({ "ok": false, "error": "invalid_auth" })),
        );
    }
    let st = state.lock().await;
    let channels: Vec<&SlackChannel> = st.channels.values().collect();
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "channels": channels })),
    )
}

#[derive(Debug, Deserialize)]
struct HistoryQuery {
    channel: Option<String>,
    limit: Option<usize>,
}

async fn conversations_history(
    State(state): State<Arc<Mutex<SlackState>>>,
    headers: HeaderMap,
    Query(q): Query<HistoryQuery>,
) -> (StatusCode, Json<Value>) {
    if !check_token(&state, &headers).await {
        return (
            StatusCode::OK,
            Json(json!({ "ok": false, "error": "invalid_auth" })),
        );
    }
    let mut st = state.lock().await;
    let cid = st.resolve_channel_id(q.channel.as_deref().unwrap_or("C001"));
    let limit = q.limit.unwrap_or(50);
    let msgs = st
        .messages
        .get(&cid)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .rev()
        .take(limit)
        .collect::<Vec<_>>();
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "messages": msgs })),
    )
}

#[derive(Debug, Deserialize)]
struct PostMessageReq {
    channel: String,
    text: String,
}

async fn post_message(
    State(state): State<Arc<Mutex<SlackState>>>,
    headers: HeaderMap,
    Json(req): Json<PostMessageReq>,
) -> (StatusCode, Json<Value>) {
    if !check_token(&state, &headers).await {
        return (
            StatusCode::OK,
            Json(json!({ "ok": false, "error": "invalid_auth" })),
        );
    }
    let mut st = state.lock().await;
    let cid = st.resolve_channel_id(&req.channel);
    let ts = format!("{}.{:06}", Utc::now().timestamp(), st.seq);
    st.seq += 1;
    let msg = SlackMessage {
        ts: ts.clone(),
        channel: cid.clone(),
        user: Some(st.bot_user_id.clone()),
        bot_id: Some(st.bot_id.clone()),
        text: req.text,
    };
    st.messages
        .entry(cid.clone())
        .or_default()
        .push(msg.clone());
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "channel": cid,
            "ts": ts,
            "message": msg
        })),
    )
}

#[derive(Debug, Deserialize)]
pub struct EmitSlackWebhookReq {
    pub target_url: String,
    pub signing_secret: Option<String>,
    pub event_type: Option<String>,
    pub channel: Option<String>,
    pub text: Option<String>,
    pub user: Option<String>,
    pub bot_id: Option<String>,
    pub event_id: Option<String>,
    pub challenge: Option<String>,
    pub timestamp: Option<i64>,
}

pub fn sign_slack_payload(secret: &str, timestamp: i64, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
    mac.update(format!("v0:{timestamp}:").as_bytes());
    mac.update(body);
    format!("v0={}", hex::encode(mac.finalize().into_bytes()))
}

async fn emit_webhook(
    State(state): State<Arc<Mutex<SlackState>>>,
    Json(req): Json<EmitSlackWebhookReq>,
) -> (StatusCode, Json<Value>) {
    let default_secret = state.lock().await.signing_secret.clone();
    let secret = req.signing_secret.unwrap_or(default_secret);
    let ts = req.timestamp.unwrap_or_else(|| Utc::now().timestamp());

    let payload = if let Some(challenge) = req.challenge {
        json!({
            "type": "url_verification",
            "challenge": challenge
        })
    } else if req.event_type.as_deref() == Some("url_verification") {
        json!({
            "type": "url_verification",
            "challenge": "kbots_challenge_token"
        })
    } else {
        let event_id = req.event_id.unwrap_or_else(|| format!("Ev{}", new_id()));
        let event_type = req.event_type.unwrap_or_else(|| "message".to_string());
        let mut event_obj = json!({
            "type": event_type,
            "channel": req.channel.unwrap_or_else(|| "C001".to_string()),
            "text": req.text.unwrap_or_default(),
            "user": req.user.unwrap_or_else(|| "U_HUMAN_1".to_string()),
            "ts": format!("{ts}.000001")
        });
        if let Some(bid) = req.bot_id {
            event_obj["bot_id"] = Value::String(bid);
        }
        json!({
            "type": "event_callback",
            "event_id": event_id,
            "event_time": ts,
            "event": event_obj
        })
    };

    let body_bytes = serde_json::to_vec(&payload).unwrap();
    let sig = sign_slack_payload(&secret, ts, &body_bytes);

    let client = reqwest::Client::new();
    match client
        .post(&req.target_url)
        .header("Content-Type", "application/json")
        .header("X-Slack-Request-Timestamp", ts.to_string())
        .header("X-Slack-Signature", sig)
        .body(body_bytes)
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "status": status, "body": text })),
            )
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn reset_state(State(state): State<Arc<Mutex<SlackState>>>) -> StatusCode {
    let mut st = state.lock().await;
    *st = SlackState::seeded(st.bot_token.clone(), st.signing_secret.clone());
    StatusCode::NO_CONTENT
}

async fn ui_handler(State(state): State<Arc<Mutex<SlackState>>>) -> Html<String> {
    let st = state.lock().await;
    let mut sections = String::new();
    for ch in st.channels.values() {
        let msgs = st.messages.get(&ch.id).cloned().unwrap_or_default();
        let list = if msgs.is_empty() {
            "<li><em>No messages</em></li>".to_string()
        } else {
            msgs.iter()
                .map(|m| {
                    format!(
                        "<li><strong>{}</strong> [{}]: {}</li>",
                        m.user.as_deref().unwrap_or("bot"),
                        m.ts,
                        html_escape(&m.text)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        sections.push_str(&format!(
            "<h2>#{} ({})</h2><ul>{}</ul>",
            html_escape(&ch.name),
            html_escape(&ch.id),
            list
        ));
    }
    Html(format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>kbots Slack Emulator</title></head><body><h1>Slack Emulator</h1>{}</body></html>"#,
        sections
    ))
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
