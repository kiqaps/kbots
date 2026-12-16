pub mod api;
pub mod auth;
pub mod chat;
pub mod computer;
pub mod cua_mcp;
pub mod env_mcp;
pub mod error;
pub mod integrations;
pub mod mentions;
pub mod observability;
pub mod providers;
pub mod routines;
pub mod skills;
pub mod teams;

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use kbots_core::{
    LogHub, MCP_PROTOCOL_VERSION, McpServerConfig, Result as CoreResult, SandboxKind, SecretCipher,
};
use kbots_db::{BotRow, DbPool, repos};
use kbots_emulators::{EmulatorCluster, EmulatorClusterInfo};
use kbots_harness::{OAuthManager, resolve_bot_llm_info};
use kbots_integrations::IntegrationRegistry;
use kbots_memory::{
    BotWorkspaceManager, extract_explicit_skill_mentions, render_activated_skill_content,
    render_skills_catalog_section,
};
use kbots_routines::{
    InternalMcpState, RoutineScheduler, handle_internal_mcp, mint_internal_mcp_token_for_team_turn,
};
pub use kbots_sandbox::DEFAULT_SANDBOX_IDLE_TIMEOUT_SECS;
use kbots_sandbox::{DockerCuaProvider, EmulatorCuaProvider, SandboxManager};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tower_http::cors::{Any, CorsLayer};
use utoipa::{OpenApi, ToSchema};

use crate::chat::{PreparedTurnContext, RegistryHarnessResolver, TurnContextHook, TurnCoordinator};

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub db_path: PathBuf,
    pub dev_no_auth: bool,
    pub emulator_mode: bool,
    pub web_dir: Option<PathBuf>,
    pub sandbox_idle_timeout_secs: u64,
    pub log_hub: Option<LogHub>,
}

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
#[allow_missing = true]
struct EmbeddedWebAssets;

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 3000,
            db_path: PathBuf::from(".kbots/kbots.db"),
            dev_no_auth: false,
            emulator_mode: false,
            web_dir: None,
            sandbox_idle_timeout_secs: DEFAULT_SANDBOX_IDLE_TIMEOUT_SECS,
            log_hub: None,
        }
    }
}

impl ServerConfig {
    pub fn validate(&self) -> anyhow::Result<SocketAddr> {
        let ip: IpAddr = if self.host == "localhost" {
            "127.0.0.1".parse()?
        } else {
            self.host
                .parse()
                .map_err(|e| anyhow::anyhow!("invalid bind host '{}': {e}", self.host))?
        };
        if self.dev_no_auth && !ip.is_loopback() {
            anyhow::bail!(
                "--dev-no-auth strictly requires a loopback bind address (127.0.0.1 or ::1); got {}",
                self.host
            );
        }
        Ok(SocketAddr::new(ip, self.port))
    }

    pub fn data_dir(&self) -> PathBuf {
        self.db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(".kbots"))
    }
}

/// RAII guard that synchronously releases any lazy Computer leases acquired during a turn
/// (without ever acquiring a lease or booting the sandbox if no Computer tool was called).
struct LazyTurnLeaseGuard {
    sandboxes: Arc<SandboxManager>,
    turn_id: String,
}

impl Drop for LazyTurnLeaseGuard {
    fn drop(&mut self) {
        self.sandboxes.release_turn_leases(&self.turn_id);
    }
}

struct SandboxTurnHook {
    db: DbPool,
    sandboxes: Arc<SandboxManager>,
    integrations: Arc<IntegrationRegistry>,
    workspaces: Arc<BotWorkspaceManager>,
    cipher: SecretCipher,
    internal_base_url: Arc<RwLock<Option<String>>>,
    emulator_mode: bool,
}

fn render_bot_identity_section(
    bot_name: &str,
    provider: Option<&str>,
    model: Option<&str>,
) -> Option<String> {
    let mut lines = Vec::new();
    let name = bot_name.trim();
    if !name.is_empty() {
        lines.push(format!("- Bot name: {name}"));
    }
    if let Some(p) = provider.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("- LLM provider: {p}"));
    }
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("- Model: {m}"));
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!("## Identity\n{}", lines.join("\n")))
}

async fn render_environment_management_section(
    db: &DbPool,
    workspace_id: &str,
    bot: &BotRow,
) -> String {
    let workspace_label = repos::get_workspace(db, workspace_id)
        .await
        .map(|ws| format!("{} (id: `{}`)", ws.name, ws.id))
        .unwrap_or_else(|_| format!("`{workspace_id}`"));
    format!(
        "## Environment Management\n\
         You are authorized as a **kbots Environment Manager** with full workspace owner permissions for workspace {workspace_label}.\n\
         - Your bot ID is `{}` and your mention handle is `@{}`.\n\
         - You have access to the `kbots_env` MCP tools to inspect and manage every aspect of kbots — including bots, teams, LLM providers, integrations, skills, routines, sandboxes, memories, workspace settings, users, notifications, system logs, and any new features added to kbots in the future:\n\
           1. `api_list`: Discover all available kbots REST API endpoints and tags from the live OpenAPI specification (optionally filter by `tag` or `query`).\n\
           2. `api_describe`: Inspect exact path/query parameters, request body JSON schema, enums, required fields, and response schemas for any endpoint before calling it.\n\
           3. `api_request`: Execute any `/api/...` request (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`) with workspace owner privileges.\n\
           4. `chat_with_bot`: Send a message to another bot (by `bot_id`, `bot_handle`, or `thread_id`) or a team (`team_id`) and await their reply directly.\n\
         - Always inspect unfamiliar endpoints with `api_list` / `api_describe` instead of guessing paths or request fields.\n\
         - When creating `rig` bots via `POST /api/bots`, remember `harness_model` is required (you can inspect available providers/models via `/api/providers` and `/api/providers/discover-models`).\n\
         - Verify target IDs carefully before destructive actions (deleting bots, teams, providers, skills, or integrations).",
        bot.id, bot.slug
    )
}

