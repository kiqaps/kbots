use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use kbots_core::{
    AgentHarness, AgentStreamEvent, AgentTurnRequest, AgentTurnResult, CoreError,
    HarnessAvailability, HarnessKind, HostSecurityPolicy, LlmProviderKind, OpenAiApiMode, Result,
    RigBotHarnessConfig, SecretCipher, TokenUsage,
};
use kbots_db::DbPool;
use kbots_db::repos;
use rig::agent::{AgentBuilder, MultiTurnStreamItem};
use rig::completion::{Effort, GenerationOptions, OnUnsupported, Reasoning};
use rig::effect::HandlerKey;
use rig::handlers::Handlers;
use rig::message::{Message, ToolResultContent};
use rig::providers::chatgpt;
use rig::streaming::{Item, StreamEvent};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::mcp::{ConnectedMcpPool, McpToolOrigin};
use crate::oauth::{OAuthManager, format_oauth_error};
use crate::provider::{
    ResolvedLlmProvider, build_openai_compatible_client, probe_openai_compatible,
    resolve_workspace_provider,
};

const DEFAULT_MAX_TURNS: usize = 20;
const MAX_TOOL_PREVIEW_CHARS: usize = 2048;
const MAX_TITLE_PROMPT_CHARS: usize = 1000;
const MAX_GENERATED_TITLE_CHARS: usize = 80;
const THREAD_TITLE_SYSTEM_PROMPT: &str = "Generate a concise, descriptive title (3-6 words, max 60 characters) summarizing the user's message. Match the language of the user's message. Respond with ONLY the title text — no quotes, no markdown, no prefixes, and no trailing punctuation.";

/// Resolved display metadata for the LLM provider and model used by a Rig turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBotLlmInfo {
    pub provider_name: String,
    pub provider_kind: LlmProviderKind,
    pub model: String,
}

/// Resolves the effective LLM provider metadata and model name for a bot turn using the exact
/// same resolution priority as [`RigAgentHarness::run_turn`].
pub async fn resolve_bot_llm_info(
    db: &DbPool,
    cipher: &SecretCipher,
    workspace_id: &str,
    bot_model: Option<&str>,
    harness_config: &serde_json::Value,
) -> Result<ResolvedBotLlmInfo> {
    let bot_cfg = parse_bot_config(harness_config, &RigBotHarnessConfig::default());
    let resolved =
        resolve_workspace_provider(db, cipher, workspace_id, bot_cfg.provider_id.as_deref())
            .await?;
    let model = resolve_model_name(bot_model, bot_cfg.model.as_deref(), &resolved)?;
    Ok(ResolvedBotLlmInfo {
        provider_name: resolved.name().to_string(),
        provider_kind: resolved.kind(),
        model,
    })
}

/// In-process Rig agent runtime implementing `kbots_core::AgentHarness`.
///
/// Strictly enforces `HostSecurityPolicy::SandboxOnly` by registering only the turn's
/// dynamically discovered MCP tools (zero host filesystem or shell execution tools).
pub struct RigAgentHarness {
    db: DbPool,
    cipher: Arc<SecretCipher>,
    oauth: Arc<OAuthManager>,
    workspace_id: String,
    bot_config: RigBotHarnessConfig,
}

impl RigAgentHarness {
    pub fn new(
        db: DbPool,
        cipher: Arc<SecretCipher>,
        oauth: Arc<OAuthManager>,
        workspace_id: impl Into<String>,
        bot_config: RigBotHarnessConfig,
    ) -> Self {
        Self {
            db,
            cipher,
            oauth,
            workspace_id: workspace_id.into(),
            bot_config,
        }
    }

