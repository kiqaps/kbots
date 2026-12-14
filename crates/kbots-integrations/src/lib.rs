pub mod github;
pub mod mcp_http;
pub mod mcp_stdio;
pub mod registry;
pub mod slack;

pub use github::{
    DEFAULT_GITHUB_API_BASE, GitHubProvider, execute_github_tool, github_tool_definitions,
};
pub use mcp_http::{McpHttpProvider, extract_target_url};
pub use mcp_stdio::McpStdioProvider;
pub use registry::{IntegrationRegistry, config_url_changed, subscription_matches_event};
pub use slack::{
    DEFAULT_SLACK_API_BASE, SlackProvider, execute_slack_tool, slack_tool_definitions,
};
