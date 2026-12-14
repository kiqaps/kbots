use std::sync::Arc;
use std::time::Duration;

use kbots_core::SecretCipher;
use kbots_db::repos;
use kbots_emulators::EmulatorCluster;
use kbots_server::{AppState, build_router};
use serde_json::{Value, json};

async fn spawn_server_on_db(
    db_path: std::path::PathBuf,
    cipher: SecretCipher,
    auto_dispatch_webhooks: bool,
) -> (String, Arc<AppState>) {
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(&db_path))
        .await
        .unwrap();
    let mut state = AppState::new(db, cipher, true, true, None);
    state.auto_dispatch_webhooks = auto_dispatch_webhooks;
    let state = Arc::new(state);
    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    state
        .set_internal_base_url(format!("http://127.0.0.1:{}", addr.port()))
        .await;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state)
}

#[tokio::test]
async fn slack_github_e2e_roundtrip_crash_recovery_dedup_and_security() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("sg_e2e.db");
    let cipher = SecretCipher::generate();
    let (base, state) = spawn_server_on_db(db_path.clone(), cipher.clone(), true).await;
    let cluster = EmulatorCluster::spawn().await.unwrap();
    let info = cluster.info();
    let http = reqwest::Client::new();

    // 1. Create Slack & GitHub integrations pointing at local EmulatorCluster
    let slack_int: Value = http
        .post(format!("{base}/api/integrations"))
        .json(&json!({
            "kind": "slack",
            "name": "slack",
            "config": { "api_base_url": info.slack_api_url },
            "secrets": {
                "bot_token": info.slack_token,
                "signing_secret": info.slack_signing_secret
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let slack_id = slack_int["id"].as_str().unwrap().to_string();

    let gh_int: Value = http
        .post(format!("{base}/api/integrations"))
        .json(&json!({
            "kind": "github",
            "name": "github",
            "config": {
                "api_base_url": info.github_api_url,
                "default_repo": "acme/kbots-demo"
            },
            "secrets": {
                "token": info.github_token,
                "webhook_secret": info.github_webhook_secret
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let gh_id = gh_int["id"].as_str().unwrap().to_string();

    // Verify /test works for both connectors against emulators
    let slack_test: Value = http
        .post(format!("{base}/api/integrations/{slack_id}/test"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(slack_test["ok"], true);
    let gh_test: Value = http
        .post(format!("{base}/api/integrations/{gh_id}/test"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gh_test["ok"], true);

    // 2. Create Bot, attach Slack + GitHub, create Event Routine & GitHub subscription
    let bot: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({ "name": "Triage Bot" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_id = bot["id"].as_str().unwrap().to_string();
    let ws_id = bot["workspace_id"].as_str().unwrap().to_string();

    http.put(format!("{base}/api/bots/{bot_id}/integrations"))
        .json(&json!({ "integration_ids": [&slack_id, &gh_id] }))
        .send()
        .await
        .unwrap();

    let initial_png = state.sandboxes.screenshot(&ws_id, &bot_id).await.unwrap();

    let routine_prompt = concat!(
        r#"[call:cua.browser_navigate url="https://github.com/acme/kbots-demo/issues/1"] "#,
        r#"[call:github.github_comment_issue repo="acme/kbots-demo" issue_number=1 body="Triaged automatically by kbots!"] "#,
        r##"[call:slack.slack_post_message channel="#alerts" text="Triaged acme/kbots-demo #1"]"##
    );
    let routine_resp: Value = http
        .post(format!("{base}/api/bots/{bot_id}/routines"))
        .json(&json!({
            "name": "Triage Opened Issues",
            "prompt": routine_prompt,
            "trigger_type": "event"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let routine_id = routine_resp["routine"]["id"].as_str().unwrap().to_string();

    http.post(format!("{base}/api/integrations/{gh_id}/subscriptions"))
        .json(&json!({
            "routine_id": routine_id,
            "event_type": "issues.opened",
            "filter": { "repo": "acme/kbots-demo" }
        }))
        .send()
        .await
        .unwrap();

    // 3. Fire signed GitHub issues.opened webhook from EmulatorGitHub -> full Cua + GitHub + Slack round-trip!
    let emit_gh: Value = http
        .post(format!("{}/_admin/emit_webhook", cluster.github.base_url()))
        .json(&json!({
            "target_url": format!("{base}/api/webhooks/integrations/github/{gh_id}"),
            "event": "issues",
            "delivery_id": "deliv-e2e-001",
            "payload": {
                "action": "opened",
                "repository": { "full_name": "acme/kbots-demo" },
                "issue": { "number": 1, "title": "Need triage" }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(emit_gh["status"], 200);

    // Wait for routine run to succeed
    let mut succeeded = false;
    for _ in 0..40 {
        let runs: Vec<Value> = http
            .get(format!("{base}/api/routines/{routine_id}/runs"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if runs.first().and_then(|r| r["status"].as_str()) == Some("succeeded") {
            succeeded = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(succeeded, "event-triggered routine did not succeed in time");

    // Verify ALL THREE side effects: Cua screenshot updated, GitHub issue commented, Slack posted!
    let updated_png = state.sandboxes.screenshot(&ws_id, &bot_id).await.unwrap();
    assert_ne!(initial_png, updated_png);

    let gh_ui = http
        .get(&info.github_ui_url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(gh_ui.contains("Triaged automatically by kbots!"));

    let slack_ui = http
        .get(&info.slack_ui_url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(slack_ui.contains("Triaged acme/kbots-demo #1"));

    // 4. Slack url_verification, bot-authored message filtering, and invalid signature 401
    let verify_resp: Value = http
        .post(format!("{}/_admin/emit_webhook", cluster.slack.base_url()))
        .json(&json!({
            "target_url": format!("{base}/api/webhooks/integrations/slack/{slack_id}"),
            "challenge": "challenge_xyz_123"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(verify_resp["status"], 200);
    assert!(
        verify_resp["body"]
            .as_str()
            .unwrap()
            .contains("challenge_xyz_123")
    );

    // Bot-authored Slack message is ignored
    let bot_msg_resp: Value = http
        .post(format!("{}/_admin/emit_webhook", cluster.slack.base_url()))
        .json(&json!({
            "target_url": format!("{base}/api/webhooks/integrations/slack/{slack_id}"),
            "event_type": "message",
            "channel": "C001",
            "text": "bot talking to itself",
            "bot_id": "B_KBOTS_EMU"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bot_msg_resp["status"], 200);
    assert!(bot_msg_resp["body"].as_str().unwrap().contains("ignored"));

    // Invalid signatures -> 401 Unauthorized
    let bad_gh = http
        .post(format!("{base}/api/webhooks/integrations/github/{gh_id}"))
        .header("X-GitHub-Event", "issues")
        .header("X-Hub-Signature-256", "sha256=deadbeef")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_gh.status().as_u16(), 401);

    let bad_slack = http
        .post(format!("{base}/api/webhooks/integrations/slack/{slack_id}"))
        .header(
            "X-Slack-Request-Timestamp",
            chrono::Utc::now().timestamp().to_string(),
        )
        .header("X-Slack-Signature", "v0=deadbeef")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_slack.status().as_u16(), 401);

    // 5. Multi-subscription crash + restart + duplicate delivery deduplication test!
    // Create a second routine & second subscription on the SAME GitHub event
    let r2: Value = http
        .post(format!("{base}/api/bots/{bot_id}/routines"))
        .json(&json!({
            "name": "Second Subscriber",
            "prompt": "Second subscriber run",
            "trigger_type": "event"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let r2_id = r2["routine"]["id"].as_str().unwrap().to_string();

    http.post(format!("{base}/api/integrations/{gh_id}/subscriptions"))
        .json(&json!({
            "routine_id": r2_id,
            "event_type": "issues.opened",
            "filter": { "repo": "acme/kbots-demo" }
        }))
        .send()
        .await
        .unwrap();

    // Server instance that persists queued runs in transaction then "crashes" (auto_dispatch_webhooks=false)
    let (crash_base, _crash_state) =
        spawn_server_on_db(db_path.clone(), cipher.clone(), false).await;
    let crash_emit: Value = http
        .post(format!("{}/_admin/emit_webhook", cluster.github.base_url()))
        .json(&json!({
            "target_url": format!("{crash_base}/api/webhooks/integrations/github/{gh_id}"),
            "event": "issues",
            "delivery_id": "deliv-crash-multi-777",
            "payload": {
                "action": "opened",
                "repository": { "full_name": "acme/kbots-demo" },
                "issue": { "number": 2, "title": "Crash test" }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(crash_emit["status"], 200);
    assert!(
        crash_emit["body"]
            .as_str()
            .unwrap()
            .contains("\"queued_runs\":2")
    );

    // Boot fresh server instance after crash -> startup recovery drains BOTH queued runs!
    let (recover_base, recover_state) =
        spawn_server_on_db(db_path.clone(), cipher.clone(), true).await;
    let (_interrupted, drained) = recover_state
        .scheduler
        .recover_and_drain_on_startup()
        .await
        .unwrap();
    assert_eq!(
        drained, 2,
        "both fanned-out queued runs must drain on restart"
    );

    // Re-deliver the EXACT SAME X-GitHub-Delivery -> creates 0 extra runs!
    let replay_emit: Value = http
        .post(format!("{}/_admin/emit_webhook", cluster.github.base_url()))
        .json(&json!({
            "target_url": format!("{recover_base}/api/webhooks/integrations/github/{gh_id}"),
            "event": "issues",
            "delivery_id": "deliv-crash-multi-777",
            "payload": {
                "action": "opened",
                "repository": { "full_name": "acme/kbots-demo" },
                "issue": { "number": 2, "title": "Crash test" }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay_emit["status"], 200);
    assert!(
        replay_emit["body"]
            .as_str()
            .unwrap()
            .contains("\"queued_runs\":0")
    );

    tokio::time::sleep(Duration::from_millis(500)).await;
    let r2_runs = repos::list_routine_runs(&recover_state.db, &ws_id, &r2_id)
        .await
        .unwrap();
    assert_eq!(r2_runs.len(), 1, "exactly one run for second subscription");
    assert_eq!(r2_runs[0].status, "succeeded");

    cluster.shutdown();
}