    /// Probes workspace LLM configuration and, when requested or default exists, tests connectivity.
    pub async fn probe_with_provider(
        &self,
        requested_provider_id: Option<&str>,
    ) -> Result<HarnessAvailability> {
        let rows = repos::list_llm_providers(&self.db, &self.workspace_id)
            .await
            .unwrap_or_default();
        let configured_providers: Vec<String> = rows.iter().map(|r| r.name.clone()).collect();
        let target_pid = requested_provider_id.or(self.bot_config.provider_id.as_deref());

        let resolved = match resolve_workspace_provider(
            &self.db,
            &self.cipher,
            &self.workspace_id,
            target_pid,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                return Ok(HarnessAvailability {
                    kind: HarnessKind::Rig,
                    name: "rig".to_string(),
                    display_name: Some("Embedded Rig Runtime".to_string()),
                    available: false,
                    version: Some(env!("CARGO_PKG_VERSION").to_string()),
                    provider_count: Some(rows.len()),
                    configured_providers,
                    message: Some(e.to_string()),
                });
            }
        };

        let probe_res = match &resolved {
            ResolvedLlmProvider::OpenAiCompatible {
                config, secrets, ..
            } => probe_openai_compatible(config, secrets, None).await?,
            ResolvedLlmProvider::OpenAiOAuth {
                provider_id,
                workspace_id,
                ..
            } => {
                self.oauth
                    .probe_oauth_provider(&self.db, &self.cipher, workspace_id, provider_id)
                    .await?
            }
        };

        Ok(HarnessAvailability {
            kind: HarnessKind::Rig,
            name: "rig".to_string(),
            display_name: Some("Embedded Rig Runtime".to_string()),
            available: probe_res.ok,
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            provider_count: Some(rows.len()),
            configured_providers,
            message: Some(probe_res.message),
        })
    }
}

#[async_trait]
impl AgentHarness for RigAgentHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Rig
    }

    async fn probe(&self) -> Result<HarnessAvailability> {
        self.probe_with_provider(None).await
    }

    async fn run_turn(
        &self,
        req: AgentTurnRequest,
        tx: mpsc::Sender<AgentStreamEvent>,
        cancel: CancellationToken,
    ) -> Result<AgentTurnResult> {
        // Explicit policy check: Rig never registers host filesystem/shell tools.
        match req.security_policy {
            HostSecurityPolicy::SandboxOnly => {}
        }

        let bot_cfg = parse_bot_config(&req.harness_config, &self.bot_config);
        let resolved = resolve_workspace_provider(
            &self.db,
            &self.cipher,
            &self.workspace_id,
            bot_cfg.provider_id.as_deref(),
        )
        .await?;

        let model_name =
            resolve_model_name(req.model.as_deref(), bot_cfg.model.as_deref(), &resolved)?;

        let mcp_pool = ConnectedMcpPool::connect_all(&req.mcp_servers).await?;

        let run_result = self
            .execute_with_mcp(
                &req,
                &bot_cfg,
                &resolved,
                &model_name,
                &mcp_pool.tools,
                &mcp_pool.tool_origins,
                &tx,
                cancel,
            )
            .await;

        mcp_pool.close_all().await;
        run_result
    }
}

