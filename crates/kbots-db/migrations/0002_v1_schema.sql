-- SPEC-001 (#8): Full v1 multi-tenant-ready SQLite WAL schema

-- Identity & Workspace
CREATE TABLE workspaces (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE users (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    email TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    password_hash TEXT NOT NULL,
    role TEXT NOT NULL CHECK(role IN ('owner', 'member')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_users_workspace ON users(workspace_id);

CREATE TABLE sessions (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash TEXT NOT NULL UNIQUE,
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX idx_sessions_user ON sessions(user_id);

CREATE TABLE api_tokens (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    last_used_at TEXT,
    expires_at TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX idx_api_tokens_workspace_user ON api_tokens(workspace_id, user_id);

-- Bots, Conversations, Memory & Notifications
CREATE TABLE bots (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    slug TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    system_prompt TEXT NOT NULL DEFAULT '',
    harness_type TEXT NOT NULL DEFAULT 'emulator',
    harness_model TEXT,
    harness_config_json TEXT NOT NULL DEFAULT '{}',
    sandbox_provider TEXT NOT NULL DEFAULT 'emulator_cua',
    sandbox_config_json TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'active',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(workspace_id, slug)
);
CREATE INDEX idx_bots_workspace ON bots(workspace_id);

CREATE TABLE threads (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    origin TEXT NOT NULL DEFAULT 'chat' CHECK(origin IN ('chat', 'routine', 'webhook')),
    harness_session_driver TEXT,
    harness_session_id TEXT,
    created_by_user_id TEXT REFERENCES users(id) ON DELETE SET NULL,
    archived_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_threads_workspace_bot ON threads(workspace_id, bot_id);

CREATE TABLE thread_participants (
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    role TEXT NOT NULL DEFAULT 'primary',
    PRIMARY KEY(thread_id, bot_id)
);

CREATE TABLE messages (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    bot_id TEXT REFERENCES bots(id) ON DELETE SET NULL,
    sender_type TEXT NOT NULL CHECK(sender_type IN ('user', 'assistant', 'system')),
    sender_user_id TEXT REFERENCES users(id) ON DELETE SET NULL,
    content TEXT NOT NULL DEFAULT '',
    tool_events_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL DEFAULT 'completed' CHECK(status IN ('streaming', 'completed', 'failed', 'cancelled')),
    error_message TEXT,
    created_at TEXT NOT NULL,
    completed_at TEXT
);
CREATE INDEX idx_messages_workspace_thread ON messages(workspace_id, thread_id, created_at);

CREATE TABLE bot_memories (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    content TEXT NOT NULL,
    tags_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(workspace_id, bot_id, key)
);
CREATE INDEX idx_bot_memories_workspace_bot ON bot_memories(workspace_id, bot_id);

CREATE VIRTUAL TABLE bot_memories_fts USING fts5(
    key,
    content,
    content='bot_memories',
    content_rowid='rowid'
);

CREATE TRIGGER bot_memories_ai AFTER INSERT ON bot_memories BEGIN
    INSERT INTO bot_memories_fts(rowid, key, content) VALUES (new.rowid, new.key, new.content);
END;

CREATE TRIGGER bot_memories_ad AFTER DELETE ON bot_memories BEGIN
    INSERT INTO bot_memories_fts(bot_memories_fts, rowid, key, content) VALUES ('delete', old.rowid, old.key, old.content);
END;

CREATE TRIGGER bot_memories_au AFTER UPDATE ON bot_memories BEGIN
    INSERT INTO bot_memories_fts(bot_memories_fts, rowid, key, content) VALUES ('delete', old.rowid, old.key, old.content);
    INSERT INTO bot_memories_fts(rowid, key, content) VALUES (new.rowid, new.key, new.content);
END;

CREATE TABLE notifications (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    bot_id TEXT REFERENCES bots(id) ON DELETE SET NULL,
    thread_id TEXT REFERENCES threads(id) ON DELETE SET NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    level TEXT NOT NULL DEFAULT 'info' CHECK(level IN ('info', 'warning', 'error')),
    read_at TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX idx_notifications_workspace ON notifications(workspace_id, created_at DESC);

-- Sandbox (Computer)
CREATE TABLE sandboxes (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    bot_id TEXT NOT NULL UNIQUE REFERENCES bots(id) ON DELETE CASCADE,
    provider_type TEXT NOT NULL,
    external_id TEXT NOT NULL,
    volume_name TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('creating', 'running', 'paused', 'stopped', 'error', 'destroyed')),
    mcp_url TEXT,
    encrypted_cua_token_blob BLOB,
    last_active_at TEXT NOT NULL,
    error_message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_sandboxes_workspace ON sandboxes(workspace_id);

-- Routines & Executions
CREATE TABLE routines (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    prompt TEXT NOT NULL,
    trigger_type TEXT NOT NULL CHECK(trigger_type IN ('cron', 'once', 'webhook', 'event')),
    cron_expr TEXT,
    timezone TEXT NOT NULL DEFAULT 'UTC',
    run_at TEXT,
    encrypted_webhook_secret_blob BLOB,
    target_thread_id TEXT REFERENCES threads(id) ON DELETE SET NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    timeout_secs INTEGER NOT NULL DEFAULT 300,
    next_run_at TEXT,
    created_by TEXT NOT NULL DEFAULT 'user' CHECK(created_by IN ('user', 'bot')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_routines_workspace_bot ON routines(workspace_id, bot_id);
CREATE INDEX idx_routines_next_run ON routines(enabled, next_run_at);

-- Integrations, Event Routing & Webhooks
CREATE TABLE integrations (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('mcp_http', 'mcp_stdio', 'slack', 'github')),
    name TEXT NOT NULL,
    config_json TEXT NOT NULL DEFAULT '{}',
    encrypted_secrets_blob BLOB,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_integrations_workspace ON integrations(workspace_id);

CREATE TABLE bot_integrations (
    bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    integration_id TEXT NOT NULL REFERENCES integrations(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY(bot_id, integration_id)
);

CREATE TABLE routine_event_subscriptions (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    integration_id TEXT NOT NULL REFERENCES integrations(id) ON DELETE CASCADE,
    routine_id TEXT NOT NULL REFERENCES routines(id) ON DELETE CASCADE,
    event_type TEXT NOT NULL,
    filter_json TEXT NOT NULL DEFAULT '{}',
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_routine_event_subs_lookup ON routine_event_subscriptions(integration_id, event_type, enabled);

CREATE TABLE webhook_events (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    integration_id TEXT REFERENCES integrations(id) ON DELETE SET NULL,
    source_type TEXT NOT NULL,
    source_id TEXT NOT NULL,
    external_delivery_id TEXT,
    sanitized_headers_json TEXT NOT NULL DEFAULT '{}',
    payload_json TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'received',
    received_at TEXT NOT NULL,
    processed_at TEXT
);
CREATE UNIQUE INDEX idx_webhook_events_dedup
    ON webhook_events(integration_id, external_delivery_id)
    WHERE integration_id IS NOT NULL AND external_delivery_id IS NOT NULL;

CREATE TABLE routine_runs (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    routine_id TEXT NOT NULL REFERENCES routines(id) ON DELETE CASCADE,
    bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    thread_id TEXT REFERENCES threads(id) ON DELETE SET NULL,
    scheduled_for TEXT,
    webhook_event_id TEXT REFERENCES webhook_events(id) ON DELETE SET NULL,
    subscription_id TEXT REFERENCES routine_event_subscriptions(id) ON DELETE SET NULL,
    trigger_payload_json TEXT,
    status TEXT NOT NULL CHECK(status IN ('queued', 'running', 'succeeded', 'failed', 'timed_out', 'skipped_locked', 'interrupted')),
    summary TEXT,
    error_message TEXT,
    started_at TEXT NOT NULL,
    finished_at TEXT
);
CREATE INDEX idx_routine_runs_routine ON routine_runs(routine_id, started_at DESC);
CREATE INDEX idx_routine_runs_status ON routine_runs(status);
CREATE UNIQUE INDEX idx_routine_runs_sched_dedup
    ON routine_runs(routine_id, scheduled_for)
    WHERE scheduled_for IS NOT NULL;
CREATE UNIQUE INDEX idx_routine_runs_webhook_sub_dedup
    ON routine_runs(webhook_event_id, subscription_id)
    WHERE webhook_event_id IS NOT NULL AND subscription_id IS NOT NULL;
