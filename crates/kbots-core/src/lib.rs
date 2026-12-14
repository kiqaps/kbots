pub mod crypto;
pub mod error;
pub mod harness;
pub mod id;
pub mod integration;
pub mod logging;
pub mod protocol;
pub mod sandbox;

pub use crypto::{SecretCipher, generate_random_token, sha256_hex};

pub use error::{CoreError, Result};
pub use harness::{
    AgentHarness, AgentStreamEvent, AgentTurnRequest, AgentTurnResult, ConversationHistoryItem,
    HarnessAvailability, HarnessKind, HarnessSessionRef, HostSecurityPolicy, LlmProviderKind,
    McpServerConfig, OpenAiApiMode, OpenAiCompatibleConfig, OpenAiCompatibleSecrets,
    OpenAiOAuthConfig, OpenAiOAuthSecrets, ProbeHarnessRequest, RigBotHarnessConfig, TokenUsage,
};
pub use id::{format_rfc3339, new_id, now_rfc3339, parse_rfc3339};
pub use integration::{
    InboundWebhookOutcome, InboundWebhookRequest, IntegrationKind, IntegrationProvider,
    IntegrationTestResult, WebhookMatchedEvent,
};
pub use logging::{
    DEFAULT_LOG_FILTER, LogConfig, LogEntry, LogFormat, LogHub, LogLevelCounts, LogQuery,
    LogSpanSummary, LogStats, LoggingGuard, build_filter_for_level, init_logging,
    install_panic_hook, redact_string_value,
};
pub use protocol::{
    DEFAULT_CUA_IMAGE_AMD64, DEFAULT_CUA_IMAGE_ARM64, DEFAULT_CUA_PORT, DEFAULT_CUA_WORKSPACE_DIR,
    HEADER_MCP_PROTOCOL_VERSION, HEADER_MCP_SESSION_ID, MCP_PROTOCOL_VERSION,
};
pub use sandbox::{
    DesktopInput, ExecOutput, FileEntry, PtyInput, PtyStream, SandboxHandle, SandboxHealth,
    SandboxKind, SandboxProvider, SandboxSpec, SandboxState,
};
