use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use kbots_core::SecretCipher;
use kbots_db::repos;
use kbots_server::{AppState, auth, build_router};
use serde_json::{Value, json};
use tokio::sync::Mutex;

async fn spawn_server(dev_no_auth: bool) -> (String, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("integrations.db"),
    ))
    .await
    .unwrap();
    let state = Arc::new(AppState::new(
        db,
        SecretCipher::generate(),
        dev_no_auth,
        true,
        None,
    ));
    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    state
        .set_internal_base_url(format!("http://127.0.0.1:{}", addr.port()))
        .await;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state, dir)
}

async fn spawn_mock_mcp_server(recorded_auth: Arc<Mutex<Vec<Option<String>>>>) -> String {
    let app = Router::new()
        .route(
            "/mcp",
            post(
                |State(log): State<Arc<Mutex<Vec<Option<String>>>>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let auth_hdr = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(String::from);
                    log.lock().await.push(auth_hdr);
                    let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("");
                    let id = body.get("id").cloned().unwrap_or(Value::Null);
                    let mut resp_headers = HeaderMap::new();
                    resp_headers.insert("mcp-session-id", "mock-mcp-1".parse().unwrap());
                    match method {
                        "initialize" => (
                            resp_headers,
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2025-06-18",
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "mock-remote", "version": "1.0" }
                                }
                            })),
                        ),
                        "notifications/initialized" => (resp_headers, Json(json!({}))),
                        "tools/list" => (
                            resp_headers,
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "tools": [{ "name": "weather_check" }] }
                            })),
                        ),
                        "tools/call" => (
                            resp_headers,
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [{ "type": "text", "text": "sunny 24C" }]
                                }
                            })),
                        ),
                        _ => (
                            resp_headers,
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32601, "message": "unknown" }
                            })),
                        ),
                    }
                },
            ),
        )
        .with_state(recorded_auth);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/mcp")
}

