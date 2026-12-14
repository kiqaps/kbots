use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use bollard::Docker;
use bollard::container::{
    Config as ContainerConfig, CreateContainerOptions, ListContainersOptions,
    RemoveContainerOptions, StartContainerOptions, StopContainerOptions,
};
use bollard::exec::{CreateExecOptions, ResizeExecOptions, StartExecOptions, StartExecResults};
use bollard::models::{HostConfig, PortBinding};
use bollard::volume::CreateVolumeOptions;
use futures::StreamExt;
use kbots_core::{
    CoreError, DEFAULT_CUA_IMAGE_AMD64, DEFAULT_CUA_IMAGE_ARM64, DEFAULT_CUA_PORT,
    DEFAULT_CUA_WORKSPACE_DIR, DesktopInput, ExecOutput, FileEntry, PtyInput, PtyStream, Result,
    SandboxHandle, SandboxHealth, SandboxKind, SandboxProvider, SandboxSpec, SandboxState,
};
use kbots_emulators::StreamableHttpMcpClient;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use utoipa::ToSchema;

const MAX_SANDBOX_FILE_BYTES: usize = 10 * 1024 * 1024; // 10 MiB
const CUA_IMAGE_TAG: &str = "ghcr.io/trycua/linux:24.04";

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SandboxSystemProbe {
    pub docker_available: bool,
    pub docker_version: Option<String>,
    pub cua_image_present: bool,
    pub default_image: String,
    pub emulator_available: bool,
    pub message: Option<String>,
}

pub fn default_pinned_cua_image() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        DEFAULT_CUA_IMAGE_ARM64
    } else {
        DEFAULT_CUA_IMAGE_AMD64
    }
}

/// Pure, unit-testable container spec builder enforcing all ADR-004 / SPEC-003 security invariants:
/// - `3211/tcp` bound strictly to `127.0.0.1` ephemeral port (never `0.0.0.0`)
/// - Persistent volume mounted at `/home/cua/workspace`
/// - `ShmSize = 1 GiB`, `no-new-privileges:true`, optional memory/CPU caps
/// - Labels `kbots.managed=true`, `kbots.workspace_id`, `kbots.bot_id`
pub fn build_cua_container_config(spec: &SandboxSpec, image: &str) -> ContainerConfig<String> {
    let mut labels = HashMap::new();
    labels.insert("kbots.managed".to_string(), "true".to_string());
    labels.insert("kbots.workspace_id".to_string(), spec.workspace_id.clone());
    labels.insert("kbots.bot_id".to_string(), spec.bot_id.clone());

    let port_key = format!("{DEFAULT_CUA_PORT}/tcp");
    let mut exposed_ports = HashMap::new();
    exposed_ports.insert(port_key.clone(), HashMap::new());

    let mut port_bindings = HashMap::new();
    port_bindings.insert(
        port_key,
        Some(vec![PortBinding {
            host_ip: Some("127.0.0.1".to_string()),
            host_port: Some("0".to_string()),
        }]),
    );

    let host_config = HostConfig {
        binds: Some(vec![format!(
            "{}:{DEFAULT_CUA_WORKSPACE_DIR}",
            spec.volume_name
        )]),
        port_bindings: Some(port_bindings),
        shm_size: Some(1024 * 1024 * 1024), // 1 GiB
        memory: spec.memory_mb.map(|mb| (mb * 1024 * 1024) as i64),
        nano_cpus: spec.cpu_cores.map(|c| (c * 1_000_000_000.0) as i64),
        security_opt: Some(vec!["no-new-privileges:true".to_string()]),
        ..Default::default()
    };

    ContainerConfig {
        image: Some(image.to_string()),
        env: Some(vec![format!("CUA_ENV_TOKEN={}", spec.cua_env_token)]),
        labels: Some(labels),
        exposed_ports: Some(exposed_ports),
        host_config: Some(host_config),
        ..Default::default()
    }
}