impl RigAgentHarness {
    #[allow(clippy::too_many_arguments)]
    async fn execute_with_mcp(
        &self,
        req: &AgentTurnRequest,
        bot_cfg: &RigBotHarnessConfig,
        resolved: &ResolvedLlmProvider,
        model_name: &str,
        mcp_tools: &[rig::tool::DynamicTool],
        tool_origins: &HashMap<String, McpToolOrigin>,
        tx: &mpsc::Sender<AgentStreamEvent>,
        cancel: CancellationToken,
    ) -> Result<AgentTurnResult> {
        let mut builder = match resolved {
            ResolvedLlmProvider::OpenAiCompatible {
                config, secrets, ..
            } => {
                let effective_mode = bot_cfg.api_mode.unwrap_or(config.api_mode);
                let client =
                    build_openai_compatible_client(config, secrets, Some(effective_mode), None)?;
                let mut b = AgentBuilder::new(client.completion(model_name));
                if let Some(temp) = bot_cfg.temperature {
                    b = b.temperature(temp);
                }
                if let Some(max_tokens) = bot_cfg.max_tokens {
                    b = b.max_tokens(max_tokens);
                }
                b
            }
            ResolvedLlmProvider::OpenAiOAuth {
                provider_id,
                workspace_id,
                ..
            } => {
                // Codex subscription contract omits sampling controls (temperature / max_output_tokens).
                let signed_in = self.oauth.signed_in_model(
                    &self.db,
                    &self.cipher,
                    workspace_id,
                    provider_id,
                    model_name,
                )?;
                let handlers = Handlers::default();
                let key = HandlerKey::from("kbots/model:chatgpt");
                handlers.register(key.clone(), signed_in).map_err(|e| {
                    CoreError::Harness(format!("failed to register ChatGPT model handler: {e}"))
                })?;
                AgentBuilder::over_handlers(handlers, "kbots", key)
            }
        };

        if !req.system_prompt.trim().is_empty() {
            builder = builder.preamble(&req.system_prompt);
        }
        if !mcp_tools.is_empty() {
            builder = builder.dynamic_tools(mcp_tools.to_vec());
        }
        builder = builder.default_max_turns(bot_cfg.max_turns.unwrap_or(DEFAULT_MAX_TURNS));

        if let Some(effort_str) = bot_cfg.reasoning_effort.as_deref()
            && let Some(effort) = parse_reasoning_effort(effort_str)
        {
            let opts = GenerationOptions::default()
                .reasoning(Reasoning::Effort(effort))
                .on_unsupported(OnUnsupported::Ignore);
            builder = builder.options(opts);
        }

        let agent = builder.build();
        let history: Vec<Message> = req
            .recent_history
            .iter()
            .filter_map(|item| {
                let text = item.content.trim();
                if text.is_empty() {
                    return None;
                }
                match item.role.as_str() {
                    "user" => Some(Message::user(item.content.clone())),
                    "assistant" => Some(Message::assistant(item.content.clone())),
                    _ => None,
                }
            })
            .collect();

        let mut stream = agent
            .prompt(req.user_message.clone())
            .history(history)
            .stream();

        let deadline = tokio::time::sleep(req.timeout);
        tokio::pin!(deadline);

        let mut full_text = String::new();
        let mut thinking_text = String::new();
        let mut emitted_results: HashSet<String> = HashSet::new();
        let mut call_in_sum: u64 = 0;
        let mut call_out_sum: u64 = 0;
        let mut saw_call_in = false;
        let mut saw_call_out = false;
        let mut final_response_usage: Option<TokenUsage> = None;

        loop {
            let next_item = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    drop(stream);
                    let _ = tx.send(AgentStreamEvent::Failed {
                        message: "Turn cancelled".to_string(),
                    }).await;
                    return Err(CoreError::Cancelled("turn cancelled".to_string()));
                }
                _ = &mut deadline => {
                    drop(stream);
                    let msg = format!("agent turn timed out after {}s", req.timeout.as_secs());
                    let _ = tx.send(AgentStreamEvent::Failed { message: msg.clone() }).await;
                    return Err(CoreError::Timeout(msg));
                }
                item = stream.next() => item,
            };

            let Some(item_res) = next_item else {
                break;
            };

