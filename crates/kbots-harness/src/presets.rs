use std::collections::BTreeMap;

use kbots_core::sha256_hex;
use serde_json::Value;

use crate::acp::AcpDriverConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcpPresetDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    pub default_command: &'static str,
    pub default_args: &'static [&'static str],
    pub docs_url: &'static str,
    pub min_version: Option<&'static str>,
}

pub const BUILTIN_ACP_PRESETS: &[AcpPresetDescriptor] = &[
    AcpPresetDescriptor {
        id: "omp",
        display_name: "Oh My Pi (omp.sh)",
        default_command: "omp",
        default_args: &["acp"],
        docs_url: "https://omp.sh",
        min_version: None,
    },
    AcpPresetDescriptor {
        id: "opencode",
        display_name: "OpenCode (v2+)",
        default_command: "opencode",
        default_args: &["acp"],
        docs_url: "https://opencode.ai",
        min_version: Some("2.0.0"),
    },
];

pub fn find_acp_preset(id: &str) -> Option<&'static AcpPresetDescriptor> {
    BUILTIN_ACP_PRESETS.iter().find(|p| p.id == id)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAcpConfig {
    pub preset: Option<String>,
    pub command: String,
    pub args: Vec<String>,
    pub extra_env: BTreeMap<String, String>,
}

impl ResolvedAcpConfig {
    /// Derives a deterministic, secret-safe driver key from preset, command, and arguments.
    /// Switching a bot's ACP preset, command, or args produces a distinct `driver_key` so
    /// incompatible ACP sessions are never resumed across agents.
    pub fn driver_key(&self) -> String {
        let args_fingerprint = || {
            let joined = self.args.join("\x1f");
            sha256_hex(&joined)[..8].to_string()
        };

        if let Some(preset) = self.preset.as_deref() {
            if let Some(desc) = find_acp_preset(preset) {
                let is_default_cmd = self.command == desc.default_command;
                let is_default_args = self.args.len() == desc.default_args.len()
                    && self
                        .args
                        .iter()
                        .zip(desc.default_args.iter())
                        .all(|(a, b)| a == b);
                if is_default_cmd && is_default_args {
                    return format!("acp:{preset}");
                }
            }
            if self.args.is_empty() {
                format!("acp:{preset}:{}", self.command)
            } else {
                format!("acp:{preset}:{}:{}", self.command, args_fingerprint())
            }
        } else if self.args.is_empty() {
            format!("acp:{}", self.command)
        } else {
            format!("acp:{}:{}", self.command, args_fingerprint())
        }
    }
}

/// Resolves effective ACP CLI command, args, and environment variables from a bot's
/// `harness_config` JSON layered over the server default `AcpDriverConfig`.
pub fn resolve_acp_config(
    default_cfg: &AcpDriverConfig,
    harness_config: &Value,
) -> ResolvedAcpConfig {
    let raw_preset = harness_config
        .get("preset")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "default")
        .map(String::from);

    let preset_desc = raw_preset.as_deref().and_then(find_acp_preset);

    let explicit_cmd = harness_config
        .get("command")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let command = explicit_cmd
        .or_else(|| preset_desc.map(|p| p.default_command))
        .unwrap_or(&default_cfg.command)
        .to_string();

    let explicit_args: Option<Vec<String>> = harness_config
        .get("args")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        });

    let args = explicit_args.unwrap_or_else(|| {
        if let Some(desc) = preset_desc {
            desc.default_args.iter().map(|s| (*s).to_string()).collect()
        } else if explicit_cmd.is_none() || explicit_cmd == Some(default_cfg.command.as_str()) {
            default_cfg.args.clone()
        } else {
            Vec::new()
        }
    });

    let mut extra_env = default_cfg.extra_env.clone();
    if let Some(env_obj) = harness_config.get("env").and_then(|v| v.as_object()) {
        for (k, v) in env_obj {
            let trimmed_key = k.trim();
            if !trimmed_key.is_empty()
                && let Some(vs) = v.as_str()
            {
                extra_env.insert(trimmed_key.to_string(), vs.to_string());
            }
        }
    }

    ResolvedAcpConfig {
        preset: raw_preset,
        command,
        args,
        extra_env,
    }
}

