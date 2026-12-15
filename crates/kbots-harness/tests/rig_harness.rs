use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex as StdMutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use kbots_core::{
    AgentHarness, AgentStreamEvent, AgentTurnRequest, ConversationHistoryItem, CoreError,
    HostSecurityPolicy, McpServerConfig, OpenAiApiMode, OpenAiCompatibleConfig,
    OpenAiCompatibleSecrets, OpenAiOAuthConfig, OpenAiOAuthSecrets, RigBotHarnessConfig,
    SandboxKind, SecretCipher,
};
use kbots_db::DbConfig;
use kbots_db::repos::{self, CreateBotParams, CreateLlmProviderParams};
use kbots_emulators::EmulatorCuaSandbox;
use kbots_harness::{
    ConnectedMcpPool, DeviceAuthPollOutcome, HarnessRegistry, OAuthManager, RigAgentHarness,
    encrypt_typed_secrets, probe_openai_compatible,
};
use kbots_integrations::{github_tool_definitions, slack_tool_definitions};
use kbots_routines::{
    InternalMcpState, RoutineExecutionOutcome, RoutineExecutor, RoutineScheduler,
    handle_internal_mcp, mint_internal_mcp_token,
};
use kbots_sandbox::SandboxManager;
use rig::http_client::DynHttpClient;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct NoopRoutineExecutor;

#[async_trait::async_trait]
impl RoutineExecutor for NoopRoutineExecutor {
    async fn execute_routine_run(
        &self,
        _routine: &kbots_db::RoutineRow,
        _run: &kbots_db::RoutineRunRow,
    ) -> RoutineExecutionOutcome {
        RoutineExecutionOutcome {
            status: "succeeded".to_string(),
            thread_id: None,
            summary: None,
            error_message: None,
        }
    }
}

fn unsigned_jwt(claims: Value) -> String {
    let hdr = BASE64_URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
    let payload = BASE64_URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
    format!("{hdr}.{payload}.sig")
}

fn make_turn_request(
    workspace_id: &str,
    bot_id: &str,
    thread_id: &str,
    user_message: &str,
    harness_config: Value,
    mcp_servers: Vec<McpServerConfig>,
    timeout: Duration,
) -> AgentTurnRequest {
    AgentTurnRequest {
        workspace_id: workspace_id.to_string(),
        bot_id: bot_id.to_string(),
        thread_id: thread_id.to_string(),
        driver_key: "rig".to_string(),
        existing_session: None,
        recent_history: vec![],
        system_prompt: "You are a helpful test assistant.".to_string(),
        user_message: user_message.to_string(),
        model: None,
        harness_config,
        mcp_servers,
        security_policy: HostSecurityPolicy::SandboxOnly,
        timeout,
    }
}

fn sse_bytes(chunks: &[String]) -> Bytes {
    let body = chunks.concat();
    Bytes::from(body)
}

