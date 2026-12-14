use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use kbots_core::{AgentHarness, AgentStreamEvent, AgentTurnRequest, HostSecurityPolicy};
use kbots_emulators::EmulatorAgentHarness;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn agent_emulator_stdio_lifecycle_resume_cancel_and_mcp() {
    let seen_initialized = Arc::new(Mutex::new(false));
    let seen_flag = seen_initialized.clone();
    let mcp_app = Router::new()
        .route(
            "/mcp",
            post(
                |State(flag): State<Arc<Mutex<bool>>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("");
                    let id = body.get("id").cloned().unwrap_or(Value::Null);
                    let mut resp_headers = HeaderMap::new();
                    resp_headers.insert("mcp-session-id", "test-mcp-session-1".parse().unwrap());
                    match method {
                        "initialize" => (
                            resp_headers,
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2025-06-18",
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "test-mcp", "version": "0.1.0" }
                                }
                            })),
                        ),
                        "notifications/initialized" => {
                            assert_eq!(
                                headers.get("mcp-session-id").and_then(|v| v.to_str().ok()),
                                Some("test-mcp-session-1")
                            );
                            *flag.lock().await = true;
                            (resp_headers, Json(json!({})))
                        }
                        "tools/list" => (
                            resp_headers,
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "tools": [{ "name": "ping" }] }
                            })),
                        ),
                        "tools/call" => {
                            assert!(
                                *flag.lock().await,
                                "notifications/initialized must precede tools/call"
                            );
                            let tool = body
                                .pointer("/params/name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            (
                                resp_headers,
                                Json(json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "content": [{ "type": "text", "text": format!("pong:{tool}") }]
                                    }
                                })),
                            )
                        }
                        _ => (
                            resp_headers,
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32601, "message": "unknown" }
                            })),
                        ),
                    }
                },
            ),
        )
        .with_state(seen_flag);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mcp_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mcp_app).await;
    });

    let state_dir = tempfile::tempdir().unwrap();
    let state_file = state_dir.path().join("acp_state.json");
    let bin = env!("CARGO_BIN_EXE_kbots-emu-acp");

    // Spawn 1: initialize (sandbox-only), session/new, call MCP tool + host_tool_probe
    let mut child = Command::new(bin)
        .env("KBOTS_EMU_ACP_STATE_PATH", &state_file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false
            }
        }
    });
    stdin
        .write_all(format!("{init_req}\n").as_bytes())
        .await
        .unwrap();
    let init_line = stdout.next_line().await.unwrap().unwrap();
    let init_resp: Value = serde_json::from_str(&init_line).unwrap();
    assert_eq!(init_resp["result"]["protocolVersion"], 1);
    assert_eq!(
        init_resp["result"]["agentCapabilities"]["loadSession"],
        true
    );

    let new_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "session/new",
        "params": {
            "cwd": "/tmp",
            "mcpServers": [{
                "type": "http",
                "name": "kbots",
                "url": format!("http://{mcp_addr}/mcp"),
                "headers": [{ "name": "Authorization", "value": "Bearer test" }]
            }]
        }
    });
    stdin
        .write_all(format!("{new_req}\n").as_bytes())
        .await
        .unwrap();
    let new_line = stdout.next_line().await.unwrap().unwrap();
    let new_resp: Value = serde_json::from_str(&new_line).unwrap();
    let session_id = new_resp["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    let prompt_req = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": [{ "type": "text", "text": "[simulate:host_tool_probe] [call:kbots.ping]" }]
        }
    });
    stdin
        .write_all(format!("{prompt_req}\n").as_bytes())
        .await
        .unwrap();

    let mut saw_tool_start = false;
    let mut saw_tool_result = false;
    let mut collected = String::new();
    loop {
        let line = stdout.next_line().await.unwrap().unwrap();
        let val: Value = serde_json::from_str(&line).unwrap();
        if val.get("id") == Some(&json!(3)) {
            assert_eq!(val["result"]["stopReason"], "end_turn");
            break;
        }
        if val.get("method") == Some(&json!("session/update")) {
            let u = &val["params"]["update"];
            match u["sessionUpdate"].as_str() {
                Some("tool_call") => saw_tool_start = true,
                Some("tool_call_update") => saw_tool_result = true,
                Some("agent_message_chunk") => {
                    collected.push_str(u["content"]["text"].as_str().unwrap_or(""));
                }
                _ => {}
            }
        }
    }
    assert!(saw_tool_start && saw_tool_result);
    assert!(collected.contains("HOST_POLICY_OK"));
    assert!(collected.contains("pong:ping"));
    assert!(*seen_initialized.lock().await);

    drop(stdin);
    let _ = child.wait().await;

    // Spawn 2: fresh process resumes session via session/load and cancels a slow prompt
    let mut child2 = Command::new(bin)
        .env("KBOTS_EMU_ACP_STATE_PATH", &state_file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin2 = child2.stdin.take().unwrap();
    let mut stdout2 = BufReader::new(child2.stdout.take().unwrap()).lines();

    stdin2
        .write_all(format!("{init_req}\n").as_bytes())
        .await
        .unwrap();
    let _ = stdout2.next_line().await.unwrap().unwrap();

    let load_req = json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "session/load",
        "params": { "sessionId": session_id, "cwd": "/tmp", "mcpServers": [] }
    });
    stdin2
        .write_all(format!("{load_req}\n").as_bytes())
        .await
        .unwrap();
    let load_line = stdout2.next_line().await.unwrap().unwrap();
    let load_resp: Value = serde_json::from_str(&load_line).unwrap();
    assert_eq!(load_resp["result"]["sessionId"], session_id);

    let slow_req = json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": [{ "type": "text", "text": "[simulate:slow ms=5000]" }]
        }
    });
    stdin2
        .write_all(format!("{slow_req}\n").as_bytes())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    let cancel_req = json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": { "sessionId": session_id }
    });
    stdin2
        .write_all(format!("{cancel_req}\n").as_bytes())
        .await
        .unwrap();

    loop {
        let line = stdout2.next_line().await.unwrap().unwrap();
        let val: Value = serde_json::from_str(&line).unwrap();
        if val.get("id") == Some(&json!(11)) {
            assert_eq!(val["result"]["stopReason"], "cancelled");
            break;
        }
    }

    drop(stdin2);
    let _ = child2.wait().await;
}

