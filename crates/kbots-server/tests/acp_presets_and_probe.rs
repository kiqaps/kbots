use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use kbots_core::SecretCipher;
use kbots_server::{AppState, build_router};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn test_app() -> (axum::Router, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db =
        kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(dir.path().join("test.db")))
            .await
            .unwrap();
    let state = Arc::new(AppState::new(
        db,
        SecretCipher::generate(),
        true,
        true,
        None,
    ));
    (build_router(state), dir)
}

fn locate_or_build_emu_acp_bin() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let candidate = workspace_root.join("target/debug/kbots-emu-acp");
    if candidate.is_file() {
        return candidate;
    }
    let status = std::process::Command::new("cargo")
        .args(["build", "-p", "kbots-emulators", "--bin", "kbots-emu-acp"])
        .current_dir(workspace_root)
        .status()
        .expect("failed to build kbots-emu-acp");
    assert!(status.success(), "cargo build kbots-emu-acp failed");
    candidate
}

#[tokio::test]
async fn system_harnesses_probe_endpoint_and_bot_harness_config_crud() {
    let (app, _dir) = test_app().await;

    // 1. GET /api/system/harnesses includes emulator, built-in presets (omp, opencode), and default acp
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/system/harnesses")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let harnesses: Vec<Value> = serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(harnesses.iter().any(|h| h["kind"] == "emulator"));
    let omp = harnesses
        .iter()
        .find(|h| h["preset"] == "omp")
        .expect("omp preset must be reported");
    assert_eq!(omp["default_command"], "omp");
    assert_eq!(omp["default_args"], json!(["acp"]));
    assert_eq!(omp["docs_url"], "https://omp.sh");

    let opencode = harnesses
        .iter()
        .find(|h| h["preset"] == "opencode")
        .expect("opencode preset must be reported");
    assert_eq!(opencode["default_command"], "opencode");
    assert_eq!(opencode["default_args"], json!(["acp"]));
    assert_eq!(opencode["min_version"], "2.0.0");
    assert_eq!(opencode["docs_url"], "https://opencode.ai");

    assert!(
        harnesses
            .iter()
            .any(|h| h["kind"] == "acp" && h["preset"].is_null()),
        "server default ACP entry must be present"
    );

    // 2. POST /api/system/harnesses/probe validates custom ACP binary via initialize handshake
    let emu_bin = locate_or_build_emu_acp_bin();
    let probe_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/system/harnesses/probe")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "preset": "custom",
                        "command": emu_bin.to_string_lossy(),
                        "args": [],
                        "env": { "CUSTOM_TEST": "1" }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(probe_ok.status(), StatusCode::OK);
    let probe_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(probe_ok.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(probe_body["available"], true);
    assert_eq!(probe_body["agent_name"], "kbots-emu-acp");
    assert_eq!(probe_body["protocol_version"], 1);

    // Custom probe without command returns 400 Bad Request
    let probe_bad = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/system/harnesses/probe")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "preset": "custom",
                        "command": "",
                        "args": []
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(probe_bad.status(), StatusCode::BAD_REQUEST);

    // 3. POST /api/bots & PATCH /api/bots/{id} persist and update harness_config cleanly
    let create_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/bots")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "OMP Bot",
                        "harness_type": "acp",
                        "harness_model": "claude-sonnet-4",
                        "harness_config": {
                            "preset": "omp",
                            "command": "omp",
                            "args": ["acp", "--verbose"],
                            "env": { "OMP_API_KEY": "secret-token" }
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created_bot: Value = serde_json::from_slice(
        &axum::body::to_bytes(create_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let bot_id = created_bot["id"].as_str().unwrap().to_string();
    assert_eq!(created_bot["harness_config"]["preset"], "omp");
    assert_eq!(
        created_bot["harness_config"]["args"],
        json!(["acp", "--verbose"])
    );
    assert_eq!(
        created_bot["harness_config"]["env"]["OMP_API_KEY"],
        "secret-token"
    );

    let patch_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/bots/{bot_id}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "harness_config": {
                            "preset": "opencode",
                            "command": "/opt/bin/opencode",
                            "args": ["acp"],
                            "env": {}
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let patched_bot: Value = serde_json::from_slice(
        &axum::body::to_bytes(patch_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(patched_bot["harness_config"]["preset"], "opencode");
    assert_eq!(
        patched_bot["harness_config"]["command"],
        "/opt/bin/opencode"
    );

    // Non-object harness_config is rejected with 400
    let invalid_resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/bots")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "Bad Bot",
                        "harness_type": "acp",
                        "harness_config": ["not-an-object"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(invalid_resp.status(), StatusCode::BAD_REQUEST);
}