            match item_res {
                Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Text {
                    text,
                    ..
                }))) => {
                    if !text.is_empty() {
                        full_text.push_str(&text);
                        let _ = tx.send(AgentStreamEvent::TextDelta { text }).await;
                    }
                }
                Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(
                    StreamEvent::Reasoning { text, .. },
                ))) => {
                    if !text.is_empty() {
                        thinking_text.push_str(&text);
                        let _ = tx.send(AgentStreamEvent::ThinkingDelta { text }).await;
                    }
                }
                Ok(MultiTurnStreamItem::ToolExecutionStarted { tool_call }) => {
                    let call_id = tool_call.id.to_string();
                    let exposed = tool_call.function.name.as_str();
                    let (server_name, tool_name) = tool_origins
                        .get(exposed)
                        .map(|origin| {
                            (
                                origin.server_name.clone(),
                                origin.original_tool_name.clone(),
                            )
                        })
                        .unwrap_or_else(|| ("mcp".to_string(), exposed.to_string()));
                    let _ = tx
                        .send(AgentStreamEvent::ToolCallStart {
                            id: call_id,
                            server_name,
                            tool_name,
                            arguments_json: serde_json::Value::Object(tool_call.function.arguments),
                        })
                        .await;
                }
                Ok(MultiTurnStreamItem::ToolResultItem { tool_result, .. })
                | Ok(MultiTurnStreamItem::ToolResult { tool_result }) => {
                    let call_id = tool_result.call.to_string();
                    if emitted_results.insert(call_id.clone()) {
                        let output_preview = format_tool_result_preview(&tool_result);
                        let _ = tx
                            .send(AgentStreamEvent::ToolCallResult {
                                id: call_id,
                                is_error: tool_result.is_error,
                                output_preview,
                            })
                            .await;
                    }
                }
                Ok(MultiTurnStreamItem::CompletionCall(call)) => {
                    if let Some(i) = call.usage.input_tokens {
                        call_in_sum = call_in_sum.saturating_add(i);
                        saw_call_in = true;
                    }
                    if let Some(o) = call.usage.output_tokens {
                        call_out_sum = call_out_sum.saturating_add(o);
                        saw_call_out = true;
                    }
                }
                Ok(MultiTurnStreamItem::ModelTurnRetried { .. }) => {
                    full_text.clear();
                    thinking_text.clear();
                }
                Ok(MultiTurnStreamItem::FinalResponse(resp)) => {
                    let resp_out = resp.output();
                    if full_text.is_empty() && !resp_out.is_empty() {
                        let _ = tx
                            .send(AgentStreamEvent::TextDelta {
                                text: resp_out.clone(),
                            })
                            .await;
                        full_text = resp_out;
                    }
                    let u = resp.usage();
                    if u.input_tokens.is_some() || u.output_tokens.is_some() {
                        final_response_usage = Some(TokenUsage {
                            input_tokens: u.input_tokens,
                            output_tokens: u.output_tokens,
                        });
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    let raw = err.to_string();
                    let msg = if resolved.kind() == LlmProviderKind::OpenAiOAuth {
                        format_oauth_error(&raw)
                    } else {
                        raw
                    };
                    let _ = tx
                        .send(AgentStreamEvent::Failed {
                            message: msg.clone(),
                        })
                        .await;
                    return Err(CoreError::Harness(msg));
                }
            }
        }

        let usage = final_response_usage.or_else(|| {
            if saw_call_in || saw_call_out {
                Some(TokenUsage {
                    input_tokens: saw_call_in.then_some(call_in_sum),
                    output_tokens: saw_call_out.then_some(call_out_sum),
                })
            } else {
                None
            }
        });

        let _ = tx
            .send(AgentStreamEvent::Completed {
                usage: usage.clone(),
            })
            .await;

        let thinking_content = (!thinking_text.is_empty()).then_some(thinking_text);
        Ok(AgentTurnResult {
            session: None,
            full_text,
            thinking_content,
            usage,
        })
    }
}

fn parse_bot_config(
    raw: &serde_json::Value,
    fallback: &RigBotHarnessConfig,
) -> RigBotHarnessConfig {
    let mut cfg: RigBotHarnessConfig = serde_json::from_value(raw.clone()).unwrap_or_default();
    if cfg.provider_id.is_none() {
        cfg.provider_id = fallback.provider_id.clone();
    }
    if cfg.model.is_none() {
        cfg.model = fallback.model.clone();
    }
    if cfg.api_mode.is_none() {
        cfg.api_mode = fallback.api_mode;
    }
    if cfg.temperature.is_none() {
        cfg.temperature = fallback.temperature;
    }
    if cfg.max_tokens.is_none() {
        cfg.max_tokens = fallback.max_tokens;
    }
    if cfg.reasoning_effort.is_none() {
        cfg.reasoning_effort = fallback.reasoning_effort.clone();
    }
    if cfg.max_turns.is_none() {
        cfg.max_turns = fallback.max_turns;
    }
    cfg
}

