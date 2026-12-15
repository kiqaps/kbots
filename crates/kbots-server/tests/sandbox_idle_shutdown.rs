use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use futures::StreamExt;
use kbots_core::{SandboxState, SecretCipher};
use kbots_db::repos;
use kbots_emulators::StreamableHttpMcpClient;
use kbots_routines::mint_internal_mcp_token_for_turn;
use kbots_server::{AppState, build_router, reconcile_on_startup};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as WsMsg;

async fn spawn_test_server(
    idle_ttl: Duration,
) -> (String, String, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("idle_shutdown.db"),
    ))
    .await
    .unwrap();
    let state = Arc::new(AppState::new_with_idle_timeout(
        db,
        SecretCipher::generate(),
        true,
        true,
        None,
        idle_ttl,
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
    (format!("http://{addr}"), format!("ws://{addr}"), state, dir)
}

async fn wait_for_assistant_done(http: &reqwest::Client, base: &str, thread_id: &str) -> Value {
    for _ in 0..80 {
        let msgs: Vec<Value> = http
            .get(format!("{base}/api/threads/{thread_id}/messages"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(m) = msgs
            .into_iter()
            .rev()
            .find(|m| m["sender_type"] == "assistant")
            && m["status"] != "streaming"
        {
            return m;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    panic!("timed out waiting for assistant message on thread {thread_id}");
}

#[tokio::test]
async fn lazy_wake_on_demand_and_idle_shutdown_preserves_workspace() {
    let (base, ws_base, state, _dir) = spawn_test_server(Duration::from_secs(900)).await;
    let http = reqwest::Client::new();

    // 1. Create bot with Computer enabled (emulator_cua) -> starts powered off ("stopped")
    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Lazy Computer Bot",
            "harness_type": "emulator",
            "sandbox_provider": "emulator_cua"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();
    let ws_id = bot["workspace_id"].as_str().unwrap().to_string();
    assert_eq!(bot["sandbox_state"], "stopped");

    let sb0: Value = http
        .get(format!("{base}/api/bots/{bot_id}/sandbox"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sb0["state"], "stopped");
    assert_eq!(sb0["idle_timeout_secs"], 900);
    assert!(sb0["idle_shutdown_at"].is_null());

    // 2. Passive screen stream WebSocket does NOT wake a stopped Computer (rejected with 409 Conflict)
    let ws_err = tokio_tungstenite::connect_async(format!(
        "{ws_base}/api/bots/{bot_id}/sandbox/screen/stream"
    ))
    .await
    .expect_err("screen stream must not upgrade when Computer is stopped");
    match ws_err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status().as_u16(), 409);
        }
        other => panic!("expected HTTP 409 rejection, got: {other:?}"),
    }
    let sb_after_screen_probe: Value = http
        .get(format!("{base}/api/bots/{bot_id}/sandbox"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sb_after_screen_probe["state"], "stopped");

    // 3. Lazy /mcp/cua initialize + tools/list works WITHOUT waking the Computer
    let tok = mint_internal_mcp_token_for_turn(
        &state.cipher,
        &ws_id,
        &bot_id,
        "th-lazy",
        None,
        Duration::from_secs(60),
        true,
    )
    .unwrap();
    let mut hdrs = BTreeMap::new();
    hdrs.insert("Authorization".to_string(), format!("Bearer {tok}"));
    let mut cua_mcp = StreamableHttpMcpClient::new(format!("{base}/mcp/cua"), hdrs).unwrap();
    cua_mcp.initialize().await.unwrap();
    let tools = cua_mcp.list_tools().await.unwrap();
    assert!(
        tools.iter().any(|t| t["name"] == "get_desktop_state"),
        "expected canonical Cua tools without waking sandbox: {tools:?}"
    );
    assert!(
        tools.iter().any(|t| t["name"] == "browser_navigate"),
        "expected browser_navigate in Cua tools: {tools:?}"
    );
    let sb_after_list: Value = http
        .get(format!("{base}/api/bots/{bot_id}/sandbox"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        sb_after_list["state"], "stopped",
        "/mcp/cua tools/list must NOT wake the Computer"
    );

    // 4. Plain chat & memory turns do NOT wake the Computer
    let th: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "Lazy Wake Thread" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let th_id = th["id"].as_str().unwrap().to_string();

    for prompt in [
        "Hello! Just a plain text chat turn.",
        r#"Save memory [call:kbots.memory_note text="sleep_check: no_computer_needed"]"#,
    ] {
        let resp = http
            .post(format!("{base}/api/threads/{th_id}/messages"))
            .json(&json!({ "content": prompt }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 201);
        let done = wait_for_assistant_done(&http, &base, &th_id).await;
        assert_eq!(done["status"], "completed");
    }

    let sb_after_chat: Value = http
        .get(format!("{base}/api/bots/{bot_id}/sandbox"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        sb_after_chat["state"], "stopped",
        "plain chat and memory turns must keep Computer powered off"
    );

    // 5. Calling an internal sandbox file tool wakes the Computer on demand & releases lease after turn
    let write_resp = http
        .post(format!("{base}/api/threads/{th_id}/messages"))
        .json(&json!({
            "content": r#"[call:kbots.sandbox_file_write path="note.txt" content="persisted across idle shutdown"]"#
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(write_resp.status().as_u16(), 201);
    let write_done = wait_for_assistant_done(&http, &base, &th_id).await;
    assert_eq!(write_done["status"], "completed");

    let sb_running: Value = http
        .get(format!("{base}/api/bots/{bot_id}/sandbox"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sb_running["state"], "running");
    assert_eq!(
        sb_running["active_leases"], 0,
        "turn lease must be released synchronously once turn ends"
    );
    assert!(
        sb_running["idle_shutdown_at"].is_string(),
        "running idle sandbox should advertise idle_shutdown_at: {sb_running}"
    );

    // 6. Attach passive screen stream WebSocket -> streams PNG without holding a lease
    let (mut screen_ws, _) = tokio_tungstenite::connect_async(format!(
        "{ws_base}/api/bots/{bot_id}/sandbox/screen/stream"
    ))
    .await
    .unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(3), screen_ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(frame, WsMsg::Binary(ref b) if b.starts_with(b"\x89PNG\r\n\x1a\n")));
    assert_eq!(
        state.sandboxes.active_lease_count(&bot_id),
        0,
        "passive screen stream must NOT hold a lease that prevents idle shutdown"
    );

    // 7. Idle sweeper stops the sandbox (not just pauses!) and closes passive screen WebSocket cleanly
    let future = Utc::now() + chrono::Duration::seconds(905);
    let stopped = state
        .sandboxes
        .sweep_idle_sandboxes_at(future)
        .await
        .unwrap();
    assert!(
        stopped.contains(&bot_id),
        "expected idle sandbox to be stopped, got: {stopped:?}"
    );

    let sb_stopped: Value = http
        .get(format!("{base}/api/bots/{bot_id}/sandbox"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sb_stopped["state"], "stopped");
    assert!(sb_stopped["idle_shutdown_at"].is_null());

    // Passive screen WebSocket must close promptly when the sandbox stops
    let ws_closed = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(msg) = screen_ws.next().await {
            if matches!(msg, Ok(WsMsg::Close(_)) | Err(_)) {
                break;
            }
        }
    })
    .await;
    assert!(
        ws_closed.is_ok(),
        "passive screen WebSocket did not close on idle shutdown"
    );

    // 8. Calling a Cua desktop/browser tool wakes the Computer back up AND workspace files are intact!
    let wake_resp = http
        .post(format!("{base}/api/threads/{th_id}/messages"))
        .json(&json!({
            "content": r#"[call:cua.browser_navigate url="https://woke-on-demand.test"] [call:kbots.sandbox_file_read path="note.txt"]"#
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(wake_resp.status().as_u16(), 201);
    let wake_done = wait_for_assistant_done(&http, &base, &th_id).await;
    assert_eq!(wake_done["status"], "completed");
    let reply = wake_done["content"].as_str().unwrap();
    assert!(
        reply.contains("https://woke-on-demand.test"),
        "got: {reply}"
    );
    assert!(
        reply.contains("persisted across idle shutdown"),
        "workspace file must survive idle stop & wake, got: {reply}"
    );

    let sb_rewoken: Value = http
        .get(format!("{base}/api/bots/{bot_id}/sandbox"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sb_rewoken["state"], "running");
    assert_eq!(sb_rewoken["active_leases"], 0);
}

#[tokio::test]
async fn per_bot_idle_timeout_override_opt_out_and_validation() {
    let (base, _ws_base, state, _dir) = spawn_test_server(Duration::from_secs(900)).await;
    let http = reqwest::Client::new();

    // 1. Validation rejects non-integer or negative idle_timeout_secs
    let bad1 = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Bad Timeout 1",
            "sandbox_provider": "emulator_cua",
            "sandbox_config": { "idle_timeout_secs": -10 }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad1.status().as_u16(), 400);

    let bad2 = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Bad Timeout 2",
            "sandbox_provider": "emulator_cua",
            "sandbox_config": { "idle_timeout_secs": "fast" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad2.status().as_u16(), 400);

    // 2. Create Bot Fast (60s override) and Bot Never (0 = opt-out)
    let bot_fast: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Fast Sleep Bot",
            "sandbox_provider": "emulator_cua",
            "sandbox_config": { "idle_timeout_secs": 60 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fast_id = bot_fast["id"].as_str().unwrap().to_string();

    let bot_never: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Always On Bot",
            "sandbox_provider": "emulator_cua",
            "sandbox_config": { "idle_timeout_secs": 0 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let never_id = bot_never["id"].as_str().unwrap().to_string();

    // Start both sandboxes
    for id in [&fast_id, &never_id] {
        let r: Value = http
            .post(format!("{base}/api/bots/{id}/sandbox/start"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r["state"], "running");
    }

    let never_status: Value = http
        .get(format!("{base}/api/bots/{never_id}/sandbox"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(never_status["idle_timeout_secs"].is_null());
    assert!(never_status["idle_shutdown_at"].is_null());

    // 3. Sweep at +90s -> Fast Sleep Bot stops, Always On Bot stays running
    let stopped_90s = state
        .sandboxes
        .sweep_idle_sandboxes_at(Utc::now() + chrono::Duration::seconds(90))
        .await
        .unwrap();
    assert!(stopped_90s.contains(&fast_id));
    assert!(!stopped_90s.contains(&never_id));

    // 4. Sweep at +12 hours -> Always On Bot STILL stays running
    let stopped_12h = state
        .sandboxes
        .sweep_idle_sandboxes_at(Utc::now() + chrono::Duration::hours(12))
        .await
        .unwrap();
    assert!(!stopped_12h.contains(&never_id));

    // 5. Re-enable idle shutdown on Bot Never via PATCH -> now sweep stops it
    let patch = http
        .patch(format!("{base}/api/bots/{never_id}"))
        .json(&json!({ "sandbox_config": { "idle_timeout_secs": 120 } }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch.status().as_u16(), 200);

    let stopped_after_patch = state
        .sandboxes
        .sweep_idle_sandboxes_at(Utc::now() + chrono::Duration::hours(1))
        .await
        .unwrap();
    assert!(stopped_after_patch.contains(&never_id));

    // 6. System probe reports server default idle timeout
    let probe: Value = http
        .get(format!("{base}/api/system/sandboxes"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(probe["default_idle_timeout_secs"], 900);
}

#[tokio::test]
async fn paused_sandbox_stopped_by_sweeper_and_creating_reconciled_on_startup() {
    let (base, _ws_base, state, _dir) = spawn_test_server(Duration::from_secs(300)).await;
    let http = reqwest::Client::new();

    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Reconcile Bot",
            "sandbox_provider": "emulator_cua"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();
    let ws_id = bot["workspace_id"].as_str().unwrap().to_string();

    // Start then pause -> sweeper must still transition Paused -> Stopped once idle TTL elapses
    state
        .sandboxes
        .ensure_bot_sandbox_running(&ws_id, &bot_id)
        .await
        .unwrap();
    state
        .sandboxes
        .pause_bot_sandbox(&ws_id, &bot_id)
        .await
        .unwrap();
    assert_eq!(
        state
            .sandboxes
            .get_status(&ws_id, &bot_id, false)
            .await
            .unwrap()
            .state,
        SandboxState::Paused
    );

    let stopped = state
        .sandboxes
        .sweep_idle_sandboxes_at(Utc::now() + chrono::Duration::seconds(310))
        .await
        .unwrap();
    assert!(stopped.contains(&bot_id));
    assert_eq!(
        state
            .sandboxes
            .get_status(&ws_id, &bot_id, false)
            .await
            .unwrap()
            .state,
        SandboxState::Stopped
    );

    // Simulate orphaned 'creating' row left by a crash -> reconcile_on_startup resets to 'stopped'
    repos::update_sandbox_state(&state.db, &ws_id, &bot_id, "creating", None)
        .await
        .unwrap();
    reconcile_on_startup(&state.db).await.unwrap();
    assert_eq!(
        state
            .sandboxes
            .get_status(&ws_id, &bot_id, false)
            .await
            .unwrap()
            .state,
        SandboxState::Stopped
    );
}

#[tokio::test]
async fn cua_mcp_proxy_reuses_upstream_session_for_named_sessions_and_sandbox_stop_tool_powers_off()
{
    let (base, _ws_base, state, _dir) = spawn_test_server(Duration::from_secs(900)).await;
    let http = reqwest::Client::new();

    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Cua Session & Stop Bot",
            "sandbox_provider": "emulator_cua"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();
    let ws_id = bot["workspace_id"].as_str().unwrap().to_string();

    let thread: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "Session & Stop Thread" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = thread["id"].as_str().unwrap().to_string();

    // 1. Calling sandbox_stop via /mcp/internal while Computer is already stopped MUST NOT wake it
    let tok1 = kbots_routines::mint_internal_mcp_token_for_turn(
        &state.cipher,
        &ws_id,
        &bot_id,
        &thread_id,
        Some("turn-1"),
        Duration::from_secs(60),
        true,
    )
    .unwrap();
    let mut hdrs1 = BTreeMap::new();
    hdrs1.insert("Authorization".to_string(), format!("Bearer {tok1}"));

    let mut internal_mcp =
        StreamableHttpMcpClient::new(format!("{base}/mcp/internal"), hdrs1.clone()).unwrap();
    internal_mcp.initialize().await.unwrap();
    let internal_tools = internal_mcp.list_tools().await.unwrap();
    let internal_names: Vec<&str> = internal_tools
        .iter()
        .filter_map(|t| t.get("name").and_then(|v| v.as_str()))
        .collect();
    assert!(
        internal_names.contains(&"sandbox_stop"),
        "expected sandbox_stop in /mcp/internal tools: {internal_names:?}"
    );

    let stop_when_off = internal_mcp
        .call_tool("sandbox_stop", json!({}))
        .await
        .unwrap();
    assert_ne!(stop_when_off["isError"], true);
    let stop_when_off_text = stop_when_off["content"][0]["text"].as_str().unwrap();
    let stop_when_off_json: Value = serde_json::from_str(stop_when_off_text).unwrap();
    assert_eq!(stop_when_off_json["already_stopped"], true);
    assert_eq!(
        state
            .sandboxes
            .get_status(&ws_id, &bot_id, false)
            .await
            .unwrap()
            .state,
        SandboxState::Stopped,
        "sandbox_stop on already-stopped computer must not wake it"
    );

    // 2. Repeated /mcp/cua tool calls with a named Cua `session` ("whatsapp") MUST reuse the same
    //    upstream MCP session — both within a single proxy client AND across separate proxy clients (turns).
    let mut cua1 = StreamableHttpMcpClient::new(format!("{base}/mcp/cua"), hdrs1.clone()).unwrap();
    cua1.initialize().await.unwrap();

    let call1 = cua1
        .call_tool("get_desktop_state", json!({ "session": "whatsapp" }))
        .await
        .unwrap();
    assert_ne!(
        call1["isError"], true,
        "first named session call failed: {call1}"
    );

    let call2 = cua1
        .call_tool("list_windows", json!({ "session": "whatsapp" }))
        .await
        .unwrap();
    assert_ne!(
        call2["isError"], true,
        "second named session call on same proxy client must not fail with session_owned_by_other_transport: {call2}"
    );

    // Simulate end-of-turn MCP DELETE + brand new turn client connecting to /mcp/cua
    cua1.close().await;

    let mut cua2 = StreamableHttpMcpClient::new(format!("{base}/mcp/cua"), hdrs1.clone()).unwrap();
    cua2.initialize().await.unwrap();
    let call3 = cua2
        .call_tool("get_desktop_state", json!({ "session": "whatsapp" }))
        .await
        .unwrap();
    assert_ne!(
        call3["isError"], true,
        "named session call across a new turn/proxy session must reuse the persistent upstream connection: {call3}"
    );

    // 3. Write a workspace file, then call sandbox_stop during the active turn -> stops container,
    //    releases turn lease, preserves workspace files, and invalidates the upstream Cua session.
    let write_res = internal_mcp
        .call_tool(
            "sandbox_file_write",
            json!({ "path": "persist.txt", "content": "survived-stop" }),
        )
        .await
        .unwrap();
    assert_ne!(write_res["isError"], true);
    assert_eq!(
        state
            .sandboxes
            .get_status(&ws_id, &bot_id, false)
            .await
            .unwrap()
            .state,
        SandboxState::Running
    );
    assert!(state.sandboxes.active_lease_count(&bot_id) >= 1);

    let stop_live = internal_mcp
        .call_tool("sandbox_stop", json!({}))
        .await
        .unwrap();
    assert_ne!(stop_live["isError"], true);
    let stop_live_json: Value =
        serde_json::from_str(stop_live["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(stop_live_json["status"], "stopped");
    assert_eq!(stop_live_json["already_stopped"], false);

    let status_after_stop = state
        .sandboxes
        .get_status(&ws_id, &bot_id, false)
        .await
        .unwrap();
    assert_eq!(status_after_stop.state, SandboxState::Stopped);
    assert_eq!(status_after_stop.active_leases, 0);

    // 4. Subsequent Cua call wakes the Computer again with a fresh upstream connection and
    //    workspace files remain intact!
    let call4 = cua2
        .call_tool("get_desktop_state", json!({ "session": "whatsapp" }))
        .await
        .unwrap();
    assert_ne!(
        call4["isError"], true,
        "Cua call after sandbox_stop must reconnect cleanly on wake: {call4}"
    );

    let read_res = internal_mcp
        .call_tool("sandbox_file_read", json!({ "path": "persist.txt" }))
        .await
        .unwrap();
    assert_ne!(read_res["isError"], true);
    assert_eq!(read_res["content"][0]["text"], "survived-stop");

    // Clean up turn lease
    state.sandboxes.release_turn_leases("turn-1");
}
