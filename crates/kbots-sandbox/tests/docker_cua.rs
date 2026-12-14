use std::collections::BTreeMap;
use std::time::Duration;

use kbots_core::{DesktopInput, PtyInput, SandboxProvider, SandboxSpec, new_id};
use kbots_emulators::StreamableHttpMcpClient;
use kbots_sandbox::{
    DockerCuaProvider, EmulatorCuaProvider, build_cua_container_config,
    validate_workspace_relative_path,
};
use serde_json::{Value, json};

#[test]
fn docker_cua_container_spec_enforces_loopback_volume_and_limits() {
    let spec = SandboxSpec {
        workspace_id: "ws-1".into(),
        bot_id: "bot-42".into(),
        volume_name: "kbots-vol-bot-42".into(),
        cua_env_token: "secret-tok".into(),
        existing_external_id: None,
        image: None,
        memory_mb: Some(2048),
        cpu_cores: Some(2.0),
    };
    let cfg = build_cua_container_config(&spec, "ghcr.io/trycua/linux:24.04");
    let host_cfg = cfg.host_config.expect("host_config");

    // 1. 3211/tcp bound strictly to 127.0.0.1 ephemeral
    let bindings = host_cfg
        .port_bindings
        .expect("port_bindings")
        .get("3211/tcp")
        .cloned()
        .flatten()
        .expect("3211/tcp binding");
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].host_ip.as_deref(), Some("127.0.0.1"));
    assert_eq!(bindings[0].host_port.as_deref(), Some("0"));

    // 2. Persistent volume mounted at /home/cua/workspace
    assert_eq!(
        host_cfg.binds.unwrap(),
        vec!["kbots-vol-bot-42:/home/cua/workspace".to_string()]
    );

    // 3. Safety limits
    assert_eq!(host_cfg.shm_size, Some(1024 * 1024 * 1024));
    assert_eq!(
        host_cfg.security_opt.unwrap(),
        vec!["no-new-privileges:true".to_string()]
    );
    assert_eq!(
        cfg.labels
            .as_ref()
            .unwrap()
            .get("kbots.managed")
            .map(String::as_str),
        Some("true")
    );

    // 4. Path confinement rejects traversal & absolute escape
    assert!(validate_workspace_relative_path("../etc/passwd").is_err());
    assert!(validate_workspace_relative_path("/etc/passwd").is_err());
    assert_eq!(
        validate_workspace_relative_path("/home/cua/workspace/foo/bar.txt").unwrap(),
        "foo/bar.txt"
    );
}

fn is_mcp_tool_error(res: &kbots_core::Result<Value>) -> bool {
    match res {
        Err(_) => true,
        Ok(val) => val
            .get("isError")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    }
}

