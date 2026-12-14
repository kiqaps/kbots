use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use kbots_core::{
    AgentHarness, AgentStreamEvent, AgentTurnRequest, ConversationHistoryItem, CoreError,
    HarnessSessionRef, HostSecurityPolicy, McpServerConfig,
};
use kbots_emulators::EmulatorCuaSandbox;
use kbots_harness::{AcpDriverConfig, AcpHarness};
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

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
    assert!(
        candidate.is_file(),
        "expected binary at {}",
        candidate.display()
    );
    candidate
}

#[tokio::test]
async fn acp_driver_multiturn_resume_mcp_host_policy_driver_switch_and_cancel() {
    let bin = locate_or_build_emu_acp_bin();
    let tmp = tempfile::tempdir().unwrap();
    let state_file = tmp.path().join("acp_sessions.json");

    let mut cfg = AcpDriverConfig::new("acp-emu", bin.to_string_lossy(), vec![]);
    cfg.scratch_root = tmp.path().join("scratch");
    cfg.extra_env.insert(
        "KBOTS_EMU_ACP_STATE_PATH".to_string(),
        state_file.to_string_lossy().to_string(),
    );
    let harness = AcpHarness::new(cfg);

    // 1. Probe verifies ACP v1 handshake
    let avail = harness.probe().await.unwrap();
    assert!(avail.available, "probe failed: {:?}", avail.message);
    assert_eq!(avail.protocol_version, Some(1));

    // 2. Spawn Cua emulator & execute real Streamable-HTTP MCP calls + host_tool_probe via AcpHarness
    let cua = EmulatorCuaSandbox::spawn("cua-acp-token").await.unwrap();
    let mut cua_headers = BTreeMap::new();
    cua_headers.insert(
        "Authorization".to_string(),
        format!("Bearer {}", cua.token()),
    );
    let cua_mcp = McpServerConfig::Http {
        name: "cua".to_string(),
        url: cua.mcp_url(),
        headers: cua_headers,
    };

    let (tx1, mut rx1) = mpsc::channel(64);
    let turn1 = harness
        .run_turn(
            AgentTurnRequest {
                workspace_id: "ws1".into(),
                bot_id: "bot1".into(),
                thread_id: "th1".into(),
                driver_key: "acp:kbots-emu-acp".into(),
                existing_session: None,
                recent_history: vec![],
                system_prompt: "You are a helpful ops bot".into(),
                user_message:
                    r#"[simulate:host_tool_probe] [call:cua.browser_navigate url="https://kbots.dev"]"#
                        .into(),
                model: None,
                harness_config: json!({}),
                mcp_servers: vec![cua_mcp.clone()],
                security_policy: HostSecurityPolicy::SandboxOnly,
                timeout: Duration::from_secs(15),
            },
            tx1,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert!(turn1.full_text.contains("HOST_POLICY_OK"));
    assert!(turn1.full_text.contains("https://kbots.dev"));
    let session1 = turn1.session.clone().expect("session established");
    assert_eq!(session1.driver, "acp:kbots-emu-acp");

    let mut saw_tool_start = false;
    let mut saw_tool_result = false;
    while let Ok(ev) = rx1.try_recv() {
        match ev {
            AgentStreamEvent::ToolCallStart { .. } => saw_tool_start = true,
            AgentStreamEvent::ToolCallResult { is_error, .. } => {
                assert!(!is_error);
                saw_tool_result = true;
            }
            _ => {}
        }
    }
    assert!(saw_tool_start && saw_tool_result);
    assert_eq!(
        cua.inner.desktop.lock().await.current_url,
        "https://kbots.dev"
    );

    // 3. Turn 2 in a fresh spawned process resumes session1 via session/load!
    let (tx2, _rx2) = mpsc::channel(64);
    let turn2 = harness
        .run_turn(
            AgentTurnRequest {
                workspace_id: "ws1".into(),
                bot_id: "bot1".into(),
                thread_id: "th1".into(),
                driver_key: "acp:kbots-emu-acp".into(),
                existing_session: Some(session1.clone()),
                recent_history: vec![],
                system_prompt: "You are a helpful ops bot".into(),
                user_message: "follow up question".into(),
                model: None,
                harness_config: json!({}),
                mcp_servers: vec![],
                security_policy: HostSecurityPolicy::SandboxOnly,
                timeout: Duration::from_secs(15),
            },
            tx2,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        turn2.session.as_ref().unwrap().session_id,
        session1.session_id
    );
    assert!(
        turn2.full_text.contains("turn #2"),
        "expected resumed turn #2, got: {}",
        turn2.full_text
    );

    // 4. Switching driver mid-thread (foreign driver key) cleanly starts a fresh session
    let (tx3, _rx3) = mpsc::channel(64);
    let turn3 = harness
        .run_turn(
            AgentTurnRequest {
                workspace_id: "ws1".into(),
                bot_id: "bot1".into(),
                thread_id: "th1".into(),
                driver_key: "acp:other-agent".into(),
                existing_session: Some(HarnessSessionRef {
                    driver: "acp:old-driver".into(),
                    session_id: "nonexistent-foreign-session".into(),
                }),
                recent_history: vec![ConversationHistoryItem {
                    role: "user".into(),
                    content: "earlier message".into(),
                }],
                system_prompt: "Ops bot".into(),
                user_message: "after driver switch".into(),
                model: None,
                harness_config: json!({}),
                mcp_servers: vec![],
                security_policy: HostSecurityPolicy::SandboxOnly,
                timeout: Duration::from_secs(15),
            },
            tx3,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let sess3 = turn3.session.unwrap();
    assert_ne!(sess3.session_id, "nonexistent-foreign-session");
    assert_eq!(sess3.driver, "acp:other-agent");
    assert!(turn3.full_text.contains("turn #1"));

    // 5. Cancelling a slow turn terminates child process group cleanly
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        cancel_trigger.cancel();
    });
    let (tx4, _rx4) = mpsc::channel(64);
    let res4 = harness
        .run_turn(
            AgentTurnRequest {
                workspace_id: "ws1".into(),
                bot_id: "bot1".into(),
                thread_id: "th1".into(),
                driver_key: "acp:kbots-emu-acp".into(),
                existing_session: None,
                recent_history: vec![],
                system_prompt: "".into(),
                user_message: "[simulate:slow ms=5000]".into(),
                model: None,
                harness_config: json!({}),
                mcp_servers: vec![],
                security_policy: HostSecurityPolicy::SandboxOnly,
                timeout: Duration::from_secs(15),
            },
            tx4,
            cancel,
        )
        .await;
    assert!(matches!(res4, Err(CoreError::Cancelled(_))));

    cua.shutdown();
}
