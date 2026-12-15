-- Agent Skills platform library, per-bot attachments, and per-thread active skills

CREATE TABLE skills (
    id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    license TEXT,
    compatibility TEXT,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(workspace_id, name)
);
CREATE INDEX idx_skills_workspace ON skills(workspace_id);

CREATE TABLE bot_skills (
    bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    skill_id TEXT NOT NULL REFERENCES skills(id) ON DELETE CASCADE,
    created_at TEXT NOT NULL,
    PRIMARY KEY(bot_id, skill_id)
);
CREATE INDEX idx_bot_skills_skill ON bot_skills(skill_id);

CREATE TABLE thread_active_skills (
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    skill_name TEXT NOT NULL,
    activated_at TEXT NOT NULL,
    PRIMARY KEY(thread_id, skill_name)
);
CREATE INDEX idx_thread_active_skills_thread ON thread_active_skills(thread_id, activated_at ASC);