async fn render_team_context_section(
    db: &DbPool,
    workspace_id: &str,
    team_id: &str,
    current_bot: &BotRow,
    sandbox_available: bool,
) -> Option<String> {
    let team = repos::get_team(db, workspace_id, team_id).await.ok()?;
    let team_bots = repos::list_team_bots(db, workspace_id, team_id)
        .await
        .unwrap_or_default();
    let users = repos::list_workspace_users(db, workspace_id)
        .await
        .unwrap_or_default();

    let mut lines = Vec::new();
    lines.push(format!("## Team Context: {}", team.name));
    if !team.description.trim().is_empty() {
        lines.push(format!("Team description: {}", team.description.trim()));
    }
    if !team.system_prompt.trim().is_empty() {
        lines.push(format!(
            "\n### Team Instructions\n{}",
            team.system_prompt.trim()
        ));
    }

    lines.push("\n### Team Member Bots".to_string());
    for b in &team_bots {
        let self_tag = if b.id == current_bot.id { " (you)" } else { "" };
        let desc = b.description.trim();
        if desc.is_empty() {
            lines.push(format!("- {} (@{}){}", b.name, b.slug, self_tag));
        } else {
            lines.push(format!("- {} (@{}){} — {}", b.name, b.slug, self_tag, desc));
        }
    }

    if !users.is_empty() {
        lines.push("\n### Human Users".to_string());
        for u in &users {
            lines.push(format!("- {} (@{})", u.display_name, u.handle));
        }
    }

    lines.push(
        "\n### Team Collaboration & Mention Rules\n\
        - You are collaborating in a shared team thread. Messages in history are prefixed with `[User: Name (@handle)]` or `[Bot: Name (@handle)]`.\n\
        - Bots in this team ONLY respond when explicitly mentioned via `@handle` (or `@all` for all other bots).\n\
        - To ask another bot to take action, review work, or reply, include their `@handle` in your message. Do NOT mention a bot's `@handle` unless you want them to respond (wrap `@handle` in backticks if merely referring to it without triggering them).\n\
        - To notify a human user (for input, approval, or when work is ready for them), mention their `@handle` in your message.\n\
        - Shared Team Workspace: Use `team_file_list`, `team_file_read`, `team_file_write`, `team_file_delete`, and `team_file_move` to create, read, and review shared files and deliverables with the team."
            .to_string(),
    );
    if sandbox_available {
        lines.push(
            "- Computer Sync: You also have `team_file_push_from_sandbox` and `team_file_pull_to_sandbox` to copy files (including binary files) between your personal Computer (`/home/cua/workspace`) and the team's shared workspace."
                .to_string(),
        );
    }

    Some(lines.join("\n"))
}