pub fn validate_workspace_relative_path(path: &str) -> Result<String> {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == "/"
        || trimmed == DEFAULT_CUA_WORKSPACE_DIR
    {
        return Ok(String::new());
    }
    let stripped = trimmed
        .strip_prefix(&format!("{DEFAULT_CUA_WORKSPACE_DIR}/"))
        .or_else(|| trimmed.strip_prefix(DEFAULT_CUA_WORKSPACE_DIR))
        .unwrap_or(trimmed);
    if stripped.starts_with('/') {
        return Err(CoreError::Forbidden(format!(
            "path '{path}' escapes {DEFAULT_CUA_WORKSPACE_DIR}"
        )));
    }
    let mut clean_parts = Vec::new();
    for part in stripped.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                return Err(CoreError::Forbidden(format!(
                    "path traversal rejected for '{path}'"
                )));
            }
            seg => clean_parts.push(seg),
        }
    }
    Ok(clean_parts.join("/"))
}

pub struct DockerCuaProvider {
    docker: Docker,
    http: reqwest::Client,
}

impl DockerCuaProvider {
    pub fn connect_local() -> Result<Self> {
        let docker = Docker::connect_with_local_defaults()
            .map_err(|e| CoreError::Sandbox(format!("failed to connect to Docker daemon: {e}")))?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| CoreError::Sandbox(format!("failed to build HTTP client: {e}")))?;
        Ok(Self { docker, http })
    }

    pub async fn probe_system() -> SandboxSystemProbe {
        let default_image = std::env::var("KBOTS_CUA_IMAGE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default_pinned_cua_image().to_string());

        let Ok(docker) = Docker::connect_with_local_defaults() else {
            return SandboxSystemProbe {
                docker_available: false,
                docker_version: None,
                cua_image_present: false,
                default_image,
                emulator_available: true,
                message: Some("Docker daemon not reachable".to_string()),
            };
        };

        let ver = match docker.version().await {
            Ok(v) => v.version,
            Err(e) => {
                return SandboxSystemProbe {
                    docker_available: false,
                    docker_version: None,
                    cua_image_present: false,
                    default_image,
                    emulator_available: true,
                    message: Some(format!("Docker daemon unavailable: {e}")),
                };
            }
        };

        let img_present = docker.inspect_image(&default_image).await.is_ok()
            || docker.inspect_image(CUA_IMAGE_TAG).await.is_ok();

        SandboxSystemProbe {
            docker_available: true,
            docker_version: ver,
            cua_image_present: img_present,
            default_image,
            emulator_available: true,
            message: Some(if img_present {
                "Docker daemon and Cua image ready".to_string()
            } else {
                format!("Docker daemon ready; pull {CUA_IMAGE_TAG} to launch real sandboxes")
            }),
        }
    }

    async fn resolve_image(&self, spec: &SandboxSpec) -> String {
        if let Some(img) = &spec.image
            && !img.trim().is_empty()
        {
            return img.trim().to_string();
        }
        if let Ok(env_img) = std::env::var("KBOTS_CUA_IMAGE")
            && !env_img.trim().is_empty()
        {
            return env_img.trim().to_string();
        }
        let pinned = default_pinned_cua_image();
        if self.docker.inspect_image(pinned).await.is_ok() {
            return pinned.to_string();
        }
        if self.docker.inspect_image(CUA_IMAGE_TAG).await.is_ok() {
            return CUA_IMAGE_TAG.to_string();
        }
        pinned.to_string()
    }

    async fn resolve_host_port(&self, container_id: &str) -> Result<u16> {
        let info = self
            .docker
            .inspect_container(container_id, None)
            .await
            .map_err(|e| CoreError::Sandbox(format!("inspect container failed: {e}")))?;
        let port_key = format!("{DEFAULT_CUA_PORT}/tcp");
        let port_str = info
            .network_settings
            .and_then(|ns| ns.ports)
            .and_then(|mut ports| ports.remove(&port_key))
            .flatten()
            .and_then(|bindings| bindings.into_iter().next())
            .and_then(|b| b.host_port)
            .ok_or_else(|| {
                CoreError::Sandbox(format!(
                    "container '{container_id}' has no mapped host port for {port_key}"
                ))
            })?;
        port_str
            .parse::<u16>()
            .map_err(|e| CoreError::Sandbox(format!("invalid mapped port '{port_str}': {e}")))
    }

    async fn ensure_workspace_ownership(&self, container_id: &str) -> Result<()> {
        let exec = self
            .docker
            .create_exec(
                container_id,
                CreateExecOptions {
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    user: Some("root"),
                    cmd: Some(vec![
                        "sh",
                        "-c",
                        "mkdir -p /home/cua/workspace && chown -R cua:cua /home/cua/workspace",
                    ]),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| CoreError::Sandbox(format!("create chown exec failed: {e}")))?;

        if let StartExecResults::Attached { mut output, .. } = self
            .docker
            .start_exec(&exec.id, None::<StartExecOptions>)
            .await
            .map_err(|e| CoreError::Sandbox(format!("start chown exec failed: {e}")))?
        {
            while output.next().await.is_some() {}
        }
        Ok(())
    }

    async fn wait_for_cua_ready(&self, port: u16, token: &str) -> Result<()> {
        let health_url = format!("http://127.0.0.1:{port}/health");
        let mcp_url = format!("http://127.0.0.1:{port}/mcp");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);

        // 1. Wait for GET /health -> 204 No Content
        loop {
            if let Ok(resp) = self.http.get(&health_url).send().await
                && (resp.status().as_u16() == 204 || resp.status().is_success())
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(CoreError::Timeout(format!(
                    "timed out waiting for cua-spacesd health at {health_url}"
                )));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        // 2. Verify Streamable-HTTP MCP initialize + notifications/initialized
        loop {
            let mut headers = BTreeMap::new();
            headers.insert("Authorization".to_string(), format!("Bearer {token}"));
            if let Ok(mut client) = StreamableHttpMcpClient::new(mcp_url.clone(), headers)
                && client.initialize().await.is_ok()
            {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(CoreError::Timeout(format!(
                    "timed out waiting for cua-spacesd MCP readiness at {mcp_url}"
                )));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn run_exec(
        &self,
        container_id: &str,
        user: &str,
        workdir: &str,
        cmd: Vec<String>,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        let exec = self
            .docker
            .create_exec(
                container_id,
                CreateExecOptions {
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    user: Some(user.to_string()),
                    working_dir: Some(workdir.to_string()),
                    cmd: Some(cmd),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| CoreError::Sandbox(format!("create_exec failed: {e}")))?;

        let exec_id = exec.id.clone();
        let docker = self.docker.clone();

        let fut = async move {
            let mut stdout = String::new();
            let mut stderr = String::new();
            if let StartExecResults::Attached { mut output, .. } = docker
                .start_exec(&exec_id, None::<StartExecOptions>)
                .await
                .map_err(|e| CoreError::Sandbox(format!("start_exec failed: {e}")))?
            {
                while let Some(chunk) = output.next().await {
                    match chunk {
                        Ok(bollard::container::LogOutput::StdOut { message }) => {
                            stdout.push_str(&String::from_utf8_lossy(&message));
                        }
                        Ok(bollard::container::LogOutput::StdErr { message }) => {
                            stderr.push_str(&String::from_utf8_lossy(&message));
                        }
                        Ok(bollard::container::LogOutput::Console { message }) => {
                            stdout.push_str(&String::from_utf8_lossy(&message));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            return Err(CoreError::Sandbox(format!(
                                "exec output stream error: {e}"
                            )));
                        }
                    }
                }
            }
            let inspect = docker
                .inspect_exec(&exec_id)
                .await
                .map_err(|e| CoreError::Sandbox(format!("inspect_exec failed: {e}")))?;
            let exit_code = inspect.exit_code.unwrap_or(0) as i32;
            Ok(ExecOutput {
                exit_code,
                stdout,
                stderr,
            })
        };

        tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| CoreError::Timeout("container exec timed out".to_string()))?
    }

    async fn mcp_client(&self, handle: &SandboxHandle) -> Result<StreamableHttpMcpClient> {
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".to_string(),
            format!("Bearer {}", handle.cua_env_token),
        );
        let mut client = StreamableHttpMcpClient::new(handle.mcp_url.clone(), headers)?;
        client.initialize().await?;
        Ok(client)
    }

    /// Lists all `kbots.managed=true` containers (useful for orphan reconciliation on boot).
    pub async fn list_managed_containers(&self) -> Result<Vec<String>> {
        let mut filters = HashMap::new();
        filters.insert("label", vec!["kbots.managed=true"]);
        let list = self
            .docker
            .list_containers(Some(ListContainersOptions {
                all: true,
                filters,
                ..Default::default()
            }))
            .await
            .map_err(|e| CoreError::Sandbox(format!("list_containers failed: {e}")))?;
        Ok(list.into_iter().filter_map(|c| c.id).collect())
    }
}

#[async_trait]
impl SandboxProvider for DockerCuaProvider {
    fn kind(&self) -> SandboxKind {
        SandboxKind::DockerCua
    }

    async fn ensure_running(&self, spec: &SandboxSpec) -> Result<SandboxHandle> {
        let container_name = format!("kbots-sandbox-{}", spec.bot_id);

        // Ensure persistent named volume exists
        let _ = self
            .docker
            .create_volume(CreateVolumeOptions {
                name: spec.volume_name.as_str(),
                ..Default::default()
            })
            .await;

        let container_id = match self.docker.inspect_container(&container_name, None).await {
            Ok(info) => {
                let id = info.id.unwrap_or_else(|| container_name.clone());
                let state = info.state.unwrap_or_default();
                if state.paused.unwrap_or(false) {
                    self.docker
                        .unpause_container(&id)
                        .await
                        .map_err(|e| CoreError::Sandbox(format!("unpause failed: {e}")))?;
                } else if !state.running.unwrap_or(false) {
                    self.docker
                        .start_container(&id, None::<StartContainerOptions<String>>)
                        .await
                        .map_err(|e| CoreError::Sandbox(format!("start failed: {e}")))?;
                }
                id
            }
            Err(_) => {
                let image = self.resolve_image(spec).await;
                let config = build_cua_container_config(spec, &image);
                let created = self
                    .docker
                    .create_container(
                        Some(CreateContainerOptions {
                            name: container_name.as_str(),
                            platform: None,
                        }),
                        config,
                    )
                    .await
                    .map_err(|e| CoreError::Sandbox(format!("create_container failed: {e}")))?;
                self.docker
                    .start_container(&created.id, None::<StartContainerOptions<String>>)
                    .await
                    .map_err(|e| CoreError::Sandbox(format!("start_container failed: {e}")))?;
                created.id
            }
        };

        // Ensure /home/cua/workspace is writable by user `cua`
        self.ensure_workspace_ownership(&container_id).await?;

        let host_port = self.resolve_host_port(&container_id).await?;
        self.wait_for_cua_ready(host_port, &spec.cua_env_token)
            .await?;

        Ok(SandboxHandle {
            provider: SandboxKind::DockerCua,
            external_id: container_id,
            volume_name: spec.volume_name.clone(),
            mcp_url: format!("http://127.0.0.1:{host_port}/mcp"),
            cua_env_token: spec.cua_env_token.clone(),
            state: SandboxState::Running,
        })
    }

    async fn stop(&self, external_id: &str) -> Result<()> {
        let _ = self
            .docker
            .stop_container(external_id, Some(StopContainerOptions { t: 5 }))
            .await;
        Ok(())
    }

    async fn pause(&self, external_id: &str) -> Result<()> {
        let _ = self.docker.pause_container(external_id).await;
        Ok(())
    }

    async fn destroy(&self, external_id: &str) -> Result<()> {
        let _ = self
            .docker
            .remove_container(
                external_id,
                Some(RemoveContainerOptions {
                    force: true,
                    ..Default::default()
                }),
            )
            .await;
        Ok(())
    }

    async fn health(&self, external_id: &str) -> Result<SandboxHealth> {
        match self.docker.inspect_container(external_id, None).await {
            Ok(info) => {
                let st = info.state.unwrap_or_default();
                let state = if st.paused.unwrap_or(false) {
                    SandboxState::Paused
                } else if st.running.unwrap_or(false) {
                    SandboxState::Running
                } else {
                    SandboxState::Stopped
                };
                Ok(SandboxHealth {
                    healthy: state == SandboxState::Running,
                    state,
                    message: None,
                })
            }
            Err(e) => Ok(SandboxHealth {
                healthy: false,
                state: SandboxState::Stopped,
                message: Some(e.to_string()),
            }),
        }
    }

    async fn screenshot(&self, handle: &SandboxHandle) -> Result<Vec<u8>> {
        let mut client = self.mcp_client(handle).await?;
        let res = client.call_tool("get_desktop_state", json!({})).await?;
        if let Some(arr) = res.get("content").and_then(|v| v.as_array()) {
            for item in arr {
                if item.get("type").and_then(|v| v.as_str()) == Some("image")
                    && let Some(b64) = item.get("data").and_then(|v| v.as_str())
                {
                    return base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| {
                            CoreError::Sandbox(format!("invalid screenshot base64: {e}"))
                        });
                }
            }
        }
        Err(CoreError::Sandbox(
            "get_desktop_state did not return an image content block".to_string(),
        ))
    }

    async fn send_input(&self, handle: &SandboxHandle, input: DesktopInput) -> Result<()> {
        let mut client = self.mcp_client(handle).await?;
        match input {
            DesktopInput::Click { x, y, .. } => {
                client
                    .call_tool("click", json!({ "x": x, "y": y, "scope": "desktop" }))
                    .await?;
            }
            DesktopInput::DoubleClick { x, y } => {
                client
                    .call_tool(
                        "double_click",
                        json!({ "x": x, "y": y, "scope": "desktop" }),
                    )
                    .await?;
            }
            DesktopInput::RightClick { x, y } => {
                client
                    .call_tool("right_click", json!({ "x": x, "y": y, "scope": "desktop" }))
                    .await?;
            }
            DesktopInput::TypeText { text } => {
                client
                    .call_tool("type_text", json!({ "text": text }))
                    .await?;
            }
            DesktopInput::PressKey { key } => {
                client.call_tool("press_key", json!({ "key": key })).await?;
            }
        }
        Ok(())
    }

    async fn exec_command(
        &self,
        handle: &SandboxHandle,
        cmd: &str,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        self.run_exec(
            &handle.external_id,
            "cua",
            DEFAULT_CUA_WORKSPACE_DIR,
            vec!["bash".into(), "-lc".into(), cmd.to_string()],
            timeout,
        )
        .await
    }

    async fn list_files(&self, handle: &SandboxHandle, path: &str) -> Result<Vec<FileEntry>> {
        let rel = validate_workspace_relative_path(path)?;
        let py = r#"
import os, sys, json
root = os.path.realpath("/home/cua/workspace")
rel = sys.argv[1]
target = os.path.realpath(os.path.join(root, rel)) if rel else root
if target != root and not target.startswith(root + os.sep):
    sys.stderr.write("ESCAPE")
    sys.exit(43)
if not os.path.isdir(target):
    sys.stderr.write("NOT_FOUND")
    sys.exit(44)
out = []
for name in sorted(os.listdir(target)):
    full = os.path.join(target, name)
    real = os.path.realpath(full)
    if real != root and not real.startswith(root + os.sep):
        continue
    st = os.stat(full)
    out.append({
        "name": name,
        "path": os.path.relpath(full, root),
        "is_dir": os.path.isdir(full),
        "size": 0 if os.path.isdir(full) else st.st_size,
        "modified_at": None
    })
print(json.dumps(out))
"#;
        let out = self
            .run_exec(
                &handle.external_id,
                "cua",
                DEFAULT_CUA_WORKSPACE_DIR,
                vec!["python3".into(), "-c".into(), py.into(), rel],
                Duration::from_secs(15),
            )
            .await?;
        match out.exit_code {
            0 => serde_json::from_str::<Vec<FileEntry>>(&out.stdout)
                .map_err(|e| CoreError::Sandbox(format!("parse list_files output failed: {e}"))),
            43 => Err(CoreError::Forbidden(format!(
                "path '{path}' escapes {DEFAULT_CUA_WORKSPACE_DIR}"
            ))),
            44 => Err(CoreError::NotFound(format!("path not found: '{path}'"))),
            _ => Err(CoreError::Sandbox(format!(
                "list_files failed: {}",
                out.stderr
            ))),
        }
    }

    async fn read_file(&self, handle: &SandboxHandle, path: &str) -> Result<Vec<u8>> {
        let rel = validate_workspace_relative_path(path)?;
        if rel.is_empty() {
            return Err(CoreError::InvalidInput("file path required".to_string()));
        }
        let py = r#"
import os, sys, base64
root = os.path.realpath("/home/cua/workspace")
rel = sys.argv[1]
joined = os.path.join(root, rel)
if not os.path.lexists(joined):
    sys.exit(44)
target = os.path.realpath(joined)
if target != root and not target.startswith(root + os.sep):
    sys.exit(43)
if not os.path.isfile(target):
    sys.exit(44)
if os.path.getsize(target) > int(sys.argv[2]):
    sys.exit(45)
with open(target, "rb") as f:
    sys.stdout.write(base64.b64encode(f.read()).decode("ascii"))
"#;
        let out = self
            .run_exec(
                &handle.external_id,
                "cua",
                DEFAULT_CUA_WORKSPACE_DIR,
                vec![
                    "python3".into(),
                    "-c".into(),
                    py.into(),
                    rel,
                    MAX_SANDBOX_FILE_BYTES.to_string(),
                ],
                Duration::from_secs(15),
            )
            .await?;
        match out.exit_code {
            0 => base64::engine::general_purpose::STANDARD
                .decode(out.stdout.trim())
                .map_err(|e| CoreError::Sandbox(format!("decode file bytes failed: {e}"))),
            43 => Err(CoreError::Forbidden(format!(
                "symlink or path escape rejected for '{path}'"
            ))),
            44 => Err(CoreError::NotFound(format!("file not found: '{path}'"))),
            45 => Err(CoreError::InvalidInput(
                "file exceeds size limit".to_string(),
            )),
            _ => Err(CoreError::Sandbox(format!(
                "read_file failed: {}",
                out.stderr
            ))),
        }
    }

    async fn write_file(&self, handle: &SandboxHandle, path: &str, data: &[u8]) -> Result<()> {
        if data.len() > MAX_SANDBOX_FILE_BYTES {
            return Err(CoreError::InvalidInput(
                "file exceeds size limit".to_string(),
            ));
        }
        let rel = validate_workspace_relative_path(path)?;
        if rel.is_empty() {
            return Err(CoreError::InvalidInput("file path required".to_string()));
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(data);
        let py = r#"
import os, sys, base64
root = os.path.realpath("/home/cua/workspace")
rel = sys.argv[1]
data = base64.b64decode(sys.argv[2])
joined = os.path.join(root, rel)
parent = os.path.dirname(joined)
os.makedirs(parent, exist_ok=True)
real_parent = os.path.realpath(parent)
if real_parent != root and not real_parent.startswith(root + os.sep):
    sys.exit(43)
if os.path.islink(joined):
    real_target = os.path.realpath(joined)
    if real_target != root and not real_target.startswith(root + os.sep):
        sys.exit(43)
with open(joined, "wb") as f:
    f.write(data)
"#;
        let out = self
            .run_exec(
                &handle.external_id,
                "cua",
                DEFAULT_CUA_WORKSPACE_DIR,
                vec!["python3".into(), "-c".into(), py.into(), rel, b64],
                Duration::from_secs(15),
            )
            .await?;
        match out.exit_code {
            0 => Ok(()),
            43 => Err(CoreError::Forbidden(format!(
                "path escape rejected for '{path}'"
            ))),
            _ => Err(CoreError::Sandbox(format!(
                "write_file failed: {}",
                out.stderr
            ))),
        }
    }

    async fn delete_file(&self, handle: &SandboxHandle, path: &str) -> Result<()> {
        let rel = validate_workspace_relative_path(path)?;
        if rel.is_empty() {
            return Err(CoreError::Forbidden(
                "cannot delete workspace root".to_string(),
            ));
        }
        let py = r#"
import os, sys, shutil
root = os.path.realpath("/home/cua/workspace")
rel = sys.argv[1]
joined = os.path.join(root, rel)
if not os.path.lexists(joined):
    sys.exit(44)
real_parent = os.path.realpath(os.path.dirname(joined))
if real_parent != root and not real_parent.startswith(root + os.sep):
    sys.exit(43)
if os.path.isdir(joined) and not os.path.islink(joined):
    shutil.rmtree(joined)
else:
    os.unlink(joined)
"#;
        let out = self
            .run_exec(
                &handle.external_id,
                "cua",
                DEFAULT_CUA_WORKSPACE_DIR,
                vec!["python3".into(), "-c".into(), py.into(), rel],
                Duration::from_secs(15),
            )
            .await?;
        match out.exit_code {
            0 => Ok(()),
            43 => Err(CoreError::Forbidden(format!(
                "path escape rejected for '{path}'"
            ))),
            44 => Err(CoreError::NotFound(format!("path not found: '{path}'"))),
            _ => Err(CoreError::Sandbox(format!(
                "delete_file failed: {}",
                out.stderr
            ))),
        }
    }

    async fn open_pty(&self, handle: &SandboxHandle, cols: u16, rows: u16) -> Result<PtyStream> {
        let exec = self
            .docker
            .create_exec(
                &handle.external_id,
                CreateExecOptions {
                    attach_stdin: Some(true),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    tty: Some(true),
                    user: Some("cua"),
                    working_dir: Some(DEFAULT_CUA_WORKSPACE_DIR),
                    cmd: Some(vec!["bash", "-l"]),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| CoreError::Sandbox(format!("create PTY exec failed: {e}")))?;

        let exec_id = exec.id.clone();
        let started = self
            .docker
            .start_exec(&exec_id, None::<StartExecOptions>)
            .await
            .map_err(|e| CoreError::Sandbox(format!("start PTY exec failed: {e}")))?;

        let _ = self
            .docker
            .resize_exec(
                &exec_id,
                ResizeExecOptions {
                    width: cols,
                    height: rows,
                },
            )
            .await;

        let StartExecResults::Attached {
            mut output,
            mut input,
        } = started
        else {
            return Err(CoreError::Sandbox(
                "PTY exec detached unexpectedly".to_string(),
            ));
        };

        let (in_tx, mut in_rx) = mpsc::channel::<PtyInput>(64);
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(64);
        let docker_resize = self.docker.clone();
        let exec_id_resize = exec_id.clone();

        tokio::spawn(async move {
            while let Some(msg) = in_rx.recv().await {
                match msg {
                    PtyInput::Data(bytes) => {
                        if input.write_all(&bytes).await.is_err() {
                            break;
                        }
                        let _ = input.flush().await;
                    }
                    PtyInput::Resize { cols, rows } => {
                        let _ = docker_resize
                            .resize_exec(
                                &exec_id_resize,
                                ResizeExecOptions {
                                    width: cols,
                                    height: rows,
                                },
                            )
                            .await;
                    }
                    PtyInput::Close => break,
                }
            }
        });

        tokio::spawn(async move {
            while let Some(Ok(chunk)) = output.next().await {
                let bytes = match chunk {
                    bollard::container::LogOutput::StdOut { message }
                    | bollard::container::LogOutput::StdErr { message }
                    | bollard::container::LogOutput::Console { message } => message.to_vec(),
                    _ => continue,
                };
                if out_tx.send(bytes).await.is_err() {
                    break;
                }
            }
        });

        Ok(PtyStream {
            tx: in_tx,
            rx: out_rx,
        })
    }
}

#[allow(dead_code)]
fn _keep_value_import(_: Value) {}
