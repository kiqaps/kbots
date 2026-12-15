use kbots_core::{CoreError, Result, new_id, now_rfc3339};
use sqlx::{Acquire, Row};

use crate::DbPool;
use crate::models::*;

fn map_sqlx_err(err: sqlx::Error) -> CoreError {
    match &err {
        sqlx::Error::RowNotFound => CoreError::NotFound("record not found".to_string()),
        sqlx::Error::Database(db_err) => {
            if db_err.is_unique_violation() {
                CoreError::Conflict(format!("unique constraint violated: {}", db_err.message()))
            } else if db_err.is_foreign_key_violation() {
                CoreError::InvalidInput(format!("foreign key violation: {}", db_err.message()))
            } else {
                CoreError::Internal(format!("database error: {}", db_err.message()))
            }
        }
        _ => CoreError::Internal(format!("database error: {err}")),
    }
}

pub fn slugify(input: &str) -> String {
    let mut s = String::new();
    let mut prev_dash = false;
    for ch in input.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            s.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !s.is_empty() {
            s.push('-');
            prev_dash = true;
        }
    }
    let trimmed = s.trim_matches('-').to_string();
    if trimmed.is_empty() {
        format!("item-{}", &new_id()[..6])
    } else {
        trimmed
    }
}

// ---------- Identity, Workspaces & Auth ----------

pub async fn count_users(pool: &DbPool) -> Result<i64> {
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)?;
    Ok(count)
}

