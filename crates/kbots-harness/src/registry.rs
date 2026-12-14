use std::sync::Arc;

use kbots_core::{AgentHarness, CoreError, HarnessAvailability, HarnessKind, Result};

use crate::acp::{AcpDriverConfig, AcpHarness};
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
                for candidate in ["opencode", "gemini", "kbots-emu-acp"] {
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
                if default_cmd == "opencode" {
                    vec!["acp".to_string()]
                } else {
                    vec![]
                }
            });

        let acp_default = Arc::new(AcpHarness::new(AcpDriverConfig::new(
            "acp",
            default_cmd,
            default_args,
        )));

        Self {
            emulator,
            acp_default,
        }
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
                let cmd = harness_config
                    .get("command")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.acp_default.config().command);
                let driver_key = format!("acp:{cmd}");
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
        if let Ok(a) = self.acp_default.probe().await {
            out.push(a);
        }
        out
    }
}