#[tokio::test]
async fn mcp_pool_compliance_disambiguation_headers_is_error_and_stdio_lifecycle() {
    let db = kbots_db::connect_and_migrate(&DbConfig::in_memory())
        .await
        .unwrap();
    let cipher = SecretCipher::from_bytes([7u8; 32]);
    let ws = repos::create_workspace(&db, "MCP WS", "mcp-ws")
        .await
        .unwrap();
    let bot = repos::create_bot(
        &db,
        CreateBotParams {
            workspace_id: &ws.id,
            name: "Bot",
            description: "MCP test bot",
            system_prompt: "prompt",
            harness_type: "rig",
            harness_model: Some("gpt-4o"),
            harness_config_json: "{}",
            sandbox_provider: "none",
            sandbox_config_json: "{}",
        },
    )
    .await
    .unwrap();
    let thread = repos::create_thread(&db, &ws.id, &bot.id, "Thread", "chat", None)
        .await
        .unwrap();

    // 1. Real kbots_routines internal MCP server over HTTP
    let sandboxes = Arc::new(SandboxManager::new(
        db.clone(),
        cipher.clone(),
        SandboxKind::None,
        Duration::from_secs(60),
    ));
    let scheduler = Arc::new(RoutineScheduler::new(
        db.clone(),
        Arc::new(NoopRoutineExecutor),
    ));
    let workspaces = Arc::new(kbots_memory::BotWorkspaceManager::new_temp().unwrap());
    let internal_state = Arc::new(InternalMcpState::new(
        db.clone(),
        cipher.clone(),
        sandboxes,
        scheduler,
        workspaces,
        Arc::new(|_| {}),
    ));
    let internal_token = mint_internal_mcp_token(
        &cipher,
        &ws.id,
        &bot.id,
        &thread.id,
        Duration::from_secs(60),
    )
    .unwrap();
    let internal_app = Router::new()
        .route("/mcp/internal", post(handle_internal_mcp))
        .with_state(internal_state);
    let internal_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let internal_addr = internal_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(internal_listener, internal_app).await;
    });

    // 2. Real EmulatorCuaSandbox MCP server over HTTP
    let cua = EmulatorCuaSandbox::spawn("cua-test-tok").await.unwrap();

    // 3. Built-in Slack + GitHub definitions + duplicate "ping" server over HTTP verifying custom headers & Bearer
    let saw_custom_hdr = Arc::new(AtomicUsize::new(0));
    let seen_clone = saw_custom_hdr.clone();
    let connector_app = Router::new().route(
        "/mcp/connectors",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let seen_clone = seen_clone.clone();
            async move {
                assert_eq!(
                    headers.get("authorization").and_then(|v| v.to_str().ok()),
                    Some("Bearer conn-secret")
                );
                assert_eq!(
                    headers.get("x-custom-proxy").and_then(|v| v.to_str().ok()),
                    Some("proxy-ok")
                );
                seen_clone.fetch_add(1, Ordering::SeqCst);
                let id = body.get("id").cloned().unwrap_or(Value::Null);
                let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("");
                match method {
                    "initialize" => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": kbots_core::MCP_PROTOCOL_VERSION,
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "connectors", "version": "1.0" }
                        }
                    }))
                    .into_response(),
                    "tools/list" => {
                        let mut tools = slack_tool_definitions();
                        tools.extend(github_tool_definitions());
                        tools.push(json!({
                            "name": "ping",
                            "description": "Connector ping",
                            "inputSchema": { "type": "object", "properties": {} }
                        }));
                        Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": tools } }))
                            .into_response()
                    }
                    "tools/call" => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": [{ "type": "text", "text": "http-pong" }] }
                    }))
                    .into_response(),
                    _ => Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} })).into_response(),
                }
            }
        }),
    );
    let conn_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let conn_addr = conn_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(conn_listener, connector_app).await;
    });

    // 4. Real stdio MCP server exposing colliding `ping` + `echo`
    let py_script = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    req_id = req.get("id")
    method = req.get("method", "")
    if method == "initialize":
        resp = {"jsonrpc":"2.0","id":req_id,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"py_stdio","version":"1.0"}}}
    elif method == "tools/list":
        resp = {"jsonrpc":"2.0","id":req_id,"result":{"tools":[
            {"name":"ping","description":"Stdio ping","inputSchema":{"type":"object","properties":{}}},
            {"name":"echo","description":"Stdio echo","inputSchema":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}}
        ]}}
    elif method == "tools/call":
        name = req["params"]["name"]
        args = req["params"].get("arguments") or {}
        if name == "ping":
            resp = {"jsonrpc":"2.0","id":req_id,"result":{"content":[{"type":"text","text":"stdio-pong"}]}}
        else:
            resp = {"jsonrpc":"2.0","id":req_id,"result":{"content":[{"type":"text","text":str(args.get("text",""))}]}}
    else:
        if req_id is None:
            continue
        resp = {"jsonrpc":"2.0","id":req_id,"result":{}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

    let mut internal_headers = BTreeMap::new();
    internal_headers.insert(
        "Authorization".to_string(),
        format!("Bearer {internal_token}"),
    );

    let mut cua_headers = BTreeMap::new();
    cua_headers.insert(
        "Authorization".to_string(),
        "Bearer cua-test-tok".to_string(),
    );

    let mut conn_headers = BTreeMap::new();
    // Include reserved "Accept" alongside Bearer + custom header to verify filtering prevents ReservedHeaderConflict
    conn_headers.insert("Accept".to_string(), "application/json".to_string());
    conn_headers.insert(
        "Authorization".to_string(),
        "Bearer conn-secret".to_string(),
    );
    conn_headers.insert("X-Custom-Proxy".to_string(), "proxy-ok".to_string());

    let pool = ConnectedMcpPool::connect_all(&[
        McpServerConfig::Http {
            name: "kbots".to_string(),
            url: format!("http://{internal_addr}/mcp/internal"),
            headers: internal_headers,
        },
        McpServerConfig::Http {
            name: "cua".to_string(),
            url: format!("http://{}/mcp", cua.addr),
            headers: cua_headers,
        },
        McpServerConfig::Http {
            name: "connectors".to_string(),
            url: format!("http://{conn_addr}/mcp/connectors"),
            headers: conn_headers,
        },
        McpServerConfig::Stdio {
            name: "py_stdio".to_string(),
            command: "python3".to_string(),
            args: vec!["-u".to_string(), "-c".to_string(), py_script.to_string()],
            env: BTreeMap::new(),
        },
    ])
    .await
    .unwrap();

    // Verify all expected namespaced tools exist & collide cleanly
    assert!(pool.tool_origins.contains_key("kbots__memory_note"));
    assert!(pool.tool_origins.contains_key("kbots__memory_nap"));
    assert!(pool.tool_origins.contains_key("kbots__memory_recall"));
    assert!(pool.tool_origins.contains_key("kbots__memory_zoom"));
    assert!(pool.tool_origins.contains_key("kbots__memory_forget"));
    assert!(!pool.tool_origins.contains_key("kbots__memory_wake"));
    assert!(!pool.tool_origins.contains_key("kbots__memory_write"));
    assert!(pool.tool_origins.contains_key("cua__click"));
    assert!(
        pool.tool_origins
            .contains_key("connectors__slack_post_message")
    );
    assert!(
        pool.tool_origins
            .contains_key("connectors__github_create_issue")
    );
    assert_eq!(
        pool.tool_origins
            .get("connectors__ping")
            .unwrap()
            .server_name,
        "connectors"
    );
    assert_eq!(
        pool.tool_origins.get("py_stdio__ping").unwrap().server_name,
        "py_stdio"
    );
    assert!(saw_custom_hdr.load(Ordering::SeqCst) > 0);

    // Invoke kbots internal `routines_delete` with missing ID -> must yield ToolExecutionError with model output (from isError: true)
    let del_tool = pool
        .tools
        .iter()
        .find(|t| t.name().as_str() == "kbots__routines_delete")
        .expect("missing kbots__routines_delete");
    let del_res = del_tool
        .run(json!({ "routine_id": "nonexistent_routine_id" }))
        .await;
    assert!(
        del_res.is_err(),
        "isError:true MCP tool should map to recoverable ToolExecutionError"
    );

    // Invoke stdio tool directly
    let echo_tool = pool
        .tools
        .iter()
        .find(|t| t.name().as_str() == "py_stdio__echo")
        .expect("missing py_stdio__echo");
    let echo_out = echo_tool.run(json!({ "text": "hello mcp" })).await.unwrap();
    assert!(echo_out.as_text().unwrap_or("").contains("hello mcp"));

    pool.close_all().await;
}

