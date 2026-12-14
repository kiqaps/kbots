use std::collections::BTreeMap;

use base64::Engine;
use kbots_core::PtyInput;
use kbots_emulators::cua_sandbox::EmulatorCuaSandbox;
use kbots_emulators::mcp_client::StreamableHttpMcpClient;
use serde_json::{Value, json};

#[tokio::test]
async fn cua_sandbox_health_auth_contract_and_deterministic_screenshots() {
    let sb = EmulatorCuaSandbox::spawn("secret-cua-token").await.unwrap();
    let http = reqwest::Client::new();

    // 1. GET /health returns 204 No Content unauthenticated
    let health_resp = http
        .get(format!("{}/health", sb.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(health_resp.status().as_u16(), 204);

    // 2. POST /mcp rejects missing or invalid Bearer token
    let unauth = http
        .post(sb.mcp_url())
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    // 3. POST /mcp enforces notifications/initialized before tools/call
    let init_raw = http
        .post(sb.mcp_url())
        .header("Authorization", "Bearer secret-cua-token")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(init_raw.status().as_u16(), 200);
    let sid = init_raw
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let premature = http
        .post(sb.mcp_url())
        .header("Authorization", "Bearer secret-cua-token")
        .header("Mcp-Session-Id", &sid)
        .header("MCP-Protocol-Version", "2025-06-18")
        .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(premature.status().as_u16(), 400);

    // 4. Full spec-compliant MCP client works
    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        "Bearer secret-cua-token".to_string(),
    );
    let mut client = StreamableHttpMcpClient::new(sb.mcp_url(), headers).unwrap();
    client.initialize().await.unwrap();
    let tools = client.list_tools().await.unwrap();
    assert!(tools.iter().any(|t| t["name"] == "get_desktop_state"));

    // 5. Repeated get_desktop_state with no action produces byte-identical PNGs
    let state1 = client
        .call_tool("get_desktop_state", json!({}))
        .await
        .unwrap();
    let state2 = client
        .call_tool("get_desktop_state", json!({}))
        .await
        .unwrap();
    let png1_b64 = state1["content"][0]["data"].as_str().unwrap();
    let png2_b64 = state2["content"][0]["data"].as_str().unwrap();
    assert_eq!(png1_b64, png2_b64);
    let png1_bytes = base64::engine::general_purpose::STANDARD
        .decode(png1_b64)
        .unwrap();
    assert!(png1_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

    // 6. Bare click without scope="desktop" is rejected with desktop_coordinate_scope_required
    let bad_click = client
        .call_tool("click", json!({ "x": 100, "y": 200 }))
        .await;
    assert!(bad_click.is_err());
    assert!(
        bad_click
            .unwrap_err()
            .to_string()
            .contains("desktop_coordinate_scope_required")
    );

    // Scoped click succeeds
    client
        .call_tool("click", json!({ "x": 100, "y": 200, "scope": "desktop" }))
        .await
        .unwrap();

    // 7. Bare browser_navigate without browser_prepare / target_id / tab_id is rejected
    let bad_nav = client
        .call_tool("browser_navigate", json!({ "url": "https://kbots.dev" }))
        .await;
    assert!(bad_nav.is_err());

    // Bound browser sequence succeeds and deterministically mutates screenshot
    client
        .call_tool("browser_prepare", json!({}))
        .await
        .unwrap();
    let bstate = client
        .call_tool("get_browser_state", json!({}))
        .await
        .unwrap();
    let parsed: Value =
        serde_json::from_str(bstate["content"][0]["text"].as_str().unwrap()).unwrap();
    let target_id = parsed["target_id"].as_str().unwrap();
    let tab_id = parsed["tab_id"].as_str().unwrap();

    // Missing tab_id still fails
    assert!(
        client
            .call_tool(
                "browser_navigate",
                json!({ "url": "https://kbots.dev", "target_id": target_id })
            )
            .await
            .is_err()
    );

    // Full bound navigate succeeds
    client
        .call_tool(
            "browser_navigate",
            json!({ "url": "https://kbots.dev", "target_id": target_id, "tab_id": tab_id }),
        )
        .await
        .unwrap();

    let state3 = client
        .call_tool("get_desktop_state", json!({}))
        .await
        .unwrap();
    let png3_b64 = state3["content"][0]["data"].as_str().unwrap();
    assert_ne!(png1_b64, png3_b64);

    // Inspector UI responds cleanly
    let ui_html = http
        .get(sb.ui_url())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(ui_html.contains("https://kbots.dev"));

    sb.shutdown();
}

#[tokio::test]
async fn cua_sandbox_files_confinement_and_simulated_shell_pty() {
    let sb = EmulatorCuaSandbox::spawn("tok").await.unwrap();

    // File CRUD inside workspace
    sb.inner
        .write_file("notes/hello.txt", b"hello kbots")
        .unwrap();
    let data = sb.inner.read_file("notes/hello.txt").unwrap();
    assert_eq!(data, b"hello kbots");
    let list = sb.inner.list_files("notes").unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "hello.txt");

    // Path traversal rejected
    assert!(sb.inner.read_file("../etc/passwd").is_err());
    assert!(sb.inner.write_file("../../escape.txt", b"no").is_err());
    assert!(sb.inner.read_file("/etc/passwd").is_err());

    // Symlink escape rejected
    #[cfg(unix)]
    {
        let link_path = sb.inner.workspace_root.join("bad_link");
        std::os::unix::fs::symlink("/etc/passwd", &link_path).unwrap();
        assert!(sb.inner.read_file("bad_link").is_err());
    }

    // Simulated shell operates inside tempdir only
    let out = sb
        .inner
        .exec_simulated_shell("echo hi > sh.txt && cat sh.txt");
    assert_eq!(out.exit_code, 0);
    assert_eq!(out.stdout, "hi\n");

    let esc = sb.inner.exec_simulated_shell("cat /etc/passwd");
    assert_ne!(esc.exit_code, 0);

    // Delete file
    sb.inner.delete_file("notes/hello.txt").unwrap();
    assert!(sb.inner.read_file("notes/hello.txt").is_err());

    // Simulated PTY streams command output
    let mut pty = sb.inner.open_simulated_pty();
    let prompt = pty.rx.recv().await.unwrap();
    assert!(String::from_utf8_lossy(&prompt).contains("cua@kbots-sandbox"));
    pty.tx
        .send(PtyInput::Data(b"pwd\r".to_vec()))
        .await
        .unwrap();
    let mut collected = String::new();
    for _ in 0..8 {
        if let Ok(Some(chunk)) =
            tokio::time::timeout(std::time::Duration::from_millis(200), pty.rx.recv()).await
        {
            collected.push_str(&String::from_utf8_lossy(&chunk));
            if collected.contains("/home/cua/workspace") {
                break;
            }
        }
    }
    assert!(collected.contains("/home/cua/workspace"));
    let _ = pty.tx.send(PtyInput::Close).await;

    sb.shutdown();
}
