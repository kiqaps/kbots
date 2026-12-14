use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use kbots_core::{DesktopInput, PtyInput, SandboxProvider, SandboxSpec, new_id};
use kbots_emulators::StreamableHttpMcpClient;
use kbots_sandbox::{
    DockerCuaProvider, DockerDiscoveryEnv, DockerEndpoint, EmulatorCuaProvider,
    build_cua_container_config, discover_docker_endpoint, validate_workspace_relative_path,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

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

fn sample_spec() -> SandboxSpec {
    SandboxSpec {
        workspace_id: "ws-err".into(),
        bot_id: "bot-err".into(),
        volume_name: "kbots-vol-bot-err".into(),
        cua_env_token: "tok-err".into(),
        existing_external_id: None,
        image: None,
        memory_mb: None,
        cpu_cores: None,
    }
}

#[test]
fn docker_endpoint_discovery_supports_env_context_rootless_and_default() {
    let tmp = tempfile::tempdir().unwrap();
    let xdg_dir = tmp.path().join("xdg");
    let config_dir = tmp.path().join("docker-cfg");
    std::fs::create_dir_all(&xdg_dir).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();

    let default_sock = tmp.path().join("default-docker.sock");
    let rootless_sock = xdg_dir.join("docker.sock");
    let ctx_sock = tmp.path().join("colima.sock");

    // 1. No sockets anywhere -> clear actionable error listing checked paths
    let empty_env = DockerDiscoveryEnv {
        xdg_runtime_dir: Some(xdg_dir.clone()),
        default_unix_socket: Some(default_sock.clone()),
        ..Default::default()
    };
    let err = discover_docker_endpoint(&empty_env)
        .unwrap_err()
        .to_string();
    assert!(err.contains(&rootless_sock.display().to_string()), "{err}");
    assert!(err.contains(&default_sock.display().to_string()), "{err}");
    assert!(err.contains("emulator_cua"), "{err}");

    // 2. Default socket fallback
    std::fs::write(&default_sock, b"").unwrap();
    let ep = discover_docker_endpoint(&empty_env).unwrap();
    assert_eq!(
        ep,
        DockerEndpoint::Unix {
            path: default_sock.clone(),
            source: "default Docker socket".to_string(),
        }
    );

    // 3. Rootless socket ($XDG_RUNTIME_DIR/docker.sock) preferred over default socket
    std::fs::write(&rootless_sock, b"").unwrap();
    let ep = discover_docker_endpoint(&empty_env).unwrap();
    assert_eq!(
        ep,
        DockerEndpoint::Unix {
            path: rootless_sock.clone(),
            source: "rootless Docker socket ($XDG_RUNTIME_DIR/docker.sock)".to_string(),
        }
    );

    // 4. Active Docker CLI context (config.json -> contexts/meta/<sha256>/meta.json)
    let ctx_name = "colima";
    let ctx_hash = hex::encode(Sha256::digest(ctx_name.as_bytes()));
    let meta_dir = config_dir.join("contexts").join("meta").join(&ctx_hash);
    std::fs::create_dir_all(&meta_dir).unwrap();
    std::fs::write(
        config_dir.join("config.json"),
        serde_json::to_vec(&json!({ "currentContext": ctx_name })).unwrap(),
    )
    .unwrap();
    std::fs::write(
        meta_dir.join("meta.json"),
        serde_json::to_vec(&json!({
            "Name": ctx_name,
            "Endpoints": {
                "docker": {
                    "Host": format!("unix://{}", ctx_sock.display())
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let ctx_env = DockerDiscoveryEnv {
        docker_config_dir: Some(config_dir.clone()),
        xdg_runtime_dir: Some(xdg_dir.clone()),
        default_unix_socket: Some(default_sock.clone()),
        ..Default::default()
    };
    let ep = discover_docker_endpoint(&ctx_env).unwrap();
    assert_eq!(
        ep,
        DockerEndpoint::Unix {
            path: ctx_sock.clone(),
            source: "Docker CLI context 'colima'".to_string(),
        }
    );

    // 5. DOCKER_HOST (TCP/HTTP and Unix) overrides context & sockets
    let tcp_env = DockerDiscoveryEnv {
        docker_host: Some("tcp://127.0.0.1:2375".to_string()),
        ..ctx_env.clone()
    };
    let ep = discover_docker_endpoint(&tcp_env).unwrap();
    assert_eq!(
        ep,
        DockerEndpoint::Http {
            url: "tcp://127.0.0.1:2375".to_string(),
            source: "DOCKER_HOST".to_string(),
        }
    );

    // 6. Unsupported scheme in DOCKER_HOST gives actionable error
    let bad_env = DockerDiscoveryEnv {
        docker_host: Some("ssh://user@example.com".to_string()),
        ..ctx_env
    };
    let err = discover_docker_endpoint(&bad_env).unwrap_err().to_string();
    assert!(err.contains("ssh://user@example.com"), "{err}");
    assert!(err.contains("DOCKER_HOST"), "{err}");
    assert!(err.contains("emulator_cua"), "{err}");
}

#[tokio::test]
async fn docker_cua_unreachable_tcp_formats_connection_refused_without_raw_hyper_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let url = format!("tcp://127.0.0.1:{port}");
    let provider = DockerCuaProvider::connect_endpoint(DockerEndpoint::Http {
        url: url.clone(),
        source: "DOCKER_HOST".to_string(),
    })
    .unwrap();

    let err = provider
        .ensure_running(&sample_spec())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        !err.contains("Error in the hyper legacy client"),
        "raw hyper error leaked: {err}"
    );
    assert!(err.contains(&url), "endpoint missing in error: {err}");
    assert!(
        err.to_ascii_lowercase().contains("connection refused"),
        "root OS cause missing in error: {err}"
    );
    assert!(
        err.contains("emulator_cua"),
        "remediation hint missing in error: {err}"
    );

    let probe = DockerCuaProvider::probe_system_with_env(&DockerDiscoveryEnv {
        docker_host: Some(url.clone()),
        ..Default::default()
    })
    .await;
    assert!(!probe.docker_available);
    assert_eq!(probe.docker_endpoint.as_deref(), Some(url.as_str()));
    let probe_msg = probe.message.unwrap_or_default();
    assert!(
        !probe_msg.contains("Error in the hyper legacy client"),
        "raw hyper error leaked in probe: {probe_msg}"
    );
    assert!(
        probe_msg
            .to_ascii_lowercase()
            .contains("connection refused"),
        "root OS cause missing in probe: {probe_msg}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn docker_cua_stale_and_unreadable_unix_sockets_report_root_os_errors() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    let tmp = tempfile::tempdir().unwrap();

    // 1. Stale socket file left on disk after daemon stopped -> Connection refused
    let stale_path = tmp.path().join("stale.sock");
    {
        let _listener = UnixListener::bind(&stale_path).unwrap();
    }
    assert!(stale_path.exists());

    let provider = DockerCuaProvider::connect_endpoint(DockerEndpoint::Unix {
        path: stale_path.clone(),
        source: "default Docker socket".to_string(),
    })
    .unwrap();

    let err = provider
        .ensure_running(&sample_spec())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        !err.contains("Error in the hyper legacy client"),
        "raw hyper error leaked: {err}"
    );
    assert!(
        err.contains(&format!("unix://{}", stale_path.display())),
        "socket path missing: {err}"
    );
    assert!(
        err.to_ascii_lowercase().contains("connection refused"),
        "expected Connection refused, got: {err}"
    );

    // 2. Socket with mode 0000 -> Permission denied (skip assertion if running as root)
    let denied_path = tmp.path().join("denied.sock");
    let _live_listener = UnixListener::bind(&denied_path).unwrap();
    std::fs::set_permissions(&denied_path, std::fs::Permissions::from_mode(0o000)).unwrap();

    if unsafe { libc::geteuid() } != 0 {
        let denied_provider = DockerCuaProvider::connect_endpoint(DockerEndpoint::Unix {
            path: denied_path.clone(),
            source: "default Docker socket".to_string(),
        })
        .unwrap();
        let err = denied_provider
            .ensure_running(&sample_spec())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            !err.contains("Error in the hyper legacy client"),
            "raw hyper error leaked: {err}"
        );
        assert!(
            err.to_ascii_lowercase().contains("permission denied"),
            "expected Permission denied, got: {err}"
        );
        assert!(err.contains("docker"), "expected docker group hint: {err}");
    }
    let _ = std::fs::set_permissions(&denied_path, std::fs::Permissions::from_mode(0o600));
}

async fn spawn_mock_docker_http<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
where
    F: Fn(&str, &str) -> (u16, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);

    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let handler = handler.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");
                let (status, body) = handler(method, path);
                let reason = match status {
                    200 => "OK",
                    201 => "Created",
                    404 => "Not Found",
                    500 => "Internal Server Error",
                    _ => "Error",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    (format!("http://127.0.0.1:{}", addr.port()), handle)
}

#[tokio::test]
async fn docker_cua_ensure_running_does_not_swallow_create_volume_or_inspect_errors() {
    // Case A: create_volume fails with HTTP 500 -> must NOT be swallowed
    let (url_a, srv_a) = spawn_mock_docker_http(|method, path| {
        if path.ends_with("/_ping") {
            (200, "OK".to_string())
        } else if method == "POST" && path.contains("/volumes/create") {
            (
                500,
                json!({ "message": "volume driver failed" }).to_string(),
            )
        } else {
            (500, json!({ "message": "unexpected request" }).to_string())
        }
    })
    .await;

    let provider_a = DockerCuaProvider::connect_endpoint(DockerEndpoint::Http {
        url: url_a,
        source: "DOCKER_HOST".to_string(),
    })
    .unwrap();
    let err_a = provider_a
        .ensure_running(&sample_spec())
        .await
        .unwrap_err()
        .to_string();
    assert!(err_a.contains("create_volume"), "{err_a}");
    assert!(err_a.contains("volume driver failed"), "{err_a}");
    srv_a.abort();

    let volume_ok = json!({
        "Name": "kbots-vol-bot-err",
        "Driver": "local",
        "Mountpoint": "/var/lib/docker/volumes/kbots-vol-bot-err/_data",
        "Labels": {},
        "Scope": "local",
        "Options": {}
    })
    .to_string();

    // Case B: inspect_container fails with HTTP 500 -> must NOT fall through to create_container
    let create_calls = Arc::new(AtomicUsize::new(0));
    let create_calls_ref = create_calls.clone();
    let vol_b = volume_ok.clone();
    let (url_b, srv_b) = spawn_mock_docker_http(move |method, path| {
        if path.ends_with("/_ping") {
            (200, "OK".to_string())
        } else if method == "POST" && path.contains("/volumes/create") {
            (201, vol_b.clone())
        } else if method == "GET" && path.contains("/containers/") && path.ends_with("/json") {
            (
                500,
                json!({ "message": "daemon storage error" }).to_string(),
            )
        } else if method == "POST" && path.contains("/containers/create") {
            create_calls_ref.fetch_add(1, Ordering::SeqCst);
            (
                500,
                json!({ "message": "should not be called" }).to_string(),
            )
        } else {
            (404, json!({ "message": "not found" }).to_string())
        }
    })
    .await;

    let provider_b = DockerCuaProvider::connect_endpoint(DockerEndpoint::Http {
        url: url_b,
        source: "DOCKER_HOST".to_string(),
    })
    .unwrap();
    let err_b = provider_b
        .ensure_running(&sample_spec())
        .await
        .unwrap_err()
        .to_string();
    assert!(err_b.contains("inspect_container"), "{err_b}");
    assert!(err_b.contains("daemon storage error"), "{err_b}");
    assert_eq!(
        create_calls.load(Ordering::SeqCst),
        0,
        "create_container must not be called when inspect_container returns non-404"
    );
    srv_b.abort();

    // Case C: inspect_container returns 404 -> proceeds to create_container -> 404 image not found returns pull guidance
    let vol_c = volume_ok;
    let (url_c, srv_c) = spawn_mock_docker_http(move |method, path| {
        if path.ends_with("/_ping") {
            (200, "OK".to_string())
        } else if method == "POST" && path.contains("/volumes/create") {
            (201, vol_c.clone())
        } else if method == "GET" && path.contains("/containers/") {
            (404, json!({ "message": "No such container" }).to_string())
        } else if method == "GET" && path.contains("/images/") {
            (404, json!({ "message": "No such image" }).to_string())
        } else if method == "POST" && path.contains("/containers/create") {
            (
                404,
                json!({ "message": "No such image: ghcr.io/trycua/linux:24.04" }).to_string(),
            )
        } else {
            (404, json!({ "message": "not found" }).to_string())
        }
    })
    .await;

    let provider_c = DockerCuaProvider::connect_endpoint(DockerEndpoint::Http {
        url: url_c,
        source: "DOCKER_HOST".to_string(),
    })
    .unwrap();
    let err_c = provider_c
        .ensure_running(&sample_spec())
        .await
        .unwrap_err()
        .to_string();
    assert!(err_c.contains("docker pull"), "{err_c}");
    assert!(err_c.contains("ghcr.io/trycua/linux:24.04"), "{err_c}");
    srv_c.abort();
}