#[derive(Clone, Default)]
struct MockOpenAiState {
    chat_requests: Arc<StdMutex<Vec<(HeaderMap, Value)>>>,
    responses_requests: Arc<StdMutex<Vec<(HeaderMap, Value)>>>,
    fail_with_500: bool,
    reject_auth: bool,
    slow_delay_ms: u64,
}

fn spawn_mock_openai(state: MockOpenAiState) -> String {
    let app = Router::new()
        .route(
            "/v1/models",
            get(|State(st): State<MockOpenAiState>, headers: HeaderMap| async move {
                if st.reject_auth {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({ "error": { "message": "invalid api key" } })),
                    )
                        .into_response();
                }
                assert_eq!(
                    headers.get("x-gateway-secret").and_then(|v| v.to_str().ok()),
                    Some("gw-999")
                );
                Json(json!({
                    "object": "list",
                    "data": [{ "id": "mock-gpt-chat", "object": "model" }]
                }))
                .into_response()
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|State(st): State<MockOpenAiState>, headers: HeaderMap, Json(body): Json<Value>| async move {
                if st.slow_delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(st.slow_delay_ms)).await;
                }
                if st.fail_with_500 {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": { "message": "upstream failure" } })),
                    )
                        .into_response();
                }
                let idx = {
                    let mut guard = st.chat_requests.lock().unwrap();
                    guard.push((headers, body.clone()));
                    guard.len()
                };
                let msgs = body["messages"].as_array().unwrap();
                let saw_tool_result = msgs.iter().any(|m| m["role"] == "tool");
                let chunks = if idx == 1 || !saw_tool_result {
                    vec![
                        format!(
                            "data: {}\n\n",
                            json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"mock-gpt-chat","choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"Thinking via tool "},"finish_reason":null}]})
                        ),
                        format!(
                            "data: {}\n\n",
                            json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"mock-gpt-chat","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"py_stdio__echo","arguments":"{\"text\":\"roundtrip-ok\"}"}}]},"finish_reason":null}]})
                        ),
                        format!(
                            "data: {}\n\n",
                            json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"mock-gpt-chat","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":40,"completion_tokens":15,"total_tokens":55}})
                        ),
                        "data: [DONE]\n\n".to_string(),
                    ]
                } else {
                    vec![
                        format!(
                            "data: {}\n\n",
                            json!({"id":"c2","object":"chat.completion.chunk","created":2,"model":"mock-gpt-chat","choices":[{"index":0,"delta":{"role":"assistant","content":"Done: roundtrip-ok"},"finish_reason":null}]})
                        ),
                        format!(
                            "data: {}\n\n",
                            json!({"id":"c2","object":"chat.completion.chunk","created":2,"model":"mock-gpt-chat","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":60,"completion_tokens":25,"total_tokens":85}})
                        ),
                        "data: [DONE]\n\n".to_string(),
                    ]
                };
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(axum::body::Body::from(sse_bytes(&chunks)))
                    .unwrap()
            }),
        )
        .route(
            "/v1/responses",
            post(|State(st): State<MockOpenAiState>, headers: HeaderMap, Json(body): Json<Value>| async move {
                st.responses_requests.lock().unwrap().push((headers, body));
                let chunks = vec![
                    format!(
                        "event: response.reasoning_summary_text.delta\ndata: {}\n\n",
                        json!({"type":"response.reasoning_summary_text.delta","output_index":0,"summary_index":0,"delta":"Responses thinking"})
                    ),
                    format!(
                        "event: response.output_text.delta\ndata: {}\n\n",
                        json!({"type":"response.output_text.delta","output_index":1,"content_index":0,"delta":"Responses reply"})
                    ),
                    format!(
                        "event: response.completed\ndata: {}\n\n",
                        json!({"type":"response.completed","response":{"id":"resp_1","status":"completed","output":[{"id":"msg_1","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Responses reply"}]}],"usage":{"input_tokens":22,"output_tokens":9,"total_tokens":31}}})
                    ),
                ];
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(axum::body::Body::from(sse_bytes(&chunks)))
                    .unwrap()
            }),
        )
        .with_state(state);

    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = std_listener.local_addr().unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

