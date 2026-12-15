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
use kbots_db::repos::{self, CreateBotParams};
use kbots_emulators::StreamableHttpMcpClient;
use kbots_routines::mint_internal_mcp_token;
use kbots_server::{AppState, build_router};
use serde_json::{Value, json};

async fn spawn_test_server_with_data_dir() -> (String, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("optmem_test.db"),
    ))
    .await
    .unwrap();
    let state = Arc::new(AppState::new_with_data_dir(
        db,
        SecretCipher::generate(),
        true,
        true,
        None,
        dir.path().to_path_buf(),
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

#[tokio::test]
async fn bot_workspace_lifecycle_and_optmem_rest_mcp_end_to_end() {
    let (base, state, dir) = spawn_test_server_with_data_dir().await;
    let http = reqwest::Client::new();

    // 1. POST /api/bots initializes <data_dir>/workspaces/<ws>/bots/<bot>/{memory,skills}
    let bot_a: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({ "name": "OptMem Alpha" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_a_id = bot_a["id"].as_str().unwrap().to_string();
    let ws_id = bot_a["workspace_id"].as_str().unwrap().to_string();

    let bot_a_root = dir
        .path()
        .join("workspaces")
        .join(&ws_id)
        .join("bots")
        .join(&bot_a_id);
    assert!(bot_a_root.join("memory/LOG.txt").is_file());
    assert!(bot_a_root.join("memory/TREE").is_dir());
    assert!(bot_a_root.join("memory/config").is_file());
    assert!(bot_a_root.join("skills").is_dir());

    let bot_b: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({ "name": "OptMem Beta" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_b_id = bot_b["id"].as_str().unwrap().to_string();
    let bot_b_root = dir
        .path()
        .join("workspaces")
        .join(&ws_id)
        .join("bots")
        .join(&bot_b_id);
    assert!(bot_b_root.join("memory/LOG.txt").is_file());

    // 2. Lazy ensure: if a pre-existing bot's workspace dir does not yet exist on disk,
    //    first REST access recreates it idempotently.
    std::fs::remove_dir_all(&bot_b_root).unwrap();
    assert!(!bot_b_root.exists());
    let wake_b: Value = http
        .get(format!("{base}/api/bots/{bot_b_id}/memory"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wake_b["total_memories"], 0);
    assert!(bot_b_root.join("memory/LOG.txt").is_file());

    // 3. Append 4 notes to Bot A via REST + verify validation errors
    let bad_empty = http
        .post(format!("{base}/api/bots/{bot_a_id}/memory/notes"))
        .json(&json!({ "text": "   " }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_empty.status().as_u16(), 400);

    let bad_multiline = http
        .post(format!("{base}/api/bots/{bot_a_id}/memory/notes"))
        .json(&json!({ "text": "line one\nline two" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_multiline.status().as_u16(), 400);

    let bad_too_long = http
        .post(format!("{base}/api/bots/{bot_a_id}/memory/notes"))
        .json(&json!({ "text": "x".repeat(281) }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_too_long.status().as_u16(), 400);

    for i in 0..4 {
        let resp = http
            .post(format!("{base}/api/bots/{bot_a_id}/memory/notes"))
            .json(&json!({ "text": format!("Alpha milestone {i}: release ready") }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 201);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["entry"]["id"], i);
    }

    // Pending compressions for 4 notes: 0-1, 2-3, 0-3 (3 total)
    let wake_before_nap: Value = http
        .get(format!("{base}/api/bots/{bot_a_id}/memory"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wake_before_nap["total_memories"], 4);
    assert_eq!(wake_before_nap["pending_compressions"], 3);
    assert_eq!(wake_before_nap["next_pending"]["block_id"], "0-1");

    // 4. Perform inline memory_nap via /mcp/internal for Bot A (0-1, 2-3, 0-3)
    let token_a = mint_internal_mcp_token(
        &state.cipher,
        &ws_id,
        &bot_a_id,
        "th-a",
        Duration::from_secs(60),
    )
    .unwrap();
    let mut hdrs_a = BTreeMap::new();
    hdrs_a.insert("Authorization".to_string(), format!("Bearer {token_a}"));
    let mut mcp_a = StreamableHttpMcpClient::new(format!("{base}/mcp/internal"), hdrs_a).unwrap();
    mcp_a.initialize().await.unwrap();

    // Check tools list: 5 OptMem tools, NO memory_wake and NO legacy tools
    let tools = mcp_a.list_tools().await.unwrap();
    let tool_names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(|v| v.as_str()))
        .collect();
    for expected in [
        "memory_note",
        "memory_nap",
        "memory_recall",
        "memory_zoom",
        "memory_forget",
    ] {
        assert!(tool_names.contains(&expected), "missing tool {expected}");
    }
    for forbidden in [
        "memory_wake",
        "memory_write",
        "memory_read",
        "memory_search",
        "memory_delete",
    ] {
        assert!(
            !tool_names.contains(&forbidden),
            "unexpected tool {forbidden}"
        );
    }

    // Out-of-order nap returns isError: true
    let bad_nap = mcp_a
        .call_tool(
            "memory_nap",
            json!({ "block_id": "2-3", "summary": "too early" }),
        )
        .await
        .unwrap();
    assert_eq!(bad_nap["isError"], true);

    // Compress 0-1, 2-3, 0-3 in order
    for (bid, sum) in [
        ("0-1", "Milestones 0 and 1 completed"),
        ("2-3", "Milestones 2 and 3 completed"),
        ("0-3", "All four Alpha milestones completed"),
    ] {
        let r = mcp_a
            .call_tool("memory_nap", json!({ "block_id": bid, "summary": sum }))
            .await
            .unwrap();
        assert_ne!(r["isError"], true, "unexpected nap error for {bid}: {r}");
        assert!(
            r["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(&format!("{bid} saved."))
        );
    }

    // 5. PUT /api/bots/{id}/memory/config: lower WAKE_LINES=2 so cover() uses summary #0-1 + raw #2, #3 (or #0-1 + #2-3)
    let cfg_updated: Value = http
        .put(format!("{base}/api/bots/{bot_a_id}/memory/config"))
        .json(&json!({ "wake_lines": 2, "entry_chars": 200 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_updated["wake_lines"], 2);
    assert_eq!(cfg_updated["entry_chars"], 200);
    assert_eq!(cfg_updated["overrides"]["WAKE_LINES"], 2);

    let wake_compressed: Value = http
        .get(format!("{base}/api/bots/{bot_a_id}/memory"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wake_compressed["pending_compressions"], 0);
    let items = wake_compressed["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["kind"], "summary");
    assert_eq!(items[0]["block_id"], "0-1");
    assert_eq!(items[0]["summary"], "Milestones 0 and 1 completed");

    // 6. GET /api/bots/{id}/memory/zoom/0-3 drills down into 0-1 and 2-3
    let zoom3: Value = http
        .get(format!("{base}/api/bots/{bot_a_id}/memory/zoom/0-3"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(zoom3["children"].as_array().unwrap().len(), 2);
    assert_eq!(zoom3["children"][0]["block_id"], "0-1");
    assert_eq!(zoom3["children"][1]["block_id"], "2-3");

    // Zoom via MCP tool matches
    let mcp_zoom = mcp_a
        .call_tool("memory_zoom", json!({ "block_id": "0-1" }))
        .await
        .unwrap();
    let mcp_zoom_text = mcp_zoom["content"][0]["text"].as_str().unwrap();
    assert!(mcp_zoom_text.contains("Alpha milestone 0"));
    assert!(mcp_zoom_text.contains("Alpha milestone 1"));

    // 7. GET /api/bots/{id}/memory/recall?q=MILESTONE (case-insensitive)
    let recall: Value = http
        .get(format!(
            "{base}/api/bots/{bot_a_id}/memory/recall?q=MILESTONE"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recall["total_hits"], 4);
    assert_eq!(recall["truncated"], false);
    assert_eq!(recall["matches"].as_array().unwrap().len(), 4);

    // Invalid regex returns 400
    let bad_regex = http
        .get(format!("{base}/api/bots/{bot_a_id}/memory/recall?q=[bad"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_regex.status().as_u16(), 400);

    // 8. DELETE /api/bots/{id}/memory/summaries/0-1 cascades to 2-3 and 0-3 without touching LOG.txt
    let forgot: Value = http
        .delete(format!("{base}/api/bots/{bot_a_id}/memory/summaries/0-1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(forgot["pending_compressions"], 3);
    assert_eq!(forgot["next_pending"]["block_id"], "0-1");

    // Wake view degrades gracefully with pending summary flag instead of failing
    let wake_pending: Value = http
        .get(format!("{base}/api/bots/{bot_a_id}/memory"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wake_pending["total_memories"], 4);
    assert_eq!(wake_pending["items"][0]["pending"], true);
    assert!(wake_pending["items"][0]["summary"].is_null());

    // Reset WAKE_LINES back to default via null
    let cfg_reset: Value = http
        .put(format!("{base}/api/bots/{bot_a_id}/memory/config"))
        .json(&json!({ "wake_lines": null }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_reset["wake_lines"], 96);
    assert_eq!(cfg_reset["entry_chars"], 200);

    // 9. Cross-bot isolation: Bot B sees 0 memories
    let recall_b: Value = http
        .get(format!("{base}/api/bots/{bot_b_id}/memory/recall?q=Alpha"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recall_b["total_hits"], 0);

    // 10. DELETE /api/bots/{id} recursively deletes Bot A's workspace without affecting Bot B
    let del_a = http
        .delete(format!("{base}/api/bots/{bot_a_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_a.status().as_u16(), 204);
    assert!(!bot_a_root.exists());
    assert!(bot_b_root.join("memory/LOG.txt").is_file());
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
                            json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"gpt-mock","choices":[{"index":0,"delta":{"role":"assistant","content":"Acknowledged memory context."},"finish_reason":null}]})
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
async fn turn_hook_injects_memory_wake_and_pending_nap_into_system_prompt() {
    let (mock_url, capture) = spawn_capturing_openai_server().await;
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("wake_inject.db"),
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

    // Configure mock OpenAI provider
    let prov: Value = http
        .post(format!("{base}/api/providers"))
        .json(&json!({
            "kind": "openai_compatible",
            "name": "Mock OpenAI",
            "base_url": mock_url,
            "api_mode": "chat",
            "default_model": "gpt-mock",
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

    // Create Rig bot with a custom system prompt
    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Memory Aware Bot",
            "system_prompt": "You are a diligent SRE assistant.",
            "harness_type": "rig",
            "harness_model": "gpt-mock",
            "harness_config": { "provider_id": provider_id, "model": "gpt-mock" },
            "sandbox_provider": "none"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();

    // Add 2 notes so block 0-1 is pending compression, and lower WAKE_LINES=1 so cover() hits #0-1 (pending!)
    for note in [
        "Production DB uses WAL mode",
        "Deploy window is Tuesdays 14:00 UTC",
    ] {
        let r = http
            .post(format!("{base}/api/bots/{bot_id}/memory/notes"))
            .json(&json!({ "text": note }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 201);
    }
    let cfg_r = http
        .put(format!("{base}/api/bots/{bot_id}/memory/config"))
        .json(&json!({ "wake_lines": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(cfg_r.status().as_u16(), 200);

    // Run a chat turn
    let th: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "Wake Check" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let th_id = th["id"].as_str().unwrap().to_string();

    let send = http
        .post(format!("{base}/api/threads/{th_id}/messages"))
        .json(&json!({ "content": "What do you remember?" }))
        .send()
        .await
        .unwrap();
    assert_eq!(send.status().as_u16(), 201);

    // Wait for completion
    for _ in 0..40 {
        let msgs =
            repos::list_thread_messages(&state.db, bot["workspace_id"].as_str().unwrap(), &th_id)
                .await
                .unwrap();
        if let Some(m) = msgs.iter().find(|m| m.sender_type == "assistant")
            && m.status != "streaming"
        {
            assert_eq!(m.status, "completed");
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Verify captured OpenAI system prompt contains bot's prompt, `## Memory`, graceful placeholder, and pending nap prompt!
    let reqs = capture.requests.lock().unwrap();
    assert!(!reqs.is_empty(), "expected at least one LLM request");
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
    assert!(
        sys_text.contains("You are a diligent SRE assistant."),
        "missing bot system_prompt in {:?}: {sys_text}",
        reqs[0]
    );
    assert!(
        sys_text.contains("## Identity")
            && sys_text.contains("- Bot name: Memory Aware Bot")
            && sys_text.contains("- LLM provider: Mock OpenAI (openai_compatible)")
            && sys_text.contains("- Model: gpt-mock"),
        "missing bot identity block in system prompt: {sys_text}"
    );
    assert!(
        sys_text.contains("## Memory"),
        "missing ## Memory header: {sys_text}"
    );
    let idx_prompt = sys_text.find("You are a diligent SRE assistant.").unwrap();
    let idx_identity = sys_text.find("## Identity").unwrap();
    let idx_memory = sys_text.find("## Memory").unwrap();
    assert!(
        idx_prompt < idx_identity && idx_identity < idx_memory,
        "expected order: bot prompt < ## Identity < ## Memory, got: {sys_text}"
    );
    assert!(
        sys_text.contains("#0-1 [pending compression"),
        "missing graceful pending compression placeholder: {sys_text}"
    );
    assert!(
        sys_text.contains("Pending Compression") && sys_text.contains("block_id=\"0-1\""),
        "missing pending nap prompt for 0-1: {sys_text}"
    );
    assert!(
        sys_text.contains("Production DB uses WAL mode")
            && sys_text.contains("Deploy window is Tuesdays 14:00 UTC"),
        "missing raw memories inside nap prompt: {sys_text}"
    );
}

#[tokio::test]
async fn turn_hook_injects_identity_from_workspace_default_provider() {
    let (mock_url, capture) = spawn_capturing_openai_server().await;
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("identity_default_provider.db"),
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

    // Configure default workspace provider with a default_model
    let prov = http
        .post(format!("{base}/api/providers"))
        .json(&json!({
            "kind": "openai_compatible",
            "name": "Workspace Primary",
            "base_url": mock_url,
            "api_mode": "chat",
            "default_model": "gpt-default-fallback",
            "api_key": "sk-test",
            "is_default": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(prov.status().as_u16(), 201);

    let prov_json: Value = prov.json().await.unwrap();
    let ws_id = prov_json["workspace_id"].as_str().unwrap().to_string();

    // Seed a legacy/existing bot directly in SQLite with empty system_prompt and no explicit
    // provider_id or harness_model so turn hook falls back to the workspace default provider/model
    // (POST /api/bots requires a non-empty harness_model for newly created non-emulator bots).
    let bot = repos::create_bot(
        &state.db,
        CreateBotParams {
            workspace_id: &ws_id,
            name: "Atlas",
            description: "",
            system_prompt: "",
            harness_type: "rig",
            harness_model: None,
            harness_config_json: "{}",
            sandbox_provider: "none",
            sandbox_config_json: "{}",
        },
    )
    .await
    .unwrap();
    let bot_id = bot.id.clone();

    let th: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "Identity Check" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let th_id = th["id"].as_str().unwrap().to_string();

    let send = http
        .post(format!("{base}/api/threads/{th_id}/messages"))
        .json(&json!({ "content": "Who are you and what model are you using?" }))
        .send()
        .await
        .unwrap();
    assert_eq!(send.status().as_u16(), 201);

    for _ in 0..40 {
        let msgs = repos::list_thread_messages(&state.db, &ws_id, &th_id)
            .await
            .unwrap();
        if let Some(m) = msgs.iter().find(|m| m.sender_type == "assistant")
            && m.status != "streaming"
        {
            assert_eq!(m.status, "completed");
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let reqs = capture.requests.lock().unwrap();
    assert!(!reqs.is_empty(), "expected at least one LLM request");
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

    assert!(
        sys_text.starts_with(
            "## Identity\n- Bot name: Atlas\n- LLM provider: Workspace Primary (openai_compatible)\n- Model: gpt-default-fallback\n\n## Memory"
        ),
        "unexpected system prompt for default-provider bot: {sys_text}"
    );
}
