pub const ACP_PROTOCOL_VERSION: u32 = 1;
pub const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

pub const HEADER_MCP_SESSION_ID: &str = "Mcp-Session-Id";
pub const HEADER_MCP_PROTOCOL_VERSION: &str = "MCP-Protocol-Version";

pub const DEFAULT_CUA_IMAGE_AMD64: &str = "ghcr.io/trycua/linux:24.04@sha256:0415f7d2b6d02ae2a11faa0592d0ac5a9d67b03582e605f0b3fed1de4f809311";
pub const DEFAULT_CUA_IMAGE_ARM64: &str = "ghcr.io/trycua/linux:24.04@sha256:237ca364c4ac81715bb7aa5046d780eacbe46687c3533d439f4df4458edf2bae";
pub const DEFAULT_CUA_WORKSPACE_DIR: &str = "/home/cua/workspace";
pub const DEFAULT_CUA_PORT: u16 = 3211;
