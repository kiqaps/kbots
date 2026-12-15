pub mod mcp;
pub mod oauth;
pub mod provider;
pub mod registry;
pub mod rig_harness;

pub use mcp::{ConnectedMcpPool, McpToolOrigin};
pub use oauth::{
    DEFAULT_CHATGPT_MODEL, DeviceAuthPollOutcome, DeviceAuthStart, OAuthManager,
    SqliteEncryptedTokenStore, UrlRewriteHttpClient, extract_jwt_profile, format_oauth_error,
    merge_jwt_claims_into_secrets,
};
pub use provider::{
    ProviderProbeResult, ResolvedLlmProvider, base_url_origin, build_http_client_with_headers,
    build_openai_compatible_client, decode_provider_row, decrypt_typed_secrets,
    encrypt_typed_secrets, normalize_base_url, probe_openai_compatible, resolve_workspace_provider,
};
pub use registry::HarnessRegistry;
pub use rig_harness::{
    ResolvedBotLlmInfo, RigAgentHarness, generate_thread_title, resolve_bot_llm_info,
    sanitize_generated_title,
};
