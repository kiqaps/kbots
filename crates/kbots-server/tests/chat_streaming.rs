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

#[tokio::test]
async fn delete_thread_and_delete_bot_clean_up_resources_and_streams() {
    let (base, state, _dir) = spawn_test_server().await;
    let http = reqwest::Client::new();

    // Missing resources return 404
    let missing_thread = http
        .delete(format!("{base}/api/threads/nonexistent-thread"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_thread.status().as_u16(), 404);

    let missing_bot = http
        .delete(format!("{base}/api/bots/nonexistent-bot"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_bot.status().as_u16(), 404);

    // Create a bot with two threads, messages, memory note, and a routine
    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Disposable Bot",
            "system_prompt": "Test cleanup"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();
    let ws_id = bot["workspace_id"].as_str().unwrap().to_string();

    let thread1: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "Thread One" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread1_id = thread1["id"].as_str().unwrap().to_string();

    let thread2: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "Thread Two" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread2_id = thread2["id"].as_str().unwrap().to_string();

    // Send a slow turn on thread 1 and open an SSE stream on it
    let slow_send = http
        .post(format!("{base}/api/threads/{thread1_id}/messages"))
        .json(&json!({ "content": "[simulate:slow ms=8000]" }))
        .send()
        .await
        .unwrap();
    assert_eq!(slow_send.status().as_u16(), 201);

    let sse1 = http
        .get(format!("{base}/api/threads/{thread1_id}/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(sse1.status().as_u16(), 200);
    let mut sse1_stream = sse1.bytes_stream();

    // Delete thread 1 while active -> 204, stream terminates cleanly, thread 1 is gone, thread 2 remains
    let del_t1 = http
        .delete(format!("{base}/api/threads/{thread1_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_t1.status().as_u16(), 204);

    let sse1_closed = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(chunk) = sse1_stream.next().await {
            if chunk.is_err() {
                break;
            }
        }
    })
    .await;
    assert!(
        sse1_closed.is_ok(),
        "expected SSE stream for deleted thread to close cleanly"
    );

    assert_eq!(
        http.get(format!("{base}/api/threads/{thread1_id}"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    assert_eq!(
        http.get(format!("{base}/api/threads/{thread1_id}/messages"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );

    let remaining_threads: Vec<Value> = http
        .get(format!("{base}/api/bots/{bot_id}/threads"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(remaining_threads.len(), 1);
    assert_eq!(remaining_threads[0]["id"], thread2_id);

    // Add memory note, routine, and active SSE stream on thread 2, then delete the bot
    let note_resp = http
        .post(format!("{base}/api/bots/{bot_id}/memory/notes"))
        .json(&json!({ "text": "cleanup_check: should be removed with bot" }))
        .send()
        .await
        .unwrap();
    assert_eq!(note_resp.status().as_u16(), 201);

    let routine_resp = http
        .post(format!("{base}/api/bots/{bot_id}/routines"))
        .json(&json!({
            "name": "Temp Routine",
            "prompt": "Ping",
            "trigger_type": "cron",
            "cron_expr": "0 * * * *"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(routine_resp.status().as_u16(), 201);

    let bot_dir = state
        .workspaces
        .bot_workspace(&ws_id, &bot_id)
        .unwrap()
        .root()
        .to_path_buf();
    assert!(bot_dir.exists(), "expected host bot workspace dir to exist");

    let sse2 = http
        .get(format!("{base}/api/threads/{thread2_id}/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(sse2.status().as_u16(), 200);
    let mut sse2_stream = sse2.bytes_stream();

    let del_bot = http
        .delete(format!("{base}/api/bots/{bot_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_bot.status().as_u16(), 204);

    let sse2_closed = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(chunk) = sse2_stream.next().await {
            if chunk.is_err() {
                break;
            }
        }
    })
    .await;
    assert!(
        sse2_closed.is_ok(),
        "expected SSE stream for deleted bot's thread to close cleanly"
    );

    assert_eq!(
        http.get(format!("{base}/api/bots/{bot_id}"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    assert_eq!(
        http.get(format!("{base}/api/threads/{thread2_id}"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    assert!(
        !bot_dir.exists(),
        "expected host bot workspace dir to be deleted"
    );
}

#[tokio::test]
async fn chat_sse_streams_tokens_incrementally_with_no_buffering_headers_and_reset_recovery() {
    let (base, _state, _dir) = spawn_test_server().await;
    let http = reqwest::Client::new();

    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Stream Bot",
            "system_prompt": "Stream incrementally"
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
        .json(&json!({ "title": "Incremental Stream" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = thread["id"].as_str().unwrap().to_string();

    // 1. Open SSE before sending message and verify anti-buffering headers & immediate flush comment
    let sse_resp = http
        .get(format!("{base}/api/threads/{thread_id}/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status().as_u16(), 200);
    let cache_control = sse_resp
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        cache_control.contains("no-cache") && cache_control.contains("no-transform"),
        "expected no-cache, no-transform header, got: {cache_control}"
    );
    assert_eq!(
        sse_resp
            .headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );

    let mut stream = sse_resp.bytes_stream();
    let initial_chunk = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("initial SSE flush comment should arrive immediately")
        .unwrap()
        .unwrap();
    let initial_text = String::from_utf8_lossy(&initial_chunk);
    assert!(
        initial_text.contains(": connected"),
        "expected initial connected comment, got: {initial_text}"
    );

    // 2. Start a slow turn emitting periodic tick deltas and assert deltas arrive BEFORE completion
    let send_resp = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({ "content": "[simulate:slow ms=600]" }))
        .send()
        .await
        .unwrap();
    assert_eq!(send_resp.status().as_u16(), 201);

    let mut sse_buf = String::new();
    let mut first_delta_at: Option<tokio::time::Instant> = None;
    let mut completed_at: Option<tokio::time::Instant> = None;
    let mut delta_chunks_before_complete = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(500), stream.next()).await
        {
            let piece = String::from_utf8_lossy(&chunk);
            let now = tokio::time::Instant::now();
            sse_buf.push_str(&piece);
            if piece.contains("event: text_delta") && completed_at.is_none() {
                if first_delta_at.is_none() {
                    first_delta_at = Some(now);
                }
                delta_chunks_before_complete += 1;
            }
            if sse_buf.contains("event: message_completed") {
                completed_at = Some(now);
                break;
            }
        }
    }

    assert!(
        delta_chunks_before_complete >= 2,
        "expected multiple incremental text_delta chunks before completion, got {delta_chunks_before_complete} in:\n{sse_buf}"
    );
    let elapsed_between = completed_at
        .expect("expected message_completed")
        .saturating_duration_since(first_delta_at.expect("expected first text_delta"));
    assert!(
        elapsed_between >= Duration::from_millis(150),
        "expected incremental streaming spread over time, got only {elapsed_between:?}"
    );

    // 3. Stale Last-Event-ID ahead of server sequence triggers stream_reset and does not drop new events
    let stale_sse = http
        .get(format!("{base}/api/threads/{thread_id}/stream"))
        .header("Last-Event-ID", "99999")
        .send()
        .await
        .unwrap();
    assert_eq!(stale_sse.status().as_u16(), 200);
    let mut stale_stream = stale_sse.bytes_stream();
    let mut stale_buf = String::new();
    let stale_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < stale_deadline {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(300), stale_stream.next()).await
        {
            stale_buf.push_str(&String::from_utf8_lossy(&chunk));
            if stale_buf.contains("event: stream_reset")
                && stale_buf.contains("event: message_completed")
            {
                break;
            }
        }
    }
    assert!(
        stale_buf.contains("event: stream_reset"),
        "expected stream_reset for stale Last-Event-ID, got:\n{stale_buf}"
    );
    assert!(
        stale_buf.contains("event: text_delta"),
        "expected replayed text_delta after sequence reset, got:\n{stale_buf}"
    );
}