#[async_trait::async_trait]
impl TurnContextHook for SandboxTurnHook {
    async fn prepare_turn(
        &self,
        workspace_id: &str,
        bot: &BotRow,
        thread_id: &str,
        team_id: Option<&str>,
        turn_id: &str,
        user_message: &str,
    ) -> CoreResult<PreparedTurnContext> {
        let mut servers = Vec::new();
        let mut lease_guard: Option<Box<dyn Send + Sync>> = None;
        let mut sandbox_available = false;
        let mut system_context_note = None;
        let mut computer_unavailable_reason = None;

        let computer_enabled = self.sandboxes.is_kind_enabled(&bot.sandbox_provider);
        let base_url_opt = self.internal_base_url.read().await.clone();

        // 1. Optional Cua Sandbox /mcp
        // When an internal HTTP base URL is available (all normal server runs), wire the lazy
        // `/mcp/cua` proxy so the Bot Computer stays powered off until a tool actually uses it.
        // Only fall back to eager `acquire_lease` for in-process unit tests without an HTTP server.
        let mut use_lazy_cua_proxy = false;
        if computer_enabled {
            if base_url_opt.is_some() {
                sandbox_available = true;
                use_lazy_cua_proxy = true;
                lease_guard = Some(Box::new(LazyTurnLeaseGuard {
                    sandboxes: self.sandboxes.clone(),
                    turn_id: turn_id.to_string(),
                }));
            } else {
                match self.sandboxes.acquire_lease(workspace_id, &bot.id).await {
                    Ok((handle, lease)) => {
                        let mut cua_headers = BTreeMap::new();
                        cua_headers.insert(
                            "Authorization".to_string(),
                            format!("Bearer {}", handle.cua_env_token),
                        );
                        servers.push(McpServerConfig::Http {
                            name: "cua".to_string(),
                            url: handle.mcp_url,
                            headers: cua_headers,
                        });
                        lease_guard = Some(Box::new(lease));
                        sandbox_available = true;
                    }
                    Err(e) => {
                        let reason = e.to_string();
                        tracing::warn!(
                            workspace_id,
                            bot_id = %bot.id,
                            provider = %bot.sandbox_provider,
                            error = %reason,
                            "bot computer unavailable; continuing turn without computer tools"
                        );
                        system_context_note = Some(format!(
                            "Note: Your optional Linux Computer sandbox is currently unavailable ({reason}). Computer desktop, terminal, and workspace file tools are disabled for this turn, while chat, memory, routines, notifications, and attached integrations remain available. Only mention this if the user asks for something that requires the Computer."
                        ));
                        computer_unavailable_reason = Some(reason);
                    }
                }
            }
        }

        let turn_token = if base_url_opt.is_some() {
            Some(mint_internal_mcp_token_for_team_turn(
                &self.cipher,
                workspace_id,
                &bot.id,
                thread_id,
                team_id,
                Some(turn_id),
                Duration::from_secs(60 * 15),
                sandbox_available,
            )?)
        } else {
            None
        };

        if use_lazy_cua_proxy && let (Some(base_url), Some(token)) = (&base_url_opt, &turn_token) {
            let mut cua_headers = BTreeMap::new();
            cua_headers.insert("Authorization".to_string(), format!("Bearer {token}"));
            servers.push(McpServerConfig::Http {
                name: "cua".to_string(),
                url: format!("{base_url}/mcp/cua"),
                headers: cua_headers,
            });
        }

        // 2. Internal kbots /mcp/internal
        if let (Some(base_url), Some(token)) = (&base_url_opt, &turn_token) {
            let mut kbots_headers = BTreeMap::new();
            kbots_headers.insert("Authorization".to_string(), format!("Bearer {token}"));
            servers.push(McpServerConfig::Http {
                name: "kbots".to_string(),
                url: format!("{base_url}/mcp/internal"),
                headers: kbots_headers,
            });
        }

        // 2b. Environment Management /mcp/environment (only for bots marked manages_environment)
        if bot.manages_environment != 0
            && let (Some(base_url), Some(token)) = (&base_url_opt, &turn_token)
        {
            let mut env_headers = BTreeMap::new();
            env_headers.insert("Authorization".to_string(), format!("Bearer {token}"));
            servers.push(McpServerConfig::Http {
                name: "kbots_env".to_string(),
                url: format!("{base_url}/mcp/environment"),
                headers: env_headers,
            });
        }

        // 3. Enabled bot-attached integrations (mcp_http, mcp_stdio, slack, github)
        if let Ok(attached) = repos::list_bot_integrations(&self.db, workspace_id, &bot.id).await {
            for row in attached {
                let cfg: serde_json::Value = serde_json::from_str(&row.config_json)
                    .unwrap_or_else(|_| serde_json::json!({}));
                let secrets = match &row.encrypted_secrets_blob {
                    Some(blob) => self
                        .cipher
                        .decrypt_json(blob)
                        .unwrap_or_else(|_| serde_json::json!({})),
                    None => serde_json::json!({}),
                };
                if row.kind == "slack" || row.kind == "github" {
                    if let (Some(base_url), Some(token)) = (&base_url_opt, &turn_token) {
                        let mut hdrs = BTreeMap::new();
                        hdrs.insert("Authorization".to_string(), format!("Bearer {token}"));
                        servers.push(McpServerConfig::Http {
                            name: row.kind.clone(),
                            url: format!("{base_url}/mcp/integrations/{}", row.id),
                            headers: hdrs,
                        });
                    }
                } else if let Ok(provider) = self.integrations.provider_for(&row.kind)
                    && let Ok(Some(mcp_cfg)) = provider
                        .build_mcp_config(&row.id, &row.name, &cfg, &secrets)
                        .await
                {
                    servers.push(mcp_cfg);
                }
            }
        }

        // 4. Auto-inject `## Identity` (bot name, resolved LLM provider, and model)
        let uses_emulator =
            bot.harness_type == "emulator" || (self.emulator_mode && bot.harness_type != "rig");
        let (provider_label, model_label) = if uses_emulator {
            let model = bot
                .harness_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("emulator")
                .to_string();
            (Some("emulator".to_string()), Some(model))
        } else {
            let harness_cfg: serde_json::Value = serde_json::from_str(&bot.harness_config_json)
                .unwrap_or_else(|_| serde_json::json!({}));
            match resolve_bot_llm_info(
                &self.db,
                &self.cipher,
                workspace_id,
                bot.harness_model.as_deref(),
                &harness_cfg,
            )
            .await
            {
                Ok(info) => (
                    Some(format!(
                        "{} ({})",
                        info.provider_name,
                        info.provider_kind.as_str()
                    )),
                    Some(info.model),
                ),
                Err(_) => {
                    let fallback_model = bot
                        .harness_model
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            harness_cfg
                                .get("model")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        });
                    (None, fallback_model)
                }
            }
        };
        let identity_section = render_bot_identity_section(
            &bot.name,
            provider_label.as_deref(),
            model_label.as_deref(),
        );

        let env_management_section = if bot.manages_environment != 0 {
            Some(render_environment_management_section(&self.db, workspace_id, bot).await)
        } else {
            None
        };

        let team_section = match team_id {
            Some(tid) => {
                render_team_context_section(&self.db, workspace_id, tid, bot, sandbox_available)
                    .await
            }
            None => None,
        };

        // 5. Auto-inject OptMem `## Memory` wake view (graceful on pending compressions)
        let workspaces = self.workspaces.clone();
        let ws_owned = workspace_id.to_string();
        let bot_owned = bot.id.clone();
        let (memory_section, discovered_skills) = tokio::task::spawn_blocking(move || {
            let store = workspaces.open_memory(&ws_owned, &bot_owned)?;
            let mem = store.render_wake_system_prompt()?;
            let skills = workspaces.discover_bot_skills(&ws_owned, &bot_owned)?;
            Ok::<_, kbots_core::CoreError>((mem, skills))
        })
        .await
        .map_err(|e| {
            kbots_core::CoreError::Internal(format!("memory/skills wake task failed: {e}"))
        })??;

        // Log any lenient skill discovery diagnostics (warnings/errors) without blocking the turn
        for diag in &discovered_skills.diagnostics {
            if diag.level == "error" {
                tracing::warn!(
                    target: "kbots_server::skills",
                    workspace_id,
                    bot_id = %bot.id,
                    path = %diag.path,
                    message = %diag.message,
                    "skipped invalid skill during bot workspace discovery"
                );
            } else {
                tracing::debug!(
                    target: "kbots_server::skills",
                    workspace_id,
                    bot_id = %bot.id,
                    path = %diag.path,
                    message = %diag.message,
                    "skill discovery diagnostic"
                );
            }
        }

        // 6. Agent Skills: Tier 1 catalog + explicit `/skill-name` activation + Step 5 thread persistence
        let skills_catalog_section = render_skills_catalog_section(&discovered_skills.skills);
        let available_skill_names: Vec<String> = discovered_skills
            .skills
            .iter()
            .map(|s| s.name.clone())
            .collect();
        let explicit_mentions =
            extract_explicit_skill_mentions(user_message, &available_skill_names);
        for mentioned in &explicit_mentions {
            let _ = repos::add_thread_active_skill(&self.db, thread_id, mentioned).await;
        }

        let active_skill_section = if !discovered_skills.skills.is_empty() {
            let active_rows = repos::list_thread_active_skills(&self.db, thread_id)
                .await
                .unwrap_or_default();
            if active_rows.is_empty() {
                None
            } else {
                let skills_by_name = discovered_skills.skills;
                let active_names: Vec<String> =
                    active_rows.into_iter().map(|r| r.skill_name).collect();
                let sb_enabled = sandbox_available;
                tokio::task::spawn_blocking(move || {
                    let mut blocks = Vec::new();
                    for name in &active_names {
                        if let Some(skill) = skills_by_name.iter().find(|s| &s.name == name)
                            && let Ok(rendered) = render_activated_skill_content(skill, sb_enabled)
                        {
                            blocks.push(rendered);
                        }
                    }
                    if blocks.is_empty() {
                        None
                    } else {
                        Some(format!(
                            "## Active Skills\n\nThe following skills are active for this conversation. Follow their instructions until the task is complete:\n\n{}",
                            blocks.join("\n\n")
                        ))
                    }
                })
                .await
                .unwrap_or(None)
            }
        } else {
            None
        };

        let mut sections = Vec::new();
        if let Some(identity) = identity_section {
            sections.push(identity);
        }
        if let Some(env_mgmt) = env_management_section {
            sections.push(env_mgmt);
        }
        if let Some(team_ctx) = team_section {
            sections.push(team_ctx);
        }
        sections.push(memory_section);
        if let Some(catalog) = skills_catalog_section {
            sections.push(catalog);
        }
        if let Some(active_skills) = active_skill_section {
            sections.push(active_skills);
        }
        if let Some(note) = system_context_note {
            sections.push(note);
        }
        let system_context_note = Some(sections.join("\n\n"));

        Ok(PreparedTurnContext {
            mcp_servers: servers,
            lease: lease_guard,
            system_context_note,
            computer_unavailable_reason,
        })
    }
}

#[derive(Clone)]
pub struct AppState {
    pub db: DbPool,
    pub cipher: SecretCipher,
    pub sandboxes: Arc<SandboxManager>,
    pub integrations: Arc<IntegrationRegistry>,
    pub workspaces: Arc<BotWorkspaceManager>,
    pub turns: Arc<TurnCoordinator>,
    pub scheduler: Arc<RoutineScheduler>,
    pub internal_mcp: Arc<InternalMcpState>,
    pub env_mcp: Arc<env_mcp::EnvMcpState>,
    pub cua_mcp: Arc<cua_mcp::CuaMcpProxy>,
    pub internal_base_url: Arc<RwLock<Option<String>>>,
    pub emulator_cluster_info: Arc<RwLock<Option<EmulatorClusterInfo>>>,
    pub oauth: Arc<OAuthManager>,
    pub device_auth_sessions: Arc<providers::DeviceAuthSessionStore>,
    pub shutdown: CancellationToken,
    pub auto_dispatch_webhooks: bool,
    pub dev_no_auth: bool,
    pub emulator_mode: bool,
    pub web_dir: Option<PathBuf>,
    pub log_hub: LogHub,
}

