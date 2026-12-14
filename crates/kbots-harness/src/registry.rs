use std::sync::Arc;

use kbots_core::{
    AgentHarness, CoreError, HarnessAvailability, HarnessKind, ProbeHarnessRequest, Result,
    RigBotHarnessConfig, SecretCipher,
};
use kbots_db::DbPool;
use kbots_db::repos;
use serde_json::Value;

use crate::oauth::OAuthManager;
use crate::provider::resolve_workspace_provider;
use crate::rig_harness::RigAgentHarness;

/// Manages v1 `AgentHarness` runtimes (`rig`, `emulator`).
pub struct HarnessRegistry {
    emulator: Option<Arc<dyn AgentHarness>>,
    db: DbPool,
    cipher: Arc<SecretCipher>,
    oauth: Arc<OAuthManager>,
}

impl HarnessRegistry {
    pub fn new(
        emulator: Option<Arc<dyn AgentHarness>>,
        db: DbPool,
        cipher: Arc<SecretCipher>,
        oauth: Arc<OAuthManager>,
    ) -> Self {
        Self {
            emulator,
            db,
            cipher,
            oauth,
        }
    }

    pub fn emulator(&self) -> Option<Arc<dyn AgentHarness>> {
        self.emulator.clone()
    }

    /// Resolves `(driver_key, harness)` for a bot inside `workspace_id`.
    ///
    /// When the server runs with an active emulator (`--emulator-mode`) or the bot explicitly
    /// targets `"emulator"`, resolves the in-process emulator harness. Otherwise resolves
    /// [`RigAgentHarness`].
    pub fn resolve(
        &self,
        workspace_id: &str,
        harness_type: &str,
        harness_config: &Value,
    ) -> Result<(String, Arc<dyn AgentHarness>)> {
        if self.emulator.is_some() && harness_type != "rig" {
            let emu = self.emulator.clone().expect("checked is_some");
            return Ok(("emulator".to_string(), emu));
        }

        match harness_type {
            "emulator" => {
                let emu = self.emulator.clone().ok_or_else(|| {
                    CoreError::InvalidInput(
                        "emulator harness requested, but server is not running in --emulator-mode"
                            .to_string(),
                    )
                })?;
                Ok(("emulator".to_string(), emu))
            }
            "rig" | "acp" => {
                let bot_cfg: RigBotHarnessConfig =
                    serde_json::from_value(harness_config.clone()).unwrap_or_default();
                let driver_key = match bot_cfg.provider_id.as_deref() {
                    Some(pid) if !pid.trim().is_empty() => format!("rig:{pid}"),
                    _ => "rig".to_string(),
                };
                let harness = RigAgentHarness::new(
                    self.db.clone(),
                    Arc::clone(&self.cipher),
                    Arc::clone(&self.oauth),
                    workspace_id,
                    bot_cfg,
                );
                Ok((driver_key, Arc::new(harness)))
            }
            other => Err(CoreError::InvalidInput(format!(
                "unsupported harness_type '{other}'"
            ))),
        }
    }

    /// Returns harness availability summary for a workspace without triggering outbound model API calls
    /// unless a lightweight status check is performed by `probe_custom`.
    pub async fn probe_all(&self, workspace_id: &str) -> Vec<HarnessAvailability> {
        let mut out = Vec::new();
        if let Some(emu) = &self.emulator
            && let Ok(a) = emu.probe().await
        {
            out.push(a);
        }

        let providers = repos::list_llm_providers(&self.db, workspace_id)
            .await
            .unwrap_or_default();
        let configured_providers: Vec<String> = providers.iter().map(|p| p.name.clone()).collect();
        let resolved_res =
            resolve_workspace_provider(&self.db, &self.cipher, workspace_id, None).await;

        let (available, message) = match resolved_res {
            Ok(resolved) => (
                true,
                Some(format!(
                    "Embedded Rig runtime ready (active provider: {})",
                    resolved.name()
                )),
            ),
            Err(err) => (false, Some(err.to_string())),
        };

        out.push(HarnessAvailability {
            kind: HarnessKind::Rig,
            name: "rig".to_string(),
            display_name: Some("Embedded Rig Runtime".to_string()),
            available,
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            provider_count: Some(providers.len()),
            configured_providers,
            message,
        });

        out
    }

    /// Actively probes connectivity for the embedded Rig runtime (optionally targeting `req.provider_id`).
    pub async fn probe_rig(
        &self,
        workspace_id: &str,
        req: &ProbeHarnessRequest,
    ) -> Result<HarnessAvailability> {
        let eff_ws = req
            .workspace_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(workspace_id);

        let harness = RigAgentHarness::new(
            self.db.clone(),
            Arc::clone(&self.cipher),
            Arc::clone(&self.oauth),
            eff_ws,
            RigBotHarnessConfig {
                provider_id: req.provider_id.clone(),
                model: req.model.clone(),
                ..Default::default()
            },
        );
        harness.probe().await
    }
}
