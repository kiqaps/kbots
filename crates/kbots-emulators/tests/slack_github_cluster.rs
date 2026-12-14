use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use kbots_emulators::{EmulatorCluster, sign_github_payload, sign_slack_payload};
use serde_json::{Value, json};
use tokio::sync::Mutex;

#[tokio::test]
async fn slack_and_github_emulators_persist_ui_and_emit_signed_webhooks() {
    let cluster = EmulatorCluster::spawn().await.unwrap();
    let info = cluster.info();
    let http = reqwest::Client::new();

    // 1. Slack API: auth.test, postMessage, conversations.history, /ui
    let auth: Value = http
        .post(format!("{}/auth.test", info.slack_api_url))
        .bearer_auth(&info.slack_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auth["ok"], true);

    let post_resp: Value = http
        .post(format!("{}/chat.postMessage", info.slack_api_url))
        .bearer_auth(&info.slack_token)
        .json(&json!({ "channel": "#general", "text": "Deploy succeeded!" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(post_resp["ok"], true);

    let slack_ui = http
        .get(&info.slack_ui_url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(slack_ui.contains("Deploy succeeded!"));

    // 2. GitHub API: create issue, comment on issue, /ui
    let comment_resp: Value = http
        .post(format!(
            "{}/repos/acme/kbots-demo/issues/1/comments",
            info.github_api_url
        ))
        .bearer_auth(&info.github_token)
        .json(&json!({ "body": "Bot triaged this issue." }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(comment_resp["body"], "Bot triaged this issue.");

    let gh_ui = http
        .get(&info.github_ui_url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(gh_ui.contains("Bot triaged this issue."));

    // 3. Verify signed webhook emission with controllable event_id / delivery_id
    type WebhookLog = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;
    let received: WebhookLog = Arc::new(Mutex::new(Vec::new()));
    let rec_clone = received.clone();
    let receiver_app = Router::new()
        .route(
            "/hook/slack",
            post(
                |State(log): State<WebhookLog>,
                 headers: HeaderMap,
                 body: axum::body::Bytes| async move {
                    let sig = headers
                        .get("x-slack-signature")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let ts = headers
                        .get("x-slack-request-timestamp")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    log.lock()
                        .await
                        .push((format!("slack:{ts}"), sig, body.to_vec()));
                    (StatusCode::OK, Json(json!({ "ok": true })))
                },
            ),
        )
        .route(
            "/hook/github",
            post(
                |State(log): State<WebhookLog>,
                 headers: HeaderMap,
                 body: axum::body::Bytes| async move {
                    let sig = headers
                        .get("x-hub-signature-256")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let delivery = headers
                        .get("x-github-delivery")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    log.lock()
                        .await
                        .push((format!("github:{delivery}"), sig, body.to_vec()));
                    (StatusCode::OK, Json(json!({ "ok": true })))
                },
            ),
        )
        .with_state(rec_clone);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, receiver_app).await;
    });

    // Emit signed Slack event with explicit event_id
    let slack_emit: Value = http
        .post(format!("{}/_admin/emit_webhook", cluster.slack.base_url()))
        .json(&json!({
            "target_url": format!("http://{hook_addr}/hook/slack"),
            "event_type": "message",
            "channel": "C001",
            "text": "hello bot",
            "event_id": "EvFIXED123"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(slack_emit["ok"], true);

    // Emit signed GitHub event with explicit delivery_id
    let gh_emit: Value = http
        .post(format!("{}/_admin/emit_webhook", cluster.github.base_url()))
        .json(&json!({
            "target_url": format!("http://{hook_addr}/hook/github"),
            "event": "issues",
            "delivery_id": "deliv-fixed-999",
            "payload": { "action": "opened", "issue": { "number": 1 } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gh_emit["ok"], true);

    let log = received.lock().await;
    assert_eq!(log.len(), 2);

    // Verify cryptographic signatures
    let slack_ts: i64 = log[0].0.strip_prefix("slack:").unwrap().parse().unwrap();
    assert_eq!(
        log[0].1,
        sign_slack_payload(&info.slack_signing_secret, slack_ts, &log[0].2)
    );
    assert_eq!(log[1].0, "github:deliv-fixed-999");
    assert_eq!(
        log[1].1,
        sign_github_payload(&info.github_webhook_secret, &log[1].2)
    );

    cluster.shutdown();
}
