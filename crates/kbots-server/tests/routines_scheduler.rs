use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use kbots_core::{SecretCipher, format_rfc3339};
use kbots_db::repos::{self, CreateRoutineParams};
use kbots_routines::sign_hmac_sha256_hex;
use kbots_server::{AppState, build_router};
use serde_json::{Value, json};

async fn spawn_server_with_db(
    db_path: std::path::PathBuf,
    cipher: SecretCipher,
) -> (String, Arc<AppState>) {
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(&db_path))
        .await
        .unwrap();
    let state = Arc::new(AppState::new(db, cipher, true, true, None));
    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state)
}

#[tokio::test]
async fn routines_scheduler_crash_recovery_once_dedup_webhooks_and_validation() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("routines.db");
    let cipher = SecretCipher::generate();
    let (base, state) = spawn_server_with_db(db_path.clone(), cipher.clone()).await;
    let http = reqwest::Client::new();

    // Create two bots so we can test cross-bot target_thread_id validation
    let bot1: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({ "name": "Routine Bot 1" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot1_id = bot1["id"].as_str().unwrap().to_string();
    let ws_id = bot1["workspace_id"].as_str().unwrap().to_string();

    let bot2: Value = http
        .post(format!("{base}/api/bots"))
        .json(&json!({ "name": "Routine Bot 2" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot2_id = bot2["id"].as_str().unwrap().to_string();

    let th2: Value = http
        .post(format!("{base}/api/bots/{bot2_id}/threads"))
        .json(&json!({ "title": "Bot2 Thread" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let th2_id = th2["id"].as_str().unwrap().to_string();

    // 1. Cross-bot target_thread_id is rejected with 400
    let bad_thread = http
        .post(format!("{base}/api/bots/{bot1_id}/routines"))
        .json(&json!({
            "name": "Bad Target",
            "prompt": "hello",
            "trigger_type": "webhook",
            "target_thread_id": th2_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_thread.status().as_u16(), 400);

    // 2. Webhook routine creation returns secret ONCE; GET never exposes plaintext secret
    let wh_create: Value = http
        .post(format!("{base}/api/bots/{bot1_id}/routines"))
        .json(&json!({
            "name": "Deploy Hook",
            "prompt": "Report deploy status",
            "trigger_type": "webhook"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let wh_routine_id = wh_create["routine"]["id"].as_str().unwrap().to_string();
    let wh_secret = wh_create["webhook_secret"].as_str().unwrap().to_string();
    assert!(wh_secret.starts_with("whsec_"));

    let get_resp = http
        .get(format!("{base}/api/routines/{wh_routine_id}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !get_resp.contains(&wh_secret),
        "GET must never leak webhook secret"
    );

    // 3. Simulated crash between committing `queued` (with `once` disabled) and starting agent:
    // Create a due `once` routine, claim it atomically (sets enabled=0 and inserts queued run),
    // DO NOT execute it on instance 1, then boot instance 2 and run startup recovery!
    let past_ts = format_rfc3339(Utc::now() - chrono::Duration::seconds(5));
    let once_routine = repos::create_routine(
        &state.db,
        CreateRoutineParams {
            workspace_id: &ws_id,
            bot_id: &bot1_id,
            name: "Crash Safe Once",
            prompt: "Verify crash recovery once",
            trigger_type: "once",
            cron_expr: None,
            timezone: "UTC",
            run_at: Some(&past_ts),
            encrypted_webhook_secret_blob: None,
            target_thread_id: None,
            enabled: true,
            timeout_secs: 30,
            next_run_at: Some(&past_ts),
            created_by: "user",
        },
    )
    .await
    .unwrap();

    let claimed =
        repos::claim_scheduled_routine_run(&state.db, &once_routine, &past_ts, None, true)
            .await
            .unwrap()
            .expect("should claim once run");
    assert_eq!(claimed.status, "queued");
    // Re-claiming same occurrence is deduped by UNIQUE(routine_id, scheduled_for)
    assert!(
        repos::claim_scheduled_routine_run(&state.db, &once_routine, &past_ts, None, true)
            .await
            .unwrap()
            .is_none()
    );

    // Also insert an orphaned `running` run simulating a crash mid-execution
    let orphan_run =
        repos::insert_queued_routine_run(&state.db, &ws_id, &wh_routine_id, &bot1_id, None, None)
            .await
            .unwrap();
    assert!(
        repos::try_mark_routine_run_running(&state.db, &orphan_run.id, &wh_routine_id)
            .await
            .unwrap()
    );

    // Boot fresh server instance 2 on same DB + same master key (simulating restart!)
    let (base2, state2) = spawn_server_with_db(db_path.clone(), cipher.clone()).await;
    let (interrupted, drained) = state2
        .scheduler
        .recover_and_drain_on_startup()
        .await
        .unwrap();
    assert_eq!(
        interrupted, 1,
        "orphaned running run must be marked interrupted"
    );
    assert_eq!(
        drained, 1,
        "persisted queued once run must be drained on boot"
    );

    tokio::time::sleep(Duration::from_millis(250)).await;
    let once_runs = repos::list_routine_runs(&state2.db, &ws_id, &once_routine.id)
        .await
        .unwrap();
    assert_eq!(once_runs.len(), 1);
    assert_eq!(once_runs[0].status, "succeeded");
    let once_after = repos::get_routine(&state2.db, &ws_id, &once_routine.id)
        .await
        .unwrap();
    assert_eq!(once_after.enabled, 0);

    // 4. Valid HMAC webhook succeeds after server restart; old secret fails 401 immediately after rotation
    let payload = br#"{"deploy":"v1.0.0"}"#;
    let sig1 = sign_hmac_sha256_hex(&wh_secret, payload);
    let ok_hook = http
        .post(format!("{base2}/api/webhooks/routines/{wh_routine_id}"))
        .header("X-Kbots-Signature-256", &sig1)
        .header("Authorization", "Bearer should-be-stripped")
        .body(payload.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(ok_hook.status().as_u16(), 200);

    // Rotate secret
    let rot: Value = http
        .post(format!(
            "{base2}/api/routines/{wh_routine_id}/rotate-secret"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let new_secret = rot["webhook_secret"].as_str().unwrap().to_string();
    assert_ne!(new_secret, wh_secret);

    // Old signature immediately rejected with 401
    let old_hook = http
        .post(format!("{base2}/api/webhooks/routines/{wh_routine_id}"))
        .header("X-Kbots-Signature-256", &sig1)
        .body(payload.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(old_hook.status().as_u16(), 401);

    // New signature accepted
    let sig2 = sign_hmac_sha256_hex(&new_secret, payload);
    let new_hook = http
        .post(format!("{base2}/api/webhooks/routines/{wh_routine_id}"))
        .header("X-Kbots-Signature-256", &sig2)
        .body(payload.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(new_hook.status().as_u16(), 200);
}
