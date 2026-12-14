use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use utoipa::ToSchema;

use crate::error::Result;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    Acp,
    Emulator,
}

impl HarnessKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Acp => "acp",
            Self::Emulator => "emulator",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "acp" => Some(Self::Acp),
            "emulator" => Some(Self::Emulator),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HarnessAvailability {
    pub kind: HarnessKind,
    pub name: String,
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub default_command: Option<String>,
    #[serde(default)]
    pub default_args: Option<Vec<String>>,
    #[serde(default)]
    pub docs_url: Option<String>,
    #[serde(default)]
    pub min_version: Option<String>,
    #[serde(default)]
    pub version_warning: Option<String>,
    pub available: bool,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub protocol_version: Option<u32>,
    #[serde(default)]
    pub agent_name: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ProbeHarnessRequest {
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HarnessSessionRef {
    pub driver: String,
    pub session_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostSecurityPolicy {
    #[default]
    SandboxOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpServerConfig {
    Http {
        name: String,
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    Stdio {
        name: String,
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
}

impl McpServerConfig {
    pub fn name(&self) -> &str {
        match self {
            Self::Http { name, .. } | Self::Stdio { name, .. } => name,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationHistoryItem {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct AgentTurnRequest {
    pub workspace_id: String,
    pub bot_id: String,
    pub thread_id: String,
    pub driver_key: String,
    pub existing_session: Option<HarnessSessionRef>,
    pub recent_history: Vec<ConversationHistoryItem>,
    pub system_prompt: String,
    pub user_message: String,
    pub model: Option<String>,
    pub harness_config: serde_json::Value,
    pub mcp_servers: Vec<McpServerConfig>,
    pub security_policy: HostSecurityPolicy,
    pub timeout: Duration,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct TokenUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentStreamEvent {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    ToolCallStart {
        id: String,
        server_name: String,
        tool_name: String,
        arguments_json: serde_json::Value,
    },
    ToolCallResult {
        id: String,
        is_error: bool,
        output_preview: String,
    },
    SessionEstablished {
        driver: String,
        harness_session_id: String,
    },
    Completed {
        usage: Option<TokenUsage>,
    },
    Failed {
        message: String,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentTurnResult {
    pub session: Option<HarnessSessionRef>,
    pub full_text: String,
    pub usage: Option<TokenUsage>,
}

#[async_trait]
pub trait AgentHarness: Send + Sync {
    fn kind(&self) -> HarnessKind;

    async fn probe(&self) -> Result<HarnessAvailability>;

    async fn run_turn(
        &self,
        req: AgentTurnRequest,
        tx: mpsc::Sender<AgentStreamEvent>,
        cancel: CancellationToken,
    ) -> Result<AgentTurnResult>;
}
