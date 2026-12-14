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
    Rig,
    Emulator,
}

impl HarnessKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rig => "rig",
            Self::Emulator => "emulator",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "rig" => Some(Self::Rig),
            "emulator" => Some(Self::Emulator),
            _ => None,
        }
    }
}

/// Supported LLM provider backends for the embedded Rig runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
pub enum LlmProviderKind {
    #[serde(rename = "openai_compatible")]
    OpenAiCompatible,
    #[serde(rename = "openai_oauth")]
    OpenAiOAuth,
}

impl LlmProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai_compatible",
            Self::OpenAiOAuth => "openai_oauth",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "openai_compatible" => Some(Self::OpenAiCompatible),
            "openai_oauth" => Some(Self::OpenAiOAuth),
            _ => None,
        }
    }
}

/// Wire protocol mode for `openai_compatible` endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OpenAiApiMode {
    #[default]
    Chat,
    Responses,
}

/// Non-secret configuration stored for an `openai_compatible` provider.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OpenAiCompatibleConfig {
    pub base_url: String,
    #[serde(default)]
    pub api_mode: OpenAiApiMode,
    #[serde(default)]
    pub default_model: Option<String>,
}

/// Encrypted secrets stored for an `openai_compatible` provider.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpenAiCompatibleSecrets {
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub custom_headers: BTreeMap<String, String>,
}

/// Non-secret metadata stored for an `openai_oauth` (ChatGPT/Codex Device Code) provider.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct OpenAiOAuthConfig {
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub plan_type: Option<String>,
}

/// Encrypted OAuth token payload stored for an `openai_oauth` provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAiOAuthSecrets {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
    /// Expiration timestamp in Unix epoch seconds (matches Rig's `StoredToken` and JWT `exp`).
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub plan_type: Option<String>,
}

/// Per-bot configuration stored inside `bots.harness_config_json` for `HarnessKind::Rig`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct RigBotHarnessConfig {
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub api_mode: Option<OpenAiApiMode>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub max_turns: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HarnessAvailability {
    pub kind: HarnessKind,
    pub name: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub available: bool,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub provider_count: Option<usize>,
    #[serde(default)]
    pub configured_providers: Vec<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ProbeHarnessRequest {
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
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
    #[serde(default)]
    pub thinking_content: Option<String>,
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
