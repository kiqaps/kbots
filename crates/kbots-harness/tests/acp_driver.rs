use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use kbots_core::{
    AgentHarness, AgentStreamEvent, AgentTurnRequest, ConversationHistoryItem, CoreError,
    HarnessKind, HarnessSessionRef, HostSecurityPolicy, McpServerConfig, ProbeHarnessRequest,
};
use kbots_emulators::EmulatorCuaSandbox;
use kbots_harness::{AcpDriverConfig, AcpHarness, HarnessRegistry};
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

    // 6. Model forwarding via session/set_model persists selected model on session
    let (tx5, _rx5) = mpsc::channel(64);
    let turn5 = harness
        .run_turn(
            AgentTurnRequest {
                workspace_id: "ws1".into(),
                bot_id: "bot1".into(),
                thread_id: "th2".into(),
                driver_key: "acp:kbots-emu-acp".into(),
                existing_session: None,
                recent_history: vec![],
                system_prompt: "".into(),
                user_message: "check model forwarding".into(),
                model: Some("claude-sonnet-4-5".into()),
                harness_config: json!({}),
                mcp_servers: vec![],
                security_policy: HostSecurityPolicy::SandboxOnly,
                timeout: Duration::from_secs(15),
            },
            tx5,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let sess5 = turn5.session.unwrap();
    let state_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
    assert_eq!(
        state_json["sessions"][&sess5.session_id]["selected_model"],
        json!("claude-sonnet-4-5")
    );

    cua.shutdown();
}

#[cfg(unix)]
fn write_executable_script(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

#[tokio::test]
async fn registry_presets_driver_key_isolation_and_version_probes() {
    let bin = locate_or_build_emu_acp_bin();
    let tmp = tempfile::tempdir().unwrap();

    let mut default_cfg = AcpDriverConfig::new("acp", bin.to_string_lossy(), vec![]);
    default_cfg.scratch_root = tmp.path().join("scratch");
    let registry = HarnessRegistry::with_acp_default(None, default_cfg);

    // 1. Distinct driver_key across presets & custom overrides
    let (k_default, _) = registry.resolve("acp", &json!({})).unwrap();
    let (k_omp, _) = registry
        .resolve("acp", &json!({ "preset": "omp" }))
        .unwrap();
    let (k_opencode, _) = registry
        .resolve("acp", &json!({ "preset": "opencode" }))
        .unwrap();
    let (k_custom, _) = registry
        .resolve(
            "acp",
            &json!({ "preset": "custom", "command": bin.to_string_lossy(), "args": [] }),
        )
        .unwrap();
    assert_eq!(k_omp, "acp:omp");
    assert_eq!(k_opencode, "acp:opencode");
    assert_ne!(k_default, k_omp);
    assert_ne!(k_omp, k_opencode);
    assert_ne!(k_opencode, k_custom);

    // 2. probe_all reports built-in presets (omp, opencode) + server default
    let all = registry.probe_all().await;
    let omp = all
        .iter()
        .find(|h| h.preset.as_deref() == Some("omp"))
        .unwrap();
    assert_eq!(omp.kind, HarnessKind::Acp);
    assert_eq!(omp.default_command.as_deref(), Some("omp"));
    assert_eq!(omp.default_args.as_deref(), Some(&["acp".to_string()][..]));
    assert_eq!(omp.docs_url.as_deref(), Some("https://omp.sh"));

    let oc = all
        .iter()
        .find(|h| h.preset.as_deref() == Some("opencode"))
        .unwrap();
    assert_eq!(oc.default_command.as_deref(), Some("opencode"));
    assert_eq!(oc.min_version.as_deref(), Some("2.0.0"));
    assert_eq!(oc.docs_url.as_deref(), Some("https://opencode.ai"));

    let server_default = all
        .iter()
        .find(|h| h.kind == HarnessKind::Acp && h.preset.is_none())
        .unwrap();
    assert!(server_default.available);
    assert_eq!(server_default.agent_name.as_deref(), Some("kbots-emu-acp"));

    // 3. On-demand probe_acp validates custom binary via ACP initialize handshake
    let custom_probe = registry
        .probe_acp(&ProbeHarnessRequest {
            preset: Some("custom".to_string()),
            command: Some(bin.to_string_lossy().to_string()),
            args: Some(vec![]),
            env: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert!(custom_probe.available, "{:?}", custom_probe.message);
    assert_eq!(custom_probe.agent_name.as_deref(), Some("kbots-emu-acp"));
    assert_eq!(custom_probe.protocol_version, Some(1));

    // Empty custom command returns InvalidInput
    let err = registry
        .probe_acp(&ProbeHarnessRequest {
            preset: Some("custom".to_string()),
            command: Some("   ".to_string()),
            args: Some(vec![]),
            env: BTreeMap::new(),
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidInput(_)));

    // Missing binary reports clear diagnostic
    let missing_probe = registry
        .probe_acp(&ProbeHarnessRequest {
            preset: Some("custom".to_string()),
            command: Some("kbots-nonexistent-binary-xyz".to_string()),
            args: Some(vec!["acp".to_string()]),
            env: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert!(!missing_probe.available);
    assert!(
        missing_probe
            .message
            .as_deref()
            .unwrap_or("")
            .contains("not found on PATH")
    );

    // 4. Outdated opencode (< 2.0.0) triggers version_warning & marks unavailable; v2.1.0 succeeds
    #[cfg(unix)]
    {
        let old_opencode = write_executable_script(
            tmp.path(),
            "fake-opencode-v1",
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "opencode 1.4.2"
  exit 0
fi
echo "unknown subcommand: acp" >&2
exit 1
"#,
        );
        let old_probe = registry
            .probe_acp(&ProbeHarnessRequest {
                preset: Some("opencode".to_string()),
                command: Some(old_opencode.to_string_lossy().to_string()),
                args: Some(vec!["acp".to_string()]),
                env: BTreeMap::new(),
            })
            .await
            .unwrap();
        assert!(!old_probe.available);
        assert_eq!(old_probe.version.as_deref(), Some("1.4.2"));
        assert!(
            old_probe
                .version_warning
                .as_deref()
                .unwrap_or("")
                .contains("2.0.0"),
            "expected min version warning, got {:?}",
            old_probe.version_warning
        );

        let v2_opencode = write_executable_script(
            tmp.path(),
            "fake-opencode-v2",
            r#"#!/bin/sh
read _line
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"opencode","version":"2.1.0"}}}'
"#,
        );
        let v2_probe = registry
            .probe_acp(&ProbeHarnessRequest {
                preset: Some("opencode".to_string()),
                command: Some(v2_opencode.to_string_lossy().to_string()),
                args: Some(vec!["acp".to_string()]),
                env: BTreeMap::new(),
            })
            .await
            .unwrap();
        assert!(v2_probe.available, "{:?}", v2_probe.message);
        assert_eq!(v2_probe.version.as_deref(), Some("2.1.0"));
        assert_eq!(v2_probe.agent_name.as_deref(), Some("opencode"));
        assert!(v2_probe.version_warning.is_none());
    }
}
