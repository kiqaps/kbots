use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use kbots_core::{
    CoreError, DesktopInput, ExecOutput, FileEntry, PtyStream, Result, SandboxHandle, SandboxKind,
    SandboxProvider, SandboxSpec, SandboxState, SecretCipher, generate_random_token, parse_rfc3339,
};
use kbots_db::{DbPool, repos};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SandboxStatusSummary {
    pub bot_id: String,
    pub provider: SandboxKind,
    pub state: SandboxState,
    pub external_id: Option<String>,
    pub volume_name: Option<String>,
    pub active_leases: usize,
    pub agent_turn_active: bool,
    pub last_active_at: Option<String>,
    pub error_message: Option<String>,
}

/// RAII lease guard keeping a bot's sandbox awake while held by an agent turn,
/// open PTY terminal, or live screen WebSocket.
pub struct SandboxLease {
    bot_id: String,
    leases: Arc<StdMutex<HashMap<String, usize>>>,
}

impl Drop for SandboxLease {
    fn drop(&mut self) {
        if let Ok(mut map) = self.leases.lock()
            && let Some(cnt) = map.get_mut(&self.bot_id)
        {
            *cnt = cnt.saturating_sub(1);
            if *cnt == 0 {
                map.remove(&self.bot_id);
            }
        }
    }
}

pub struct SandboxManager {
    db: DbPool,
    cipher: SecretCipher,
    providers: HashMap<SandboxKind, Arc<dyn SandboxProvider>>,
    default_kind: SandboxKind,
    bot_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    handles: Mutex<HashMap<String, SandboxHandle>>,
    leases: Arc<StdMutex<HashMap<String, usize>>>,
    idle_ttl: Duration,
}

impl SandboxManager {
    pub fn new(
        db: DbPool,
        cipher: SecretCipher,
        default_kind: SandboxKind,
        idle_ttl: Duration,
    ) -> Self {
        Self {
            db,
            cipher,
            providers: HashMap::new(),
            default_kind,
            bot_locks: Mutex::new(HashMap::new()),
            handles: Mutex::new(HashMap::new()),
            leases: Arc::new(StdMutex::new(HashMap::new())),
            idle_ttl,
        }
    }

    pub fn register_provider(&mut self, provider: Arc<dyn SandboxProvider>) {
        self.providers.insert(provider.kind(), provider);
    }

    pub fn provider_for(&self, kind: &SandboxKind) -> Result<Arc<dyn SandboxProvider>> {
        if !kind.is_enabled() {
            return Err(CoreError::InvalidInput(
                "Bot Computer is disabled for this bot. Enable a Computer provider in Bot Settings to use screen, terminal, files, or sandbox commands.".to_string(),
            ));
        }
        self.providers
            .get(kind)
            .cloned()
            .or_else(|| self.providers.get(&self.default_kind).cloned())
            .ok_or_else(|| {
                CoreError::Sandbox(format!("no SandboxProvider registered for {kind:?}"))
            })
    }

    pub fn is_kind_enabled(&self, provider_name: &str) -> bool {
        SandboxKind::parse(provider_name)
            .unwrap_or_else(|| self.default_kind.clone())
            .is_enabled()
    }

