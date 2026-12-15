-- no-transaction
-- Bot Teams, user handles, team threads, and user-targeted notifications (#119)

PRAGMA foreign_keys = OFF;

BEGIN IMMEDIATE;

-- 1. Add user handles (unique per workspace)
ALTER TABLE users ADD COLUMN handle TEXT NOT NULL DEFAULT '';

-- Backfill handles for existing users using a deterministic lowercase identifier
-- derived from display_name/email plus rowid fallback for uniqueness.
UPDATE users
SET handle = LOWER(
    CASE
        WHEN TRIM(display_name) != '' THEN
            REPLACE(REPLACE(REPLACE(TRIM(display_name), ' ', '-'), '.', '-'), '@', '-')
        ELSE
            'user'
    END
) || '-' || SUBSTR(id, MAX(1, LENGTH(id) - 3), 4)
WHERE handle = '';

CREATE UNIQUE INDEX idx_users_workspace_handle ON users(workspace_id, handle);

-- 2. Teams & N:N membership with bots
CREATE TABLE teams (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    slug TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    system_prompt TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(workspace_id, slug)
);
CREATE INDEX idx_teams_workspace ON teams(workspace_id);

CREATE TABLE team_bots (
    team_id TEXT NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    added_at TEXT NOT NULL,
    PRIMARY KEY(team_id, bot_id)
);
CREATE INDEX idx_team_bots_bot ON team_bots(bot_id);

-- 3. Rebuild threads so bot_id is nullable and team_id is supported (XOR check)
CREATE TABLE threads_new (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    bot_id TEXT REFERENCES bots(id) ON DELETE CASCADE,
    team_id TEXT REFERENCES teams(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    origin TEXT NOT NULL DEFAULT 'chat' CHECK(origin IN ('chat', 'routine', 'webhook')),
    harness_session_driver TEXT,
    harness_session_id TEXT,
    created_by_user_id TEXT REFERENCES users(id) ON DELETE SET NULL,
    archived_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK((bot_id IS NOT NULL AND team_id IS NULL) OR (bot_id IS NULL AND team_id IS NOT NULL))
);

INSERT INTO threads_new (
    id, workspace_id, bot_id, team_id, title, origin,
    harness_session_driver, harness_session_id, created_by_user_id,
    archived_at, created_at, updated_at
)
SELECT
    id, workspace_id, bot_id, NULL, title, origin,
    harness_session_driver, harness_session_id, created_by_user_id,
    archived_at, created_at, updated_at
FROM threads;

DROP TABLE threads;
ALTER TABLE threads_new RENAME TO threads;

CREATE INDEX idx_threads_workspace_bot ON threads(workspace_id, bot_id);
CREATE INDEX idx_threads_workspace_team ON threads(workspace_id, team_id);

-- 4. User-targeted and team-aware notifications
ALTER TABLE notifications ADD COLUMN user_id TEXT REFERENCES users(id) ON DELETE CASCADE;
ALTER TABLE notifications ADD COLUMN team_id TEXT REFERENCES teams(id) ON DELETE SET NULL;
CREATE INDEX idx_notifications_workspace_user ON notifications(workspace_id, user_id, created_at DESC);

COMMIT;

PRAGMA foreign_keys = ON;
PRAGMA foreign_key_check;
