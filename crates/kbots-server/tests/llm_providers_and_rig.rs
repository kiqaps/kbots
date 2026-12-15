use std::sync::{
    Arc, Mutex as StdMutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use futures::StreamExt;
use kbots_core::logging::LogCaptureLayer;
use kbots_core::{LogHub, SecretCipher};
use kbots_db::repos::{self, CreateBotParams};
use kbots_harness::OAuthManager;
use kbots_server::observability::SystemLogsResponse;
use kbots_server::{AppState, build_router};
use serde_json::{Value, json};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::str::FromStr;
use tower::ServiceExt;
use tracing_subscriber::layer::SubscriberExt;

async fn test_app(
    dev_no_auth: bool,
    emulator_mode: bool,
    oauth: Option<Arc<OAuthManager>>,
) -> (axum::Router, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("providers_rig.db"),
    ))
    .await
    .unwrap();
    let state = Arc::new(AppState::new_with_oauth(
        db,
        SecretCipher::generate(),
        dev_no_auth,
        emulator_mode,
        None,
        Duration::from_secs(900),
        oauth.unwrap_or_else(|| Arc::new(OAuthManager::new())),
    ));
    (build_router(state.clone()), state, dir)
}

async fn read_json(resp: Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "invalid JSON body ({e}): {}",
            String::from_utf8_lossy(&bytes)
        )
    })
}

async fn setup_owner_and_member(app: &Router) -> (String, String, String) {
    let setup_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/setup")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "workspace_name": "Rig RBAC Workspace",
                        "email": "owner@example.com",
                        "display_name": "Workspace Owner",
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
    let setup_json = read_json(setup_resp).await;
    let ws_id = setup_json["workspace"]["id"].as_str().unwrap().to_string();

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
                        "display_name": "Workspace Member",
                        "role": "member"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_resp.status(), StatusCode::CREATED);
    let member_json = read_json(member_resp).await;
    let member_pw = member_json["initial_password"].as_str().unwrap();

    let login_resp = app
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
    assert_eq!(login_resp.status(), StatusCode::OK);
    let member_cookie = login_resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    (ws_id, owner_cookie, member_cookie)
}

fn unsigned_jwt(claims: Value) -> String {
    let hdr = BASE64_URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
    let payload = BASE64_URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
    format!("{hdr}.{payload}.sig")
}

#[derive(Clone, Default)]
struct MockOpenAiServerState {
    chat_requests: Arc<StdMutex<Vec<(HeaderMap, Value)>>>,
    models_headers: Arc<StdMutex<Vec<HeaderMap>>>,
}

async fn spawn_mock_openai_server(state: MockOpenAiServerState) -> String {
    let app = Router::new()
        .route(
            "/v1/models",
            get(|State(st): State<MockOpenAiServerState>, headers: HeaderMap| async move {
                st.models_headers.lock().unwrap().push(headers);
                Json(json!({
                    "object": "list",
                    "data": [
                        { "id": "gpt-mock", "object": "model" },
                        { "id": "gpt-4o-mini", "object": "model" }
                    ]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|State(st): State<MockOpenAiServerState>, headers: HeaderMap, Json(body): Json<Value>| async move {
                st.chat_requests.lock().unwrap().push((headers, body.clone()));
                let msgs = body["messages"].as_array().unwrap();
                let tool_result_msg = msgs.iter().find(|m| m["role"] == "tool");
                let chunks = if let Some(tool_msg) = tool_result_msg {
                    let tool_content = tool_msg["content"].as_str().unwrap_or("");
                    assert!(
                        tool_content.contains("Saved as #"),
                        "expected internal memory_note output in follow-up turn, got: {tool_content}"
                    );
                    vec![
                        format!(
                            "data: {}\n\n",
                            json!({"id":"c2","object":"chat.completion.chunk","created":2,"model":"gpt-mock","choices":[{"index":0,"delta":{"role":"assistant","content":"Memory saved via Rig and MCP."},"finish_reason":null}]})
                        ),
                        format!(
                            "data: {}\n\n",
                            json!({"id":"c2","object":"chat.completion.chunk","created":2,"model":"gpt-mock","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":70,"completion_tokens":12,"total_tokens":82}})
                        ),
                        "data: [DONE]\n\n".to_string(),
                    ]
                } else {
                    vec![
                        format!(
                            "data: {}\n\n",
                            json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"gpt-mock","choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"Checking memory need. "},"finish_reason":null}]})
                        ),
                        format!(
                            "data: {}\n\n",
                            json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"gpt-mock","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_mem_1","type":"function","function":{"name":"kbots__memory_note","arguments":"{\"text\":\"rig_e2e: saved_via_rig\"}"}}]},"finish_reason":null}]})
                        ),
                        format!(
                            "data: {}\n\n",
                            json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"gpt-mock","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":45,"completion_tokens":18,"total_tokens":63}})
                        ),
                        "data: [DONE]\n\n".to_string(),
                    ]
                };
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(Body::from(chunks.concat()))
                    .unwrap()
            }),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