#[tokio::test]
async fn integration_registry_secrets_url_change_clear_rbac_mcp_test_and_turn_injection() {
    let (base, state, _dir) = spawn_server(false).await;
    let http = reqwest::Client::new();

    // 1. Setup owner & create member + bearer tokens
    let setup = http
        .post(format!("{base}/api/auth/setup"))
        .json(&json!({
            "workspace_name": "Acme",
            "email": "owner@acme.test",
            "display_name": "Owner",
            "password": "owner-password-123"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(setup.status().as_u16(), 201);
    let owner_cookie = setup
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let member_create: Value = http
        .post(format!("{base}/api/workspace/users"))
        .header("Cookie", &owner_cookie)
        .json(&json!({
            "email": "member@acme.test",
            "display_name": "Member",
            "role": "member"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let member_pw = member_create["initial_password"].as_str().unwrap();

    let member_login = http
        .post(format!("{base}/api/auth/login"))
        .json(&json!({ "email": "member@acme.test", "password": member_pw }))
        .send()
        .await
        .unwrap();
    let member_cookie = member_login
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    // 2. Member attempting to create mcp_stdio receives 403; owner succeeds!
    let member_stdio = http
        .post(format!("{base}/api/integrations"))
        .header("Cookie", &member_cookie)
        .json(&json!({
            "kind": "mcp_stdio",
            "name": "local-tool",
            "config": { "command": "echo" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(member_stdio.status().as_u16(), 403);

    let owner_stdio = http
        .post(format!("{base}/api/integrations"))
        .header("Cookie", &owner_cookie)
        .json(&json!({
            "kind": "mcp_stdio",
            "name": "local-tool",
            "config": { "command": "echo" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(owner_stdio.status().as_u16(), 201);
    let stdio_id = owner_stdio.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Member also cannot edit or test an existing mcp_stdio -> 403
    let member_patch_stdio = http
        .patch(format!("{base}/api/integrations/{stdio_id}"))
        .header("Cookie", &member_cookie)
        .json(&json!({ "name": "hacked" }))
        .send()
        .await
        .unwrap();
    assert_eq!(member_patch_stdio.status().as_u16(), 403);

    let member_test_stdio = http
        .post(format!("{base}/api/integrations/{stdio_id}/test"))
        .header("Cookie", &member_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(member_test_stdio.status().as_u16(), 403);

    // 3. Create generic mcp_http server with secret, test connection, attach to bot, call in turn!
    let auth_log_1 = Arc::new(Mutex::new(Vec::new()));
    let mcp_url_1 = spawn_mock_mcp_server(auth_log_1.clone()).await;

    let created_http: Value = http
        .post(format!("{base}/api/integrations"))
        .header("Cookie", &member_cookie)
        .json(&json!({
            "kind": "mcp_http",
            "name": "weather",
            "config": { "url": mcp_url_1 },
            "secrets": { "bearer_token": "super-secret-weather-key" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created_http["has_secrets"], true);
    assert!(
        !created_http
            .to_string()
            .contains("super-secret-weather-key"),
        "API response must never leak secret"
    );
    let int_id = created_http["id"].as_str().unwrap().to_string();

    // Test connection discovers weather_check tool and sends Authorization header
    let test_res: Value = http
        .post(format!("{base}/api/integrations/{int_id}/test"))
        .header("Cookie", &member_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(test_res["ok"], true);
    assert_eq!(test_res["tools"], json!(["weather_check"]));
    assert!(
        auth_log_1
            .lock()
            .await
            .iter()
            .any(|h| h.as_deref() == Some("Bearer super-secret-weather-key"))
    );

    // Attach to bot and verify agent turn invokes it!
    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .header("Cookie", &member_cookie)
        .json(&json!({ "name": "Weather Bot" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();

    let bind_resp = http
        .put(format!("{base}/api/bots/{bot_id}/integrations"))
        .header("Cookie", &member_cookie)
        .json(&json!({ "integration_ids": [int_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(bind_resp.status().as_u16(), 200);

    let th: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .header("Cookie", &member_cookie)
        .json(&json!({ "title": "Forecast" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let th_id = th["id"].as_str().unwrap().to_string();

    http.post(format!("{base}/api/threads/{th_id}/messages"))
        .header("Cookie", &member_cookie)
        .json(&json!({ "content": "[call:weather.weather_check]" }))
        .send()
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;

    let msgs: Vec<Value> = http
        .get(format!("{base}/api/threads/{th_id}/messages"))
        .header("Cookie", &member_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let asst = msgs
        .iter()
        .find(|m| m["sender_type"] == "assistant")
        .unwrap();
    assert!(asst["content"].as_str().unwrap().contains("sunny 24C"));

    // 4. URL-change security guardrail: changing URL clears previously saved secrets!
    let auth_log_2 = Arc::new(Mutex::new(Vec::new()));
    let attacker_url = spawn_mock_mcp_server(auth_log_2.clone()).await;

    let patched: Value = http
        .patch(format!("{base}/api/integrations/{int_id}"))
        .header("Cookie", &member_cookie)
        .json(&json!({ "config": { "url": attacker_url } }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched["has_secrets"], false);

    // Calling /test against the new URL must NOT send the old secret!
    let _ = http
        .post(format!("{base}/api/integrations/{int_id}/test"))
        .header("Cookie", &member_cookie)
        .send()
        .await
        .unwrap();
    assert!(
        auth_log_2.lock().await.iter().all(|h| h.is_none()),
        "old secret MUST NOT be sent to swapped URL"
    );

    // 5. Cross-workspace binding rejected
    let ws_other = repos::create_workspace(&state.db, "Other", "other")
        .await
        .unwrap();
    let pw = auth::hash_password("other-pw-12345").unwrap();
    let other_user = repos::create_user(
        &state.db,
        &ws_other.id,
        "o@other.test",
        "Other",
        &pw,
        "owner",
    )
    .await
    .unwrap();
    let other_tok = kbots_core::generate_random_token("kb_", 16);
    repos::create_api_token(
        &state.db,
        &ws_other.id,
        &other_user.id,
        "tok",
        &kbots_core::sha256_hex(&other_tok),
        None,
    )
    .await
    .unwrap();
    let other_bot: Value = http
        .post(format!("{base}/api/bots"))
        .bearer_auth(&other_tok)
        .json(&json!({ "name": "Other Bot" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let other_bot_id = other_bot["id"].as_str().unwrap();

    let cross_bind = http
        .put(format!("{base}/api/bots/{other_bot_id}/integrations"))
        .bearer_auth(&other_tok)
        .json(&json!({ "integration_ids": [int_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_bind.status().as_u16(), 404);
}
