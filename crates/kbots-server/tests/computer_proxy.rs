use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use kbots_core::SecretCipher;
use kbots_db::repos;
use kbots_server::{AppState, auth, build_router};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as WsMsg;

async fn spawn_server(dev_no_auth: bool) -> (String, String, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("computer.db"),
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
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), format!("ws://{addr}"), state, dir)
}

#[tokio::test]
async fn computer_proxy_screen_stream_input_lock_pty_files_and_cross_workspace() {
    let (http_base, ws_base, state, _dir) = spawn_server(true).await;
    let http = reqwest::Client::new();

    // 1. Create a bot & thread
    let bot: Value = http
        .post(format!("{http_base}/api/bots"))
        .json(&json!({ "name": "Computer Bot" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();

    let thread: Value = http
        .post(format!("{http_base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "Main" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = thread["id"].as_str().unwrap().to_string();

    // 2. Start sandbox & fetch PNG screenshot
    let started: Value = http
        .post(format!("{http_base}/api/bots/{bot_id}/sandbox/start"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(started["state"], "running");

    let png1 = http
        .get(format!("{http_base}/api/bots/{bot_id}/sandbox/screenshot"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(png1.starts_with(b"\x89PNG\r\n\x1a\n"));

    // 3. Connect live screen WebSocket, verify PNG frame arrives & lease is held
    let (mut screen_ws, _) = tokio_tungstenite::connect_async(format!(
        "{ws_base}/api/bots/{bot_id}/sandbox/screen/stream"
    ))
    .await
    .unwrap();
    let first_frame = tokio::time::timeout(Duration::from_secs(3), screen_ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(first_frame, WsMsg::Binary(ref b) if b.starts_with(b"\x89PNG\r\n\x1a\n")));

    // 4. Send manual screen input while idle -> 204 & changes screenshot
    let inp_ok = http
        .post(format!(
            "{http_base}/api/bots/{bot_id}/sandbox/screen/input"
        ))
        .json(&json!({ "type": "type_text", "text": "hello computer" }))
        .send()
        .await
        .unwrap();
    assert_eq!(inp_ok.status().as_u16(), 204);

    // Next WS frame reflects updated screen
    let updated_frame = tokio::time::timeout(Duration::from_secs(3), screen_ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    if let (WsMsg::Binary(b1), WsMsg::Binary(b2)) = (first_frame, updated_frame) {
        assert_ne!(b1, b2, "screen stream should emit updated PNG after input");
    } else {
        panic!("expected binary PNG frames");
    }

    // 5. While an agent turn is active: /screen/input returns 409 Conflict, while /screen/stream stays open!
    let slow_resp = http
        .post(format!("{http_base}/api/threads/{thread_id}/messages"))
        .json(&json!({ "content": "[simulate:slow ms=4000]" }))
        .send()
        .await
        .unwrap();
    assert_eq!(slow_resp.status().as_u16(), 201);
    tokio::time::sleep(Duration::from_millis(120)).await;

    let locked_input = http
        .post(format!(
            "{http_base}/api/bots/{bot_id}/sandbox/screen/input"
        ))
        .json(&json!({ "type": "click", "x": 10, "y": 20 }))
        .send()
        .await
        .unwrap();
    assert_eq!(locked_input.status().as_u16(), 409);

    // Requesting a refresh on screen WS still succeeds during active turn
    screen_ws.send(WsMsg::Text("refresh".into())).await.unwrap();
    let refresh_frame = tokio::time::timeout(Duration::from_secs(3), screen_ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(refresh_frame, WsMsg::Binary(ref b) if b.starts_with(b"\x89PNG\r\n\x1a\n")));
    let _ = screen_ws.close(None).await;

    // 6. Restart cancels the active turn cleanly and brings sandbox back up
    let restarted = http
        .post(format!("{http_base}/api/bots/{bot_id}/sandbox/restart"))
        .send()
        .await
        .unwrap();
    assert_eq!(restarted.status().as_u16(), 200);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(!state.turns.is_bot_turn_active(&bot_id).await);

    // 7. Interactive PTY WebSocket: echo & resize
    let (mut pty_ws, _) =
        tokio_tungstenite::connect_async(format!("{ws_base}/api/bots/{bot_id}/sandbox/terminal"))
            .await
            .unwrap();
    pty_ws
        .send(WsMsg::Text(
            json!({ "type": "resize", "cols": 120, "rows": 40 })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    pty_ws
        .send(WsMsg::Text("echo hello_pty_ws\r".into()))
        .await
        .unwrap();
    let mut pty_collected = String::new();
    let pty_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < pty_deadline {
        if let Ok(Some(Ok(WsMsg::Binary(bytes)))) =
            tokio::time::timeout(Duration::from_millis(250), pty_ws.next()).await
        {
            pty_collected.push_str(&String::from_utf8_lossy(&bytes));
            if pty_collected.contains("hello_pty_ws\r\n") {
                break;
            }
        }
    }
    assert!(
        pty_collected.contains("hello_pty_ws"),
        "got pty_collected={pty_collected:?}"
    );
    let _ = pty_ws.close(None).await;

    // 8. File Explorer write -> read -> list -> traversal reject -> delete
    let write_resp = http
        .put(format!(
            "{http_base}/api/bots/{bot_id}/sandbox/files/content?path=docs/readme.md"
        ))
        .body("hello workspace")
        .send()
        .await
        .unwrap();
    assert_eq!(write_resp.status().as_u16(), 204);

    let read_body = http
        .get(format!(
            "{http_base}/api/bots/{bot_id}/sandbox/files/content?path=docs/readme.md"
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(read_body, "hello workspace");

    let list: Vec<Value> = http
        .get(format!(
            "{http_base}/api/bots/{bot_id}/sandbox/files?path=docs"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["name"], "readme.md");

    let escape = http
        .get(format!(
            "{http_base}/api/bots/{bot_id}/sandbox/files/content?path=../../etc/passwd"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(escape.status().as_u16(), 403);

    let del = http
        .delete(format!(
            "{http_base}/api/bots/{bot_id}/sandbox/files?path=docs/readme.md"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status().as_u16(), 204);

    // 9. Negative cross-workspace test: user from Workspace B cannot access Workspace A's bot computer
    let ws_b = repos::create_workspace(&state.db, "Other WS", "other-ws")
        .await
        .unwrap();
    let pw = auth::hash_password("pw12345678").unwrap();
    let user_b = repos::create_user(&state.db, &ws_b.id, "b@other.test", "User B", &pw, "owner")
        .await
        .unwrap();
    let tok_plain = kbots_core::generate_random_token("kb_", 16);
    repos::create_api_token(
        &state.db,
        &ws_b.id,
        &user_b.id,
        "other-tok",
        &kbots_core::sha256_hex(&tok_plain),
        None,
    )
    .await
    .unwrap();

    let cross_ws = http
        .get(format!("{http_base}/api/bots/{bot_id}/sandbox/screenshot"))
        .bearer_auth(&tok_plain)
        .send()
        .await
        .unwrap();
    assert_eq!(cross_ws.status().as_u16(), 404);
}