#[tokio::test]
async fn openai_compatible_chat_and_responses_streaming_tools_usage_errors_timeout_cancel() {
    let db = kbots_db::connect_and_migrate(&DbConfig::in_memory())
        .await
        .unwrap();
    let cipher = Arc::new(SecretCipher::from_bytes([9u8; 32]));
    let oauth = Arc::new(OAuthManager::new());
    let ws = repos::create_workspace(&db, "OAI WS", "oai-ws")
        .await
        .unwrap();

    // 1. Test Chat mode (keyless + encrypted custom header + multi-turn MCP + aggregated TokenUsage + SandboxOnly)
    let st = MockOpenAiState::default();
    let base_url = spawn_mock_openai(st.clone());

    let mut custom_headers = BTreeMap::new();
    custom_headers.insert("x-gateway-secret".to_string(), "gw-999".to_string());
    let compat_cfg = OpenAiCompatibleConfig {
        base_url: base_url.clone(),
        api_mode: OpenAiApiMode::Chat,
        default_model: Some("mock-gpt-chat".to_string()),
    };
    let compat_secrets_keyless = OpenAiCompatibleSecrets {
        api_key: None,
        custom_headers: custom_headers.clone(),
    };

    let probe = probe_openai_compatible(&compat_cfg, &compat_secrets_keyless, None)
        .await
        .unwrap();
    assert!(probe.ok);
    assert_eq!(probe.models, vec!["mock-gpt-chat".to_string()]);

    let blob_keyless = encrypt_typed_secrets(&cipher, &compat_secrets_keyless).unwrap();
    let prov = repos::create_llm_provider(
        &db,
        CreateLlmProviderParams {
            workspace_id: &ws.id,
            kind: "openai_compatible",
            name: "Local Gateway",
            config_json: &serde_json::to_string(&compat_cfg).unwrap(),
            encrypted_secrets_blob: Some(&blob_keyless),
            is_default: true,
            enabled: true,
        },
    )
    .await
    .unwrap();

    let py_echo = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    req_id = req.get("id")
    m = req.get("method", "")
    if m == "initialize":
        resp = {"jsonrpc":"2.0","id":req_id,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"py_stdio","version":"1.0"}}}
    elif m == "tools/list":
        resp = {"jsonrpc":"2.0","id":req_id,"result":{"tools":[{"name":"echo","description":"Echo text","inputSchema":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}}]}}
    elif m == "tools/call":
        txt = (req["params"].get("arguments") or {}).get("text","")
        resp = {"jsonrpc":"2.0","id":req_id,"result":{"content":[{"type":"text","text":txt}]}}
    else:
        if req_id is None: continue
        resp = {"jsonrpc":"2.0","id":req_id,"result":{}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

    let harness = RigAgentHarness::new(
        db.clone(),
        Arc::clone(&cipher),
        Arc::clone(&oauth),
        &ws.id,
        RigBotHarnessConfig::default(),
    );

    let mut req = make_turn_request(
        &ws.id,
        "bot1",
        "thr1",
        "Run echo tool",
        json!({ "temperature": 0.2, "max_tokens": 512 }),
        vec![McpServerConfig::Stdio {
            name: "py_stdio".to_string(),
            command: "python3".to_string(),
            args: vec!["-u".to_string(), "-c".to_string(), py_echo.to_string()],
            env: BTreeMap::new(),
        }],
        Duration::from_secs(10),
    );
    req.recent_history = vec![
        ConversationHistoryItem {
            role: "user".to_string(),
            content: "Previous user question".to_string(),
        },
        ConversationHistoryItem {
            role: "assistant".to_string(),
            content: "Previous assistant answer".to_string(),
        },
    ];

    let (tx, mut rx) = mpsc::channel(64);
    let res = harness
        .run_turn(req, tx, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(res.full_text, "Done: roundtrip-ok");
    assert_eq!(res.thinking_content.as_deref(), Some("Thinking via tool "));
    let usage = res.usage.unwrap();
    assert_eq!(usage.input_tokens, Some(100));
    assert_eq!(usage.output_tokens, Some(40));

    let mut saw_thinking = false;
    let mut saw_tool_start = false;
    let mut saw_tool_result = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            AgentStreamEvent::ThinkingDelta { .. } => saw_thinking = true,
            AgentStreamEvent::ToolCallStart {
                server_name,
                tool_name,
                ..
            } => {
                assert_eq!(server_name, "py_stdio");
                assert_eq!(tool_name, "echo");
                saw_tool_start = true;
            }
            AgentStreamEvent::ToolCallResult {
                is_error,
                output_preview,
                ..
            } => {
                assert!(!is_error);
                assert!(output_preview.contains("roundtrip-ok"));
                saw_tool_result = true;
            }
            _ => {}
        }
    }
    assert!(saw_thinking && saw_tool_start && saw_tool_result);

    // Verify wire request invariants: keyless (no Authorization), custom header sent, SandboxOnly (only 1 MCP tool)
    {
        let captured = st.chat_requests.lock().unwrap();
        assert_eq!(captured.len(), 2);
        let (ref hdrs0, ref body0) = captured[0];
        assert!(hdrs0.get("authorization").is_none());
        assert_eq!(
            hdrs0.get("x-gateway-secret").and_then(|v| v.to_str().ok()),
            Some("gw-999")
        );
        let tools_arr = body0["tools"].as_array().unwrap();
        assert_eq!(tools_arr.len(), 1);
        assert_eq!(tools_arr[0]["function"]["name"], "py_stdio__echo");
        let msg_contents: Vec<&str> = body0["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["content"].as_str())
            .collect();
        assert!(msg_contents.contains(&"Previous user question"));
        assert!(msg_contents.contains(&"Previous assistant answer"));
        assert!(msg_contents.contains(&"Run echo tool"));
    }

    // 2. Test Responses mode with Bearer token override on bot config
    let secrets_with_key = OpenAiCompatibleSecrets {
        api_key: Some("sk-compat-test-999".to_string()),
        custom_headers,
    };
    let blob_key = encrypt_typed_secrets(&cipher, &secrets_with_key).unwrap();
    repos::update_llm_provider_secrets(&db, &ws.id, &prov.id, None, Some(&blob_key))
        .await
        .unwrap();

    let (tx_r, _rx_r) = mpsc::channel(32);
    let res_r = harness
        .run_turn(
            make_turn_request(
                &ws.id,
                "bot1",
                "thr2",
                "Say hi via Responses",
                json!({ "api_mode": "responses", "reasoning_effort": "low" }),
                vec![],
                Duration::from_secs(10),
            ),
            tx_r,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(res_r.full_text, "Responses reply");
    assert_eq!(
        res_r.thinking_content.as_deref(),
        Some("Responses thinking")
    );
    assert_eq!(res_r.usage.as_ref().and_then(|u| u.input_tokens), Some(22));
    assert_eq!(res_r.usage.as_ref().and_then(|u| u.output_tokens), Some(9));
    {
        let resp_reqs = st.responses_requests.lock().unwrap();
        assert_eq!(resp_reqs.len(), 1);
        assert_eq!(
            resp_reqs[0]
                .0
                .get("authorization")
                .and_then(|v| v.to_str().ok()),
            Some("Bearer sk-compat-test-999")
        );
    }

    // 3. Test 401 probe rejection
    let bad_auth_url = spawn_mock_openai(MockOpenAiState {
        reject_auth: true,
        ..Default::default()
    });
    let bad_probe = probe_openai_compatible(
        &OpenAiCompatibleConfig {
            base_url: bad_auth_url,
            api_mode: OpenAiApiMode::Chat,
            default_model: Some("m".into()),
        },
        &OpenAiCompatibleSecrets::default(),
        None,
    )
    .await
    .unwrap();
    assert!(!bad_probe.ok);

    // 4. Test 500 error, Timeout, and CancellationToken
    let err_url = spawn_mock_openai(MockOpenAiState {
        fail_with_500: true,
        ..Default::default()
    });
    repos::update_llm_provider_secrets(
        &db,
        &ws.id,
        &prov.id,
        Some(
            &serde_json::to_string(&OpenAiCompatibleConfig {
                base_url: err_url,
                api_mode: OpenAiApiMode::Chat,
                default_model: Some("m".into()),
            })
            .unwrap(),
        ),
        Some(&blob_key),
    )
    .await
    .unwrap();
    let (tx_e, _rx_e) = mpsc::channel(16);
    let err_turn = harness
        .run_turn(
            make_turn_request(
                &ws.id,
                "b",
                "t",
                "hi",
                json!({}),
                vec![],
                Duration::from_secs(5),
            ),
            tx_e,
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(err_turn, Err(CoreError::Harness(_))));

    let slow_url = spawn_mock_openai(MockOpenAiState {
        slow_delay_ms: 2500,
        ..Default::default()
    });
    repos::update_llm_provider_secrets(
        &db,
        &ws.id,
        &prov.id,
        Some(
            &serde_json::to_string(&OpenAiCompatibleConfig {
                base_url: slow_url,
                api_mode: OpenAiApiMode::Chat,
                default_model: Some("m".into()),
            })
            .unwrap(),
        ),
        Some(&blob_key),
    )
    .await
    .unwrap();

    let (tx_t, _rx_t) = mpsc::channel(16);
    let to_turn = harness
        .run_turn(
            make_turn_request(
                &ws.id,
                "b",
                "t",
                "hi",
                json!({}),
                vec![],
                Duration::from_millis(80),
            ),
            tx_t,
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(to_turn, Err(CoreError::Timeout(_))));

    let cancel = CancellationToken::new();
    let cancel_trig = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        cancel_trig.cancel();
    });
    let (tx_c, _rx_c) = mpsc::channel(16);
    let cancel_turn = harness
        .run_turn(
            make_turn_request(
                &ws.id,
                "b",
                "t",
                "hi",
                json!({}),
                vec![],
                Duration::from_secs(5),
            ),
            tx_c,
            cancel,
        )
        .await;
    assert!(matches!(cancel_turn, Err(CoreError::Cancelled(_))));
}

