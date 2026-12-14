use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use kbots_core::SecretCipher;
use kbots_server::{AppState, ServerConfig, serve_state, serve_with_shutdown};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::sync::oneshot;

#[tokio::test]
async fn graceful_shutdown_closes_active_sse_and_ws_connections_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("shutdown.db");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let ws_base = format!("ws://{addr}");

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let (_force_tx, force_rx) = oneshot::channel::<()>();

    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: addr.port(),
        db_path,
        dev_no_auth: true,
        emulator_mode: true,
        web_dir: None,
        ..Default::default()
    };

    let server_task = tokio::spawn(async move {
        serve_with_shutdown(
            cfg,
            listener,
            async {
                let _ = shutdown_rx.await;
            },
            async {
                let _ = force_rx.await;
            },
            Duration::from_secs(10),
        )
        .await
    });

    let http = reqwest::Client::new();
    // Wait until /api/health is reachable
    for _ in 0..50 {
        if let Ok(resp) = http.get(format!("{base}/api/health")).send().await
            && resp.status().is_success()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Create a bot and a thread so we can subscribe to both SSE endpoints and WebSockets
    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Shutdown Bot",
            "system_prompt": "Test graceful shutdown"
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
        .json(&json!({ "title": "Shutdown Thread" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = thread["id"].as_str().unwrap().to_string();

    // Open both SSE streams (normally held open forever by the web UI)
    let events_resp = http.get(format!("{base}/api/events")).send().await.unwrap();
    assert_eq!(events_resp.status().as_u16(), 200);
    let mut events_stream = events_resp.bytes_stream();

    let thread_sse_resp = http
        .get(format!("{base}/api/threads/{thread_id}/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(thread_sse_resp.status().as_u16(), 200);
    let mut thread_stream = thread_sse_resp.bytes_stream();

    // Start the bot's Computer before attaching passive screen stream + PTY terminal
    let start_resp = http
        .post(format!("{base}/api/bots/{bot_id}/sandbox/start"))
        .send()
        .await
        .unwrap();
    assert_eq!(start_resp.status().as_u16(), 200);

    // Open both WebSocket endpoints (screen stream + PTY terminal)
    let (mut screen_ws, _) = tokio_tungstenite::connect_async(format!(
        "{ws_base}/api/bots/{bot_id}/sandbox/screen/stream"
    ))
    .await
    .unwrap();
    let (mut term_ws, _) =
        tokio_tungstenite::connect_async(format!("{ws_base}/api/bots/{bot_id}/sandbox/terminal"))
            .await
            .unwrap();

    // Give handlers a moment to park in their select! loops
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Trigger shutdown while keeping all client handles open!
    let _ = shutdown_tx.send(());

    // Server must drain and exit well before the 10-second graceful timeout
    let server_res = tokio::time::timeout(Duration::from_secs(3), server_task)
        .await
        .expect("server hung during graceful shutdown with active SSE/WS clients")
        .expect("server task panicked");
    server_res.expect("server returned error");

    // Verify both SSE streams terminate cleanly on the client side
    let events_eof = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(item) = events_stream.next().await {
            if item.is_err() {
                break;
            }
        }
    })
    .await;
    assert!(events_eof.is_ok(), "workspace SSE stream did not close");

    let thread_eof = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(item) = thread_stream.next().await {
            if item.is_err() {
                break;
            }
        }
    })
    .await;
    assert!(thread_eof.is_ok(), "thread SSE stream did not close");

    // Verify WebSockets also observe close/EOF promptly
    let screen_closed = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(msg) = screen_ws.next().await {
            match msg {
                Ok(tokio_tungstenite::tungstenite::Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
    })
    .await;
    assert!(screen_closed.is_ok(), "screen WebSocket did not close");

    let term_closed = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(msg) = term_ws.next().await {
            match msg {
                Ok(tokio_tungstenite::tungstenite::Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
    })
    .await;
    assert!(term_closed.is_ok(), "terminal WebSocket did not close");
}

#[tokio::test]
async fn second_shutdown_signal_forces_exit_when_connection_is_stuck() {
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::in_memory())
        .await
        .unwrap();
    let state = Arc::new(AppState::new(
        db,
        SecretCipher::generate(),
        true,
        true,
        None,
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let (force_tx, force_rx) = oneshot::channel::<()>();

    let mut server_task = tokio::spawn(async move {
        serve_state(
            listener,
            state,
            async {
                let _ = shutdown_rx.await;
            },
            async {
                let _ = force_rx.await;
            },
            Duration::from_secs(30),
        )
        .await
    });

    // Open a TCP connection with an incomplete HTTP request body so hyper keeps it in-flight
    let mut stuck = tokio::net::TcpStream::connect(addr).await.unwrap();
    stuck
        .write_all(b"POST /api/bots HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 1024\r\n\r\n{\"name\":")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // First Ctrl+C initiates graceful shutdown
    let _ = shutdown_tx.send(());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !server_task.is_finished(),
        "server should still be waiting for the in-flight request before force signal"
    );

    // Second Ctrl+C forces immediate exit
    let _ = force_tx.send(());
    let res = tokio::time::timeout(Duration::from_secs(2), &mut server_task)
        .await
        .expect("server did not exit on second shutdown signal")
        .expect("server task panicked");
    res.expect("server returned error");

    drop(stuck);
}

#[tokio::test]
async fn graceful_shutdown_timeout_forces_exit_when_connection_is_stuck() {
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::in_memory())
        .await
        .unwrap();
    let state = Arc::new(AppState::new(
        db,
        SecretCipher::generate(),
        true,
        true,
        None,
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let (_force_tx, force_rx) = oneshot::channel::<()>();

    let server_task = tokio::spawn(async move {
        serve_state(
            listener,
            state,
            async {
                let _ = shutdown_rx.await;
            },
            async {
                let _ = force_rx.await;
            },
            Duration::from_millis(250),
        )
        .await
    });

    // Hold an incomplete request open so graceful shutdown hits its timeout
    let mut stuck = tokio::net::TcpStream::connect(addr).await.unwrap();
    stuck
        .write_all(b"POST /api/bots HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 1024\r\n\r\n{\"name\":")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let _ = shutdown_tx.send(());

    let res = tokio::time::timeout(Duration::from_secs(2), server_task)
        .await
        .expect("server did not exit after graceful shutdown timeout")
        .expect("server task panicked");
    res.expect("server returned error");

    drop(stuck);
}
