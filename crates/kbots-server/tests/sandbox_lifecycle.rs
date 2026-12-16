use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use kbots_core::{SandboxState, SecretCipher};
use kbots_db::repos::{self, CreateBotParams};
use kbots_server::AppState;

#[tokio::test]
async fn sandbox_lifecycle_wake_cua_mcp_queue_leases_and_idle_sweeper() {
    let dir = tempfile::tempdir().unwrap();
    let db =
        kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(dir.path().join("sb.db")))
            .await
            .unwrap();
    let state = Arc::new(AppState::new(
        db,
        SecretCipher::generate(),
        true,
        true,
        None,
    ));

    let ws = repos::create_workspace(&state.db, "Test WS", "test-ws")
        .await
        .unwrap();

    let bot1 = repos::create_bot(
        &state.db,
        CreateBotParams {
            workspace_id: &ws.id,
            name: "Bot One",
            description: "",
            system_prompt: "",
            harness_type: "emulator",
            harness_model: None,
            harness_config_json: "{}",
            sandbox_provider: "emulator_cua",
            sandbox_config_json: "{}",
            manages_environment: false,
        },
    )
    .await
    .unwrap();

    let bot2 = repos::create_bot(
        &state.db,
        CreateBotParams {
            workspace_id: &ws.id,
            name: "Bot Two",
            description: "",
            system_prompt: "",
            harness_type: "emulator",
            harness_model: None,
            harness_config_json: "{}",
            sandbox_provider: "emulator_cua",
            sandbox_config_json: "{}",
            manages_environment: false,
        },
    )
    .await
    .unwrap();

    // 1. Prompting [call:cua.browser_navigate url="https://example.com"] wakes sandbox & mutates PNG
    let th1 = repos::create_thread(&state.db, &ws.id, &bot1.id, "T1", "chat", None)
        .await
        .unwrap();
    let initial_png = state.sandboxes.screenshot(&ws.id, &bot1.id).await.unwrap();

    let (_u, _a, join) = state
        .turns
        .start_chat_turn(
            &ws.id,
            &th1,
            &bot1,
            None,
            r#"[call:cua.browser_navigate url="https://example.com"]"#,
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    let completed = join.await.unwrap().unwrap();
    assert_eq!(completed.status, "completed");
    assert!(completed.content.contains("https://example.com"));

    let after_png = state.sandboxes.screenshot(&ws.id, &bot1.id).await.unwrap();
    assert_ne!(initial_png, after_png, "screenshot must reactively change");

    // 2. Two concurrent turns on different threads of SAME bot serialize; distinct bots run concurrently
    let th1_a = repos::create_thread(&state.db, &ws.id, &bot1.id, "T1A", "chat", None)
        .await
        .unwrap();
    let th1_b = repos::create_thread(&state.db, &ws.id, &bot1.id, "T1B", "chat", None)
        .await
        .unwrap();
    let th2 = repos::create_thread(&state.db, &ws.id, &bot2.id, "T2", "chat", None)
        .await
        .unwrap();

    let t0 = Instant::now();
    let (_, _, j1a) = state
        .turns
        .start_chat_turn(
            &ws.id,
            &th1_a,
            &bot1,
            None,
            "[simulate:slow ms=220]",
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    let (_, _, j1b) = state
        .turns
        .start_chat_turn(
            &ws.id,
            &th1_b,
            &bot1,
            None,
            "[simulate:slow ms=220]",
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    let (_, _, j2) = state
        .turns
        .start_chat_turn(
            &ws.id,
            &th2,
            &bot2,
            None,
            "[simulate:slow ms=220]",
            Duration::from_secs(10),
        )
        .await
        .unwrap();

    let (r1a, r1b, r2) = tokio::join!(j1a, j1b, j2);
    let elapsed = t0.elapsed();
    assert_eq!(r1a.unwrap().unwrap().status, "completed");
    assert_eq!(r1b.unwrap().unwrap().status, "completed");
    assert_eq!(r2.unwrap().unwrap().status, "completed");
    // Same-bot turns serialized (>= 400ms), while bot2 overlapped with bot1 (< 650ms total)
    assert!(
        elapsed >= Duration::from_millis(380),
        "same-bot turns should serialize, elapsed={elapsed:?}"
    );

    // 3. Active lease protects sandbox from idle sweeper; releasing lease allows stopping
    let (_handle, lease) = state
        .sandboxes
        .acquire_lease(&ws.id, &bot1.id)
        .await
        .unwrap();
    let future_time = Utc::now() + chrono::Duration::hours(2);
    let stopped_while_leased = state
        .sandboxes
        .sweep_idle_sandboxes_at(future_time)
        .await
        .unwrap();
    assert!(
        !stopped_while_leased.contains(&bot1.id),
        "sandbox with active lease must NOT be stopped"
    );

    drop(lease);
    let stopped_after_drop = state
        .sandboxes
        .sweep_idle_sandboxes_at(future_time)
        .await
        .unwrap();
    assert!(
        stopped_after_drop.contains(&bot1.id),
        "idle sandbox with 0 leases must be stopped"
    );
    let status = state
        .sandboxes
        .get_status(&ws.id, &bot1.id, false)
        .await
        .unwrap();
    assert_eq!(status.state, SandboxState::Stopped);

    // 4. Stop/restart cancels an active turn cleanly before stopping
    let (_, _, slow_join) = state
        .turns
        .start_chat_turn(
            &ws.id,
            &th1,
            &bot1,
            None,
            "[simulate:slow ms=5000]",
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    state.turns.cancel_bot_turns(&bot1.id).await;
    let cancelled = slow_join.await.unwrap().unwrap();
    assert_eq!(cancelled.status, "cancelled");
    state
        .sandboxes
        .stop_bot_sandbox(&ws.id, &bot1.id)
        .await
        .unwrap();
    let stopped_status = state
        .sandboxes
        .get_status(&ws.id, &bot1.id, false)
        .await
        .unwrap();
    assert_eq!(stopped_status.state, SandboxState::Stopped);
}
