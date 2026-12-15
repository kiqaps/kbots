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
use tokio::sync::{Mutex, broadcast};
use tokio::time::MissedTickBehavior;
use utoipa::ToSchema;

/// Default idle timeout before automatically stopping an unused Bot Computer (15 minutes).
pub const DEFAULT_SANDBOX_IDLE_TIMEOUT_SECS: u64 = 15 * 60;

/// Extracts an optional per-bot `idle_timeout_secs` override from `bot.sandbox_config_json`.
/// `Some(0)` explicitly disables idle auto-shutdown for that bot.
pub fn parse_bot_idle_timeout_secs(sandbox_config_json: &str) -> Option<u64> {
    let cfg: serde_json::Value = serde_json::from_str(sandbox_config_json).ok()?;
    cfg.get("idle_timeout_secs").and_then(|v| v.as_u64())
}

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
    #[serde(default)]
    pub idle_timeout_secs: Option<u64>,
    #[serde(default)]
    pub idle_shutdown_at: Option<String>,
    pub error_message: Option<String>,
}

/// RAII lease guard keeping a bot's sandbox awake while held by an active computer operation
/// or an agent turn that has used the Computer. Dropping the lease refreshes the last-activity
/// timestamp so the idle shutdown countdown starts from the end of usage.
pub struct SandboxLease {
    workspace_id: String,
    bot_id: String,
    db: DbPool,
    leases: Arc<StdMutex<HashMap<String, usize>>>,
    last_activity: Arc<StdMutex<HashMap<String, DateTime<Utc>>>>,
    touch_on_drop: bool,
}

