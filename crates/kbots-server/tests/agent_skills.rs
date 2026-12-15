use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use kbots_core::SecretCipher;
use kbots_emulators::StreamableHttpMcpClient;
use kbots_routines::mint_internal_mcp_token;
use kbots_server::{AppState, build_router};
use serde_json::{Value, json};

async fn spawn_test_server_with_data_dir() -> (String, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(
        dir.path().join("skills_test.db"),
    ))
    .await
    .unwrap();
    let state = Arc::new(AppState::new_with_data_dir(
        db,
        SecretCipher::generate(),
        true,
        true,
        None,
        dir.path().to_path_buf(),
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
async fn platform_skills_crud_bot_copy_auto_sync_and_sandbox_mirror() {
    let (base, _state, dir) = spawn_test_server_with_data_dir().await;
    let http = reqwest::Client::new();

    // 1. Create two bots: one with Computer (emulator_cua), one without (none)
    let bot_cua: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({ "name": "Cua Bot", "sandbox_provider": "emulator_cua" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_cua_id = bot_cua["id"].as_str().unwrap().to_string();
    let ws_id = bot_cua["workspace_id"].as_str().unwrap().to_string();

    let bot_plain: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({ "name": "Plain Bot", "sandbox_provider": "none" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_plain_id = bot_plain["id"].as_str().unwrap().to_string();

    // 2. Reject invalid skill name and path traversal
    let bad_name = http
        .post(format!("{base}/api/skills"))
        .json(&json!({
            "name": "Bad_Name",
            "description": "Invalid name"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_name.status(), StatusCode::BAD_REQUEST);

    let bad_file = http
        .post(format!("{base}/api/skills"))
        .json(&json!({
            "name": "valid-name",
            "description": "Has bad file path",
            "files": [{ "path": "../escape.txt", "content": "nope" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_file.status(), StatusCode::BAD_REQUEST);

    // 3. Create platform skill with extra files (scripts/ & references/)
    let created: Value = http
        .post(format!("{base}/api/skills"))
        .json(&json!({
            "name": "pdf-processing",
            "description": "Extract text and tables from PDFs.",
            "license": "Apache-2.0",
            "compatibility": "Requires python3",
            "metadata": { "author": "kbots-team", "version": "1.0" },
            "body": "# PDF Processing\n\nRun scripts/extract.py to extract text.",
            "files": [
                { "path": "scripts/extract.py", "content": "print('extract v1')\n" },
                { "path": "references/guide.md", "content": "# Guide\nUse pdfplumber.\n" }
            ]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let skill_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["name"], "pdf-processing");
    assert_eq!(created["files"].as_array().unwrap().len(), 2);

    // Skill exists on platform, NOT copied into bots yet
    let platform_dir = dir
        .path()
        .join("workspaces")
        .join(&ws_id)
        .join("skills")
        .join("pdf-processing");
    assert!(platform_dir.join("SKILL.md").is_file());
    assert!(platform_dir.join("scripts/extract.py").is_file());

    let bot_cua_skills_dir = dir
        .path()
        .join("workspaces")
        .join(&ws_id)
        .join("bots")
        .join(&bot_cua_id)
        .join("skills");
    assert!(!bot_cua_skills_dir.join("pdf-processing").exists());

    // 4. Attach skill to both bots (bulk PUT for bot_cua, single toggle PUT for bot_plain)
    let set_resp = http
        .put(format!("{base}/api/bots/{bot_cua_id}/skills"))
        .json(&json!({ "skill_ids": [&skill_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(set_resp.status(), StatusCode::OK);
    assert!(bot_cua_skills_dir.join("pdf-processing/SKILL.md").is_file());
    assert!(
        bot_cua_skills_dir
            .join("pdf-processing/scripts/extract.py")
            .is_file()
    );

    let attach_plain = http
        .put(format!("{base}/api/bots/{bot_plain_id}/skills/{skill_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(attach_plain.status(), StatusCode::OK);
    let bot_plain_skills_dir = dir
        .path()
        .join("workspaces")
        .join(&ws_id)
        .join("bots")
        .join(&bot_plain_id)
        .join("skills");
    assert!(
        bot_plain_skills_dir
            .join("pdf-processing/SKILL.md")
            .is_file()
    );

    // 5. Start Cua bot sandbox -> skills are mirrored to /home/cua/workspace/.agents/skills/
    let start_sb = http
        .post(format!("{base}/api/bots/{bot_cua_id}/sandbox/start"))
        .send()
        .await
        .unwrap();
    assert_eq!(start_sb.status(), StatusCode::OK);

    let mirrored_script = http
        .get(format!(
            "{base}/api/bots/{bot_cua_id}/sandbox/files/content?path=.agents/skills/pdf-processing/scripts/extract.py"
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(mirrored_script, "print('extract v1')\n");

    // 6. Update an extra file on platform -> auto-syncs to both bot workspaces AND running sandbox!
    let upsert_file = http
        .put(format!("{base}/api/skills/{skill_id}/files"))
        .json(&json!({
            "path": "scripts/extract.py",
            "content": "print('extract v2')\n"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(upsert_file.status(), StatusCode::OK);

    assert_eq!(
        std::fs::read_to_string(bot_plain_skills_dir.join("pdf-processing/scripts/extract.py"))
            .unwrap(),
        "print('extract v2')\n"
    );
    let mirrored_v2 = http
        .get(format!(
            "{base}/api/bots/{bot_cua_id}/sandbox/files/content?path=.agents/skills/pdf-processing/scripts/extract.py"
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(mirrored_v2, "print('extract v2')\n");

    // 7. Rename skill on platform -> old copy removed, new copy created on both bots & sandbox
    let rename_resp = http
        .patch(format!("{base}/api/skills/{skill_id}"))
        .json(&json!({
            "name": "pdf-tools",
            "description": "Updated PDF tools description."
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(rename_resp.status(), StatusCode::OK);

    assert!(!bot_cua_skills_dir.join("pdf-processing").exists());
    assert!(bot_cua_skills_dir.join("pdf-tools/SKILL.md").is_file());
    assert!(!bot_plain_skills_dir.join("pdf-processing").exists());
    assert!(bot_plain_skills_dir.join("pdf-tools/SKILL.md").is_file());

    let mirrored_renamed = http
        .get(format!(
            "{base}/api/bots/{bot_cua_id}/sandbox/files/content?path=.agents/skills/pdf-tools/SKILL.md"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(mirrored_renamed.status(), StatusCode::OK);

    // 8. Delete skill on platform -> removed from both bots and running sandbox
    let del_resp = http
        .delete(format!("{base}/api/skills/{skill_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::NO_CONTENT);
    assert!(!bot_cua_skills_dir.join("pdf-tools").exists());
    assert!(!bot_plain_skills_dir.join("pdf-tools").exists());
    let mirrored_deleted = http
        .get(format!(
            "{base}/api/bots/{bot_cua_id}/sandbox/files/content?path=.agents/skills/pdf-tools/SKILL.md"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(mirrored_deleted.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn internal_mcp_skills_tools_and_explicit_slash_thread_persistence() {
    let (base, state, _dir) = spawn_test_server_with_data_dir().await;
    let http = reqwest::Client::new();

    // Capture LLM requests via a mock OpenAI-compatible server so we can inspect system prompts!
    #[derive(Clone, Default)]
    struct MockLlmState {
        requests: Arc<Mutex<Vec<Value>>>,
    }
    async fn mock_chat_completions(
        State(st): State<MockLlmState>,
        Json(body): Json<Value>,
    ) -> Response {
        st.requests.lock().unwrap().push(body);
        let chunks = [
            format!(
                "data: {}\n\n",
                json!({
                    "id": "chatcmpl-test",
                    "object": "chat.completion.chunk",
                    "created": 1_700_000_000,
                    "model": "mock-model",
                    "choices": [{
                        "index": 0,
                        "delta": { "role": "assistant", "content": "Done." },
                        "finish_reason": null
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "id": "chatcmpl-test",
                    "object": "chat.completion.chunk",
                    "created": 1_700_000_000,
                    "model": "mock-model",
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                })
            ),
            "data: [DONE]\n\n".to_string(),
        ];
        Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream")
            .body(Body::from(chunks.concat()))
            .unwrap()
    }

    let mock_state = MockLlmState::default();
    let mock_app = Router::new()
        .route("/v1/chat/completions", post(mock_chat_completions))
        .with_state(mock_state.clone());
    let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_app).await;
    });

    // Register mock LLM provider
    let provider: Value = http
        .post(format!("{base}/api/providers"))
        .json(&json!({
            "kind": "openai_compatible",
            "name": "Mock OpenAI",
            "base_url": format!("http://{mock_addr}/v1"),
            "api_mode": "chat",
            "default_model": "mock-model",
            "api_key": "sk-test",
            "is_default": true,
            "enabled": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let provider_id = provider["id"].as_str().unwrap().to_string();

    // Create a Rig bot with no Computer
    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Skills Rig Bot",
            "system_prompt": "You are a helpful bot.",
            "harness_type": "rig",
            "harness_model": "mock-model",
            "harness_config": { "provider_id": provider_id },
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

    let thread: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "Skills Chat" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = thread["id"].as_str().unwrap().to_string();

    // 1. With NO skills attached: MCP tools/list MUST omit activate_skill and read_skill_resource
    let tok = mint_internal_mcp_token(
        &state.cipher,
        &ws_id,
        &bot_id,
        &thread_id,
        Duration::from_secs(60),
    )
    .unwrap();
    let mut headers = BTreeMap::new();
    headers.insert("Authorization".to_string(), format!("Bearer {tok}"));
    let mut mcp = StreamableHttpMcpClient::new(format!("{base}/mcp/internal"), headers).unwrap();
    mcp.initialize().await.unwrap();
    let tools_before = mcp.list_tools().await.unwrap();
    let names_before: Vec<&str> = tools_before
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(!names_before.contains(&"activate_skill"));
    assert!(!names_before.contains(&"read_skill_resource"));

    // 2. Create and attach a skill with a reference file
    let skill: Value = http
        .post(format!("{base}/api/skills"))
        .json(&json!({
            "name": "code-review",
            "description": "Perform structured code reviews. Use when reviewing PRs or diffs.",
            "body": "# Code Review Checklist\n1. Check correctness.\n2. Check tests.",
            "files": [
                { "path": "references/checklist.md", "content": "Always verify edge cases." }
            ]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let skill_id = skill["id"].as_str().unwrap().to_string();

    let attach_resp = http
        .put(format!("{base}/api/bots/{bot_id}/skills/{skill_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(attach_resp.status(), StatusCode::OK);

    // 3. Now tools/list MUST include activate_skill & read_skill_resource with enum constraint
    let tools_after = mcp.list_tools().await.unwrap();
    let activate_tool = tools_after
        .iter()
        .find(|t| t["name"] == "activate_skill")
        .expect("activate_skill should be registered");
    assert_eq!(
        activate_tool["inputSchema"]["properties"]["name"]["enum"],
        json!(["code-review"])
    );

    // 4. Call activate_skill -> full <skill_content> + <skill_resources>; second call deduplicates
    let first_act = mcp
        .call_tool("activate_skill", json!({ "name": "code-review" }))
        .await
        .unwrap();
    let first_text = first_act["content"][0]["text"].as_str().unwrap();
    assert!(first_text.contains("<skill_content name=\"code-review\">"));
    assert!(first_text.contains("# Code Review Checklist"));
    assert!(first_text.contains("<file>references/checklist.md</file>"));

    let second_act = mcp
        .call_tool("activate_skill", json!({ "name": "code-review" }))
        .await
        .unwrap();
    let second_text = second_act["content"][0]["text"].as_str().unwrap();
    assert!(second_text.contains("already active"));
    assert!(!second_text.contains("# Code Review Checklist"));

    // 5. Call read_skill_resource
    let res_out = mcp
        .call_tool(
            "read_skill_resource",
            json!({ "skill_name": "code-review", "path": "references/checklist.md" }),
        )
        .await
        .unwrap();
    assert_eq!(
        res_out["content"][0]["text"].as_str().unwrap(),
        "Always verify edge cases."
    );

    // 6. Explicit /skill-name activation on a brand-new thread + persistence across Turn 2
    let thread2: Value = http
        .post(format!("{base}/api/bots/{bot_id}/threads"))
        .json(&json!({ "title": "Slash Thread" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread2_id = thread2["id"].as_str().unwrap().to_string();

    let send1: Value = http
        .post(format!("{base}/api/threads/{thread2_id}/messages"))
        .json(&json!({ "content": "Please run /code-review on this function" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let msg1_id = send1["assistant_message"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Poll until assistant message completes
    for _ in 0..50 {
        let msgs: Vec<Value> = http
            .get(format!("{base}/api/threads/{thread2_id}/messages"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if msgs
            .iter()
            .any(|m| m["id"] == msg1_id && m["status"] == "completed")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Verify thread active skills endpoint reports code-review
    let active_skills: Vec<Value> = http
        .get(format!("{base}/api/threads/{thread2_id}/skills"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(active_skills.len(), 1);
    assert_eq!(active_skills[0]["skill_name"], "code-review");

    // Send Turn 2 WITHOUT /code-review -> system prompt must still include <skill_content> (Step 5)
    let send2: Value = http
        .post(format!("{base}/api/threads/{thread2_id}/messages"))
        .json(&json!({ "content": "Now check error handling too" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let msg2_id = send2["assistant_message"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    for _ in 0..50 {
        let msgs: Vec<Value> = http
            .get(format!("{base}/api/threads/{thread2_id}/messages"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if msgs
            .iter()
            .any(|m| m["id"] == msg2_id && m["status"] == "completed")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let extract_sys = |r: &Value| -> String {
        r["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| matches!(m["role"].as_str(), Some("system" | "developer")))
            .filter_map(|m| {
                if let Some(s) = m["content"].as_str() {
                    Some(s.to_string())
                } else if let Some(arr) = m["content"].as_array() {
                    Some(
                        arr.iter()
                            .filter_map(|p| p["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n"),
                    )
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let reqs = mock_state.requests.lock().unwrap();
    let bot_turn_reqs: Vec<String> = reqs
        .iter()
        .map(extract_sys)
        .filter(|sys| sys.contains("You are a helpful bot."))
        .collect();
    assert_eq!(
        bot_turn_reqs.len(),
        2,
        "expected exactly 2 bot turn LLM requests"
    );
    for (idx, sys) in bot_turn_reqs.iter().enumerate() {
        assert!(
            sys.contains("<available_skills>"),
            "turn {idx} missing <available_skills>: {sys}"
        );
        assert!(
            sys.contains("<skill_content name=\"code-review\">"),
            "turn {idx} missing active <skill_content>: {sys}"
        );
    }
}
