use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use kbots_core::SecretCipher;
use kbots_emulators::StreamableHttpMcpClient;
use kbots_routines::mint_internal_mcp_token_with_capabilities;
use kbots_server::{AppState, build_router};
use serde_json::{Value, json};

async fn spawn_test_server(emulator_mode: bool) -> (String, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("optional_computer.db"),
    ))
    .await
    .unwrap();
    let state = Arc::new(AppState::new(
        db,
        SecretCipher::generate(),
        true,
        emulator_mode,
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

async fn wait_for_assistant_done(http: &reqwest::Client, base: &str, thread_id: &str) -> Value {
    for _ in 0..60 {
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
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for assistant message on thread {thread_id}");
}

#[tokio::test]
async fn disabled_computer_bot_chat_memory_routines_notifications_and_proxy_guards() {
    let (base, state, _dir) = spawn_test_server(true).await;
    let http = reqwest::Client::new();

    // 1. Invalid sandbox_provider is rejected with 400
    let bad_resp = http
        .post(format!("{base}/api/bots"))
        .json(&json!({ "name": "Bad Bot", "sandbox_provider": "bogus_provider" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status().as_u16(), 400);

    // 2. Create bot with Computer disabled ("none")
    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "No-Computer Bot",
            "harness_type": "emulator",
            "sandbox_provider": "none"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();
    let ws_id = bot["workspace_id"].as_str().unwrap().to_string();
    assert_eq!(bot["sandbox_provider"], "none");
    assert_eq!(bot["sandbox_state"], "disabled");

    // 3. Sandbox status and proxy endpoints behave cleanly when disabled
    let sb_status: Value = http
        .get(format!("{base}/api/bots/{bot_id}/sandbox"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sb_status["provider"], "none");
    assert_eq!(sb_status["state"], "disabled");
    assert!(sb_status["external_id"].is_null());
    assert!(sb_status["volume_name"].is_null());
    assert!(sb_status["error_message"].is_null());

    for (method, path) in [
        ("POST", format!("{base}/api/bots/{bot_id}/sandbox/start")),
        (
            "GET",
            format!("{base}/api/bots/{bot_id}/sandbox/screenshot"),
        ),
        ("GET", format!("{base}/api/bots/{bot_id}/sandbox/files")),
        (
            "GET",
            format!("{base}/api/bots/{bot_id}/sandbox/screen/stream"),
        ),
        ("GET", format!("{base}/api/bots/{bot_id}/sandbox/terminal")),
    ] {
        let resp = match method {
            "POST" => http.post(&path).send().await.unwrap(),
            _ => http.get(&path).send().await.unwrap(),
        };
        assert_eq!(
            resp.status().as_u16(),
            400,
            "expected 400 for disabled Computer on {method} {path}"
        );
    }

    let stop_resp: Value = http
        .post(format!("{base}/api/bots/{bot_id}/sandbox/stop"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stop_resp["state"], "disabled");

    // 4. Internal MCP omits sandbox_* tools when Computer is disabled and rejects sandbox_exec cleanly
    let token = mint_internal_mcp_token_with_capabilities(
        &state.cipher,
        &ws_id,
        &bot_id,
        "th-check",
        Duration::from_secs(60),
        false,
    )
    .unwrap();
    let mut hdrs = BTreeMap::new();
    hdrs.insert("Authorization".to_string(), format!("Bearer {token}"));
    let mut mcp = StreamableHttpMcpClient::new(format!("{base}/mcp/internal"), hdrs).unwrap();
    mcp.initialize().await.unwrap();
    let tools = mcp.list_tools().await.unwrap();
    let tool_names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(|v| v.as_str()))
        .collect();
    assert!(!tool_names.contains(&"sandbox_exec"));
    assert!(!tool_names.contains(&"sandbox_file_list"));
    assert!(!tool_names.contains(&"sandbox_file_read"));
    assert!(!tool_names.contains(&"sandbox_file_write"));
    assert!(!tool_names.contains(&"sandbox_file_delete"));
    assert!(!tool_names.contains(&"sandbox_stop"));
    assert!(tool_names.contains(&"memory_note"));
    assert!(tool_names.contains(&"memory_nap"));
    assert!(tool_names.contains(&"memory_recall"));
    assert!(tool_names.contains(&"memory_zoom"));
    assert!(tool_names.contains(&"memory_forget"));
    assert!(!tool_names.contains(&"memory_wake"));
    assert!(!tool_names.contains(&"memory_write"));
    assert!(tool_names.contains(&"routines_create"));
    assert!(tool_names.contains(&"notify_user"));

    let exec_res = mcp
        .call_tool("sandbox_exec", json!({ "command": "echo nope" }))
        .await
        .unwrap();
    assert_eq!(exec_res["isError"], true);

    let stop_res = mcp.call_tool("sandbox_stop", json!({})).await.unwrap();
    assert_eq!(stop_res["isError"], true);

    // 5. Chat turn with memory_note, routines_create, and notify_user succeeds without any sandbox
    let th: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "Chat Without Computer" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let th_id = th["id"].as_str().unwrap().to_string();

    let prompt = concat!(
        r#"[call:kbots.memory_note text="mode: computer_disabled_ok"] "#,
        r#"[call:kbots.routines_create name="Heartbeat" prompt="Say heartbeat ok" trigger_type="cron" cron_expr="0 9 * * *" timezone="UTC"] "#,
        r#"[call:kbots.notify_user title="No Computer Needed" body="Everything works" level="info"]"#
    );
    let send = http
        .post(format!("{base}/api/threads/{th_id}/messages"))
        .json(&json!({ "content": prompt }))
        .send()
        .await
        .unwrap();
    assert_eq!(send.status().as_u16(), 201);

    let asst = wait_for_assistant_done(&http, &base, &th_id).await;
    assert_eq!(asst["status"], "completed", "unexpected message: {asst}");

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
            .any(|m| m["kind"] == "memory" && m["text"] == "mode: computer_disabled_ok")
    );

    let routines: Vec<Value> = http
        .get(format!("{base}/api/bots/{bot_id}/routines"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(routines.len(), 1);
    let routine_id = routines[0]["id"].as_str().unwrap().to_string();

    // 6. Executing a routine on a Computer-disabled bot succeeds
    let run_resp: Value = http
        .post(format!("{base}/api/routines/{routine_id}/run"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run_id = run_resp["id"].as_str().unwrap().to_string();
    let mut final_run = Value::Null;
    for _ in 0..80 {
        let runs: Vec<Value> = http
            .get(format!("{base}/api/routines/{routine_id}/runs"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(r) = runs.into_iter().find(|r| r["id"] == run_id)
            && r["status"] != "queued"
            && r["status"] != "running"
        {
            final_run = r;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(final_run["status"], "succeeded", "routine run: {final_run}");

    // 7. Switching an emulator_cua bot to "none" cleanly disables its Computer
    let bot2: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Switchable Bot",
            "harness_type": "emulator",
            "sandbox_provider": "emulator_cua"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot2_id = bot2["id"].as_str().unwrap().to_string();
    let start2: Value = http
        .post(format!("{base}/api/bots/{bot2_id}/sandbox/start"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(start2["state"], "running");

    let patched: Value = http
        .patch(format!("{base}/api/bots/{bot2_id}"))
        .json(&json!({ "sandbox_provider": "none" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched["sandbox_provider"], "none");
    assert_eq!(patched["sandbox_state"], "disabled");

    let sb2_after: Value = http
        .get(format!("{base}/api/bots/{bot2_id}/sandbox"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sb2_after["provider"], "none");
    assert_eq!(sb2_after["state"], "disabled");
}

#[tokio::test]
async fn docker_cua_unavailable_degrades_gracefully_without_blocking_chat_or_routines() {
    let (base, _state, dir) = spawn_test_server(true).await;
    let http = reqwest::Client::new();

    // Point DOCKER_HOST at a non-existent Unix socket to simulate rootful/unreachable Docker
    let fake_sock = dir.path().join("unreachable-rootful-docker.sock");
    let prev_docker_host = std::env::var_os("DOCKER_HOST");
    unsafe {
        std::env::set_var("DOCKER_HOST", format!("unix://{}", fake_sock.display()));
    }

    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Docker Degraded Bot",
            "harness_type": "emulator",
            "sandbox_provider": "docker_cua"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();

    let th: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "Degraded Turn" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let th_id = th["id"].as_str().unwrap().to_string();

    // First, a plain memory turn does NOT need the Computer and leaves sandbox stopped without touching Docker!
    let plain_send = http
        .post(format!("{base}/api/threads/{th_id}/messages"))
        .json(&json!({
            "content": r#"Hello! [call:kbots.memory_note text="lazy_no_docker: skipped_computer_boot"]"#
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(plain_send.status().as_u16(), 201);
    let plain_asst = wait_for_assistant_done(&http, &base, &th_id).await;
    assert_eq!(plain_asst["status"], "completed");

    let sb_before_computer: Value = http
        .get(format!("{base}/api/bots/{bot_id}/sandbox"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        sb_before_computer["state"], "stopped",
        "plain turn must not wake Docker sandbox: {sb_before_computer}"
    );

    // Subscribe to thread SSE stream before sending a turn that actually requests the Computer
    let sse_resp = http
        .get(format!("{base}/api/threads/{th_id}/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status().as_u16(), 200);
    let mut sse_stream = sse_resp.bytes_stream();

    let send = http
        .post(format!("{base}/api/threads/{th_id}/messages"))
        .json(&json!({
            "content": r#"[call:cua.get_desktop_state] [call:kbots.memory_note text="degraded: chat_works_without_docker"]"#
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(send.status().as_u16(), 201);

    // Wait for non-blocking computer_unavailable + message_completed SSE events
    let mut sse_buf = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(250), sse_stream.next()).await
        {
            sse_buf.push_str(&String::from_utf8_lossy(&chunk));
            if sse_buf.contains("event: computer_unavailable")
                && sse_buf.contains("event: message_completed")
            {
                break;
            }
        }
    }
    assert!(
        sse_buf.contains("event: computer_unavailable"),
        "expected computer_unavailable SSE event, got: {sse_buf}"
    );
    assert!(
        sse_buf.contains("event: message_completed"),
        "expected message_completed SSE event, got: {sse_buf}"
    );

    let asst = wait_for_assistant_done(&http, &base, &th_id).await;
    assert_eq!(
        asst["status"], "completed",
        "chat turn must complete even when Docker sandbox fails: {asst}"
    );

    // Memory tool still worked via /mcp/internal
    let wake: Value = http
        .get(format!("{base}/api/bots/{bot_id}/memory"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        wake["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["kind"] == "memory" && m["text"] == "degraded: chat_works_without_docker")
    );

    // Sandbox status surfaces the Docker error for ComputerPanel diagnostics
    let sb_status: Value = http
        .get(format!("{base}/api/bots/{bot_id}/sandbox"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sb_status["provider"], "docker_cua");
    assert_eq!(sb_status["state"], "error");
    assert!(
        sb_status["error_message"]
            .as_str()
            .unwrap_or("")
            .contains("Docker"),
        "expected actionable Docker diagnostic, got: {sb_status}"
    );

    // Restore DOCKER_HOST
    unsafe {
        match prev_docker_host {
            Some(v) => std::env::set_var("DOCKER_HOST", v),
            None => std::env::remove_var("DOCKER_HOST"),
        }
    }
}

#[tokio::test]
async fn non_emulator_mode_defaults_new_bot_to_no_computer() {
    let (base, _state, _dir) = spawn_test_server(false).await;
    let http = reqwest::Client::new();

    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Default Production Bot",
            "harness_model": "gpt-4o-mini"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bot["harness_type"], "rig");
    assert_eq!(bot["sandbox_provider"], "none");
    assert_eq!(bot["sandbox_state"], "disabled");

    let probe: Value = http
        .get(format!("{base}/api/system/sandboxes"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(probe["emulator_available"], false);
}

#[tokio::test]
async fn emulator_mode_exposes_emulator_sandbox_in_system_probe() {
    let (base, _state, _dir) = spawn_test_server(true).await;
    let http = reqwest::Client::new();

    let probe: Value = http
        .get(format!("{base}/api/system/sandboxes"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(probe["emulator_available"], true);
}
