use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, response::IntoResponse};
use kbots_core::{
    AgentHarness, AgentStreamEvent, AgentTurnRequest, HarnessKind, HarnessSessionRef,
    HostSecurityPolicy, McpServerConfig,
};
use kbots_emulators::EmulatorAgentHarness;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn base_request(driver_key: &str, user_message: &str) -> AgentTurnRequest {
    AgentTurnRequest {
        workspace_id: "ws-1".into(),
        bot_id: "bot-1".into(),
        thread_id: "thr-1".into(),
        driver_key: driver_key.into(),
        existing_session: None,
        recent_history: vec![],
        system_prompt: "You are a helpful test assistant.".into(),
        user_message: user_message.into(),
        model: None,
        harness_config: json!({}),
        mcp_servers: vec![],
        security_policy: HostSecurityPolicy::SandboxOnly,
        timeout: Duration::from_secs(10),
    }
}

#[tokio::test]
async fn emulator_probe_and_session_persistence_across_reload() {
    let dir = tempfile::tempdir().unwrap();
    let state_path = dir.path().join("emu_state.json");

    let harness = EmulatorAgentHarness::with_state_path(state_path.clone());
    let probe = harness.probe().await.unwrap();
    assert_eq!(probe.kind, HarnessKind::Emulator);
    assert!(probe.available);

    let (tx1, mut rx1) = mpsc::channel(32);
    let mut req1 = base_request("emulator", "Hello deterministic runtime");
    let res1 = harness
        .run_turn(req1, tx1, CancellationToken::new())
        .await
        .unwrap();
    let sess = res1.session.clone().expect("session established");
    assert_eq!(sess.driver, "emulator");
    assert!(res1.usage.is_some());

    let mut events = vec![];
    while let Ok(ev) = rx1.try_recv() {
        events.push(ev);
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentStreamEvent::Completed { .. }))
    );

    // Reload from disk into a fresh harness instance and resume the session.
    let harness_reloaded = EmulatorAgentHarness::with_state_path(state_path);
    let (tx2, _rx2) = mpsc::channel(32);
    req1 = AgentTurnRequest {
        existing_session: Some(HarnessSessionRef {
            driver: sess.driver.clone(),
            session_id: sess.session_id.clone(),
        }),
        ..base_request("emulator", "Second turn in same session")
    };
    let res2 = harness_reloaded
        .run_turn(req1, tx2, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(res2.session.unwrap().session_id, sess.session_id);
    assert!(res2.full_text.contains("turn=2") || res2.full_text.contains("Second turn"));
}

#[tokio::test]
async fn emulator_executes_http_mcp_directives_cancellation_and_errors() {
    let seen_tool_call = Arc::new(AtomicBool::new(false));
    let mcp_app = Router::new()
        .route(
            "/mcp",
            post(
                |State(seen): State<Arc<AtomicBool>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    assert_eq!(
                        headers.get("x-test").and_then(|v| v.to_str().ok()),
                        Some("secret-hdr")
                    );
                    let id = body.get("id").cloned().unwrap_or(Value::Null);
                    let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("");
                    match method {
                        "initialize" => Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": kbots_core::MCP_PROTOCOL_VERSION,
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "mock", "version": "1.0" }
                            }
                        }))
                        .into_response(),
                        "tools/list" => Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [{
                                    "name": "ping",
                                    "description": "Ping test tool",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": { "msg": { "type": "string" } }
                                    }
                                }]
                            }
                        }))
                        .into_response(),
                        "tools/call" => {
                            seen.store(true, Ordering::SeqCst);
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "content": [{ "type": "text", "text": "pong" }] }
                            }))
                            .into_response()
                        }
                        _ => Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} }))
                            .into_response(),
                    }
                },
            ),
        )
        .with_state(seen_tool_call.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mcp_app).await;
    });

    let harness = EmulatorAgentHarness::new();
    let mut headers = BTreeMap::new();
    headers.insert("x-test".to_string(), "secret-hdr".to_string());

    let mut req = base_request("emulator", r#"[call:mock.ping msg="hi"]"#);
    req.mcp_servers = vec![McpServerConfig::Http {
        name: "mock".to_string(),
        url: format!("http://{addr}/mcp"),
        headers,
    }];

    let (tx, mut rx) = mpsc::channel(32);
    let res = harness
        .run_turn(req, tx, CancellationToken::new())
        .await
        .unwrap();
    assert!(seen_tool_call.load(Ordering::SeqCst));
    assert!(!res.full_text.is_empty());

    let mut saw_start = false;
    let mut saw_result = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            AgentStreamEvent::ToolCallStart { tool_name, .. } if tool_name == "ping" => {
                saw_start = true
            }
            AgentStreamEvent::ToolCallResult { is_error, .. } if !is_error => saw_result = true,
            _ => {}
        }
    }
    assert!(saw_start && saw_result);

    // Cancellation during [simulate:slow ms=2000]
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel_trigger.cancel();
    });
    let (tx_c, _rx_c) = mpsc::channel(32);
    let slow_res = harness
        .run_turn(
            base_request("emulator", "[simulate:slow ms=2000]"),
            tx_c,
            cancel,
        )
        .await;
    assert!(slow_res.is_err());

    // Error simulation
    let (tx_e, _rx_e) = mpsc::channel(32);
    let err_res = harness
        .run_turn(
            base_request("emulator", r#"[simulate:error msg="boom"]"#),
            tx_e,
            CancellationToken::new(),
        )
        .await;
    assert!(err_res.is_err());
    assert!(err_res.unwrap_err().to_string().contains("boom"));
}
