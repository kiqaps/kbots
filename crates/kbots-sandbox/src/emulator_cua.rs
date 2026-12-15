use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use kbots_core::{
    CoreError, DesktopInput, ExecOutput, FileEntry, PtyStream, Result, SandboxHandle,
    SandboxHealth, SandboxKind, SandboxProvider, SandboxSpec, SandboxState,
};
use kbots_emulators::{CuaSandboxInner, EmulatorCuaSandbox};
use tokio::sync::Mutex;

struct ManagedEmulator {
    sandbox: Option<EmulatorCuaSandbox>,
    inner: Arc<CuaSandboxInner>,
    workspace_dir: PathBuf,
    state: SandboxState,
    volume_name: String,
    token: String,
}

/// `SandboxProvider` implementation backed by local `EmulatorCuaSandbox` instances.
/// Persists workspace files across stop/pause/restart via per-volume temp directories.
pub struct EmulatorCuaProvider {
    root_dir: PathBuf,
    _temp_guard: Option<tempfile::TempDir>,
    instances: Mutex<HashMap<String, ManagedEmulator>>,
}

impl Default for EmulatorCuaProvider {
    fn default() -> Self {
        Self::new_temp().expect("tempdir for emulator sandbox provider")
    }
}

impl EmulatorCuaProvider {
    pub fn new_temp() -> Result<Self> {
        let td = tempfile::tempdir()
            .map_err(|e| CoreError::Sandbox(format!("failed to create emulator root: {e}")))?;
        let root_dir = td.path().to_path_buf();
        Ok(Self {
            root_dir,
            _temp_guard: Some(td),
            instances: Mutex::new(HashMap::new()),
        })
    }

    pub fn with_root(root_dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&root_dir)
            .map_err(|e| CoreError::Sandbox(format!("failed to create emulator root: {e}")))?;
        Ok(Self {
            root_dir,
            _temp_guard: None,
            instances: Mutex::new(HashMap::new()),
        })
    }

    async fn get_inner(&self, external_id: &str) -> Result<Arc<CuaSandboxInner>> {
        let guard = self.instances.lock().await;
        guard
            .get(external_id)
            .map(|m| m.inner.clone())
            .ok_or_else(|| {
                CoreError::NotFound(format!("emulator sandbox '{external_id}' not found"))
            })
    }
}

#[async_trait]
impl SandboxProvider for EmulatorCuaProvider {
    fn kind(&self) -> SandboxKind {
        SandboxKind::EmulatorCua
    }

    async fn ensure_running(&self, spec: &SandboxSpec) -> Result<SandboxHandle> {
        let external_id = spec
            .existing_external_id
            .clone()
            .unwrap_or_else(|| format!("emu-sandbox-{}", spec.bot_id));
        let mut guard = self.instances.lock().await;

        if let Some(existing) = guard.get_mut(&external_id) {
            if existing.state == SandboxState::Running
                && let Some(sb) = &existing.sandbox
            {
                return Ok(SandboxHandle {
                    provider: SandboxKind::EmulatorCua,
                    external_id: external_id.clone(),
                    volume_name: existing.volume_name.clone(),
                    mcp_url: sb.mcp_url(),
                    cua_env_token: existing.token.clone(),
                    state: SandboxState::Running,
                });
            }
            // Wake from paused/stopped preserving existing workspace directory and desktop state
            let sb =
                EmulatorCuaSandbox::spawn_with_inner("127.0.0.1:0", existing.inner.clone()).await?;
            let mcp_url = sb.mcp_url();
            existing.sandbox = Some(sb);
            existing.state = SandboxState::Running;
            return Ok(SandboxHandle {
                provider: SandboxKind::EmulatorCua,
                external_id,
                volume_name: existing.volume_name.clone(),
                mcp_url,
                cua_env_token: existing.token.clone(),
                state: SandboxState::Running,
            });
        }

        let vol_dir = self.root_dir.join(&spec.volume_name);
        let inner = Arc::new(CuaSandboxInner::with_root(
            spec.cua_env_token.clone(),
            vol_dir.clone(),
        )?);
        let sb = EmulatorCuaSandbox::spawn_with_inner("127.0.0.1:0", inner.clone()).await?;
        let mcp_url = sb.mcp_url();
        guard.insert(
            external_id.clone(),
            ManagedEmulator {
                sandbox: Some(sb),
                inner,
                workspace_dir: vol_dir,
                state: SandboxState::Running,
                volume_name: spec.volume_name.clone(),
                token: spec.cua_env_token.clone(),
            },
        );

        Ok(SandboxHandle {
            provider: SandboxKind::EmulatorCua,
            external_id,
            volume_name: spec.volume_name.clone(),
            mcp_url,
            cua_env_token: spec.cua_env_token.clone(),
            state: SandboxState::Running,
        })
    }