/// Extracts the first `major.minor(.patch)?` semantic version triple from an arbitrary version string
/// such as `"2.1.0"`, `"v1.4.2"`, `"opencode 2.0.0-beta.1"`, etc.
pub fn parse_semver_triple(raw: &str) -> Option<(u64, u64, u64)> {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'.' {
                let major: u64 = raw[start..i].parse().ok()?;
                i += 1;
                let minor_start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i > minor_start {
                    let minor: u64 = raw[minor_start..i].parse().ok()?;
                    let patch = if i < bytes.len() && bytes[i] == b'.' {
                        let patch_start = i + 1;
                        let mut j = patch_start;
                        while j < bytes.len() && bytes[j].is_ascii_digit() {
                            j += 1;
                        }
                        if j > patch_start {
                            raw[patch_start..j].parse().unwrap_or(0)
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    return Some((major, minor, patch));
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Returns a diagnostic warning if `detected` parses to a version strictly lower than `min_version`.
pub fn check_min_version(
    detected: Option<&str>,
    min_version: Option<&str>,
    display_name: &str,
    docs_url: Option<&str>,
) -> Option<String> {
    let min_str = min_version?;
    let det_str = detected?;
    let min_triple = parse_semver_triple(min_str)?;
    let det_triple = parse_semver_triple(det_str)?;
    if det_triple < min_triple {
        let hint = docs_url
            .map(|url| format!(" Upgrade at {url}."))
            .unwrap_or_default();
        Some(format!(
            "Detected {display_name} version {det_str}, which is below minimum supported version {min_str}.{hint}"
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn default_cfg() -> AcpDriverConfig {
        AcpDriverConfig::new("acp", "opencode", vec!["acp".to_string()])
    }

    #[test]
    fn semver_parsing_and_min_version_checks() {
        assert_eq!(parse_semver_triple("2.0.0"), Some((2, 0, 0)));
        assert_eq!(parse_semver_triple("v1.9.4"), Some((1, 9, 4)));
        assert_eq!(
            parse_semver_triple("opencode 2.3.1-beta.2"),
            Some((2, 3, 1))
        );
        assert_eq!(parse_semver_triple("1.12"), Some((1, 12, 0)));
        assert_eq!(parse_semver_triple("unknown"), None);

        let warn = check_min_version(
            Some("1.4.2"),
            Some("2.0.0"),
            "OpenCode (v2+)",
            Some("https://opencode.ai"),
        );
        assert!(warn.is_some());
        assert!(warn.unwrap().contains("2.0.0"));

        assert!(
            check_min_version(
                Some("2.0.0"),
                Some("2.0.0"),
                "OpenCode (v2+)",
                Some("https://opencode.ai")
            )
            .is_none()
        );
        assert!(
            check_min_version(
                Some("2.4.1"),
                Some("2.0.0"),
                "OpenCode (v2+)",
                Some("https://opencode.ai")
            )
            .is_none()
        );
    }

    #[test]
    fn resolve_presets_overrides_and_driver_keys() {
        let def = default_cfg();

        // Empty legacy config falls back to server default
        let legacy = resolve_acp_config(&def, &json!({}));
        assert_eq!(legacy.preset, None);
        assert_eq!(legacy.command, "opencode");
        assert_eq!(legacy.args, vec!["acp"]);

        // Built-in preset with minimal config uses preset defaults
        let omp_min = resolve_acp_config(&def, &json!({ "preset": "omp" }));
        assert_eq!(omp_min.preset.as_deref(), Some("omp"));
        assert_eq!(omp_min.command, "omp");
        assert_eq!(omp_min.args, vec!["acp"]);
        assert_eq!(omp_min.driver_key(), "acp:omp");

        // Built-in opencode preset
        let oc = resolve_acp_config(
            &def,
            &json!({ "preset": "opencode", "command": "opencode", "args": ["acp"] }),
        );
        assert_eq!(oc.driver_key(), "acp:opencode");
        assert_ne!(omp_min.driver_key(), oc.driver_key());

        // Overriding command or args produces a distinct driver_key
        let omp_custom_path = resolve_acp_config(
            &def,
            &json!({ "preset": "omp", "command": "/opt/bin/omp", "args": ["acp"] }),
        );
        assert_ne!(omp_custom_path.driver_key(), omp_min.driver_key());

        // Env-only change keeps the same driver_key and never leaks secrets into it
        let omp_with_env = resolve_acp_config(
            &def,
            &json!({ "preset": "omp", "env": { "API_KEY": "super-secret-value" } }),
        );
        assert_eq!(omp_with_env.driver_key(), omp_min.driver_key());
        assert!(!omp_with_env.driver_key().contains("super-secret-value"));
        assert_eq!(
            omp_with_env.extra_env.get("API_KEY").map(String::as_str),
            Some("super-secret-value")
        );

        // Custom preset with different args gets distinct driver keys
        let custom_a = resolve_acp_config(
            &def,
            &json!({ "preset": "custom", "command": "npx", "args": ["-y", "agent-a"] }),
        );
        let custom_b = resolve_acp_config(
            &def,
            &json!({ "preset": "custom", "command": "npx", "args": ["-y", "agent-b"] }),
        );
        assert_ne!(custom_a.driver_key(), custom_b.driver_key());

        // Explicit empty args array is respected
        let custom_no_args = resolve_acp_config(
            &def,
            &json!({ "preset": "custom", "command": "/usr/bin/my-acp", "args": [] }),
        );
        assert!(custom_no_args.args.is_empty());
        assert_eq!(custom_no_args.driver_key(), "acp:custom:/usr/bin/my-acp");
    }
}