#[tokio::test]
async fn agent_emulator_detects_host_policy_violation_and_in_process_harness_works() {
    let bin = env!("CARGO_BIN_EXE_kbots-emu-acp");
    let mut child = Command::new(bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();

    // Unsafe client capabilities: terminal = true
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {
                "fs": { "readTextFile": true, "writeTextFile": false },
                "terminal": true
            }
        }
    });
    stdin
        .write_all(format!("{init_req}\n").as_bytes())
        .await
        .unwrap();
    let _ = stdout.next_line().await.unwrap().unwrap();

    let new_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "session/new",
        "params": { "cwd": "/tmp", "mcpServers": [] }
    });
    stdin
        .write_all(format!("{new_req}\n").as_bytes())
        .await
        .unwrap();
    let new_resp: Value =
        serde_json::from_str(&stdout.next_line().await.unwrap().unwrap()).unwrap();
    let sid = new_resp["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    let probe_req = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "session/prompt",
        "params": {
            "sessionId": sid,
            "prompt": [{ "type": "text", "text": "[simulate:host_tool_probe]" }]
        }
    });
    stdin
        .write_all(format!("{probe_req}\n").as_bytes())
        .await
        .unwrap();

    loop {
        let line = stdout.next_line().await.unwrap().unwrap();
        let val: Value = serde_json::from_str(&line).unwrap();
        if val.get("id") == Some(&json!(3)) {
            assert!(val.get("error").is_some());
            assert!(
                val["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("HOST_POLICY_VIOLATION")
            );
            break;
        }
    }
    drop(stdin);
    let _ = child.wait().await;

    // Also verify in-process EmulatorAgentHarness
    let harness = EmulatorAgentHarness::new();
    let (tx, mut rx) = mpsc::channel(32);
    let res = harness
        .run_turn(
            AgentTurnRequest {
                workspace_id: "ws1".into(),
                bot_id: "bot1".into(),
                thread_id: "th1".into(),
                driver_key: "emulator".into(),
                existing_session: None,
                recent_history: vec![],
                system_prompt: "be helpful".into(),
                user_message: "hello world".into(),
                model: None,
                harness_config: json!({}),
                mcp_servers: vec![],
                security_policy: HostSecurityPolicy::SandboxOnly,
                timeout: Duration::from_secs(10),
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(res.full_text.contains("hello world"));
    let mut got_completed = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, AgentStreamEvent::Completed { .. }) {
            got_completed = true;
        }
    }
    assert!(got_completed);
}