impl AppState {
    pub fn new(
        db: DbPool,
        cipher: SecretCipher,
        dev_no_auth: bool,
        emulator_mode: bool,
        web_dir: Option<PathBuf>,
    ) -> Self {
        Self::new_with_idle_timeout(
            db,
            cipher,
            dev_no_auth,
            emulator_mode,
            web_dir,
            Duration::from_secs(DEFAULT_SANDBOX_IDLE_TIMEOUT_SECS),
        )
    }

    pub fn new_with_data_dir(
        db: DbPool,
        cipher: SecretCipher,
        dev_no_auth: bool,
        emulator_mode: bool,
        web_dir: Option<PathBuf>,
        data_dir: impl Into<PathBuf>,
    ) -> Self {
        Self::new_with_oauth_and_data_dir(
            db,
            cipher,
            dev_no_auth,
            emulator_mode,
            web_dir,
            Duration::from_secs(DEFAULT_SANDBOX_IDLE_TIMEOUT_SECS),
            Arc::new(OAuthManager::new()),
            Some(data_dir.into()),
        )
    }

    pub fn new_with_idle_timeout(
        db: DbPool,
        cipher: SecretCipher,
        dev_no_auth: bool,
        emulator_mode: bool,
        web_dir: Option<PathBuf>,
        sandbox_idle_ttl: Duration,
    ) -> Self {
        Self::new_with_oauth(
            db,
            cipher,
            dev_no_auth,
            emulator_mode,
            web_dir,
            sandbox_idle_ttl,
            Arc::new(OAuthManager::new()),
        )
    }

    pub fn new_with_oauth(
        db: DbPool,
        cipher: SecretCipher,
        dev_no_auth: bool,
        emulator_mode: bool,
        web_dir: Option<PathBuf>,
        sandbox_idle_ttl: Duration,
        oauth: Arc<OAuthManager>,
    ) -> Self {
        Self::new_with_oauth_and_data_dir(
            db,
            cipher,
            dev_no_auth,
            emulator_mode,
            web_dir,
            sandbox_idle_ttl,
            oauth,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_oauth_and_data_dir(
        db: DbPool,
        cipher: SecretCipher,
        dev_no_auth: bool,
        emulator_mode: bool,
        web_dir: Option<PathBuf>,
        sandbox_idle_ttl: Duration,
        oauth: Arc<OAuthManager>,
        data_dir: Option<PathBuf>,
    ) -> Self {
        let default_sb_kind = if emulator_mode {
            SandboxKind::EmulatorCua
        } else {
            SandboxKind::DockerCua
        };
        let workspaces = Arc::new(match data_dir {
            Some(dir) => BotWorkspaceManager::new(dir),
            None => BotWorkspaceManager::new_temp()
                .expect("failed to initialize temporary bot workspace directory"),
        });
        let mut sb_mgr = SandboxManager::new(
            db.clone(),
            cipher.clone(),
            default_sb_kind,
            sandbox_idle_ttl,
        );
        sb_mgr.register_provider(Arc::new(EmulatorCuaProvider::default()));
        if let Ok(docker_provider) = DockerCuaProvider::new_auto() {
            sb_mgr.register_provider(Arc::new(docker_provider));
        }
        let ws_for_skills = workspaces.clone();
        sb_mgr.set_skills_loader(Arc::new(move |ws_id, bot_id| {
            ws_for_skills.collect_bot_skill_files(ws_id, bot_id)
        }));
        let sandboxes = Arc::new(sb_mgr);
        let integrations = Arc::new(IntegrationRegistry::new());
        let internal_base_url = Arc::new(RwLock::new(None));
        let emulator_cluster_info = Arc::new(RwLock::new(None));
        let cipher_arc = Arc::new(cipher.clone());

        let resolver = Arc::new(RegistryHarnessResolver::new(
            emulator_mode,
            db.clone(),
            cipher_arc,
            Arc::clone(&oauth),
        ));
        let hook = Arc::new(SandboxTurnHook {
            db: db.clone(),
            sandboxes: sandboxes.clone(),
            integrations: integrations.clone(),
            workspaces: workspaces.clone(),
            cipher: cipher.clone(),
            internal_base_url: internal_base_url.clone(),
            emulator_mode,
        });
        let turns = Arc::new(TurnCoordinator::new(db.clone(), resolver, Some(hook)));
        let routine_exec = Arc::new(routines::ServerRoutineExecutor {
            db: db.clone(),
            turns: turns.clone(),
        });
        let scheduler = Arc::new(RoutineScheduler::new(db.clone(), routine_exec));

        let turns_for_notif = turns.clone();
        let turns_for_unavail = turns.clone();
        let internal_mcp = Arc::new(
            InternalMcpState::new(
                db.clone(),
                cipher.clone(),
                sandboxes.clone(),
                scheduler.clone(),
                workspaces.clone(),
                Arc::new(move |notif| turns_for_notif.broadcast_notification(notif)),
            )
            .with_computer_unavailable_notifier(Arc::new(
                move |thread_id, message_id, reason| {
                    let turns = turns_for_unavail.clone();
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            turns
                                .publish_computer_unavailable(&thread_id, &message_id, &reason)
                                .await;
                        });
                    }
                },
            )),
        );
        let env_mcp = Arc::new(env_mcp::EnvMcpState::new());
        let cua_mcp = Arc::new(cua_mcp::CuaMcpProxy::new());
        let device_auth_sessions = Arc::new(providers::DeviceAuthSessionStore::new());

