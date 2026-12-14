use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use futures::StreamExt;
use http::{Request, StatusCode, header};
use kbots_core::{LogHub, SecretCipher};
use kbots_server::observability::SystemLogsResponse;
use kbots_server::{AppState, build_router};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn setup_app(dev_no_auth: bool) -> (axum::Router, Arc<AppState>, LogHub) {
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::in_memory())
        .await
        .unwrap();
    let log_hub = LogHub::new_unattached();
    let state = Arc::new(
        AppState::new(db, SecretCipher::generate(), dev_no_auth, true, None)
            .with_log_hub(log_hub.clone()),
    );
    let app = build_router(state.clone());
    (app, state, log_hub)
}

#[tokio::test]
async fn request_id_is_generated_and_propagated() {
    let (app, _state, _hub) = setup_app(true).await;

    // Auto-generated x-request-id when omitted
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
    let generated_id = resp
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        generated_id.starts_with("req_"),
        "expected req_ prefix, got '{generated_id}'"
    );

    // Caller-provided x-request-id is echoed verbatim
    let resp2 = app
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .header("x-request-id", "trace-custom-12345")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    assert_eq!(
        resp2
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok()),
        Some("trace-custom-12345")
    );
}

#[tokio::test]
async fn system_logs_api_filters_reloads_and_enforces_owner_rbac() {
    let (app, _state, hub) = setup_app(false).await;

    // Seed owner + member
    let setup_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/setup")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "workspace_name": "Obs Workspace",
                        "email": "owner@example.com",
                        "display_name": "Owner",
                        "password": "owner-password-123"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(setup_resp.status(), StatusCode::CREATED);
    let owner_cookie = setup_resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let member_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/workspace/users")
                .header(header::COOKIE, &owner_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "email": "member@example.com",
                        "display_name": "Member",
                        "role": "member"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_resp.status(), StatusCode::CREATED);
    let member_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(member_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let member_pw = member_body["initial_password"].as_str().unwrap();

    let member_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "email": "member@example.com",
                        "password": member_pw
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_login.status(), StatusCode::OK);
    let member_cookie = member_login
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    // Member is forbidden from viewing logs or changing filters
    let member_logs = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/system/logs")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_logs.status(), StatusCode::FORBIDDEN);

    let member_filter = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/system/logs/filter")
                .header(header::COOKIE, &member_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "filter": "debug" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_filter.status(), StatusCode::FORBIDDEN);

    // Record structured sample log entries directly in hub
    let mut f1 = BTreeMap::new();
    f1.insert("bot_id".to_string(), json!("bot_alpha"));
    f1.insert("request_id".to_string(), json!("req_abc"));
    hub.record_entry(
        &tracing::Level::INFO,
        "kbots_server::chat".to_string(),
        "chat turn started".to_string(),
        f1,
        Vec::new(),
        None,
        None,
    );

    let mut f2 = BTreeMap::new();
    f2.insert("bot_id".to_string(), json!("bot_beta"));
    hub.record_entry(
        &tracing::Level::ERROR,
        "kbots_harness::acp".to_string(),
        "ACP process crashed".to_string(),
        f2,
        Vec::new(),
        None,
        None,
    );

    // Owner queries filtered logs
    let owner_logs = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/system/logs?level=error&target=acp")
                .header(header::COOKIE, &owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(owner_logs.status(), StatusCode::OK);
    let parsed: SystemLogsResponse = serde_json::from_slice(
        &axum::body::to_bytes(owner_logs.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].message, "ACP process crashed");
    assert_eq!(parsed.stats.levels.error, 1);
    assert_eq!(parsed.stats.levels.info, 1);

    // Invalid filter returns 400
    let bad_filter = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/system/logs/filter")
                .header(header::COOKIE, &owner_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "filter": "   " }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_filter.status(), StatusCode::BAD_REQUEST);

    // Valid filter updates runtime config
    let ok_filter = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/system/logs/filter")
                .header(header::COOKIE, &owner_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "filter": "info,kbots_harness=trace" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_filter.status(), StatusCode::OK);
    let updated: Value = serde_json::from_slice(
        &axum::body::to_bytes(ok_filter.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(updated["filter"], "info,kbots_harness=trace");
}

#[tokio::test]
async fn system_logs_sse_streams_backlog_and_live_entries() {
    let (app, state, hub) = setup_app(true).await;

    hub.record_entry(
        &tracing::Level::INFO,
        "kbots_server::test".to_string(),
        "backlog entry".to_string(),
        BTreeMap::new(),
        Vec::new(),
        None,
        None,
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("http://{addr}/api/system/logs/stream?level=info"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    // Emit a live event shortly after connecting
    let hub_live = hub.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        hub_live.record_entry(
            &tracing::Level::WARN,
            "kbots_sandbox::manager".to_string(),
            "live streamed warning".to_string(),
            BTreeMap::new(),
            Vec::new(),
            None,
            None,
        );
    });

    let mut stream = resp.bytes_stream();
    let mut collected = String::new();
    let deadline = tokio::time::sleep(Duration::from_secs(3));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut deadline => break,
            chunk = stream.next() => {
                match chunk {
                    Some(Ok(bytes)) => {
                        collected.push_str(&String::from_utf8_lossy(&bytes));
                        if collected.contains("backlog entry") && collected.contains("live streamed warning") {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
    }

    assert!(
        collected.contains("backlog entry"),
        "expected backlog entry in SSE stream, got: {collected}"
    );
    assert!(
        collected.contains("live streamed warning"),
        "expected live entry in SSE stream, got: {collected}"
    );

    state.trigger_shutdown();
    server.abort();
}
