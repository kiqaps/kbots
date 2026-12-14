use std::sync::Arc;

use kbots_core::{
    AgentHarness, CoreError, HarnessAvailability, HarnessKind, ProbeHarnessRequest, Result,
};
use serde_json::json;

use crate::acp::{AcpDriverConfig, AcpHarness};
use crate::presets::{BUILTIN_ACP_PRESETS, find_acp_preset, resolve_acp_config};
use crate::sandbox_env::find_binary_on_path;

/// Manages registered v1 AgentHarness drivers (`acp`, `emulator`).
pub struct HarnessRegistry {
    emulator: Option<Arc<dyn AgentHarness>>,
    acp_default: Arc<AcpHarness>,
}

impl HarnessRegistry {
    pub fn new(emulator: Option<Arc<dyn AgentHarness>>) -> Self {
        let default_cmd = std::env::var("KBOTS_ACP_COMMAND")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                for candidate in ["omp", "opencode", "gemini", "kbots-emu-acp"] {
                    if find_binary_on_path(candidate).is_some() {
                        return candidate.to_string();
                    }
                }
                "opencode".to_string()
            });
        let default_args: Vec<String> = std::env::var("KBOTS_ACP_ARGS")
            .ok()
            .map(|s| s.split_whitespace().map(String::from).collect())
            .unwrap_or_else(|| {
                if default_cmd == "opencode" || default_cmd == "omp" {
                    vec!["acp".to_string()]
                } else {
                    vec![]
                }
            });

        let mut cfg = AcpDriverConfig::new("acp", default_cmd.clone(), default_args);
        cfg.display_name = Some("Server Default ACP".to_string());
        if let Some(matched) = find_acp_preset(&default_cmd) {
            cfg.docs_url = Some(matched.docs_url.to_string());
            cfg.min_version = matched.min_version.map(String::from);
        }

        let acp_default = Arc::new(AcpHarness::new(cfg));

        Self {
            emulator,
            acp_default,
        }
    }

    pub fn with_acp_default(
        emulator: Option<Arc<dyn AgentHarness>>,
        acp_default: AcpDriverConfig,
    ) -> Self {
        Self {
            emulator,
            acp_default: Arc::new(AcpHarness::new(acp_default)),
        }
    }

    pub fn acp_default_config(&self) -> &AcpDriverConfig {
        self.acp_default.config()
    }

    pub fn resolve(
        &self,
        harness_type: &str,
        harness_config: &serde_json::Value,
    ) -> Result<(String, Arc<dyn AgentHarness>)> {
        match HarnessKind::parse(harness_type) {
            Some(HarnessKind::Emulator) => {
                let emu = self.emulator.clone().ok_or_else(|| {
                    CoreError::Harness(
                        "emulator harness requested but server is not in --emulator-mode"
                            .to_string(),
                    )
                })?;
                Ok(("emulator".to_string(), emu))
            }
            Some(HarnessKind::Acp) => {
                let resolved = resolve_acp_config(self.acp_default.config(), harness_config);
                let driver_key = resolved.driver_key();
                Ok((driver_key, self.acp_default.clone()))
            }
            None => Err(CoreError::InvalidInput(format!(
                "unsupported harness_type '{harness_type}'; v1 supports 'acp' and 'emulator'"
            ))),
        }
    }

    pub async fn probe_all(&self) -> Vec<HarnessAvailability> {
        let mut out = Vec::new();
        if let Some(emu) = &self.emulator
            && let Ok(a) = emu.probe().await
        {
            out.push(a);
        }

        let scratch_root = self.acp_default.config().scratch_root.clone();
        let mut preset_handles = Vec::with_capacity(BUILTIN_ACP_PRESETS.len());
        for desc in BUILTIN_ACP_PRESETS {
            let mut cfg = AcpDriverConfig::from_preset(desc);
            cfg.scratch_root = scratch_root.clone();
            let harness = AcpHarness::new(cfg);
            preset_handles.push(tokio::spawn(async move { harness.probe().await }));
        }

        let mut preset_results = Vec::with_capacity(preset_handles.len());
        for handle in preset_handles {
            if let Ok(Ok(avail)) = handle.await {
                preset_results.push(avail);
            }
        }

        // Reuse matching built-in preset probe for server default if command/args/env are identical
        let def_cfg = self.acp_default.config();
        let reused_default = if def_cfg.extra_env.is_empty() {
            preset_results.iter().find(|p| {
                p.default_command.as_deref() == Some(def_cfg.command.as_str())
                    && p.default_args.as_deref() == Some(def_cfg.args.as_slice())
            })
        } else {
            None
        };

        let default_avail = match reused_default {
            Some(matched) => {
                let mut cloned = matched.clone();
                cloned.name = def_cfg.name.clone();
                cloned.preset = None;
                cloned.display_name = def_cfg
                    .display_name
                    .clone()
                    .or_else(|| Some("Server Default ACP".to_string()));
                Some(cloned)
            }
            None => self.acp_default.probe().await.ok(),
        };

        out.extend(preset_results);
        if let Some(def) = default_avail {
            out.push(def);
        }
        out
    }

    /// Probes an arbitrary ACP preset, server default, or custom `{ command, args, env }`
    /// configuration on demand via the ACP v1 `initialize` handshake.
    pub async fn probe_acp(&self, req: &ProbeHarnessRequest) -> Result<HarnessAvailability> {
        let preset_norm = req
            .preset
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if preset_norm == Some("custom") {
            let cmd_present = req
                .command
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            if !cmd_present {
                return Err(CoreError::InvalidInput(
                    "command is required when probing a custom ACP agent".to_string(),
                ));
            }
        }

        let mut cfg_json = serde_json::Map::new();
        if let Some(p) = preset_norm {
            cfg_json.insert("preset".to_string(), json!(p));
        }
        if let Some(cmd) = req
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg_json.insert("command".to_string(), json!(cmd));
        }
        if let Some(args) = &req.args {
            cfg_json.insert("args".to_string(), json!(args));
        }
        if !req.env.is_empty() {
            cfg_json.insert("env".to_string(), json!(req.env));
        }

        let resolved = resolve_acp_config(
            self.acp_default.config(),
            &serde_json::Value::Object(cfg_json),
        );
        if resolved.command.trim().is_empty() {
            return Err(CoreError::InvalidInput(
                "ACP command must not be empty".to_string(),
            ));
        }

        let preset_desc = resolved.preset.as_deref().and_then(find_acp_preset);
        let mut driver_cfg = AcpDriverConfig::new(
            resolved.preset.clone().unwrap_or_else(|| "acp".to_string()),
            resolved.command,
            resolved.args,
        );
        driver_cfg.preset = resolved.preset.clone();
        driver_cfg.extra_env = resolved.extra_env;
        driver_cfg.scratch_root = self.acp_default.config().scratch_root.clone();

        if let Some(desc) = preset_desc {
            driver_cfg.display_name = Some(desc.display_name.to_string());
            driver_cfg.docs_url = Some(desc.docs_url.to_string());
            driver_cfg.min_version = desc.min_version.map(String::from);
        } else if driver_cfg.preset.as_deref() == Some("custom") {
            driver_cfg.display_name = Some("Custom ACP Agent".to_string());
        } else {
            driver_cfg.display_name = Some("Server Default ACP".to_string());
            driver_cfg.docs_url = self.acp_default.config().docs_url.clone();
            driver_cfg.min_version = self.acp_default.config().min_version.clone();
        }

        let harness = AcpHarness::new(driver_cfg);
        harness.probe().await
    }
}