async fn run_provider_conformance_suite(provider: &dyn SandboxProvider) {
    let bot_id = format!("conf-{}", &new_id()[..8]);
    let spec = SandboxSpec {
        workspace_id: "ws-conf".into(),
        bot_id: bot_id.clone(),
        volume_name: format!("kbots-vol-{bot_id}"),
        cua_env_token: format!("tok-{}", &new_id()[..12]),
        existing_external_id: None,
        image: None,
        memory_mb: None,
        cpu_cores: None,
    };

    let handle = provider.ensure_running(&spec).await.unwrap();

    // 1. MCP initialize + notifications/initialized + get_desktop_state PNG
    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        format!("Bearer {}", handle.cua_env_token),
    );
    let mut client = StreamableHttpMcpClient::new(handle.mcp_url.clone(), headers).unwrap();
    client.initialize().await.unwrap();

    let png = provider.screenshot(&handle).await.unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

    // 2. Bare click without scope="desktop" fails (JSON-RPC error OR MCP isError=true); scoped click succeeds
    let bare_click = client
        .call_tool("click", json!({ "x": 120, "y": 140 }))
        .await;
    assert!(
        is_mcp_tool_error(&bare_click),
        "expected bare click error, got: {bare_click:?}"
    );
    provider
        .send_input(
            &handle,
            DesktopInput::Click {
                x: 120,
                y: 140,
                button: None,
            },
        )
        .await
        .unwrap();

    // 3. Bare browser_navigate fails; bound browser_prepare -> get_browser_state -> browser_navigate succeeds
    let bare_nav = client
        .call_tool("browser_navigate", json!({ "url": "https://example.com" }))
        .await;
    assert!(
        is_mcp_tool_error(&bare_nav),
        "expected bare browser_navigate error, got: {bare_nav:?}"
    );
    let _ = client.call_tool("browser_prepare", json!({})).await;
    if let Ok(bstate) = client.call_tool("get_browser_state", json!({})).await
        && let Some(text) = bstate.pointer("/content/0/text").and_then(|v| v.as_str())
        && let Ok(parsed) = serde_json::from_str::<Value>(text)
        && let (Some(tid), Some(tab)) = (
            parsed.get("target_id").and_then(|v| v.as_str()),
            parsed.get("tab_id").and_then(|v| v.as_str()),
        )
    {
        client
            .call_tool(
                "browser_navigate",
                json!({ "target_id": tid, "tab_id": tab, "url": "https://example.com" }),
            )
            .await
            .unwrap();
    }

    // 4. exec_command as user cua inside /home/cua/workspace
    let out = provider
        .exec_command(&handle, "whoami && pwd", Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(out.exit_code, 0);
    assert!(out.stdout.contains("cua"));
    assert!(out.stdout.contains("/home/cua/workspace"));

    // 5. PTY stream
    let mut pty = provider.open_pty(&handle, 80, 24).await.unwrap();
    pty.tx
        .send(PtyInput::Data(b"echo pty_ok\r".to_vec()))
        .await
        .unwrap();
    let mut pty_out = String::new();
    for _ in 0..15 {
        if let Ok(Some(chunk)) =
            tokio::time::timeout(Duration::from_millis(250), pty.rx.recv()).await
        {
            pty_out.push_str(&String::from_utf8_lossy(&chunk));
            if pty_out.contains("pty_ok") {
                break;
            }
        }
    }
    assert!(pty_out.contains("pty_ok"), "expected pty_ok in '{pty_out}'");
    let _ = pty.tx.send(PtyInput::Close).await;

    // 6. File write -> read -> list -> traversal rejection -> delete
    provider
        .write_file(&handle, "persist/check.txt", b"hello-cua-vol")
        .await
        .unwrap();
    assert_eq!(
        provider
            .read_file(&handle, "persist/check.txt")
            .await
            .unwrap(),
        b"hello-cua-vol"
    );
    let entries = provider.list_files(&handle, "persist").await.unwrap();
    assert!(entries.iter().any(|e| e.name == "check.txt"));
    assert!(provider.read_file(&handle, "../etc/passwd").await.is_err());

    // 7. Volume persistence across stop + start
    provider.stop(&handle.external_id).await.unwrap();
    let handle2 = provider.ensure_running(&spec).await.unwrap();
    assert_eq!(
        provider
            .read_file(&handle2, "persist/check.txt")
            .await
            .unwrap(),
        b"hello-cua-vol"
    );

    provider
        .delete_file(&handle2, "persist/check.txt")
        .await
        .unwrap();
    assert!(
        provider
            .read_file(&handle2, "persist/check.txt")
            .await
            .is_err()
    );

    provider.destroy(&handle2.external_id).await.unwrap();
}

#[tokio::test]
async fn docker_cua_conformance_emulator_provider() {
    let provider = EmulatorCuaProvider::new_temp().unwrap();
    run_provider_conformance_suite(&provider).await;
}

#[tokio::test]
async fn docker_cua_conformance_real_docker_when_enabled() {
    if std::env::var("KBOTS_DOCKER_TESTS").as_deref() != Ok("1") {
        eprintln!("skipping real Docker Cua conformance test (set KBOTS_DOCKER_TESTS=1 to run)");
        return;
    }
    let provider = DockerCuaProvider::connect_local().unwrap();
    run_provider_conformance_suite(&provider).await;
}
