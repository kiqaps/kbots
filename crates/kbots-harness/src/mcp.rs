use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use http::{HeaderName, HeaderValue};
use kbots_core::{CoreError, McpServerConfig, Result};
use rig::message::ToolName;
use rig::tool::DynamicTool;
use rig::tool::rmcp::{McpConnection, McpTool, client_config};
use rmcp::ServiceExt;
use rmcp::transport::TokioChildProcess;
use rmcp::transport::child_process::process_wrap::tokio::CommandWrap;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};

/// Identifies the originating MCP server and original wire tool name for a namespaced Rig tool.
#[derive(Debug, Clone)]
pub struct McpToolOrigin {
    pub server_name: String,
    pub original_tool_name: String,
}

/// Active MCP client connections and their namespaced Rig tools for a single agent turn.
pub struct ConnectedMcpPool {
    connections: Vec<McpConnection>,
    pub tools: Vec<DynamicTool>,
    pub tool_origins: HashMap<String, McpToolOrigin>,
}

impl ConnectedMcpPool {
    /// Connects to all configured MCP servers (`Http` or `Stdio`), discovers their tools,
    /// and exposes collision-free namespaced `DynamicTool` entries (`<server>__<tool>`).
    ///
    /// If any server fails to connect or list tools, any previously opened connections are
    /// closed cleanly before returning the error.
    pub async fn connect_all(servers: &[McpServerConfig]) -> Result<Self> {
        let mut connections: Vec<McpConnection> = Vec::with_capacity(servers.len());
        let mut tools: Vec<DynamicTool> = Vec::new();
        let mut tool_origins: HashMap<String, McpToolOrigin> = HashMap::new();
        let mut used_names: HashSet<String> = HashSet::new();

        for server in servers {
            let conn = match connect_one(server).await {
                Ok(c) => c,
                Err(err) => {
                    close_vec(connections).await;
                    return Err(err);
                }
            };

            let server_name = match server {
                McpServerConfig::Http { name, .. } | McpServerConfig::Stdio { name, .. } => {
                    name.clone()
                }
            };

            let discovered = match conn.tools().await {
                Ok(list) => list,
                Err(err) => {
                    conn.close().await;
                    close_vec(connections).await;
                    return Err(CoreError::Harness(format!(
                        "failed to list tools from MCP server '{server_name}': {err}"
                    )));
                }
            };

            connections.push(conn);

            for mcp_tool in discovered {
                let original_tool_name = mcp_tool.name().to_string();
                let exposed_name =
                    allocate_exposed_tool_name(&server_name, &original_tool_name, &mut used_names);
                let tool_name = ToolName::new(exposed_name.clone()).map_err(|e| {
                    CoreError::Harness(format!(
                        "invalid exposed MCP tool name '{exposed_name}': {e}"
                    ))
                })?;

                let renamed: McpTool = mcp_tool.with_name(tool_name);
                let dynamic = DynamicTool::try_from(renamed).map_err(|e| {
                    CoreError::Harness(format!(
                        "MCP tool '{original_tool_name}' on server '{server_name}' has incompatible schema: {e}"
                    ))
                })?;

                tool_origins.insert(
                    exposed_name,
                    McpToolOrigin {
                        server_name: server_name.clone(),
                        original_tool_name,
                    },
                );
                tools.push(dynamic);
            }
        }

        Ok(Self {
            connections,
            tools,
            tool_origins,
        })
    }

    /// Gracefully closes all live MCP connections and child transports.
    pub async fn close_all(self) {
        close_vec(self.connections).await;
    }
}

async fn close_vec(connections: Vec<McpConnection>) {
    for conn in connections {
        conn.close().await;
    }
}

async fn connect_one(server: &McpServerConfig) -> Result<McpConnection> {
    let client_info = client_config("kbots", env!("CARGO_PKG_VERSION"));
    match server {
        McpServerConfig::Http { name, url, headers } => {
            let mut config = StreamableHttpClientTransportConfig::with_uri(url.clone());
            let mut custom_headers: HashMap<HeaderName, HeaderValue> = HashMap::new();

            for (raw_key, raw_value) in headers {
                let key_trimmed = raw_key.trim();
                let lower = key_trimmed.to_ascii_lowercase();

                if lower == "authorization" {
                    let trimmed_val = raw_value.trim();
                    if let Some(bearer) = strip_bearer_prefix(trimmed_val) {
                        config = config.auth_header(bearer);
                        continue;
                    }
                    // Non-Bearer Authorization headers cannot use `.auth_header()`, so pass as custom header.
                }

                // Skip headers that rmcp manages internally and rejects in custom_headers.
                if matches!(
                    lower.as_str(),
                    "accept" | "mcp-session-id" | "last-event-id"
                ) {
                    continue;
                }

                let header_name = HeaderName::from_str(key_trimmed).map_err(|e| {
                    CoreError::Harness(format!(
                        "invalid HTTP header name '{key_trimmed}' for MCP server '{name}': {e}"
                    ))
                })?;
                let header_value = HeaderValue::from_str(raw_value).map_err(|e| {
                    CoreError::Harness(format!(
                        "invalid HTTP header value for '{key_trimmed}' on MCP server '{name}': {e}"
                    ))
                })?;
                custom_headers.insert(header_name, header_value);
            }

            if !custom_headers.is_empty() {
                config = config.custom_headers(custom_headers);
            }

            let transport =
                StreamableHttpClientTransport::with_client(reqwest::Client::new(), config);
            let service = client_info.serve(transport).await.map_err(|e| {
                CoreError::Harness(format!(
                    "failed to connect to HTTP MCP server '{name}' at '{url}': {e}"
                ))
            })?;
            Ok(McpConnection::new(service))
        }
        McpServerConfig::Stdio {
            name,
            command,
            args,
            env,
        } => {
            let cmd = CommandWrap::with_new(command, |c| {
                c.args(args);
                c.envs(env);
                c.kill_on_drop(true);
            });
            let transport = TokioChildProcess::new(cmd).map_err(|e| {
                CoreError::Harness(format!(
                    "failed to spawn stdio MCP server '{name}' ('{command}'): {e}"
                ))
            })?;
            let service = client_info.serve(transport).await.map_err(|e| {
                CoreError::Harness(format!(
                    "failed to initialize stdio MCP server '{name}': {e}"
                ))
            })?;
            Ok(McpConnection::new(service))
        }
    }
}

fn strip_bearer_prefix(value: &str) -> Option<String> {
    let prefix = "bearer ";
    if value.len() >= prefix.len() && value[..prefix.len()].eq_ignore_ascii_case(prefix) {
        let token = value[prefix.len()..].trim();
        if !token.is_empty() {
            return Some(token.to_string());
        }
    }
    None
}

fn sanitize_identifier_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "mcp".to_string()
    } else {
        trimmed
    }
}

fn allocate_exposed_tool_name(
    server_name: &str,
    tool_name: &str,
    used: &mut HashSet<String>,
) -> String {
    let srv = sanitize_identifier_segment(server_name);
    let tool = sanitize_identifier_segment(tool_name);
    let mut base = format!("{srv}__{tool}");
    // Many OpenAI-compatible function-calling endpoints cap tool names at 64 characters.
    if base.len() > 64 {
        base.truncate(64);
    }

    if used.insert(base.clone()) {
        return base;
    }

    for idx in 2usize.. {
        let suffix = format!("_{idx}");
        let max_prefix = 64usize.saturating_sub(suffix.len());
        let mut candidate = base.clone();
        if candidate.len() > max_prefix {
            candidate.truncate(max_prefix);
        }
        candidate.push_str(&suffix);
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}