#[derive(Clone, Default)]
struct MockOAuthServerState {
    poll_count: Arc<AtomicUsize>,
    refresh_count: Arc<AtomicUsize>,
    revoke_calls: Arc<StdMutex<Vec<String>>>,
    fail_refresh_invalid_grant: Arc<AtomicUsize>,
    codex_requests: Arc<StdMutex<Vec<(HeaderMap, Value)>>>,
}

#[tokio::test]
async fn openai_oauth_device_flow_single_flight_refresh_revoke_and_codex_wire() {
    let st = MockOAuthServerState::default();
    let future_exp = chrono::Utc::now().timestamp() + 3600;
    let initial_access = unsigned_jwt(json!({
        "exp": future_exp,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct_123",
            "chatgpt_plan_type": "pro"
        }
    }));
    let initial_id = unsigned_jwt(json!({
        "email": "coder@example.com",
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct_123",
            "chatgpt_plan_type": "pro"
        }
    }));
    let refreshed_access = unsigned_jwt(json!({
        "exp": future_exp + 7200,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct_123",
            "chatgpt_plan_type": "pro"
        }
    }));

    let st_auth = st.clone();
    let init_acc = initial_access.clone();
    let init_id = initial_id.clone();
    let ref_acc = refreshed_access.clone();
    let auth_app = Router::new()
        .route(
            "/api/accounts/deviceauth/usercode",
            post(|| async {
                Json(json!({
                    "device_auth_id": "dev_auth_1",
                    "user_code": "ABCD-1234",
                    "interval": "1"
                }))
            }),
        )
        .route(
            "/api/accounts/deviceauth/token",
            post(|State(st): State<MockOAuthServerState>| async move {
                let n = st.poll_count.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return (StatusCode::FORBIDDEN, Json(json!({ "error": "authorization_pending" }))).into_response();
                }
                if n == 1 {
                    return (StatusCode::NOT_FOUND, Json(json!({ "error": "pending" }))).into_response();
                }
                Json(json!({
                    "authorization_code": "auth_code_xyz",
                    "code_verifier": "verifier_xyz"
                }))
                .into_response()
            }),
        )
        .route(
            "/oauth/token",
            post(move |State(st): State<MockOAuthServerState>, body: Bytes| {
                let init_acc = init_acc.clone();
                let init_id = init_id.clone();
                let ref_acc = ref_acc.clone();
                async move {
                    let body_str = String::from_utf8_lossy(&body).to_string();
                    if body_str.contains("grant_type=refresh_token") {
                        st.refresh_count.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        if st.fail_refresh_invalid_grant.load(Ordering::SeqCst) > 0 {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(json!({ "error": "invalid_grant", "error_description": "refresh token revoked" })),
                            )
                                .into_response();
                        }
                        return Json(json!({
                            "access_token": ref_acc,
                            "refresh_token": "rt_rotated_2",
                            "id_token": init_id
                        }))
                        .into_response();
                    }
                    Json(json!({
                        "access_token": init_acc,
                        "refresh_token": "rt_initial_1",
                        "id_token": init_id
                    }))
                    .into_response()
                }
            }),
        )
        .route(
            "/api/accounts/oauth/revoke",
            post(|State(st): State<MockOAuthServerState>, body: Bytes| async move {
                st.revoke_calls
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&body).to_string());
                StatusCode::OK
            }),
        )
        .with_state(st_auth);

    let st_codex = st.clone();
    let codex_app = Router::new()
        .route(
            "/models",
            get(|| async {
                Json(json!({
                    "models": [{ "slug": "gpt-5.4" }, { "slug": "gpt-5-codex" }]
                }))
            }),
        )
        .route(
            "/responses",
            post(|State(st): State<MockOAuthServerState>, headers: HeaderMap, Json(body): Json<Value>| async move {
                st.codex_requests.lock().unwrap().push((headers, body));
                let chunks = vec![
                    format!(
                        "event: response.output_text.delta\ndata: {}\n\n",
                        json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"Codex ok"})
                    ),
                    format!(
                        "event: response.completed\ndata: {}\n\n",
                        json!({"type":"response.completed","response":{"id":"cresp_1","status":"completed","output":[{"id":"msg_1","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Codex ok"}]}],"usage":{"input_tokens":50,"output_tokens":10,"total_tokens":60}}})
                    ),
                ];
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(axum::body::Body::from(sse_bytes(&chunks)))
                    .unwrap()
            }),
        )
        .with_state(st_codex);

    let auth_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let auth_url = format!("http://{}", auth_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(auth_listener, auth_app).await;
    });

    let codex_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let codex_url = format!("http://{}", codex_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(codex_listener, codex_app).await;
    });

    let db = kbots_db::connect_and_migrate(&DbConfig::in_memory())
        .await
        .unwrap();
    let cipher = Arc::new(SecretCipher::from_bytes([11u8; 32]));
    let ws = repos::create_workspace(&db, "OAuth WS", "oauth-ws")
        .await
        .unwrap();
    let oauth = Arc::new(OAuthManager::with_test_endpoints(
        auth_url.clone(),
        Some(codex_url.clone()),
    ));

    // 1. Device Code start + 403/404 pending -> authorized
    let start = oauth.start_device_auth().await.unwrap();
    assert_eq!(start.user_code, "ABCD-1234");
    assert!(matches!(
        oauth
            .poll_device_auth(&start.device_auth_id, &start.user_code)
            .await
            .unwrap(),
        DeviceAuthPollOutcome::Pending
    ));
    assert!(matches!(
        oauth
            .poll_device_auth(&start.device_auth_id, &start.user_code)
            .await
            .unwrap(),
        DeviceAuthPollOutcome::Pending
    ));
    let secrets = match oauth
        .poll_device_auth(&start.device_auth_id, &start.user_code)
        .await
        .unwrap()
    {
        DeviceAuthPollOutcome::Authorized(s) => s,
        DeviceAuthPollOutcome::Pending => panic!("expected authorized"),
    };
    assert_eq!(secrets.account_id.as_deref(), Some("acct_123"));
    assert_eq!(secrets.email.as_deref(), Some("coder@example.com"));

    // Encrypt & persist in llm_providers; assert no plaintext token in raw DB blob
    let blob = encrypt_typed_secrets(&cipher, &secrets).unwrap();
    assert!(
        !blob
            .windows(initial_access.len())
            .any(|w| w == initial_access.as_bytes())
    );
    let cfg = OpenAiOAuthConfig {
        default_model: Some("gpt-5.4".to_string()),
        account_id: secrets.account_id.clone(),
        email: secrets.email.clone(),
        plan_type: secrets.plan_type.clone(),
    };
    let prov = repos::create_llm_provider(
        &db,
        CreateLlmProviderParams {
            workspace_id: &ws.id,
            kind: "openai_oauth",
            name: "ChatGPT OAuth",
            config_json: &serde_json::to_string(&cfg).unwrap(),
            encrypted_secrets_blob: Some(&blob),
            is_default: true,
            enabled: true,
        },
    )
    .await
    .unwrap();

    // 2. Overwrite access_token as expired to test concurrent single-flight refresh
    let expired_secrets = OpenAiOAuthSecrets {
        expires_at: Some(1_000_000),
        ..secrets.clone()
    };
    let expired_blob = encrypt_typed_secrets(&cipher, &expired_secrets).unwrap();
    repos::update_llm_provider_secrets(&db, &ws.id, &prov.id, None, Some(&expired_blob))
        .await
        .unwrap();
    oauth.forget_provider(&ws.id, &prov.id);

    let rewrite_http = DynHttpClient::new(kbots_harness::UrlRewriteHttpClient::new(vec![
        ("https://auth.openai.com".to_string(), auth_url.clone()),
        (
            "https://chatgpt.com/backend-api/codex".to_string(),
            codex_url.clone(),
        ),
    ]));
    let shared_auth = oauth.authenticator_for(&db, &cipher, &ws.id, &prov.id);
    let (r1, r2, r3, r4, r5) = tokio::join!(
        shared_auth.auth_context(&rewrite_http),
        shared_auth.auth_context(&rewrite_http),
        shared_auth.auth_context(&rewrite_http),
        shared_auth.auth_context(&rewrite_http),
        shared_auth.auth_context(&rewrite_http),
    );
    assert!(r1.is_ok() && r2.is_ok() && r3.is_ok() && r4.is_ok() && r5.is_ok());
    assert_eq!(
        st.refresh_count.load(Ordering::SeqCst),
        1,
        "concurrent callers must trigger exactly one single-flight refresh"
    );

    // 3. Execute live Codex Responses turn via RigAgentHarness + probe
    let registry = HarnessRegistry::new(None, db.clone(), Arc::clone(&cipher), Arc::clone(&oauth));
    let avail = registry.probe_all(&ws.id).await;
    assert_eq!(avail.len(), 1);
    assert!(avail[0].available);

    let probe = oauth
        .probe_oauth_provider(&db, &cipher, &ws.id, &prov.id)
        .await
        .unwrap();
    assert!(probe.ok);
    assert!(probe.models.contains(&"gpt-5.4".to_string()));

    let harness = RigAgentHarness::new(
        db.clone(),
        Arc::clone(&cipher),
        Arc::clone(&oauth),
        &ws.id,
        RigBotHarnessConfig::default(),
    );
    let (tx, _rx) = mpsc::channel(32);
    let codex_turn = harness
        .run_turn(
            make_turn_request(
                &ws.id,
                "bot_oauth",
                "thr_oauth",
                "Test Codex turn",
                // Verify sampling controls are omitted for OpenAiOAuth even if present in JSON
                json!({ "temperature": 0.9, "max_tokens": 256 }),
                vec![],
                Duration::from_secs(10),
            ),
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(codex_turn.full_text, "Codex ok");

    {
        let codex_reqs = st.codex_requests.lock().unwrap();
        assert_eq!(codex_reqs.len(), 1);
        let (ref hdrs, ref body) = codex_reqs[0];
        assert_eq!(
            hdrs.get("chatgpt-account-id").and_then(|v| v.to_str().ok()),
            Some("acct_123")
        );
        assert!(body.get("temperature").is_none());
        assert!(body.get("max_output_tokens").is_none());
    }

    // 4. invalid_grant on expired token surfaces actionable re-authentication diagnostic
    st.fail_refresh_invalid_grant.store(1, Ordering::SeqCst);
    repos::update_llm_provider_secrets(&db, &ws.id, &prov.id, None, Some(&expired_blob))
        .await
        .unwrap();
    oauth.forget_provider(&ws.id, &prov.id);
    let (tx_fail, _rx_fail) = mpsc::channel(16);
    let fail_res = harness
        .run_turn(
            make_turn_request(
                &ws.id,
                "bot",
                "thr",
                "hi",
                json!({}),
                vec![],
                Duration::from_secs(5),
            ),
            tx_fail,
            CancellationToken::new(),
        )
        .await;
    let err_msg = fail_res.unwrap_err().to_string();
    assert!(
        err_msg.contains("System Settings -> LLM Providers")
            || err_msg.contains("Reconnect ChatGPT"),
        "expected actionable OAuth error message, got: {err_msg}"
    );

    // 5. Revoke & disconnect clears SQLite encrypted tokens
    let warnings = oauth
        .revoke_and_disconnect(&db, &cipher, &ws.id, &prov.id)
        .await
        .unwrap();
    assert!(warnings.is_empty());
    assert_eq!(st.revoke_calls.lock().unwrap().len(), 2);
    let cleared = repos::get_llm_provider(&db, &ws.id, &prov.id)
        .await
        .unwrap();
    assert!(cleared.encrypted_secrets_blob.is_none());

    let probe_after = oauth
        .probe_oauth_provider(&db, &cipher, &ws.id, &prov.id)
        .await
        .unwrap();
    assert!(!probe_after.ok);
}