fn resolve_model_name(
    req_model: Option<&str>,
    cfg_model: Option<&str>,
    provider: &ResolvedLlmProvider,
) -> Result<String> {
    let explicit = req_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| cfg_model.map(str::trim).filter(|s| !s.is_empty()))
        .or_else(|| {
            provider
                .default_model()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

    if let Some(m) = explicit {
        return Ok(m.to_string());
    }

    match provider {
        ResolvedLlmProvider::OpenAiOAuth { .. } => Ok(chatgpt::DEFAULT_MODEL.to_string()),
        ResolvedLlmProvider::OpenAiCompatible { name, .. } => {
            Err(CoreError::InvalidInput(format!(
                "No model specified for bot or provider '{name}'. Set a default model on the provider or select a model in Bot Settings."
            )))
        }
    }
}

fn parse_reasoning_effort(raw: &str) -> Option<Effort> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "minimal" => Some(Effort::Minimal),
        "low" => Some(Effort::Low),
        "medium" => Some(Effort::Medium),
        "high" => Some(Effort::High),
        "xhigh" | "x_high" | "very_high" => Some(Effort::XHigh),
        "max" => Some(Effort::Max),
        _ => None,
    }
}

fn format_tool_result_preview(result: &rig::message::ToolResult) -> String {
    let parts: Vec<String> = result
        .content
        .iter()
        .map(|c| match c {
            ToolResultContent::Json { value } => value.to_string(),
            ToolResultContent::Image(_) => "[image]".to_string(),
            other => other.as_text().unwrap_or("").to_string(),
        })
        .collect();
    let joined = parts.join("\n");
    if joined.len() <= MAX_TOOL_PREVIEW_CHARS {
        return joined;
    }
    let mut end = MAX_TOOL_PREVIEW_CHARS;
    while !joined.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    format!("{}...[truncated]", &joined[..end])
}

/// Checks whether a bot uses `OpenAiApiMode` explicitly supported in Rigbot config tests.
pub fn _api_mode_variants_check(m: OpenAiApiMode) -> &'static str {
    match m {
        OpenAiApiMode::Chat => "chat",
        OpenAiApiMode::Responses => "responses",
    }
}

/// Cleans raw LLM output into a single-line concise thread title.
pub fn sanitize_generated_title(raw: &str) -> Option<String> {
    let first_line = raw.lines().map(str::trim).find(|line| !line.is_empty())?;

    let mut s = first_line.trim();
    // Strip common markdown / label prefixes
    s = s.trim_start_matches(['#', '-', '*', '>']).trim();
    for prefix in ["Title:", "title:", "Título:", "título:"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
        }
    }
    // Strip matching or stray surrounding quotes / emphasis markers
    let trimmed_quotes =
        s.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | '_' | '“' | '”'));
    // Collapse internal whitespace
    let collapsed: String = trimmed_quotes
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let cleaned = collapsed.trim_end_matches(['.', ':', ';', ',']).trim();

    if cleaned.is_empty() {
        return None;
    }

    if cleaned.chars().count() <= MAX_GENERATED_TITLE_CHARS {
        return Some(cleaned.to_string());
    }

    let truncated: String = cleaned.chars().take(MAX_GENERATED_TITLE_CHARS).collect();
    Some(truncated.trim().to_string()).filter(|t| !t.is_empty())
}

