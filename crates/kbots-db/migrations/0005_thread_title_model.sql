ALTER TABLE workspaces ADD COLUMN thread_title_provider_id TEXT REFERENCES llm_providers(id) ON DELETE SET NULL;
ALTER TABLE workspaces ADD COLUMN thread_title_model TEXT;

-- Backfill existing upgraded workspaces that already have a usable enabled LLM provider
-- with a configured default_model so existing owners are not unexpectedly locked out.
UPDATE workspaces
SET
    thread_title_provider_id = (
        SELECT lp.id
        FROM llm_providers lp
        WHERE lp.workspace_id = workspaces.id
          AND lp.enabled = 1
          AND (lp.kind = 'openai_compatible' OR lp.encrypted_secrets_blob IS NOT NULL)
          AND json_valid(lp.config_json)
          AND NULLIF(TRIM(COALESCE(json_extract(lp.config_json, '$.default_model'), '')), '') IS NOT NULL
        ORDER BY lp.is_default DESC, lp.created_at ASC
        LIMIT 1
    ),
    thread_title_model = (
        SELECT TRIM(json_extract(lp.config_json, '$.default_model'))
        FROM llm_providers lp
        WHERE lp.workspace_id = workspaces.id
          AND lp.enabled = 1
          AND (lp.kind = 'openai_compatible' OR lp.encrypted_secrets_blob IS NOT NULL)
          AND json_valid(lp.config_json)
          AND NULLIF(TRIM(COALESCE(json_extract(lp.config_json, '$.default_model'), '')), '') IS NOT NULL
        ORDER BY lp.is_default DESC, lp.created_at ASC
        LIMIT 1
    )
WHERE thread_title_provider_id IS NULL
  AND thread_title_model IS NULL;
