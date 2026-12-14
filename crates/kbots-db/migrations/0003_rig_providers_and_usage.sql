CREATE TABLE llm_providers (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('openai_compatible', 'openai_oauth')),
    name TEXT NOT NULL,
    config_json TEXT NOT NULL DEFAULT '{}',
    encrypted_secrets_blob BLOB,
    is_default INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(workspace_id, name)
);

CREATE INDEX idx_llm_providers_ws ON llm_providers(workspace_id);
CREATE UNIQUE INDEX idx_llm_providers_ws_default ON llm_providers(workspace_id) WHERE is_default = 1;

ALTER TABLE messages ADD COLUMN input_tokens INTEGER;
ALTER TABLE messages ADD COLUMN output_tokens INTEGER;
ALTER TABLE messages ADD COLUMN thinking_content TEXT;

-- Migrate existing bots configured for legacy ACP harness to the embedded Rig harness,
-- stripping obsolete external process fields from harness_config_json.
UPDATE bots
SET harness_type = 'rig',
    harness_config_json = json_remove(
        CASE WHEN json_valid(harness_config_json) THEN harness_config_json ELSE '{}' END,
        '$.preset',
        '$.command',
        '$.args',
        '$.env'
    )
WHERE harness_type = 'acp';

-- Clear stale external ACP CLI session references; existing threads preserve full history
-- and resume cleanly via Rig history replay on subsequent turns.
UPDATE threads
SET harness_session_driver = NULL,
    harness_session_id = NULL
WHERE harness_session_driver = 'acp'
   OR harness_session_driver LIKE 'acp:%';