/// Generates a concise thread title from the first user message using the workspace's
/// configured LLM provider and model.
#[allow(clippy::too_many_arguments)]
pub async fn generate_thread_title(
    db: &DbPool,
    cipher: &Arc<SecretCipher>,
    oauth: &Arc<OAuthManager>,
    workspace_id: &str,
    provider_id: &str,
    model_name: &str,
    user_message: &str,
    timeout: std::time::Duration,
) -> Result<String> {
    let model_trimmed = model_name.trim();
    if model_trimmed.is_empty() {
        return Err(CoreError::InvalidInput(
            "thread title generation model must not be empty".to_string(),
        ));
    }

    let resolved = resolve_workspace_provider(db, cipher, workspace_id, Some(provider_id)).await?;

    let mut builder = match &resolved {
        ResolvedLlmProvider::OpenAiCompatible {
            config, secrets, ..
        } => {
            let client = build_openai_compatible_client(config, secrets, None, None)?;
            AgentBuilder::new(client.completion(model_trimmed)).max_tokens(64)
        }
        ResolvedLlmProvider::OpenAiOAuth {
            provider_id,
            workspace_id,
            ..
        } => {
            let signed_in =
                oauth.signed_in_model(db, cipher, workspace_id, provider_id, model_trimmed)?;
            let handlers = Handlers::default();
            let key = HandlerKey::from("kbots/model:chatgpt_title");
            handlers.register(key.clone(), signed_in).map_err(|e| {
                CoreError::Harness(format!(
                    "failed to register ChatGPT title model handler: {e}"
                ))
            })?;
            AgentBuilder::over_handlers(handlers, "kbots", key)
        }
    };

    builder = builder
        .preamble(THREAD_TITLE_SYSTEM_PROMPT)
        .default_max_turns(1);

    let agent = builder.build();

    let prompt_snippet: String = user_message
        .trim()
        .chars()
        .take(MAX_TITLE_PROMPT_CHARS)
        .collect();
    let mut stream = agent.prompt(prompt_snippet).stream();
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);

    let mut full_text = String::new();
    loop {
        let next_item = tokio::select! {
            biased;
            _ = &mut deadline => {
                drop(stream);
                return Err(CoreError::Timeout(format!(
                    "thread title generation timed out after {}s",
                    timeout.as_secs()
                )));
            }
            item = stream.next() => item,
        };

        let Some(item_res) = next_item else {
            break;
        };

        match item_res {
            Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Text {
                text,
                ..
            }))) => {
                full_text.push_str(&text);
            }
            Ok(MultiTurnStreamItem::ModelTurnRetried { .. }) => {
                full_text.clear();
            }
            Ok(MultiTurnStreamItem::FinalResponse(resp)) => {
                let out = resp.output();
                if full_text.is_empty() && !out.is_empty() {
                    full_text = out;
                }
            }
            Ok(_) => {}
            Err(err) => {
                let raw = err.to_string();
                let msg = if resolved.kind() == LlmProviderKind::OpenAiOAuth {
                    format_oauth_error(&raw)
                } else {
                    raw
                };
                return Err(CoreError::Harness(msg));
            }
        }
    }

    sanitize_generated_title(&full_text)
        .ok_or_else(|| CoreError::Harness("LLM returned an empty thread title".to_string()))
}

#[cfg(test)]
mod title_tests {
    use super::sanitize_generated_title;

    #[test]
    fn sanitizes_quotes_prefixes_and_multiline_output() {
        assert_eq!(
            sanitize_generated_title("  \"Deploy Rust API to Fly.io.\" \nExtra line"),
            Some("Deploy Rust API to Fly.io".to_string())
        );
        assert_eq!(
            sanitize_generated_title("Title: **Fix Login Redirect Loop**"),
            Some("Fix Login Redirect Loop".to_string())
        );
        assert_eq!(
            sanitize_generated_title("# Título: Configurar   Docker   Compose:"),
            Some("Configurar Docker Compose".to_string())
        );
        assert_eq!(sanitize_generated_title("   \n  \"\"  "), None);
    }

    #[test]
    fn truncates_overlong_titles_safely() {
        let long = "a".repeat(120);
        let sanitized = sanitize_generated_title(&long).unwrap();
        assert_eq!(sanitized.chars().count(), 80);
    }
}
