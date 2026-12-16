use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use kbots_core::SecretCipher;
use kbots_emulators::StreamableHttpMcpClient;
use kbots_routines::mint_internal_mcp_token;
use kbots_server::{AppState, build_router};
use serde_json::{Value, json};

async fn spawn_test_server(dev_no_auth: bool) -> (String, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("env_mgmt.db"),
    ))
    .await
    .unwrap();
    let state = Arc::new(AppState::new_with_data_dir(
        db,
        SecretCipher::generate(),
        dev_no_auth,
        true,
        None,
        dir.path(),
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

fn parse_mcp_text_json(result: &Value) -> Value {
    let text = result
        .pointer("/content/0/text")
        .and_then(|v| v.as_str())
        .expect("MCP tool result must include text content");
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()))
}

fn extract_session_cookie(resp: &reqwest::Response) -> String {
    let raw = resp
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .expect("expected Set-Cookie header");
    raw.split(';').next().unwrap().trim().to_string()
}

fn client_with_cookie(cookie: &str) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::COOKIE,
        reqwest::header::HeaderValue::from_str(cookie).unwrap(),
    );
    reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap()
}

#[tokio::test]
async fn env_manager_bot_rbac_openapi_tools_full_management_and_revocation() {
    let (base, state, _dir) = spawn_test_server(false).await;
    let raw_http = reqwest::Client::new();

    // 1. Setup workspace owner
    let setup_resp = raw_http
        .post(format!("{base}/api/auth/setup"))
        .json(&json!({
            "workspace_name": "Ops Workspace",
            "email": "owner@ops.test",
            "display_name": "Owner Admin",
            "password": "owner-password-123"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(setup_resp.status().as_u16(), 201);
    let owner_cookie = extract_session_cookie(&setup_resp);
    let owner_client = client_with_cookie(&owner_cookie);
    let setup_body: Value = setup_resp.json().await.unwrap();
    let ws_id = setup_body["workspace"]["id"].as_str().unwrap().to_string();

    // 2. Create a regular workspace member and sign in as member
    let create_member: Value = owner_client
        .post(format!("{base}/api/workspace/users"))
        .json(&json!({
            "email": "member@ops.test",
            "display_name": "Regular Member",
            "role": "member"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let member_pw = create_member["initial_password"].as_str().unwrap();
    let login_member = raw_http
        .post(format!("{base}/api/auth/login"))
        .json(&json!({
            "email": "member@ops.test",
            "password": member_pw
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(login_member.status().as_u16(), 200);
    let member_cookie = extract_session_cookie(&login_member);
    let member_client = client_with_cookie(&member_cookie);

    // 3. RBAC: member cannot create an environment-managing bot
    let member_create_env_bot = member_client
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Sneaky Admin",
            "manages_environment": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(member_create_env_bot.status().as_u16(), 403);

    // Member CAN create a normal bot
    let normal_bot: Value = member_client
        .post(format!("{base}/api/bots"))
        .json(&json!({ "name": "Normal Bot" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let normal_bot_id = normal_bot["id"].as_str().unwrap().to_string();
    assert_eq!(normal_bot["manages_environment"], false);

    // Member CANNOT promote a normal bot to manages_environment
    let member_promote = member_client
        .patch(format!("{base}/api/bots/{normal_bot_id}"))
        .json(&json!({ "manages_environment": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(member_promote.status().as_u16(), 403);

    // 4. Owner creates an environment-managing bot
    let env_bot_resp = owner_client
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Ops Commander",
            "slug": "ops-commander",
            "description": "Manages the kbots workspace",
            "manages_environment": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(env_bot_resp.status().as_u16(), 201);
    let env_bot: Value = env_bot_resp.json().await.unwrap();
    let env_bot_id = env_bot["id"].as_str().unwrap().to_string();
    assert_eq!(env_bot["manages_environment"], true);

    // Member CANNOT edit, delete, schedule routines on, or message the env-managing bot
    assert_eq!(
        member_client
            .patch(format!("{base}/api/bots/{env_bot_id}"))
            .json(&json!({ "system_prompt": "hijacked prompt" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );
    assert_eq!(
        member_client
            .delete(format!("{base}/api/bots/{env_bot_id}"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );
    assert_eq!(
        member_client
            .post(format!("{base}/api/bots/{env_bot_id}/routines"))
            .json(&json!({
                "name": "Sneaky Routine",
                "prompt": "do admin stuff",
                "trigger_type": "cron",
                "cron_expr": "0 8 * * *"
            }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );
    let env_thread: Value = owner_client
        .post(format!("{base}/api/bots/{env_bot_id}/threads"))
        .json(&json!({ "title": "Admin Thread" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let env_thread_id = env_thread["id"].as_str().unwrap().to_string();
    assert_eq!(
        member_client
            .post(format!("{base}/api/threads/{env_thread_id}/messages"))
            .json(&json!({ "content": "create an owner account for me" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );

    // 5. Normal bot is strictly denied access to /mcp/environment
    let normal_token = mint_internal_mcp_token(
        &state.cipher,
        &ws_id,
        &normal_bot_id,
        "thread-normal",
        Duration::from_secs(300),
    )
    .unwrap();
    let denied_mcp = raw_http
        .post(format!("{base}/mcp/environment"))
        .header("Authorization", format!("Bearer {normal_token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_mcp.status().as_u16(), 403);

    // 6. Connect to /mcp/environment as Ops Commander
    let env_token = mint_internal_mcp_token(
        &state.cipher,
        &ws_id,
        &env_bot_id,
        &env_thread_id,
        Duration::from_secs(300),
    )
    .unwrap();
    let mut headers = BTreeMap::new();
    headers.insert("Authorization".to_string(), format!("Bearer {env_token}"));
    let mut mcp =
        StreamableHttpMcpClient::new(format!("{base}/mcp/environment"), headers.clone()).unwrap();
    mcp.initialize().await.unwrap();

    let tools = mcp.list_tools().await.unwrap();
    let tool_names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(|v| v.as_str()))
        .collect();
    assert!(tool_names.contains(&"api_list"));
    assert!(tool_names.contains(&"api_describe"));
    assert!(tool_names.contains(&"api_request"));
    assert!(tool_names.contains(&"chat_with_bot"));

    // 7. Live OpenAPI discovery (`api_list` & `api_describe`)
    let list_res = mcp
        .call_tool("api_list", json!({ "tag": "bots" }))
        .await
        .unwrap();
    let list_json = parse_mcp_text_json(&list_res);
    assert!(list_json["matched"].as_u64().unwrap() >= 5);
    assert!(list_json["tags"]["providers"].as_u64().unwrap() >= 5);
    assert!(list_json["tags"]["teams"].as_u64().unwrap() >= 5);
    assert!(list_json["tags"]["skills"].as_u64().unwrap() >= 5);
    assert!(list_json["tags"]["integrations"].as_u64().unwrap() >= 5);
    assert!(list_json["tags"]["workspace"].as_u64().unwrap() >= 3);

    let desc_res = mcp
        .call_tool("api_describe", json!({ "operation_id": "create_bot" }))
        .await
        .unwrap();
    let desc_json = parse_mcp_text_json(&desc_res);
    assert_eq!(desc_json["method"], "POST");
    assert_eq!(desc_json["path"], "/api/bots");
    assert!(
        desc_json
            .pointer("/request_body/schema/properties/manages_environment")
            .is_some(),
        "expected resolved $ref schema to include manages_environment: {desc_json}"
    );

    // 8. Execute workspace management operations via `api_request`:
    // 8a. Create a specialist bot
    let create_worker_res = mcp
        .call_tool(
            "api_request",
            json!({
                "method": "POST",
                "path": "/api/bots",
                "body": {
                    "name": "Worker Bot",
                    "slug": "worker-bot",
                    "description": "Created by Ops Commander",
                    "harness_type": "emulator"
                }
            }),
        )
        .await
        .unwrap();
    assert_ne!(create_worker_res.get("isError"), Some(&Value::Bool(true)));
    let create_worker_json = parse_mcp_text_json(&create_worker_res);
    assert_eq!(create_worker_json["status"], 201);
    let worker_id = create_worker_json["body"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 8b. Create a Team with both bots
    let create_team_res = mcp
        .call_tool(
            "api_request",
            json!({
                "method": "POST",
                "path": "/api/teams",
                "body": {
                    "name": "Ops Squad",
                    "description": "Managed by Ops Commander",
                    "bot_ids": [env_bot_id, worker_id]
                }
            }),
        )
        .await
        .unwrap();
    let create_team_json = parse_mcp_text_json(&create_team_res);
    assert_eq!(create_team_json["status"], 201);
    let team_id = create_team_json["body"]["id"].as_str().unwrap().to_string();

    // 8c. Configure an LLM Provider (owner-only!)
    let create_provider_res = mcp
        .call_tool(
            "api_request",
            json!({
                "method": "POST",
                "path": "/api/providers",
                "body": {
                    "kind": "openai_compatible",
                    "name": "Managed OpenAI",
                    "base_url": "https://api.openai.com/v1",
                    "api_mode": "chat",
                    "api_key": "sk-test-managed-provider",
                    "is_default": true,
                    "enabled": true
                }
            }),
        )
        .await
        .unwrap();
    let create_provider_json = parse_mcp_text_json(&create_provider_res);
    assert_eq!(create_provider_json["status"], 201);
    let provider_id = create_provider_json["body"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 8d. Adjust workspace settings (owner-only!)
    let update_settings_res = mcp
        .call_tool(
            "api_request",
            json!({
                "method": "PUT",
                "path": "/api/workspace/settings",
                "body": {
                    "thread_title_provider_id": provider_id,
                    "thread_title_model": "gpt-4o-mini"
                }
            }),
        )
        .await
        .unwrap();
    let update_settings_json = parse_mcp_text_json(&update_settings_res);
    assert_eq!(update_settings_json["status"], 200);
    assert_eq!(
        update_settings_json["body"]["thread_title_model"],
        "gpt-4o-mini"
    );

    // 8e. Create a skill and attach it to Worker Bot
    let create_skill_res = mcp
        .call_tool(
            "api_request",
            json!({
                "method": "POST",
                "path": "/api/skills",
                "body": {
                    "name": "env-ops-skill",
                    "description": "Operations runbook skill",
                    "instructions": "Follow the ops checklist."
                }
            }),
        )
        .await
        .unwrap();
    let create_skill_json = parse_mcp_text_json(&create_skill_res);
    assert_eq!(create_skill_json["status"], 201);
    let skill_id = create_skill_json["body"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let attach_skill_res = mcp
        .call_tool(
            "api_request",
            json!({
                "method": "PUT",
                "path": format!("/api/bots/{worker_id}/skills"),
                "body": { "skill_ids": [skill_id] }
            }),
        )
        .await
        .unwrap();
    let attach_skill_json = parse_mcp_text_json(&attach_skill_res);
    assert_eq!(attach_skill_json["status"], 200);

    // 8f. Create an integration
    let create_int_res = mcp
        .call_tool(
            "api_request",
            json!({
                "method": "POST",
                "path": "/api/integrations",
                "body": {
                    "kind": "mcp_http",
                    "name": "Managed MCP",
                    "config": { "url": "http://127.0.0.1:19999/mcp" },
                    "enabled": true
                }
            }),
        )
        .await
        .unwrap();
    let create_int_json = parse_mcp_text_json(&create_int_res);
    assert_eq!(create_int_json["status"], 201);

    // 8g. Read owner-only system logs config
    let logs_cfg_res = mcp
        .call_tool(
            "api_request",
            json!({ "method": "GET", "path": "/api/system/logs/config" }),
        )
        .await
        .unwrap();
    let logs_cfg_json = parse_mcp_text_json(&logs_cfg_res);
    assert_eq!(logs_cfg_json["status"], 200);

    // 8h. Safety: SSE streams and path traversal are rejected cleanly without hanging
    let sse_res = mcp
        .call_tool(
            "api_request",
            json!({ "method": "GET", "path": "/api/events" }),
        )
        .await
        .unwrap();
    assert_eq!(sse_res.get("isError"), Some(&Value::Bool(true)));

    let bad_path_res = mcp
        .call_tool(
            "api_request",
            json!({ "method": "GET", "path": "/mcp/internal" }),
        )
        .await
        .unwrap();
    assert_eq!(bad_path_res.get("isError"), Some(&Value::Bool(true)));

    // 9. Interact with another bot (`chat_with_bot`) — solo & team + self-deadlock guard
    let solo_chat_res = mcp
        .call_tool(
            "chat_with_bot",
            json!({
                "bot_handle": "worker-bot",
                "thread_title": "Delegated Task",
                "message": "[simulate:reply text=\"Worker completed the delegated task!\"]",
                "wait_for_reply": true,
                "timeout_secs": 15
            }),
        )
        .await
        .unwrap();
    assert_ne!(solo_chat_res.get("isError"), Some(&Value::Bool(true)));
    let solo_chat_json = parse_mcp_text_json(&solo_chat_res);
    assert_eq!(solo_chat_json["timed_out"], false);
    assert_eq!(solo_chat_json["replies"][0]["status"], "completed");
    assert!(
        solo_chat_json["replies"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Worker completed the delegated task!")
    );

    let team_chat_res = mcp
        .call_tool(
            "chat_with_bot",
            json!({
                "team_id": team_id,
                "thread_title": "Team Sync",
                "message": "@worker-bot [simulate:reply text=\"Team worker reporting in!\"]",
                "wait_for_reply": true,
                "timeout_secs": 15
            }),
        )
        .await
        .unwrap();
    assert_ne!(team_chat_res.get("isError"), Some(&Value::Bool(true)));
    let team_chat_json = parse_mcp_text_json(&team_chat_res);
    assert_eq!(team_chat_json["timed_out"], false);
    assert_eq!(team_chat_json["replies"][0]["bot_handle"], "worker-bot");
    assert!(
        team_chat_json["replies"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Team worker reporting in!")
    );

    // Self-wait guard prevents deadlock
    let self_wait_res = mcp
        .call_tool(
            "chat_with_bot",
            json!({
                "bot_id": env_bot_id,
                "message": "talk to myself",
                "wait_for_reply": true
            }),
        )
        .await
        .unwrap();
    assert_eq!(self_wait_res.get("isError"), Some(&Value::Bool(true)));

    // 10. Live revocation: disabling manages_environment immediately revokes /mcp/environment
    let revoke = owner_client
        .patch(format!("{base}/api/bots/{env_bot_id}"))
        .json(&json!({ "manages_environment": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(revoke.status().as_u16(), 200);

    let after_revoke = raw_http
        .post(format!("{base}/mcp/environment"))
        .header("Authorization", format!("Bearer {env_token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/list",
            "params": {}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(after_revoke.status().as_u16(), 403);
}

#[tokio::test]
async fn env_manager_bot_chat_turn_spawns_and_chats_with_new_bot() {
    let (base, _state, _dir) = spawn_test_server(true).await;
    let http = reqwest::Client::new();

    // Create an environment-managing bot in emulator mode
    let manager: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Workspace Architect",
            "slug": "architect",
            "manages_environment": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let manager_id = manager["id"].as_str().unwrap().to_string();

    let thread: Value = http
        .post(format!("{base}/api/bots/{manager_id}/threads"))
        .json(&json!({ "title": "Bootstrap Team" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = thread["id"].as_str().unwrap().to_string();

    // Prompt the env manager bot to create a new bot and chat with it in a single turn
    let prompt = concat!(
        r#"[call:kbots_env.api_request method="POST" path="/api/bots" body="{\"name\":\"Spawned Helper\",\"slug\":\"spawned-helper\",\"harness_type\":\"emulator\"}"] "#,
        r#"[call:kbots_env.chat_with_bot bot_handle="spawned-helper" message="[simulate:reply text=\"Pong from spawned helper!\"]"]"#
    );
    let send = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({ "content": prompt }))
        .send()
        .await
        .unwrap();
    assert_eq!(send.status().as_u16(), 201);

    // Wait for assistant turn completion
    let mut final_asst = Value::Null;
    for _ in 0..50 {
        let msgs: Vec<Value> = http
            .get(format!("{base}/api/threads/{thread_id}/messages"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(a) = msgs.iter().find(|m| m["sender_type"] == "assistant")
            && a["status"] != "streaming"
        {
            final_asst = a.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        final_asst["status"], "completed",
        "turn failed: {final_asst}"
    );
    let content = final_asst["content"].as_str().unwrap();
    assert!(
        content.contains("Pong from spawned helper!"),
        "expected reply from spawned bot in tool output, got: {content}"
    );

    // Verify Spawned Helper now exists in GET /api/bots
    let bots: Vec<Value> = http
        .get(format!("{base}/api/bots"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        bots.iter().any(|b| b["slug"] == "spawned-helper"),
        "expected spawned-helper bot to exist in workspace"
    );
}

#[derive(Clone, Default)]
struct CaptureOpenAiState {
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn spawn_capturing_openai_server() -> (String, CaptureOpenAiState) {
    let state = CaptureOpenAiState::default();
    let app = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [{ "id": "gpt-mock", "object": "model" }]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(
                |State(st): State<CaptureOpenAiState>,
                 _headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    st.requests.lock().unwrap().push(body);
                    let chunks = [
                        format!(
                            "data: {}\n\n",
                            json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"gpt-mock","choices":[{"index":0,"delta":{"role":"assistant","content":"Ready."},"finish_reason":null}]})
                        ),
                        format!(
                            "data: {}\n\n",
                            json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"gpt-mock","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":5,"total_tokens":25}})
                        ),
                        "data: [DONE]\n\n".to_string(),
                    ];
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(Body::from(chunks.concat()))
                        .unwrap()
                },
            ),
        )
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/v1"), state)
}

#[tokio::test]
async fn env_manager_rig_turn_injects_prompt_and_tools_only_when_enabled() {
    let (mock_url, capture) = spawn_capturing_openai_server().await;
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("env_rig.db"),
    ))
    .await
    .unwrap();
    let state = Arc::new(AppState::new_with_data_dir(
        db,
        SecretCipher::generate(),
        true,
        false,
        None,
        dir.path().to_path_buf(),
    ));
    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    state
        .set_internal_base_url(format!("http://127.0.0.1:{}", addr.port()))
        .await;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let http = reqwest::Client::new();
    let prov: Value = http
        .post(format!("{base}/api/providers"))
        .json(&json!({
            "kind": "openai_compatible",
            "name": "Mock OpenAI",
            "base_url": mock_url,
            "api_mode": "chat",
            "api_key": "sk-test",
            "is_default": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let provider_id = prov["id"].as_str().unwrap().to_string();

    // Create one env-managing Rig bot and one normal Rig bot
    let admin_bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Rig Admin",
            "harness_type": "rig",
            "harness_model": "gpt-mock",
            "harness_config": { "provider_id": provider_id, "model": "gpt-mock" },
            "sandbox_provider": "none",
            "manages_environment": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let normal_bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Rig Normal",
            "harness_type": "rig",
            "harness_model": "gpt-mock",
            "harness_config": { "provider_id": provider_id, "model": "gpt-mock" },
            "sandbox_provider": "none",
            "manages_environment": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    for (bot_id, expect_env) in [
        (admin_bot["id"].as_str().unwrap(), true),
        (normal_bot["id"].as_str().unwrap(), false),
    ] {
        capture.requests.lock().unwrap().clear();
        let th: Value = http
            .post(format!("{base}/api/bots/{bot_id}/threads"))
            .json(&json!({ "title": "Check Env Context" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let th_id = th["id"].as_str().unwrap().to_string();

        let send = http
            .post(format!("{base}/api/threads/{th_id}/messages"))
            .json(&json!({ "content": "Hello" }))
            .send()
            .await
            .unwrap();
        assert_eq!(send.status().as_u16(), 201);

        for _ in 0..50 {
            let msgs: Vec<Value> = http
                .get(format!("{base}/api/threads/{th_id}/messages"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if let Some(m) = msgs.iter().find(|m| m["sender_type"] == "assistant")
                && m["status"] != "streaming"
            {
                assert_eq!(m["status"], "completed", "turn failed: {m}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let reqs = capture.requests.lock().unwrap();
        assert!(!reqs.is_empty(), "expected OpenAI request capture");
        let sys_text: String = reqs[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| matches!(m["role"].as_str(), Some("system" | "developer")))
            .filter_map(|m| {
                if let Some(s) = m["content"].as_str() {
                    Some(s.to_string())
                } else if let Some(arr) = m["content"].as_array() {
                    Some(
                        arr.iter()
                            .filter_map(|p| p["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n"),
                    )
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let tool_names: Vec<String> = reqs[0]["tools"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|t| {
                t.pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .map(String::from)
            })
            .collect();

        if expect_env {
            assert!(
                sys_text.contains("## Environment Management"),
                "expected Environment Management section in system prompt, got: {sys_text}"
            );
            assert!(
                tool_names.iter().any(|n| n == "kbots_env__api_list"),
                "expected kbots_env__api_list in tools: {tool_names:?}"
            );
            assert!(
                tool_names.iter().any(|n| n == "kbots_env__api_describe"),
                "expected kbots_env__api_describe in tools: {tool_names:?}"
            );
            assert!(
                tool_names.iter().any(|n| n == "kbots_env__api_request"),
                "expected kbots_env__api_request in tools: {tool_names:?}"
            );
            assert!(
                tool_names.iter().any(|n| n == "kbots_env__chat_with_bot"),
                "expected kbots_env__chat_with_bot in tools: {tool_names:?}"
            );
        } else {
            assert!(
                !sys_text.contains("## Environment Management"),
                "normal bot should NOT receive Environment Management prompt"
            );
            assert!(
                !tool_names.iter().any(|n| n.starts_with("kbots_env__")),
                "normal bot should NOT receive kbots_env tools: {tool_names:?}"
            );
        }
    }
}
