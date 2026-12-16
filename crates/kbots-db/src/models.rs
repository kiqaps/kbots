use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, FromRow, ToSchema)]
pub struct WorkspaceRow {
    pub id: String,
    pub name: String,
    pub slug: String,
    #[sqlx(default)]
    pub thread_title_provider_id: Option<String>,
    #[sqlx(default)]
    pub thread_title_model: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct UserRow {
    pub id: String,
    pub workspace_id: String,
    pub email: String,
    pub display_name: String,
    #[sqlx(default)]
    pub handle: String,
    pub password_hash: String,
    pub role: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PublicUser {
    pub id: String,
    pub workspace_id: String,
    pub email: String,
    pub display_name: String,
    pub handle: String,
    pub role: String,
    pub created_at: String,
}

impl From<UserRow> for PublicUser {
    fn from(u: UserRow) -> Self {
        Self {
            id: u.id,
            workspace_id: u.workspace_id,
            email: u.email,
            display_name: u.display_name,
            handle: u.handle,
            role: u.role,
            created_at: u.created_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow, ToSchema)]
pub struct ApiTokenRow {
    pub id: String,
    pub workspace_id: String,
    pub user_id: String,
    pub name: String,
    #[serde(skip_serializing)]
    pub token_hash: String,
    pub last_used_at: Option<String>,
    pub expires_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct BotRow {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub system_prompt: String,
    pub harness_type: String,
    pub harness_model: Option<String>,
    pub harness_config_json: String,
    pub sandbox_provider: String,
    pub sandbox_config_json: String,
    #[sqlx(default)]
    pub manages_environment: i64,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow, ToSchema)]
pub struct TeamRow {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub system_prompt: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow, ToSchema)]
pub struct ThreadRow {
    pub id: String,
    pub workspace_id: String,
    pub bot_id: Option<String>,
    #[sqlx(default)]
    pub team_id: Option<String>,
    pub title: String,
    pub origin: String,
    pub harness_session_driver: Option<String>,
    pub harness_session_id: Option<String>,
    pub created_by_user_id: Option<String>,
    pub archived_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow, ToSchema)]
pub struct MessageRow {
    pub id: String,
    pub workspace_id: String,
    pub thread_id: String,
    pub bot_id: Option<String>,
    pub sender_type: String,
    pub sender_user_id: Option<String>,
    pub content: String,
    pub tool_events_json: String,
    pub status: String,
    pub error_message: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub thinking_content: Option<String>,
    pub created_at: String,
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow, ToSchema)]
pub struct NotificationRow {
    pub id: String,
    pub workspace_id: String,
    #[sqlx(default)]
    pub user_id: Option<String>,
    pub bot_id: Option<String>,
    #[sqlx(default)]
    pub team_id: Option<String>,
    pub thread_id: Option<String>,
    pub title: String,
    pub body: String,
    pub level: String,
    pub read_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct SandboxRow {
    pub id: String,
    pub workspace_id: String,
    pub bot_id: String,
    pub provider_type: String,
    pub external_id: String,
    pub volume_name: String,
    pub state: String,
    pub mcp_url: Option<String>,
    pub encrypted_cua_token_blob: Option<Vec<u8>>,
    pub last_active_at: String,
    pub error_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct RoutineRow {
    pub id: String,
    pub workspace_id: String,
    pub bot_id: String,
    pub name: String,
    pub prompt: String,
    pub trigger_type: String,
    pub cron_expr: Option<String>,
    pub timezone: String,
    pub run_at: Option<String>,
    pub encrypted_webhook_secret_blob: Option<Vec<u8>>,
    pub target_thread_id: Option<String>,
    pub enabled: i64,
    pub timeout_secs: i64,
    pub next_run_at: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow, ToSchema)]
pub struct RoutineRunRow {
    pub id: String,
    pub workspace_id: String,
    pub routine_id: String,
    pub bot_id: String,
    pub thread_id: Option<String>,
    pub scheduled_for: Option<String>,
    pub webhook_event_id: Option<String>,
    pub subscription_id: Option<String>,
    pub trigger_payload_json: Option<String>,
    pub status: String,
    pub summary: Option<String>,
    pub error_message: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct IntegrationRow {
    pub id: String,
    pub workspace_id: String,
    pub kind: String,
    pub name: String,
    pub config_json: String,
    pub encrypted_secrets_blob: Option<Vec<u8>>,
    pub enabled: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow, ToSchema)]
pub struct RoutineEventSubscriptionRow {
    pub id: String,
    pub workspace_id: String,
    pub integration_id: String,
    pub routine_id: String,
    pub event_type: String,
    pub filter_json: String,
    pub enabled: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct WebhookEventRow {
    pub id: String,
    pub workspace_id: String,
    pub integration_id: Option<String>,
    pub source_type: String,
    pub source_id: String,
    pub external_delivery_id: Option<String>,
    pub sanitized_headers_json: String,
    pub payload_json: String,
    pub status: String,
    pub received_at: String,
    pub processed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct LlmProviderRow {
    pub id: String,
    pub workspace_id: String,
    pub kind: String,
    pub name: String,
    pub config_json: String,
    #[serde(skip_serializing)]
    pub encrypted_secrets_blob: Option<Vec<u8>>,
    pub is_default: i64,
    pub enabled: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct SkillRow {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata_json: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow, ToSchema)]
pub struct SkillBotRef {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow, ToSchema)]
pub struct ThreadActiveSkillRow {
    pub thread_id: String,
    pub skill_name: String,
    pub activated_at: String,
}