#[tokio::test]
async fn provider_crud_encryption_at_rest_adr004_guardrail_and_system_probe() {
    let mock_state = MockOpenAiServerState::default();
    let mock_v1 = spawn_mock_openai_server(mock_state.clone()).await;
    let (app, state, _dir) = test_app(true, false, None).await;

    // 1. Create OpenAI-compatible provider with API key + custom header
    let create_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "kind": "openai_compatible",
                        "name": "Gateway Primary",
                        "base_url": mock_v1,
                        "api_mode": "chat",
                        "default_model": "gpt-mock",
                        "api_key": "sk-test-secret-key-999",
                        "custom_headers": { "X-Proxy-Secret": "hdr-secret-42" },
                        "is_default": true,
                        "enabled": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let create_bytes = axum::body::to_bytes(create_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let create_text = String::from_utf8_lossy(&create_bytes);
    assert!(
        !create_text.contains("sk-test-secret-key-999"),
        "API response must never leak API key: {create_text}"
    );
    assert!(
        !create_text.contains("hdr-secret-42"),
        "API response must never leak custom header values: {create_text}"
    );
    let created: Value = serde_json::from_slice(&create_bytes).unwrap();
    let prov_id = created["id"].as_str().unwrap().to_string();
    let ws_id = created["workspace_id"].as_str().unwrap().to_string();
    assert_eq!(created["has_api_key"], true);
    assert_eq!(created["has_custom_headers"], true);
    assert_eq!(created["custom_header_keys"], json!(["X-Proxy-Secret"]));
    assert_eq!(created["is_default"], true);
    assert_eq!(created["api_mode"], "chat");

    // Verify encrypted_secrets_blob at rest in SQLite contains no plaintext secret
    let raw_row = repos::get_llm_provider(&state.db, &ws_id, &prov_id)
        .await
        .unwrap();
    let blob = raw_row
        .encrypted_secrets_blob
        .expect("secrets blob must be persisted");
    assert!(
        !blob
            .windows("sk-test-secret-key-999".len())
            .any(|w| w == b"sk-test-secret-key-999"),
        "SQLite encrypted blob leaked plaintext API key"
    );
    assert!(
        !blob
            .windows("hdr-secret-42".len())
            .any(|w| w == b"hdr-secret-42"),
        "SQLite encrypted blob leaked plaintext custom header value"
    );

    // 2. Probe provider via /api/providers/{id}/probe
    let probe_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/providers/{prov_id}/probe"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(probe_resp.status(), StatusCode::OK);
    let probe_json = read_json(probe_resp).await;
    assert_eq!(probe_json["ok"], true);
    assert!(
        probe_json["models"]
            .as_array()
            .unwrap()
            .contains(&json!("gpt-mock"))
    );

    // Verify upstream saw Authorization Bearer and decrypted custom header
    {
        let hdrs = mock_state.models_headers.lock().unwrap();
        assert_eq!(hdrs.len(), 1);
        assert_eq!(
            hdrs[0].get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer sk-test-secret-key-999")
        );
        assert_eq!(
            hdrs[0].get("x-proxy-secret").and_then(|v| v.to_str().ok()),
            Some("hdr-secret-42")
        );
    }

    // 3. System harness endpoints reflect Rig runtime and probe against provider
    let harnesses_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/system/harnesses")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(harnesses_resp.status(), StatusCode::OK);
    let harnesses = read_json(harnesses_resp).await;
    let rig_entry = harnesses
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["kind"] == "rig")
        .expect("rig harness entry must be returned");
    assert_eq!(rig_entry["available"], true);
    assert!(
        rig_entry["configured_providers"]
            .as_array()
            .unwrap()
            .contains(&json!("Gateway Primary"))
    );

    let sys_probe_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/system/harnesses/probe")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "provider_id": prov_id, "model": "gpt-mock" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sys_probe_resp.status(), StatusCode::OK);
    let sys_probe = read_json(sys_probe_resp).await;
    assert_eq!(sys_probe["available"], true);
    assert_eq!(sys_probe["kind"], "rig");

    // 4a. ADR-004 guardrail: same-origin path change preserves stored secrets
    let same_origin_url = format!("{mock_v1}/sub");
    let put_same_origin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/providers/{prov_id}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "base_url": same_origin_url,
                        "api_mode": "responses"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_same_origin.status(), StatusCode::OK);
    let updated_same = read_json(put_same_origin).await;
    assert_eq!(updated_same["has_api_key"], true);
    assert_eq!(updated_same["has_custom_headers"], true);
    assert_eq!(updated_same["api_mode"], "responses");

    // 4b. ADR-004 guardrail: changing origin WITHOUT supplying new secrets clears stored secrets
    let put_diff_origin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/providers/{prov_id}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "base_url": "http://127.0.0.1:19999/v1"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_diff_origin.status(), StatusCode::OK);
    let cleared = read_json(put_diff_origin).await;
    assert_eq!(cleared["has_api_key"], false);
    assert_eq!(cleared["has_custom_headers"], false);
    assert_eq!(cleared["custom_header_keys"], json!([]));
    let row_after_clear = repos::get_llm_provider(&state.db, &ws_id, &prov_id)
        .await
        .unwrap();
    assert!(row_after_clear.encrypted_secrets_blob.is_none());

    // 4c. ADR-004 guardrail: changing origin WITH new api_key stores replacement secret
    let put_diff_with_key = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/providers/{prov_id}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "base_url": "http://localhost:19998/v1",
                        "api_key": "sk-new-origin-secret-456"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_diff_with_key.status(), StatusCode::OK);
    let replaced = read_json(put_diff_with_key).await;
    assert_eq!(replaced["has_api_key"], true);
    assert_eq!(replaced["has_custom_headers"], false);

    // 5. Delete provider
    let del_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/providers/{prov_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::NO_CONTENT);

    let list_after = read_json(
        app.oneshot(
            Request::builder()
                .uri("/api/providers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(list_after, json!([]));
}

#[tokio::test]
async fn provider_rbac_member_reads_redacted_but_mutations_and_oauth_forbidden() {
    let (app, _state, _dir) = test_app(false, false, None).await;
    let (_ws_id, owner_cookie, member_cookie) = setup_owner_and_member(&app).await;

    // Owner creates provider with secrets
    let created_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers")
                .header(header::COOKIE, &owner_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "kind": "openai_compatible",
                        "name": "Owner Provider",
                        "base_url": "https://api.openai.com/v1",
                        "api_mode": "responses",
                        "api_key": "sk-rbac-secret-888",
                        "custom_headers": { "X-Internal-Token": "tok-rbac-777" },
                        "is_default": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(created_resp.status(), StatusCode::CREATED);
    let prov_id = read_json(created_resp).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Workspace member gets 200 OK redacted list on GET /api/providers
    let member_list_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/providers")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_list_resp.status(), StatusCode::OK);
    let member_list_bytes = axum::body::to_bytes(member_list_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let member_list_text = String::from_utf8_lossy(&member_list_bytes);
    assert!(!member_list_text.contains("sk-rbac-secret-888"));
    assert!(!member_list_text.contains("tok-rbac-777"));
    let member_list: Value = serde_json::from_slice(&member_list_bytes).unwrap();
    assert_eq!(member_list[0]["name"], "Owner Provider");
    assert_eq!(member_list[0]["has_api_key"], true);
    assert_eq!(
        member_list[0]["custom_header_keys"],
        json!(["X-Internal-Token"])
    );

    // Every write/probe/OAuth endpoint is strictly 403 Forbidden for members
    let forbidden_cases = vec![
        (
            "POST",
            "/api/providers".to_string(),
            json!({
                "kind": "openai_compatible",
                "name": "Blocked",
                "base_url": "https://api.openai.com/v1"
            }),
        ),
        (
            "PUT",
            format!("/api/providers/{prov_id}"),
            json!({ "name": "Renamed" }),
        ),
        ("DELETE", format!("/api/providers/{prov_id}"), json!(null)),
        (
            "POST",
            format!("/api/providers/{prov_id}/probe"),
            json!(null),
        ),
        (
            "POST",
            "/api/providers/discover-models".to_string(),
            json!({ "base_url": "https://api.openai.com/v1" }),
        ),
        (
            "POST",
            "/api/providers/openai-oauth/device/start".to_string(),
            json!({}),
        ),
        (
            "POST",
            "/api/providers/openai-oauth/device/poll".to_string(),
            json!({ "session_id": "oauthdev_missing" }),
        ),
        (
            "POST",
            format!("/api/providers/{prov_id}/disconnect"),
            json!(null),
        ),
    ];

    for (method, uri, body_val) in forbidden_cases {
        let mut builder = Request::builder()
            .method(method)
            .uri(&uri)
            .header(header::COOKIE, &member_cookie);
        let body = if body_val.is_null() {
            Body::empty()
        } else {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(body_val.to_string())
        };
        let resp = app
            .clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "expected 403 Forbidden for member calling {method} {uri}"
        );
    }
}

#[derive(Clone, Default)]
struct MockOAuthServerState {
    approved: Arc<AtomicUsize>,
    token_exchange_count: Arc<AtomicUsize>,
    revoke_calls: Arc<StdMutex<Vec<String>>>,
}

#[tokio::test]
async fn openai_oauth_device_code_poll_reconnect_and_disconnect() {
    let st = MockOAuthServerState::default();
    let future_exp = chrono::Utc::now().timestamp() + 3600;
    let access_jwt = unsigned_jwt(json!({
        "exp": future_exp,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct_srv_1",
            "chatgpt_plan_type": "plus"
        }
    }));
    let id_jwt = unsigned_jwt(json!({
        "email": "srv@example.com",
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct_srv_1",
            "chatgpt_plan_type": "plus"
        }
    }));

    let st_auth = st.clone();
    let acc_clone = access_jwt.clone();
    let id_clone = id_jwt.clone();
    let auth_app = Router::new()
        .route(
            "/api/accounts/deviceauth/usercode",
            post(|| async {
                Json(json!({
                    "device_auth_id": "dev_srv_1",
                    "user_code": "KBOT-4242",
                    // 0s so consecutive server endpoint polls in tests run without artificial delay
                    "interval": "0"
                }))
            }),
        )
        .route(
            "/api/accounts/deviceauth/token",
            post(|State(st): State<MockOAuthServerState>| async move {
                if st.approved.load(Ordering::SeqCst) == 0 {
                    return (
                        StatusCode::NOT_FOUND,
                        Json(json!({ "error": "authorization_pending" })),
                    )
                        .into_response();
                }
                Json(json!({
                    "authorization_code": "code_srv_ok",
                    "code_verifier": "verifier_srv_secret"
                }))
                .into_response()
            }),
        )
        .route(
            "/oauth/token",
            post(move |State(st): State<MockOAuthServerState>| {
                let acc = acc_clone.clone();
                let id = id_clone.clone();
                async move {
                    let n = st.token_exchange_count.fetch_add(1, Ordering::SeqCst) + 1;
                    Json(json!({
                        "access_token": acc,
                        "refresh_token": format!("rt_srv_{n}"),
                        "id_token": id
                    }))
                }
            }),
        )
        .route(
            "/api/accounts/oauth/revoke",
            post(
                |State(st): State<MockOAuthServerState>, body: Bytes| async move {
                    st.revoke_calls
                        .lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&body).to_string());
                    StatusCode::OK
                },
            ),
        )
        .with_state(st_auth);

    let codex_app = Router::new().route(
        "/models",
        get(|| async {
            Json(json!({
                "models": [{ "slug": "gpt-5.4" }, { "slug": "gpt-5-codex" }]
            }))
        }),
    );

    let auth_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let auth_url = format!("http://{}", auth_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(auth_listener, auth_app).await;
    });

    let codex_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let codex_url = format!("http://{}", codex_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(codex_listener, codex_app).await;
    });

    let expected_verify_uri = format!("{auth_url}/codex/device");
    let oauth = Arc::new(OAuthManager::with_test_endpoints(auth_url, Some(codex_url)));
    let (app, state, _dir) = test_app(true, false, Some(oauth)).await;

    // 1. Start device auth flow
    let start_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/openai-oauth/device/start")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "ChatGPT Sub",
                        "default_model": "gpt-5.4",
                        "is_default": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(start_resp.status(), StatusCode::OK);
    let start_json = read_json(start_resp).await;
    let session_id = start_json["session_id"].as_str().unwrap().to_string();
    assert_eq!(start_json["user_code"], "KBOT-4242");
    assert_eq!(start_json["verification_uri"], expected_verify_uri);

    // 2. Poll before user confirms -> pending
    let poll_pending = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/openai-oauth/device/poll")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "session_id": session_id }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(poll_pending.status(), StatusCode::OK);
    assert_eq!(read_json(poll_pending).await["status"], "pending");

    // 3. Approve on mock auth server and wait past 1s minimum poll interval -> next poll connects
    st.approved.store(1, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1050)).await;
    let poll_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/openai-oauth/device/poll")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "session_id": session_id }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(poll_ok.status(), StatusCode::OK);
    let poll_ok_bytes = axum::body::to_bytes(poll_ok.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let poll_ok_text = String::from_utf8_lossy(&poll_ok_bytes);
    assert!(!poll_ok_text.contains(&access_jwt));
    assert!(!poll_ok_text.contains("rt_srv_1"));
    let poll_ok_json: Value = serde_json::from_slice(&poll_ok_bytes).unwrap();
    assert_eq!(poll_ok_json["status"], "connected");
    let prov = &poll_ok_json["provider"];
    assert_eq!(prov["kind"], "openai_oauth");
    assert_eq!(prov["oauth_connected"], true);
    assert_eq!(prov["oauth_account_id"], "acct_srv_1");
    assert_eq!(prov["oauth_email"], "srv@example.com");
    assert_eq!(prov["oauth_plan_type"], "plus");
    let prov_id = prov["id"].as_str().unwrap().to_string();
    let ws_id = prov["workspace_id"].as_str().unwrap().to_string();

    // Verify encrypted OAuth bundle in SQLite does not expose plaintext access token
    let row = repos::get_llm_provider(&state.db, &ws_id, &prov_id)
        .await
        .unwrap();
    let blob = row.encrypted_secrets_blob.expect("oauth blob required");
    assert!(
        !blob
            .windows(access_jwt.len())
            .any(|w| w == access_jwt.as_bytes())
    );

    // 4. In-place reconnect updates existing provider_id instead of creating a duplicate
    let reauth_start = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/providers/openai-oauth/device/start")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "provider_id": prov_id }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let sess2 = reauth_start["session_id"].as_str().unwrap().to_string();
    let reauth_done = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/providers/openai-oauth/device/poll")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "session_id": sess2 }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(reauth_done["status"], "connected");
    assert_eq!(reauth_done["provider"]["id"], prov_id);
    let providers_list = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/api/providers")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(providers_list.as_array().unwrap().len(), 1);

    // 5. Probe OAuth provider hits Codex /models (both /probe and /discover-models)
    let probe_ok = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/providers/{prov_id}/probe"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(probe_ok["ok"], true);
    assert!(
        probe_ok["models"]
            .as_array()
            .unwrap()
            .contains(&json!("gpt-5.4"))
    );

    let discover_oauth = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/providers/discover-models")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "provider_id": prov_id }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(discover_oauth["ok"], true);
    assert!(
        discover_oauth["models"]
            .as_array()
            .unwrap()
            .contains(&json!("gpt-5.4"))
    );

    // 6. Disconnect revokes and clears stored secrets
    let disc_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/providers/{prov_id}/disconnect"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(disc_resp.status(), StatusCode::OK);
    let disc_json = read_json(disc_resp).await;
    assert_eq!(disc_json["warnings"], json!([]));
    assert_eq!(disc_json["provider"]["oauth_connected"], false);
    assert!(!st.revoke_calls.lock().unwrap().is_empty());

    let probe_after = read_json(
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/providers/{prov_id}/probe"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(probe_after["ok"], false);
}

#[tokio::test]
async fn rig_end_to_end_chat_mcp_tools_metrics_thinking_and_routine_run() {
    let mock_state = MockOpenAiServerState::default();
    let mock_v1 = spawn_mock_openai_server(mock_state.clone()).await;

    let (app, state, _dir) = test_app(true, false, None).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://127.0.0.1:{}", addr.port());
    state.set_internal_base_url(base.clone()).await;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let http = reqwest::Client::new();

    // 1. Configure default openai_compatible provider
    let prov: Value = http
        .post(format!("{base}/api/providers"))
        .json(&json!({
            "kind": "openai_compatible",
            "name": "Mock OpenAI Rig",
            "base_url": mock_v1,
            "api_mode": "chat",
            "default_model": "gpt-mock",
            "api_key": "sk-e2e-mock-key-123",
            "is_default": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let prov_id = prov["id"].as_str().unwrap().to_string();

    // 2. Create production Rig bot & thread (no emulator)
    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Rig Prod Bot",
            "harness_type": "rig",
            "harness_model": "gpt-mock",
            "harness_config": { "provider_id": prov_id, "max_turns": 8 },
            "sandbox_provider": "none"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bot["harness_type"], "rig");
    let bot_id = bot["id"].as_str().unwrap().to_string();
    let ws_id = bot["workspace_id"].as_str().unwrap().to_string();

    let thread: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "Rig E2E Chat" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = thread["id"].as_str().unwrap().to_string();

    // 3. Send message and consume /stream SSE
    let send_resp = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({ "content": "Save memory key rig_e2e via MCP" }))
        .send()
        .await
        .unwrap();
    assert_eq!(send_resp.status().as_u16(), 201);

    let sse_resp = http
        .get(format!("{base}/api/threads/{thread_id}/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status().as_u16(), 200);
    let mut stream = sse_resp.bytes_stream();
    let mut sse_buf = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(500), stream.next()).await
        {
            sse_buf.push_str(&String::from_utf8_lossy(&chunk));
            if sse_buf.contains("event: message_completed") || sse_buf.contains("event: error") {
                break;
            }
        }
    }

    assert!(
        sse_buf.contains("event: thinking_delta"),
        "expected thinking_delta in SSE: {sse_buf}"
    );
    assert!(
        sse_buf.contains("event: tool_call_start"),
        "expected tool_call_start in SSE: {sse_buf}"
    );
    assert!(
        sse_buf.contains("\"server_name\":\"kbots\"")
            && sse_buf.contains("\"tool_name\":\"memory_note\""),
        "expected exact kbots/memory_note attribution in SSE: {sse_buf}"
    );
    assert!(
        sse_buf.contains("event: tool_call_result"),
        "expected tool_call_result in SSE: {sse_buf}"
    );
    assert!(
        sse_buf.contains("event: text_delta"),
        "expected text_delta in SSE: {sse_buf}"
    );
    assert!(
        sse_buf.contains("event: message_completed"),
        "expected message_completed in SSE: {sse_buf}"
    );
    assert!(
        sse_buf.contains("\"input_tokens\":115") && sse_buf.contains("\"output_tokens\":30"),
        "expected aggregated usage on message_completed: {sse_buf}"
    );

    // 4. Verify memory persisted by real `/mcp/internal` call
    let wake: Value = http
        .get(format!("{base}/api/bots/{bot_id}/memory"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wake["total_memories"], 1);
    assert!(
        wake["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["kind"] == "memory" && m["text"] == "rig_e2e: saved_via_rig"),
        "expected rig_e2e memory saved via internal MCP, got: {wake:?}"
    );

    // 5. Verify persisted assistant message has full text, thinking_content, and token counts
    let msgs: Vec<Value> = http
        .get(format!("{base}/api/threads/{thread_id}/messages"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let asst = msgs
        .iter()
        .find(|m| m["sender_type"] == "assistant")
        .expect("assistant message must exist");
    assert_eq!(asst["status"], "completed");
    assert_eq!(asst["content"], "Memory saved via Rig and MCP.");
    assert_eq!(asst["input_tokens"], 115);
    assert_eq!(asst["output_tokens"], 30);
    assert_eq!(asst["thinking_content"], "Checking memory need. ");

    let db_msg = repos::get_message(&state.db, &ws_id, asst["id"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(db_msg.input_tokens, Some(115));
    assert_eq!(db_msg.output_tokens, Some(30));
    assert_eq!(
        db_msg.thinking_content.as_deref(),
        Some("Checking memory need. ")
    );

    // 6. Trigger a routine on the Rig bot and verify production execution succeeds
    let routine_create: Value = http
        .post(format!("{base}/api/bots/{bot_id}/routines"))
        .json(&json!({
            "name": "Rig Scheduled Check",
            "prompt": "Check status and save memory",
            "trigger_type": "webhook"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let routine_id = routine_create["routine"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let run_resp = http
        .post(format!("{base}/api/routines/{routine_id}/run"))
        .send()
        .await
        .unwrap();
    assert_eq!(run_resp.status().as_u16(), 202);

    let mut run_status = String::new();
    for _ in 0..40 {
        let runs: Vec<Value> = http
            .get(format!("{base}/api/routines/{routine_id}/runs"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(first) = runs.first() {
            run_status = first["status"].as_str().unwrap_or("").to_string();
            if run_status == "succeeded" || run_status == "failed" {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(run_status, "succeeded");
}

#[tokio::test]
async fn structured_log_redaction_and_legacy_acp_migration() {
    // 1. Test structured log redaction end-to-end through LogCaptureLayer + GET /api/system/logs
    let hub = LogHub::new_unattached();
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("logs_test.db"),
    ))
    .await
    .unwrap();
    let state = Arc::new(
        AppState::new(db, SecretCipher::generate(), false, false, None).with_log_hub(hub.clone()),
    );
    let app = build_router(state);
    let (_ws_id, owner_cookie, _member_cookie) = setup_owner_and_member(&app).await;

    let subscriber = tracing_subscriber::registry().with(LogCaptureLayer::new(hub.clone()));
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!(
            target: "kbots_harness::oauth",
            api_key = "sk-proj-secret123456",
            custom_headers = "{\"X-Auth\":\"top-secret\"}",
            code_verifier = "ver_secret_987654",
            authorization_code = "authcode_987654",
            user_code = "ABCD-9999",
            has_api_key = true,
            has_custom_headers = false,
            "Upstream failed with key sk-abcdef123456"
        );
    });

    let logs_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/system/logs?target=oauth")
                .header(header::COOKIE, &owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logs_resp.status(), StatusCode::OK);
    let parsed: SystemLogsResponse = serde_json::from_slice(
        &axum::body::to_bytes(logs_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(parsed.entries.len(), 1);
    let entry = &parsed.entries[0];
    assert_eq!(entry.message, "Upstream failed with key sk-[REDACTED]");
    assert_eq!(entry.fields.get("api_key"), Some(&json!("[REDACTED]")));
    assert_eq!(
        entry.fields.get("custom_headers"),
        Some(&json!("[REDACTED]"))
    );
    assert_eq!(
        entry.fields.get("code_verifier"),
        Some(&json!("[REDACTED]"))
    );
    assert_eq!(
        entry.fields.get("authorization_code"),
        Some(&json!("[REDACTED]"))
    );
    assert_eq!(entry.fields.get("user_code"), Some(&json!("[REDACTED]")));
    assert_eq!(entry.fields.get("has_api_key"), Some(&json!(true)));
    assert_eq!(entry.fields.get("has_custom_headers"), Some(&json!(false)));

    // 2. Test legacy pre-0003 `acp` bot migration through `GET /api/bots`
    let mig_opts = SqliteConnectOptions::from_str("sqlite::memory:")
        .unwrap()
        .foreign_keys(true);
    let mig_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(mig_opts)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../kbots-db/migrations/0001_bootstrap.sql"))
        .execute(&mig_pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../kbots-db/migrations/0002_v1_schema.sql"))
        .execute(&mig_pool)
        .await
        .unwrap();

    let (ws, _dev_owner) = repos::get_or_seed_dev_owner(&mig_pool, "test-dev-owner-hash")
        .await
        .unwrap();
    repos::create_bot(
        &mig_pool,
        CreateBotParams {
            workspace_id: &ws.id,
            name: "Legacy ACP Bot",
            description: "Pre-0003 bot",
            system_prompt: "hello",
            harness_type: "acp",
            harness_model: Some("gpt-4o"),
            harness_config_json: r#"{"preset":"omp","command":"omp","args":["acp"],"env":{"X":"1"},"temperature":0.4}"#,
            sandbox_provider: "none",
            sandbox_config_json: "{}",
        },
    )
    .await
    .unwrap();

    sqlx::raw_sql(include_str!(
        "../../kbots-db/migrations/0003_rig_providers_and_usage.sql"
    ))
    .execute(&mig_pool)
    .await
    .unwrap();

    let mig_state = Arc::new(AppState::new(
        mig_pool,
        SecretCipher::generate(),
        true,
        false,
        None,
    ));
    let mig_app = build_router(mig_state);
    let bots_resp = mig_app
        .oneshot(
            Request::builder()
                .uri("/api/bots")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bots_resp.status(), StatusCode::OK);
    let bots = read_json(bots_resp).await;
    assert_eq!(bots.as_array().unwrap().len(), 1);
    assert_eq!(bots[0]["harness_type"], "rig");
    assert_eq!(bots[0]["harness_config"], json!({ "temperature": 0.4 }));
}

#[tokio::test]
async fn discover_models_supports_unsaved_credentials_existing_providers_and_adr004() {
    let mock_state_1 = MockOpenAiServerState::default();
    let mock_v1 = spawn_mock_openai_server(mock_state_1.clone()).await;

    let mock_state_2 = MockOpenAiServerState::default();
    let mock_v2 = spawn_mock_openai_server(mock_state_2.clone()).await;

    let (app, _state, _dir) = test_app(true, false, None).await;

    // 1. Missing base_url and provider_id -> 400 Bad Request
    let bad_req = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/discover-models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_req.status(), StatusCode::BAD_REQUEST);

    // 2. Unsaved OpenAI-compatible discovery sends API key + custom headers and returns sorted models
    let unsaved_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/discover-models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "base_url": mock_v1,
                        "api_mode": "chat",
                        "api_key": "sk-unsaved-discover-key",
                        "custom_headers": { "X-Discover-Trace": "onboarding-1" }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unsaved_resp.status(), StatusCode::OK);
    let unsaved_json = read_json(unsaved_resp).await;
    assert_eq!(unsaved_json["ok"], true);
    assert_eq!(unsaved_json["models"], json!(["gpt-4o-mini", "gpt-mock"]));
    {
        let hdrs = mock_state_1.models_headers.lock().unwrap();
        assert_eq!(hdrs.len(), 1);
        assert_eq!(
            hdrs[0].get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer sk-unsaved-discover-key")
        );
        assert_eq!(
            hdrs[0]
                .get("x-discover-trace")
                .and_then(|v| v.to_str().ok()),
            Some("onboarding-1")
        );
    }

    // 3. Save a provider with encrypted secrets, then discover via provider_id (reuses stored secrets)
    let created = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/providers")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "kind": "openai_compatible",
                            "name": "Saved Gateway",
                            "base_url": mock_v1,
                            "api_mode": "chat",
                            "api_key": "sk-stored-secret",
                            "custom_headers": { "X-Stored-Header": "secret-hdr" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let prov_id = created["id"].as_str().unwrap();

    let saved_discover = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/providers/discover-models")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "provider_id": prov_id }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(saved_discover["ok"], true);
    {
        let hdrs = mock_state_1.models_headers.lock().unwrap();
        assert_eq!(hdrs.len(), 2);
        assert_eq!(
            hdrs[1].get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer sk-stored-secret")
        );
        assert_eq!(
            hdrs[1].get("x-stored-header").and_then(|v| v.to_str().ok()),
            Some("secret-hdr")
        );
    }

    // 4. ADR-004 guardrail: discovering with a DIFFERENT base_url origin must NOT forward stored secrets
    let changed_origin_discover = read_json(
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/discover-models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "provider_id": prov_id,
                        "base_url": mock_v2
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(changed_origin_discover["ok"], true);
    {
        let hdrs = mock_state_2.models_headers.lock().unwrap();
        assert_eq!(hdrs.len(), 1);
        assert!(
            hdrs[0].get("authorization").is_none(),
            "ADR-004 violation: stored API key leaked to new origin during discovery"
        );
        assert!(
            hdrs[0].get("x-stored-header").is_none(),
            "ADR-004 violation: stored custom header leaked to new origin during discovery"
        );
    }
}

#[tokio::test]
async fn rig_bot_requires_harness_model_and_member_can_discover_saved_provider_models() {
    let mock_state = MockOpenAiServerState::default();
    let mock_v1 = spawn_mock_openai_server(mock_state).await;
    let (app, _state, _dir) = test_app(false, false, None).await;
    let (_ws_id, owner_cookie, member_cookie) = setup_owner_and_member(&app).await;

    // 1. Owner creates an enabled default provider and a disabled provider
    let enabled_prov = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/providers")
                    .header(header::COOKIE, &owner_cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "kind": "openai_compatible",
                            "name": "Workspace OpenAI",
                            "base_url": mock_v1,
                            "api_mode": "chat",
                            "default_model": "gpt-4o-mini",
                            "api_key": "sk-member-discover-secret",
                            "is_default": true,
                            "enabled": true
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let enabled_prov_id = enabled_prov["id"].as_str().unwrap().to_string();

    let disabled_prov = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/providers")
                    .header(header::COOKIE, &owner_cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "kind": "openai_compatible",
                            "name": "Disabled OpenAI",
                            "base_url": mock_v1,
                            "api_mode": "chat",
                            "is_default": false,
                            "enabled": false
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let disabled_prov_id = disabled_prov["id"].as_str().unwrap().to_string();

    // 2. Member can discover models for an enabled saved provider (without seeing secrets)
    let member_discover_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/discover-models")
                .header(header::COOKIE, &member_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "provider_id": enabled_prov_id }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_discover_resp.status(), StatusCode::OK);
    let member_discover_bytes = axum::body::to_bytes(member_discover_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let member_discover_text = String::from_utf8_lossy(&member_discover_bytes);
    assert!(!member_discover_text.contains("sk-member-discover-secret"));
    let member_discover: Value = serde_json::from_slice(&member_discover_bytes).unwrap();
    assert_eq!(member_discover["ok"], true);
    assert_eq!(
        member_discover["models"],
        json!(["gpt-4o-mini", "gpt-mock"])
    );

    // 3. Member can discover models for the resolved workspace default provider
    let member_default_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/discover-models")
                .header(header::COOKIE, &member_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "use_default": true }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_default_resp.status(), StatusCode::OK);
    let member_default = read_json(member_default_resp).await;
    assert_eq!(member_default["ok"], true);
    assert_eq!(member_default["models"], json!(["gpt-4o-mini", "gpt-mock"]));

    // 4. Member cannot supply base_url override alongside provider_id (403) or discover disabled provider (400)
    let member_override_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/discover-models")
                .header(header::COOKIE, &member_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "provider_id": enabled_prov_id,
                        "base_url": "http://127.0.0.1:19999/v1"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_override_resp.status(), StatusCode::FORBIDDEN);

    let member_disabled_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/discover-models")
                .header(header::COOKIE, &member_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "provider_id": disabled_prov_id }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_disabled_resp.status(), StatusCode::BAD_REQUEST);

    // 5. Creating a Rig bot without harness_model (or blank) fails with 400 Bad Request
    for bad_body in [
        json!({ "name": "Missing Model Bot" }),
        json!({ "name": "Blank Model Bot", "harness_model": "   " }),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/bots")
                    .header(header::COOKIE, &member_cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(bad_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    // 6. Creating a Rig bot with harness_model succeeds and trims whitespace; PATCH cannot clear it
    let created_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/bots")
                .header(header::COOKIE, &member_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "Modeled Bot",
                        "harness_model": "  gpt-4o-mini  ",
                        "harness_config": { "provider_id": enabled_prov_id }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(created_resp.status(), StatusCode::CREATED);
    let created_bot = read_json(created_resp).await;
    assert_eq!(created_bot["harness_model"], "gpt-4o-mini");
    let bot_id = created_bot["id"].as_str().unwrap();

    for clear_body in [
        json!({ "harness_model": null }),
        json!({ "harness_model": "   " }),
    ] {
        let patch_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri(format!("/api/bots/{bot_id}"))
                    .header(header::COOKIE, &member_cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(clear_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(patch_resp.status(), StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn automatic_thread_title_generation_uses_configured_model_and_emits_sse() {
    let seen_models: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
    let seen_models_srv = seen_models.clone();

    let mock_router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let seen = seen_models_srv.clone();
            async move {
                let model = body["model"].as_str().unwrap_or("").to_string();
                seen.lock().unwrap().push(model.clone());
                let text = if model == "title-fast-model" {
                    "\"Kubernetes Pod Crash Investigation.\""
                } else {
                    "I can help debug your Kubernetes pod."
                };
                let chunks = [
                    format!(
                        "data: {}\n\n",
                        json!({"id":"t1","object":"chat.completion.chunk","created":1,"model":model,"choices":[{"index":0,"delta":{"role":"assistant","content":text},"finish_reason":null}]})
                    ),
                    format!(
                        "data: {}\n\n",
                        json!({"id":"t1","object":"chat.completion.chunk","created":1,"model":model,"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})
                    ),
                    "data: [DONE]\n\n".to_string(),
                ];
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(Body::from(chunks.concat()))
                    .unwrap()
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });
    let mock_v1 = format!("http://{addr}/v1");

    let (app, state, _dir) = test_app(true, false, None).await;

    // 1. Create provider & configure dedicated thread title model
    let created_prov = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/providers")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "kind": "openai_compatible",
                            "name": "Title Test Gateway",
                            "base_url": mock_v1,
                            "api_mode": "chat",
                            "default_model": "chat-main-model",
                            "is_default": true,
                            "enabled": true
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let prov_id = created_prov["id"].as_str().unwrap();

    let set_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/workspace/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "thread_title_provider_id": prov_id,
                        "thread_title_model": "title-fast-model"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(set_resp.status(), StatusCode::OK);

    // 2. Create bot & placeholder-titled thread ("New Chat")
    let bot = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/bots")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "name": "Ops Bot",
                            "harness_type": "rig",
                            "harness_model": "chat-main-model",
                            "sandbox_provider": "none"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let bot_id = bot["id"].as_str().unwrap();

    let thread = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/bots/{bot_id}/threads"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "title": "New Chat" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let thread_id = thread["id"].as_str().unwrap();

    // 3. Send first message and wait for automatic title generation + SSE event
    let send_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/threads/{thread_id}/messages"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "content": "My Kubernetes pod keeps crashing with OOMKilled" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(send_resp.status(), StatusCode::CREATED);

    let mut updated_title = String::new();
    for _ in 0..100 {
        let th = read_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("/api/threads/{thread_id}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let t = th["title"].as_str().unwrap_or("").to_string();
        if t != "New Chat" {
            updated_title = t;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(updated_title, "Kubernetes Pod Crash Investigation");

    // `spawn_thread_title_generation` persists the title to SQLite before publishing
    // `thread_title_updated` to the stream hub, so wait for the event via replay or
    // the live broadcast receiver rather than assuming publish has already completed.
    let hub = state.turns.get_or_create_stream(thread_id).await;
    let (replay, mut rx) = hub.subscribe(None).await;
    let is_expected_title_event = |ev: &kbots_server::chat::SequencedSseEvent| {
        ev.event == "thread_title_updated"
            && ev.data["title"] == "Kubernetes Pod Crash Investigation"
    };
    let mut saw_title_event = replay.iter().any(is_expected_title_event);
    if !saw_title_event {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !saw_title_event {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Ok(ev)) => {
                    if is_expected_title_event(&ev) {
                        saw_title_event = true;
                    }
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                    let (latest_replay, _) = hub.subscribe(None).await;
                    if latest_replay.iter().any(is_expected_title_event) {
                        saw_title_event = true;
                    }
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) | Err(_) => break,
            }
        }
    }
    let (final_replay, _) = hub.subscribe(None).await;
    assert!(
        saw_title_event && final_replay.iter().any(is_expected_title_event),
        "expected thread_title_updated SSE event in replay, got: {final_replay:?}"
    );
    assert!(
        seen_models
            .lock()
            .unwrap()
            .iter()
            .any(|m| m == "title-fast-model"),
        "expected configured title-fast-model to be called"
    );

    // 4. Manually titled thread must NOT be overwritten
    let manual_thread = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/bots/{bot_id}/threads"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "title": "Manual Custom Title" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let manual_tid = manual_thread["id"].as_str().unwrap();

    let manual_send = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/threads/{manual_tid}/messages"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "content": "Hello on a custom titled thread" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(manual_send.status(), StatusCode::CREATED);
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;

    let manual_after = read_json(
        app.oneshot(
            Request::builder()
                .uri(format!("/api/threads/{manual_tid}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(manual_after["title"], "Manual Custom Title");
}