impl Drop for SandboxLease {
    fn drop(&mut self) {
        if self.touch_on_drop {
            let now = Utc::now();
            if let Ok(mut act) = self.last_activity.lock() {
                act.insert(self.bot_id.clone(), now);
            }
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let db = self.db.clone();
                let ws = self.workspace_id.clone();
                let bot = self.bot_id.clone();
                handle.spawn(async move {
                    let _ = repos::touch_sandbox_activity(&db, &ws, &bot).await;
                });
            }
        }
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

/// Callback returning all skill files under a bot's host `skills/` directory as
/// `(relative_posix_path, file_bytes)` so `SandboxManager` can mirror them into
/// `/home/cua/workspace/.agents/skills/` on sandbox wake or live update.
pub type BotSkillsFileLoader =
    Arc<dyn Fn(&str, &str) -> Result<Vec<(String, Vec<u8>)>> + Send + Sync>;

pub struct SandboxManager {
    db: DbPool,
    cipher: SecretCipher,
    providers: HashMap<SandboxKind, Arc<dyn SandboxProvider>>,
    default_kind: SandboxKind,
    bot_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    handles: Mutex<HashMap<String, SandboxHandle>>,
    leases: Arc<StdMutex<HashMap<String, usize>>>,
    last_activity: Arc<StdMutex<HashMap<String, DateTime<Utc>>>>,
    stop_notifiers: StdMutex<HashMap<String, broadcast::Sender<()>>>,
    turn_leases: StdMutex<HashMap<String, HashMap<String, SandboxLease>>>,
    skills_loader: Option<BotSkillsFileLoader>,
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
            last_activity: Arc::new(StdMutex::new(HashMap::new())),
            stop_notifiers: StdMutex::new(HashMap::new()),
            turn_leases: StdMutex::new(HashMap::new()),
            skills_loader: None,
            idle_ttl,
        }
    }

    pub fn set_skills_loader(&mut self, loader: BotSkillsFileLoader) {
        self.skills_loader = Some(loader);
    }

    pub fn register_provider(&mut self, provider: Arc<dyn SandboxProvider>) {
        self.providers.insert(provider.kind(), provider);
    }

    pub fn default_idle_timeout_secs(&self) -> u64 {
        self.idle_ttl.as_secs()
    }

    /// Resolves the effective idle auto-shutdown timeout for a bot, considering any per-bot
    /// `sandbox_config.idle_timeout_secs` override before falling back to the server default.
    /// Returns `None` when auto-shutdown is disabled (`0`).
    pub fn resolve_idle_timeout(&self, sandbox_config_json: &str) -> Option<Duration> {
        if let Some(secs) = parse_bot_idle_timeout_secs(sandbox_config_json) {
            return if secs == 0 {
                None
            } else {
                Some(Duration::from_secs(secs))
            };
        }
        if self.idle_ttl.is_zero() {
            None
        } else {
            Some(self.idle_ttl)
        }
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

    /// Subscribes to stop/pause/destroy lifecycle notifications for `bot_id` so passive
    /// WebSocket streams (screen / PTY) can close cleanly as soon as the Computer turns off.
    pub fn subscribe_stop(&self, bot_id: &str) -> broadcast::Receiver<()> {
        let mut guard = self
            .stop_notifiers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tx = guard.entry(bot_id.to_string()).or_insert_with(|| {
            let (tx, _) = broadcast::channel(16);
            tx
        });
        tx.subscribe()
    }

    fn notify_stopped(&self, bot_id: &str) {
        if let Ok(guard) = self.stop_notifiers.lock()
            && let Some(tx) = guard.get(bot_id)
        {
            let _ = tx.send(());
        }
    }

    fn create_lease(&self, workspace_id: &str, bot_id: &str) -> SandboxLease {
        if let Ok(mut map) = self.leases.lock() {
            *map.entry(bot_id.to_string()).or_insert(0) += 1;
        }
        SandboxLease {
            workspace_id: workspace_id.to_string(),
            bot_id: bot_id.to_string(),
            db: self.db.clone(),
            leases: self.leases.clone(),
            last_activity: self.last_activity.clone(),
            touch_on_drop: false,
        }
    }

    pub fn record_activity_in_memory(&self, bot_id: &str) {
        if let Ok(mut act) = self.last_activity.lock() {
            act.insert(bot_id.to_string(), Utc::now());
        }
    }

    pub async fn touch_activity(&self, workspace_id: &str, bot_id: &str) {
        self.record_activity_in_memory(bot_id);
        let _ = repos::touch_sandbox_activity(&self.db, workspace_id, bot_id).await;
    }

    fn effective_last_active_at(
        &self,
        bot_id: &str,
        db_last_active_at: Option<&str>,
    ) -> Option<DateTime<Utc>> {
        let db_ts = db_last_active_at.and_then(|s| parse_rfc3339(s).ok());
        let mem_ts = self
            .last_activity
            .lock()
            .ok()
            .and_then(|m| m.get(bot_id).copied());
        match (db_ts, mem_ts) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Returns the live `SandboxHandle` only if the bot's Computer is currently running.
    /// Does **not** wake a stopped/paused sandbox and does **not** reset idle activity.
    pub async fn running_handle(
        &self,
        workspace_id: &str,
        bot_id: &str,
    ) -> Result<Option<SandboxHandle>> {
        let bot = repos::get_bot(&self.db, workspace_id, bot_id).await?;
        let desired_kind =
            SandboxKind::parse(&bot.sandbox_provider).unwrap_or_else(|| self.default_kind.clone());
        if !desired_kind.is_enabled() {
            return Err(CoreError::InvalidInput(
                "Bot Computer is disabled for this bot. Enable a Computer provider in Bot Settings to use screen, terminal, files, or sandbox commands.".to_string(),
            ));
        }

        let Some(row) = repos::get_sandbox_by_bot(&self.db, workspace_id, bot_id).await? else {
            return Ok(None);
        };
        if row.provider_type != desired_kind.as_str() || row.state != SandboxState::Running.as_str()
        {
            return Ok(None);
        }

        if let Some(cached) = self.handles.lock().await.get(bot_id).cloned()
            && cached.provider == desired_kind
            && cached.external_id == row.external_id
        {
            return Ok(Some(cached));
        }

        // Rehydrate handle from DB after a server restart if the container is still running.
        let Some(mcp_url) = row.mcp_url.clone() else {
            return Ok(None);
        };
        let provider = self.provider_for(&desired_kind)?;
        let health = provider.health(&row.external_id).await?;
        if health.state != SandboxState::Running {
            let _ = repos::update_sandbox_state(
                &self.db,
                workspace_id,
                bot_id,
                health.state.as_str(),
                None,
            )
            .await;
            return Ok(None);
        }

        let Some(blob) = row.encrypted_cua_token_blob.as_ref() else {
            return Ok(None);
        };
        let token = self.cipher.decrypt_str(blob)?;
        let handle = SandboxHandle {
            provider: desired_kind,
            external_id: row.external_id,
            volume_name: row.volume_name,
            mcp_url,
            cua_env_token: token,
            state: SandboxState::Running,
        };
        self.handles
            .lock()
            .await
            .insert(bot_id.to_string(), handle.clone());
        Ok(Some(handle))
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
                self.record_activity_in_memory(bot_id);
                self.handles
                    .lock()
                    .await
                    .insert(bot_id.to_string(), handle.clone());
                if !already_running {
                    self.mirror_skills_to_provider(&provider, &handle, workspace_id, bot_id)
                        .await;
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

    /// Mirrors the bot's host `skills/` directory into `/home/cua/workspace/.agents/skills/`
    /// if (and only if) the bot's Computer sandbox is currently running. Never wakes a stopped sandbox.
    pub async fn sync_skills_if_running(&self, workspace_id: &str, bot_id: &str) {
        if self.skills_loader.is_none() {
            return;
        }
        let Ok(Some(handle)) = self.running_handle(workspace_id, bot_id).await else {
            return;
        };
        let Ok(provider) = self.provider_for(&handle.provider) else {
            return;
        };
        self.mirror_skills_to_provider(&provider, &handle, workspace_id, bot_id)
            .await;
    }

    async fn mirror_skills_to_provider(
        &self,
        provider: &Arc<dyn SandboxProvider>,
        handle: &SandboxHandle,
        workspace_id: &str,
        bot_id: &str,
    ) {
        let Some(loader) = self.skills_loader.clone() else {
            return;
        };
        let ws = workspace_id.to_string();
        let bot = bot_id.to_string();
        let files = match tokio::task::spawn_blocking(move || loader(&ws, &bot)).await {
            Ok(Ok(f)) => f,
            Ok(Err(e)) => {
                tracing::warn!(
                    target: "kbots_sandbox::manager",
                    workspace_id,
                    bot_id,
                    error = %e,
                    "failed to collect bot skill files for sandbox mirror"
                );
                return;
            }
            Err(e) => {
                tracing::warn!(
                    target: "kbots_sandbox::manager",
                    workspace_id,
                    bot_id,
                    error = %e,
                    "bot skill collection task failed"
                );
                return;
            }
        };

        // Remove stale mirrored skills first (ignore NotFound when directory doesn't exist yet)
        if let Err(e) = provider.delete_file(handle, ".agents/skills").await
            && !matches!(e, CoreError::NotFound(_))
        {
            tracing::warn!(
                target: "kbots_sandbox::manager",
                workspace_id,
                bot_id,
                error = %e,
                "failed to clean previous sandbox .agents/skills directory"
            );
        }

        for (rel_path, bytes) in &files {
            let target = format!(".agents/skills/{rel_path}");
            if let Err(e) = provider.write_file(handle, &target, bytes).await {
                tracing::warn!(
                    target: "kbots_sandbox::manager",
                    workspace_id,
                    bot_id,
                    path = %target,
                    error = %e,
                    "failed to mirror skill file into sandbox"
                );
            }
        }
    }

    pub async fn acquire_lease(
        &self,
        workspace_id: &str,
        bot_id: &str,
    ) -> Result<(SandboxHandle, SandboxLease)> {
        let mut lease = self.create_lease(workspace_id, bot_id);
        let handle = self
            .ensure_bot_sandbox_running(workspace_id, bot_id)
            .await?;
        lease.touch_on_drop = true;
        self.touch_activity(workspace_id, bot_id).await;
        Ok((handle, lease))
    }

    /// Lazily wakes the bot's Computer for `turn_id` and holds a single deduplicated
    /// `SandboxLease` for the remainder of the turn (released synchronously by [`Self::release_turn_leases`]).
    /// Turns that never invoke a Computer tool never call this method and never boot a container.
    pub async fn acquire_turn_lease(
        &self,
        workspace_id: &str,
        bot_id: &str,
        turn_id: &str,
    ) -> Result<SandboxHandle> {
        let (handle, lease) = self.acquire_lease(workspace_id, bot_id).await?;
        let mut guard = self.turn_leases.lock().unwrap_or_else(|e| e.into_inner());
        let per_turn = guard.entry(turn_id.to_string()).or_default();
        // Keep at most one long-lived lease per (turn_id, bot_id); if already held,
        // drop the extra lease immediately (which still refreshes activity).
        per_turn.entry(bot_id.to_string()).or_insert(lease);
        Ok(handle)
    }

    /// Synchronously releases any lazy Computer leases acquired during `turn_id`, starting
    /// the idle shutdown countdown from the end of the turn.
    pub fn release_turn_leases(&self, turn_id: &str) {
        let removed = self
            .turn_leases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(turn_id);
        drop(removed);
    }

    /// Synchronously releases a lazy Computer lease for a single `(turn_id, bot_id)` pair
    /// without bumping activity timestamps (e.g. when an agent explicitly powers off its own Computer).
    pub fn release_turn_lease_for_bot(&self, turn_id: &str, bot_id: &str) {
        let mut removed = {
            let mut guard = self.turn_leases.lock().unwrap_or_else(|e| e.into_inner());
            let lease = guard
                .get_mut(turn_id)
                .and_then(|per_turn| per_turn.remove(bot_id));
            if guard.get(turn_id).is_some_and(|m| m.is_empty()) {
                guard.remove(turn_id);
            }
            lease
        };
        if let Some(ref mut lease) = removed {
            lease.touch_on_drop = false;
        }
        drop(removed);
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
        self.notify_stopped(bot_id);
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
        self.notify_stopped(bot_id);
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
        if let Ok(mut act) = self.last_activity.lock() {
            act.remove(bot_id);
        }
        if let Ok(mut notifiers) = self.stop_notifiers.lock()
            && let Some(tx) = notifiers.remove(bot_id)
        {
            let _ = tx.send(());
        }
        drop(_guard);
        self.bot_locks.lock().await.remove(bot_id);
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
                idle_timeout_secs: None,
                idle_shutdown_at: None,
                error_message: None,
            });
        }

        let effective_ttl = self.resolve_idle_timeout(&bot.sandbox_config_json);
        let idle_timeout_secs = effective_ttl.map(|d| d.as_secs());
        let row = repos::get_sandbox_by_bot(&self.db, workspace_id, bot_id).await?;

        match row {
            Some(r) if SandboxKind::parse(&r.provider_type) == Some(desired_kind.clone()) => {
                let state = SandboxState::parse(&r.state).unwrap_or(SandboxState::Stopped);
                let eff_last = self.effective_last_active_at(bot_id, Some(&r.last_active_at));
                let last_active_str = eff_last
                    .map(|dt| dt.to_rfc3339())
                    .or(Some(r.last_active_at));
                let idle_shutdown_at = if state == SandboxState::Running && leases == 0 {
                    match (eff_last, effective_ttl) {
                        (Some(last), Some(ttl)) => chrono::Duration::from_std(ttl)
                            .ok()
                            .map(|cd| (last + cd).to_rfc3339()),
                        _ => None,
                    }
                } else {
                    None
                };

                Ok(SandboxStatusSummary {
                    bot_id: bot_id.to_string(),
                    provider: desired_kind,
                    state,
                    external_id: Some(r.external_id),
                    volume_name: Some(r.volume_name),
                    active_leases: leases,
                    agent_turn_active,
                    last_active_at: last_active_str,
                    idle_timeout_secs,
                    idle_shutdown_at,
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
                idle_timeout_secs,
                idle_shutdown_at: None,
                error_message: None,
            }),
        }
    }

    /// Stops any running or paused sandbox whose `active_leases == 0` AND
    /// `now - last_active_at >= effective_idle_timeout` (releasing container RAM and ports
    /// while preserving its persistent `/home/cua/workspace` volume).
    pub async fn sweep_idle_sandboxes_at(&self, now: DateTime<Utc>) -> Result<Vec<String>> {
        let rows = repos::list_sandboxes_all(&self.db).await?;
        let mut stopped_bots = Vec::new();
        for row in rows {
            if row.state != SandboxState::Running.as_str()
                && row.state != SandboxState::Paused.as_str()
            {
                continue;
            }
            if self.active_lease_count(&row.bot_id) > 0 {
                continue;
            }
            let effective_ttl = match repos::get_bot(&self.db, &row.workspace_id, &row.bot_id).await
            {
                Ok(bot) => self.resolve_idle_timeout(&bot.sandbox_config_json),
                Err(_) => {
                    if self.idle_ttl.is_zero() {
                        None
                    } else {
                        Some(self.idle_ttl)
                    }
                }
            };
            let Some(ttl) = effective_ttl else {
                continue;
            };
            if let Some(last) =
                self.effective_last_active_at(&row.bot_id, Some(&row.last_active_at))
            {
                let elapsed = now.signed_duration_since(last);
                if elapsed.to_std().unwrap_or_default() >= ttl {
                    match self.stop_bot_sandbox(&row.workspace_id, &row.bot_id).await {
                        Ok(()) => {
                            tracing::info!(
                                target: "kbots_sandbox::manager",
                                workspace_id = %row.workspace_id,
                                bot_id = %row.bot_id,
                                idle_timeout_secs = ttl.as_secs(),
                                "stopped idle bot computer sandbox"
                            );
                            stopped_bots.push(row.bot_id);
                        }
                        Err(e) => {
                            tracing::warn!(
                                target: "kbots_sandbox::manager",
                                workspace_id = %row.workspace_id,
                                bot_id = %row.bot_id,
                                error = %e,
                                "failed to stop idle bot computer sandbox"
                            );
                        }
                    }
                }
            }
        }
        if !stopped_bots.is_empty() {
            tracing::info!(
                target: "kbots_sandbox::manager",
                stopped_count = stopped_bots.len(),
                stopped_bots = ?stopped_bots,
                "idle sandbox sweeper stopped inactive sandboxes"
            );
        }
        Ok(stopped_bots)
    }

    pub fn spawn_idle_sweeper(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let mgr = self.clone();
        let tick_duration = if self.idle_ttl.is_zero() {
            Duration::from_secs(30)
        } else {
            (self.idle_ttl / 4).clamp(Duration::from_secs(1), Duration::from_secs(30))
        };
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(tick_duration);
            interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
            // Consume immediate tick at t=0 so the first sweep runs after one interval.
            interval.tick().await;
            loop {
                interval.tick().await;
                if let Err(e) = mgr.sweep_idle_sandboxes_at(Utc::now()).await {
                    tracing::warn!(error = %e, "idle sandbox sweep error");
                }
            }
        })
    }

    // Convenience wrappers delegating operations through the bot's active provider.
    // Each holds a short-lived lease so active operations wake on demand, stay protected
    // from idle shutdown while running, and refresh `last_active_at` on completion.

    pub async fn screenshot(&self, workspace_id: &str, bot_id: &str) -> Result<Vec<u8>> {
        let (handle, _lease) = self.acquire_lease(workspace_id, bot_id).await?;
        let provider = self.provider_for(&handle.provider)?;
        provider.screenshot(&handle).await
    }

    pub async fn send_input(
        &self,
        workspace_id: &str,
        bot_id: &str,
        input: DesktopInput,
    ) -> Result<()> {
        let (handle, _lease) = self.acquire_lease(workspace_id, bot_id).await?;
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
        let (handle, _lease) = self.acquire_lease(workspace_id, bot_id).await?;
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
        let (handle, _lease) = self.acquire_lease(workspace_id, bot_id).await?;
        let provider = self.provider_for(&handle.provider)?;
        provider.list_files(&handle, path).await
    }

    pub async fn read_file(&self, workspace_id: &str, bot_id: &str, path: &str) -> Result<Vec<u8>> {
        let (handle, _lease) = self.acquire_lease(workspace_id, bot_id).await?;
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
        let (handle, _lease) = self.acquire_lease(workspace_id, bot_id).await?;
        let provider = self.provider_for(&handle.provider)?;
        provider.write_file(&handle, path, data).await
    }

    pub async fn delete_file(&self, workspace_id: &str, bot_id: &str, path: &str) -> Result<()> {
        let (handle, _lease) = self.acquire_lease(workspace_id, bot_id).await?;
        let provider = self.provider_for(&handle.provider)?;
        provider.delete_file(&handle, path).await
    }

    /// Wakes the bot's Computer if needed and opens an interactive PTY stream.
    /// Does not hold a permanent lease across idle periods; callers should refresh activity
    /// on PTY I/O and close the stream when [`Self::subscribe_stop`] fires.
    pub async fn open_pty(
        &self,
        workspace_id: &str,
        bot_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<PtyStream> {
        let (handle, _setup_lease) = self.acquire_lease(workspace_id, bot_id).await?;
        let provider = self.provider_for(&handle.provider)?;
        provider.open_pty(&handle, cols, rows).await
    }
}