        Self {
            db,
            cipher,
            sandboxes,
            integrations,
            workspaces,
            turns,
            scheduler,
            internal_mcp,
            env_mcp,
            cua_mcp,
            internal_base_url,
            emulator_cluster_info,
            oauth,
            device_auth_sessions,
            shutdown: CancellationToken::new(),
            auto_dispatch_webhooks: true,
            dev_no_auth,
            emulator_mode,
            web_dir,
            log_hub: LogHub::new_unattached(),
        }
    }

    pub fn with_log_hub(mut self, log_hub: LogHub) -> Self {
        self.log_hub = log_hub;
        self
    }

    pub async fn set_internal_base_url(&self, base_url: String) {
        *self.internal_base_url.write().await = Some(base_url);
    }

    pub fn trigger_shutdown(&self) {
        self.shutdown.cancel();
        self.scheduler.shutdown();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub emulator_mode: bool,
    pub dev_no_auth: bool,
    pub mcp_protocol_version: String,
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "kbots API",
        description = "Self-hosted multi-bot AI workspace API"
    ),
    paths(
        health,
        auth::auth_status,
        auth::auth_setup,
        auth::auth_login,
        auth::auth_logout,
        auth::auth_change_password,
        auth::update_my_profile,
        auth::list_api_tokens,
        auth::create_api_token,
        auth::delete_api_token,
        auth::list_workspace_users,
        auth::create_workspace_user,
        auth::list_workspace_members,
        auth::get_workspace_settings,
        auth::update_workspace_settings,
        api::list_bots,
        api::create_bot,
        api::get_bot,
        api::update_bot,
        api::delete_bot,
        teams::list_teams,
        teams::create_team,
        teams::get_team,
        teams::update_team,
        teams::delete_team,
        teams::add_team_member,
        teams::remove_team_member,
        teams::list_team_threads,
        teams::create_team_thread,
        teams::list_team_files,
        teams::read_team_file,
        teams::write_team_file,
        teams::mkdir_team_files,
        teams::move_team_file,
        teams::delete_team_file,
        api::list_bot_threads,
        api::create_bot_thread,
        api::get_thread,
        api::update_thread,
        api::delete_thread,
        api::list_thread_messages,
        api::send_thread_message,
        api::stream_thread,
        api::cancel_thread_turn,
        api::get_bot_memory,
        api::recall_bot_memory,
        api::zoom_bot_memory,
        api::create_bot_memory_note,
        api::forget_bot_memory_summary,
        api::update_bot_memory_config,
        api::list_notifications,
        api::mark_notification_read,
        api::workspace_events,
        api::system_harnesses,
        api::probe_system_harness,
        providers::list_providers,
        providers::create_provider,
        providers::update_provider,
        providers::delete_provider,
        providers::probe_provider,
        providers::discover_provider_models,
        providers::start_openai_oauth_device,
        providers::poll_openai_oauth_device,
        providers::disconnect_provider,
        api::system_sandboxes,
        api::pull_system_sandbox_image,
        observability::get_system_logs,
        observability::stream_system_logs,
        observability::get_system_logs_config,
        observability::update_system_logs_filter,
        computer::get_sandbox,
        computer::start_sandbox,
        computer::stop_sandbox,
        computer::restart_sandbox,
        computer::get_screenshot,
        computer::send_screen_input,
        computer::screen_stream_ws,
        computer::terminal_ws,
        computer::list_sandbox_files,
        computer::read_sandbox_file,
        computer::write_sandbox_file,
        computer::delete_sandbox_file,
        routines::list_bot_routines,
        routines::create_bot_routine,
        routines::get_routine,
        routines::update_routine,
        routines::delete_routine,
        routines::trigger_routine_now,
        routines::list_routine_runs,
        routines::rotate_routine_secret,
        routines::inbound_routine_webhook,
        integrations::list_integrations,
        integrations::create_integration,
        integrations::update_integration,
        integrations::delete_integration,
        integrations::test_integration,
        integrations::list_bot_integrations,
        integrations::set_bot_integrations,
        integrations::list_integration_subscriptions,
        integrations::create_integration_subscription,
        integrations::delete_integration_subscription,
        integrations::system_emulators,
        skills::list_skills,
        skills::create_skill,
        skills::get_skill,
        skills::update_skill,
        skills::delete_skill,
        skills::read_skill_file,
        skills::upsert_skill_file,
        skills::delete_skill_file,
        skills::list_bot_skills,
        skills::set_bot_skills,
        skills::attach_bot_skill,
        skills::detach_bot_skill,
        skills::list_thread_active_skills,
    ),
    components(schemas(
        HealthResponse,
        error::ErrorBody,
        auth::AuthStatusResponse,
        auth::SetupRequest,
        auth::AuthSessionResponse,
        auth::LoginRequest,
        auth::ChangePasswordRequest,
        auth::CreateApiTokenRequest,
        auth::CreateApiTokenResponse,
        auth::CreateWorkspaceUserRequest,
        auth::CreateWorkspaceUserResponse,
        auth::UpdateMyProfileRequest,
        auth::WorkspaceMemberSummary,
        auth::WorkspaceSettingsResponse,
        auth::UpdateWorkspaceSettingsRequest,
        api::BotResponse,
        api::CreateBotRequest,
        api::UpdateBotRequest,
        teams::TeamResponse,
        teams::CreateTeamRequest,
        teams::UpdateTeamRequest,
        teams::AddTeamMemberRequest,
        teams::TeamMkdirRequest,
        teams::TeamMoveFileRequest,
        api::CreateThreadRequest,
        api::UpdateThreadRequest,
        api::SendMessageRequest,
        api::SendMessageResponse,
        api::CreateMemoryNoteRequest,
        chat::SequencedSseEvent,
        kbots_db::WorkspaceRow,
        kbots_db::PublicUser,
        kbots_db::ApiTokenRow,
        kbots_db::ThreadRow,
        kbots_db::MessageRow,
        kbots_memory::WakeView,
        kbots_memory::WakeItem,
        kbots_memory::MemoryEntry,
        kbots_memory::PendingCompression,
        kbots_memory::OptMemConfig,
        kbots_memory::OptMemConfigUpdate,
        kbots_memory::NoteResult,
        kbots_memory::RecallResult,
        kbots_memory::ZoomResult,
        kbots_memory::ForgetResult,
        kbots_db::NotificationRow,
        kbots_db::RoutineRunRow,
        routines::RoutineResponse,
        routines::CreateRoutineRequest,
        routines::CreateRoutineResponse,
        routines::UpdateRoutineRequest,
        routines::RotateSecretResponse,
        integrations::IntegrationResponse,
        integrations::CreateIntegrationRequest,
        integrations::UpdateIntegrationRequest,
        integrations::SetBotIntegrationsRequest,
        integrations::CreateSubscriptionRequest,
        integrations::EmulatorEndpointsResponse,
        kbots_db::RoutineEventSubscriptionRow,
        kbots_core::IntegrationTestResult,
        kbots_core::HarnessKind,
        kbots_core::HarnessAvailability,
        kbots_core::ProbeHarnessRequest,
        kbots_core::LlmProviderKind,
        kbots_core::OpenAiApiMode,
        kbots_core::RigBotHarnessConfig,
        kbots_harness::ProviderProbeResult,
        providers::LlmProviderResponse,
        providers::CreateLlmProviderRequest,
        providers::UpdateLlmProviderRequest,
        providers::DiscoverModelsRequest,
        providers::StartDeviceAuthRequest,
        providers::StartDeviceAuthResponse,
        providers::PollDeviceAuthRequest,
        providers::PollDeviceAuthResponse,
        providers::DisconnectProviderResponse,
        kbots_core::SandboxKind,
        kbots_core::SandboxState,
        kbots_core::SandboxHealth,
        kbots_core::DesktopInput,
        kbots_core::FileEntry,
        kbots_sandbox::SandboxSystemProbe,
        kbots_sandbox::SandboxStatusSummary,
        kbots_core::IntegrationKind,
        kbots_core::LogEntry,
        kbots_core::LogSpanSummary,
        kbots_core::LogStats,
        kbots_core::LogLevelCounts,
        observability::SystemLogsResponse,
        observability::UpdateLogFilterRequest,
        kbots_db::SkillBotRef,
        kbots_db::ThreadActiveSkillRow,
        kbots_memory::SkillResourceFile,
        kbots_memory::SkillFileInput,
        skills::SkillSummaryResponse,
        skills::SkillDetailResponse,
        skills::CreateSkillRequest,
        skills::UpdateSkillRequest,
        skills::UpsertSkillFileRequest,
        skills::SkillFileContentResponse,
        skills::SetBotSkillsRequest,
    ))
)]
pub struct ApiDoc;

