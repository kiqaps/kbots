use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use kbots_core::SecretCipher;
use kbots_db::repos;
use kbots_server::{AppState, build_router, reconcile_on_startup};
use serde_json::{Value, json};

async fn spawn_test_server() -> (String, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db =
        kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(dir.path().join("chat.db")))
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
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state, dir)
}

#[tokio::test]
async fn chat_streaming_sse_reconnect_conflict_cancel_memories_and_recovery() {
    let (base, state, _dir) = spawn_test_server().await;
    let http = reqwest::Client::new();

    // 1. Create a bot & thread
    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Ops Assistant",
            "system_prompt": "Help with ops"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();

    let thread: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "First Chat" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = thread["id"].as_str().unwrap().to_string();

    // 2. Send a message & verify SSE late-connect replay + Last-Event-ID recovery without duplicates
    let send_resp = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({ "content": "Hello emulator!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(send_resp.status().as_u16(), 201);

    // Wait briefly so turn finishes, then connect late to SSE and assert replay delivers full completion
    tokio::time::sleep(Duration::from_millis(120)).await;
    let sse_resp = http
        .get(format!("{base}/api/threads/{thread_id}/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status().as_u16(), 200);
    let mut stream = sse_resp.bytes_stream();
    let mut sse_buf = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(200), stream.next()).await
        {
            sse_buf.push_str(&String::from_utf8_lossy(&chunk));
            if sse_buf.contains("event: message_completed") {
                break;
            }
        }
    }
    assert!(
        sse_buf.contains("event: text_delta"),
        "expected text_delta in {sse_buf}"
    );
    assert!(
        sse_buf.contains("event: message_completed"),
        "expected message_completed in {sse_buf}"
    );

    // Parse highest seq id from first stream, then reconnect with Last-Event-ID = 1 and assert seq=1 is NOT re-emitted
    let ids: Vec<u64> = sse_buf
        .lines()
        .filter_map(|l| l.strip_prefix("id:"))
        .filter_map(|v| v.trim().parse::<u64>().ok())
        .collect();
    assert!(
        ids.len() >= 2,
        "expected multiple sequenced events, got {ids:?}"
    );
    let first_id = ids[0];

    let reconnect_resp = http
        .get(format!("{base}/api/threads/{thread_id}/stream"))
        .header("Last-Event-ID", first_id.to_string())
        .send()
        .await
        .unwrap();
    let mut stream2 = reconnect_resp.bytes_stream();
    let mut buf2 = String::new();
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline2 {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(150), stream2.next()).await
        {
            buf2.push_str(&String::from_utf8_lossy(&chunk));
            if buf2.contains("event: message_completed") {
                break;
            }
        }
    }
    let ids2: Vec<u64> = buf2
        .lines()
        .filter_map(|l| l.strip_prefix("id:"))
        .filter_map(|v| v.trim().parse::<u64>().ok())
        .collect();
    assert!(
        !ids2.contains(&first_id),
        "Last-Event-ID must not duplicate earlier seq {first_id}"
    );
    assert!(buf2.contains("event: message_completed"));

    // 3. Concurrent message on same thread returns 409 Conflict; cancel cleanly marks cancelled
    let slow_send = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({ "content": "[simulate:slow ms=5000]" }))
        .send()
        .await
        .unwrap();
    assert_eq!(slow_send.status().as_u16(), 201);
    let slow_body: Value = slow_send.json().await.unwrap();
    let slow_asst_id = slow_body["assistant_message"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let conflict = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({ "content": "second concurrent prompt" }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status().as_u16(), 409);

    let cancel_resp = http
        .post(format!("{base}/api/threads/{thread_id}/cancel"))
        .send()
        .await
        .unwrap();
    assert_eq!(cancel_resp.status().as_u16(), 200);
    tokio::time::sleep(Duration::from_millis(150)).await;

    let msgs: Vec<Value> = http
        .get(format!("{base}/api/threads/{thread_id}/messages"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cancelled_msg = msgs
        .iter()
        .find(|m| m["id"].as_str() == Some(&slow_asst_id))
        .unwrap();
    assert_eq!(cancelled_msg["status"], "cancelled");

    // 4. Bot OptMem Memory REST note + wake + regex recall
    let post_note = http
        .post(format!("{base}/api/bots/{bot_id}/memory/notes"))
        .json(&json!({
            "text": "runbook: Always check prometheus latency before failover"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(post_note.status().as_u16(), 201);

    let wake: Value = http
        .get(format!("{base}/api/bots/{bot_id}/memory"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wake["total_memories"], 1);

    let found: Value = http
        .get(format!(
            "{base}/api/bots/{bot_id}/memory/recall?q=prometheus"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(found["total_hits"], 1);
    assert!(
        found["matches"][0]["text"]
            .as_str()
            .unwrap()
            .contains("prometheus latency")
    );

    // 5. Notifications persistence + mark read + harnesses probe
    let ws_id = bot["workspace_id"].as_str().unwrap();
    let notif = repos::create_notification(
        &state.db,
        ws_id,
        Some(&bot_id),
        Some(&thread_id),
        "Alert",
        "Disk usage normal",
        "info",
    )
    .await
    .unwrap();
    let notifs: Vec<Value> = http
        .get(format!("{base}/api/notifications"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(notifs.len(), 1);

    let read_resp: Value = http
        .post(format!("{base}/api/notifications/{}/read", notif.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(read_resp["read_at"].is_string());

    let harnesses: Vec<Value> = http
        .get(format!("{base}/api/system/harnesses"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!harnesses.is_empty());

    // 6. Startup crash recovery reconciles orphaned `streaming` messages to `failed`
    let orphan = repos::insert_message(
        &state.db,
        ws_id,
        &thread_id,
        Some(&bot_id),
        "assistant",
        None,
        "partial...",
        "streaming",
    )
    .await
    .unwrap();
    reconcile_on_startup(&state.db).await.unwrap();
    let recovered = repos::get_message(&state.db, ws_id, &orphan.id)
        .await
        .unwrap();
    assert_eq!(recovered.status, "failed");
}