/// Atomically creates the default workspace and initial owner user inside a `BEGIN IMMEDIATE`
/// SQLite transaction so concurrent setup requests can create at most one owner.
pub async fn setup_initial_owner(
    pool: &DbPool,
    workspace_name: &str,
    email: &str,
    display_name: &str,
    password_hash: &str,
) -> Result<(WorkspaceRow, UserRow)> {
    let mut conn = pool.acquire().await.map_err(map_sqlx_err)?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

    let res: Result<(WorkspaceRow, UserRow)> = async {
        let (existing,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
            .fetch_one(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
        if existing > 0 {
            return Err(CoreError::Conflict(
                "initial owner has already been configured".to_string(),
            ));
        }

        let now = now_rfc3339();
        let ws_id = new_id();
        let ws_slug = slugify(workspace_name);
        sqlx::query(
            "INSERT INTO workspaces (id, name, slug, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&ws_id)
        .bind(workspace_name)
        .bind(&ws_slug)
        .bind(&now)
        .bind(&now)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        let user_id = new_id();
        let email_norm = email.trim().to_lowercase();
        sqlx::query(
            "INSERT INTO users (id, workspace_id, email, display_name, password_hash, role, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, 'owner', ?, ?)",
        )
        .bind(&user_id)
        .bind(&ws_id)
        .bind(&email_norm)
        .bind(display_name)
        .bind(password_hash)
        .bind(&now)
        .bind(&now)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        let ws = WorkspaceRow {
            id: ws_id.clone(),
            name: workspace_name.to_string(),
            slug: ws_slug,
            thread_title_provider_id: None,
            thread_title_model: None,
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        let user = UserRow {
            id: user_id,
            workspace_id: ws_id,
            email: email_norm,
            display_name: display_name.to_string(),
            password_hash: password_hash.to_string(),
            role: "owner".to_string(),
            created_at: now.clone(),
            updated_at: now,
        };
        Ok((ws, user))
    }
    .await;

    match res {
        Ok(pair) => {
            sqlx::query("COMMIT")
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            Ok(pair)
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e)
        }
    }
}

pub async fn get_or_seed_dev_owner(
    pool: &DbPool,
    default_password_hash: &str,
) -> Result<(WorkspaceRow, UserRow)> {
    let existing: Option<UserRow> =
        sqlx::query_as("SELECT * FROM users WHERE role = 'owner' ORDER BY created_at ASC LIMIT 1")
            .fetch_optional(pool)
            .await
            .map_err(map_sqlx_err)?;
    if let Some(user) = existing {
        let ws = get_workspace(pool, &user.workspace_id).await?;
        return Ok((ws, user));
    }
    match setup_initial_owner(
        pool,
        "Dev Workspace",
        "dev@kbots.local",
        "Dev Owner",
        default_password_hash,
    )
    .await
    {
        Ok(pair) => Ok(pair),
        Err(CoreError::Conflict(_)) => {
            let user: UserRow = sqlx::query_as(
                "SELECT * FROM users WHERE role = 'owner' ORDER BY created_at ASC LIMIT 1",
            )
            .fetch_one(pool)
            .await
            .map_err(map_sqlx_err)?;
            let ws = get_workspace(pool, &user.workspace_id).await?;
            Ok((ws, user))
        }
        Err(e) => Err(e),
    }
}

pub async fn create_workspace(pool: &DbPool, name: &str, slug: &str) -> Result<WorkspaceRow> {
    let now = now_rfc3339();
    let id = new_id();
    sqlx::query(
        "INSERT INTO workspaces (id, name, slug, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(name)
    .bind(slug)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(WorkspaceRow {
        id,
        name: name.to_string(),
        slug: slug.to_string(),
        thread_title_provider_id: None,
        thread_title_model: None,
        created_at: now.clone(),
        updated_at: now,
    })
}

pub async fn get_workspace(pool: &DbPool, workspace_id: &str) -> Result<WorkspaceRow> {
    sqlx::query_as("SELECT * FROM workspaces WHERE id = ?")
        .bind(workspace_id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn update_workspace_thread_title_model(
    pool: &DbPool,
    workspace_id: &str,
    provider_id: Option<&str>,
    model: Option<&str>,
) -> Result<WorkspaceRow> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE workspaces
         SET thread_title_provider_id = ?, thread_title_model = ?, updated_at = ?
         WHERE id = ?",
    )
    .bind(provider_id)
    .bind(model)
    .bind(&now)
    .bind(workspace_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound(format!(
            "workspace {workspace_id} not found"
        )));
    }
    get_workspace(pool, workspace_id).await
}

pub async fn create_user(
    pool: &DbPool,
    workspace_id: &str,
    email: &str,
    display_name: &str,
    password_hash: &str,
    role: &str,
) -> Result<UserRow> {
    let now = now_rfc3339();
    let id = new_id();
    let email_norm = email.trim().to_lowercase();
    sqlx::query(
        "INSERT INTO users (id, workspace_id, email, display_name, password_hash, role, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(workspace_id)
    .bind(&email_norm)
    .bind(display_name)
    .bind(password_hash)
    .bind(role)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(UserRow {
        id,
        workspace_id: workspace_id.to_string(),
        email: email_norm,
        display_name: display_name.to_string(),
        password_hash: password_hash.to_string(),
        role: role.to_string(),
        created_at: now.clone(),
        updated_at: now,
    })
}

pub async fn find_user_by_email(pool: &DbPool, email: &str) -> Result<Option<UserRow>> {
    sqlx::query_as("SELECT * FROM users WHERE email = ?")
        .bind(email.trim().to_lowercase())
        .fetch_optional(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn get_user_in_workspace(
    pool: &DbPool,
    workspace_id: &str,
    user_id: &str,
) -> Result<UserRow> {
    sqlx::query_as("SELECT * FROM users WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn list_workspace_users(pool: &DbPool, workspace_id: &str) -> Result<Vec<UserRow>> {
    sqlx::query_as("SELECT * FROM users WHERE workspace_id = ? ORDER BY created_at ASC")
        .bind(workspace_id)
        .fetch_all(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn update_user_password(
    pool: &DbPool,
    workspace_id: &str,
    user_id: &str,
    new_password_hash: &str,
) -> Result<()> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE users SET password_hash = ?, updated_at = ? WHERE workspace_id = ? AND id = ?",
    )
    .bind(new_password_hash)
    .bind(&now)
    .bind(workspace_id)
    .bind(user_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound("user not found".to_string()));
    }
    Ok(())
}

pub async fn create_session(
    pool: &DbPool,
    user_id: &str,
    token_hash: &str,
    expires_at: &str,
) -> Result<String> {
    let id = new_id();
    let now = now_rfc3339();
    sqlx::query(
        "INSERT INTO sessions (id, user_id, token_hash, expires_at, created_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(user_id)
    .bind(token_hash)
    .bind(expires_at)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(id)
}

pub async fn resolve_session_user(pool: &DbPool, token_hash: &str) -> Result<Option<UserRow>> {
    let now = now_rfc3339();
    sqlx::query_as(
        "SELECT u.* FROM sessions s
         INNER JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = ? AND s.expires_at > ?",
    )
    .bind(token_hash)
    .bind(&now)
    .fetch_optional(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn delete_session_by_hash(pool: &DbPool, token_hash: &str) -> Result<()> {
    sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
        .bind(token_hash)
        .execute(pool)
        .await
        .map_err(map_sqlx_err)?;
    Ok(())
}

pub async fn create_api_token(
    pool: &DbPool,
    workspace_id: &str,
    user_id: &str,
    name: &str,
    token_hash: &str,
    expires_at: Option<&str>,
) -> Result<ApiTokenRow> {
    let id = new_id();
    let now = now_rfc3339();
    sqlx::query(
        "INSERT INTO api_tokens (id, workspace_id, user_id, name, token_hash, expires_at, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(workspace_id)
    .bind(user_id)
    .bind(name)
    .bind(token_hash)
    .bind(expires_at)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(ApiTokenRow {
        id,
        workspace_id: workspace_id.to_string(),
        user_id: user_id.to_string(),
        name: name.to_string(),
        token_hash: token_hash.to_string(),
        last_used_at: None,
        expires_at: expires_at.map(String::from),
        created_at: now,
    })
}

pub async fn resolve_api_token_user(pool: &DbPool, token_hash: &str) -> Result<Option<UserRow>> {
    let now = now_rfc3339();
    let user: Option<UserRow> = sqlx::query_as(
        "SELECT u.* FROM api_tokens t
         INNER JOIN users u ON u.id = t.user_id AND u.workspace_id = t.workspace_id
         WHERE t.token_hash = ? AND (t.expires_at IS NULL OR t.expires_at > ?)",
    )
    .bind(token_hash)
    .bind(&now)
    .fetch_optional(pool)
    .await
    .map_err(map_sqlx_err)?;
    if user.is_some() {
        let _ = sqlx::query("UPDATE api_tokens SET last_used_at = ? WHERE token_hash = ?")
            .bind(&now)
            .bind(token_hash)
            .execute(pool)
            .await;
    }
    Ok(user)
}

pub async fn list_api_tokens(
    pool: &DbPool,
    workspace_id: &str,
    user_id: &str,
) -> Result<Vec<ApiTokenRow>> {
    sqlx::query_as(
        "SELECT * FROM api_tokens WHERE workspace_id = ? AND user_id = ? ORDER BY created_at DESC",
    )
    .bind(workspace_id)
    .bind(user_id)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn delete_api_token(
    pool: &DbPool,
    workspace_id: &str,
    user_id: &str,
    token_id: &str,
) -> Result<()> {
    let res =
        sqlx::query("DELETE FROM api_tokens WHERE workspace_id = ? AND user_id = ? AND id = ?")
            .bind(workspace_id)
            .bind(user_id)
            .bind(token_id)
            .execute(pool)
            .await
            .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound("api token not found".to_string()));
    }
    Ok(())
}

// ---------- Bots ----------

pub struct CreateBotParams<'a> {
    pub workspace_id: &'a str,
    pub name: &'a str,
    pub description: &'a str,
    pub system_prompt: &'a str,
    pub harness_type: &'a str,
    pub harness_model: Option<&'a str>,
    pub harness_config_json: &'a str,
    pub sandbox_provider: &'a str,
    pub sandbox_config_json: &'a str,
}

pub async fn create_bot(pool: &DbPool, params: CreateBotParams<'_>) -> Result<BotRow> {
    let id = new_id();
    let now = now_rfc3339();
    let base_slug = slugify(params.name);
    let slug = format!("{base_slug}-{}", &id[id.len().saturating_sub(4)..]);
    sqlx::query(
        "INSERT INTO bots (id, workspace_id, name, slug, description, system_prompt, harness_type, harness_model, harness_config_json, sandbox_provider, sandbox_config_json, status, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'active', ?, ?)",
    )
    .bind(&id)
    .bind(params.workspace_id)
    .bind(params.name)
    .bind(&slug)
    .bind(params.description)
    .bind(params.system_prompt)
    .bind(params.harness_type)
    .bind(params.harness_model)
    .bind(params.harness_config_json)
    .bind(params.sandbox_provider)
    .bind(params.sandbox_config_json)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    get_bot(pool, params.workspace_id, &id).await
}

pub async fn list_bots(pool: &DbPool, workspace_id: &str) -> Result<Vec<BotRow>> {
    sqlx::query_as("SELECT * FROM bots WHERE workspace_id = ? ORDER BY created_at ASC")
        .bind(workspace_id)
        .fetch_all(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn get_bot(pool: &DbPool, workspace_id: &str, bot_id: &str) -> Result<BotRow> {
    sqlx::query_as("SELECT * FROM bots WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(bot_id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

#[derive(Default)]
pub struct UpdateBotParams {
    pub name: Option<String>,
    pub description: Option<String>,
    pub system_prompt: Option<String>,
    pub harness_type: Option<String>,
    pub harness_model: Option<Option<String>>,
    pub harness_config_json: Option<String>,
    pub sandbox_provider: Option<String>,
    pub sandbox_config_json: Option<String>,
    pub status: Option<String>,
}

pub async fn update_bot(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
    patch: UpdateBotParams,
) -> Result<BotRow> {
    let mut bot = get_bot(pool, workspace_id, bot_id).await?;
    if let Some(v) = patch.name {
        bot.name = v;
    }
    if let Some(v) = patch.description {
        bot.description = v;
    }
    if let Some(v) = patch.system_prompt {
        bot.system_prompt = v;
    }
    if let Some(v) = patch.harness_type {
        bot.harness_type = v;
    }
    if let Some(v) = patch.harness_model {
        bot.harness_model = v;
    }
    if let Some(v) = patch.harness_config_json {
        bot.harness_config_json = v;
    }
    if let Some(v) = patch.sandbox_provider {
        bot.sandbox_provider = v;
    }
    if let Some(v) = patch.sandbox_config_json {
        bot.sandbox_config_json = v;
    }
    if let Some(v) = patch.status {
        bot.status = v;
    }
    bot.updated_at = now_rfc3339();
    sqlx::query(
        "UPDATE bots SET name=?, description=?, system_prompt=?, harness_type=?, harness_model=?, harness_config_json=?, sandbox_provider=?, sandbox_config_json=?, status=?, updated_at=?
         WHERE workspace_id = ? AND id = ?",
    )
    .bind(&bot.name)
    .bind(&bot.description)
    .bind(&bot.system_prompt)
    .bind(&bot.harness_type)
    .bind(&bot.harness_model)
    .bind(&bot.harness_config_json)
    .bind(&bot.sandbox_provider)
    .bind(&bot.sandbox_config_json)
    .bind(&bot.status)
    .bind(&bot.updated_at)
    .bind(workspace_id)
    .bind(bot_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(bot)
}

pub async fn delete_bot(pool: &DbPool, workspace_id: &str, bot_id: &str) -> Result<()> {
    let res = sqlx::query("DELETE FROM bots WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(bot_id)
        .execute(pool)
        .await
        .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound("bot not found".to_string()));
    }
    Ok(())
}

// ---------- Threads & Messages ----------

pub async fn create_thread(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
    title: &str,
    origin: &str,
    created_by_user_id: Option<&str>,
) -> Result<ThreadRow> {
    // Verify bot belongs to workspace
    let _ = get_bot(pool, workspace_id, bot_id).await?;
    let id = new_id();
    let now = now_rfc3339();
    sqlx::query(
        "INSERT INTO threads (id, workspace_id, bot_id, title, origin, created_by_user_id, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(workspace_id)
    .bind(bot_id)
    .bind(title)
    .bind(origin)
    .bind(created_by_user_id)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;

    let _ = sqlx::query(
        "INSERT OR IGNORE INTO thread_participants (thread_id, bot_id, role) VALUES (?, ?, 'primary')",
    )
    .bind(&id)
    .bind(bot_id)
    .execute(pool)
    .await;

    get_thread(pool, workspace_id, &id).await
}

pub async fn list_bot_threads(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
) -> Result<Vec<ThreadRow>> {
    sqlx::query_as(
        "SELECT * FROM threads WHERE workspace_id = ? AND bot_id = ? AND archived_at IS NULL ORDER BY updated_at DESC",
    )
    .bind(workspace_id)
    .bind(bot_id)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn list_bot_thread_ids(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
) -> Result<Vec<String>> {
    let rows: Vec<(String,)> =
        sqlx::query_as("SELECT id FROM threads WHERE workspace_id = ? AND bot_id = ?")
            .bind(workspace_id)
            .bind(bot_id)
            .fetch_all(pool)
            .await
            .map_err(map_sqlx_err)?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

pub async fn get_thread(pool: &DbPool, workspace_id: &str, thread_id: &str) -> Result<ThreadRow> {
    sqlx::query_as("SELECT * FROM threads WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn update_thread_title(
    pool: &DbPool,
    workspace_id: &str,
    thread_id: &str,
    title: &str,
) -> Result<ThreadRow> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE threads SET title = ?, updated_at = ? WHERE workspace_id = ? AND id = ?",
    )
    .bind(title)
    .bind(&now)
    .bind(workspace_id)
    .bind(thread_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound("thread not found".to_string()));
    }
    get_thread(pool, workspace_id, thread_id).await
}

pub async fn update_thread_harness_session(
    pool: &DbPool,
    workspace_id: &str,
    thread_id: &str,
    driver: &str,
    session_id: &str,
) -> Result<()> {
    let now = now_rfc3339();
    sqlx::query(
        "UPDATE threads SET harness_session_driver = ?, harness_session_id = ?, updated_at = ?
         WHERE workspace_id = ? AND id = ?",
    )
    .bind(driver)
    .bind(session_id)
    .bind(&now)
    .bind(workspace_id)
    .bind(thread_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(())
}

pub async fn delete_thread(pool: &DbPool, workspace_id: &str, thread_id: &str) -> Result<()> {
    let res = sqlx::query("DELETE FROM threads WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(thread_id)
        .execute(pool)
        .await
        .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound("thread not found".to_string()));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_message(
    pool: &DbPool,
    workspace_id: &str,
    thread_id: &str,
    bot_id: Option<&str>,
    sender_type: &str,
    sender_user_id: Option<&str>,
    content: &str,
    status: &str,
) -> Result<MessageRow> {
    let id = new_id();
    let now = now_rfc3339();
    let completed_at = if status == "completed" {
        Some(now.clone())
    } else {
        None
    };
    sqlx::query(
        "INSERT INTO messages (id, workspace_id, thread_id, bot_id, sender_type, sender_user_id, content, tool_events_json, status, created_at, completed_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, '[]', ?, ?, ?)",
    )
    .bind(&id)
    .bind(workspace_id)
    .bind(thread_id)
    .bind(bot_id)
    .bind(sender_type)
    .bind(sender_user_id)
    .bind(content)
    .bind(status)
    .bind(&now)
    .bind(&completed_at)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;

    let _ = sqlx::query("UPDATE threads SET updated_at = ? WHERE workspace_id = ? AND id = ?")
        .bind(&now)
        .bind(workspace_id)
        .bind(thread_id)
        .execute(pool)
        .await;

    get_message(pool, workspace_id, &id).await
}

pub async fn get_message(
    pool: &DbPool,
    workspace_id: &str,
    message_id: &str,
) -> Result<MessageRow> {
    sqlx::query_as("SELECT * FROM messages WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(message_id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

#[allow(clippy::too_many_arguments)]
pub async fn update_message_state_with_metrics(
    pool: &DbPool,
    workspace_id: &str,
    message_id: &str,
    content: &str,
    tool_events_json: &str,
    status: &str,
    error_message: Option<&str>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    thinking_content: Option<&str>,
) -> Result<()> {
    let completed_at = if status != "streaming" {
        Some(now_rfc3339())
    } else {
        None
    };
    sqlx::query(
        "UPDATE messages
         SET content = ?,
             tool_events_json = ?,
             status = ?,
             error_message = ?,
             input_tokens = COALESCE(?, input_tokens),
             output_tokens = COALESCE(?, output_tokens),
             thinking_content = COALESCE(?, thinking_content),
             completed_at = COALESCE(?, completed_at)
         WHERE workspace_id = ? AND id = ?",
    )
    .bind(content)
    .bind(tool_events_json)
    .bind(status)
    .bind(error_message)
    .bind(input_tokens)
    .bind(output_tokens)
    .bind(thinking_content)
    .bind(&completed_at)
    .bind(workspace_id)
    .bind(message_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(())
}

pub async fn update_message_state(
    pool: &DbPool,
    workspace_id: &str,
    message_id: &str,
    content: &str,
    tool_events_json: &str,
    status: &str,
    error_message: Option<&str>,
) -> Result<()> {
    update_message_state_with_metrics(
        pool,
        workspace_id,
        message_id,
        content,
        tool_events_json,
        status,
        error_message,
        None,
        None,
        None,
    )
    .await
}

pub async fn list_thread_messages(
    pool: &DbPool,
    workspace_id: &str,
    thread_id: &str,
) -> Result<Vec<MessageRow>> {
    sqlx::query_as(
        "SELECT * FROM messages WHERE workspace_id = ? AND thread_id = ? ORDER BY created_at ASC, rowid ASC",
    )
    .bind(workspace_id)
    .bind(thread_id)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn count_thread_user_messages(
    pool: &DbPool,
    workspace_id: &str,
    thread_id: &str,
) -> Result<i64> {
    let (cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM messages WHERE workspace_id = ? AND thread_id = ? AND sender_type = 'user'",
    )
    .bind(workspace_id)
    .bind(thread_id)
    .fetch_one(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(cnt)
}

pub async fn reconcile_orphaned_streaming_messages(pool: &DbPool) -> Result<u64> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE messages SET status = 'failed', error_message = 'Server restarted during turn', completed_at = ?
         WHERE status = 'streaming'",
    )
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(res.rows_affected())
}

// ---------- Notifications ----------

pub async fn create_notification(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: Option<&str>,
    thread_id: Option<&str>,
    title: &str,
    body: &str,
    level: &str,
) -> Result<NotificationRow> {
    let id = new_id();
    let now = now_rfc3339();
    sqlx::query(
        "INSERT INTO notifications (id, workspace_id, bot_id, thread_id, title, body, level, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(workspace_id)
    .bind(bot_id)
    .bind(thread_id)
    .bind(title)
    .bind(body)
    .bind(level)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    sqlx::query_as("SELECT * FROM notifications WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(&id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn list_notifications(
    pool: &DbPool,
    workspace_id: &str,
    limit: i64,
) -> Result<Vec<NotificationRow>> {
    sqlx::query_as(
        "SELECT * FROM notifications WHERE workspace_id = ? ORDER BY created_at DESC LIMIT ?",
    )
    .bind(workspace_id)
    .bind(limit.clamp(1, 200))
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn mark_notification_read(
    pool: &DbPool,
    workspace_id: &str,
    notification_id: &str,
) -> Result<NotificationRow> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE notifications SET read_at = COALESCE(read_at, ?) WHERE workspace_id = ? AND id = ?",
    )
    .bind(&now)
    .bind(workspace_id)
    .bind(notification_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound("notification not found".to_string()));
    }
    sqlx::query_as("SELECT * FROM notifications WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(notification_id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

// ---------- Sandboxes ----------

pub async fn get_sandbox_by_bot(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
) -> Result<Option<SandboxRow>> {
    sqlx::query_as("SELECT * FROM sandboxes WHERE workspace_id = ? AND bot_id = ?")
        .bind(workspace_id)
        .bind(bot_id)
        .fetch_optional(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn list_sandboxes_all(pool: &DbPool) -> Result<Vec<SandboxRow>> {
    sqlx::query_as("SELECT * FROM sandboxes")
        .fetch_all(pool)
        .await
        .map_err(map_sqlx_err)
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_sandbox(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
    provider_type: &str,
    external_id: &str,
    volume_name: &str,
    state: &str,
    mcp_url: Option<&str>,
    encrypted_cua_token_blob: Option<&[u8]>,
    error_message: Option<&str>,
) -> Result<SandboxRow> {
    let id = new_id();
    let now = now_rfc3339();
    sqlx::query(
        "INSERT INTO sandboxes (id, workspace_id, bot_id, provider_type, external_id, volume_name, state, mcp_url, encrypted_cua_token_blob, last_active_at, error_message, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(bot_id) DO UPDATE SET
           provider_type = excluded.provider_type,
           external_id = excluded.external_id,
           volume_name = excluded.volume_name,
           state = excluded.state,
           mcp_url = excluded.mcp_url,
           encrypted_cua_token_blob = COALESCE(excluded.encrypted_cua_token_blob, sandboxes.encrypted_cua_token_blob),
           last_active_at = excluded.last_active_at,
           error_message = excluded.error_message,
           updated_at = excluded.updated_at",
    )
    .bind(&id)
    .bind(workspace_id)
    .bind(bot_id)
    .bind(provider_type)
    .bind(external_id)
    .bind(volume_name)
    .bind(state)
    .bind(mcp_url)
    .bind(encrypted_cua_token_blob)
    .bind(&now)
    .bind(error_message)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;

    get_sandbox_by_bot(pool, workspace_id, bot_id)
        .await?
        .ok_or_else(|| CoreError::Internal("sandbox row missing after upsert".to_string()))
}

pub async fn update_sandbox_state(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
    state: &str,
    error_message: Option<&str>,
) -> Result<()> {
    let now = now_rfc3339();
    sqlx::query(
        "UPDATE sandboxes SET state = ?, error_message = ?, updated_at = ? WHERE workspace_id = ? AND bot_id = ?",
    )
    .bind(state)
    .bind(error_message)
    .bind(&now)
    .bind(workspace_id)
    .bind(bot_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(())
}

pub async fn touch_sandbox_activity(pool: &DbPool, workspace_id: &str, bot_id: &str) -> Result<()> {
    let now = now_rfc3339();
    sqlx::query("UPDATE sandboxes SET last_active_at = ?, updated_at = ? WHERE workspace_id = ? AND bot_id = ?")
        .bind(&now)
        .bind(&now)
        .bind(workspace_id)
        .bind(bot_id)
        .execute(pool)
        .await
        .map_err(map_sqlx_err)?;
    Ok(())
}

pub async fn reconcile_orphaned_creating_sandboxes(pool: &DbPool) -> Result<u64> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE sandboxes SET state = 'stopped', error_message = NULL, updated_at = ?
         WHERE state = 'creating'",
    )
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(res.rows_affected())
}

// ---------- Routines & Routine Runs ----------

pub struct CreateRoutineParams<'a> {
    pub workspace_id: &'a str,
    pub bot_id: &'a str,
    pub name: &'a str,
    pub prompt: &'a str,
    pub trigger_type: &'a str,
    pub cron_expr: Option<&'a str>,
    pub timezone: &'a str,
    pub run_at: Option<&'a str>,
    pub encrypted_webhook_secret_blob: Option<&'a [u8]>,
    pub target_thread_id: Option<&'a str>,
    pub enabled: bool,
    pub timeout_secs: i64,
    pub next_run_at: Option<&'a str>,
    pub created_by: &'a str,
}

pub async fn create_routine(pool: &DbPool, p: CreateRoutineParams<'_>) -> Result<RoutineRow> {
    let _ = get_bot(pool, p.workspace_id, p.bot_id).await?;
    if let Some(tid) = p.target_thread_id {
        let th = get_thread(pool, p.workspace_id, tid).await?;
        if th.bot_id != p.bot_id {
            return Err(CoreError::InvalidInput(
                "target_thread_id must belong to the same bot".to_string(),
            ));
        }
    }
    let id = new_id();
    let now = now_rfc3339();
    sqlx::query(
        "INSERT INTO routines (id, workspace_id, bot_id, name, prompt, trigger_type, cron_expr, timezone, run_at, encrypted_webhook_secret_blob, target_thread_id, enabled, timeout_secs, next_run_at, created_by, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(p.workspace_id)
    .bind(p.bot_id)
    .bind(p.name)
    .bind(p.prompt)
    .bind(p.trigger_type)
    .bind(p.cron_expr)
    .bind(p.timezone)
    .bind(p.run_at)
    .bind(p.encrypted_webhook_secret_blob)
    .bind(p.target_thread_id)
    .bind(if p.enabled { 1i64 } else { 0i64 })
    .bind(p.timeout_secs)
    .bind(p.next_run_at)
    .bind(p.created_by)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    get_routine(pool, p.workspace_id, &id).await
}

pub async fn get_routine(
    pool: &DbPool,
    workspace_id: &str,
    routine_id: &str,
) -> Result<RoutineRow> {
    sqlx::query_as("SELECT * FROM routines WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(routine_id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn get_routine_by_id_unchecked(pool: &DbPool, routine_id: &str) -> Result<RoutineRow> {
    sqlx::query_as("SELECT * FROM routines WHERE id = ?")
        .bind(routine_id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn list_bot_routines(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
) -> Result<Vec<RoutineRow>> {
    sqlx::query_as(
        "SELECT * FROM routines WHERE workspace_id = ? AND bot_id = ? ORDER BY created_at DESC",
    )
    .bind(workspace_id)
    .bind(bot_id)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

#[allow(clippy::too_many_arguments)]
pub async fn update_routine(
    pool: &DbPool,
    workspace_id: &str,
    routine_id: &str,
    name: Option<&str>,
    prompt: Option<&str>,
    cron_expr: Option<Option<&str>>,
    timezone: Option<&str>,
    run_at: Option<Option<&str>>,
    target_thread_id: Option<Option<&str>>,
    enabled: Option<bool>,
    timeout_secs: Option<i64>,
    next_run_at: Option<Option<&str>>,
) -> Result<RoutineRow> {
    let mut r = get_routine(pool, workspace_id, routine_id).await?;
    if let Some(tid_opt) = target_thread_id {
        if let Some(tid) = tid_opt {
            let th = get_thread(pool, workspace_id, tid).await?;
            if th.bot_id != r.bot_id {
                return Err(CoreError::InvalidInput(
                    "target_thread_id must belong to the same bot".to_string(),
                ));
            }
        }
        r.target_thread_id = tid_opt.map(String::from);
    }
    if let Some(v) = name {
        r.name = v.to_string();
    }
    if let Some(v) = prompt {
        r.prompt = v.to_string();
    }
    if let Some(v) = cron_expr {
        r.cron_expr = v.map(String::from);
    }
    if let Some(v) = timezone {
        r.timezone = v.to_string();
    }
    if let Some(v) = run_at {
        r.run_at = v.map(String::from);
    }
    if let Some(v) = enabled {
        r.enabled = if v { 1 } else { 0 };
    }
    if let Some(v) = timeout_secs {
        r.timeout_secs = v;
    }
    if let Some(v) = next_run_at {
        r.next_run_at = v.map(String::from);
    }
    r.updated_at = now_rfc3339();
    sqlx::query(
        "UPDATE routines SET name=?, prompt=?, cron_expr=?, timezone=?, run_at=?, target_thread_id=?, enabled=?, timeout_secs=?, next_run_at=?, updated_at=?
         WHERE workspace_id = ? AND id = ?",
    )
    .bind(&r.name)
    .bind(&r.prompt)
    .bind(&r.cron_expr)
    .bind(&r.timezone)
    .bind(&r.run_at)
    .bind(&r.target_thread_id)
    .bind(r.enabled)
    .bind(r.timeout_secs)
    .bind(&r.next_run_at)
    .bind(&r.updated_at)
    .bind(workspace_id)
    .bind(routine_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(r)
}

pub async fn update_routine_webhook_secret(
    pool: &DbPool,
    workspace_id: &str,
    routine_id: &str,
    encrypted_blob: &[u8],
) -> Result<()> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE routines SET encrypted_webhook_secret_blob = ?, updated_at = ? WHERE workspace_id = ? AND id = ?",
    )
    .bind(encrypted_blob)
    .bind(&now)
    .bind(workspace_id)
    .bind(routine_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound("routine not found".to_string()));
    }
    Ok(())
}

pub async fn delete_routine(pool: &DbPool, workspace_id: &str, routine_id: &str) -> Result<()> {
    let res = sqlx::query("DELETE FROM routines WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(routine_id)
        .execute(pool)
        .await
        .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound("routine not found".to_string()));
    }
    Ok(())
}

pub async fn list_due_routines(pool: &DbPool, now_utc: &str) -> Result<Vec<RoutineRow>> {
    sqlx::query_as(
        "SELECT * FROM routines WHERE enabled = 1 AND next_run_at IS NOT NULL AND next_run_at <= ? ORDER BY next_run_at ASC",
    )
    .bind(now_utc)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn next_scheduled_routine_time(pool: &DbPool) -> Result<Option<String>> {
    let row: Option<(Option<String>,)> = sqlx::query_as(
        "SELECT MIN(next_run_at) FROM routines WHERE enabled = 1 AND next_run_at IS NOT NULL",
    )
    .fetch_optional(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(row.and_then(|r| r.0))
}

/// Atomically claims a due routine occurrence inside `BEGIN IMMEDIATE`, guarded by
/// `UNIQUE(routine_id, scheduled_for)`, advancing `next_run_at` or disabling `once`.
pub async fn claim_scheduled_routine_run(
    pool: &DbPool,
    routine: &RoutineRow,
    scheduled_for: &str,
    next_run_at: Option<&str>,
    disable_after_claim: bool,
) -> Result<Option<RoutineRunRow>> {
    let mut conn = pool.acquire().await.map_err(map_sqlx_err)?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

    let res: Result<Option<RoutineRunRow>> = async {
        // Check if another run of this routine is currently running
        let (active_cnt,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routine_runs WHERE routine_id = ? AND status = 'running'",
        )
        .bind(&routine.id)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        let run_id = new_id();
        let now = now_rfc3339();
        let initial_status = if active_cnt > 0 {
            "skipped_locked"
        } else {
            "queued"
        };
        let finished_at = if active_cnt > 0 {
            Some(now.clone())
        } else {
            None
        };

        let insert_res = sqlx::query(
            "INSERT OR IGNORE INTO routine_runs (id, workspace_id, routine_id, bot_id, thread_id, scheduled_for, status, started_at, finished_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&run_id)
        .bind(&routine.workspace_id)
        .bind(&routine.id)
        .bind(&routine.bot_id)
        .bind(&routine.target_thread_id)
        .bind(scheduled_for)
        .bind(initial_status)
        .bind(&now)
        .bind(&finished_at)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        if disable_after_claim {
            sqlx::query("UPDATE routines SET enabled = 0, next_run_at = NULL, updated_at = ? WHERE id = ?")
                .bind(&now)
                .bind(&routine.id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
        } else {
            sqlx::query("UPDATE routines SET next_run_at = ?, updated_at = ? WHERE id = ?")
                .bind(next_run_at)
                .bind(&now)
                .bind(&routine.id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
        }

        if insert_res.rows_affected() == 0 {
            return Ok(None);
        }

        let run: RoutineRunRow = sqlx::query_as("SELECT * FROM routine_runs WHERE id = ?")
            .bind(&run_id)
            .fetch_one(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
        Ok(Some(run))
    }
    .await;

    match res {
        Ok(v) => {
            sqlx::query("COMMIT")
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            Ok(v)
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e)
        }
    }
}

pub async fn insert_queued_routine_run(
    pool: &DbPool,
    workspace_id: &str,
    routine_id: &str,
    bot_id: &str,
    thread_id: Option<&str>,
    trigger_payload_json: Option<&str>,
) -> Result<RoutineRunRow> {
    let id = new_id();
    let now = now_rfc3339();
    sqlx::query(
        "INSERT INTO routine_runs (id, workspace_id, routine_id, bot_id, thread_id, trigger_payload_json, status, started_at)
         VALUES (?, ?, ?, ?, ?, ?, 'queued', ?)",
    )
    .bind(&id)
    .bind(workspace_id)
    .bind(routine_id)
    .bind(bot_id)
    .bind(thread_id)
    .bind(trigger_payload_json)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    sqlx::query_as("SELECT * FROM routine_runs WHERE id = ?")
        .bind(&id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn list_routine_runs(
    pool: &DbPool,
    workspace_id: &str,
    routine_id: &str,
) -> Result<Vec<RoutineRunRow>> {
    sqlx::query_as(
        "SELECT * FROM routine_runs WHERE workspace_id = ? AND routine_id = ? ORDER BY started_at DESC LIMIT 100",
    )
    .bind(workspace_id)
    .bind(routine_id)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn list_queued_routine_runs(pool: &DbPool) -> Result<Vec<RoutineRunRow>> {
    sqlx::query_as("SELECT * FROM routine_runs WHERE status = 'queued' ORDER BY started_at ASC")
        .fetch_all(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn reconcile_orphaned_running_routine_runs(pool: &DbPool) -> Result<u64> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE routine_runs SET status = 'interrupted', error_message = 'Server restarted during execution', finished_at = ?
         WHERE status = 'running'",
    )
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(res.rows_affected())
}

/// Atomically transitions a `queued` run to `running` (or `skipped_locked` if another run for
/// the same routine is currently `running`). Returns true if transitioned to `running`.
pub async fn try_mark_routine_run_running(
    pool: &DbPool,
    run_id: &str,
    routine_id: &str,
) -> Result<bool> {
    let mut conn = pool.acquire().await.map_err(map_sqlx_err)?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

    let res: Result<bool> = async {
        let row = sqlx::query("SELECT status FROM routine_runs WHERE id = ?")
            .bind(run_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
        let Some(row) = row else {
            return Ok(false);
        };
        let status: String = row.get("status");
        if status != "queued" {
            return Ok(false);
        }

        let (active_cnt,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routine_runs WHERE routine_id = ? AND status = 'running'",
        )
        .bind(routine_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        if active_cnt > 0 {
            let now = now_rfc3339();
            sqlx::query(
                "UPDATE routine_runs SET status = 'skipped_locked', finished_at = ? WHERE id = ?",
            )
            .bind(&now)
            .bind(run_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
            return Ok(false);
        }

        let now = now_rfc3339();
        sqlx::query("UPDATE routine_runs SET status = 'running', started_at = ? WHERE id = ?")
            .bind(&now)
            .bind(run_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
        Ok(true)
    }
    .await;

    match res {
        Ok(v) => {
            sqlx::query("COMMIT")
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            Ok(v)
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e)
        }
    }
}

pub async fn finish_routine_run(
    pool: &DbPool,
    run_id: &str,
    status: &str,
    thread_id: Option<&str>,
    summary: Option<&str>,
    error_message: Option<&str>,
) -> Result<()> {
    let now = now_rfc3339();
    sqlx::query(
        "UPDATE routine_runs SET status = ?, thread_id = COALESCE(?, thread_id), summary = ?, error_message = ?, finished_at = ? WHERE id = ?",
    )
    .bind(status)
    .bind(thread_id)
    .bind(summary)
    .bind(error_message)
    .bind(&now)
    .bind(run_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(())
}

// ---------- Integrations, Bindings, Subscriptions & Webhooks ----------

pub async fn create_integration(
    pool: &DbPool,
    workspace_id: &str,
    kind: &str,
    name: &str,
    config_json: &str,
    encrypted_secrets_blob: Option<&[u8]>,
    enabled: bool,
) -> Result<IntegrationRow> {
    let id = new_id();
    let now = now_rfc3339();
    sqlx::query(
        "INSERT INTO integrations (id, workspace_id, kind, name, config_json, encrypted_secrets_blob, enabled, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(workspace_id)
    .bind(kind)
    .bind(name)
    .bind(config_json)
    .bind(encrypted_secrets_blob)
    .bind(if enabled { 1i64 } else { 0i64 })
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    get_integration(pool, workspace_id, &id).await
}

pub async fn list_integrations(pool: &DbPool, workspace_id: &str) -> Result<Vec<IntegrationRow>> {
    sqlx::query_as("SELECT * FROM integrations WHERE workspace_id = ? ORDER BY created_at DESC")
        .bind(workspace_id)
        .fetch_all(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn get_integration(
    pool: &DbPool,
    workspace_id: &str,
    integration_id: &str,
) -> Result<IntegrationRow> {
    sqlx::query_as("SELECT * FROM integrations WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(integration_id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn get_integration_by_id_unchecked(
    pool: &DbPool,
    integration_id: &str,
) -> Result<IntegrationRow> {
    sqlx::query_as("SELECT * FROM integrations WHERE id = ?")
        .bind(integration_id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

#[allow(clippy::too_many_arguments)]
pub async fn update_integration(
    pool: &DbPool,
    workspace_id: &str,
    integration_id: &str,
    name: Option<&str>,
    config_json: Option<&str>,
    encrypted_secrets_blob: Option<Option<&[u8]>>,
    enabled: Option<bool>,
) -> Result<IntegrationRow> {
    let mut row = get_integration(pool, workspace_id, integration_id).await?;
    if let Some(v) = name {
        row.name = v.to_string();
    }
    if let Some(v) = config_json {
        row.config_json = v.to_string();
    }
    if let Some(blob_opt) = encrypted_secrets_blob {
        row.encrypted_secrets_blob = blob_opt.map(|b| b.to_vec());
    }
    if let Some(v) = enabled {
        row.enabled = if v { 1 } else { 0 };
    }
    row.updated_at = now_rfc3339();
    sqlx::query(
        "UPDATE integrations SET name=?, config_json=?, encrypted_secrets_blob=?, enabled=?, updated_at=?
         WHERE workspace_id = ? AND id = ?",
    )
    .bind(&row.name)
    .bind(&row.config_json)
    .bind(&row.encrypted_secrets_blob)
    .bind(row.enabled)
    .bind(&row.updated_at)
    .bind(workspace_id)
    .bind(integration_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(row)
}

pub async fn delete_integration(
    pool: &DbPool,
    workspace_id: &str,
    integration_id: &str,
) -> Result<()> {
    let res = sqlx::query("DELETE FROM integrations WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(integration_id)
        .execute(pool)
        .await
        .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound("integration not found".to_string()));
    }
    Ok(())
}

pub async fn set_bot_integrations(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
    integration_ids: &[String],
) -> Result<Vec<IntegrationRow>> {
    let _ = get_bot(pool, workspace_id, bot_id).await?;
    // Verify all integrations belong to same workspace
    for iid in integration_ids {
        let _ = get_integration(pool, workspace_id, iid).await?;
    }
    let mut tx = pool.begin().await.map_err(map_sqlx_err)?;
    sqlx::query("DELETE FROM bot_integrations WHERE bot_id = ?")
        .bind(bot_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_err)?;
    for iid in integration_ids {
        sqlx::query(
            "INSERT INTO bot_integrations (bot_id, integration_id, enabled) VALUES (?, ?, 1)",
        )
        .bind(bot_id)
        .bind(iid)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_err)?;
    }
    tx.commit().await.map_err(map_sqlx_err)?;
    list_bot_integrations(pool, workspace_id, bot_id).await
}

pub async fn list_bot_integrations(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
) -> Result<Vec<IntegrationRow>> {
    sqlx::query_as(
        "SELECT i.* FROM integrations i
         INNER JOIN bot_integrations bi ON bi.integration_id = i.id
         WHERE i.workspace_id = ? AND bi.bot_id = ? AND bi.enabled = 1 AND i.enabled = 1
         ORDER BY i.created_at ASC",
    )
    .bind(workspace_id)
    .bind(bot_id)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn create_event_subscription(
    pool: &DbPool,
    workspace_id: &str,
    integration_id: &str,
    routine_id: &str,
    event_type: &str,
    filter_json: &str,
    enabled: bool,
) -> Result<RoutineEventSubscriptionRow> {
    let _ = get_integration(pool, workspace_id, integration_id).await?;
    let _ = get_routine(pool, workspace_id, routine_id).await?;
    let id = new_id();
    let now = now_rfc3339();
    sqlx::query(
        "INSERT INTO routine_event_subscriptions (id, workspace_id, integration_id, routine_id, event_type, filter_json, enabled, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(workspace_id)
    .bind(integration_id)
    .bind(routine_id)
    .bind(event_type)
    .bind(filter_json)
    .bind(if enabled { 1i64 } else { 0i64 })
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    sqlx::query_as("SELECT * FROM routine_event_subscriptions WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(&id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn list_integration_subscriptions(
    pool: &DbPool,
    workspace_id: &str,
    integration_id: &str,
) -> Result<Vec<RoutineEventSubscriptionRow>> {
    sqlx::query_as(
        "SELECT * FROM routine_event_subscriptions WHERE workspace_id = ? AND integration_id = ? ORDER BY created_at DESC",
    )
    .bind(workspace_id)
    .bind(integration_id)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn delete_event_subscription(
    pool: &DbPool,
    workspace_id: &str,
    subscription_id: &str,
) -> Result<()> {
    let res =
        sqlx::query("DELETE FROM routine_event_subscriptions WHERE workspace_id = ? AND id = ?")
            .bind(workspace_id)
            .bind(subscription_id)
            .execute(pool)
            .await
            .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound("subscription not found".to_string()));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn record_webhook_event(
    pool: &DbPool,
    workspace_id: &str,
    integration_id: Option<&str>,
    source_type: &str,
    source_id: &str,
    external_delivery_id: Option<&str>,
    sanitized_headers_json: &str,
    payload_json: &str,
    status: &str,
) -> Result<WebhookEventRow> {
    let id = new_id();
    let now = now_rfc3339();
    sqlx::query(
        "INSERT INTO webhook_events (id, workspace_id, integration_id, source_type, source_id, external_delivery_id, sanitized_headers_json, payload_json, status, received_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(workspace_id)
    .bind(integration_id)
    .bind(source_type)
    .bind(source_id)
    .bind(external_delivery_id)
    .bind(sanitized_headers_json)
    .bind(payload_json)
    .bind(status)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    sqlx::query_as("SELECT * FROM webhook_events WHERE id = ?")
        .bind(&id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

/// Atomically records an incoming integration webhook event (deduplicated by `(integration_id, external_delivery_id)`)
/// and creates `queued` `routine_runs` for every matching subscription guarded by `UNIQUE(webhook_event_id, subscription_id)`.
/// Returns the newly queued runs (empty if duplicate delivery or no matching subscriptions).
#[allow(clippy::too_many_arguments)]
pub async fn record_and_fanout_integration_webhook(
    pool: &DbPool,
    workspace_id: &str,
    integration_id: &str,
    source_type: &str,
    external_delivery_id: Option<&str>,
    sanitized_headers_json: &str,
    payload_json: &str,
    matching_subscription_ids: &[(String, String, String, Option<String>)], // (sub_id, routine_id, bot_id, target_thread_id)
) -> Result<(String, Vec<RoutineRunRow>)> {
    let mut conn = pool.acquire().await.map_err(map_sqlx_err)?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

    let res: Result<(String, Vec<RoutineRunRow>)> = async {
        let now = now_rfc3339();
        let event_id = new_id();

        let insert_ev = sqlx::query(
            "INSERT OR IGNORE INTO webhook_events (id, workspace_id, integration_id, source_type, source_id, external_delivery_id, sanitized_headers_json, payload_json, status, received_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?)",
        )
        .bind(&event_id)
        .bind(workspace_id)
        .bind(integration_id)
        .bind(source_type)
        .bind(integration_id)
        .bind(external_delivery_id)
        .bind(sanitized_headers_json)
        .bind(payload_json)
        .bind(&now)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        let effective_event_id = if insert_ev.rows_affected() == 0 {
            // Duplicate external_delivery_id -> fetch original event_id so UNIQUE(webhook_event_id, subscription_id) prevents duplicate fan-out
            let (existing_id,): (String,) = sqlx::query_as(
                "SELECT id FROM webhook_events WHERE integration_id = ? AND external_delivery_id = ?",
            )
            .bind(integration_id)
            .bind(external_delivery_id)
            .fetch_one(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
            existing_id
        } else {
            event_id
        };

        let mut queued_runs = Vec::new();
        for (sub_id, routine_id, bot_id, target_thread_id) in matching_subscription_ids {
            let run_id = new_id();
            let inserted = sqlx::query(
                "INSERT OR IGNORE INTO routine_runs (id, workspace_id, routine_id, bot_id, thread_id, webhook_event_id, subscription_id, trigger_payload_json, status, started_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?)",
            )
            .bind(&run_id)
            .bind(workspace_id)
            .bind(routine_id)
            .bind(bot_id)
            .bind(target_thread_id)
            .bind(&effective_event_id)
            .bind(sub_id)
            .bind(payload_json)
            .bind(&now)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if inserted.rows_affected() > 0 {
                let run: RoutineRunRow = sqlx::query_as("SELECT * FROM routine_runs WHERE id = ?")
                    .bind(&run_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                queued_runs.push(run);
            }
        }

        Ok((effective_event_id, queued_runs))
    }
    .await;

    match res {
        Ok(v) => {
            sqlx::query("COMMIT")
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            Ok(v)
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e)
        }
    }
}

#[allow(dead_code)]
fn _assert_acquire<T: Acquire<'static, Database = sqlx::Sqlite>>(_: T) {}

// --- LLM Providers ---

pub struct CreateLlmProviderParams<'a> {
    pub workspace_id: &'a str,
    pub kind: &'a str,
    pub name: &'a str,
    pub config_json: &'a str,
    pub encrypted_secrets_blob: Option<&'a [u8]>,
    pub is_default: bool,
    pub enabled: bool,
}

#[derive(Default)]
pub struct UpdateLlmProviderParams<'a> {
    pub name: Option<&'a str>,
    pub config_json: Option<&'a str>,
    pub encrypted_secrets_blob: Option<Option<&'a [u8]>>,
    pub is_default: Option<bool>,
    pub enabled: Option<bool>,
}

pub async fn create_llm_provider(
    pool: &DbPool,
    p: CreateLlmProviderParams<'_>,
) -> Result<LlmProviderRow> {
    let mut conn = pool.acquire().await.map_err(map_sqlx_err)?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

    let res: Result<LlmProviderRow> = async {
        if p.is_default {
            sqlx::query(
                "UPDATE llm_providers SET is_default = 0 WHERE workspace_id = ? AND is_default = 1",
            )
            .bind(p.workspace_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
        }

        let id = new_id();
        let now = now_rfc3339();
        sqlx::query(
            "INSERT INTO llm_providers (id, workspace_id, kind, name, config_json, encrypted_secrets_blob, is_default, enabled, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(p.workspace_id)
        .bind(p.kind)
        .bind(p.name)
        .bind(p.config_json)
        .bind(p.encrypted_secrets_blob)
        .bind(if p.is_default { 1i64 } else { 0i64 })
        .bind(if p.enabled { 1i64 } else { 0i64 })
        .bind(&now)
        .bind(&now)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        let row: LlmProviderRow =
            sqlx::query_as("SELECT * FROM llm_providers WHERE workspace_id = ? AND id = ?")
                .bind(p.workspace_id)
                .bind(&id)
                .fetch_one(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
        Ok(row)
    }
    .await;

    match res {
        Ok(row) => {
            sqlx::query("COMMIT")
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            Ok(row)
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e)
        }
    }
}

pub async fn list_llm_providers(pool: &DbPool, workspace_id: &str) -> Result<Vec<LlmProviderRow>> {
    sqlx::query_as(
        "SELECT * FROM llm_providers WHERE workspace_id = ? ORDER BY is_default DESC, created_at ASC",
    )
    .bind(workspace_id)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn get_llm_provider(
    pool: &DbPool,
    workspace_id: &str,
    provider_id: &str,
) -> Result<LlmProviderRow> {
    sqlx::query_as("SELECT * FROM llm_providers WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(provider_id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

/// Returns the enabled workspace default provider (`is_default = 1`), falling back to the
/// earliest-created enabled provider when no explicit default is flagged.
pub async fn get_default_llm_provider(
    pool: &DbPool,
    workspace_id: &str,
) -> Result<Option<LlmProviderRow>> {
    sqlx::query_as(
        "SELECT * FROM llm_providers WHERE workspace_id = ? AND enabled = 1 ORDER BY is_default DESC, created_at ASC LIMIT 1",
    )
    .bind(workspace_id)
    .fetch_optional(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn update_llm_provider(
    pool: &DbPool,
    workspace_id: &str,
    provider_id: &str,
    p: UpdateLlmProviderParams<'_>,
) -> Result<LlmProviderRow> {
    let mut conn = pool.acquire().await.map_err(map_sqlx_err)?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

    let res: Result<LlmProviderRow> = async {
        let mut row: LlmProviderRow =
            sqlx::query_as("SELECT * FROM llm_providers WHERE workspace_id = ? AND id = ?")
                .bind(workspace_id)
                .bind(provider_id)
                .fetch_one(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

        if p.is_default == Some(true) {
            sqlx::query(
                "UPDATE llm_providers SET is_default = 0 WHERE workspace_id = ? AND is_default = 1 AND id != ?",
            )
            .bind(workspace_id)
            .bind(provider_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
            row.is_default = 1;
        } else if p.is_default == Some(false) {
            row.is_default = 0;
        }

        if let Some(v) = p.name {
            row.name = v.to_string();
        }
        if let Some(v) = p.config_json {
            row.config_json = v.to_string();
        }
        if let Some(blob_opt) = p.encrypted_secrets_blob {
            row.encrypted_secrets_blob = blob_opt.map(|b| b.to_vec());
        }
        if let Some(v) = p.enabled {
            row.enabled = if v { 1 } else { 0 };
        }
        row.updated_at = now_rfc3339();

        sqlx::query(
            "UPDATE llm_providers
             SET name = ?, config_json = ?, encrypted_secrets_blob = ?, is_default = ?, enabled = ?, updated_at = ?
             WHERE workspace_id = ? AND id = ?",
        )
        .bind(&row.name)
        .bind(&row.config_json)
        .bind(&row.encrypted_secrets_blob)
        .bind(row.is_default)
        .bind(row.enabled)
        .bind(&row.updated_at)
        .bind(workspace_id)
        .bind(provider_id)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        Ok(row)
    }
    .await;

    match res {
        Ok(row) => {
            sqlx::query("COMMIT")
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            Ok(row)
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e)
        }
    }
}

pub async fn update_llm_provider_secrets(
    pool: &DbPool,
    workspace_id: &str,
    provider_id: &str,
    config_json: Option<&str>,
    encrypted_secrets_blob: Option<&[u8]>,
) -> Result<()> {
    let now = now_rfc3339();
    let result = if let Some(cfg) = config_json {
        sqlx::query(
            "UPDATE llm_providers SET config_json = ?, encrypted_secrets_blob = ?, updated_at = ? WHERE workspace_id = ? AND id = ?",
        )
        .bind(cfg)
        .bind(encrypted_secrets_blob)
        .bind(&now)
        .bind(workspace_id)
        .bind(provider_id)
        .execute(pool)
        .await
        .map_err(map_sqlx_err)?
    } else {
        sqlx::query(
            "UPDATE llm_providers SET encrypted_secrets_blob = ?, updated_at = ? WHERE workspace_id = ? AND id = ?",
        )
        .bind(encrypted_secrets_blob)
        .bind(&now)
        .bind(workspace_id)
        .bind(provider_id)
        .execute(pool)
        .await
        .map_err(map_sqlx_err)?
    };
    if result.rows_affected() == 0 {
        return Err(CoreError::NotFound(format!(
            "LLM provider {provider_id} not found"
        )));
    }
    Ok(())
}

pub async fn delete_llm_provider(
    pool: &DbPool,
    workspace_id: &str,
    provider_id: &str,
) -> Result<()> {
    let mut conn = pool.acquire().await.map_err(map_sqlx_err)?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

    let now = now_rfc3339();
    let res = async {
        let _ = sqlx::query(
            "UPDATE workspaces
             SET thread_title_provider_id = NULL, thread_title_model = NULL, updated_at = ?
             WHERE id = ? AND thread_title_provider_id = ?",
        )
        .bind(&now)
        .bind(workspace_id)
        .bind(provider_id)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        let del = sqlx::query("DELETE FROM llm_providers WHERE workspace_id = ? AND id = ?")
            .bind(workspace_id)
            .bind(provider_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
        if del.rows_affected() == 0 {
            return Err(CoreError::NotFound(format!(
                "LLM provider {provider_id} not found"
            )));
        }
        Ok(())
    }
    .await;

    match res {
        Ok(()) => {
            sqlx::query("COMMIT")
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            Ok(())
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e)
        }
    }
}

// ---------- Agent Skills ----------

pub struct CreateSkillParams<'a> {
    pub workspace_id: &'a str,
    pub name: &'a str,
    pub description: &'a str,
    pub license: Option<&'a str>,
    pub compatibility: Option<&'a str>,
    pub metadata_json: &'a str,
}

#[derive(Default)]
pub struct UpdateSkillParams<'a> {
    pub name: Option<&'a str>,
    pub description: Option<&'a str>,
    pub license: Option<Option<&'a str>>,
    pub compatibility: Option<Option<&'a str>>,
    pub metadata_json: Option<&'a str>,
}

pub async fn create_skill(pool: &DbPool, p: CreateSkillParams<'_>) -> Result<SkillRow> {
    let id = format!("sk_{}", new_id());
    let now = now_rfc3339();
    sqlx::query(
        "INSERT INTO skills (id, workspace_id, name, description, license, compatibility, metadata_json, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(p.workspace_id)
    .bind(p.name)
    .bind(p.description)
    .bind(p.license)
    .bind(p.compatibility)
    .bind(p.metadata_json)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;

    get_skill(pool, p.workspace_id, &id).await
}

pub async fn list_skills(pool: &DbPool, workspace_id: &str) -> Result<Vec<SkillRow>> {
    sqlx::query_as("SELECT * FROM skills WHERE workspace_id = ? ORDER BY name ASC")
        .bind(workspace_id)
        .fetch_all(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn get_skill(pool: &DbPool, workspace_id: &str, skill_id: &str) -> Result<SkillRow> {
    sqlx::query_as("SELECT * FROM skills WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(skill_id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn get_skill_by_name(
    pool: &DbPool,
    workspace_id: &str,
    name: &str,
) -> Result<Option<SkillRow>> {
    sqlx::query_as("SELECT * FROM skills WHERE workspace_id = ? AND name = ?")
        .bind(workspace_id)
        .bind(name)
        .fetch_optional(pool)
        .await
        .map_err(map_sqlx_err)
}

pub async fn update_skill(
    pool: &DbPool,
    workspace_id: &str,
    skill_id: &str,
    p: UpdateSkillParams<'_>,
) -> Result<SkillRow> {
    let mut row = get_skill(pool, workspace_id, skill_id).await?;
    if let Some(v) = p.name {
        row.name = v.to_string();
    }
    if let Some(v) = p.description {
        row.description = v.to_string();
    }
    if let Some(v) = p.license {
        row.license = v.map(String::from);
    }
    if let Some(v) = p.compatibility {
        row.compatibility = v.map(String::from);
    }
    if let Some(v) = p.metadata_json {
        row.metadata_json = v.to_string();
    }
    row.updated_at = now_rfc3339();

    sqlx::query(
        "UPDATE skills
         SET name = ?, description = ?, license = ?, compatibility = ?, metadata_json = ?, updated_at = ?
         WHERE workspace_id = ? AND id = ?",
    )
    .bind(&row.name)
    .bind(&row.description)
    .bind(&row.license)
    .bind(&row.compatibility)
    .bind(&row.metadata_json)
    .bind(&row.updated_at)
    .bind(workspace_id)
    .bind(skill_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;

    Ok(row)
}

pub async fn touch_skill_updated_at(
    pool: &DbPool,
    workspace_id: &str,
    skill_id: &str,
) -> Result<()> {
    let now = now_rfc3339();
    let res = sqlx::query("UPDATE skills SET updated_at = ? WHERE workspace_id = ? AND id = ?")
        .bind(&now)
        .bind(workspace_id)
        .bind(skill_id)
        .execute(pool)
        .await
        .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound("skill not found".to_string()));
    }
    Ok(())
}

pub async fn delete_skill(pool: &DbPool, workspace_id: &str, skill_id: &str) -> Result<()> {
    let res = sqlx::query("DELETE FROM skills WHERE workspace_id = ? AND id = ?")
        .bind(workspace_id)
        .bind(skill_id)
        .execute(pool)
        .await
        .map_err(map_sqlx_err)?;
    if res.rows_affected() == 0 {
        return Err(CoreError::NotFound("skill not found".to_string()));
    }
    Ok(())
}

pub async fn list_bot_skills(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
) -> Result<Vec<SkillRow>> {
    sqlx::query_as(
        "SELECT s.* FROM skills s
         INNER JOIN bot_skills bs ON bs.skill_id = s.id
         WHERE s.workspace_id = ? AND bs.bot_id = ?
         ORDER BY s.name ASC",
    )
    .bind(workspace_id)
    .bind(bot_id)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn list_skill_bots(
    pool: &DbPool,
    workspace_id: &str,
    skill_id: &str,
) -> Result<Vec<SkillBotRef>> {
    sqlx::query_as(
        "SELECT b.id, b.name FROM bots b
         INNER JOIN bot_skills bs ON bs.bot_id = b.id
         WHERE b.workspace_id = ? AND bs.skill_id = ?
         ORDER BY b.name ASC",
    )
    .bind(workspace_id)
    .bind(skill_id)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

pub async fn set_bot_skills(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
    skill_ids: &[String],
) -> Result<Vec<SkillRow>> {
    let _ = get_bot(pool, workspace_id, bot_id).await?;
    let mut deduped = Vec::with_capacity(skill_ids.len());
    for sid in skill_ids {
        if !deduped.contains(sid) {
            let _ = get_skill(pool, workspace_id, sid).await?;
            deduped.push(sid.clone());
        }
    }
    let now = now_rfc3339();
    let mut tx = pool.begin().await.map_err(map_sqlx_err)?;
    sqlx::query("DELETE FROM bot_skills WHERE bot_id = ?")
        .bind(bot_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_err)?;
    for sid in &deduped {
        sqlx::query("INSERT INTO bot_skills (bot_id, skill_id, created_at) VALUES (?, ?, ?)")
            .bind(bot_id)
            .bind(sid)
            .bind(&now)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_err)?;
    }
    tx.commit().await.map_err(map_sqlx_err)?;
    list_bot_skills(pool, workspace_id, bot_id).await
}

pub async fn attach_bot_skill(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
    skill_id: &str,
) -> Result<SkillRow> {
    let _ = get_bot(pool, workspace_id, bot_id).await?;
    let skill = get_skill(pool, workspace_id, skill_id).await?;
    let now = now_rfc3339();
    sqlx::query("INSERT OR IGNORE INTO bot_skills (bot_id, skill_id, created_at) VALUES (?, ?, ?)")
        .bind(bot_id)
        .bind(skill_id)
        .bind(&now)
        .execute(pool)
        .await
        .map_err(map_sqlx_err)?;
    Ok(skill)
}

pub async fn detach_bot_skill(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
    skill_id: &str,
) -> Result<()> {
    let _ = get_bot(pool, workspace_id, bot_id).await?;
    let _ = get_skill(pool, workspace_id, skill_id).await?;
    sqlx::query("DELETE FROM bot_skills WHERE bot_id = ? AND skill_id = ?")
        .bind(bot_id)
        .bind(skill_id)
        .execute(pool)
        .await
        .map_err(map_sqlx_err)?;
    Ok(())
}

pub async fn list_thread_active_skills(
    pool: &DbPool,
    thread_id: &str,
) -> Result<Vec<ThreadActiveSkillRow>> {
    sqlx::query_as(
        "SELECT thread_id, skill_name, activated_at
         FROM thread_active_skills
         WHERE thread_id = ?
         ORDER BY activated_at ASC, skill_name ASC",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_err)
}

/// Inserts a skill activation for `thread_id`. Returns `true` if newly inserted, `false` if already active.
pub async fn add_thread_active_skill(
    pool: &DbPool,
    thread_id: &str,
    skill_name: &str,
) -> Result<bool> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "INSERT OR IGNORE INTO thread_active_skills (thread_id, skill_name, activated_at)
         VALUES (?, ?, ?)",
    )
    .bind(thread_id)
    .bind(skill_name)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(res.rows_affected() > 0)
}

pub async fn rename_thread_active_skill_in_workspace(
    pool: &DbPool,
    workspace_id: &str,
    old_name: &str,
    new_name: &str,
) -> Result<()> {
    if old_name == new_name {
        return Ok(());
    }
    sqlx::query(
        "UPDATE OR REPLACE thread_active_skills
         SET skill_name = ?
         WHERE skill_name = ?
           AND thread_id IN (SELECT id FROM threads WHERE workspace_id = ?)",
    )
    .bind(new_name)
    .bind(old_name)
    .bind(workspace_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(())
}

pub async fn remove_thread_active_skill_for_bot(
    pool: &DbPool,
    workspace_id: &str,
    bot_id: &str,
    skill_name: &str,
) -> Result<()> {
    sqlx::query(
        "DELETE FROM thread_active_skills
         WHERE skill_name = ?
           AND thread_id IN (SELECT id FROM threads WHERE workspace_id = ? AND bot_id = ?)",
    )
    .bind(skill_name)
    .bind(workspace_id)
    .bind(bot_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(())
}

pub async fn remove_thread_active_skill_in_workspace(
    pool: &DbPool,
    workspace_id: &str,
    skill_name: &str,
) -> Result<()> {
    sqlx::query(
        "DELETE FROM thread_active_skills
         WHERE skill_name = ?
           AND thread_id IN (SELECT id FROM threads WHERE workspace_id = ?)",
    )
    .bind(skill_name)
    .bind(workspace_id)
    .execute(pool)
    .await
    .map_err(map_sqlx_err)?;
    Ok(())
}

#[cfg(test)]
mod llm_provider_tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    async fn test_pool_at_v2_only() -> DbPool {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")
            .unwrap()
            .foreign_keys(true);
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn migration_0003_converts_acp_bots_and_threads_and_adds_message_columns() {
        let pool = test_pool_at_v2_only().await;
        // Apply 0001 and 0002 manually to seed pre-0003 ACP data, then apply 0003.
        sqlx::raw_sql(include_str!("../migrations/0001_bootstrap.sql"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../migrations/0002_v1_schema.sql"))
            .execute(&pool)
            .await
            .unwrap();

        let ws = create_workspace(&pool, "WS", "ws").await.unwrap();
        let bot = create_bot(
            &pool,
            CreateBotParams {
                workspace_id: &ws.id,
                name: "Bot1",
                description: "ACP bot",
                system_prompt: "hi",
                harness_type: "acp",
                harness_model: Some("gpt-4o"),
                harness_config_json: r#"{"preset":"codex","command":"npx","args":["x"],"env":{"A":"1"},"temperature":0.2}"#,
                sandbox_provider: "none",
                sandbox_config_json: "{}",
            },
        )
        .await
        .unwrap();

        let thread = create_thread(&pool, &ws.id, &bot.id, "T1", "chat", None)
            .await
            .unwrap();
        update_thread_harness_session(&pool, &ws.id, &thread.id, "acp:codex", "sess-123")
            .await
            .unwrap();

        sqlx::raw_sql(include_str!(
            "../migrations/0003_rig_providers_and_usage.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();

        let bot_after: BotRow = get_bot(&pool, &ws.id, &bot.id).await.unwrap();
        assert_eq!(bot_after.harness_type, "rig");
        let cfg: serde_json::Value = serde_json::from_str(&bot_after.harness_config_json).unwrap();
        assert_eq!(cfg.get("preset"), None);
        assert_eq!(cfg.get("command"), None);
        assert_eq!(cfg.get("args"), None);
        assert_eq!(cfg.get("env"), None);
        assert_eq!(cfg["temperature"], 0.2);

        let thread_after: ThreadRow = get_thread(&pool, &ws.id, &thread.id).await.unwrap();
        assert_eq!(thread_after.harness_session_driver, None);
        assert_eq!(thread_after.harness_session_id, None);
    }

    #[tokio::test]
    async fn llm_provider_crud_single_default_and_message_metrics() {
        let pool = crate::connect_and_migrate(&crate::DbConfig::in_memory())
            .await
            .unwrap();
        let ws = create_workspace(&pool, "Acme", "acme").await.unwrap();

        let p1 = create_llm_provider(
            &pool,
            CreateLlmProviderParams {
                workspace_id: &ws.id,
                kind: "openai_compatible",
                name: "Primary",
                config_json: r#"{"base_url":"https://api.openai.com/v1","api_mode":"chat"}"#,
                encrypted_secrets_blob: Some(b"secret1"),
                is_default: true,
                enabled: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(p1.is_default, 1);

        // Creating a second provider as default atomically clears p1.is_default
        let p2 = create_llm_provider(
            &pool,
            CreateLlmProviderParams {
                workspace_id: &ws.id,
                kind: "openai_oauth",
                name: "ChatGPT",
                config_json: r#"{"default_model":"gpt-5.4"}"#,
                encrypted_secrets_blob: Some(b"oauth1"),
                is_default: true,
                enabled: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(p2.is_default, 1);

        let p1_after = get_llm_provider(&pool, &ws.id, &p1.id).await.unwrap();
        assert_eq!(p1_after.is_default, 0);

        let default_row = get_default_llm_provider(&pool, &ws.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(default_row.id, p2.id);

        // Switching default back to p1 clears p2
        let p1_switched = update_llm_provider(
            &pool,
            &ws.id,
            &p1.id,
            UpdateLlmProviderParams {
                is_default: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(p1_switched.is_default, 1);
        assert_eq!(
            get_llm_provider(&pool, &ws.id, &p2.id)
                .await
                .unwrap()
                .is_default,
            0
        );

        // Update secrets only
        update_llm_provider_secrets(&pool, &ws.id, &p2.id, None, Some(b"oauth2"))
            .await
            .unwrap();
        assert_eq!(
            get_llm_provider(&pool, &ws.id, &p2.id)
                .await
                .unwrap()
                .encrypted_secrets_blob
                .as_deref(),
            Some(b"oauth2".as_slice())
        );

        // Message metrics persistence
        let bot = create_bot(
            &pool,
            CreateBotParams {
                workspace_id: &ws.id,
                name: "Bot",
                description: "Rig bot",
                system_prompt: "prompt",
                harness_type: "rig",
                harness_model: Some("gpt-4o"),
                harness_config_json: "{}",
                sandbox_provider: "none",
                sandbox_config_json: "{}",
            },
        )
        .await
        .unwrap();
        let thread = create_thread(&pool, &ws.id, &bot.id, "Thread", "chat", None)
            .await
            .unwrap();
        let msg = insert_message(
            &pool,
            &ws.id,
            &thread.id,
            Some(&bot.id),
            "assistant",
            None,
            "",
            "streaming",
        )
        .await
        .unwrap();
        update_message_state_with_metrics(
            &pool,
            &ws.id,
            &msg.id,
            "Hello world",
            "[]",
            "completed",
            None,
            Some(120),
            Some(45),
            Some("Reasoned step by step"),
        )
        .await
        .unwrap();
        let fetched = get_message(&pool, &ws.id, &msg.id).await.unwrap();
        assert_eq!(fetched.input_tokens, Some(120));
        assert_eq!(fetched.output_tokens, Some(45));
        assert_eq!(
            fetched.thinking_content.as_deref(),
            Some("Reasoned step by step")
        );

        delete_llm_provider(&pool, &ws.id, &p2.id).await.unwrap();
        assert!(get_llm_provider(&pool, &ws.id, &p2.id).await.is_err());
    }
}