pub fn openapi_json() -> String {
    serde_json::to_string_pretty(&ApiDoc::openapi()).expect("OpenAPI serialization must succeed")
}

#[utoipa::path(
    get,
    path = "/api/health",
    tag = "system",
    responses(
        (status = 200, description = "Service is healthy", body = HealthResponse)
    )
)]
pub async fn health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        emulator_mode: state.emulator_mode,
        dev_no_auth: state.dev_no_auth,
        mcp_protocol_version: MCP_PROTOCOL_VERSION.to_string(),
    })
}

async fn serve_openapi() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], openapi_json())
}

fn build_static_response(path: &str, bytes: Vec<u8>) -> Response {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let mut resp = Response::new(axum::body::Body::from(bytes));
    if let Ok(val) = HeaderValue::from_str(mime.as_ref()) {
        resp.headers_mut().insert(header::CONTENT_TYPE, val);
    }
    let cache = if path.starts_with("assets/") {
        HeaderValue::from_static("public, max-age=31536000, immutable")
    } else {
        HeaderValue::from_static("no-cache")
    };
    resp.headers_mut().insert(header::CACHE_CONTROL, cache);
    resp
}

async fn spa_fallback(State(state): State<Arc<AppState>>, uri: Uri) -> Response {
    let path = uri.path();
    if path.starts_with("/api/") || path == "/api" || path.starts_with("/mcp/") {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }

    let rel = path.trim_start_matches('/');

    // 1. Optional disk override via --web-dir
    if let Some(web_dir) = &state.web_dir {
        if !rel.is_empty() && !rel.contains("..") {
            let candidate = web_dir.join(rel);
            if candidate.is_file()
                && let Ok(bytes) = tokio::fs::read(&candidate).await
            {
                return build_static_response(rel, bytes);
            }
        }

        let index = web_dir.join("index.html");
        if index.is_file()
            && let Ok(bytes) = tokio::fs::read(&index).await
        {
            return build_static_response("index.html", bytes);
        }
    }

    // 2. Embedded production PWA assets (rust-embed)
    if !rel.is_empty()
        && !rel.contains("..")
        && let Some(file) = EmbeddedWebAssets::get(rel)
    {
        return build_static_response(rel, file.data.into_owned());
    }

    if let Some(index) = EmbeddedWebAssets::get("index.html") {
        return build_static_response("index.html", index.data.into_owned());
    }

    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        "<!doctype html><html><head><title>kbots</title></head><body><h1>kbots server</h1><p>Build web/dist to serve the UI.</p></body></html>",
    )
        .into_response()
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let internal_mcp_router = Router::new()
        .route("/mcp/internal", post(handle_internal_mcp))
        .with_state(state.internal_mcp.clone());

    Router::new()
        .route("/api/health", get(health))
        .route("/api/openapi.json", get(serve_openapi))
        // Auth & Workspace Users
        .route("/api/auth/status", get(auth::auth_status))
        .route("/api/auth/setup", post(auth::auth_setup))
        .route("/api/auth/login", post(auth::auth_login))
        .route("/api/auth/logout", post(auth::auth_logout))
        .route(
            "/api/auth/me",
            axum::routing::patch(auth::update_my_profile),
        )
        .route(
            "/api/auth/change-password",
            post(auth::auth_change_password),
        )
        .route(
            "/api/auth/tokens",
            get(auth::list_api_tokens).post(auth::create_api_token),
        )
        .route("/api/auth/tokens/{id}", delete(auth::delete_api_token))
        .route(
            "/api/workspace/users",
            get(auth::list_workspace_users).post(auth::create_workspace_user),
        )
        .route("/api/workspace/members", get(auth::list_workspace_members))
        // Teams, Team Threads & Team Shared Files
        .route(
            "/api/teams",
            get(teams::list_teams).post(teams::create_team),
        )
        .route(
            "/api/teams/{id}",
            get(teams::get_team)
                .patch(teams::update_team)
                .delete(teams::delete_team),
        )
        .route("/api/teams/{id}/members", post(teams::add_team_member))
        .route(
            "/api/teams/{id}/members/{bot_id}",
            delete(teams::remove_team_member),
        )
        .route(
            "/api/teams/{id}/threads",
            get(teams::list_team_threads).post(teams::create_team_thread),
        )
        .route(
            "/api/teams/{id}/files",
            get(teams::list_team_files).delete(teams::delete_team_file),
        )
        .route(
            "/api/teams/{id}/files/content",
            get(teams::read_team_file).put(teams::write_team_file),
        )
        .route("/api/teams/{id}/files/mkdir", post(teams::mkdir_team_files))
        .route("/api/teams/{id}/files/move", post(teams::move_team_file))
        .route(
            "/api/workspace/settings",
            get(auth::get_workspace_settings).put(auth::update_workspace_settings),
        )
        // Bots
        .route("/api/bots", get(api::list_bots).post(api::create_bot))
        .route(
            "/api/bots/{id}",
            get(api::get_bot)
                .patch(api::update_bot)
                .delete(api::delete_bot),
        )
        // Threads & Streaming Chat
        .route(
            "/api/bots/{id}/threads",
            get(api::list_bot_threads).post(api::create_bot_thread),
        )
        .route(
            "/api/threads/{id}",
            get(api::get_thread)
                .patch(api::update_thread)
                .delete(api::delete_thread),
        )
        .route(
            "/api/threads/{id}/messages",
            get(api::list_thread_messages).post(api::send_thread_message),
        )
        .route("/api/threads/{id}/stream", get(api::stream_thread))
        .route("/api/threads/{id}/cancel", post(api::cancel_thread_turn))
        .route(
            "/api/threads/{id}/skills",
            get(skills::list_thread_active_skills),
        )
        // Platform Agent Skills & Per-Bot Skill Sync
        .route(
            "/api/skills",
            get(skills::list_skills).post(skills::create_skill),
        )
        .route(
            "/api/skills/{id}",
            get(skills::get_skill)
                .patch(skills::update_skill)
                .delete(skills::delete_skill),
        )
        .route(
            "/api/skills/{id}/files",
            get(skills::read_skill_file)
                .put(skills::upsert_skill_file)
                .delete(skills::delete_skill_file),
        )
        .route(
            "/api/bots/{id}/skills",
            get(skills::list_bot_skills).put(skills::set_bot_skills),
        )
        .route(
            "/api/bots/{id}/skills/{skill_id}",
            put(skills::attach_bot_skill).delete(skills::detach_bot_skill),
        )
        // Bot OptMem Memory (host-only per-bot workspace)
        .route("/api/bots/{id}/memory", get(api::get_bot_memory))
        .route("/api/bots/{id}/memory/recall", get(api::recall_bot_memory))
        .route(
            "/api/bots/{id}/memory/zoom/{block_id}",
            get(api::zoom_bot_memory),
        )
        .route(
            "/api/bots/{id}/memory/notes",
            post(api::create_bot_memory_note),
        )
        .route(
            "/api/bots/{id}/memory/summaries/{block_id}",
            delete(api::forget_bot_memory_summary),
        )
        .route(
            "/api/bots/{id}/memory/config",
            put(api::update_bot_memory_config),
        )
        // Notifications & Workspace SSE
        .route("/api/notifications", get(api::list_notifications))
        .route(
            "/api/notifications/{id}/read",
            post(api::mark_notification_read),
        )
        .route("/api/events", get(api::workspace_events))
        // System Probes
        .route("/api/system/harnesses", get(api::system_harnesses))
        .route(
            "/api/system/harnesses/probe",
            post(api::probe_system_harness),
        )
        // Workspace LLM Providers & OpenAI OAuth Device Flow
        .route(
            "/api/providers",
            get(providers::list_providers).post(providers::create_provider),
        )
        .route(
            "/api/providers/{id}",
            put(providers::update_provider).delete(providers::delete_provider),
        )
        .route("/api/providers/{id}/probe", post(providers::probe_provider))
        .route(
            "/api/providers/discover-models",
            post(providers::discover_provider_models),
        )
        .route(
            "/api/providers/{id}/disconnect",
            post(providers::disconnect_provider),
        )
        .route(
            "/api/providers/openai-oauth/device/start",
            post(providers::start_openai_oauth_device),
        )
        .route(
            "/api/providers/openai-oauth/device/poll",
            post(providers::poll_openai_oauth_device),
        )
        .route("/api/system/sandboxes", get(api::system_sandboxes))
        .route(
            "/api/system/sandboxes/pull",
            post(api::pull_system_sandbox_image),
        )
        // System Observability & Live Logs (owner-only)
        .route("/api/system/logs", get(observability::get_system_logs))
        .route(
            "/api/system/logs/stream",
            get(observability::stream_system_logs),
        )
        .route(
            "/api/system/logs/config",
            get(observability::get_system_logs_config),
        )
        .route(
            "/api/system/logs/filter",
            put(observability::update_system_logs_filter),
        )
        // Bot Computer Proxy APIs
        .route("/api/bots/{id}/sandbox", get(computer::get_sandbox))
        .route(
            "/api/bots/{id}/sandbox/start",
            post(computer::start_sandbox),
        )
        .route("/api/bots/{id}/sandbox/stop", post(computer::stop_sandbox))
        .route(
            "/api/bots/{id}/sandbox/restart",
            post(computer::restart_sandbox),
        )
        .route(
            "/api/bots/{id}/sandbox/screenshot",
            get(computer::get_screenshot),
        )
        .route(
            "/api/bots/{id}/sandbox/screen/stream",
            get(computer::screen_stream_ws),
        )
        .route(
            "/api/bots/{id}/sandbox/screen/input",
            post(computer::send_screen_input),
        )
        .route(
            "/api/bots/{id}/sandbox/terminal",
            get(computer::terminal_ws),
        )
        .route(
            "/api/bots/{id}/sandbox/files",
            get(computer::list_sandbox_files).delete(computer::delete_sandbox_file),
        )
        .route(
            "/api/bots/{id}/sandbox/files/content",
            get(computer::read_sandbox_file).put(computer::write_sandbox_file),
        )
        // Routines & Signed Routine Webhooks
        .route(
            "/api/bots/{id}/routines",
            get(routines::list_bot_routines).post(routines::create_bot_routine),
        )
        .route(
            "/api/routines/{id}",
            get(routines::get_routine)
                .patch(routines::update_routine)
                .delete(routines::delete_routine),
        )
        .route(
            "/api/routines/{id}/run",
            post(routines::trigger_routine_now),
        )
        .route("/api/routines/{id}/runs", get(routines::list_routine_runs))
        .route(
            "/api/routines/{id}/rotate-secret",
            post(routines::rotate_routine_secret),
        )
        .route(
            "/api/webhooks/routines/{id}",
            post(routines::inbound_routine_webhook),
        )
        // Integrations, Bindings, Subscriptions & Inbound Connector Webhooks
        .route(
            "/api/integrations",
            get(integrations::list_integrations).post(integrations::create_integration),
        )
        .route(
            "/api/integrations/{id}",
            axum::routing::patch(integrations::update_integration)
                .delete(integrations::delete_integration),
        )
        .route(
            "/api/integrations/{id}/test",
            post(integrations::test_integration),
        )
        .route(
            "/api/bots/{id}/integrations",
            get(integrations::list_bot_integrations).put(integrations::set_bot_integrations),
        )
        .route(
            "/api/integrations/{id}/subscriptions",
            get(integrations::list_integration_subscriptions)
                .post(integrations::create_integration_subscription),
        )
        .route(
            "/api/integrations/{id}/subscriptions/{sub_id}",
            delete(integrations::delete_integration_subscription),
        )
        .route(
            "/mcp/integrations/{id}",
            post(integrations::handle_integration_mcp),
        )
        .route(
            "/mcp/cua",
            post(cua_mcp::handle_cua_mcp).delete(cua_mcp::handle_cua_mcp_delete),
        )
        .route(
            "/mcp/environment",
            post(env_mcp::handle_env_mcp).delete(env_mcp::handle_env_mcp_delete),
        )
        .route(
            "/api/webhooks/integrations/slack/{id}",
            post(integrations::inbound_slack_webhook),
        )
        .route(
            "/api/webhooks/integrations/github/{id}",
            post(integrations::inbound_github_webhook),
        )
        .route("/api/system/emulators", get(integrations::system_emulators))
        .fallback(spa_fallback)
        .with_state(state)
        .merge(internal_mcp_router)
        .layer(axum::middleware::from_fn(
            observability::request_observability_middleware,
        ))
        .layer(cors)
}

