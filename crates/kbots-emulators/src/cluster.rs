use kbots_core::Result;
use serde::{Deserialize, Serialize};

use crate::cua_sandbox::EmulatorCuaSandbox;
use crate::github_emulator::EmulatorGitHub;
use crate::slack_emulator::EmulatorSlack;

pub const DEFAULT_EMU_CUA_TOKEN: &str = "emu-cua-token";
pub const DEFAULT_EMU_SLACK_TOKEN: &str = "xoxb-kbots-emulator";
pub const DEFAULT_EMU_SLACK_SIGNING_SECRET: &str = "emu-slack-signing-secret";
pub const DEFAULT_EMU_GITHUB_TOKEN: &str = "ghp_kbots_emulator";
pub const DEFAULT_EMU_GITHUB_WEBHOOK_SECRET: &str = "emu-github-webhook-secret";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmulatorClusterInfo {
    pub cua_base_url: String,
    pub cua_mcp_url: String,
    pub cua_ui_url: String,
    pub cua_token: String,
    pub slack_api_url: String,
    pub slack_ui_url: String,
    pub slack_token: String,
    pub slack_signing_secret: String,
    pub github_api_url: String,
    pub github_ui_url: String,
    pub github_token: String,
    pub github_webhook_secret: String,
}

pub struct EmulatorCluster {
    pub cua: EmulatorCuaSandbox,
    pub slack: EmulatorSlack,
    pub github: EmulatorGitHub,
}

impl EmulatorCluster {
    pub async fn spawn() -> Result<Self> {
        let cua = EmulatorCuaSandbox::spawn(DEFAULT_EMU_CUA_TOKEN).await?;
        let slack =
            EmulatorSlack::spawn(DEFAULT_EMU_SLACK_TOKEN, DEFAULT_EMU_SLACK_SIGNING_SECRET).await?;
        let github =
            EmulatorGitHub::spawn(DEFAULT_EMU_GITHUB_TOKEN, DEFAULT_EMU_GITHUB_WEBHOOK_SECRET)
                .await?;
        Ok(Self { cua, slack, github })
    }

    pub async fn spawn_with_port_base(port_base: u16) -> Result<Self> {
        let cua =
            EmulatorCuaSandbox::spawn_on(&format!("127.0.0.1:{port_base}"), DEFAULT_EMU_CUA_TOKEN)
                .await?;
        let slack = EmulatorSlack::spawn_on(
            &format!("127.0.0.1:{}", port_base + 1),
            DEFAULT_EMU_SLACK_TOKEN,
            DEFAULT_EMU_SLACK_SIGNING_SECRET,
        )
        .await?;
        let github = EmulatorGitHub::spawn_on(
            &format!("127.0.0.1:{}", port_base + 2),
            DEFAULT_EMU_GITHUB_TOKEN,
            DEFAULT_EMU_GITHUB_WEBHOOK_SECRET,
        )
        .await?;
        Ok(Self { cua, slack, github })
    }

    pub fn info(&self) -> EmulatorClusterInfo {
        EmulatorClusterInfo {
            cua_base_url: self.cua.base_url(),
            cua_mcp_url: self.cua.mcp_url(),
            cua_ui_url: self.cua.ui_url(),
            cua_token: DEFAULT_EMU_CUA_TOKEN.to_string(),
            slack_api_url: self.slack.api_url(),
            slack_ui_url: self.slack.ui_url(),
            slack_token: DEFAULT_EMU_SLACK_TOKEN.to_string(),
            slack_signing_secret: DEFAULT_EMU_SLACK_SIGNING_SECRET.to_string(),
            github_api_url: self.github.base_url(),
            github_ui_url: self.github.ui_url(),
            github_token: DEFAULT_EMU_GITHUB_TOKEN.to_string(),
            github_webhook_secret: DEFAULT_EMU_GITHUB_WEBHOOK_SECRET.to_string(),
        }
    }

    pub fn shutdown(self) {
        self.cua.shutdown();
        self.slack.shutdown();
        self.github.shutdown();
    }
}
