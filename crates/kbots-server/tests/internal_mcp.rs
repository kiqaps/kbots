use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use kbots_core::SecretCipher;
use kbots_emulators::StreamableHttpMcpClient;
use kbots_routines::mint_internal_mcp_token;
use kbots_server::{AppState, build_router};
use serde_json::{Value, json};

async fn spawn_test_server() -> (String, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("internal_mcp.db"),
    ))
    .await
    .unwrap();
    let state = Arc::new(AppState::new(
        db,
        SecretCipher::generate(),
        true,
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

#[tokio::test]
async fn internal_mcp_sandbox_routines_memory_notifications_and_bot_isolation() {
    let (base, state, _dir) = spawn_test_server().await;
    let http = reqwest::Client::new();

    // Create Bot A and Bot B
    let bot_a: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({ "name": "Bot Alpha" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_a_id = bot_a["id"].as_str().unwrap().to_string();
    let ws_id = bot_a["workspace_id"].as_str().unwrap().to_string();

    let bot_b: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({ "name": "Bot Beta" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_b_id = bot_b["id"].as_str().unwrap().to_string();

    // Thread 1 on Bot A
    let th1: Value = http
        .post(format!("{base}/api/bots/{bot_a_id}/threads"))
        .json(&json!({ "title": "Thread 1" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let th1_id = th1["id"].as_str().unwrap().to_string();

    // Subscribe to workspace SSE notifications BEFORE calling notify_user
    let sse_resp = http.get(format!("{base}/api/events")).send().await.unwrap();
    assert_eq!(sse_resp.status().as_u16(), 200);
    let mut sse_stream = sse_resp.bytes_stream();

    // 1. Prompt Bot A to run sandbox_exec, routines_create, memory_write, and notify_user via /mcp/internal
    let prompt1 = concat!(
        r#"[call:kbots.sandbox_exec cmd="echo hi_from_mcp"] "#,
        r#"[call:kbots.routines_create name="Morning Brief" prompt="Summarize news" trigger_type="cron" cron_expr="0 8 * * *" timezone="UTC"] "#,
        r#"[call:kbots.memory_write key="stack" content="Uses Rust Axum and SQLite FTS5"] "#,
        r#"[call:kbots.notify_user title="Setup Ready" body="All internal MCP tools verified" level="info"]"#
    );
    let send1 = http
        .post(format!("{base}/api/threads/{th1_id}/messages"))
        .json(&json!({ "content": prompt1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(send1.status().as_u16(), 201);

    // Wait for SSE notification event to arrive
    let mut sse_buf = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(250), sse_stream.next()).await
        {
            sse_buf.push_str(&String::from_utf8_lossy(&chunk));
            if sse_buf.contains("Setup Ready") {
                break;
            }
        }
    }
    assert!(
        sse_buf.contains("Setup Ready"),
        "expected notify_user SSE event, got: {sse_buf}"
    );

    // Wait briefly for assistant message to transition from streaming -> completed
    let mut asst1 = Value::Null;
    for _ in 0..30 {
        let msgs1: Vec<Value> = http
            .get(format!("{base}/api/threads/{th1_id}/messages"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(m) = msgs1.into_iter().find(|m| m["sender_type"] == "assistant")
            && m["status"] != "streaming"
        {
            asst1 = m;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(asst1["status"], "completed");
    assert!(asst1["content"].as_str().unwrap().contains("hi_from_mcp"));

    // Verify routine created by bot is visible via REST with created_by='bot'
    let routines_a: Vec<Value> = http
        .get(format!("{base}/api/bots/{bot_a_id}/routines"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(routines_a.len(), 1);
    assert_eq!(routines_a[0]["name"], "Morning Brief");
    assert_eq!(routines_a[0]["created_by"], "bot");
    let routine_a_id = routines_a[0]["id"].as_str().unwrap().to_string();

    // 2. Thread 2 on Bot A searches persisted FTS5 memory written in Thread 1!
    let th2: Value = http
        .post(format!("{base}/api/bots/{bot_a_id}/threads"))
        .json(&json!({ "title": "Thread 2" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let th2_id = th2["id"].as_str().unwrap().to_string();

    http.post(format!("{base}/api/threads/{th2_id}/messages"))
        .json(&json!({ "content": r#"[call:kbots.memory_search query="SQLite"]"# }))
        .send()
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let msgs2: Vec<Value> = http
        .get(format!("{base}/api/threads/{th2_id}/messages"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let asst2 = msgs2
        .iter()
        .find(|m| m["sender_type"] == "assistant")
        .unwrap();
    assert!(
        asst2["content"]
            .as_str()
            .unwrap()
            .contains("Uses Rust Axum and SQLite FTS5")
    );

    // 3. Security isolation:
    // (a) Tampered/missing token returns 401
    let bad_tok_resp = http
        .post(format!("{base}/mcp/internal"))
        .bearer_auth("kbmcp_tampered_garbage")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_tok_resp.status().as_u16(), 401);

    // (b) Token scoped to Bot B cannot read Bot A's memory or mutate/delete Bot A's routine!
    let token_b = mint_internal_mcp_token(
        &state.cipher,
        &ws_id,
        &bot_b_id,
        "th-b",
        Duration::from_secs(60),
    )
    .unwrap();
    let mut hdrs_b = BTreeMap::new();
    hdrs_b.insert("Authorization".to_string(), format!("Bearer {token_b}"));
    let mut mcp_b = StreamableHttpMcpClient::new(format!("{base}/mcp/internal"), hdrs_b).unwrap();
    mcp_b.initialize().await.unwrap();

    // Bot B memory_search finds 0 of Bot A's memories
    let search_b = mcp_b
        .call_tool("memory_search", json!({ "query": "SQLite" }))
        .await
        .unwrap();
    assert_eq!(search_b["content"][0]["text"], "[]");

    // Bot B attempting to delete Bot A's routine is returned as an MCP CallToolResult error
    let del_a_by_b = mcp_b
        .call_tool("routines_delete", json!({ "routine_id": routine_a_id }))
        .await
        .unwrap();
    assert_eq!(del_a_by_b["isError"], true);
}