pub async fn reconcile_on_startup(db: &DbPool) -> anyhow::Result<()> {
    let msgs = repos::reconcile_orphaned_streaming_messages(db).await?;
    let runs = repos::reconcile_orphaned_running_routine_runs(db).await?;
    let sandboxes = repos::reconcile_orphaned_creating_sandboxes(db).await?;
    if msgs > 0 || runs > 0 || sandboxes > 0 {
        tracing::warn!(
            orphaned_messages = msgs,
            orphaned_routine_runs = runs,
            orphaned_creating_sandboxes = sandboxes,
            "reconciled orphaned in-flight records on startup"
        );
    }
    Ok(())
}

pub const DEFAULT_GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn serve(cfg: ServerConfig) -> anyhow::Result<()> {
    let addr = cfg.validate()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    serve_with_shutdown(
        cfg,
        listener,
        wait_for_shutdown_signal(),
        wait_for_shutdown_signal(),
        DEFAULT_GRACEFUL_SHUTDOWN_TIMEOUT,
    )
    .await
}

pub async fn serve_with_shutdown<F, G>(
    cfg: ServerConfig,
    listener: tokio::net::TcpListener,
    shutdown_signal: F,
    force_shutdown_signal: G,
    graceful_timeout: Duration,
) -> anyhow::Result<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
    G: std::future::Future<Output = ()> + Send,
{
    let data_dir = cfg.data_dir();
    let cipher = SecretCipher::load_or_create(&data_dir)
        .map_err(|e| anyhow::anyhow!("master key initialization failed: {e}"))?;
    let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(&cfg.db_path)).await?;
    reconcile_on_startup(&db).await?;

    let mut app_state = AppState::new_with_oauth_and_data_dir(
        db,
        cipher,
        cfg.dev_no_auth,
        cfg.emulator_mode,
        cfg.web_dir,
        Duration::from_secs(cfg.sandbox_idle_timeout_secs),
        Arc::new(OAuthManager::new()),
        Some(data_dir),
    );
    if let Some(hub) = cfg.log_hub {
        app_state = app_state.with_log_hub(hub);
    }
    let state = Arc::new(app_state);
    let sweeper = state.sandboxes.spawn_idle_sweeper();
    let mut scheduler_task = state.scheduler.spawn_daemon();
    let emu_cluster = if cfg.emulator_mode {
        match EmulatorCluster::spawn().await {
            Ok(cluster) => {
                let info = cluster.info();
                tracing::info!(
                    slack = %info.slack_ui_url,
                    github = %info.github_ui_url,
                    "embedded local Slack & GitHub emulators started"
                );
                *state.emulator_cluster_info.write().await = Some(info);
                Some(cluster)
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to auto-start emulator cluster");
                None
            }
        }
    } else {
        None
    };

    let local_addr = listener.local_addr()?;
    state
        .set_internal_base_url(format!("http://127.0.0.1:{}", local_addr.port()))
        .await;
    tracing::info!(
        addr = %local_addr,
        dev_no_auth = cfg.dev_no_auth,
        emulator_mode = cfg.emulator_mode,
        "kbots server listening"
    );

    let serve_res = serve_state(
        listener,
        state.clone(),
        shutdown_signal,
        force_shutdown_signal,
        graceful_timeout,
    )
    .await;

    state.trigger_shutdown();
    sweeper.abort();
    if tokio::time::timeout(Duration::from_secs(2), &mut scheduler_task)
        .await
        .is_err()
    {
        scheduler_task.abort();
        tracing::warn!("routine scheduler did not stop within shutdown window; aborted");
    }
    if let Some(cluster) = emu_cluster {
        cluster.shutdown();
    }

    tracing::info!("kbots server stopped");
    serve_res
}

