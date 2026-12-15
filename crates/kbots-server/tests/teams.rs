use std::sync::Arc;
use std::time::Duration;

use kbots_core::SecretCipher;
use kbots_server::{AppState, build_router};
use serde_json::{Value, json};

async fn spawn_test_server() -> (String, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db =
        kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(dir.path().join("teams.db")))
            .await
            .unwrap();
    let state = Arc::new(AppState::new_with_data_dir(
        db,
        SecretCipher::generate(),
        true,
        true,
        None,
        dir.path(),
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

async fn wait_for_messages(
    http: &reqwest::Client,
    base: &str,
    thread_id: &str,
    min_completed: usize,
) -> Vec<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let msgs: Vec<Value> = http
            .get(format!("{base}/api/threads/{thread_id}/messages"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let completed = msgs
            .iter()
            .filter(|m| m["status"].as_str() == Some("completed"))
            .count();
        let streaming = msgs
            .iter()
            .filter(|m| m["status"].as_str() == Some("streaming"))
            .count();
        if completed >= min_completed && streaming == 0 {
            return msgs;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {min_completed} completed messages; current={msgs:?}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

#[tokio::test]
async fn teams_mentions_parallel_execution_notifications_and_shared_workspace() {
    let (base, _state, _dir) = spawn_test_server().await;
    let http = reqwest::Client::new();

    // 1. Check current user handle & update it via PATCH /api/auth/me
    let status: Value = http
        .get(format!("{base}/api/auth/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["user"]["handle"].as_str(), Some("dev-owner"));

    let updated_me: Value = http
        .patch(format!("{base}/api/auth/me"))
        .json(&json!({ "handle": "founder" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_me["handle"].as_str(), Some("founder"));

    // 2. Create two bots with clean handles
    let writer: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Content Writer",
            "slug": "writer",
            "description": "Drafts specs and docs"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(writer["slug"].as_str(), Some("writer"));
    let writer_id = writer["id"].as_str().unwrap().to_string();

    let reviewer: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({
            "name": "Reviewer",
            "description": "Reviews work"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reviewer["slug"].as_str(), Some("reviewer"));
    let reviewer_id = reviewer["id"].as_str().unwrap().to_string();

    // 3. Create a team with both bots
    let team_resp = http
        .post(format!("{base}/api/teams"))
        .json(&json!({
            "name": "Docs Squad",
            "description": "Produces and reviews documentation",
            "system_prompt": "Always keep drafts concise.",
            "bot_ids": [writer_id, reviewer_id]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(team_resp.status().as_u16(), 201);
    let team: Value = team_resp.json().await.unwrap();
    let team_id = team["id"].as_str().unwrap().to_string();
    assert_eq!(team["bots"].as_array().unwrap().len(), 2);

    // 4. Create a team thread
    let thread: Value = http
        .post(format!("{base}/api/teams/{team_id}/threads"))
        .json(&json!({ "title": "Release Notes" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = thread["id"].as_str().unwrap().to_string();
    assert_eq!(thread["team_id"].as_str(), Some(team_id.as_str()));
    assert!(thread["bot_id"].is_null());

    // 5. Message WITHOUT any @mention -> recorded in history, 0 bots triggered
    let silent_resp: Value = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({ "content": "Just leaving some context for everyone." }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(silent_resp["assistant_message"].is_null());
    assert_eq!(
        silent_resp["assistant_messages"].as_array().unwrap().len(),
        0
    );

    // 6. @all triggers both bots in parallel!
    let all_resp: Value = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({ "content": "@all say hello" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all_resp["assistant_messages"].as_array().unwrap().len(), 2);
    // 1 silent user + 1 @all user + 2 assistant replies = 4 completed messages
    let msgs = wait_for_messages(&http, &base, &thread_id, 4).await;
    assert_eq!(msgs.len(), 4);

    // 7. True bot-to-bot mention chain + bot-to-user mention notification!
    // User mentions ONLY @writer; @writer replies mentioning @reviewer;
    // @reviewer replies mentioning @founder (triggering a targeted notification with team_id + thread_id!)
    let chain_resp: Value = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({
            "content": "@writer [simulate:reply mention=\"reviewer\" text=\"Draft done! [simulate:reply mention=\\\"founder\\\" text=\\\"ready for launch\\\"]\"]"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        chain_resp["assistant_messages"].as_array().unwrap().len(),
        1
    );
    // Wait until user msg + writer reply + reviewer reply = 4 + 3 = 7 completed messages
    let msgs_after_chain = wait_for_messages(&http, &base, &thread_id, 7).await;
    assert_eq!(msgs_after_chain.len(), 7);
    let last_msg = msgs_after_chain.last().unwrap();
    assert_eq!(last_msg["bot_id"].as_str(), Some(reviewer_id.as_str()));
    assert!(
        last_msg["content"]
            .as_str()
            .unwrap()
            .contains("@founder ready for launch")
    );

    // Verify notification arrived for @founder with team_id and thread_id deep link metadata
    let notifs: Vec<Value> = http
        .get(format!("{base}/api/notifications"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        notifs.iter().any(|n| {
            n["team_id"].as_str() == Some(team_id.as_str())
                && n["thread_id"].as_str() == Some(thread_id.as_str())
                && n["bot_id"].as_str() == Some(reviewer_id.as_str())
                && n["title"].as_str().unwrap_or("").contains("@reviewer")
        }),
        "expected mention notification with team_id & thread_id, got: {notifs:?}"
    );

    // 8. Non-blocking message while a bot is running + manual cancel
    let slow_resp = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({ "content": "@writer [simulate:slow ms=2000]" }))
        .send()
        .await
        .unwrap();
    assert_eq!(slow_resp.status().as_u16(), 201);

    // Sending another message to @reviewer while @writer is busy must succeed (not 409)
    let concurrent_resp = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({ "content": "@reviewer quick check while writer is busy" }))
        .send()
        .await
        .unwrap();
    assert_eq!(concurrent_resp.status().as_u16(), 201);

    // Cancel all active turns on the thread
    let cancel_resp: Value = http
        .post(format!("{base}/api/threads/{thread_id}/cancel"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cancel_resp["cancelled"].as_bool(), Some(true));

    // 9. Shared Team Workspace: Bot A writes via MCP, Bot B reads via MCP, plus sandbox sync & REST API
    let write_turn = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({
            "content": "@writer [call:kbots.team_file_write path=\"specs/v1.md\" content=\"# Shared Spec\"]"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(write_turn.status().as_u16(), 201);

    // Wait briefly until file is written and readable via REST
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let resp = http
            .get(format!(
                "{base}/api/teams/{team_id}/files/content?path=specs/v1.md"
            ))
            .send()
            .await
            .unwrap();
        if resp.status().is_success() {
            assert_eq!(resp.text().await.unwrap(), "# Shared Spec");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "team file was not written by bot"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Bot B reads the shared file via MCP and pushes/pulls through sandbox
    let sync_turn = http
        .post(format!("{base}/api/threads/{thread_id}/messages"))
        .json(&json!({
            "content": "@reviewer [call:kbots.team_file_read path=\"specs/v1.md\"] [call:kbots.team_file_pull_to_sandbox team_path=\"specs/v1.md\" sandbox_path=\"local_copy.md\"] [call:kbots.team_file_push_from_sandbox sandbox_path=\"local_copy.md\" team_path=\"reviewed/v1.md\"]"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sync_turn.status().as_u16(), 201);

    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let resp = http
            .get(format!(
                "{base}/api/teams/{team_id}/files/content?path=reviewed/v1.md"
            ))
            .send()
            .await
            .unwrap();
        if resp.status().is_success() {
            assert_eq!(resp.text().await.unwrap(), "# Shared Spec");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline2,
            "sandbox push to team workspace did not complete"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // List, move, and delete via REST
    let entries: Vec<Value> = http
        .get(format!("{base}/api/teams/{team_id}/files?path=reviewed"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["name"].as_str(), Some("v1.md"));

    assert_eq!(
        http.post(format!("{base}/api/teams/{team_id}/files/move"))
            .json(&json!({ "from": "reviewed/v1.md", "to": "reviewed/final.md" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        204
    );
    assert_eq!(
        http.delete(format!(
            "{base}/api/teams/{team_id}/files?path=reviewed/final.md"
        ))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16(),
        204
    );
}