    async fn stop(&self, external_id: &str) -> Result<()> {
        let mut guard = self.instances.lock().await;
        if let Some(m) = guard.get_mut(external_id) {
            if let Some(sb) = m.sandbox.take() {
                sb.shutdown();
            }
            m.inner.reset_mcp_sessions().await;
            m.state = SandboxState::Stopped;
        }
        Ok(())
    }

    async fn pause(&self, external_id: &str) -> Result<()> {
        let mut guard = self.instances.lock().await;
        if let Some(m) = guard.get_mut(external_id) {
            if let Some(sb) = m.sandbox.take() {
                sb.shutdown();
            }
            m.state = SandboxState::Paused;
        }
        Ok(())
    }

    async fn destroy(&self, external_id: &str) -> Result<()> {
        let mut guard = self.instances.lock().await;
        if let Some(mut m) = guard.remove(external_id) {
            if let Some(sb) = m.sandbox.take() {
                sb.shutdown();
            }
            let _ = std::fs::remove_dir_all(&m.workspace_dir);
        }
        Ok(())
    }

    async fn health(&self, external_id: &str) -> Result<SandboxHealth> {
        let guard = self.instances.lock().await;
        match guard.get(external_id) {
            Some(m) => Ok(SandboxHealth {
                healthy: m.state == SandboxState::Running,
                state: m.state.clone(),
                message: Some("emulator cua sandbox".to_string()),
            }),
            None => Ok(SandboxHealth {
                healthy: false,
                state: SandboxState::Stopped,
                message: Some("not started".to_string()),
            }),
        }
    }

    async fn screenshot(&self, handle: &SandboxHandle) -> Result<Vec<u8>> {
        let inner = self.get_inner(&handle.external_id).await?;
        Ok(inner.screenshot_png().await)
    }

    async fn send_input(&self, handle: &SandboxHandle, input: DesktopInput) -> Result<()> {
        let inner = self.get_inner(&handle.external_id).await?;
        inner.apply_desktop_input(input).await
    }

    async fn exec_command(
        &self,
        handle: &SandboxHandle,
        cmd: &str,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        let inner = self.get_inner(&handle.external_id).await?;
        let cmd_owned = cmd.to_string();
        tokio::time::timeout(
            timeout,
            tokio::task::spawn_blocking(move || inner.exec_simulated_shell(&cmd_owned)),
        )
        .await
        .map_err(|_| CoreError::Timeout("simulated command timed out".to_string()))?
        .map_err(|e| CoreError::Sandbox(format!("task join error: {e}")))
    }

    async fn list_files(&self, handle: &SandboxHandle, path: &str) -> Result<Vec<FileEntry>> {
        let inner = self.get_inner(&handle.external_id).await?;
        inner.list_files(path)
    }

    async fn read_file(&self, handle: &SandboxHandle, path: &str) -> Result<Vec<u8>> {
        let inner = self.get_inner(&handle.external_id).await?;
        inner.read_file(path)
    }

    async fn write_file(&self, handle: &SandboxHandle, path: &str, data: &[u8]) -> Result<()> {
        let inner = self.get_inner(&handle.external_id).await?;
        inner.write_file(path, data)
    }

    async fn delete_file(&self, handle: &SandboxHandle, path: &str) -> Result<()> {
        let inner = self.get_inner(&handle.external_id).await?;
        inner.delete_file(path)
    }

    async fn open_pty(&self, handle: &SandboxHandle, _cols: u16, _rows: u16) -> Result<PtyStream> {
        let inner = self.get_inner(&handle.external_id).await?;
        Ok(inner.open_simulated_pty())
    }
}