#[tokio::test]
async fn rig_harness_emits_text_deltas_incrementally_before_stream_ends() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async move {
            let chunks: Vec<Bytes> = vec![
                Bytes::from(format!(
                    "data: {}\n\n",
                    json!({
                        "id": "chatcmpl_inc",
                        "object": "chat.completion.chunk",
                        "created": 1,
                        "model": "mock-stream",
                        "choices": [{"index": 0, "delta": {"content": "Hello "}, "finish_reason": null}]
                    })
                )),
                Bytes::from(format!(
                    "data: {}\n\n",
                    json!({
                        "id": "chatcmpl_inc",
                        "object": "chat.completion.chunk",
                        "created": 1,
                        "model": "mock-stream",
                        "choices": [{"index": 0, "delta": {"content": "world "}, "finish_reason": null}]
                    })
                )),
                Bytes::from(format!(
                    "data: {}\n\n",
                    json!({
                        "id": "chatcmpl_inc",
                        "object": "chat.completion.chunk",
                        "created": 1,
                        "model": "mock-stream",
                        "choices": [{"index": 0, "delta": {"content": "incrementally!"}, "finish_reason": null}]
                    })
                )),
                Bytes::from(format!(
                    "data: {}\n\ndata: [DONE]\n\n",
                    json!({
                        "id": "chatcmpl_inc",
                        "object": "chat.completion.chunk",
                        "created": 1,
                        "model": "mock-stream",
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
                    })
                )),
            ];
            let body_stream = futures::stream::unfold(
                (chunks.into_iter(), false),
                |(mut iter, delay)| async move {
                    if delay {
                        tokio::time::sleep(Duration::from_millis(90)).await;
                    }
                    let next = iter.next()?;
                    Some((Ok::<Bytes, std::io::Error>(next), (iter, true)))
                },
            );
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from_stream(body_stream))
                .unwrap()
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let db = kbots_db::connect_and_migrate(&DbConfig::in_memory())
        .await
        .unwrap();
    let cipher = Arc::new(SecretCipher::from_bytes([11u8; 32]));
    let oauth = Arc::new(OAuthManager::new());
    let ws = repos::create_workspace(&db, "Stream WS", "stream-ws")
        .await
        .unwrap();

    let cfg = OpenAiCompatibleConfig {
        base_url: format!("http://{addr}/v1"),
        api_mode: OpenAiApiMode::Chat,
        default_model: Some("mock-stream".to_string()),
    };
    let secrets = OpenAiCompatibleSecrets::default();
    let blob = encrypt_typed_secrets(&cipher, &secrets).unwrap();
    repos::create_llm_provider(
        &db,
        CreateLlmProviderParams {
            workspace_id: &ws.id,
            kind: "openai_compatible",
            name: "Chunked Mock",
            config_json: &serde_json::to_string(&cfg).unwrap(),
            encrypted_secrets_blob: Some(&blob),
            is_default: true,
            enabled: true,
        },
    )
    .await
    .unwrap();

    let harness = RigAgentHarness::new(
        db.clone(),
        Arc::clone(&cipher),
        Arc::clone(&oauth),
        &ws.id,
        RigBotHarnessConfig::default(),
    );

    let (tx, mut rx) = mpsc::channel(32);
    let req = make_turn_request(
        &ws.id,
        "bot1",
        "thr1",
        "Stream me tokens",
        json!({}),
        vec![],
        Duration::from_secs(10),
    );

    let turn_handle = tokio::spawn(async move {
        harness
            .run_turn(req, tx, CancellationToken::new())
            .await
            .unwrap()
    });

    let mut deltas: Vec<(String, tokio::time::Instant)> = Vec::new();
    let mut completed_at: Option<tokio::time::Instant> = None;
    while let Some(ev) = rx.recv().await {
        match ev {
            AgentStreamEvent::TextDelta { text } => {
                deltas.push((text, tokio::time::Instant::now()));
            }
            AgentStreamEvent::Completed { .. } => {
                completed_at = Some(tokio::time::Instant::now());
            }
            _ => {}
        }
    }

    let res = turn_handle.await.unwrap();
    assert_eq!(res.full_text, "Hello world incrementally!");
    assert_eq!(
        deltas.len(),
        3,
        "expected 3 separate TextDelta events, got: {deltas:?}"
    );
    let spread = completed_at
        .expect("expected Completed event")
        .saturating_duration_since(deltas[0].1);
    assert!(
        spread >= Duration::from_millis(120),
        "expected first TextDelta well before turn completion, spread was {spread:?}"
    );
}