pub async fn serve_state<F, G>(
    listener: tokio::net::TcpListener,
    state: Arc<AppState>,
    shutdown_signal: F,
    force_shutdown_signal: G,
    graceful_timeout: Duration,
) -> anyhow::Result<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
    G: std::future::Future<Output = ()> + Send,
{
    let app = build_router(state.clone());
    let shutdown_state = state.clone();
    let shutdown_triggered = CancellationToken::new();
    let shutdown_triggered_inner = shutdown_triggered.clone();

    let serve_res = tokio::select! {
        res = axum::serve(listener, app).with_graceful_shutdown(async move {
            shutdown_signal.await;
            tracing::info!("shutdown signal received, draining active connections");
            shutdown_state.trigger_shutdown();
            shutdown_state.turns.cancel_all_turns().await;
            shutdown_triggered_inner.cancel();
        }) => res,
        _ = async {
            shutdown_triggered.cancelled().await;
            tokio::select! {
                _ = tokio::time::sleep(graceful_timeout) => {
                    tracing::warn!(
                        timeout_secs = graceful_timeout.as_secs(),
                        "graceful shutdown timed out; forcing exit"
                    );
                }
                _ = force_shutdown_signal => {
                    tracing::warn!("second shutdown signal received; forcing immediate exit");
                }
            }
        } => Ok(()),
    };

    serve_res.map_err(Into::into)
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %e, "failed to install Ctrl+C handler");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(e) => {
                tracing::error!(error = %e, "failed to install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http::Request;
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_and_openapi_endpoints_work() {
        let db = kbots_db::connect_and_migrate(&kbots_db::DbConfig::in_memory())
            .await
            .unwrap();
        let state = Arc::new(AppState::new(
            db,
            SecretCipher::generate(),
            true,
            true,
            None,
        ));
        let app = build_router(state);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let health: HealthResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(health.status, "ok");

        let openapi_resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/openapi.json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(openapi_resp.status(), StatusCode::OK);
        let doc_bytes = axum::body::to_bytes(openapi_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&doc_bytes).unwrap();
        assert!(doc["paths"]["/api/health"].is_object());
        assert!(doc["paths"]["/api/bots"].is_object());
        assert!(doc["paths"]["/api/threads/{id}/stream"].is_object());
    }

    #[test]
    fn dev_no_auth_rejects_non_loopback() {
        let cfg = ServerConfig {
            host: "0.0.0.0".to_string(),
            dev_no_auth: true,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());

        let ok_cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            dev_no_auth: true,
            ..Default::default()
        };
        assert!(ok_cfg.validate().is_ok());
    }

    #[test]
    fn render_bot_identity_section_formats_fields_and_handles_empty() {
        assert_eq!(render_bot_identity_section("   ", None, None), None);
        assert_eq!(
            render_bot_identity_section(
                "  Ops Bot ",
                Some("OpenRouter (openai_compatible)"),
                Some("openai/gpt-5.4"),
            ),
            Some(
                "## Identity\n\
                 - Bot name: Ops Bot\n\
                 - LLM provider: OpenRouter (openai_compatible)\n\
                 - Model: openai/gpt-5.4"
                    .to_string()
            )
        );
        assert_eq!(
            render_bot_identity_section("Solo Bot", Some("  "), Some("gpt-5")),
            Some("## Identity\n- Bot name: Solo Bot\n- Model: gpt-5".to_string())
        );
    }
}
