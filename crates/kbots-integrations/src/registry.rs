use std::collections::HashMap;
use std::sync::Arc;

use kbots_core::{CoreError, IntegrationKind, IntegrationProvider, Result};
use serde_json::Value;

use crate::github::GitHubProvider;
use crate::mcp_http::{McpHttpProvider, extract_target_url};
use crate::mcp_stdio::McpStdioProvider;
use crate::slack::SlackProvider;

pub struct IntegrationRegistry {
    providers: HashMap<IntegrationKind, Arc<dyn IntegrationProvider>>,
}

impl Default for IntegrationRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl IntegrationRegistry {
    pub fn new() -> Self {
        let mut providers: HashMap<IntegrationKind, Arc<dyn IntegrationProvider>> = HashMap::new();
        providers.insert(IntegrationKind::McpHttp, Arc::new(McpHttpProvider));
        providers.insert(IntegrationKind::McpStdio, Arc::new(McpStdioProvider));
        providers.insert(IntegrationKind::Slack, Arc::new(SlackProvider));
        providers.insert(IntegrationKind::Github, Arc::new(GitHubProvider));
        Self { providers }
    }

    pub fn provider_for(&self, kind_str: &str) -> Result<Arc<dyn IntegrationProvider>> {
        let kind = IntegrationKind::parse(kind_str).ok_or_else(|| {
            CoreError::InvalidInput(format!("unsupported integration kind '{kind_str}'"))
        })?;
        self.providers
            .get(&kind)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(format!("no provider for '{kind_str}'")))
    }
}

/// Returns true if an integration's target URL/origin (`url` or `api_base_url`) changed
/// between `old_config` and `new_config`. Per ADR-004, changing URL/origin MUST clear
/// previously saved encrypted secrets unless new secrets are supplied in the same request.
pub fn config_url_changed(old_config: &Value, new_config: &Value) -> bool {
    extract_target_url(old_config) != extract_target_url(new_config)
}

/// Checks if a subscription's `event_type` and `filter_json` match an incoming parsed webhook event.
pub fn subscription_matches_event(
    sub_event_type: &str,
    sub_filter_json: &str,
    incoming_event_type: &str,
    filter_context: &Value,
) -> bool {
    let type_ok = sub_event_type == "*"
        || sub_event_type == incoming_event_type
        || incoming_event_type
            .split_once('.')
            .map(|(prefix, _)| prefix == sub_event_type)
            .unwrap_or(false);
    if !type_ok {
        return false;
    }
    let filter: Value = serde_json::from_str(sub_filter_json).unwrap_or(Value::Null);
    let Some(filter_obj) = filter.as_object() else {
        return true;
    };
    for (k, expected) in filter_obj {
        if expected.is_null() || expected.as_str().map(|s| s.is_empty()).unwrap_or(false) {
            continue;
        }
        let actual = filter_context.get(k);
        if actual != Some(expected) {
            return false;
        }
    }
    true
}