    async fn bot_lock(&self, bot_id: &str) -> Arc<Mutex<()>> {
        let mut guard = self.bot_locks.lock().await;
        guard
            .entry(bot_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub fn active_lease_count(&self, bot_id: &str) -> usize {
        self.leases
            .lock()
            .ok()
            .and_then(|m| m.get(bot_id).copied())
            .unwrap_or(0)
    }

    fn create_lease(&self, bot_id: &str) -> SandboxLease {
        if let Ok(mut map) = self.leases.lock() {
            *map.entry(bot_id.to_string()).or_insert(0) += 1;
        }
        SandboxLease {
            bot_id: bot_id.to_string(),
            leases: self.leases.clone(),
        }
    }

    pub async fn ensure_bot_sandbox_running(
        &self,
        workspace_id: &str,
        bot_id: &str,
    ) -> Result<SandboxHandle> {
        let lock = self.bot_lock(bot_id).await;
        let _guard = lock.lock().await;

        let bot = repos::get_bot(&self.db, workspace_id, bot_id).await?;
        let desired_kind =
            SandboxKind::parse(&bot.sandbox_provider).unwrap_or_else(|| self.default_kind.clone());
        if !desired_kind.is_enabled() {
            return Err(CoreError::InvalidInput(
                "Bot Computer is disabled for this bot. Enable a Computer provider in Bot Settings to use screen, terminal, files, or sandbox commands.".to_string(),
            ));
        }
        let provider = self.provider_for(&desired_kind)?;
        let effective_kind = provider.kind();

        let existing_row = repos::get_sandbox_by_bot(&self.db, workspace_id, bot_id).await?;

        let (cua_token, enc_blob, volume_name, existing_ext) = match existing_row {
            Some(ref row) => {
                let tok = match &row.encrypted_cua_token_blob {
                    Some(blob) => self.cipher.decrypt_str(blob)?,
                    None => generate_random_token("cua_", 24),
                };
                let enc = self.cipher.encrypt_str(&tok)?;
                (
                    tok,
                    enc,
                    row.volume_name.clone(),
                    if row.provider_type == effective_kind.as_str() {
                        Some(row.external_id.clone())
                    } else {
                        None
                    },
                )
            }
            None => {
                let tok = generate_random_token("cua_", 24);
                let enc = self.cipher.encrypt_str(&tok)?;
                let vol = format!("kbots-vol-{bot_id}");
                (tok, enc, vol, None)
            }
        };

        let sb_cfg: serde_json::Value = serde_json::from_str(&bot.sandbox_config_json)
            .unwrap_or_else(|_| serde_json::json!({}));

        let spec = SandboxSpec {
            workspace_id: workspace_id.to_string(),
            bot_id: bot_id.to_string(),
            volume_name: volume_name.clone(),
            cua_env_token: cua_token,
            existing_external_id: existing_ext,
            image: sb_cfg
                .get("image")
                .and_then(|v| v.as_str())
                .map(String::from),
            memory_mb: sb_cfg.get("memory_mb").and_then(|v| v.as_u64()),
            cpu_cores: sb_cfg.get("cpu_cores").and_then(|v| v.as_f64()),
        };

        // Record creating state whenever sandbox is not already running so UI reflects
        // image pull / container startup progress instead of stale stopped/error state.
        let creating_ext = spec
            .existing_external_id
            .clone()
            .unwrap_or_else(|| format!("kbots-sandbox-{bot_id}"));
        let already_running = existing_row.as_ref().is_some_and(|r| {
            r.provider_type == effective_kind.as_str() && r.state == SandboxState::Running.as_str()
        });
        if !already_running {
            let _ = repos::upsert_sandbox(
                &self.db,
                workspace_id,
                bot_id,
                effective_kind.as_str(),
                &creating_ext,
                &volume_name,
                SandboxState::Creating.as_str(),
                None,
                Some(&enc_blob),
                None,
            )
            .await;
        }

        let started = Instant::now();
        match provider.ensure_running(&spec).await {
            Ok(handle) => {
                repos::upsert_sandbox(
                    &self.db,
                    workspace_id,
                    bot_id,
                    effective_kind.as_str(),
                    &handle.external_id,
                    &handle.volume_name,
                    SandboxState::Running.as_str(),
                    Some(&handle.mcp_url),
                    Some(&enc_blob),
                    None,
                )
                .await?;
                self.handles
                    .lock()
                    .await
                    .insert(bot_id.to_string(), handle.clone());
                if !already_running {
                    tracing::info!(
                        target: "kbots_sandbox::manager",
                        workspace_id,
                        bot_id,
                        provider = %effective_kind.as_str(),
                        external_id = %handle.external_id,
                        duration_ms = started.elapsed().as_millis() as u64,
                        "bot sandbox started and ready"
                    );
                } else {
                    tracing::debug!(
                        target: "kbots_sandbox::manager",
                        workspace_id,
                        bot_id,
                        provider = %effective_kind.as_str(),
                        external_id = %handle.external_id,
                        duration_ms = started.elapsed().as_millis() as u64,
                        "bot sandbox confirmed running"
                    );
                }
                Ok(handle)
            }
            Err(e) => {
                tracing::error!(
                    target: "kbots_sandbox::manager",
                    workspace_id,
                    bot_id,
                    provider = %effective_kind.as_str(),
                    external_id = %creating_ext,
                    duration_ms = started.elapsed().as_millis() as u64,
                    error = %e,
                    "bot sandbox failed to start"
                );
                let _ = repos::upsert_sandbox(
                    &self.db,
                    workspace_id,
                    bot_id,
                    effective_kind.as_str(),
                    &creating_ext,
                    &volume_name,
                    SandboxState::Error.as_str(),
                    None,
                    Some(&enc_blob),
                    Some(&e.to_string()),
                )
                .await;
                Err(e)
            }
        }
    }

    pub async fn acquire_lease(
        &self,
        workspace_id: &str,
        bot_id: &str,
    ) -> Result<(SandboxHandle, SandboxLease)> {
        let lease = self.create_lease(bot_id);
        let handle = self
            .ensure_bot_sandbox_running(workspace_id, bot_id)
            .await?;
        let _ = repos::touch_sandbox_activity(&self.db, workspace_id, bot_id).await;
        Ok((handle, lease))
    }

    pub async fn stop_bot_sandbox(&self, workspace_id: &str, bot_id: &str) -> Result<()> {
        let lock = self.bot_lock(bot_id).await;
        let _guard = lock.lock().await;

        if let Some(row) = repos::get_sandbox_by_bot(&self.db, workspace_id, bot_id).await? {
            let kind =
                SandboxKind::parse(&row.provider_type).unwrap_or_else(|| self.default_kind.clone());
            if kind.is_enabled() {
                let provider = self.provider_for(&kind)?;
                provider.stop(&row.external_id).await?;
                repos::update_sandbox_state(
                    &self.db,
                    workspace_id,
                    bot_id,
                    SandboxState::Stopped.as_str(),
                    None,
                )
                .await?;
                tracing::info!(
                    target: "kbots_sandbox::manager",
                    workspace_id,
                    bot_id,
                    provider = %kind.as_str(),
                    external_id = %row.external_id,
                    "bot sandbox stopped"
                );
            }
        }
        self.handles.lock().await.remove(bot_id);
        Ok(())
    }

    pub async fn pause_bot_sandbox(&self, workspace_id: &str, bot_id: &str) -> Result<()> {
        let lock = self.bot_lock(bot_id).await;
        let _guard = lock.lock().await;

        if let Some(row) = repos::get_sandbox_by_bot(&self.db, workspace_id, bot_id).await? {
            let kind =
                SandboxKind::parse(&row.provider_type).unwrap_or_else(|| self.default_kind.clone());
            if kind.is_enabled() {
                let provider = self.provider_for(&kind)?;
                provider.pause(&row.external_id).await?;
                repos::update_sandbox_state(
                    &self.db,
                    workspace_id,
                    bot_id,
                    SandboxState::Paused.as_str(),
                    None,
                )
                .await?;
                tracing::info!(
                    target: "kbots_sandbox::manager",
                    workspace_id,
                    bot_id,
                    provider = %kind.as_str(),
                    external_id = %row.external_id,
                    "bot sandbox paused"
                );
            }
        }
        self.handles.lock().await.remove(bot_id);
        Ok(())
    }

    pub async fn restart_bot_sandbox(
        &self,
        workspace_id: &str,
        bot_id: &str,
    ) -> Result<SandboxHandle> {
        self.stop_bot_sandbox(workspace_id, bot_id).await?;
        self.ensure_bot_sandbox_running(workspace_id, bot_id).await
    }

    pub async fn destroy_bot_sandbox(&self, workspace_id: &str, bot_id: &str) -> Result<()> {
        let lock = self.bot_lock(bot_id).await;
        let _guard = lock.lock().await;

        if let Some(row) = repos::get_sandbox_by_bot(&self.db, workspace_id, bot_id).await? {
            let kind =
                SandboxKind::parse(&row.provider_type).unwrap_or_else(|| self.default_kind.clone());
            if let Ok(provider) = self.provider_for(&kind) {
                let _ = provider.destroy(&row.external_id).await;
            }
            let _ = repos::update_sandbox_state(
                &self.db,
                workspace_id,
                bot_id,
                SandboxState::Destroyed.as_str(),
                None,
            )
            .await;
        }
        self.handles.lock().await.remove(bot_id);
        Ok(())
    }

    pub async fn get_status(
        &self,
        workspace_id: &str,
        bot_id: &str,
        agent_turn_active: bool,
    ) -> Result<SandboxStatusSummary> {
        let bot = repos::get_bot(&self.db, workspace_id, bot_id).await?;
        let desired_kind =
            SandboxKind::parse(&bot.sandbox_provider).unwrap_or_else(|| self.default_kind.clone());
        let leases = self.active_lease_count(bot_id);

        if !desired_kind.is_enabled() {
            return Ok(SandboxStatusSummary {
                bot_id: bot_id.to_string(),
                provider: SandboxKind::None,
                state: SandboxState::Disabled,
                external_id: None,
                volume_name: None,
                active_leases: 0,
                agent_turn_active,
                last_active_at: None,
                error_message: None,
            });
        }

        let row = repos::get_sandbox_by_bot(&self.db, workspace_id, bot_id).await?;

        match row {
            Some(r) if SandboxKind::parse(&r.provider_type) == Some(desired_kind.clone()) => {
                Ok(SandboxStatusSummary {
                    bot_id: bot_id.to_string(),
                    provider: desired_kind,
                    state: SandboxState::parse(&r.state).unwrap_or(SandboxState::Stopped),
                    external_id: Some(r.external_id),
                    volume_name: Some(r.volume_name),
                    active_leases: leases,
                    agent_turn_active,
                    last_active_at: Some(r.last_active_at),
                    error_message: r.error_message,
                })
            }
            _ => Ok(SandboxStatusSummary {
                bot_id: bot_id.to_string(),
                provider: desired_kind,
                state: SandboxState::Stopped,
                external_id: None,
                volume_name: Some(format!("kbots-vol-{bot_id}")),
                active_leases: leases,
                agent_turn_active,
                last_active_at: None,
                error_message: None,
            }),
        }
    }

    /// Pauses any running sandbox whose `active_leases == 0` AND `now - last_active_at > idle_ttl`.
    pub async fn sweep_idle_sandboxes_at(&self, now: DateTime<Utc>) -> Result<Vec<String>> {
        let rows = repos::list_sandboxes_all(&self.db).await?;
        let mut paused_bots = Vec::new();
        for row in rows {
            if row.state != SandboxState::Running.as_str() {
                continue;
            }
            if self.active_lease_count(&row.bot_id) > 0 {
                continue;
            }
            if let Ok(last) = parse_rfc3339(&row.last_active_at) {
                let elapsed = now.signed_duration_since(last);
                if elapsed.to_std().unwrap_or_default() >= self.idle_ttl
                    && self
                        .pause_bot_sandbox(&row.workspace_id, &row.bot_id)
                        .await
                        .is_ok()
                {
                    paused_bots.push(row.bot_id);
                }
            }
        }
        if !paused_bots.is_empty() {
            tracing::info!(
                target: "kbots_sandbox::manager",
                paused_count = paused_bots.len(),
                paused_bots = ?paused_bots,
                "idle sandbox sweeper paused inactive sandboxes"
            );
        }
        Ok(paused_bots)
    }

    pub fn spawn_idle_sweeper(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let mgr = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
                if let Err(e) = mgr.sweep_idle_sandboxes_at(Utc::now()).await {
                    tracing::warn!(error = %e, "idle sandbox sweep error");
                }
            }
        })
    }

    // Convenience wrappers delegating operations through the bot's active provider

    pub async fn screenshot(&self, workspace_id: &str, bot_id: &str) -> Result<Vec<u8>> {
        let handle = self
            .ensure_bot_sandbox_running(workspace_id, bot_id)
            .await?;
        let _ = repos::touch_sandbox_activity(&self.db, workspace_id, bot_id).await;
        let provider = self.provider_for(&handle.provider)?;
        provider.screenshot(&handle).await
    }

    pub async fn send_input(
        &self,
        workspace_id: &str,
        bot_id: &str,
        input: DesktopInput,
    ) -> Result<()> {
        let handle = self
            .ensure_bot_sandbox_running(workspace_id, bot_id)
            .await?;
        let _ = repos::touch_sandbox_activity(&self.db, workspace_id, bot_id).await;
        let provider = self.provider_for(&handle.provider)?;
        provider.send_input(&handle, input).await
    }

    pub async fn exec_command(
        &self,
        workspace_id: &str,
        bot_id: &str,
        cmd: &str,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        let started = Instant::now();
        let handle = self
            .ensure_bot_sandbox_running(workspace_id, bot_id)
            .await?;
        let _ = repos::touch_sandbox_activity(&self.db, workspace_id, bot_id).await;
        let provider = self.provider_for(&handle.provider)?;
        let res = provider.exec_command(&handle, cmd, timeout).await;
        let duration_ms = started.elapsed().as_millis() as u64;
        match &res {
            Ok(out) => tracing::debug!(
                target: "kbots_sandbox::manager",
                workspace_id,
                bot_id,
                provider = %handle.provider.as_str(),
                exit_code = out.exit_code,
                duration_ms,
                "sandbox command executed"
            ),
            Err(e) => tracing::warn!(
                target: "kbots_sandbox::manager",
                workspace_id,
                bot_id,
                provider = %handle.provider.as_str(),
                duration_ms,
                error = %e,
                "sandbox command failed"
            ),
        }
        res
    }

    pub async fn list_files(
        &self,
        workspace_id: &str,
        bot_id: &str,
        path: &str,
    ) -> Result<Vec<FileEntry>> {
        let handle = self
            .ensure_bot_sandbox_running(workspace_id, bot_id)
            .await?;
        let _ = repos::touch_sandbox_activity(&self.db, workspace_id, bot_id).await;
        let provider = self.provider_for(&handle.provider)?;
        provider.list_files(&handle, path).await
    }

    pub async fn read_file(&self, workspace_id: &str, bot_id: &str, path: &str) -> Result<Vec<u8>> {
        let handle = self
            .ensure_bot_sandbox_running(workspace_id, bot_id)
            .await?;
        let _ = repos::touch_sandbox_activity(&self.db, workspace_id, bot_id).await;
        let provider = self.provider_for(&handle.provider)?;
        provider.read_file(&handle, path).await
    }

    pub async fn write_file(
        &self,
        workspace_id: &str,
        bot_id: &str,
        path: &str,
        data: &[u8],
    ) -> Result<()> {
        let handle = self
            .ensure_bot_sandbox_running(workspace_id, bot_id)
            .await?;
        let _ = repos::touch_sandbox_activity(&self.db, workspace_id, bot_id).await;
        let provider = self.provider_for(&handle.provider)?;
        provider.write_file(&handle, path, data).await
    }

    pub async fn delete_file(&self, workspace_id: &str, bot_id: &str, path: &str) -> Result<()> {
        let handle = self
            .ensure_bot_sandbox_running(workspace_id, bot_id)
            .await?;
        let _ = repos::touch_sandbox_activity(&self.db, workspace_id, bot_id).await;
        let provider = self.provider_for(&handle.provider)?;
        provider.delete_file(&handle, path).await
    }

    pub async fn open_pty(
        &self,
        workspace_id: &str,
        bot_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<(PtyStream, SandboxLease)> {
        let (handle, lease) = self.acquire_lease(workspace_id, bot_id).await?;
        let provider = self.provider_for(&handle.provider)?;
        let pty = provider.open_pty(&handle, cols, rows).await?;
        Ok((pty, lease))
    }
}
